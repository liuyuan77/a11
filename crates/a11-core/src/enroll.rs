//! 人员录入：严格校验与账号推导（宁少勿错，单行级别）。
//!
//! 2026-11-28 定调：**网页端没有 Excel 导入界面**——花名册批量导入只属于
//! pangu 本地初始化工具（读 xlsx、写到固定路径的库）。服务端网页里走的
//! 是「用户信息录入」：一个人一个人新建，速度不如 Excel，但检查严密。
//!
//! 本模块只放**不依赖 calamine** 的纯校验/推导函数，故始终编译（不像
//! [`crate::roster`] 只在 `roster` feature 下启用）。pangu 的批量解析与
//! 服务端的单人录入共用这里同一套规则，确保「两条入口一个标准」：
//!
//! | 检查 | 不合规处理 |
//! |---|---|
//! | 姓名（须含汉字或字母，排除 `/` 等占位） | 拒绝该人 |
//! | 手机号（去排版噪声后须 11 位纯数字） | 拒绝该人 |
//! | 企业邮箱（完整地址；`/` 占位、含大写、格式不合规） | 拒绝该人 |
//! | 身份证（可为空；填了须过 GB11643 校验码） | 拒绝该人 |
//!
//! 身份证为空不算错（登录已统一用工号，旧标识仅兼容展示），只给提示；
//! 填了但校验码不过即明确录入错误，绝不写入可疑数据。

use crate::model::{normalize_enterprise_email, valid_card};

/// 去掉手机号里的排版噪声（空格、全角空格、连接符、括号），只留数字与加号等
pub fn clean_phone(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, ' ' | '\u{3000}' | '-' | '\u{FF0D}' | '—' | '(' | ')' | '（' | '）'))
        .collect()
}

/// 手机号规范：11 位纯数字
pub fn phone_ok(phone: &str) -> bool {
    phone.len() == 11 && phone.bytes().all(|b| b.is_ascii_digit())
}

/// 姓名规范：至少含一个汉字或字母（`/`、`-`、纯数字等占位不算姓名）
pub fn name_ok(name: &str) -> bool {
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

/// 单行严格校验（不含跨库查重），通过返回清理后的 `(手机号, 企业邮箱, 身份证或空串)`。
///
/// 单人录入同样「宁少勿错」：任何一处不合规都整行拒绝，避免错误身份证 /
/// 手机号写进库里成为幽灵数据。查重由调用方（服务端 api_admin / pangu
/// write_users）针对库中已有用户单独做。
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

/// 由录入字段推导登录名与初始密码（登录名仅作兼容展示，真正标识用户的是工号 id）
///
/// - 登录名：手机号（11 位纯数字）优先，否则用姓名
/// - 初始密码：有效身份证后 6 位优先，否则手机号后 6 位
/// - 提示串用于界面展示（如「缺身份证」），不阻塞录入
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
        "缺身份证，只能用手机号 / 企业邮箱登录（兼容展示）".to_string()
    } else {
        String::new()
    };
    (username, password, warning)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_row_rules() {
        let ok = validate_row("张三", "138 0000 0001", "zhangsan@edri.cn", "110101199003076632");
        assert_eq!(
            ok.unwrap(),
            (
                "13800000001".to_string(),
                "zhangsan@edri.cn".to_string(),
                "110101199003076632".to_string()
            )
        );
        assert!(validate_row("张三", "13800000001", "zhangsan@edri.cn", "").is_ok());
        assert_eq!(validate_row("", "13800000001", "a@edri.cn", "").unwrap_err(), "姓名为空");
        assert_eq!(validate_row("/", "13800000001", "a@edri.cn", "").unwrap_err(), "姓名异常（无汉字/字母，疑似占位）");
        assert_eq!(validate_row("张三", "", "a@edri.cn", "").unwrap_err(), "缺手机号");
        assert_eq!(validate_row("张三", "1380000000", "a@edri.cn", "").unwrap_err(), "手机号不是 11 位数字");
        assert_eq!(validate_row("张三", "13800000001", "/", "").unwrap_err(), "企业邮箱为 / 占位（边缘人员，不使用本系统）");
        assert_eq!(validate_row("张三", "13800000001", "QULC@edri.cn", "").unwrap_err(), "企业邮箱含大写字母（录入错）");
        assert_eq!(validate_row("张三", "13800000001", "not-an-email", "").unwrap_err(), "企业邮箱格式不合规");
        assert_eq!(validate_row("张三", "13800000001", "a@edri.cn", "110101199003076631").unwrap_err(), "身份证校验码不通过");
    }

    #[test]
    fn account_from_card_and_phone() {
        let (u, p, w) = build_account("张三", "13800000001", "110101199003076632");
        assert_eq!(u, "13800000001");
        assert_eq!(p, "076632");
        assert!(w.is_empty());
        let (u, p, w) = build_account("李四", "13900000002", "");
        assert_eq!(u, "13900000002");
        assert_eq!(p, "000002");
        assert!(w.contains("缺身份证"));
    }
}
