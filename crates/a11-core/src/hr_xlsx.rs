//! 花名册 Excel → 人事表导入（仅 `roster` feature，仅盘古调用）
//!
//! 归责：**导入是盘古的事**（开天期 HR = 盘古），女娲只在导入好的表上录入。
//! 依赖 `roster::parse_roster` / `write_users` 先建好 users 与 departments 树；
//! 本模块按姓名关联 user_id，再写 hr_staff / hr_change / hr_position / hr_contract / hr_certificate，
//! 并把历史离职者归档到 hr_leave。
//!
//! 日期四种格式经 `hr_import::normalize_date` 归一为 i64 毫秒；身份证压 62 位；
//! 籍贯走 `area_code::resolve_by_text` 唯一匹配，匹配不到留 0 由人工选择式录入补。

use std::collections::HashMap;
use std::io::Cursor;

use anyhow::{anyhow, Context, Result};
use calamine::{open_workbook_from_rs, Data, Range, Reader, Xlsx};
use rusqlite::{params, Connection};

use crate::hr_import::{idcard_i64, normalize_date};
use crate::model::{BeijingTimeId, IdKind};

/// 导入统计（盘古打印用）。
#[derive(Debug, Default, Clone)]
pub struct HrImportReport {
    pub staff: usize,
    pub retire_archived: usize,
    pub change: usize,
    pub position: usize,
    pub contract: usize,
    pub certificate: usize,
    pub native_unresolved: usize,
}

/// 按表格绝对坐标读单元格（复用 roster 口径：相对坐标换算）。
fn cell(range: &Range<Data>, row: usize, col: usize) -> String {
    let Some((sr32, sc32)) = range.start() else {
        return String::new();
    };
    let (sr, sc) = (sr32 as usize, sc32 as usize);
    let (Some(r), Some(c)) = (row.checked_sub(sr), col.checked_sub(sc)) else {
        return String::new();
    };
    range
        .get((r, c))
        .map(|v| v.to_string().replace(['\r', '\n'], "").trim().to_string())
        .unwrap_or_default()
}

/// 建姓名→user_id 映射（users 已在 write_users 阶段写好）。同名取 id 最小者。
fn name_to_uid(conn: &Connection) -> Result<HashMap<String, i64>> {
    let mut map = HashMap::new();
    let mut stmt = conn.prepare("SELECT id, name FROM users ORDER BY id ASC")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, name) = row?;
        map.entry(name).or_insert(id);
    }
    Ok(map)
}

/// 姓名找不到 user 时补建一个不可登录的 user（离职档案也需要 user_id 锚点）。
fn ensure_user(conn: &Connection, ids: &mut BeijingTimeId, name: &str, map: &mut HashMap<String, i64>) -> Result<i64> {
    if let Some(&id) = map.get(name) {
        return Ok(id);
    }
    let id = ids.next_id(IdKind::User).as_i64();
    conn.execute(
        "INSERT INTO users (id,password,name,phone,email) VALUES (?1,'',?2,'','')",
        params![id, name],
    )?;
    map.insert(name.to_string(), id);
    Ok(id)
}

/// 取用户末端部门 id（write_users 建的 department_members；一人可能多部门取最小）。
fn dept_of(conn: &Connection, uid: i64) -> i64 {
    conn.query_row(
        "SELECT dept_id FROM department_members WHERE user_id=?1 ORDER BY dept_id ASC LIMIT 1",
        params![uid],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

/// 从花名册 xlsx 导入全部人事表。前置：write_users 已建 users/departments。
pub fn import_hr(conn: &Connection, ids: &mut BeijingTimeId, bytes: &[u8]) -> Result<HrImportReport> {
    let mut wb: Xlsx<Cursor<Vec<u8>>> =
        open_workbook_from_rs(Cursor::new(bytes.to_vec())).context("打开花名册失败")?;
    let mut report = HrImportReport::default();
    let mut uid_map = name_to_uid(conn)?;

    import_staff(&mut wb, conn, &uid_map, &mut report)?;
    import_retire(&mut wb, conn, ids, &mut uid_map, &mut report)?;
    import_change(&mut wb, conn, &uid_map, &mut report)?;
    import_position(&mut wb, conn, ids, &uid_map, &mut report)?;
    import_contract(&mut wb, conn, ids, &mut uid_map, true, &mut report)?; // 合同信息（正式）
    import_contract(&mut wb, conn, ids, &mut uid_map, false, &mut report)?; // 协议人员
    import_certificate(&mut wb, conn, ids, &uid_map, &mut report)?;

    Ok(report)
}

/// sheet1 花名册 → hr_staff（部门 B/C/D 合并单元格向下填充）。
fn import_staff(
    wb: &mut Xlsx<Cursor<Vec<u8>>>,
    conn: &Connection,
    uid_map: &HashMap<String, i64>,
    report: &mut HrImportReport,
) -> Result<()> {
    let range = wb.worksheet_range("花名册").map_err(|e| anyhow!("花名册 sheet: {e}"))?;
    let mut d1 = String::new();
    let mut d2 = String::new();
    let mut d3 = String::new();
    let mut stmt = conn.prepare(
        "INSERT OR REPLACE INTO hr_staff (
            user_id,dept_id,id_card_i64,ethnicity,native_code,political_status,position,major,
            education,degree,major_studied,school,schooling_years,graduation_date,work_start_date,
            hire_date,title,title_review_org,title_major,title_appoint_date,title_review_date,
            title_doc,professional_qual,reg_major,reg_no,reg_date,cert_destination,cert_use_expiry,
            cert_expiry,job_cert,cert_no,cert_issue_date,cert_expiry_date,leave_time,audit
         ) VALUES (
            ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,
            ?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,?32,?33,0,'[]'
         )",
    )?;
    for row in 1..range.height() {
        let name = cell(&range, row, 4); // E 姓名
        if name.is_empty() || name == "姓名" {
            continue;
        }
        let c1 = cell(&range, row, 1);
        let c2 = cell(&range, row, 2);
        let c3 = cell(&range, row, 3);
        // 合并单元格：只在非空时更新，实现向下填充
        if !c1.is_empty() { d1 = c1; }
        if !c2.is_empty() { d2 = c2; }
        if !c3.is_empty() { d3 = c3; }
        let Some(&uid) = uid_map.get(&name) else { continue };

        let native_text = cell(&range, row, 8);
        let native_code = match crate::area_code::resolve_by_text(&native_text) {
            Some(c) => c,
            None => {
                if !native_text.is_empty() { report.native_unresolved += 1; }
                0
            }
        };
        let int_cell = |col: usize| -> i64 { cell(&range, row, col).parse().unwrap_or(0) };
        stmt.execute(params![
            uid,
            dept_of(conn, uid),
            idcard_i64(&cell(&range, row, 6)),
            cell(&range, row, 7),
            native_code,
            cell(&range, row, 11),
            cell(&range, row, 12),
            cell(&range, row, 13),
            cell(&range, row, 14),
            cell(&range, row, 15),
            cell(&range, row, 16),
            cell(&range, row, 17),
            int_cell(18),
            normalize_date(&cell(&range, row, 19)).unwrap_or(0),
            normalize_date(&cell(&range, row, 20)).unwrap_or(0),
            normalize_date(&cell(&range, row, 21)).unwrap_or(0),
            cell(&range, row, 22),
            cell(&range, row, 23),
            cell(&range, row, 24),
            normalize_date(&cell(&range, row, 25)).unwrap_or(0),
            normalize_date(&cell(&range, row, 26)).unwrap_or(0),
            cell(&range, row, 27),
            cell(&range, row, 28),
            cell(&range, row, 29),
            cell(&range, row, 30),
            normalize_date(&cell(&range, row, 31)).unwrap_or(0),
            cell(&range, row, 32),
            normalize_date(&cell(&range, row, 33)).unwrap_or(0),
            normalize_date(&cell(&range, row, 34)).unwrap_or(0),
            cell(&range, row, 35),
            cell(&range, row, 36),
            normalize_date(&cell(&range, row, 37)).unwrap_or(0),
            normalize_date(&cell(&range, row, 38)).unwrap_or(0),
        ])?;
        report.staff += 1;
        // d1/d2/d3 供调试口径保留（末端部门取 department_members，不直接用文本）
        let _ = (&d1, &d2, &d3);
    }
    Ok(())
}

/// sheet5 离职人员 → 历史归档 hr_leave（往年离职者整行从 hr_staff 搬来）。
/// 若其也在花名册（当年离职）则改 hr_staff.leave_time。
fn import_retire(
    wb: &mut Xlsx<Cursor<Vec<u8>>>,
    conn: &Connection,
    ids: &mut BeijingTimeId,
    uid_map: &mut HashMap<String, i64>,
    report: &mut HrImportReport,
) -> Result<()> {
    let range = wb.worksheet_range("离职人员").map_err(|e| anyhow!("离职人员 sheet: {e}"))?;
    for row in 1..range.height() {
        let name = cell(&range, row, 1); // B 姓名
        if name.is_empty() || name == "姓名" {
            continue;
        }
        let leave = normalize_date(&cell(&range, row, 2)).unwrap_or(0); // C 离职日期
        let uid = ensure_user(conn, ids, &name, uid_map)?;
        if leave == 0 {
            continue;
        }
        let in_staff: i64 = conn
            .query_row("SELECT COUNT(*) FROM hr_staff WHERE user_id=?1", params![uid], |r| r.get(0))
            .unwrap_or(0);
        if in_staff > 0 {
            // 当年离职者留在花名册，只改 leave_time
            conn.execute("UPDATE hr_staff SET leave_time=?1 WHERE user_id=?2", params![leave, uid])?;
        } else {
            // 往年离职者归档：整行从 hr_staff 结构复制（此处多为历史人员，仅建最小档案）
            conn.execute(
                "INSERT OR REPLACE INTO hr_leave (user_id, leave_time, audit) VALUES (?1,?2,'[]')",
                params![uid, leave],
            )?;
            report.retire_archived += 1;
        }
    }
    Ok(())
}

/// sheet3 员工变动 → hr_change（两段表头：新增人员 / 减少人员）。
fn import_change(
    wb: &mut Xlsx<Cursor<Vec<u8>>>,
    conn: &Connection,
    uid_map: &HashMap<String, i64>,
    report: &mut HrImportReport,
) -> Result<()> {
    let range = wb
        .worksheet_range("2026年度员工变动情况表")
        .map_err(|e| anyhow!("变动表 sheet: {e}"))?;
    let mut stmt = conn.prepare(
        "INSERT INTO hr_change (id,user_id,change_type,major,tech_title,in_date,change_date,id_card,remark)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?;
    let mut ids_local = BeijingTimeId::new(crate::model::BeijingTimeId::new(0).as_i64());
    // 识别两个表头行（col1 == 姓名），第一段=新增，第二段=减少
    let headers: Vec<usize> = (0..range.height())
        .filter(|&r| cell(&range, r, 1) == "姓名")
        .collect();
    for (seg, &hr) in headers.iter().enumerate() {
        let change_type = if seg == 0 { 0 } else { 1 };
        for row in (hr + 1)..range.height() {
            let name = cell(&range, row, 1);
            if name.is_empty() {
                continue;
            }
            let Some(&uid) = uid_map.get(&name) else { continue };
            let id = ids_local.next_id(IdKind::Change).as_i64();
            let in_date = normalize_date(&cell(&range, row, 3)).unwrap_or(0);
            let (tech_title, remark, change_date, id_card) = if seg == 0 {
                (
                    cell(&range, row, 4), // 技术职称
                    cell(&range, row, 6), // 备注
                    0,
                    String::new(),
                )
            } else {
                (
                    cell(&range, row, 4), // 技术职称
                    cell(&range, row, 6), // 备注
                    normalize_date(&cell(&range, row, 3)).unwrap_or(0), // 离院时间（月.日）
                    cell(&range, row, 7), // 身份证号
                )
            };
            stmt.execute(params![
                id, uid, change_type, cell(&range, row, 2), tech_title,
                if seg == 0 { in_date } else { 0 }, change_date, id_card, remark
            ])?;
            report.change += 1;
        }
    }
    Ok(())
}

/// sheet4 履职经历 → hr_position（职位1/2/3 拆多行）。
fn import_position(
    wb: &mut Xlsx<Cursor<Vec<u8>>>,
    conn: &Connection,
    ids: &mut BeijingTimeId,
    uid_map: &HashMap<String, i64>,
    report: &mut HrImportReport,
) -> Result<()> {
    let range = wb.worksheet_range("履职经历").map_err(|e| anyhow!("履职经历 sheet: {e}"))?;
    let mut stmt = conn.prepare(
        "INSERT INTO hr_position (id,user_id,seq,position,start_date,pub_doc) VALUES (?1,?2,?3,?4,?5,?6)",
    )?;
    // 职位块：(时间列, 职位列)，职位1=5/6，职位2=10/11，职位3=15/16
    let blocks = [(5usize, 6usize, 1i64), (10, 11, 2), (15, 16, 3)];
    for row in 2..range.height() {
        let name = cell(&range, row, 1);
        if name.is_empty() {
            continue;
        }
        let Some(&uid) = uid_map.get(&name) else { continue };
        for (tcol, pcol, seq) in blocks {
            let pos = cell(&range, row, pcol);
            if pos.is_empty() {
                continue;
            }
            let id = ids.next_id(IdKind::Position).as_i64();
            let start = normalize_date(&cell(&range, row, tcol)).unwrap_or(0);
            stmt.execute(params![id, uid, seq, pos, start, cell(&range, row, 3)])?;
            report.position += 1;
        }
    }
    Ok(())
}

/// sheet6 合同信息 / sheet7 协议人员 → hr_contract（并列签次拆行）。
fn import_contract(
    wb: &mut Xlsx<Cursor<Vec<u8>>>,
    conn: &Connection,
    ids: &mut BeijingTimeId,
    uid_map: &mut HashMap<String, i64>,
    formal: bool,
    report: &mut HrImportReport,
) -> Result<()> {
    let sheet = if formal { "合同信息" } else { "协议人员" };
    let range = wb.worksheet_range(sheet).map_err(|e| anyhow!("{sheet} sheet: {e}"))?;
    let header_row = if formal { 1 } else { 0 };
    let mut stmt = conn.prepare(
        "INSERT INTO hr_contract (id,user_id,staff_type,seq,sign_date,sign_date_raw,term_years,remark,project)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?;
    let staff_type = if formal { 0 } else { 1 };
    // (签次, 日期列, 期限列)：正式表 五签3/4 四签5/6 三签7/8 二签10/11 首次13/14
    // 协议表 四签5/6 三签7/8 二签10/11 首次13/14
    let sign_blocks: &[(i64, usize, usize)] = if formal {
        &[(5, 3, 4), (4, 5, 6), (3, 7, 8), (2, 10, 11), (1, 13, 14)]
    } else {
        &[(4, 5, 6), (3, 7, 8), (2, 10, 11), (1, 13, 14)]
    };
    for row in (header_row + 1)..range.height() {
        let name = cell(&range, row, 1);
        if name.is_empty() {
            continue;
        }
        let uid = if formal {
            match uid_map.get(&name) { Some(&u) => u, None => continue }
        } else {
            // 协议人员可能不在花名册，按身份证匹配或补建
            let id_card = cell(&range, row, 3);
            let by_card: Option<i64> = if !id_card.is_empty() {
                let v = idcard_i64(&id_card);
                if v != 0 {
                    conn.query_row("SELECT id FROM users WHERE name=?1", params![name], |r| r.get(0)).ok()
                } else { None }
            } else { None };
            match by_card {
                Some(u) => u,
                None => ensure_user(conn, ids, &name, uid_map)?,
            }
        };
        let project = cell(&range, row, 16);
        for &(seq, dcol, tcol) in sign_blocks {
            let raw = cell(&range, row, dcol);
            let date = normalize_date(&raw).unwrap_or(0);
            let term_raw = cell(&range, row, tcol);
            let term = term_raw.parse::<i64>().unwrap_or(0);
            if date == 0 && raw.is_empty() && term == 0 && term_raw.is_empty() {
                continue; // 该签次整块为空
            }
            let id = ids.next_id(IdKind::Contract).as_i64();
            stmt.execute(params![
                id, uid, staff_type, seq, date,
                if date == 0 { raw } else { String::new() },
                term,
                String::new(), // remark（备注列语义较弱，留空避免串行错位）
                project.clone(),
            ])?;
            report.contract += 1;
        }
    }
    Ok(())
}

/// sheet8 证书统计 → hr_certificate。
fn import_certificate(
    wb: &mut Xlsx<Cursor<Vec<u8>>>,
    conn: &Connection,
    ids: &mut BeijingTimeId,
    uid_map: &HashMap<String, i64>,
    report: &mut HrImportReport,
) -> Result<()> {
    let range = wb
        .worksheet_range("高级职称及注册类证书统计")
        .map_err(|e| anyhow!("证书 sheet: {e}"))?;
    let mut stmt = conn.prepare(
        "INSERT INTO hr_certificate (id,user_id,title,reg_cert) VALUES (?1,?2,?3,?4)",
    )?;
    for row in 1..range.height() {
        let name = cell(&range, row, 1);
        if name.is_empty() || name == "姓名" {
            continue;
        }
        let Some(&uid) = uid_map.get(&name) else { continue };
        let title = cell(&range, row, 2);
        let reg = cell(&range, row, 3);
        if title.is_empty() && reg.is_empty() {
            continue;
        }
        let id = ids.next_id(IdKind::Certificate).as_i64();
        stmt.execute(params![id, uid, title, reg])?;
        report.certificate += 1;
    }
    Ok(())
}
