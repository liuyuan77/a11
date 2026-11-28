//! 花名册 Excel 解析（移植自旧 Tauri readxlsx 模块）
//!
//! 旧版 `contact.rs` 按「花名册」sheet 的 B/C/D 列合并块构建三级部门，
//! E=姓名、G=身份证、J=电话；`excel.rs` 提供 cell_at，`id_card.rs` 提供
//! 18 位身份证校验码算法。网页版不再依赖 Tauri / bridge，故：
//!
//! - 合并块改为「列值向下填充」：合并单元格在 xlsx 中只有左上角有值，
//!   向下填充与解析合并区域等价，且对无合并块的普通表格同样有效。
//! - 身份证校验沿用领域内核 `model::identity::valid_card`（GB11643）；压缩成 i64
//!   由服务端导入阶段用 `IdCard` 完成（62 位布局）。**压缩值仅作登录标识，不用于用户 ID**，
//!   用户 ID 一律由 `TimeId::next_id` / `add1_id` 生成。
//! - 花名册 K 列「企业邮箱」是**完整地址**（如 `wanglei2@edri.cn`），与姓名 / 手机号 /
//!   身份证号同为登录标识；手机号保持字符串，便于 `LIKE` 查找。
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
//! | 3 | 企业邮箱（完整地址；`/` 占位、含大写、格式不合规） | 整行不导入 |
//! | 4 | 身份证（可为空；填了则须过 GB11643 校验码） | 整行不导入 |
//! | 5 | 跨行查重：企业邮箱 / 手机号 / 身份证 | 重复的每一行都不导入 |
//!
//! 身份证为空**不算错**（仍可用手机号 / 企业邮箱登录），只记提示；
//! 填了但校验码不过则是明确的录入错误，宁可少导入也不写进可疑数据
//! （错误身份证会作为登录标识串到别人身上）。
//!
//! 输出为「用户清单」（姓名 / 部门 / 电话 / 身份证 / 企业邮箱 + 推导出的登录名与初始密码）
//! 与「未导入清单」（姓名 / 部门 / 电话 / 原因），经网页预览人工确认后才写入用户库。

use std::collections::HashMap;
use std::io::Cursor;

use anyhow::{anyhow, Result};
use calamine::{open_workbook_from_rs, Data, Range, Reader, Xlsx};

use crate::model::{normalize_enterprise_email, valid_card};

/// 用户清单行（协议结构定义在 model::delta，上传预览与确认导入共用）
pub use crate::model::ImportUser as RosterUser;
/// 未导入行（姓名 / 部门 / 电话 / 原因），供人工补录对照
pub use crate::model::ImportSkipped;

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

// ============================================================
// 严格校验（宁少勿错）
// ============================================================

/// 去掉手机号里的排版噪声（空格、全角空格、连接符、括号），只留数字与加号等
fn clean_phone(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, ' ' | '\u{3000}' | '-' | '\u{FF0D}' | '—' | '(' | ')' | '（' | '）'))
        .collect()
}

/// 手机号规范：11 位纯数字（用户定调「手机号 11 位全数字」）
fn phone_ok(phone: &str) -> bool {
    phone.len() == 11 && phone.bytes().all(|b| b.is_ascii_digit())
}

/// 姓名规范：至少含一个汉字或字母（`/`、`-`、纯数字等占位不算姓名）
fn name_ok(name: &str) -> bool {
    name.chars().any(|c| c.is_alphabetic())
}

/// 企业邮箱拒绝原因（None = 通过）
fn email_reject(raw: &str) -> Option<&'static str> {
    let t = raw.trim();
    if t.is_empty() {
        return Some("企业邮箱为空");
    }
    if t == "/" {
        return Some("企业邮箱为 / 占位（边缘人员，不使用本系统）");
    }
    if t.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some("企业邮箱含大写字母（录入错）");
    }
    if normalize_enterprise_email(t).is_none() {
        return Some("企业邮箱格式不合规");
    }
    None
}

/// 单行严格校验（不含跨行查重），通过则返回清理后的 `(手机号, 企业邮箱, 身份证或空串)`。
///
/// 导入只发生一次，任何一处不合规都整行拒绝——错的身份证会作为登录标识串到别人身上，
/// 错的手机号 / 邮箱会让本人日后无法登录，故一律不写库，交给「人员录入」补录。
pub fn validate_row(
    name: &str,
    phone: &str,
    email_raw: &str,
    id_card: &str,
) -> std::result::Result<(String, String, String), &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("姓名为空");
    }
    if !name_ok(name) {
        return Err("姓名异常（无汉字/字母，疑似占位）");
    }
    let phone = clean_phone(phone);
    if phone.is_empty() {
        return Err("缺手机号");
    }
    if !phone_ok(&phone) {
        return Err("手机号不是 11 位数字");
    }
    if let Some(r) = email_reject(email_raw) {
        return Err(r);
    }
    let email = normalize_enterprise_email(email_raw).ok_or("企业邮箱格式不合规")?;
    let card = id_card.trim();
    let card = if card.is_empty() {
        String::new()
    } else {
        valid_card(card).ok_or("身份证校验码不通过")?
    };
    Ok((phone, email, card))
}

/// 由花名册字段推导登录名与初始密码（登录名仅作兼容展示，真正标识用户的是 id）
///
/// - 登录名：手机号（11 位纯数字）优先，否则用姓名
/// - 初始密码：有效身份证后 6 位优先，否则手机号后 6 位
/// - 返回的提示串只用于预览展示（如「缺身份证」），不阻塞导入
pub fn build_account(name: &str, phone: &str, id_card: &str) -> (String, String, String) {
    let digits = clean_phone(phone);
    let digits = if phone_ok(&digits) { digits } else { String::new() };
    let username = if !digits.is_empty() {
        digits.clone()
    } else {
        name.trim().replace(' ', "")
    };

    let card = valid_card(id_card);
    let password = if let Some(c) = &card {
        c[c.len() - 6..].to_string()
    } else if digits.len() >= 6 {
        digits[digits.len() - 6..].to_string()
    } else {
        String::new()
    };

    let warning = if username.is_empty() {
        "缺少姓名与手机号".to_string()
    } else if password.is_empty() {
        "缺少有效身份证或手机号，无法生成初始密码".to_string()
    } else if card.is_none() {
        "缺身份证，只能用手机号 / 企业邮箱登录".to_string()
    } else {
        String::new()
    };
    (username, password, warning)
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

    // 跨行查重：企业邮箱 / 手机号 / 身份证（三者都是登录标识，重复即无法唯一登录）
    let mut email_count = HashMap::<String, usize>::new();
    let mut phone_count = HashMap::<String, usize>::new();
    let mut card_count = HashMap::<String, usize>::new();
    for row in &rows {
        if let Ok((phone, email, card)) =
            validate_row(&row.name, &row.phone, &row.email_raw, &row.id_card)
        {
            *email_count.entry(email).or_insert(0) += 1;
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
        if n(&email_count, &email) > 1 {
            skipped.push(skip_of(
                row,
                format!("企业邮箱与表内 {} 行重复，无法唯一登录", n(&email_count, &email)),
            ));
            continue;
        }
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
        let (username, password, warning) = build_account(&row.name, &phone, &card);
        if username.is_empty() || password.is_empty() {
            skipped.push(skip_of(row, "无法推导登录名或初始密码"));
            continue;
        }
        users.push(RosterUser {
            name: row.name.clone(),
            phone,
            id_card: card,
            dept: row.dept.clone(),
            email,
            username,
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
        let (u, p, w) = build_account("张三", "13800000001", "110101199003076632");
        assert_eq!(u, "13800000001");
        assert_eq!(p, "076632");
        assert!(w.is_empty());
        // 身份证空 / 不合规 → 用手机号后 6 位，并提示缺身份证
        let (u, p, w) = build_account("李四", "13900000002", "");
        assert_eq!(u, "13900000002");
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
            validate_row("张三", "13800000001", "/", "").unwrap_err(),
            "企业邮箱为 / 占位（边缘人员，不使用本系统）"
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
        assert_eq!(users.len(), 5, "应保留 5 名正常人员，实际 {}", users.len());
        assert_eq!(skipped.len(), 11, "11 行边界数据应全部整行不导入");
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
                .any(|u| ["边缘人员", "大写录入错", "重复甲", "重复乙"]
                    .contains(&u.name.as_str())),
            "边界行不应出现在清单中"
        );
        assert!(users.iter().all(|u| !u.username.is_empty() && !u.password.is_empty()));
        assert!(users.iter().any(|u| u.dept.starts_with("市场部")));

        // 未导入清单必须带可读原因，方便「人员录入」补录
        let reason = |name: &str| {
            skipped
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.reason.clone())
                .unwrap_or_default()
        };
        assert!(reason("边缘人员").contains("/ 占位"));
        assert!(reason("大写录入错").contains("大写"));
        assert!(reason("重复甲").contains("企业邮箱") && reason("重复甲").contains("重复"));
        assert!(reason("重复乙").contains("企业邮箱") && reason("重复乙").contains("重复"));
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

/// 把预览确认后的用户清单写入数据库。
///
/// 与解析阶段相同的原则（宁少勿错）：写库前按严格规则逐行复核，
/// 并与库内已有用户的登录名 / 企业邮箱 / 身份证查重，任一不合规即
/// 整行不写并给出中文原因。返回 `(写入数, 落选行)`。
///
/// 用户 ID 由 `BeijingTimeId` 批量生成（首个校时、后续纯递增，严格单调）；
/// 密码走 argon2 随机盐哈希，与 server 建号格式完全一致，导完即可登录。
pub fn write_users(
    conn: &rusqlite::Connection,
    ids: &mut crate::model::BeijingTimeId,
    users: &[RosterUser],
) -> Result<(usize, Vec<ImportSkipped>)> {
    use rusqlite::params;
    use crate::model::{IdCard, IdKind};
    use crate::util::hash_password;
    use crate::db::PANGU_USERNAME;

    let mut created = 0usize;
    let mut skipped_rows: Vec<ImportSkipped> = Vec::new();

    // 待写入行：(id, username, hash, name, dept, phone, email, id_card_i64)
    let mut pending: Vec<(i64, String, String, String, String, String, String, i64)> = Vec::new();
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
        // 不信任预览表里的 username/password，按花名册原始字段重新推导
        let (username, password, _) = build_account(&u.name, &phone, &card);
        if username.is_empty()
            || password.is_empty()
            || username.eq_ignore_ascii_case(PANGU_USERNAME)
            || username.len() > 24
        {
            skipped_rows.push(ImportSkipped {
                name: u.name.clone(),
                phone: phone.clone(),
                dept: u.dept.clone(),
                reason: format!("登录名不可用（{username}）"),
            });
            continue;
        }
        // 身份证压缩成 i64，存独立表 id_cards（敏感字段，不与姓名/邮箱同资源）
        let id_card_i64 = if card.is_empty() {
            0
        } else {
            IdCard::parse(&card).map(|c| c.as_i64()).unwrap_or(0)
        };
        // 与库内已有用户查重：登录名 / 企业邮箱 / 身份证
        let dup: Option<String> = conn
            .query_row(
                "SELECT CASE
                    WHEN EXISTS(SELECT 1 FROM users WHERE username=?1) THEN '登录名'
                    WHEN EXISTS(SELECT 1 FROM users WHERE email=?2 AND email<>'') THEN '企业邮箱'
                    WHEN ?3<>0 AND EXISTS(SELECT 1 FROM id_cards WHERE id_card_i64=?3) THEN '身份证'
                    ELSE NULL END",
                params![username, email, id_card_i64],
                |r| r.get(0),
            )
            .unwrap_or(None);
        if let Some(what) = dup {
            skipped_rows.push(ImportSkipped {
                name: u.name.clone(),
                phone: phone.clone(),
                dept: u.dept.clone(),
                reason: format!("与已有用户{what}重复"),
            });
            continue;
        }
        let hash = hash_password(&password)?;
        let id = ids.next_id(IdKind::User).as_i64();
        pending.push((id, username, hash, u.name.clone(), u.dept.clone(), phone, email, id_card_i64));
    }

    for (id, username, hash, name, dept, phone, email, id_card_i64) in pending {
        let res = conn.execute(
            "INSERT INTO users (id,username,password_hash,role,created_at,name,dept,phone,email) \
             VALUES (?1,?2,?3,'user',?4,?5,?6,?7,?8)",
            params![
                id,
                username,
                hash,
                crate::util::now(),
                name,
                dept,
                phone,
                email
            ],
        );
        match res {
            Ok(_) => {
                created += 1;
                // 身份证落独立表（剥离出 users，仅人事角色可查阅）
                if id_card_i64 != 0 {
                    let _ = conn.execute(
                        "INSERT OR IGNORE INTO id_cards (user_id, id_card_i64) VALUES (?1, ?2)",
                        params![id, id_card_i64],
                    );
                }
            }
            // 唯一索引兜底冲突（登录名 / 企业邮箱 / 身份证与已有用户重复）
            Err(_) => skipped_rows.push(ImportSkipped {
                name: name.clone(),
                phone: phone.clone(),
                dept: dept.clone(),
                reason: "写入冲突（登录名 / 企业邮箱 / 身份证与已有用户重复）".to_string(),
            }),
        }
    }
    Ok((created, skipped_rows))
}
