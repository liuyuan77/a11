//! 服务器时间校准基准与全端对时（2027-01-01 定调，第一位实施）。
//!
//! 铁律：
//! - **开天期校准并固化基准**：盘古建库前校验本机时钟与参考源偏差，超容差阻断开天；
//!   通过后把基准写入 `main.server_info`（KV，零建表迁移），作为此后 A11 时间的唯一真源。
//! - **不改操作系统时钟**：A11 内部时间 = 本机 `const_time` 时钟 + 开天固化偏移；
//!   `now_internal_ms()` 是服务端权威取时入口，替代散落的裸 `datetime_i64()`。
//! - **运行期守护回拨/跳变**：服务端按上次健康时刻检测时钟倒退或突变，异常时暂停
//!   签发依赖时钟的 id、拒绝触发定时任务，并在日志/审计留痕，等校时恢复。
//! - **全端只向前对齐到服务器**：`server_now_ms` 经 `Ready` / `/api/cmd` / `/api/events`
//!   下发，客户端维护 offset 与单调时钟，不自行改写 OS 时钟、不自行裁定业务到期。

use anyhow::{bail, Result};
use const_time::{DefaultDateTime, UtcDateTime};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// 固化在 `main.server_info` 的键（与 `server_id` 同表，不新建表）。
pub const KEY_CLOCK_BASELINE: &str = "clock_baseline";
/// 默认允许的本机时钟与参考源偏差（毫秒）。超出即要求先校准 OS 时钟再开天。
pub const DEFAULT_MAX_SKEW_MS: i64 = 5_000;
/// 运行期时钟回拨 / 跳变告警阈值（毫秒）。
pub const CLOCK_DRIFT_ALERT_MS: i64 = 60_000;

/// 参考源 URL 环境变量：HTTP(S) GET 的 `Date` 响应头（RFC 7231 IMF-fixdate）。
/// 未设置时按本机 OS 时钟为基准继续开天（审计标记 `verified=false`）。
pub const ENV_TIME_REF_URL: &str = "A11_TIME_REF_URL";
/// 校时容差环境变量（毫秒），覆盖 [`DEFAULT_MAX_SKEW_MS`]。
pub const ENV_TIME_MAX_SKEW_MS: &str = "A11_TIME_MAX_SKEW_MS";

/// 本机 OS 时钟的 Unix 毫秒（北京时间真实时刻，与 const-time 默认时区无关）。
pub fn local_unix_ms() -> i64 {
    DefaultDateTime::now().to_unix_duration().as_millis()
}

/// 解析 HTTP `Date` 头（IMF-fixdate，如 `Fri, 01 Jan 2027 11:49:04 GMT`）→ Unix 毫秒。
pub fn parse_http_date(s: &str) -> Option<i64> {
    let rest = s.split_once(',').map(|(_, r)| r.trim())?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() < 5 || !parts[4].eq_ignore_ascii_case("GMT") {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let mon = match parts[1].to_ascii_uppercase().as_str() {
        "JAN" => 1, "FEB" => 2, "MAR" => 3, "APR" => 4, "MAY" => 5, "JUN" => 6,
        "JUL" => 7, "AUG" => 8, "SEP" => 9, "OCT" => 10, "NOV" => 11, "DEC" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    let hms: Vec<&str> = parts[3].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let (h, mi, s) = (hms[0].parse::<i64>().ok()?, hms[1].parse::<i64>().ok()?, hms[2].parse::<i64>().ok()?);
    // HTTP Date 恒为 GMT/UTC，必须按 UtcDateTime 解读再取 Unix 毫秒；
    // 若按默认北京时间解读会产生 8 小时系统偏差。
    Some(
        UtcDateTime::from_ymd(year, mon, day)
            .h(h)
            .min(mi)
            .s(s)
            .to_unix_duration()
            .as_millis(),
    )
}

/// 开天固化的校时基准；存 `main.server_info` 的 JSON。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockBaseline {
    /// 校准后的 A11 内部时间毫秒（北京时区，2000-03-01 基准）。
    pub calibrated_at_ms: i64,
    /// `ref_unix_ms - local_unix_ms`，A11 内部时间的固定增量。
    pub offset_ms: i64,
    /// 参考源描述：`local_os`（未外部核对）或实际 URL。
    pub ref_source: String,
    pub local_unix_ms: i64,
    pub ref_unix_ms: i64,
    /// 是否经外部参考源核对通过。
    pub verified: bool,
}

impl ClockBaseline {
    /// 未配置外部参考源时：信任本机 OS 时钟，明确标记未核对。
    pub fn local_only() -> Self {
        let local = local_unix_ms();
        Self {
            calibrated_at_ms: crate::util::datetime_i64_from_unix_ms(local),
            offset_ms: 0,
            ref_source: "local_os".to_string(),
            local_unix_ms: local,
            ref_unix_ms: local,
            verified: false,
        }
    }

    /// 校准并生成基准；偏差超过 `max_skew_ms` 直接拒绝（不静默开天）。
    pub fn calibrate(
        local_unix_ms: i64,
        ref_unix_ms: i64,
        ref_source: impl Into<String>,
        max_skew_ms: i64,
    ) -> Result<Self> {
        let offset_ms = ref_unix_ms - local_unix_ms;
        if offset_ms.abs() > max_skew_ms {
            bail!(
                "本机时钟与参考源 {src} 偏差 {offset} ms，超过容差 {max} ms；\
                 请先校准操作系统时间（如 w32tm /resync）后再开天",
                src = ref_source.into(),
                offset = offset_ms,
                max = max_skew_ms
            );
        }
        let source = ref_source.into();
        let verified = source != "local_os";
        Ok(Self {
            calibrated_at_ms: crate::util::datetime_i64_from_unix_ms(ref_unix_ms),
            offset_ms,
            ref_source: source,
            local_unix_ms,
            ref_unix_ms,
            verified,
        })
    }

    /// 校准后的 A11 权威 Unix 毫秒。
    pub fn unix_now_ms(&self) -> i64 {
        local_unix_ms() + self.offset_ms
    }

    /// 校准后的 A11 权威内部毫秒（北京时区，2000-03-01 基准）。
    pub fn now_internal_ms(&self) -> i64 {
        crate::util::datetime_i64_from_unix_ms(self.unix_now_ms())
    }

    /// 运行期漂移判断：以 `last_ok_unix_ms` 为最近健康时刻，检测回拨 / 前跳。
    pub fn health(&self, last_ok_unix_ms: i64, tolerance_ms: i64) -> ClockHealth {
        let now = self.unix_now_ms();
        if now < last_ok_unix_ms - tolerance_ms {
            ClockHealth::Backward(last_ok_unix_ms - now)
        } else if now > last_ok_unix_ms + tolerance_ms {
            ClockHealth::ForwardJump(now - last_ok_unix_ms)
        } else {
            ClockHealth::Ok
        }
    }

    /// 固化到 `main.server_info`（幂等覆盖）。
    pub fn save(&self, conn: &Connection) -> Result<()> {
        let json = serde_json::to_string(self)?;
        conn.execute(
            "INSERT OR REPLACE INTO main.server_info(k,v) VALUES (?1,?2)",
            params![KEY_CLOCK_BASELINE, json],
        )?;
        Ok(())
    }

    /// 从 `main.server_info` 读取；旧库无基准时返回 `None`。
    pub fn load(conn: &Connection) -> Result<Option<Self>> {
        let v: Option<String> = conn
            .query_row(
                "SELECT v FROM main.server_info WHERE k=?1",
                params![KEY_CLOCK_BASELINE],
                |r| r.get(0),
            )
            .optional()?;
        match v {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }
}

/// 运行期时钟健康状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockHealth {
    Ok,
    /// 时钟回拨超过阈值（毫秒）。
    Backward(i64),
    /// 时钟前跳超过阈值（毫秒，通常意味着 OS 被重新校时）。
    ForwardJump(i64),
}

/// 客户端对时钟：维护 `server_now - local_now` 偏移与单调读数。
///
/// 异常跳变（超过 [`CLOCK_DRIFT_ALERT_MS`]）忽略，避免一次脏响应把界面时间带飞；
/// `now_ms()` 保证单调，不随本机时钟回拨而倒退。
#[derive(Debug, Clone)]
pub struct ClientClock {
    offset_ms: i64,
    synced: bool,
    last_now_ms: std::sync::Arc<std::sync::Mutex<i64>>,
}

impl Default for ClientClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientClock {
    pub fn new() -> Self {
        Self {
            offset_ms: 0,
            synced: false,
            last_now_ms: std::sync::Arc::new(std::sync::Mutex::new(0)),
        }
    }

    /// 用服务器下发的内核毫秒（`server_now_ms`）对齐；返回是否采纳。
    pub fn sync(&mut self, server_now_internal_ms: i64) -> bool {
        if server_now_internal_ms <= 0 {
            return false;
        }
        let local = crate::util::datetime_i64();
        let candidate = server_now_internal_ms - local;
        if self.synced && (candidate - self.offset_ms).abs() > CLOCK_DRIFT_ALERT_MS {
            return false;
        }
        self.offset_ms = candidate;
        self.synced = true;
        true
    }

    pub fn now_ms(&self) -> i64 {
        let candidate = crate::util::datetime_i64() + self.offset_ms;
        let mut last = self.last_now_ms.lock().unwrap();
        if candidate > *last {
            *last = candidate;
        }
        *last
    }

    pub fn offset_ms(&self) -> i64 {
        self.offset_ms
    }

    pub fn synced(&self) -> bool {
        self.synced
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_date_parses_imf_fixdate() {
        assert_eq!(
            parse_http_date("Fri, 01 Jan 2027 11:49:04 GMT"),
            // 权威值：Python email.utils.mktime_tz(parsedate_tz(...)) * 1000
            Some(1_798_804_144_000)
        );
        assert_eq!(parse_http_date("not a date"), None);
        assert_eq!(parse_http_date("Fri, 01 Foo 2027 11:49:04 GMT"), None);
    }

    #[test]
    fn calibrate_accepts_small_skew_and_rejects_large() {
        let local = 1_795_761_003_000;
        let b = ClockBaseline::calibrate(local, local + 1_200, "https://time.example", 5_000).unwrap();
        assert_eq!(b.offset_ms, 1_200);
        assert!(b.verified);
        assert_eq!(b.calibrated_at_ms, crate::util::datetime_i64_from_unix_ms(local + 1_200));
        assert!(ClockBaseline::calibrate(local, local + 9_000, "https://time.example", 5_000).is_err());
    }

    #[test]
    fn baseline_saves_and_loads_in_server_info() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE main.server_info (k TEXT PRIMARY KEY, v TEXT NOT NULL DEFAULT '')", []).unwrap();
        assert!(ClockBaseline::load(&conn).unwrap().is_none());
        let b = ClockBaseline::calibrate(1_795_761_003_000, 1_795_761_002_500, "https://time.example", 5_000).unwrap();
        b.save(&conn).unwrap();
        assert_eq!(ClockBaseline::load(&conn).unwrap(), Some(b));
    }

    #[test]
    fn health_flags_backward_and_forward_jump() {
        let b = ClockBaseline::local_only();
        let ok = b.unix_now_ms();
        assert_eq!(b.health(ok, CLOCK_DRIFT_ALERT_MS), ClockHealth::Ok);
        assert_eq!(b.health(ok + CLOCK_DRIFT_ALERT_MS + 1_000, CLOCK_DRIFT_ALERT_MS), ClockHealth::Backward(CLOCK_DRIFT_ALERT_MS + 1_000));
        assert_eq!(b.health(ok - CLOCK_DRIFT_ALERT_MS - 1_000, CLOCK_DRIFT_ALERT_MS), ClockHealth::ForwardJump(CLOCK_DRIFT_ALERT_MS + 1_000));
    }

    #[test]
    fn client_clock_aligns_and_stays_monotonic() {
        let mut c = ClientClock::new();
        assert!(!c.synced());
        let local = crate::util::datetime_i64();
        assert!(c.sync(local - 2_000));
        assert_eq!(c.offset_ms(), -2_000);
        assert!(!c.sync(local + 999_999_999), "异常跳变不得采纳");
        let now = c.now_ms();
        assert!(now >= local - 2_000 && now <= local - 2_000 + 1_000);
    }
}
