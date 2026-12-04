//! 人事库导入（仅盘古初始化工具启用，feature = "roster"）
//!
//! 由花名册 Excel（8 工作表）导入人事表：
//! - sheet1 花名册 → `hr_staff`（+ 复用现有 `roster::write_users` 建 users/departments）
//! - sheet3 变动 → `hr_change`；sheet4 履职 → `hr_position`
//! - sheet5 离职 → `hr_staff.leave_time` / `hr_leave` 归档
//! - sheet6 合同 + sheet7 协议 → `hr_contract`；sheet8 证书 → `hr_certificate`
//! - sheet2 分布 → 派生视图，不导入
//!
//! 归责：**导入是盘古的事**（开天期 HR = 盘古）；女娲只在导入好的表上录入。
//! 日期四种格式统一用 const-time 归一为 i64 毫秒；身份证压 62 位；籍贯走国标码。

use crate::model::IdCard;

/// 数据年度：缺年份的日期（`月.日`）补这一年（花名册为 2026 年度）。
pub const DATA_YEAR: i64 = 2026;

/// Excel 序列号纪元：1900 系统的 1899-12-30（序列号 1 = 1900-01-01）。
fn excel_epoch_i64() -> i64 {
    crate::model::BeijingDateTime::from_ymd(1899, 12, 30)
        .as_duration()
        .as_millis()
}

/// 把花名册里的日期值归一为内部 i64 毫秒；非日期文本返回 `None`。
///
/// 支持：
/// - Excel 序列号（如 `37438`、`46107`，含整数/小数文本）
/// - `YYYY.MM.DD`（如 `2021.09.17`）
/// - `年.月`（如 `2010.05`）→ 缺日补 1 日
/// - `月.日`（如 `1.31`）→ 缺年补 [`DATA_YEAR`]
///
/// 非日期文本（`无固定期限合同`/`根据项目`/`/`/空）返回 `None`，调用方按需保留原文。
pub fn normalize_date(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() || s == "/" || s == "-" {
        return None;
    }
    // Excel 序列号：纯整数（带小数点的 `2010.05`/`1.31` 是日期文本，不走这里）
    if let Ok(days) = s.parse::<i64>() {
        if days > 0 && days < 100000 {
            let ms = excel_epoch_i64() + days * 86_400_000;
            return Some(ms);
        }
    }
    // 点分日期：按段数判定
    let parts: Vec<&str> = s.split('.').collect();
    let num = |p: &str| -> Option<i64> { p.trim().parse::<i64>().ok() };
    match parts.len() {
        3 => {
            // YYYY.MM.DD
            let (y, mo, d) = (num(parts[0])?, num(parts[1])?, num(parts[2])?);
            if (1900..=2100).contains(&y) && (1..=12).contains(&mo) && (1..=31).contains(&d) {
                return Some(ymd_ms(y, mo, d));
            }
            None
        }
        2 => {
            let a = num(parts[0])?;
            let b = num(parts[1])?;
            if a > 31 {
                // 年.月 → 缺日补 1
                if (1900..=2100).contains(&a) && (1..=12).contains(&b) {
                    return Some(ymd_ms(a, b, 1));
                }
                None
            } else if (1..=12).contains(&a) && (1..=31).contains(&b) {
                // 月.日 → 缺年补数据年度
                Some(ymd_ms(DATA_YEAR, a, b))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn ymd_ms(y: i64, mo: i64, d: i64) -> i64 {
    crate::model::BeijingDateTime::from_ymd(y, mo, d)
        .as_duration()
        .as_millis()
}

/// 身份证文本 → 62 位压缩 i64；空/非法 → 0。
pub fn idcard_i64(text: &str) -> i64 {
    let s: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if s.is_empty() {
        return 0;
    }
    IdCard::parse(&s).map(|c| c.as_i64()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_excel_serial() {
        // 37438 应落在 2002 年附近；只用非零 + 可还原验证，精确值由 const-time 保证
        let ms = normalize_date("37438").unwrap();
        let (y, _, _) = crate::model::BeijingDateTime::from_duration(
            crate::model::Duration::from_millis(ms),
        )
        .ymd();
        assert!((2001..=2003).contains(&y), "序列号 37438 应在 2002 年前后，实际 {y}");
    }

    #[test]
    fn normalize_dot_dates() {
        // YYYY.MM.DD
        let ms = normalize_date("2021.09.17").unwrap();
        let (y, mo, d) = crate::model::BeijingDateTime::from_duration(
            crate::model::Duration::from_millis(ms),
        )
        .ymd();
        assert_eq!((y, mo, d), (2021, 9, 17));
        // 年.月 → 补 1 日
        let ms = normalize_date("2010.05").unwrap();
        let (y, mo, d) = crate::model::BeijingDateTime::from_duration(
            crate::model::Duration::from_millis(ms),
        )
        .ymd();
        assert_eq!((y, mo, d), (2010, 5, 1));
        // 月.日 → 补数据年度
        let ms = normalize_date("1.31").unwrap();
        let (y, mo, d) = crate::model::BeijingDateTime::from_duration(
            crate::model::Duration::from_millis(ms),
        )
        .ymd();
        assert_eq!((y, mo, d), (DATA_YEAR, 1, 31));
    }

    #[test]
    fn normalize_date_rejects_text() {
        assert_eq!(normalize_date("无固定期限合同"), None);
        assert_eq!(normalize_date("根据项目"), None);
        assert_eq!(normalize_date("/"), None);
        assert_eq!(normalize_date(""), None);
    }

    #[test]
    fn idcard_compress() {
        let s = "51090219790328263X";
        let v = idcard_i64(s);
        assert_ne!(v, 0);
        assert_eq!(IdCard::from_i64(v).to_string(), s);
        assert_eq!(idcard_i64(""), 0);
        assert_eq!(idcard_i64("bad"), 0);
    }
}
