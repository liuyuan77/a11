//! 登录标识领域内核
//!
//! # 定位
//!
//! 真正标识用户的是领域 `Id`（i64，由 `TimeId::next_id` / `add1_id` 生成）。
//! 姓名 / 企业邮箱 / 手机号 / 身份证号只是**登录标识**，各自独立成列映射到 `Id`：
//!
//! | 标识 | 形态 | 库列 |
//! |---|---|---|
//! | 姓名 | 汉字；为重名区别可能后带字母或数值；外国人名为首字母大写的字母 | `name TEXT` |
//! | 企业邮箱 | 完整地址 `xxx@edri.cn`；local 为姓名拼音、小写开头（重名可带数字后缀） | `email TEXT` |
//! | 手机号 | 11 位全数字，**保持字符串**（便于 `LIKE` 查找，不压缩） | `phone TEXT` |
//! | 身份证号 | 18 位，末位可为 X，压缩成 i64（**仅作登录标识，不用于 ID**） | `id_card_i64 INTEGER` |
//!
//! # IdCard 压缩
//!
//! 移植旧版 `readxlsx::id_card` 的 **62 位位布局**（压缩值与旧内核兼容），
//! 天数换算改用本 crate 的 `BeijingDateTime`（基准同为 2000-03-01）。
//! 校验码不入库，解码时按 GB11643 重算；港澳台地址码按旧规则归一化。
//!
//! ```text
//!  63 62 61        55 54        48 47   45 44   42 41       32 31           14 13              0
//! ┌───┬───┬───────────┬───────────┬──────┬──────┬───────────┬───────────────┬───────────────┐
//! │ 0 │ 0 │  city 7   │ district 7│ provH│ provL│  序号 10  │   日期 18     │   预留 14     │
//! └───┴───┴───────────┴───────────┴──────┴──────┴───────────┴───────────────┴───────────────┘
//! ```
//!
//! - `value < HUMAN_THRESHOLD` → 人；`>=` → 部门（旧设计保留，现 ID 不再由身份证派生）

use serde::{Deserialize, Serialize};

use super::time::{BeijingDateTime, Duration};

// ============================================================
// 位布局常量（与旧版 readxlsx::id_card 完全一致）
// ============================================================

const DATE_BITS: u32 = 18;
const DATE_MASK: u64 = (1 << DATE_BITS) - 1; // 0x3FFFF
const DATE_BIAS: i64 = 1 << (DATE_BITS - 1); // 131072

const W_CITY: u32 = 7;
const W_DISTRICT: u32 = 7;
const W_PROV_HIGH: u32 = 3;
const W_PROV_LOW: u32 = 3;
const W_SEQ: u32 = 10;
const W_RESERVED: u32 = 14;

const SHIFT_RESERVED: u32 = 0;
const SHIFT_DATE: u32 = SHIFT_RESERVED + W_RESERVED; // 14
const SHIFT_SEQ: u32 = SHIFT_DATE + DATE_BITS; // 32
const SHIFT_PROV_LOW: u32 = SHIFT_SEQ + W_SEQ; // 42
const SHIFT_PROV_HIGH: u32 = SHIFT_PROV_LOW + W_PROV_LOW; // 45
const SHIFT_DISTRICT: u32 = SHIFT_PROV_HIGH + W_PROV_HIGH; // 48
const SHIFT_CITY: u32 = SHIFT_DISTRICT + W_DISTRICT; // 55

const MASK_CITY: u64 = (1 << W_CITY) - 1;
const MASK_DISTRICT: u64 = (1 << W_DISTRICT) - 1;
const MASK_PROV_HIGH: u64 = (1 << W_PROV_HIGH) - 1;
const MASK_PROV_LOW: u64 = (1 << W_PROV_LOW) - 1;
const MASK_SEQ: u64 = (1 << W_SEQ) - 1;

/// 人 / 部门阈值（city 100..=127 预留给部门）
pub const HUMAN_THRESHOLD: i64 = (100i64) << SHIFT_CITY;

/// 身份证 city 上限（含）
const CITY_MAX: u64 = 99;

/// GB11643 校验码权重与校验字符表
const WEIGHTS: [u8; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
const CHECK_DIGITS: &[u8; 11] = b"10X98765432";

// ============================================================
// 十进制字节辅助（替代旧版 bridge::number::UDec，字节语义一致）
// ============================================================

/// 从 `bytes[start..start+width]` 读 ASCII 十进制数
fn read_dec(bytes: &[u8], start: usize, width: usize) -> Option<u32> {
    let mut v = 0u32;
    for i in 0..width {
        let b = *bytes.get(start + i)?;
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (b - b'0') as u32;
    }
    Some(v)
}

/// 把 `value` 写成 `out[start..start+width]` 的 ASCII 十进制数（不足补前导 0）
fn put_dec(out: &mut [u8; 18], start: usize, width: usize, value: i64) -> Option<()> {
    if value < 0 {
        return None;
    }
    let mut v = value;
    for i in (0..width).rev() {
        out[start + i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    if v != 0 { None } else { Some(()) }
}

/// GB11643 校验码（由前 17 位重算）
fn checksum(id17: &[u8; 17]) -> u8 {
    let sum: u32 = (0..17)
        .map(|i| (id17[i] - b'0') as u32 * WEIGHTS[i] as u32)
        .sum();
    CHECK_DIGITS[(sum % 11) as usize]
}

/// 校验 18 位身份证（含校验码），通过返回去空白的大写规范串
pub fn valid_card(s: &str) -> Option<String> {
    let s = s.trim().to_ascii_uppercase();
    let bytes = s.as_bytes();
    if bytes.len() != 18 {
        return None;
    }
    let id17: [u8; 17] = bytes[0..17].try_into().ok()?;
    if !id17.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let sum: u32 = (0..17)
        .map(|i| (id17[i] - b'0') as u32 * WEIGHTS[i] as u32)
        .sum();
    if CHECK_DIGITS[(sum % 11) as usize] == bytes[17] {
        Some(s)
    } else {
        None
    }
}

// ============================================================
// IdCard
// ============================================================

/// 身份证：内部为压缩后的 62 位值，扩展为 i64，永远为正数。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IdCard(i64);

impl IdCard {
    /// 从压缩值构造
    pub const fn from_i64(v: i64) -> Self {
        Self(v)
    }

    /// 从 18 字节构造（只校验形态，不校验校验码）
    pub fn from_bytes(bytes: &[u8; 18]) -> Option<Self> {
        Self::encode(bytes).map(Self)
    }

    /// 从字符串构造（只校验形态，不校验校验码）
    pub fn parse(s: &str) -> Option<Self> {
        let bytes: &[u8; 18] = s.as_bytes().try_into().ok()?;
        Self::from_bytes(bytes)
    }

    /// 内部压缩值
    pub const fn as_i64(self) -> i64 {
        self.0
    }

    /// 解压为 18 字节（校验码重算）
    pub fn to_bytes(self) -> [u8; 18] {
        Self::decode(self.0 as u64)
    }

    /// 解压为字符串
    pub fn to_string(self) -> String {
        String::from_utf8_lossy(&self.to_bytes()).into_owned()
    }

    /// 18 字节 → 62 位压缩值（bit 63/62 恒 0）
    fn encode(id18: &[u8; 18]) -> Option<i64> {
        // 前 17 位必须数字，末位数字或 X
        if !id18[0..17].iter().all(u8::is_ascii_digit) {
            return None;
        }
        if !id18[17].is_ascii_digit() && id18[17] != b'X' && id18[17] != b'x' {
            return None;
        }

        let addr6: &[u8; 6] = id18[0..6].try_into().unwrap();
        let normalized = Self::normalize_addr(addr6);

        let prov_high = read_dec(&normalized, 0, 1)? as u64;
        let prov_low = read_dec(&normalized, 1, 1)? as u64;
        let city = read_dec(&normalized, 2, 2)? as u64;
        let district = read_dec(&normalized, 4, 2)? as u64;
        if city > CITY_MAX {
            return None;
        }

        let year = read_dec(id18, 6, 4)? as i64;
        let month = read_dec(id18, 10, 2)? as i64;
        let day = read_dec(id18, 12, 2)? as i64;
        let seq = read_dec(id18, 14, 3)? as u64;
        if !(1900..=2100).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day)
        {
            return None;
        }

        let days = BeijingDateTime::from_ymd(year, month, day)
            .as_duration()
            .as_days();
        let date_code = (days + DATE_BIAS) as u64;
        if date_code > DATE_MASK {
            return None;
        }

        let result = (city << SHIFT_CITY)
            | (district << SHIFT_DISTRICT)
            | (prov_high << SHIFT_PROV_HIGH)
            | (prov_low << SHIFT_PROV_LOW)
            | (seq << SHIFT_SEQ)
            | (date_code << SHIFT_DATE);

        Some(result as i64)
    }

    /// 62 位压缩值 → 18 字节
    fn decode(compressed: u64) -> [u8; 18] {
        let city = ((compressed >> SHIFT_CITY) & MASK_CITY) as i64;
        let district = ((compressed >> SHIFT_DISTRICT) & MASK_DISTRICT) as i64;
        let prov_high = ((compressed >> SHIFT_PROV_HIGH) & MASK_PROV_HIGH) as i64;
        let prov_low = ((compressed >> SHIFT_PROV_LOW) & MASK_PROV_LOW) as i64;
        let seq = ((compressed >> SHIFT_SEQ) & MASK_SEQ) as i64;
        let date_code = ((compressed >> SHIFT_DATE) & DATE_MASK) as i64;

        let mut out = [0u8; 18];
        Self::decode_addr(&mut out, prov_high, prov_low, city, district);

        let days = date_code - DATE_BIAS;
        let (year, month, day) = BeijingDateTime::from_duration(Duration::from_days(days)).ymd();
        let _ = put_dec(&mut out, 6, 4, year); // YYYY
        let _ = put_dec(&mut out, 10, 2, month); // MM
        let _ = put_dec(&mut out, 12, 2, day); // DD
        let _ = put_dec(&mut out, 14, 3, seq); // 顺序码
        let id17: [u8; 17] = out[0..17].try_into().unwrap();
        out[17] = checksum(&id17);
        out
    }

    /// 非大陆省级码归一化：71/81/82/91 → 01/02/03/04
    fn normalize_addr(addr6: &[u8; 6]) -> [u8; 6] {
        let mut n = *addr6;
        match (addr6[0], addr6[1]) {
            (b'7', b'1') => { n[0] = b'0'; n[1] = b'1'; }
            (b'8', b'1') => { n[0] = b'0'; n[1] = b'2'; }
            (b'8', b'2') => { n[0] = b'0'; n[1] = b'3'; }
            (b'9', b'1') => { n[0] = b'0'; n[1] = b'4'; }
            _ => {}
        }
        n
    }

    /// 还原 6 位地址码（写入 out[0..6]）
    fn decode_addr(out: &mut [u8; 18], prov_high: i64, prov_low: i64, city: i64, district: i64) {
        if prov_high == 0 {
            match prov_low {
                1 => { out[0] = b'7'; out[1] = b'1'; }
                2 => { out[0] = b'8'; out[1] = b'1'; }
                3 => { out[0] = b'8'; out[1] = b'2'; }
                4 => { out[0] = b'9'; out[1] = b'1'; }
                _ => { out[0] = b'0'; out[1] = b'0'; }
            }
        } else {
            out[0] = b'0' + prov_high as u8;
            out[1] = b'0' + prov_low as u8;
        }
        let _ = put_dec(out, 2, 2, city);
        let _ = put_dec(out, 4, 2, district);
    }
}

impl std::fmt::Display for IdCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_string())
    }
}

// ============================================================
// 企业邮箱（完整地址）规范化
// ============================================================

/// 花名册 K 列「企业邮箱」规范化为完整地址。
///
/// 规则（与真实花名册一致）：
/// - 形如 `wanglei2@edri.cn`，local 为姓名拼音、小写字母开头，可带数字后缀区分重名；
/// - 域名小写、含 `.`（不限定具体域名，便于以后换域名）；
/// - **含大写字母一律返回 None**：实际表格里的 `QULC@edri.cn` 是录入写错，
///   用户定调整行不导入、后续单独补录（不能自动改小写，否则会把写错的人导进系统）；
/// - 空串 / `/` 占位（边缘人员，不使用本系统）返回 None，由导入层整行跳过；
/// - 重复地址由 `import::parse_roster` 统计后两行都跳过。
///
/// 登录侧不调用本函数：`find_login` 对输入做 `to_ascii_lowercase()` 大小写不敏感查询。
pub fn normalize_enterprise_email(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t == "/" {
        return None;
    }
    // 大写（含域名大写）视为录入错误 → 整行不导入
    if t.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let (local, domain) = t.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') || domain.contains(' ') {
        return None;
    }
    let lb = local.as_bytes();
    if !lb[0].is_ascii_lowercase()
        || !lb.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
    {
        return None;
    }
    let db = domain.as_bytes();
    if !db.contains(&b'.')
        || !db.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-')
        })
    {
        return None;
    }
    Some(t.to_string())
}

// ============================================================
// 登录标识分类
// ============================================================

/// 四类登录标识
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoginKind {
    /// 姓名：汉字（可能后带字母或数值）；或外国人姓名（首字母大写的字母）
    Name,
    /// 企业邮箱：完整地址 `xxx@edri.cn`（小写）
    Email,
    /// 手机号：11 位全数字
    Phone,
    /// 身份证号：18 位，前 17 位数字，末位数字或 X
    IdCard,
}

impl LoginKind {
    pub const fn label(self) -> &'static str {
        match self {
            LoginKind::Name => "姓名",
            LoginKind::Email => "企业邮箱",
            LoginKind::Phone => "手机号",
            LoginKind::IdCard => "身份证号",
        }
    }
}

/// 按形态判别登录标识类型。
///
/// 判别顺序：企业邮箱(含 `@`) → 身份证号(18) → 手机号(11) → 姓名(含非 ASCII / 大写字母开头) → 其他小写串。
/// 含 `@` 优先，避免大写开头的地址被误判成外国人姓名。
/// 保留名 `PANGU` 会被判为「姓名」，服务端另有 username 精确匹配兜底。
pub fn classify_login(s: &str) -> LoginKind {
    let t = s.trim();
    let b = t.as_bytes();

    if t.contains('@') {
        return LoginKind::Email;
    }
    if b.len() == 18
        && b[..17].iter().all(u8::is_ascii_digit)
        && (b[17].is_ascii_digit() || b[17] == b'X' || b[17] == b'x')
    {
        return LoginKind::IdCard;
    }
    if b.len() == 11 && b.iter().all(u8::is_ascii_digit) {
        return LoginKind::Phone;
    }
    if !t.is_ascii() {
        return LoginKind::Name; // 汉字姓名（可后带字母或数值）
    }
    if b.first().is_some_and(u8::is_ascii_uppercase) {
        return LoginKind::Name; // 外国人姓名：首字母大写
    }
    LoginKind::Email
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_mainland() {
        // 末位必须是合法 GB11643 校验码（decode 会重算，不保留原末位）
        let s = "110101199003076632";
        let card = IdCard::parse(s).unwrap();
        assert!(card.as_i64() > 0);
        assert_eq!(card.to_string(), s);
    }

    #[test]
    fn roundtrip_non_mainland() {
        for s in [
            "710000198001011232",
            "810000199912312341",
            "820000200001015677",
            "910000199509090981",
        ] {
            let card = IdCard::parse(s).unwrap();
            assert_eq!(card.to_string(), s, "{s}");
            assert!(card.as_i64() < HUMAN_THRESHOLD, "{s}");
        }
    }

    #[test]
    fn bit_layout_matches_legacy() {
        let v = IdCard::parse("110101199003076631").unwrap().as_i64() as u64;
        assert_eq!(v >> 63, 0);
        assert_eq!((v >> 62) & 1, 0);
        assert_eq!((v >> SHIFT_CITY) & MASK_CITY, 1);
        assert_eq!((v >> SHIFT_DISTRICT) & MASK_DISTRICT, 1);
        assert_eq!((v >> SHIFT_PROV_HIGH) & MASK_PROV_HIGH, 1);
        assert_eq!((v >> SHIFT_PROV_LOW) & MASK_PROV_LOW, 1);
        assert_eq!((v >> SHIFT_SEQ) & MASK_SEQ, 663);
        assert_eq!(v & ((1 << W_RESERVED) - 1), 0);

        let date_code = (v >> SHIFT_DATE) & DATE_MASK;
        let days = date_code as i64 - DATE_BIAS;
        let (y, m, d) = BeijingDateTime::from_duration(Duration::from_days(days)).ymd();
        assert_eq!((y, m, d), (1990, 3, 7));
    }

    #[test]
    fn threshold_boundary() {
        let max_human = (99u64 << SHIFT_CITY)
            | (127 << SHIFT_DISTRICT)
            | (7 << SHIFT_PROV_HIGH)
            | (7 << SHIFT_PROV_LOW)
            | (((1u64 << W_SEQ) - 1) << SHIFT_SEQ)
            | (((1u64 << DATE_BITS) - 1) << SHIFT_DATE)
            | ((1u64 << W_RESERVED) - 1);
        assert_eq!(max_human as i64 + 1, HUMAN_THRESHOLD);
    }

    #[test]
    fn non_mainland_normalized() {
        assert_eq!(
            IdCard::parse("710000199003076631").unwrap().as_i64(),
            IdCard::parse("010000199003076631").unwrap().as_i64(),
        );
    }

    #[test]
    fn invalid_card_shapes() {
        assert!(IdCard::parse("abc").is_none());
        assert!(IdCard::parse("11010119900307663").is_none());
        assert!(IdCard::parse("11010119a03076631").is_none());
        assert!(valid_card("110101199003076632").is_some());
        assert!(valid_card("11010119900307663X").is_none());
        assert!(valid_card(" 110101199003076632 ").is_some());
    }

    #[test]
    fn enterprise_email_rules() {
        assert_eq!(normalize_enterprise_email("zhangsan@edri.cn"), Some("zhangsan@edri.cn".into()));
        assert_eq!(normalize_enterprise_email("wanglei2@edri.cn"), Some("wanglei2@edri.cn".into()));
        assert_eq!(normalize_enterprise_email("zhang.san2@edri.cn"), Some("zhang.san2@edri.cn".into()));
        assert_eq!(normalize_enterprise_email("  lisi_a@edri.cn  "), Some("lisi_a@edri.cn".into()));
        assert_eq!(normalize_enterprise_email("guoy@other.com"), Some("guoy@other.com".into()));
        // 边缘人员占位 / 空 → 整行不导入
        assert_eq!(normalize_enterprise_email("/"), None);
        assert_eq!(normalize_enterprise_email(""), None);
        // 录入写错（大写）→ 整行不导入，绝不自动改小写
        assert_eq!(normalize_enterprise_email("QULC@edri.cn"), None);
        assert_eq!(normalize_enterprise_email("zhangSan@edri.cn"), None);
        assert_eq!(normalize_enterprise_email("zhangsan@EDRI.cn"), None);
        // 不是完整地址 / 形态不合规
        assert_eq!(normalize_enterprise_email("zhangsan"), None);
        assert_eq!(normalize_enterprise_email("2zhangsan@edri.cn"), None);
        assert_eq!(normalize_enterprise_email("zhangsan@edri"), None);
    }

    #[test]
    fn classify_four_kinds() {
        assert_eq!(classify_login("13800000001"), LoginKind::Phone);
        assert_eq!(classify_login("110101199003076632"), LoginKind::IdCard);
        assert_eq!(classify_login("11010119900307663x"), LoginKind::IdCard);
        assert_eq!(classify_login("张三"), LoginKind::Name);
        assert_eq!(classify_login("张三2"), LoginKind::Name); // 重名后缀
        assert_eq!(classify_login("张三A"), LoginKind::Name);
        assert_eq!(classify_login("John"), LoginKind::Name); // 外国人姓名
        assert_eq!(classify_login("zhangsan"), LoginKind::Email); // 兼容旧前缀形态
        assert_eq!(classify_login("lisi2"), LoginKind::Email);
        assert_eq!(classify_login("zhangsan@edri.cn"), LoginKind::Email);
        assert_eq!(classify_login("wanglei2@edri.cn"), LoginKind::Email);
        assert_eq!(classify_login("QULC@edri.cn"), LoginKind::Email); // 含 @ 优先于大写姓名
        assert_eq!(classify_login("PANGU"), LoginKind::Name); // 由 username 兜底
    }
}
