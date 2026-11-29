// ============================================================
// datetime.rs
// ============================================================

//! 时间点（DateTime）
//!
//! 以**当前时区 2000-03-01 00:00:00.000** 为零点的本地时间读数
//!
//! # 三种构造方式
//!
//! 1. **绝对时间**：直接指定年月日时分秒毫秒
//!    `BeijingDateTime::from_ymd(2026, 7, 11).h(1).min(1).s(1).ms(1)`
//!
//! 2. **粗略时间段**：用 `Period` 表达年月，再链式加日时
//!    `BeijingDateTime::from_period(Period::from_years(2026).m(7))
//!     .d(10).h(1).min(1).s(1).ms(1)`
//!
//! 3. **精确时间段**：从指定时区的基准点（2000-03-01）起算的精确时长(物理时间单位)
//!    `BeijingDateTime::from_duration(Duration::from_days(30).h(17).min(45).s(11).ms(200))`

//! # 公开 API 速查
//!
//! | 分类 | 方法 | 说明 |
//! |------|------|------|
//! | 构造 | `from_ymd(y,m,d)` | 从公历日期创建（指定时间） |
//! |      | `from_duration(d)` | 从基准点偏移量创建 |
//! |      | `from_period(p)` | 从月数创建（月初） |
//! |      | `now()` | 获取当前时间 |
//! | 读取 | `ymd()` | 一次性获取年、月、日 |
//! |      | `ymd_hms()` | 一次性获取年、月、日、时、分、秒、毫秒 |
//! |      | `year()`, `month()`, `day()` | 单独获取各字段 |
//! |      | `hour()`, `minute()`, `second()`, `millis()` | 获取时间字段 |
//! | 设置 | `with_year()`, `with_month()`, … | 链式设置字段 |
//! | 偏移 | `y()`, `m()`, `d()`, `h()`, … | 链式增减 |
//! |      | `cross(period)` | 粗略时段偏移（可能有 ±3 天误差） |
//! |      | `add(duration)` | 精确时长偏移 |
//! | 时区 | `to_timezone<TZ>()` | 转换为指定时区时间 |
//! | 格式化 | `to_iso_string()` | ISO 8601 格式 |
//! |       | `to_date_string()` | 日期部分 |
//! |       | `to_time_string()` | 时间部分 |
//! | 运算 | `diff(other)` | 返回 Duration |
//! | 视图 | `as_duration()` | 获取内部 Duration 值 |
//! | 运算 | `diff(other)` | 返回 Duration |
//! |      | `sub(duration)` | 精确时长减 |
//! |      | `lt()`, `le()`, `eq()` | const 比较 |
//! |      | `+` / `-` | 运算符重载（Duration / Period） |

use std::ops::{Add, Sub};
use super::{Duration, Period, Timezone};

// ============================================================
// 常量
// ============================================================

/// 基准年（指定时间 2000 年）
const BASE_YEAR: i64 = 2000;

/// 基准月（1-based，传统历法）
const BASE_MONTH: i64 = 3;

/// 历法基准（1-based）
///
/// 用于将用户输入的绝对年月转换为内部相对月数。
/// 例如：`from_ymd(2026, 7, 11)` → `(2026年7月 - 2000年3月)` 得到相对月数。
const BASE_CALENDAR: Period = Period::from_years(BASE_YEAR).m(BASE_MONTH);
// = Period { months: 2000*12 + 3 } → 代表 2000 年 3 月（1-based）

/// 存储基准（0-based）
///
/// 用于将内部的 0-based 相对月数还原为绝对年月。
/// 与 `split()` 配合：`split()` 返回从该基准起算的月数。
/// 2000年3月 = 2000年第2个月（0-based: 0=1月, 1=2月, 2=3月）
const BASE_STORAGE: Period = Period::from_years(BASE_YEAR).m(BASE_MONTH - 1);
// = Period { months: 2000*12 + 2 } → 代表 2000 年第 2 个月（0-based）

/// 基准日补偿：1天
///
/// 基准点是 1 号，因此日历 1 号 = 内部偏移 0 天。
/// 即：day = 内部偏移 + BASE_IN_MONTH，使 0 → 1, 1 → 2, ...
const BASE_IN_MONTH: Duration = Duration::from_days(1);

/// 400 年的月数（用于 400 年周期计算）
const MONTHS_PER_400_YEARS: i64 = 4800;

/// 400 年的天数（公历 400 年周期 = 146,097 天）
const DAYS_PER_400_YEARS: i64 = 146097;

/// 平均每月毫秒数（146097 * 86_400_000 / 4800）
pub const AVG_MS_PER_MONTH: i64 = 2_629_746_000;

/// 公历月份累积天数（从 3 月 1 日开始）
/// 索引：0→3月, 1→4月, 2→5月, 3→6月, 4→7月, 5→8月,6→9月, 7→10月, 8→11月, 9→12月, 10→1月, 11→2月
const MONTH_DAYS: [i64; 12] = [0, 31, 61, 92, 122, 153, 184, 214, 245, 275, 306, 337];



// ============================================================
// 时间点结构体
// ============================================================

/// 时间点：以当前时区 2000-03-01 00:00:00.000 为零点的本地读数
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime<const OFFSET_MS: i64> {
    pub(crate) timestamp: Duration,  // 当前时区的"本地读数"
}

#[allow(dead_code)]
pub type BeijingDateTime = DateTime<{ Timezone::BEIJING }>;
pub type UtcDateTime     = DateTime<{ Timezone::UTC }>;

impl<const OFFSET_MS: i64> DateTime<OFFSET_MS> {

    /// Unix 纪元：UTC 1970-01-01 00:00:00
    /// 在 OFFSET_MS 时区下的本地读数为：
    ///   UtcDateTime::from_ymd(1970,1,1).to_timezone::<OFFSET_MS>()
    /// 北京视角 = 1970-01-01 08:00，UTC 视角 = 1970-01-01 00:00
    const UNIX_EPOCH: Self = UtcDateTime::from_ymd(1970, 1, 1).to_timezone::<OFFSET_MS>();

    // ============================================================
    // 构造方法
    // ============================================================

    /// 从 Duration 构造（从指定时区的基准点 2000-03-01 起算）,这是最底层构建方法
    pub const fn from_duration(duration: Duration) -> Self {
        Self { timestamp: duration }
    }

    /// 从 Period 构造（返回该月第一天 00:00:00.000 指定时间），有更小单位可以使用链式方法调用
    ///
    /// # 算法说明
    /// 1. 将月数按 400 年周期（4800 个月）分段
    /// 2. 在周期内按年、月累加天数
    /// 3. 闰年规则：每 4 年一闰，每 100 年不闰，每 400 年又闰
    pub const fn from_period(period: Period) -> Self {
        let month_id = period.months;
        let cycles = month_id.div_euclid(MONTHS_PER_400_YEARS);
        let remain = month_id.rem_euclid(MONTHS_PER_400_YEARS);
        
        let mut days = cycles * DAYS_PER_400_YEARS;
        let years = remain / 12;
        let month = remain % 12;
        // 计算从 2000 年 3 月到目标年 3 月的总天数（包含闰年）
        let days_since_2000 = years * 365 + years / 4 - years / 100; // years ∈ [0, 399]，years/400 恒为 0，故省略
        days += days_since_2000 + MONTH_DAYS[month as usize];

        Self { timestamp: Duration::from_days(days), }
    }

    /// 从绝对日期构造
    ///
    /// # 算法说明
    /// 1. 将年月转换为从 BASE_CALENDAR 起算的月数（1-based → 相对月数）
    /// 2. 获取该月第一天的 DateTime
    /// 3. 加上日偏移（日 - 1）
    pub const fn from_ymd(year: i64,month: i64,day: i64) -> Self {
        let month = Period::from_years(year).m(month).sub(BASE_CALENDAR);
        Self::from_period(month).add(Duration::from_days(day).sub(BASE_IN_MONTH))
    }

    /// 获取当前时间
    pub fn now() -> DateTime<OFFSET_MS> {
        let now = std::time::SystemTime::now();
        let dur = now.duration_since(std::time::UNIX_EPOCH).unwrap();
        Self::UNIX_EPOCH + Duration::from_millis(dur.as_millis() as i64)
    }

    //从UNIX时间构建
    pub const fn from_unix_duration(d:Duration) -> DateTime<OFFSET_MS> {
        Self::UNIX_EPOCH.add(d)
    }

    //从UNIX时间换算
    pub const fn unix_duration_to_internal(d:Duration) -> Duration {
        d.add(Self::UNIX_EPOCH.as_duration())
    }

    // ============================================================
    // 分解方法（将时间点拆解为粗略部分和精确部分）
    // ============================================================

    /// 获取月时段和月内偏移（内部方法）
    /// 
    /// 将时间点拆解为：
    ///  - `Period`：从 BASE_STORAGE（0-based）起算的月数
    /// - `Duration`：该月内的精确偏移（从该月1日0时起算）
    ///
    /// # 算法说明
    /// 1. 用平均月（30.436875天）估算当前月份
    /// 2. 计算时间点相对于该月第一天的偏移 `offset`
    /// 3. 根据 `offset` 判断实际月份：
    ///    - `offset < 0`：估算偏大，月份减1
    ///    - `offset >= 0`：检查是否超出该月
    ///      - 超出（`next_offset >= 0`）：估算偏小，月份加1
    ///      - 未超出：月份正确
    const fn split(self) -> (Period, Duration) {
        let ms = self.timestamp.as_millis();

        // 1. 用平均月估算月份
        let mut month_id = ms.div_euclid(AVG_MS_PER_MONTH);
        let mut month_start = Self::from_period(Period::from_months(month_id));
        let mut offset = self.diff(month_start);
        
        // 2. 修正月份估算误差（最多 ±1 个月）
        if offset.is_negative() {
            // 情况1：offset < 0 → 估算偏大，实际月份 = 估算 - 1
            month_id -= 1;
            month_start = Self::from_period(Period::from_months(month_id));
            offset = self.diff(month_start);
        } else {
            // 情况2：offset >= 0，检查是否超出该月
            let next_month_start = Self::from_period(Period::from_months(month_id + 1));
            let next_offset = self.diff(next_month_start);

            if next_offset.is_non_negative() {
                // 情况2a：next_offset >= 0 → 估算偏小，实际月份 = 估算 + 1
                month_id += 1;
                offset = next_offset;
            }
            // 情况2b：next_offset < 0 → 实际月份 = 估算，offset 正确
        }

        (Period::from_months(month_id), offset)
    }

    // ============================================================
    // 字段读取
    // ============================================================

    

    /// 获取年份
    pub const fn year(&self) -> i64 {
        let (period, _) = self.split();
        // 转换为绝对 Period（0-based）
        let abs = BASE_STORAGE.add(period);
        // 0-based 下 1 月（month=0）是当年第一个月，年份无需调整
        abs.as_years()
    }

    /// 获取月份（1-12）
    pub const fn month(&self) -> i64 {
        let (period, _) = self.split();
        let abs = BASE_STORAGE.add(period);
        abs.month() + 1 // 0-based → 1-based: 0→1月, 11→12月
    }

    /// 获取日期（1-31）
    pub const fn day(&self) -> i64 {
        let (_, offset) = self.split();
        BASE_IN_MONTH.add(offset).as_days()
    }

    /// 获取小时（0-23）
    pub const fn hour(&self) -> i64 { self.timestamp.hour() }
    /// 获取分钟（0-59）
    pub const fn minute(&self) -> i64 { self.timestamp.minute() }
    /// 获取秒（0-59）
    pub const fn second(&self) -> i64 { self.timestamp.second() }
    /// 获取毫秒（0-999）
    pub const fn millis(&self) -> i64 { self.timestamp.millis() }

    /// 获取年、月、日三元组（一次性计算，避免重复 split）
    pub const fn ymd(&self) -> (i64, i64, i64) {
        let (period, offset) = self.split();
        let abs = BASE_STORAGE.add(period);
        let year = abs.as_years();
        let month = abs.month() + 1; // 0-based → 1-based
        let day = BASE_IN_MONTH.add(offset).as_days();
        (year, month, day)
    }

    /// 获取日期时间元组 (年,月,日,时,分,秒,毫秒)
    pub const fn ymd_hms(&self) -> (i64, i64, i64, i64, i64, i64, i64) {
        let (year, month, day) = self.ymd();
        (year, month, day, self.hour(), self.minute(), self.second(), self.millis())
    }

    // ============================================================
    // 字段设置（链式调用，返回新的 DateTime）
    // ============================================================

    /// 设置年份（保留月、日、时间）
    pub const fn with_year(self, v: i64) -> Self {
        let (period, offset) = self.split();
        let abs = BASE_STORAGE.add(period);
        let month_0based = abs.month(); // 0-based

        // from_years(v) 定位到 v 年 0 月，m() 增量到目标月
        let new_period = Period::from_years(v)
            .m(month_0based)  // 增量，0-based，无需修正
            .sub(BASE_STORAGE);  // 0-based → 相对月数

        Self::from_period(new_period).add(offset)
    }

    /// 设置月份（保留年、日、时间）
    ///
    /// v 为 1-based 输入（1-12），走输入路径用 BASE_CALENDAR 修正。
    pub const fn with_month(self, v: i64) -> Self {
        let (period, offset) = self.split();
        let abs = BASE_STORAGE.add(period);
        let year = abs.as_years();

        // from_years(year).m(v)：构造 1-based 绝对年月
        // .sub(BASE_CALENDAR)：1-based → 相对月数
        let new_period = Period::from_years(year)
            .m(v)             // 1-based，用户输入
            .sub(BASE_CALENDAR);            // 1-based 基准修正

        Self::from_period(new_period).add(offset)
    }

    /// 设置日期（保留年、月、时间）
    pub const fn with_day(self, v: i64) -> Self {
        self.d(v-self.day())
    }

    /// 设置小时
    pub const fn with_hour(self, v: i64) -> Self {
        Self {
            timestamp: self.timestamp.with_hour(v)
        }
    }

    /// 设置分钟
    pub const fn with_minute(self, v: i64) -> Self {
        Self {
            timestamp: self.timestamp.with_minute(v)
        }
    }

    /// 设置秒
    pub const fn with_second(self, v: i64) -> Self {
        Self {
            timestamp: self.timestamp.with_second(v)
        }
    }

    /// 设置毫秒
    pub const fn with_millis(self, v: i64) -> Self {
        Self {
            timestamp: self.timestamp.with_millis(v)
        }
    }
  
    // ============================================================
    // 偏移操作（链式调用，返回新的 DateTime）
    // ============================================================

    /// 穿越指定时段（const 版本的 `+ Period`）
    ///
    /// 这是"粗略"偏移，月份长度不固定（28-31天），
    /// 因此结果可能存在 ±3天 的误差。
    pub const fn cross(self, period: Period) -> Self {
        let (period_part, offset) = self.split();
        let new_period = period_part.add(period);
        Self::from_period(new_period).add(offset)
    }

     /// 添加年（粗略偏移）
    pub const fn y(self, years: i64) -> Self {
         self.cross(Period::from_years(years))
    }

    /// 添加月（粗略偏移）
    pub const fn m(self, months: i64) -> Self {
        self.cross(Period::from_months(months))
    }

    /// 添加天
    pub const fn d(self, days: i64) -> Self {
        Self { timestamp: self.timestamp.d(days) }
    }

    /// 添加小时
    pub const fn h(self, hours: i64) -> Self {
        Self { timestamp: self.timestamp.h(hours) }
    }

    /// 添加分钟
    pub const fn min(self, mins: i64) -> Self {
        Self { timestamp: self.timestamp.min(mins) }
    }

    /// 添加秒
    pub const fn s(self, secs: i64) -> Self {
        Self { timestamp: self.timestamp.s(secs) }
    }

    /// 添加毫秒
    pub const fn ms(self, ms: i64) -> Self {
        Self { timestamp: self.timestamp.ms(ms) }
    }

    /// 添加精确时长
    pub const fn add(self, duration: Duration) -> Self {
        Self{ timestamp: self.timestamp.add(duration)}
    }

    /// 减少精确时长
    pub const fn sub(self, duration: Duration) -> Self {
        Self{ timestamp: self.timestamp.sub(duration)}
    }

    // ============================================================
    // 比较与计算
    // ============================================================

    /// 计算两个时间点的差值
    pub const fn diff(self, other: Self) -> Duration {
        self.timestamp.sub(other.timestamp)
    }

    // ============================================================
    // const 比较方法
    // ============================================================

    /// const 版本的小于比较
    pub const fn lt(self, other: Self) -> bool {
        self.timestamp.lt(other.timestamp)
    }

    /// const 版本的小于等于比较
    pub const fn le(self, other: Self) -> bool {
        self.timestamp.le(other.timestamp)
    }

    /// const 版本的等于比较
    pub const fn eq(self, other: Self) -> bool {
        self.timestamp.eq(other.timestamp)
    }

    // ============================================================
    // 时区转换
    // ============================================================

    /// 显示为目标时区（指定时间 → 目标时区）
    #[inline(always)]
    pub const fn to_timezone<const TARGET_MS: i64>(self) -> DateTime<TARGET_MS> {
        let offset: Duration = Duration::from_millis(TARGET_MS-OFFSET_MS);
        DateTime::<TARGET_MS> { timestamp: self.timestamp.add(offset) }
    }

    //显示为UNIX时间
    pub const fn to_unix_duration(self) -> Duration {
        self.timestamp.sub(Self::UNIX_EPOCH.as_duration())
    }

    // ============================================================
    // 视图方法
    // ============================================================

    /// 获取内部 Duration（指定时间）
    pub const fn as_duration(&self) -> Duration {
        self.timestamp
    }

    // ============================================================
    // 字符串格式化
    // ============================================================

    /// 格式化为 ISO 8601 字符串（带时区偏移后缀）
    ///
    /// - `Timezone::BEIJING` → `+08:00`
    /// - `Timezone::UTC`     → `+00:00`
    /// - `Timezone::NEWYORK` → `-05:00`
    /// - `Timezone::INDIA`   → `+05:30`
    pub fn to_iso_string(&self) -> String {
        let (y, m, d, h, min, s, ms) = self.ymd_hms();

        // 用 Duration 分解偏移：符号 + 绝对值
        let (sign, oh, om, _) = Duration::from_millis(OFFSET_MS).as_hms_signed();
        let sign_char = if sign < 0 { '-' } else { '+' };

        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}{:02}:{:02}",
            y, m, d, h, min, s, ms, sign_char, oh, om
        )
    }

    /// 格式化为日期字符串
    ///
    /// 格式：`YYYY-MM-DD`
    pub fn to_date_string(&self) -> String {
        let (y, m, d) = self.ymd();
        format!("{:04}-{:02}-{:02}", y, m, d)
    }

    /// 格式化为时间字符串
    ///
    /// 格式：`hh:mm:ss.sss`
    pub fn to_time_string(&self) -> String {
        format!("{:02}:{:02}:{:02}.{:03}", self.hour(), self.minute(), self.second(), self.millis())
    }
}

// ============================================================
// 运算符重载
// ============================================================

impl<const OFFSET_MS: i64> Add<Duration> for DateTime<OFFSET_MS> {
    type Output = Self;
    fn add(self, rhs: Duration) -> Self {
        Self {
            timestamp: self.timestamp + rhs,
        }
    }
}

impl<const OFFSET_MS: i64> Sub<Duration> for DateTime<OFFSET_MS> {
    type Output = Self;
    fn sub(self, rhs: Duration) -> Self {
        self.sub(rhs)
    }
}

impl<const OFFSET_MS: i64> Sub<DateTime<OFFSET_MS>> for DateTime<OFFSET_MS> {
    type Output = Duration;
    fn sub(self, rhs: DateTime<OFFSET_MS>) -> Duration {
        self.timestamp - rhs.timestamp
    }
}

impl<const OFFSET_MS: i64> Add<Period> for DateTime<OFFSET_MS> {
    type Output = Self;
    fn add(self, rhs: Period) -> Self {
        self.cross(rhs)  // 委托给 const 方法
    }
}


// ============================================================
// 工具方法（验证split方法中，平均月误差不超过3天）
// ============================================================
#[cfg(test)]
mod stats {
    use super::*;
    /// 统计 4800个月（400年）中每个月的偏差
    /// 返回：(总月数, 偏小月数, 刚好月数, 偏大月数, 最大正偏差ms, 最大负偏差ms, 刚好月份列表)
    #[test]
    fn analyze_4800_months(){
        let mut less = 0;     // diff < 0
        let mut exact = 0;    // diff = 0
        let mut greater = 0;  // diff > 0
        let mut max_positive = 0;
        let mut max_negative = 0;
        
        for month_id in 0..MONTHS_PER_400_YEARS {
            let theory = month_id * AVG_MS_PER_MONTH;
            let start = BeijingDateTime::from_period(Period::from_months(month_id)).timestamp.as_millis();
            let diff = start - theory;
            
            if diff < 0 {
                less += 1;
                if diff < max_negative { max_negative = diff; }
            } else if diff > 0 {
                greater += 1;
                if diff > max_positive { max_positive = diff; }
            } else {
                exact += 1;
            }
        }
        assert_eq!((less, exact, greater, max_positive, max_negative), (1227, 2, 3571, 251802000, -127656000)); // 确认平均月法，正偏差小于3天，负偏差小于1.5天 
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ============================================================
    // 构造方法测试
    // ============================================================

    #[test]
    fn test_from_duration() {
        let dt = BeijingDateTime::from_duration(Duration::from_days(0));
        assert_eq!(dt.as_duration().as_millis(), 0);
        assert_eq!(dt.ymd_hms(), (2000, 3, 1, 0, 0, 0, 0));
    }

    #[test]
    fn test_from_period() {
        // 2000年3月
        let dt = BeijingDateTime::from_period(Period::from_months(0));
        assert_eq!(dt.ymd_hms(), (2000, 3, 1, 0, 0, 0, 0));

        // 2000年4月
        let dt = BeijingDateTime::from_period(Period::from_months(1));
        assert_eq!(dt.ymd_hms(), (2000, 4, 1, 0, 0, 0, 0));

        // 2001年1月
        let dt = BeijingDateTime::from_period(Period::from_months(10));
        assert_eq!(dt.ymd_hms(), (2001, 1, 1, 0, 0, 0, 0));

        // 2001年2月
        let dt = BeijingDateTime::from_period(Period::from_months(11));
        assert_eq!(dt.ymd_hms(), (2001, 2, 1, 0, 0, 0, 0));

        // 2001年3月
        let dt = BeijingDateTime::from_period(Period::from_months(12));
        assert_eq!(dt.ymd_hms(), (2001, 3, 1, 0, 0, 0, 0));
    }

    #[test]
    fn test_from_ymd() {
        // 基准点
        let dt = BeijingDateTime::from_ymd(2000, 3, 1);
        assert_eq!(dt.as_duration().as_millis(), 0);
        assert_eq!(dt.ymd_hms(), (2000, 3, 1, 0, 0, 0, 0));

        // 普通日期
        let dt = BeijingDateTime::from_ymd(2026, 7, 11);
        assert_eq!(dt.ymd_hms(), (2026, 7, 11, 0, 0, 0, 0));

        // 年末
        let dt = BeijingDateTime::from_ymd(2026, 12, 31);
        assert_eq!(dt.ymd_hms(), (2026, 12, 31, 0, 0, 0, 0));

        // 年初
        let dt = BeijingDateTime::from_ymd(2026, 1, 1);
        assert_eq!(dt.ymd_hms(), (2026, 1, 1, 0, 0, 0, 0));

        // 闰年2月29日
        let dt = BeijingDateTime::from_ymd(2024, 2, 29);
        assert_eq!(dt.ymd_hms(), (2024, 2, 29, 0, 0, 0, 0));
    }

    // ============================================================
    // 字段读取测试
    // ============================================================

    #[test]
    fn test_fields() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11)
            .h(14)
            .min(30)
            .s(15)
            .ms(500);

        assert_eq!(dt.year(), 2026);
        assert_eq!(dt.month(), 7);
        assert_eq!(dt.day(), 11);
        assert_eq!(dt.hour(), 14);
        assert_eq!(dt.minute(), 30);
        assert_eq!(dt.second(), 15);
        assert_eq!(dt.millis(), 500);
    }

    #[test]
    fn test_ymd() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11);
        assert_eq!(dt.ymd(), (2026, 7, 11));

        let dt = BeijingDateTime::from_ymd(2026, 1, 1);
        assert_eq!(dt.ymd(), (2026, 1, 1));
    }

    #[test]
    fn test_field_read_performance() {
        // 验证单字段读取的正确性
        let dt = BeijingDateTime::from_ymd(2024, 1, 1);
        assert_eq!(dt.year(), 2024);
        assert_eq!(dt.month(), 1);
        assert_eq!(dt.day(), 1);

        let dt = BeijingDateTime::from_ymd(2024, 12, 31);
        assert_eq!(dt.year(), 2024);
        assert_eq!(dt.month(), 12);
        assert_eq!(dt.day(), 31);
    }

    // ============================================================
    // 字段设置测试
    // ============================================================

    #[test]
    fn test_with_year() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let dt2 = dt.with_year(2027);
        assert_eq!(dt2.ymd_hms(), (2027, 7, 11, 14, 30, 0, 0));
    }

    #[test]
    fn test_with_month() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let dt2 = dt.with_month(12);
        assert_eq!(dt2.ymd_hms(), (2026, 12, 11, 14, 30, 0, 0));
    }

    #[test]
    fn test_with_day() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let dt2 = dt.with_day(20);
        assert_eq!(dt2.ymd_hms(), (2026, 7, 20, 14, 30, 0, 0));
    }

    #[test]
    fn test_with_hour() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let dt2 = dt.with_hour(8);
        assert_eq!(dt2.ymd_hms(), (2026, 7, 11, 8, 30, 0, 0));
    }

    #[test]
    fn test_with_minute() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let dt2 = dt.with_minute(45);
        assert_eq!(dt2.ymd_hms(), (2026, 7, 11, 14, 45, 0, 0));
    }

    #[test]
    fn test_with_second() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30).s(15);
        let dt2 = dt.with_second(0);
        assert_eq!(dt2.ymd_hms(), (2026, 7, 11, 14, 30, 0, 0));
    }

    #[test]
    fn test_with_millis() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30).s(15).ms(500);
        let dt2 = dt.with_millis(0);
        assert_eq!(dt2.ymd_hms(), (2026, 7, 11, 14, 30, 15, 0));
    }

    // ============================================================
    // 链式偏移测试
    // ============================================================

    #[test]
    fn test_chain_physical() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11)
            .h(5)
            .min(30)
            .s(15)
            .ms(500);

        assert_eq!(dt.ymd_hms(), (2026, 7, 11, 5, 30, 15, 500));
    }

    #[test]
    fn test_chain_calendar() {
        // 月份穿越（1月31日 + 1月 → 3月3日，因为2月只有28天）
        let dt = BeijingDateTime::from_ymd(2026, 1, 31)
            .m(1);
        assert_eq!(dt.ymd_hms(), (2026, 3, 3, 0, 0, 0, 0));

        // 年份穿越（闰年2月29日 + 1年 → 下一年3月1日）
        let dt = BeijingDateTime::from_ymd(2024, 2, 29)
            .y(1);
        assert_eq!(dt.ymd_hms(), (2025, 3, 1, 0, 0, 0, 0));

        // 混合穿越
        let dt = BeijingDateTime::from_ymd(2026, 7, 11)
            .m(3)
            .y(1)
            .h(5)
            .min(30);
        assert_eq!(dt.ymd_hms(), (2027, 10, 11, 5, 30, 0, 0));
    }

    #[test]
    fn test_cross() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11);
        let dt2 = dt.cross(Period::from_months(3));
        assert_eq!(dt2.ymd_hms(), (2026, 10, 11, 0, 0, 0, 0));

        let dt3 = dt.cross(Period::from_years(1));
        assert_eq!(dt3.ymd_hms(), (2027, 7, 11, 0, 0, 0, 0));
    }

    #[test]
    fn test_add() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11);
        let dt2 = dt.add(Duration::from_days(5).h(3).min(30));
        assert_eq!(dt2.ymd_hms(), (2026, 7, 16, 3, 30, 0, 0));
    }

    // ============================================================
    // 运算测试
    // ============================================================

    #[test]
    fn test_diff() {
        let dt1 = BeijingDateTime::from_ymd(2026, 7, 11);
        let dt2 = dt1.add(Duration::from_days(5).h(3));
        let diff = dt2.diff(dt1);
        assert_eq!(diff.as_days(), 5);
        assert_eq!(diff.as_hours(), 5 * 24 + 3);
    }

    #[test]
    fn test_operator_add() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11);
        let dt2 = dt + Duration::from_days(5).h(3).min(30);
        assert_eq!(dt2.ymd_hms(), (2026, 7, 16, 3, 30, 0, 0));
    }

    #[test]
    fn test_operator_sub_duration() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let dt2 = dt - Duration::from_hours(5).min(30);
        assert_eq!(dt2.ymd_hms(), (2026, 7, 11, 9, 0, 0, 0));
    }

    #[test]
    fn test_operator_sub_datetime() {
        let dt1 = BeijingDateTime::from_ymd(2026, 7, 11);
        let dt2 = dt1.add(Duration::from_days(5).h(3));
        let diff = dt2 - dt1;
        assert_eq!(diff.as_days(), 5);
        assert_eq!(diff.as_hours(), 5 * 24 + 3);
    }

    #[test]
    fn test_operator_add_period() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11);
        let dt2 = dt + Period::from_months(3);
        assert_eq!(dt2.ymd_hms(), (2026, 10, 11, 0, 0, 0, 0));

        // 月末边界：1月31日 + 1月 = 3月3日（2月只有28天，溢出3天）
        let dt = BeijingDateTime::from_ymd(2026, 1, 31);
        let dt2 = dt + Period::from_months(1);
        assert_eq!(dt2.ymd_hms(), (2026, 3, 3, 0, 0, 0, 0));
    }

    // ============================================================
    // 时区转换测试
    // ============================================================

    #[test]
    fn test_to_timezone() {
        // 指定时间 → UTC（UTC+8 减去 8 小时）
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let dt_utc: UtcDateTime = dt.to_timezone();
        assert_eq!(dt_utc.ymd_hms(), (2026, 7, 11, 6, 30, 0, 0));
    }

    // ============================================================
    // 字符串格式化测试
    // ============================================================

    #[test]
    fn test_to_iso_string() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30).s(15).ms(500);
        assert_eq!(dt.to_iso_string(), "2026-07-11T14:30:15.500+08:00");
    }

    #[test]
    fn test_to_iso_string_utc() {
        let dt = UtcDateTime::from_ymd(2026, 7, 11).h(6).min(30).s(15).ms(500);
        assert_eq!(dt.to_iso_string(), "2026-07-11T06:30:15.500+00:00");
    }

    #[test]
    fn test_to_iso_string_india() {
        let dt = DateTime::<{ Timezone::INDIA }>::from_ymd(2026, 7, 11).h(12);
        assert_eq!(dt.to_iso_string(), "2026-07-11T12:00:00.000+05:30");
    }

    #[test]
    fn test_to_iso_string_newyork() {
        let dt = DateTime::<{ Timezone::NEWYORK }>::from_ymd(2026, 7, 11).h(1).min(30);
        assert_eq!(dt.to_iso_string(), "2026-07-11T01:30:00.000-05:00");
    }

    #[test]
    fn test_to_date_string() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11);
        assert_eq!(dt.to_date_string(), "2026-07-11");
    }

    #[test]
    fn test_to_time_string() {
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30).s(15).ms(500);
        assert_eq!(dt.to_time_string(), "14:30:15.500");
    }

    // ============================================================
    // Const 上下文测试
    // ============================================================

    #[test]
    fn test_const_context() {
        const DT: BeijingDateTime = BeijingDateTime::from_ymd(2026, 7, 11);
        const DT2: BeijingDateTime = DT.add(Duration::from_hours(5));
        const DT3: BeijingDateTime = DT.cross(Period::from_months(3));
        const DIFF: Duration = DT2.diff(DT);

        assert_eq!(DT.ymd_hms(), (2026, 7, 11, 0, 0, 0, 0));
        assert_eq!(DT2.ymd_hms(), (2026, 7, 11, 5, 0, 0, 0));
        assert_eq!(DT3.ymd_hms(), (2026, 10, 11, 0, 0, 0, 0));
        assert_eq!(DIFF.as_hours(), 5);
    }

    // ============================================================
    // 边界情况测试
    // ============================================================

    #[test]
    fn test_boundary_dates() {
        // 闰年2月29日
        let dt = BeijingDateTime::from_ymd(2024, 2, 29);
        assert_eq!(dt.ymd_hms(), (2024, 2, 29, 0, 0, 0, 0));

        // 跨年
        let dt = BeijingDateTime::from_ymd(2026, 12, 31);
        assert_eq!(dt.ymd_hms(), (2026, 12, 31, 0, 0, 0, 0));

        // 跨月边界：1月31日 + 1月（2月只有28天，溢出到3月3日）
        let dt = BeijingDateTime::from_ymd(2026, 1, 31)
            .m(1);
        assert_eq!(dt.ymd_hms(), (2026, 3, 3, 0, 0, 0, 0));

        // 大月 → 小月：1月31日 + 2月 = 3月31日（正常）
        let dt = BeijingDateTime::from_ymd(2026, 1, 31)
            .m(2);
        assert_eq!(dt.ymd_hms(), (2026, 3, 31, 0, 0, 0, 0));
    }

    // ============================================================
    // 一致性测试
    // ============================================================

    #[test]
    fn test_roundtrip() {
        // BeijingDateTime → ymd → BeijingDateTime 往返转换应保持一致
        let original = BeijingDateTime::from_ymd(2026, 7, 11)
            .h(14)
            .min(30)
            .s(15)
            .ms(500);

        let (y, m, d, h, min, s, ms) = original.ymd_hms();
        let reconstructed = BeijingDateTime::from_ymd(y, m, d)
            .h(h)
            .min(min)
            .s(s)
            .ms(ms);

        assert_eq!(original.timestamp.as_millis(), reconstructed.timestamp.as_millis());
    }

    #[test]
    fn test_ymd_consistency() {
        // 验证 ymd() 和 ymd_hms() 的前三个字段一致
        let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let (y1, m1, d1) = dt.ymd();
        let (y2, m2, d2, _, _, _, _) = dt.ymd_hms();
        assert_eq!((y1, m1, d1), (y2, m2, d2));
    }

    #[test]
    fn test_to_timezone_chain() {
        let bj = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
        let utc: UtcDateTime = bj.to_timezone();
        let ny: DateTime<{ Timezone::NEWYORK }> = utc.to_timezone();
        assert_eq!(ny.ymd_hms(), (2026, 7, 11, 1, 30, 0, 0));

        // 同类型调用恒等
        let utc2: UtcDateTime = utc.to_timezone();
        assert_eq!(utc2.ymd_hms(), utc.ymd_hms());
    }
}