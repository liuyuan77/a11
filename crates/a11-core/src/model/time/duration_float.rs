// ============================================================
// duration_float.rs
// ============================================================

//! Duration 浮点扩展（独立文件）
//!
//! 为科学计算场景提供 f64 ↔ Duration 的双向转换。
//! 内部始终以 i64 毫秒存储，浮点仅在入口和出口使用。
//!
//! # 精度说明
//!
//! f64 拥有 53 位尾数（1 位隐含 + 52 位显式），可精确表示绝对值 ≤ 2^53
//!（约 9.01×10^15）的所有整数。i64 最大值为 63 位（约 9.22×10^18），
//! 超出 53 位的部分最多丢失低 10 位，即最大误差不超过 1023 毫秒（不到 1.024 秒）。
//!
//! 转换为毫秒相当于 ±285 万年的精确范围，远超 EPC 项目及一般工程场景需求。
//! 在 2^53 范围内 i64 ↔ f64 往返转换完全精确，零损失。
//!

use super::Duration;

// 复用 duration.rs 中定义的常量
const MS_PER_SEC: f64 = 1000.0;
const MS_PER_MIN: f64 = 60.0 * MS_PER_SEC;
const MS_PER_HOUR: f64 = 60.0 * MS_PER_MIN;
const MS_PER_DAY: f64 = 24.0 * MS_PER_HOUR;

impl Duration {
    // ============================================================
    // 浮点构造（科学计算入口）
    // ============================================================

    /// 从 f64 秒创建时间段
    ///
    /// f64 → i64 毫秒转换，小数部分截断到毫秒精度。
    /// 例如 `1.23456789` 秒 → `1234` 毫秒。
    /// 当秒数 × 1000 超过 2^53 时，低位毫秒可能发生舍入，最大误差 < 1.024 秒。
    pub fn from_secs_f64(secs: f64) -> Self {
        Self::from_millis((secs * MS_PER_SEC) as i64)
    }

    /// 从 f64 分钟创建时间段
    pub fn from_mins_f64(mins: f64) -> Self {
        Self::from_millis((mins * MS_PER_MIN) as i64)
    }

    /// 从 f64 小时创建时间段
    pub fn from_hours_f64(hours: f64) -> Self {
        Self::from_millis((hours * MS_PER_HOUR) as i64)
    }

    /// 从 f64 天创建时间段
    pub fn from_days_f64(days: f64) -> Self {
        Self::from_millis((days * MS_PER_DAY) as i64)
    }

    // ============================================================
    // 浮点访问器（科学计算出口，量化前使用）
    // ============================================================

    /// 获取总毫秒数（f64）
    ///
    /// 当毫秒数 ≤ 2^53 时，往返转换完全精确。
    /// 超过此范围最多丢失低 10 位（< 1024 毫秒）。
    pub fn as_millis_f64(&self) -> f64 {
        self.as_millis() as f64
    }

    /// 获取总秒数（f64）
    pub fn as_secs_f64(&self) -> f64 {
        self.as_millis() as f64 / MS_PER_SEC
    }

    /// 获取总分钟数（f64）
    pub fn as_mins_f64(&self) -> f64 {
        self.as_millis() as f64 / MS_PER_MIN
    }

    /// 获取总小时数（f64）
    pub fn as_hours_f64(&self) -> f64 {
        self.as_millis() as f64 / MS_PER_HOUR
    }

    /// 获取总天数（f64）
    pub fn as_days_f64(&self) -> f64 {
        self.as_millis() as f64 / MS_PER_DAY
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_float() {
        assert_eq!(Duration::from_secs_f64(1.5).as_millis(), 1500);
        assert_eq!(Duration::from_mins_f64(0.5).as_millis(), 30_000);
        assert_eq!(Duration::from_hours_f64(0.25).as_millis(), 900_000);
    }

    #[test]
    fn test_as_float() {
        let dur = Duration::from_millis(1500);
        assert!((dur.as_secs_f64() - 1.5).abs() < f64::EPSILON);
        assert!((dur.as_mins_f64() - 0.025).abs() < f64::EPSILON);
    }

    #[test]
    fn test_roundtrip() {
        let original = 2.75;
        let dur = Duration::from_secs_f64(original);
        let recovered = dur.as_secs_f64();
        assert!((original - recovered).abs() < 0.001);
    }

    #[test]
    fn test_f64_integer_precision() {
        // 验证 2^53 范围内 i64 → f64 → i64 往返精确
        let ms: i64 = 9_007_199_254_740_991; // 2^53 - 1
        let dur = Duration::from_millis(ms);
        let recovered = dur.as_millis_f64() as i64;
        assert_eq!(ms, recovered);
    }

    #[test]
    fn test_large_value() {
        // f64 可表示极大值，转换受 i64 范围限制
        let dur = Duration::from_secs_f64(1e12); // 约 31,688 年
        assert!(dur.as_millis() > 0);
    }
}