//! CPU 型号简化（判例反馈闭环）：为「CPU 型号」字段从采集长串给出简化建议。
//!
//! 为什么不用固定停止词（2026-12-20 实证）：`a11-semantic::brand` 的停止词表是为
//! 「品牌及型号」字段调的（i5/i7/Ryzen 在那里是配置噪声）。搬到 CPU 型号字段会把
//! 型号主干砍光——实测 `Intel(R) Xeon(R) E-2224G CPU @ 3.50GHz` 只剩 `Intel`。
//! Intel 各代（10th/11th/12th Gen）与 AMD（Ryzen/EPYC）格式还在变，写死的规则追不上。
//!
//! 改法：判例精确 → 判例相似 → 规则保守建议，三档都给 IT 看原文与依据，确认权在 IT。
//! - 判例精确（同款 CPU 确认过）：绿，直接复用 IT 上次的简化值；
//! - 判例相似（同系列不同写法）：黄，给建议待核对；
//! - 冷启动无判例：黄，规则只剥"结构性噪声"（商标符号/@频率/厂商前缀/CPU 等尾词），
//!   保留 Xeon/Core/i5/Ryzen/EPYC 等**可能是型号主干**的词——不擅自砍，避免重蹈停止词覆辙。
//!   IT 改选后记判例，口径由判例自然沉淀，不写死。
//!
//! 与 brand_hint 同构：复用 normalize_key + bigram 相似度；不依赖 ONNX / regex。

use serde::{Deserialize, Serialize};

use crate::brand_hint::{normalize_key, similarity, BrandLevel};

/// 一条 IT 确认判例：归一化原文 → 简化串，count 为确认次数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CpuPrecedent {
    pub raw: String,
    pub short: String,
    pub count: u32,
}

/// 简化预判结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CpuHint {
    /// 建议的简化串；空 = 未能给出建议，IT 必须手填。
    pub short: String,
    /// 置信度 0~1。
    pub confidence: f32,
    /// 背景色档位（复用 safe/caution 语义：绿=肯定，黄=谨慎核对）。
    pub level: BrandLevel,
    /// 来源：`precedent` / `rule` / `none`。
    pub source: String,
    /// 可解释说明。
    pub reason: String,
}

fn hint(short: String, confidence: f32, level: BrandLevel, source: &str, reason: String) -> CpuHint {
    CpuHint { short, confidence, level, source: source.into(), reason }
}

/// 不区分大小写地去掉商标标记：(R) (TM) (C) ® ™ ©。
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

/// 判断 token 是否为"厂商/代次"前缀（可安全剥掉，非型号主干）。
fn is_vendor_prefix(tok: &str) -> bool {
    let t = tok.to_lowercase();
    if matches!(t.as_str(), "intel" | "amd" | "gen" | "processor" | "cpu") {
        return true;
    }
    // 12th / 11th / 13th / 10th / 9th … 代次标记
    let bytes = t.as_bytes();
    if bytes.len() >= 3 {
        let tail = &t[bytes.len() - 2..];
        if matches!(tail, "st" | "nd" | "rd" | "th") && t[..bytes.len() - 2].chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    false
}

/// 判断 token 是否为"结构性尾词"（频率/核心数/版本后缀，非型号主干）。
fn is_structural_tail(tok: &str) -> bool {
    let t = tok.to_lowercase();
    if matches!(t.as_str(), "cpu" | "processor" | "vpro" | "ghz" | "mhz") {
        return true;
    }
    if t.ends_with("-core") || t.ends_with(" core") {
        return true;
    }
    if t.ends_with("ghz") || t.ends_with("mhz") {
        return true;
    }
    false
}

/// 规则保守简化：只剥结构性噪声，保留可能是型号主干的词。
/// 输出黄底建议——绝不静默当高置信，IT 改选后记判例。
pub fn conservative_shorten(raw: &str) -> String {
    // 频率片段 `... @ 3.50GHz`：@ 之后的整段是规格，截掉。
    let head = match raw.find('@') {
        Some(pos) => &raw[..pos],
        None => raw,
    };
    let cleaned = strip_trademarks(head);
    let mut toks: Vec<String> = cleaned.split_whitespace().map(|s| s.to_string()).collect();
    // 剥厂商前缀（Intel / 12th / Gen / AMD…）
    while toks.first().map_or(false, |t| is_vendor_prefix(t)) {
        toks.remove(0);
    }
    // 剥结构性尾词（CPU / 8-Core / Processor / vPro…）
    while toks.last().map_or(false, |t| is_structural_tail(t)) {
        toks.pop();
    }
    toks.join(" ")
}

/// 预判主入口：判例精确 → 判例相似 → 规则保守 → 无建议。
pub fn predict(raw: &str, precedents: &[CpuPrecedent]) -> CpuHint {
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
            format!("IT 已确认 {} 次（同款 CPU 判例精确命中）", p.count),
        );
    }

    // 2) 判例相似命中：黄。
    let mut best: Option<(f32, &CpuPrecedent)> = None;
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

    // 3) 规则保守建议：黄。只剥结构性噪声，保留型号词。
    let shortened = conservative_shorten(raw);
    if !shortened.is_empty() && shortened != raw.trim() {
        return hint(
            shortened.clone(),
            0.55,
            BrandLevel::Caution,
            "rule",
            format!("规则保守剥离结构噪声（商标/@频率/厂商/尾词），建议「{}」，请核对或改成你的口径", shortened),
        );
    }

    // 4) 规则也无能为力——红（规则认不出的新写法）、空建议，IT 手填。
    hint(String::new(), 0.0, BrandLevel::Danger, "none", "无判例且规则认不出的新写法，请 IT 手工填写并确认".to_string())
}

/// IT 确认反馈：记一条判例（同原文则 count+1 并更新简化值）。
pub fn record_feedback(precedents: &mut Vec<CpuPrecedent>, raw: &str, short: &str) -> bool {
    let s = short.trim().split_whitespace().collect::<Vec<_>>().join(" ");
    let key = normalize_key(raw);
    if s.is_empty() || key.is_empty() {
        return false;
    }
    if let Some(p) = precedents.iter_mut().find(|p| p.raw == key) {
        p.short = s;
        p.count = p.count.saturating_add(1);
    } else {
        precedents.push(CpuPrecedent { raw: key, short: s, count: 1 });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_keeps_model_stem_for_intel_and_amd() {
        assert_eq!(
            conservative_shorten("Intel(R) Xeon(R) E-2224G CPU @ 3.50GHz"),
            "Xeon E-2224G"
        );
        assert_eq!(
            conservative_shorten("12th Gen Intel(R) Core(TM) i5-12400 @ 2.50GHz"),
            "Core i5-12400"
        );
        // AMD：Ryzen / EPYC 保留（可能是型号主干），不擅自砍。
        assert_eq!(
            conservative_shorten("AMD Ryzen 7 5800X 8-Core Processor"),
            "Ryzen 7 5800X"
        );
        assert_eq!(
            conservative_shorten("AMD EPYC 7452 32-Core Processor"),
            "EPYC 7452"
        );
    }

    #[test]
    fn cold_start_is_caution_with_conservative_suggestion() {
        let h = predict("Intel(R) Xeon(R) E-2224G CPU @ 3.50GHz", &[]);
        assert_eq!(h.short, "Xeon E-2224G");
        assert_eq!(h.level, BrandLevel::Caution);
        assert_eq!(h.source, "rule");
    }

    #[test]
    fn precedent_exact_then_feedback_updates_short() {
        let raw = "Intel(R) Xeon(R) E-2224G CPU @ 3.50GHz";
        let mut ps = Vec::new();
        assert!(record_feedback(&mut ps, raw, "Xeon E-2224G"));
        let h = predict(raw, &ps);
        assert_eq!(h.source, "precedent");
        assert_eq!(h.level, BrandLevel::Safe);
        assert_eq!(h.short, "Xeon E-2224G");
        // IT 改口径：把 Xeon 也剥掉，同原文再记一次 → 更新值并累加次数。
        assert!(record_feedback(&mut ps, raw, "E-2224G"));
        let h2 = predict(raw, &ps);
        assert_eq!(h2.source, "precedent");
        assert_eq!(h2.level, BrandLevel::Safe);
        assert_eq!(h2.short, "E-2224G");
        assert_eq!(ps[0].count, 2);
    }
}
