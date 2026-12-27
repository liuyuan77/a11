//! 品牌预判（判例反馈闭环）：为「品牌及型号」字段从封闭候选集里预选一个标准品牌。
//!
//! 设计约束（2026-12-20 用户定调）：
//! - 品牌统一英文标准名（LENOVO / Dell / HP…），与 `a11-semantic::brand` 同源；
//! - 预判 = 词典冷启动 + IT 确认判例反馈（k-NN 实例学习思想）；
//! - 不依赖 ONNX / regex：A11桌面(nvwa) 不能背 a11-semantic 的模型依赖；品牌是短串，
//!   字符 bigram 相似度足够，无需 embedding；
//! - 三档背景色（2026-12-20 用户定调，色值取旧 pc_ledger 标记结构体）：
//!   `safe`(绿，肯定/安全) / `caution`(黄，需复核) / `danger`(红，规则认不出的新写法)。
//!   模糊命中黄；词典/判例/规则都认不出则红，绝不静默给高置信——确认权永远在 IT。
//!
//! 判例库文件读写不在此模块（本模块只做纯算法）；由调用方（nvwa/it_owner）负责持久化，
//! 因为文件路径依赖各自的 IT 资源目录。

use serde::{Deserialize, Serialize};

/// 标准品牌封闭候选集（英文统一标识；顺序即前端下拉顺序）。
pub const STANDARD_BRANDS: &[&str] = &[
    "LENOVO", "Dell", "HP", "ASUS", "HUAWEI", "Philips", "AOC", "Microsoft", "Lecoo", "SANC",
];

/// 冷启动词典：标准品牌 → 别名（与 `a11-semantic::brand::BRAND_ALIASES` 同源，英文标准名口径）。
const ALIASES: &[(&str, &[&str])] = &[
    ("LENOVO", &["lenovo", "联想", "len", "ibm", "thinkpad", "thinkcentre", "thinkbook", "ideapad", "扬天", "启天", "天逸", "小新", "legion"]),
    ("Dell", &["dell", "戴尔", "optiplex", "inspiron", "vostro", "latitude", "alienware"]),
    ("HP", &["hp", "惠普", "prodesk", "elitedesk", "pavilion", "envy"]),
    ("ASUS", &["asus", "华硕", "asustek", "vivobook", "zenbook"]),
    ("HUAWEI", &["huawei", "华为", "matebook"]),
    ("Philips", &["philips", "phl", "飞利浦"]),
    ("AOC", &["aoc", "冠捷"]),
    ("Microsoft", &["microsoft", "微软", "surface"]),
    ("Lecoo", &["lecoo", "le coo", "来酷"]),
    ("SANC", &["sanc"]),
];

/// 一条 IT 确认判例：归一化原文 → 标准品牌，count 为确认次数（反馈强化）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BrandPrecedent {
    pub raw: String,
    pub brand: String,
    pub count: u32,
}

/// 背景色档位（与旧 pc_ledger 标记结构体 SignalStatus 对齐）：
/// `safe`=绿（肯定/安全），`caution`=黄（需复核），`danger`=红（规则认不出的新写法）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrandLevel {
    Safe,
    Caution,
    Danger,
}

/// 预判结果（供 IT 确认界面消费）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BrandHint {
    /// 预选的标准品牌；空 = 未能预判，IT 必须从候选里选。
    pub brand: String,
    /// 原文中实际命中的词/别名（用于从原值拆出型号主干）。
    pub matched: String,
    /// 置信度 0~1。
    pub confidence: f32,
    /// 背景色档位。
    pub level: BrandLevel,
    /// 来源：`precedent` / `dictionary` / `none`。
    pub source: String,
    /// 可解释说明（评委问「AI 在哪」时能答上来）。
    pub reason: String,
}

/// 归一化 key：小写、去商标符号、标点转空格、空白压缩。
pub fn normalize_key(raw: &str) -> String {
    let mut s = raw.trim().to_lowercase();
    for mark in ["(r)", "(tm)", "(c)", "®", "™", "©"] {
        s = s.replace(mark, "");
    }
    s = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                ' '
            }
        })
        .collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 字符 bigram 的 Jaccard 相似度（纯标准库，短串品牌足够，无需 embedding）。
/// 公开给 cpu_hint 复用：两者同为"判例相似度召回"，算法一致。
pub fn similarity(a: &str, b: &str) -> f32 {
    let grams = |s: &str| -> Vec<String> {
        let c: Vec<char> = s.chars().collect();
        (0..c.len().saturating_sub(1))
            .map(|i| format!("{}{}", c[i], c[i + 1]))
            .collect()
    };
    let ga = grams(a);
    let gb = grams(b);
    if ga.is_empty() || gb.is_empty() {
        return 0.0;
    }
    let inter = ga.iter().filter(|g| gb.contains(g)).count();
    let union = ga.len() + gb.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f32 / union as f32
    }
}

fn unknown(reason: &str) -> BrandHint {
    BrandHint {
        brand: String::new(),
        matched: String::new(),
        confidence: 0.0,
        level: BrandLevel::Danger,
        source: "none".into(),
        reason: reason.into(),
    }
}

/// 预判主入口：判例精确 → 判例模糊 → 词典冷启动 → 未知（红：规则认不出的新写法）。
pub fn predict(raw: &str, precedents: &[BrandPrecedent]) -> BrandHint {
    let key = normalize_key(raw);
    if key.is_empty() {
        return unknown("原文为空，无法预判");
    }

    // 1) 判例精确命中（IT 确认过同样的写法）——绿灯，次数越多置信越高。
    if let Some(p) = precedents.iter().find(|p| p.raw == key) {
        let conf = (0.92 + (p.count.min(5) as f32) * 0.014).min(0.99);
        return BrandHint {
            brand: p.brand.clone(),
            matched: p.raw.clone(),
            confidence: conf,
            level: BrandLevel::Safe,
            source: "precedent".into(),
            reason: format!("IT 已确认 {} 次（判例精确命中）", p.count),
        };
    }

    // 2) 判例模糊命中——黄灯，给建议但必须 IT 核对。
    let mut best: Option<(f32, &BrandPrecedent)> = None;
    for p in precedents {
        let sim = similarity(&key, &p.raw);
        if sim >= 0.72 && best.map_or(true, |(s, _)| sim > s) {
            best = Some((sim, p));
        }
    }
    if let Some((sim, p)) = best {
        return BrandHint {
            brand: p.brand.clone(),
            matched: String::new(),
            confidence: sim * 0.9,
            level: BrandLevel::Caution,
            source: "precedent".into(),
            reason: format!("与判例「{}」相似 {:.0}%，请 IT 核对", p.raw, sim * 100.0),
        };
    }

    // 3) 词典冷启动：取最长别名命中（避免 "len" 抢在 "lenovo" 前）。
    let mut hits: Vec<(&str, &str)> = Vec::new();
    for (brand, aliases) in ALIASES {
        for alias in *aliases {
            if key.contains(alias) {
                hits.push((alias, brand));
            }
        }
    }
    hits.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    if let Some((alias, brand)) = hits.first() {
        return BrandHint {
            brand: (*brand).to_string(),
            matched: (*alias).to_string(),
            confidence: 0.95,
            level: BrandLevel::Safe,
            source: "dictionary".into(),
            reason: format!("词典别名「{}」命中（高置信）", alias),
        };
    }

    // 4) 都没命中——红灯（规则认不出的新写法），不给品牌，IT 必须选或输入。
    unknown("词典与判例均未命中，属规则认不出的新写法，IT 必须选择或输入品牌")
}

/// 从原值 + 预判拆出 (品牌, 型号)；拆不开时品牌留空、型号保留原值（不丢数据）。
pub fn split_brand_model(raw: &str, hint: &BrandHint) -> (String, String) {
    if hint.brand.is_empty() {
        return (String::new(), raw.trim().to_string());
    }
    let needle = if hint.matched.is_empty() {
        hint.brand.as_str()
    } else {
        hint.matched.as_str()
    };
    let lower = raw.to_lowercase();
    if let Some(pos) = lower.find(&needle.to_lowercase()) {
        let rest = &raw[pos + needle.len()..];
        let model = rest.trim();
        (hint.brand.clone(), model.to_string())
    } else {
        (hint.brand.clone(), raw.trim().to_string())
    }
}

/// 品牌规范化：开放输入后 IT 可敲新品牌，落库前做轻量收敛，
/// 避免 "dell"/"Dell"/"DELL"、"联想"/" 联想 " 散成多个候选。
/// - 去首尾空白、压缩内部空白；
/// - 全 ASCII 字母串：首字母大写、其余小写（Dell / Lenovo / Aoc…）；
/// - 含中文/其他：原样保留（中文品牌无大小写概念）。
pub fn normalize_brand(brand: &str) -> String {
    let s = brand.trim();
    if s.is_empty() {
        return String::new();
    }
    let compact = s.split_whitespace().collect::<Vec<_>>().join(" ");
    // 内置标准名有约定写法（AOC / HUAWEI / HP），大小写不敏感命中则保留标准写法，
    // 避免 "aoc"/"Aoc" 与 "AOC" 散成多个候选。
    if let Some(std) = STANDARD_BRANDS.iter().find(|b| b.eq_ignore_ascii_case(&compact)) {
        return std.to_string();
    }
    if compact.chars().all(|c| c.is_ascii_alphabetic()) {
        let mut it = compact.chars();
        match it.next() {
            Some(first) => first.to_uppercase().collect::<String>() + &it.as_str().to_lowercase(),
            None => compact,
        }
    } else {
        compact
    }
}

/// 全部候选品牌 = 内置封闭集 ∪ 判例库里 IT 新增的品牌（去重、保持顺序）。
/// 前端下拉据此渲染：IT 输入过的新品牌下次自动出现在候选里。
pub fn all_candidates(precedents: &[BrandPrecedent]) -> Vec<String> {
    let mut out: Vec<String> = STANDARD_BRANDS.iter().map(|s| s.to_string()).collect();
    for p in precedents {
        let b = normalize_brand(&p.brand);
        if !b.is_empty() && !out.contains(&b) {
            out.push(b);
        }
    }
    out
}

/// IT 确认反馈：记一条判例（同原文则 count+1 并纠正品牌），返回是否成功。
/// 2026-12-20 用户定调：品牌开放输入——IT 可敲候选集之外的新品牌，
/// 规范化后落库并自动进入候选集合（predict 的判例命中本就不校验封闭集）。
pub fn record_feedback(precedents: &mut Vec<BrandPrecedent>, raw: &str, brand: &str) -> bool {
    let b = normalize_brand(brand);
    if b.is_empty() {
        return false;
    }
    let key = normalize_key(raw);
    if key.is_empty() {
        return false;
    }
    if let Some(p) = precedents.iter_mut().find(|p| p.raw == key) {
        p.brand = b;
        p.count = p.count.saturating_add(1);
    } else {
        precedents.push(BrandPrecedent {
            raw: key,
            brand: b,
            count: 1,
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_hits_standard_brand() {
        let h = predict("LENOVO 7D4ZCTO1WW", &[]);
        assert_eq!(h.brand, "LENOVO");
        assert_eq!(h.level, BrandLevel::Safe);
        assert_eq!(h.source, "dictionary");
        assert!(h.confidence >= 0.9);
    }

    #[test]
    fn chinese_alias_maps_to_english_standard() {
        let h = predict("联想扬天T4900", &[]);
        assert_eq!(h.brand, "LENOVO");
        assert_eq!(h.matched, "联想");
    }

    #[test]
    fn precedent_exact_then_feedback_changes_prediction() {
        let mut ps = Vec::new();
        assert!(record_feedback(&mut ps, "271V8", "Philips"));
        let h = predict("271V8", &ps);
        assert_eq!(h.brand, "Philips");
        assert_eq!(h.source, "precedent");
        assert_eq!(h.level, BrandLevel::Safe);
        // IT 改选：反馈纠正品牌并累加次数
        assert!(record_feedback(&mut ps, "271V8", "AOC"));
        let h2 = predict("271V8", &ps);
        assert_eq!(h2.brand, "AOC");
        assert_eq!(ps[0].count, 2);
    }

    #[test]
    fn no_hint_is_danger_without_brand() {
        let h = predict("ZZZ-未知厂牌-999", &[]);
        assert_eq!(h.brand, "");
        assert_eq!(h.level, BrandLevel::Danger);
        assert_eq!(h.source, "none");
    }

    #[test]
    fn split_brand_model_keeps_model() {
        let h = predict("LENOVO 7D4ZCTO1WW", &[]);
        let (brand, model) = split_brand_model("LENOVO 7D4ZCTO1WW", &h);
        assert_eq!(brand, "LENOVO");
        assert_eq!(model, "7D4ZCTO1WW");
        // 拆不开时不丢原值
        let h2 = predict("未知 999", &[]);
        let (b2, m2) = split_brand_model("未知 999", &h2);
        assert_eq!(b2, "");
        assert_eq!(m2, "未知 999");
    }

    #[test]
    fn level_serializes_lowercase() {
        assert_eq!(serde_json::to_string(&BrandLevel::Safe).unwrap(), "\"safe\"");
        assert_eq!(serde_json::to_string(&BrandLevel::Caution).unwrap(), "\"caution\"");
        assert_eq!(serde_json::to_string(&BrandLevel::Danger).unwrap(), "\"danger\"");
    }

    #[test]
    fn open_brand_set_accepts_new_brand_and_normalizes() {
        let mut ps = Vec::new();
        // IT 输入候选集之外的新品牌，大小写/空白被规范化。
        assert!(record_feedback(&mut ps, "清华同方 超翔", "  tongfang  "));
        assert_eq!(ps[0].brand, "Tongfang");
        let h = predict("清华同方 超翔", &ps);
        assert_eq!(h.brand, "Tongfang");
        assert_eq!(h.level, BrandLevel::Safe);
        // 新品牌自动进入候选集。
        let cands = all_candidates(&ps);
        assert!(cands.contains(&"Tongfang".to_string()));
        assert_eq!(cands.len(), STANDARD_BRANDS.len() + 1);
    }

    #[test]
    fn normalize_brand_keeps_chinese_as_is() {
        assert_eq!(normalize_brand("  联想  "), "联想");
        assert_eq!(normalize_brand("dell"), "Dell");
        assert_eq!(normalize_brand("  ACER  "), "Acer");
    }
}
