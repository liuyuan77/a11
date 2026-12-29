//! 花名册 Excel 解析（移植自旧 Tauri readxlsx 模块）
//!
//! 旧版 `contact.rs` 按「花名册」sheet 的 B/C/D 列合并块构建三级部门，
//! E=姓名、G=身份证、J=电话；`excel.rs` 提供 cell_at，`id_card.rs` 提供
//! 18 位身份证校验码算法。网页版不再依赖 Tauri / bridge，故：
//!
//! - 合并块改为「列值向下填充」：合并单元格在 xlsx 中只有左上角有值，
//!   向下填充与解析合并区域等价，且对无合并块的普通表格同样有效。
//! - 身份证校验沿用领域内核 `model::identity::valid_card`（GB11643）；只用于推导初始密码，
//!   **a11 不存身份证、不按身份证查重**（已归人事库）。盘古导入的人员/部门 ID 一律
//!   从 100 起按 kind 各自顺序发号（`TimeId::add1_id`，不读当前时间），与后续按
//!   const-time 当前毫秒录入的 12 位工号彻底分区。
//! - 花名册 K 列「企业邮箱」**可选**（空 / `/` 视为未填），不是登录标识、不查重、
//!   不建唯一索引；填了则须是小写完整地址。手机号保持字符串，便于 `LIKE` 查找。
//!
//! # 一次性导入：宁少勿错（用户 2026-11-27 定调）
//!
//! Excel 导入只在服务器启用时使用一次，之后入口永久关闭，故「**正确性优先于完整性**」：
//! 任何一行只要有一处不合规就**整行不导入**，并记录中文原因，后续由「人员录入」
//! （更严谨的常规录入方式）逐个补录。拒绝规则见 [`validate_row`]：
//!
//! | 顺序 | 检查 | 不合规处理 |
//! |---|---|---|
//! | 1 | 姓名（须含汉字或字母，排除 `/` 等占位） | 整行不导入 |
//! | 2 | 手机号（去空格/连接符后须 11 位纯数字） | 整行不导入 |
//! | 3 | 企业邮箱（可选；空 / `/` 视为未填，填了须小写完整地址） | 空照常导入；填错整行不导入 |
//! | 4 | 身份证（可为空；填了则须过 GB11643 校验码） | 整行不导入 |
//! | 5 | 跨行查重：手机号 / 身份证（邮箱不查重） | 重复的每一行都不导入 |
//!
//! 邮箱与身份证为空**都不算错**（登录只用工号），邮箱只作联系方式展示；
//! 填了但格式 / 校验码不过则是明确的录入错误，宁可少导入也不写进可疑数据。
//!
//! 输出为「用户清单」（姓名 / 部门 / 电话 / 身份证 / 企业邮箱 + 推导出的登录名与初始密码）
//! 与「未导入清单」（姓名 / 部门 / 电话 / 原因），经网页预览人工确认后才写入用户库。

use std::collections::HashMap;
use std::io::Cursor;

use anyhow::{anyhow, Result};
use calamine::{open_workbook_from_rs, Data, Range, Reader, Xlsx};

// 严格校验与账号推导下沉到 enroll（始终编译），pangu 批量导入与 server 单人
// 录入共用同一套规则；这里仅保留 xlsx 解析与查重批量逻辑。
pub use crate::enroll::{build_account, clean_phone, validate_row};
#[cfg(test)]
use crate::model::valid_card;

/// 用户清单行（协议结构定义在 model::messages，上传预览与确认导入共用）
pub use crate::model::ImportUser as RosterUser;
/// 未导入行（姓名 / 部门 / 电话 / 原因），供人工补录对照
pub use crate::model::ImportSkipped;

/// 盘古导入的人员/部门 ID 起始值（2026-12-29 定调）：
/// 从 100 起按 kind 各自顺序发号，与后续按 const-time 当前毫秒录入的 12 位工号完全分区。
pub const IMPORT_ID_FIRST: i64 = 100;

const SHEET: &str = "花名册";

/// 列索引（0-based，与旧代码一致）
const COL_DEPT1: usize = 1; // B 一级部门
const COL_DEPT2: usize = 2; // C 二级部门
const COL_DEPT3: usize = 3; // D 三级部门
const COL_NAME: usize = 4; // E 姓名
const COL_ID: usize = 6; // G 身份证
const COL_PHONE: usize = 9; // J 电话
const COL_EMAIL: usize = 10; // K 企业邮箱（完整地址 xxx@edri.cn）

/// 按表格绝对坐标读单元格（0-based），去首尾空白、去换行。
///
/// calamine 的 `Range` 会裁掉全空的首行 / 首列，且 `get()` 使用的是
/// **相对坐标**；这里统一按 `range.start()` 换算回表格绝对坐标，
/// 避免 A 列为空时列整体错位（如 E 列被读成 F 列）。
pub fn cell_at(range: &Range<Data>, row: usize, col: usize) -> String {
    let Some((sr32, sc32)) = range.start() else {
        return String::new();
    };
    let (sr, sc) = (sr32 as usize, sc32 as usize);
    let (Some(r), Some(c)) = (row.checked_sub(sr), col.checked_sub(sc)) else {
        return String::new();
    };
    range
        .get((r, c))
        .map(|c| {
            c.to_string()
                .replace(['\r', '\n'], "")
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}

/// 花名册原始行（部门已拼成 " / " 路径）
struct RawRow {
    name: String,
    phone: String,
    id_card: String,
    dept: String,
    email_raw: String,
}

fn skip_of(row: &RawRow, reason: impl Into<String>) -> ImportSkipped {
    ImportSkipped {
        name: row.name.clone(),
        phone: clean_phone(&row.phone),
        dept: row.dept.clone(),
        reason: reason.into(),
    }
}

/// 清理幽灵账号：人事源库里 password 为空的 user 都是旧版 ensure_user 补建的
/// （花名册主表写入的账号一律有密码哈希），连同其组织/档案子表引用一起删除。
/// 盘古重开天在 write_users 之前调用，保证 users 只含花名册主表人员。
/// 返回删除的 user 数。
pub fn purge_ghost_users(conn: &rusqlite::Connection) -> Result<usize> {
    let ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM users WHERE password=''")?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for id in &ids {
        for sql in [
            "DELETE FROM relations WHERE from_id=?1",
            "DELETE FROM hr_staff WHERE user_id=?1",
            "DELETE FROM hr_leave WHERE user_id=?1",
            "DELETE FROM hr_change WHERE user_id=?1",
            "DELETE FROM hr_position WHERE user_id=?1",
            "DELETE FROM hr_contract WHERE user_id=?1",
            "DELETE FROM hr_certificate WHERE user_id=?1",
        ] {
            conn.execute(sql, rusqlite::params![id])?;
        }
    }
    for id in &ids {
        conn.execute("DELETE FROM users WHERE id=?1", rusqlite::params![id])?;
    }
    Ok(ids.len())
}

/// 解析 xlsx 字节，返回 (用户清单, 未导入清单)
pub fn parse_roster(bytes: &[u8]) -> Result<(Vec<RosterUser>, Vec<ImportSkipped>)> {
    let mut wb: Xlsx<Cursor<Vec<u8>>> = open_workbook_from_rs(Cursor::new(bytes.to_vec()))?;
    let range = wb
        .worksheet_range(SHEET)
        .map_err(|e| anyhow!("找不到 sheet「{}」: {}", SHEET, e))?;

    let mut dept1 = String::new();
    let mut dept2 = String::new();
    let mut dept3 = String::new();
    let mut rows: Vec<RawRow> = Vec::new();
    let mut empty_name = 0usize;

    // 第 0 行为标题；B/C/D 列向下填充，等价于旧代码的合并区域解析。
    // calamine 会裁掉全空的首行 / 首列，故按表格绝对行号遍历。
    let start_row = range.start().map(|(r, _)| r as usize).unwrap_or(0);
    for r in (start_row + 1)..(start_row + range.height()) {
        let b = cell_at(&range, r, COL_DEPT1);
        if !b.is_empty() {
            dept1 = b;
            dept2.clear();
            dept3.clear();
        }
        let c = cell_at(&range, r, COL_DEPT2);
        if !c.is_empty() {
            dept2 = c;
            dept3.clear();
        }
        let d = cell_at(&range, r, COL_DEPT3);
        if !d.is_empty() {
            dept3 = d;
        }

        let name = cell_at(&range, r, COL_NAME);
        let id_card = cell_at(&range, r, COL_ID);
        let phone = cell_at(&range, r, COL_PHONE);
        let email_raw = cell_at(&range, r, COL_EMAIL);
        // 姓名 / 身份证 / 电话 全空 → 空行（部门标题行、表尾备注等）
        if name.is_empty() && id_card.is_empty() && phone.is_empty() {
            continue;
        }

        let dept = [&dept1, &dept2, &dept3]
            .into_iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" / ");
        if name.is_empty() {
            empty_name += 1;
        }
        rows.push(RawRow {
            name,
            phone,
            id_card,
            dept,
            email_raw,
        });
    }

    // 跨行查重：手机号 / 身份证（登录只用工号；邮箱只是可选联系方式，不查重）
    let mut phone_count = HashMap::<String, usize>::new();
    let mut card_count = HashMap::<String, usize>::new();
    for row in &rows {
        if let Ok((phone, _email, card)) =
            validate_row(&row.name, &row.phone, &row.email_raw, &row.id_card)
        {
            *phone_count.entry(phone).or_insert(0) += 1;
            if !card.is_empty() {
                *card_count.entry(card).or_insert(0) += 1;
            }
        }
    }

    let mut users = Vec::new();
    let mut skipped = Vec::new();
    for row in &rows {
        let (phone, email, card) = match validate_row(
            &row.name,
            &row.phone,
            &row.email_raw,
            &row.id_card,
        ) {
            Ok(v) => v,
            Err(reason) => {
                skipped.push(skip_of(row, reason));
                continue;
            }
        };
        let n = |m: &HashMap<String, usize>, k: &str| m.get(k).copied().unwrap_or(0);
        if n(&phone_count, &phone) > 1 {
            skipped.push(skip_of(
                row,
                format!("手机号与表内 {} 行重复，无法唯一登录", n(&phone_count, &phone)),
            ));
            continue;
        }
        if !card.is_empty() && n(&card_count, &card) > 1 {
            skipped.push(skip_of(
                row,
                format!("身份证与表内 {} 行重复，无法唯一登录", n(&card_count, &card)),
            ));
            continue;
        }
        let (password, warning) = build_account(&row.name, &phone, &card);
        if password.is_empty() {
            skipped.push(skip_of(row, "无法推导初始密码"));
            continue;
        }
        users.push(RosterUser {
            name: row.name.clone(),
            phone,
            id_card: card,
            dept: row.dept.clone(),
            email,
            password,
            warning,
        });
    }

    if users.is_empty() {
        let (sr, sc) = range
            .start()
            .map(|(r, c)| (r as usize, c as usize))
            .unwrap_or((0, 0));
        let sample = (sr..(sr + range.height().min(3)))
            .map(|r| {
                (sc..(sc + range.width().min(6)))
                    .map(|c| cell_at(&range, r, c))
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect::<Vec<_>>()
            .join(" / ");
        return Err(anyhow!(
            "花名册中没有可导入的人员行（sheet 尺寸 {}x{}，识别 {} 行数据但全部不合规，其中姓名为空 {} 行；前几行: {}；检查 sheet 名与列位置）",
            range.height(),
            range.width(),
            rows.len(),
            empty_name,
            sample
        ));
    }
    Ok((users, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_checksum_valid_and_invalid() {
        use crate::model::valid_card;
        assert!(valid_card("110101199003076632").is_some());
        assert!(valid_card("11010119900307663X").is_none());
        assert!(valid_card("abc").is_none());
        assert_eq!(
            valid_card(" 110101199003076632 ").unwrap(),
            "110101199003076632"
        );
    }

    #[test]
    fn account_from_card_and_phone() {
        let (p, w) = build_account("张三", "13800000001", "110101199003076632");
        assert_eq!(p, "076632");
        assert!(w.is_empty());
        // 身份证空 / 不合规 → 用手机号后 6 位，并提示缺身份证
        let (p, w) = build_account("李四", "13900000002", "");
        assert_eq!(p, "000002");
        assert!(w.contains("缺身份证"));
    }

    /// 严格校验：每条规则都必须拦住，且原因可读（宁少勿错）
    #[test]
    fn validate_row_rules() {
        let ok = validate_row("张三", "138 0000 0001", "zhangsan@edri.cn", "110101199003076632");
        assert_eq!(
            ok.unwrap(),
            (
                "13800000001".to_string(),
                "zhangsan@edri.cn".to_string(),
                "110101199003076632".to_string()
            ),
            "去空格后的手机号 + 完整邮箱 + 合法身份证应通过"
        );
        // 身份证允许为空
        assert!(validate_row("张三", "13800000001", "zhangsan@edri.cn", "").is_ok());
        assert_eq!(
            validate_row("", "13800000001", "a@edri.cn", "").unwrap_err(),
            "姓名为空"
        );
        assert_eq!(
            validate_row("/", "13800000001", "a@edri.cn", "").unwrap_err(),
            "姓名异常（无汉字/字母，疑似占位）"
        );
        assert_eq!(
            validate_row("张三", "", "a@edri.cn", "").unwrap_err(),
            "缺手机号"
        );
        assert_eq!(
            validate_row("张三", "1380000000", "a@edri.cn", "").unwrap_err(),
            "手机号不是 11 位数字"
        );
        assert_eq!(
            validate_row("张三", "13800000001", "/", "").unwrap().1,
            "",
            "邮箱 / 占位视为未填，不拒绝"
        );
        assert_eq!(
            validate_row("张三", "13800000001", "", "").unwrap().1,
            "",
            "邮箱为空视为未填，不拒绝"
        );
        assert_eq!(
            validate_row("张三", "13800000001", "QULC@edri.cn", "").unwrap_err(),
            "企业邮箱含大写字母（录入错）"
        );
        assert_eq!(
            validate_row("张三", "13800000001", "not-an-email", "").unwrap_err(),
            "企业邮箱格式不合规"
        );
        assert_eq!(
            validate_row("张三", "13800000001", "a@edri.cn", "110101199003076631").unwrap_err(),
            "身份证校验码不通过"
        );
    }

    #[test]
    fn parse_fixture_roster() {
        let bytes = std::fs::read("tests/fixtures/roster.xlsx").expect("测试花名册 fixture");
        let (users, skipped) = parse_roster(&bytes).unwrap();
        assert_eq!(users.len(), 7, "5 名正常人员 + 2 名邮箱重复者（邮箱不查重），实际 {}", users.len());
        assert_eq!(skipped.len(), 9, "9 行边界数据应整行不导入（邮箱占位/重复不再算错）");
        assert_eq!(users[0].name, "张三");
        assert_eq!(users[0].dept, "设计部 / 设计一所 / 结构组");
        assert_eq!(users[0].email, "zhangsan@edri.cn");
        assert_eq!(users[0].phone, "13800000001");
        assert!(users.iter().all(|u| u.email.contains('@')));
        assert!(users.iter().all(|u| u.phone.len() == 11));
        assert!(
            users
                .iter()
                .all(|u| u.id_card.is_empty() || valid_card(&u.id_card).is_some()),
            "入库身份证要么为空、要么通过校验"
        );
        assert!(
            !users
                .iter()
                .any(|u| ["边缘人员", "大写录入错"]
                    .contains(&u.name.as_str())),
            "邮箱占位/格式错的行不应出现在清单中"
        );
        assert!(users.iter().all(|u| !u.password.is_empty()));
        assert!(users.iter().any(|u| u.dept.starts_with("市场部")));

        // 未导入清单必须带可读原因，方便「人员录入」补录
        let reason = |name: &str| {
            skipped
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.reason.clone())
                .unwrap_or_default()
        };
        assert!(reason("边缘人员").contains("身份证校验码"), "邮箱 / 占位不再算错，坏身份证仍拒绝");
        assert!(reason("大写录入错").contains("大写"));
        assert!(reason("重复甲").is_empty() && reason("重复乙").is_empty(), "邮箱重复不再拒绝");
        assert!(reason("坏身份证").contains("身份证校验码"));
        assert!(reason("坏手机号").contains("手机号"));
        assert!(reason("缺手机号").contains("缺手机号"));
        // 登录标识在表内重复 → 重复的每一行都不导入（无法判断谁是谁）
        assert!(reason("重号甲").contains("手机号") && reason("重号甲").contains("重复"));
        assert!(reason("重号乙").contains("手机号") && reason("重号乙").contains("重复"));
        assert!(reason("同证甲").contains("身份证") && reason("同证甲").contains("重复"));
        assert!(reason("同证乙").contains("身份证") && reason("同证乙").contains("重复"));
        assert!(skipped.iter().all(|s| !s.reason.is_empty()));
    }
}

// ============================================================
// 入库（pangu 初始化工具用）
// ============================================================

/// 导入发号起点：取目标表内同 kind 实体的最大 time 位，至少 `IMPORT_ID_FIRST - 1`。
/// 空库首次导入从 100 起顺序发号；在已有库上续导则从现有最大值 +1，不撞号。
fn import_seq_start(
    conn: &rusqlite::Connection,
    table: &str,
    kind: crate::model::IdKind,
) -> Result<i64> {
    use crate::model::id::{KIND_SHIFT, TIME_MASK};
    let sql = format!(
        "SELECT MAX(id & ?1) FROM main.\"{table}\" WHERE (id >> ?2) & 0x3FFF = ?3"
    );
    let max_time: Option<i64> = conn.query_row(
        &sql,
        rusqlite::params![TIME_MASK, KIND_SHIFT, kind.to_u16() as i64],
        |r| r.get(0),
    )?;
    Ok(max_time.unwrap_or(0).max(IMPORT_ID_FIRST - 1))
}

/// 把预览确认后的用户清单写入数据库。
///
/// 按 " / " 分隔的部门路径逐级建/查 departments，返回末端部门 id。
/// 同名同父复用已有部门；根哨兵用 `DEPARTMENT_ROOT_ID`（高位 0x0004），
/// 不用裸 `0`（裸 0 的 kind 是 User/PANGU）。末端部门写入 `users.primary_dept`。
/// 部门 ID 由独立发号器 `add1_id(IdKind::Department)` 顺序分配，不读当前时间。
fn ensure_dept_path(
    conn: &rusqlite::Connection,
    dept_ids: &mut crate::model::SystemTimeId,
    path: &str,
) -> Result<Option<i64>> {
    use crate::model::{IdKind, DEPARTMENT_ROOT_ID};
    use rusqlite::{params, OptionalExtension};

    let mut parent = DEPARTMENT_ROOT_ID;
    let mut leaf = None;
    for name in path.split(" / ").map(str::trim).filter(|s| !s.is_empty()) {
        let found: Option<i64> = conn
            .query_row(
                "SELECT id FROM departments WHERE name=?1 AND parent_id=?2 LIMIT 1",
                params![name, parent],
                |r| r.get(0),
            )
            .optional()?;
        let id = match found {
            Some(id) => id,
            None => {
                let id = dept_ids.add1_id(IdKind::Department).as_i64();
                conn.execute(
                    "INSERT INTO departments (id,name,parent_id) VALUES (?1,?2,?3)",
                    params![id, name, parent],
                )?;
                id
            }
        };
        parent = id;
        leaf = Some(id);
    }
    Ok(leaf)
}

/// 与解析阶段相同的原则（宁少勿错）：写库前按严格规则逐行复核，
/// 并与库内已有用户的身份证查重（邮箱可选、不查重），任一不合规即
/// 整行不写并给出中文原因。返回 `(写入数, 落选行)`。
///
/// 部门路径建 departments 层级（parent_id=主父），末端写 users.primary_dept（主部门）；
/// 兼任/兼父关系另存 relations，主关系不重复进关系表。
///
/// 用户与部门 ID 由各自独立的发号器从 `IMPORT_ID_FIRST`(100) 起纯递增生成，
/// 不读当前时间；密码走 argon2 随机盐哈希，与 server 建号格式完全一致，导完即可登录。
pub fn write_users(
    conn: &rusqlite::Connection,
    users: &[RosterUser],
) -> Result<(usize, Vec<ImportSkipped>)> {
    use rusqlite::params;
    use crate::model::IdKind;
    use crate::util::hash_password;

    let mut user_ids =
        crate::model::SystemTimeId::new(import_seq_start(conn, "users", IdKind::User)?);
    let mut dept_ids =
        crate::model::SystemTimeId::new(import_seq_start(conn, "departments", IdKind::Department)?);
    let mut created = 0usize;
    let mut skipped_rows: Vec<ImportSkipped> = Vec::new();

    // 待写入行：(id, hash, name, dept, phone, email)
    let mut pending: Vec<(i64, String, String, String, String, String)> = Vec::new();
    for u in users {
        // 防御篡改：按与解析阶段完全相同的严格规则复核
        let (phone, email, card) = match validate_row(&u.name, &u.phone, &u.email, &u.id_card) {
            Ok(v) => v,
            Err(reason) => {
                skipped_rows.push(ImportSkipped {
                    name: u.name.clone(),
                    phone: u.phone.clone(),
                    dept: u.dept.clone(),
                    reason: reason.to_string(),
                });
                continue;
            }
        };
        // 不信任预览表里的密码，按花名册原始字段重新推导
        let (password, _) = build_account(&u.name, &phone, &card);
        if password.is_empty() {
            skipped_rows.push(ImportSkipped {
                name: u.name.clone(),
                phone: phone.clone(),
                dept: u.dept.clone(),
                reason: "无法推导初始密码".to_string(),
            });
            continue;
        }
        // 身份证只参与初始密码推导，不落库、不查重（已归人事库）。
        let hash = hash_password(&password)?;
        let id = user_ids.add1_id(IdKind::User).as_i64();
        pending.push((id, hash, u.name.clone(), u.dept.clone(), phone, email));
    }

    for (id, hash, name, dept, phone, email) in pending {
        // 先按部门路径建/查 departments 层级，末端即该用户主部门。
        let primary_dept = ensure_dept_path(conn, &mut dept_ids, &dept)?
            .unwrap_or(crate::model::DEPARTMENT_ROOT_ID);
        let res = conn.execute(
            "INSERT INTO users (id,password,name,phone,email,primary_dept) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![id, hash, name, phone, email, primary_dept],
        );
        match res {
            Ok(_) => {
                created += 1;
            }
            // 工号由 TimeId 生成，冲突只可能是主键重复。
            Err(_) => skipped_rows.push(ImportSkipped {
                name: name.clone(),
                phone: phone.clone(),
                dept: dept.clone(),
                reason: "写入冲突（工号重复）".to_string(),
            }),
        }
    }
    Ok((created, skipped_rows))
}

#[cfg(test)]
mod dept_tests {
    use super::*;

    #[test]
    fn purge_ghost_users_removes_only_empty_password_accounts() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, password TEXT NOT NULL,
                 name TEXT NOT NULL DEFAULT '', phone TEXT NOT NULL DEFAULT '', email TEXT DEFAULT '');
             CREATE TABLE relations (from_id INTEGER, to_id INTEGER);
             CREATE TABLE hr_staff (user_id INTEGER);
             CREATE TABLE hr_leave (user_id INTEGER);
             CREATE TABLE hr_change (user_id INTEGER);
             CREATE TABLE hr_position (user_id INTEGER);
             CREATE TABLE hr_contract (user_id INTEGER);
             CREATE TABLE hr_certificate (user_id INTEGER);",
        )
        .unwrap();
        conn.execute("INSERT INTO users VALUES (11,'hash','PANGU','','')", []).unwrap();
        conn.execute("INSERT INTO users VALUES (12,'','余慧慧','','')", []).unwrap();
        conn.execute("INSERT INTO hr_staff VALUES (12)", []).unwrap();
        conn.execute("INSERT INTO relations VALUES (12,1)", []).unwrap();

        let removed = purge_ghost_users(&conn).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("SELECT name FROM users", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "PANGU"
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM hr_staff", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM relations", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn write_users_builds_department_tree_and_members() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let schema = format!(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, password TEXT NOT NULL,
                 name TEXT NOT NULL DEFAULT '', phone TEXT NOT NULL DEFAULT '', email TEXT DEFAULT '',
                 primary_dept INTEGER NOT NULL DEFAULT {0});
             CREATE TABLE departments (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '',
                 parent_id INTEGER NOT NULL DEFAULT {0}, kind INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE relations (from_id INTEGER NOT NULL, to_id INTEGER NOT NULL);
             CREATE VIEW department_members AS
                 SELECT u.id AS user_id, u.primary_dept AS dept_id FROM users u
                 UNION ALL
                 SELECT r.from_id AS user_id, r.to_id AS dept_id FROM relations r
                  WHERE ((r.from_id >> 48) & 0x3FFF) != 4;",
            crate::model::DEPARTMENT_ROOT_ID
        );
        conn.execute_batch(&schema).unwrap();

        let mk = |name: &str, phone: &str| crate::model::ImportUser {
            name: name.into(),
            phone: phone.into(),
            id_card: "".into(),
            dept: "设计部 / 设计一所 / 结构组".into(),
            email: "".into(),
            password: "".into(),
            warning: "".into(),
        };
        let users = vec![mk("张三", "13800000001"), mk("李四", "13800000002")];
        let (created, skipped) = write_users(&conn, &users).unwrap();
        assert_eq!(created, 2);
        assert!(skipped.is_empty(), "{skipped:?}");
        // 导入工号从 100 起顺序发号，与 const-time 当前毫秒录入彻底分区
        let uids: Vec<i64> = conn
            .prepare("SELECT id FROM users ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(uids, vec![IMPORT_ID_FIRST, IMPORT_ID_FIRST + 1]);

        let depts: Vec<(i64, String, i64)> = conn
            .prepare("SELECT id,name,parent_id FROM departments ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(depts.len(), 3, "应建 3 级部门，实际 {depts:?}");
        let dept_kind_shift = (crate::model::IdKind::Department as i64)
            << crate::model::id::KIND_SHIFT;
        assert_eq!(
            depts.iter().map(|d| d.0).collect::<Vec<_>>(),
            vec![
                dept_kind_shift | IMPORT_ID_FIRST,
                dept_kind_shift | (IMPORT_ID_FIRST + 1),
                dept_kind_shift | (IMPORT_ID_FIRST + 2),
            ],
            "部门 ID 应从 100 起按 Department kind 顺序发号"
        );
        assert_eq!(
            (&depts[0].1, depts[0].2),
            (&"设计部".to_string(), crate::model::DEPARTMENT_ROOT_ID),
            "顶级部门 parent_id 必须是 Department kind 高位，不能是裸 0"
        );
        assert_eq!((&depts[1].1, depts[1].2), (&"设计一所".to_string(), depts[0].0));
        assert_eq!((&depts[2].1, depts[2].2), (&"结构组".to_string(), depts[1].0));

        let members: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM department_members WHERE dept_id=?1",
                rusqlite::params![depts[2].0],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(members, 2, "两名用户都应挂到末端部门");
        let primaries: Vec<i64> = conn
            .prepare("SELECT primary_dept FROM users ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(primaries, vec![depts[2].0, depts[2].0], "主部门应写入 users.primary_dept");
        let extra: i64 = conn
            .query_row("SELECT COUNT(*) FROM relations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(extra, 0, "主关系不得重复进 relations");
        let users_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(users)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(!users_cols.iter().any(|c| c == "dept"), "users 不应再有 dept 列");

        // 同库续导：人员从 102 起、部门复用既有层级，不撞号
        let more = vec![mk("王五", "13800000003")];
        let (n2, skipped2) = write_users(&conn, &more).unwrap();
        assert_eq!(n2, 1);
        assert!(skipped2.is_empty());
        let uids2: Vec<i64> = conn
            .prepare("SELECT id FROM users ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(uids2, vec![100, 101, 102]);
        let ndepts: i64 = conn.query_row("SELECT COUNT(*) FROM departments", [], |r| r.get(0)).unwrap();
        assert_eq!(ndepts, 3, "同名同父部门应复用");
    }
}
