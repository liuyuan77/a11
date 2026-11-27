// ============================================================
// timezone.rs
// ============================================================

//! 时区定义（命名空间 + 常量）

use super::Duration;

// ============================================================
// 常量
// ============================================================

/// UTC 基准（用于构造所有时区）
/// 所有时区偏移 = 相对 UTC 的小时数
const UTC_BASE: Duration = Duration::from_hours(0);

// ============================================================
// 时区结构体
// ============================================================

/// 时区命名空间：所有时区以 i64 毫秒偏移常量形式挂载
pub struct Timezone;

impl Timezone {
    // ============================================================
    // 时区常量定义
    // ============================================================

    // ----- 亚洲 (Asia) -----

    /// 北京时间（UTC+8）
    pub const BEIJING: i64 = UTC_BASE.h(8).as_millis();

    /// 东京时间（UTC+9）
    pub const TOKYO: i64 = UTC_BASE.h(9).as_millis();

    /// 首尔时间（UTC+9）
    pub const SEOUL: i64 = UTC_BASE.h(9).as_millis();

    /// 新加坡时间（UTC+8）
    pub const SINGAPORE: i64 = UTC_BASE.h(8).as_millis();

    /// 香港时间（UTC+8）
    pub const HONGKONG: i64 = UTC_BASE.h(8).as_millis();

    /// 迪拜时间（UTC+4）
    pub const DUBAI: i64 = UTC_BASE.h(4).as_millis();

    /// 印度时间（UTC+5:30）
    pub const INDIA: i64 = UTC_BASE.h(5).min(30).as_millis();

    /// 曼谷时间（UTC+7）
    pub const BANGKOK: i64 = UTC_BASE.h(7).as_millis();

    /// 雅加达时间（UTC+7）
    pub const JAKARTA: i64 = UTC_BASE.h(7).as_millis();

    /// 德黑兰时间（UTC+3:30）
    pub const TEHRAN: i64 = UTC_BASE.h(3).min(30).as_millis();

    // ----- 欧洲 (Europe) -----

    /// 伦敦时间（UTC+0）
    pub const LONDON: i64 = UTC_BASE.h(0).as_millis();

    /// 巴黎时间（UTC+1）
    pub const PARIS: i64 = UTC_BASE.h(1).as_millis();

    /// 柏林时间（UTC+1）
    pub const BERLIN: i64 = UTC_BASE.h(1).as_millis();

    /// 罗马时间（UTC+1）
    pub const ROME: i64 = UTC_BASE.h(1).as_millis();

    /// 马德里时间（UTC+1）
    pub const MADRID: i64 = UTC_BASE.h(1).as_millis();

    /// 雅典时间（UTC+2）
    pub const ATHENS: i64 = UTC_BASE.h(2).as_millis();

    /// 莫斯科时间（UTC+3）
    pub const MOSCOW: i64 = UTC_BASE.h(3).as_millis();

    /// 伊斯坦布尔时间（UTC+3）
    pub const ISTANBUL: i64 = UTC_BASE.h(3).as_millis();

    /// 基辅时间（UTC+2）
    pub const KYIV: i64 = UTC_BASE.h(2).as_millis();

    // ----- 美洲 (America) -----

    /// 纽约时间（UTC-5）
    pub const NEWYORK: i64 = UTC_BASE.h(-5).as_millis();

    /// 洛杉矶时间（UTC-8）
    pub const LOSANGELES: i64 = UTC_BASE.h(-8).as_millis();

    /// 芝加哥时间（UTC-6）
    pub const CHICAGO: i64 = UTC_BASE.h(-6).as_millis();

    /// 丹佛时间（UTC-7）
    pub const DENVER: i64 = UTC_BASE.h(-7).as_millis();

    /// 温哥华时间（UTC-8）
    pub const VANCOUVER: i64 = UTC_BASE.h(-8).as_millis();

    /// 多伦多时间（UTC-5）
    pub const TORONTO: i64 = UTC_BASE.h(-5).as_millis();

    /// 墨西哥城时间（UTC-6）
    pub const MEXICOCITY: i64 = UTC_BASE.h(-6).as_millis();

    /// 圣保罗时间（UTC-3）
    pub const SAOPAULO: i64 = UTC_BASE.h(-3).as_millis();

    /// 布宜诺斯艾利斯时间（UTC-3）
    pub const BUENOSAIRES: i64 = UTC_BASE.h(-3).as_millis();

    // ----- 大洋洲 (Oceania) -----

    /// 悉尼时间（UTC+10）
    pub const SYDNEY: i64 = UTC_BASE.h(10).as_millis();

    /// 墨尔本时间（UTC+10）
    pub const MELBOURNE: i64 = UTC_BASE.h(10).as_millis();

    /// 奥克兰时间（UTC+12）
    pub const AUCKLAND: i64 = UTC_BASE.h(12).as_millis();

    /// 斐济时间（UTC+12）
    pub const FIJI: i64 = UTC_BASE.h(12).as_millis();

    /// 珀斯时间（UTC+8）
    pub const PERTH: i64 = UTC_BASE.h(8).as_millis();

    // ----- 非洲 (Africa) -----

    /// 开罗时间（UTC+2）
    pub const CAIRO: i64 = UTC_BASE.h(2).as_millis();

    /// 约翰内斯堡时间（UTC+2）
    pub const JOHANNESBURG: i64 = UTC_BASE.h(2).as_millis();

    /// 拉各斯时间（UTC+1）
    pub const LAGOS: i64 = UTC_BASE.h(1).as_millis();

    /// 内罗毕时间（UTC+3）
    pub const NAIROBI: i64 = UTC_BASE.h(3).as_millis();

    // ----- 其他 -----

    /// 协调世界时（UTC+0）
    pub const UTC: i64 = UTC_BASE.h(0).as_millis();

}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_offset() {
        // 偏移量相对 UTC
        assert_eq!(Timezone::UTC, 0);
        assert_eq!(Timezone::TOKYO, 32_400_000);
        assert_eq!(Timezone::LONDON, 0);
        assert_eq!(Timezone::NEWYORK, -18_000_000);
        assert_eq!(Timezone::INDIA, 19_800_000);
        assert_eq!(Timezone::TEHRAN, 12_600_000);
    }

    #[test]
    fn test_values() {
        assert_ne!(Timezone::BEIJING, Timezone::TOKYO);

        // 伦敦和 UTC 偏移相同
        assert_eq!(Timezone::LONDON, Timezone::UTC);
    }

 
}