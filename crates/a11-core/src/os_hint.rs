//! 操作系统预判（IT 确认界面用）：把采集原文映射成 Win10 / Win11 二选一建议。
//!
//! 设计约束（2026-12-20 用户定调）：
//! - 本系统只运行在 Win10 / Win11，候选范围就是 2 选 1；IT 仍可输入别的版本（如 Win7）；
//! - 判断逻辑**照搬旧 pc_ledger**：
//!   1) `pc/system.rs::query_cpu_and_os`：长版本串包含 "Windows 10"/"Windows 11" 即判定；
//!   2) `terminal/os.rs::version_str`：build >= 22000 → Win11，>= 10240 → Win10，
//!      否则保留 `Windows (build <n>)` 原样（旧代码不猜测、不升级）；
//! - 采集层不碰：本模块只读原始串给建议，原文照常显示给 IT；确认权永远在 IT。
//! - 颜色档位复用 `BrandLevel`：精确认出绿、旧规则按 build 认出绿；
//!   规则认不出的新写法红（与品牌/CPU/GPU 同口径）。

use serde::{Deserialize, Serialize};

use crate::brand_hint::BrandLevel;

/// 仅两个候选；其余版本由 IT 自行输入（如 Win7）。
pub const OS_CHOICES: &[&str] = &["Win10", "Win11"];

/// 旧 `terminal/os.rs::version_str` 的阈值，原样搬过来，不臆造新边界。
const WIN11_MIN_BUILD: u32 = 22000;
const WIN10_MIN_BUILD: u32 = 10240;

/// 操作系统预判结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OsHint {
    /// 建议值：Win10 / Win11；认不出时为原文（IT 可改成 Win7 等）。
    pub value: String,
    /// 置信度 0~1。
    pub confidence: f32,
    /// 背景色档位。
    pub level: BrandLevel,
    /// 来源：`long_os_version`（字符串命中）/ `build`（build 号换算）/ `none`。
    pub source: String,
    /// 可解释说明。
    pub reason: String,
}

fn hint(value: String, confidence: f32, level: BrandLevel, source: &str, reason: String) -> OsHint {
    OsHint { value, confidence, level, source: source.into(), reason }
}

fn unknown(raw: &str) -> OsHint {
    // 原文保持不变：旧代码对低版本/Arm/未来版本都只保留 `Windows (build n)`。
    let fallback = if raw.trim().is_empty() { String::new() } else { raw.trim().to_string() };
    hint(
        fallback,
        0.0,
        BrandLevel::Danger,
        "none",
        "旧规则认不出的版本，保留采集原文，请 IT 二选一或输入其它版本（如 Win7）".into(),
    )
}

/// 从任意原始串里取 build 号（大小写不敏感，容忍 "build 19045"、"Build:19045"）。
fn extract_build(raw: &str) -> Option<u32> {
    let lower = raw.to_lowercase();
    let pos = lower.find("build")?;
    let tail = &raw[pos + "build".len()..];
    let digits: String = tail
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// 预判主入口：长版本串字符串命中 → build 号换算 → 未知（红、保留原文）。
pub fn predict(raw: &str) -> OsHint {
    let key = raw.trim().to_lowercase();
    if key.is_empty() {
        return unknown(raw);
    }

    // 1) 旧 pc/system.rs：System::long_os_version() 包含 "Windows 10"/"Windows 11"。
    //    先判 11 再判 10，避免 "Windows 10" 被 "Windows 11" 误伤（两者无包含关系，顺序只为明确）。
    let compact = key.replace([' ', '_'], "");
    if compact.contains("windows11") || compact.contains("win11") {
        return hint(
            "Win11".into(),
            0.99,
            BrandLevel::Safe,
            "long_os_version",
            "版本串明确含 Windows 11（旧 pc/system.rs 判定）".into(),
        );
    }
    if compact.contains("windows10") || compact.contains("win10") {
        return hint(
            "Win10".into(),
            0.99,
            BrandLevel::Safe,
            "long_os_version",
            "版本串明确含 Windows 10（旧 pc/system.rs 判定）".into(),
        );
    }

    // 2) 旧 terminal/os.rs：CurrentBuildNumber → 版本字符串。
    if let Some(build) = extract_build(raw) {
        if build >= WIN11_MIN_BUILD {
            return hint(
                "Win11".into(),
                0.95,
                BrandLevel::Safe,
                "build",
                format!("build {build} >= {WIN11_MIN_BUILD}（旧 terminal/os.rs 判定）"),
            );
        }
        if build >= WIN10_MIN_BUILD {
            return hint(
                "Win10".into(),
                0.95,
                BrandLevel::Safe,
                "build",
                format!("build {build} >= {WIN10_MIN_BUILD}（旧 terminal/os.rs 判定）"),
            );
        }
        // 低版本保留原样：旧代码输出 "Windows (build 7601)"，不擅自改写成 Win7。
        return unknown(raw);
    }

    unknown(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_os_version_maps_win10_win11() {
        let a = predict("Windows 11 专业版");
        assert_eq!(a.value, "Win11");
        assert_eq!(a.source, "long_os_version");
        assert_eq!(a.level, BrandLevel::Safe);
        let b = predict("Windows 10 企业版");
        assert_eq!(b.value, "Win10");
        assert_eq!(b.level, BrandLevel::Safe);
    }

    #[test]
    fn build_threshold_matches_old_code() {
        assert_eq!(predict("Windows (build 22000)").value, "Win11");
        assert_eq!(predict("Windows (build 26100)").value, "Win11");
        assert_eq!(predict("Windows (build 10240)").value, "Win10");
        assert_eq!(predict("Windows (build 19045)").value, "Win10");
        assert_eq!(predict("Windows (build 21999)").value, "Win10");
    }

    #[test]
    fn unknown_keeps_raw_and_is_danger() {
        let h = predict("Windows (build 7601)");
        assert_eq!(h.value, "Windows (build 7601)");
        assert_eq!(h.level, BrandLevel::Danger);
        assert_eq!(h.source, "none");
        let h2 = predict("Win7 旗舰版");
        assert_eq!(h2.value, "Win7 旗舰版");
        assert_eq!(h2.level, BrandLevel::Danger);
    }

    #[test]
    fn empty_raw_is_danger() {
        let h = predict("  ");
        assert_eq!(h.value, "");
        assert_eq!(h.level, BrandLevel::Danger);
    }
}
