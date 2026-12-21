//! 显卡型号简化（判例反馈闭环）：为「显卡」字段从采集原始串给出简化建议。
//!
//! 边界（2026-12-20 用户定调）：采集层**不碰**——IT 要看原始串；简化只发生在 IT
//! 确认界面第三列，且永远是"建议"（黄底），IT 可改，确认权在 IT。
//!
//! 规则来源：移植自旧版 pc_ledger `pc/gpu.rs::Gpu::simplified_name()`：
//!   1) 剥厂商前缀 AMD / NVIDIA / Intel(R) / Intel / ATI / Matrox / Microsoft；
//!   2) 剥系列词 GeForce / Radeon / Quadro / Arc / Iris；
//!   3) 剥尾词 Series / Graphics / Device / Driver / Controller / Adapter / Dedicated；
//! 老代码依赖 gpu_type（独显才剥 GeForce/Radeon）与 adapter_ram（追加 NG）；
//! 新采集只有一行 Name 字符串，故：见系列词就剥（不判类型），显存只**保留原文自带的**
//! （如 `RTX 3060 12G` 的 `12G` 不剥），不凭空追加。
//!
//! 新写法（Intel Arc / RTX 50 系等老词表认不出）走**通用 token 提取**：保留"字母+数字"
//! 组合作为型号主干（A770 / 5090 / 9070XT），剥纯描述词——这样新系列出了不用改词表。
//!
//! 判例闭环：精确命中→绿；相似→黄；规则→黄；都不行→黄、空建议 IT 手填。
//! 与 brand_hint / cpu_hint 同构：复用 normalize_key + bigram 相似度，纯 std 零依赖。

use serde::{Deserialize, Serialize};

use crate::brand_hint::{normalize_key, similarity, BrandLevel};

/// 一条 IT 确认判例：归一化原文 → 简化串，count 为确认次数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuPrecedent {
    pub raw: String,
    pub short: String,
    pub count: u32,
}

/// 简化预判结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuHint {
    /// 建议简化串；空 = 无法给出建议，IT 必须手填。
    pub short: String,
    pub confidence: f32,
    pub level: BrandLevel,
    /// 来源：`precedent` / `rule` / `generic` / `none`。
    pub source: String,
    pub reason: String,
}

fn hint(short: String, confidence: f32, level: BrandLevel, source: &str, reason: String) -> GpuHint {
    GpuHint { short, confidence, level, source: source.into(), reason }
}

/// 大小写不敏感地去掉商标标记。
fn strip_trademarks(s: &str) -> String {
    let mut out = s.to_string();
    for mark in ["(r)", "(tm)", "(c)"] {
        loop {
            let low = out.to_lowercase();
            if let Some(pos) = low.find(mark) {
                out.replace_range(pos..pos + mark.len(), "");
            } else {
                break;
            }
        }
    }
    for mark in ["®", "™", "©"] {
        out = out.replace(mark, "");
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 厂商 / 系列 / 尾词（小写比较，大小写不敏感）。
const VENDOR_PREFIXES: &[&str] = &[
    "nvidia", "amd", "intel", "ati", "matrox", "microsoft", "3dfx", "qualcomm",
];
const SERIES_WORDS: &[&str] = &[
    "geforce", "radeon", "quadro", "firepro", "arc", "iris", "vga", "radon",
];
const TAIL_WORDS: &[&str] = &[
    "series", "graphics", "device", "driver", "controller", "adapter", "dedicated",
    "processor", "with", "gpu", "card",
];

/// 判 token 是否为显存容量写法（保留）：12G / 16GB / 8G / 2048MB。
fn is_vram_token(t: &str) -> bool {
    let u = t.to_uppercase();
    if u.ends_with('G') || u.ends_with("GB") {
        let digits: String = u.chars().take_while(|c| c.is_ascii_digit()).collect();
        return !digits.is_empty();
    }
    if u.ends_with("MB") {
        let digits: String = u.chars().take_while(|c| c.is_ascii_digit()).collect();
        return !digits.is_empty();
    }
    false
}

/// 判 token 是否"可能是型号主干"：含数字且含字母（RTX / 5090 / A770 / 9070XT / 7）。
fn is_model_token(t: &str) -> bool {
    let u = t.to_uppercase();
    let has_digit = u.chars().any(|c| c.is_ascii_digit());
    let has_alpha = u.chars().any(|c| c.is_ascii_alphabetic());
    // 纯数字且 >=3 位也算型号（如 RTX 5090 拆开时的 5090）
    let pure_long_num = has_digit && !has_alpha && u.len() >= 3;
    (has_digit && has_alpha) || pure_long_num
}

/// 老规则简化（固定词表）：剥前缀 → 剥系列 → 剥尾词；保留显存与型号 token。
/// 返回 (结果, 是否实际改动)。
fn rule_shorten(raw: &str) -> (String, bool) {
    let cleaned = strip_trademarks(raw);
    let mut toks: Vec<String> = cleaned.split_whitespace().map(|s| s.to_string()).collect();
    let before = toks.join(" ");

    // 1) 剥厂商前缀（只剥开头的第一个）
    if let Some(first) = toks.first() {
        let f = first.to_lowercase();
        if VENDOR_PREFIXES.iter().any(|v| f == *v || f.starts_with(&format!("{v} "))) {
            toks.remove(0);
        }
    }
    // Intel 可能写成 `Intel Corporation` 两词，再剥一个
    if let Some(first) = toks.first() {
        if first.eq_ignore_ascii_case("corporation") {
            toks.remove(0);
        }
    }
    // 2) 剥系列词（连续剥，跳过 GeForce RTX 里的 RTX 不算系列——RTX 是型号主干，保留）
    while let Some(first) = toks.first() {
        let f = first.to_lowercase();
        if SERIES_WORDS.iter().any(|v| f == *v) {
            toks.remove(0);
        } else {
            break;
        }
    }
    // 3) 剥尾词（连续剥末尾的描述词，但绝不剥显存 token）
    while let Some(last) = toks.last() {
        let l = last.to_lowercase();
        if !is_vram_token(last) && TAIL_WORDS.iter().any(|v| l == *v) {
            toks.pop();
        } else {
            break;
        }
    }
    let out = toks.join(" ").trim().to_string();
    let changed = out != before;
    (out, changed)
}

/// 通用 token 提取（应对老词表认不出的新写法）：留型号 token + 显存 token，
/// 并保住紧跟型号的短字母后缀（XT / TI / SE / D / Pro），其余描述词全丢。
fn generic_shorten(raw: &str) -> String {
    let cleaned = strip_trademarks(raw);
    let toks: Vec<&str> = cleaned.split_whitespace().collect();
    let mut kept: Vec<String> = Vec::new();
    let mut last_was_model = false;
    for t in toks {
        if is_model_token(t) || is_vram_token(t) {
            kept.push(t.to_string());
            last_was_model = true;
        } else if last_was_model
            && t.chars().all(|c| c.is_ascii_alphabetic())
            && t.len() <= 3
        {
            kept.push(t.to_string());
            last_was_model = false;
        } else {
            last_was_model = false;
        }
    }
    kept.join(" ")
}

/// 预判主入口：判例精确 → 判例相似 → 固定词表规则 → 通用提取 → 无建议。
pub fn predict(raw: &str, precedents: &[GpuPrecedent]) -> GpuHint {
    let key = normalize_key(raw);
    if key.is_empty() {
        return hint(String::new(), 0.0, BrandLevel::Danger, "none", "原文为空，无法简化".into());
    }

    // 1) 判例精确命中：绿。
    if let Some(p) = precedents.iter().find(|p| p.raw == key) {
        let conf = (0.92 + (p.count.min(5) as f32) * 0.014).min(0.99);
        return hint(
            p.short.clone(),
            conf,
            BrandLevel::Safe,
            "precedent",
            format!("IT 已确认 {} 次（同款显卡判例精确命中）", p.count),
        );
    }

    // 2) 判例相似命中：黄。
    let mut best: Option<(f32, &GpuPrecedent)> = None;
    for p in precedents {
        let sim = similarity(&key, &p.raw);
        if sim >= 0.72 && best.map_or(true, |(s, _)| sim > s) {
            best = Some((sim, p));
        }
    }
    if let Some((sim, p)) = best {
        return hint(
            p.short.clone(),
            sim * 0.9,
            BrandLevel::Caution,
            "precedent",
            format!("与判例「{}」相似 {:.0}%，请核对简化值", p.raw, sim * 100.0),
        );
    }

    // 3) 固定词表规则命中（老 pc_ledger 移植）：黄。
    let (ruled, changed) = rule_shorten(raw);
    if changed && !ruled.is_empty() {
        return hint(
            ruled.clone(),
            0.6,
            BrandLevel::Caution,
            "rule",
            format!("老规则剥离厂商/系列/尾词（显存保留），建议「{}」，请核对或改成你的口径", ruled),
        );
    }

    // 4) 通用提取兜底（新写法）：黄。
    let generic = generic_shorten(raw);
    if !generic.is_empty() && generic != raw.trim() {
        return hint(
            generic.clone(),
            0.5,
            BrandLevel::Caution,
            "generic",
            format!("老词表未命中，按型号主干提取（保留字母+数字组合与显存），建议「{}」，请核对", generic),
        );
    }

    // 5) 都不行——红（规则认不出的新写法）、空建议，IT 手填。
    hint(String::new(), 0.0, BrandLevel::Danger, "none", "无判例且规则认不出的新写法，请 IT 手工填写并确认".to_string())
}

/// IT 确认反馈：记一条判例（同原文则 count+1 并更新简化值）。
pub fn record_feedback(precedents: &mut Vec<GpuPrecedent>, raw: &str, short: &str) -> bool {
    let s = short.trim().split_whitespace().collect::<Vec<_>>().join(" ");
    let key = normalize_key(raw);
    if s.is_empty() || key.is_empty() {
        return false;
    }
    if let Some(p) = precedents.iter_mut().find(|p| p.raw == key) {
        p.short = s;
        p.count = p.count.saturating_add(1);
    } else {
        precedents.push(GpuPrecedent { raw: key, short: s, count: 1 });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_rule_nvidia_amd_intel() {
        assert_eq!(rule_shorten("NVIDIA GeForce RTX 3060").0, "RTX 3060");
        assert_eq!(rule_shorten("AMD Radeon RX 6600 XT").0, "RX 6600 XT");
        assert_eq!(rule_shorten("Intel(R) UHD Graphics 630").0, "UHD Graphics 630");
    }

    #[test]
    fn vram_in_raw_is_kept() {
        assert_eq!(rule_shorten("NVIDIA GeForce RTX 3060 12G").0, "RTX 3060 12G");
        assert_eq!(rule_shorten("AMD Radeon RX 6600 16GB").0, "RX 6600 16GB");
    }

    #[test]
    fn generic_extracts_new_series() {
        // 老词表认不出 NVIDIA 之外的写法时，通用提取保留型号主干。
        assert_eq!(generic_shorten("Intel Arc A770 16G"), "A770 16G");
        assert_eq!(generic_shorten("NVIDIA GeForce RTX 5090 D"), "5090 D");
    }

    #[test]
    fn cold_start_is_caution_with_suggestion() {
        let h = predict("NVIDIA GeForce RTX 3060 12G", &[]);
        assert_eq!(h.short, "RTX 3060 12G");
        assert_eq!(h.level, BrandLevel::Caution);
        assert_eq!(h.source, "rule");
    }

    #[test]
    fn precedent_exact_then_feedback_updates_short() {
        let raw = "NVIDIA GeForce RTX 3060 12G";
        let mut ps = Vec::new();
        assert!(record_feedback(&mut ps, raw, "RTX 3060 12G"));
        let h = predict(raw, &ps);
        assert_eq!(h.source, "precedent");
        assert_eq!(h.level, BrandLevel::Safe);
        assert_eq!(h.short, "RTX 3060 12G");
        assert!(record_feedback(&mut ps, raw, "RTX 3060"));
        let h2 = predict(raw, &ps);
        assert_eq!(h2.short, "RTX 3060");
        assert_eq!(ps[0].count, 2);
    }
}
