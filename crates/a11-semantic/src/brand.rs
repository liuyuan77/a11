//! 落点二：值层品牌识别与型号主干归一（长格式 → 短格式）。
//!
//! 从大赛验证原型 `型号归一-原型验证.py`（v2 提取式）完整移植，在 265 条合肥分院
//! 真实台账数据上实测：型号主干提取覆盖 91.3%、纯词典品牌识别仅 47.5%
//! ——后者正是语义向量兜底的价值空间。
//!
//! 分层策略（关键教训：噪声用"停止"而非"删除"，否则会吞掉型号主干，v1 曾 0% 命中）：
//! 1. 品牌识别：原文开头匹配词典（含别名/拼写变体/中英文），命中即取标准品牌；
//! 2. 型号主干：从品牌之后抓 token，遇到配置/噪声词即停（提取式，不删除）；
//! 3. 置信度：≥2 token 且含字母 → 高（0.95），否则 0.7/0.5，低置信交人工确认。

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// 品牌别名条目：标准品牌名 + 可识别的别名/变体。
#[derive(Debug, Clone)]
pub struct BrandAlias {
    pub standard: &'static str,
    pub aliases: &'static [&'static str],
}

/// 内置品牌词典（来自真实台账：LENOVO/联想/LEN、戴尔/DELL、PHL/飞利浦等混用）。
pub static BRAND_ALIASES: &[BrandAlias] = &[
    // 中文子品牌（扬天/启天/天逸/小新）常紧贴写法"联想扬天T4900"，
    // 作为独立别名收录，提升紧贴场景的品牌命中（对应原型"补全词典"待办）。
    BrandAlias { standard: "LENOVO", aliases: &["lenovo", "联想", "len", "ibm", "扬天", "启天", "天逸", "小新", "thinkpad", "thinkcentre", "thinkbook", "ideapad"] },
    BrandAlias { standard: "Lecoo", aliases: &["lecoo", "le coo", "来酷"] },
    BrandAlias { standard: "Dell", aliases: &["dell", "戴尔"] },
    BrandAlias { standard: "HP", aliases: &["惠普", "hp"] },
    BrandAlias { standard: "ASUS", aliases: &["asustek computer inc", "asus", "华硕"] },
    BrandAlias { standard: "HUAWEI", aliases: &["huawei", "华为"] },
    BrandAlias { standard: "Philips", aliases: &["philips", "phl", "飞利浦"] },
    BrandAlias { standard: "AOC", aliases: &["aoc"] },
    BrandAlias { standard: "Microsoft", aliases: &["microsoft", "微软"] },
    BrandAlias { standard: "SANC", aliases: &["sanc"] },
    BrandAlias { standard: "东方通", aliases: &["东方通"] },
];

/// 子品牌/系列词：型号主干的合法开头（ThinkBook、OptiPlex、扬天……）。
pub static SUB_BRANDS: &[&str] = &[
    "thinkpad", "thinkcentre", "thinkbook", "ideapad", "yangtian", "扬天", "qitian", "启天",
    "tianyi", "天逸", "xiaoxin", "小新", "legion", "optiplex", "inspiron", "vostro", "latitude",
    "xps", "vivobook", "matebook", "灵越", "成就", "surface", "t4900", "m4000",
];

/// 配置/噪声词正则：型号 token 命中即停止抓取（CPU/内存/显示器/颜色/价格……）。
fn stop_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:i[3579]|r[3579]|core|ryzen|celeron|pentium|xeon|cpu|ghz|mhz|\d+\s*(?:gb|tb|g\b|t\b|m\b)|ddr|ssd|hdd|固态|机械|独显|核显|集显|gtx|mx\d|radeon|win\d|windows|w10|w7|linux|寸|英寸|显示器|液晶|屏|色|银|黑|白|灰|元|价格|机箱|电源|键盘|鼠标|套件|台式|笔记本|主机|电脑|平板|二合一|商用|家用|款|轻薄|dvdrw|hdmi|光驱|接口|无光驱|高清|宽屏|带)",
        )
        .expect("STOP 正则应能编译")
    })
}

/// 型号 token 提取正则：字母/数字开头，后接字母数字或 -+._。
fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z0-9][A-Za-z0-9\-+_.]*").expect("token 正则应能编译"))
}

/// 空白压缩正则。
fn whitespace_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("空白正则应能编译"))
}

/// 归一结果：标准品牌 + 型号主干 + 置信度 + 可解释信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceModel {
    /// 原文
    pub raw: String,
    /// 识别出的标准品牌（未识别为 None）
    pub brand: Option<String>,
    /// 型号主干短格式（如 "OptiPlex 3020MT"）
    pub model: String,
    /// 置信度 0~1
    pub confidence: f32,
    /// 是否需人工确认（低置信度）
    pub needs_review: bool,
}

impl DeviceModel {
    /// 拼出短格式："品牌 + 型号主干"（无品牌时仅主干）。
    pub fn short_form(&self) -> String {
        match &self.brand {
            Some(b) if !b.is_empty() => format!("{} {}", b, self.model),
            _ => self.model.clone(),
        }
    }
}

/// StopWords 封装，便于调用方扩展自己的噪声词（可选）。
#[derive(Debug, Clone, Default)]
pub struct StopWords {
    extra: Vec<String>,
}

impl StopWords {
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加自定义噪声词（命中即停）。
    pub fn add(&mut self, word: impl Into<String>) {
        self.extra.push(word.into());
    }

    /// 判断某个 token 是否命中停止词（内置正则 + 自定义）。
    pub fn is_stop(&self, tok: &str) -> bool {
        if stop_re().is_match(tok) {
            return true;
        }
        let low = tok.to_lowercase();
        self.extra.iter().any(|w| low.contains(&w.to_lowercase()))
    }
}

/// 型号归一器。持有可配置的品牌词典与停止词，执行提取式归一。
pub struct ModelNormalizer {
    pub brands: Vec<BrandAlias>,
    pub stop_words: StopWords,
}

impl Default for ModelNormalizer {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelNormalizer {
    pub fn new() -> Self {
        Self {
            brands: BRAND_ALIASES.to_vec(),
            stop_words: StopWords::new(),
        }
    }

    /// 品牌识别：原文开头匹配词典，返回 (标准品牌, 品牌之后的剩余串)。
    ///
    /// 匹配规则与 Python v2 一致：允许品牌前有品类前缀（台式机-联想-...），
    /// 按别名长度降序、取最早出现位置，避免"戴尔"被"尔"这类短别名抢先。
    pub fn match_brand<'a>(&self, raw: &'a str) -> Option<(String, &'a str)> {
        // best = (起始位置, 结束位置, 标准品牌)，取最早出现的品牌词
        let mut best: Option<(usize, usize, &str)> = None;

        for entry in &self.brands {
            for alias in entry.aliases {
                // 用 (?i) 大小写不敏感，直接在原文匹配，避免 lowercase 后的位置偏移；
                // 品牌前允许 开头/连字符/空格/中文破折号；品牌后允许 空白/结束/括号。
                // 前边界允许：开头/分隔符/中文子品牌紧跟（如 联想扬天 中的 扬天）；
                // 后边界允许：空白/结束/括号/字母数字（如 扬天T4900、ThinkBook14）。
                // 中文范围用字面量（避免 \u{...} 的花括号与 format! 冲突）
                let pat = format!(
                    "(?i)(?:^|[-—\\s]|[一-龥]){}(?:\\s|$|（|\\(|[A-Za-z0-9一-龥])",
                    regex::escape(alias)
                );
                if let Ok(re) = Regex::new(&pat) {
                    if let Some(m) = re.find(raw) {
                        if best.map_or(true, |(start, _, _)| m.start() < start) {
                            best = Some((m.start(), m.end(), entry.standard));
                        }
                    }
                }
            }
        }
        best.map(|(_, end, std)| (std.to_string(), raw[end..].trim_start()))
    }

    /// 型号主干提取：从字符串抓 token，遇停止词即停（提取式，不删除）。
    fn extract_model(&self, rest: &str) -> String {
        let mut out: Vec<String> = Vec::new();
        for m in token_re().find_iter(rest) {
            let tok = m.as_str();
            if self.stop_words.is_stop(tok) {
                break;
            }
            // 单个非数字字母（如 "A"）视为噪声，停止
            if tok.len() == 1 && !tok.chars().all(|c| c.is_ascii_digit()) {
                break;
            }
            out.push(tok.to_string());
            if out.len() >= 6 {
                break;
            }
        }
        // 过滤纯数字但长度<2 的 token（去掉孤立的 0/1，但保留 2020 等年份）
        out.retain(|t| !(t.chars().all(|c| c.is_ascii_digit()) && t.len() < 2));
        out.join(" ")
    }

    /// 归一主入口：长格式型号 → 短格式结果。
    pub fn normalize(&self, raw: &str) -> DeviceModel {
        let normalized = whitespace_re().replace_all(raw.trim(), " ").to_string();

        match self.match_brand(&normalized) {
            Some((brand, rest)) => {
                let model = self.extract_model(rest);
                let conf = if model.split_whitespace().count() >= 2
                    && model.chars().any(|c| c.is_ascii_alphabetic())
                {
                    0.95
                } else {
                    0.7
                };
                DeviceModel {
                    raw: normalized,
                    brand: Some(brand),
                    needs_review: conf < 0.95,
                    model,
                    confidence: conf,
                }
            }
            None => {
                // 无品牌词：先去掉开头的非中英数字符，再直接抓主干（如 "271V8"、"V20-10"）
                let cleaned = token_re()
                    .find(&normalized)
                    .map(|m| &normalized[m.start()..])
                    .unwrap_or("");
                let model = self.extract_model(cleaned);
                let conf = if model.is_empty() { 0.0 } else { 0.5 };
                DeviceModel {
                    raw: normalized,
                    brand: None,
                    needs_review: true,
                    model,
                    confidence: conf,
                }
            }
        }
    }

    /// 批量归一。
    pub fn normalize_all(&self, values: &[&str]) -> Vec<DeviceModel> {
        values.iter().map(|v| self.normalize(v)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_alias_match() {
        let n = ModelNormalizer::new();
        assert_eq!(n.match_brand("LENOVO ThinkCentre E77s").unwrap().0, "LENOVO");
        assert_eq!(n.match_brand("联想扬天T4900").unwrap().0, "LENOVO");
        assert_eq!(n.match_brand("戴尔（DELL）OptiPlex3020MT").unwrap().0, "Dell");
        assert_eq!(n.match_brand("飞利浦 271V8/93").unwrap().0, "Philips");
        assert!(n.match_brand("271V8").is_none());
    }

    #[test]
    fn extract_stops_at_config_noise() {
        let n = ModelNormalizer::new();
        // 遇 i5/8G/512G 停止，只留型号主干
        let r = n.normalize("联想 ThinkCentre E77s i5-4590 8G 500G");
        assert_eq!(r.brand.as_deref(), Some("LENOVO"));
        assert!(r.model.contains("ThinkCentre"), "应保留系列，实际: {}", r.model);
        assert!(!r.model.to_lowercase().contains("i5"), "CPU 配置应被截断: {}", r.model);
        assert!(!r.model.to_lowercase().contains("8g"), "内存应被截断: {}", r.model);
    }

    #[test]
    fn short_form() {
        let n = ModelNormalizer::new();
        let r = n.normalize("DELL OptiPlex 3020MT 商用台式机");
        assert_eq!(r.short_form(), "Dell OptiPlex 3020MT");
        assert!(r.confidence >= 0.95);
    }

    #[test]
    fn no_brand_extracts_bare_model() {
        let n = ModelNormalizer::new();
        let r = n.normalize("271V8/93");
        assert!(r.brand.is_none());
        assert!(r.model.contains("271V8"), "实际: {}", r.model);
        assert!(r.needs_review, "无品牌应标人工确认");
    }
}
