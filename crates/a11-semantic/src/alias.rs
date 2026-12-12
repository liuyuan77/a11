//! 落点一：列名层字段语义对齐（向量 + 业务词典融合）。
//!
//! 解决信息设备台账多源异构的列名口径不一问题：
//! 固定资产表叫"综管资产编码"，台账模板叫"设备编号"，还有 SN/序列号/设备序列号混用。
//!
//! 判定策略（来自实测结论：纯向量裸分数不够，需词典+向量混合）：
//! 1. 词典命中：已知等价关系一锤定音，高置信度；
//! 2. 向量兜底：新叫法算语义相似度，高于阈值自动映射，中间区间标记待人工确认；
//! 3. 可解释：结果带 MatchSource（词典/向量/未匹配）与置信度，便于复核与反哺词典。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::engine::{SemanticEngine, cosine};

/// 匹配来源（可解释性）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchSource {
    /// 业务词典精确命中（含别名、归一化后命中）
    Dictionary,
    /// 语义向量相似度命中
    Vector,
    /// 低于阈值，未能自动映射
    Unmatched,
}

/// 单个字段的对齐结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldAlignment {
    /// 输入的表头原文
    pub raw: String,
    /// 对齐到的标准字段名（未匹配时为 None）
    pub standard: Option<String>,
    /// 置信度 0~1
    pub confidence: f32,
    /// 判定来源
    pub source: MatchSource,
    /// 是否需要人工确认（向量落在中间地带）
    pub needs_review: bool,
}

/// 业务同义词词典：标准字段名 -> 别名列表。
///
/// 内置的信息设备台账常见别名来自真实合肥分院台账分析。调用方可 extend 补充。
#[derive(Debug, Clone, Default)]
pub struct Aliases {
    /// 标准字段 -> 别名（含标准名本身）
    map: HashMap<String, Vec<String>>,
    /// 归一化后的别名 -> 标准字段（加速精确查询）
    reverse: HashMap<String, String>,
}

impl Aliases {
    /// 内置信息设备台账常用字段词典。
    pub fn with_defaults() -> Self {
        let mut a = Self::default();
        let defaults: &[(&str, &[&str])] = &[
            ("设备编号", &["设备编号", "综管资产编码", "资产编码", "资产编号", "sn", "序列号", "设备序列号", "asset id", "asset_no", "no"]),
            ("品牌及型号", &["品牌及型号", "设备型号", "型号", "品牌型号", "brand model", "brand_model", "计算机型号", "电脑型号"]),
            ("cpu型号", &["cpu", "cpu型号", "处理器", "cpu model", "cpu_model"]),
            ("放置地点", &["放置地点", "位置", "存放地点", "使用地点", "location", "安装位置"]),
            ("责任人", &["责任人", "使用人", "负责人", "领用人", "owner", "owner_id"]),
            ("所属部门", &["所属部门", "部门", "使用部门", "department", "所在部门"]),
            ("购置日期", &["购置日期", "采购日期", "购买日期", "启用日期", "购置时间"]),
            ("设备状态", &["设备状态", "状态", "使用情况", "status", "在用状态"]),
            ("备注", &["备注", "说明", "remark", "note", "memo"]),
        ];
        for (std, aliases) in defaults {
            a.insert(std, aliases.iter().map(|s| s.to_string()).collect());
        }
        a
    }

    /// 增加/合并一个标准字段的别名集。
    pub fn insert(&mut self, standard: &str, aliases: Vec<String>) {
        let entry = self.map.entry(standard.to_string()).or_default();
        for alias in aliases {
            let key = Self::normalize(&alias);
            if !key.is_empty() {
                self.reverse.insert(key, standard.to_string());
            }
            if !entry.contains(&alias) {
                entry.push(alias);
            }
        }
    }

    /// 人工确认后反哺词典（正反馈）：把某个原文别名绑定到标准字段。
    pub fn learn(&mut self, alias: &str, standard: &str) {
        self.insert(standard, vec![alias.to_string()]);
    }

    /// 精确查词典：命中返回 (标准字段, 置信度 1.0)。
    pub fn lookup(&self, raw: &str) -> Option<(&str, f32)> {
        let key = Self::normalize(raw);
        self.reverse.get(&key).map(|s| (s.as_str(), 1.0))
    }

    /// 全部标准字段名（向量比对时的候选集）。
    pub fn standards(&self) -> Vec<&str> {
        self.map.keys().map(|s| s.as_str()).collect()
    }

    /// 归一化：去空白、转小写、去括号内容与常见修饰（用于精确匹配）。
    fn normalize(s: &str) -> String {
        s.trim()
            .to_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    /// 词典覆盖的标准字段数。
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// 字段对齐器：持有词典，按需借用引擎做向量兜底。
pub struct FieldAligner<'a> {
    pub aliases: Aliases,
    engine: Option<&'a mut SemanticEngine>,
    /// 自动映射阈值（向量相似度 >= 此值直接采纳）
    pub auto_threshold: f32,
    /// 待确认阈值（向量相似度在 [review_threshold, auto_threshold) 区间标记人工复核）
    pub review_threshold: f32,
}

impl<'a> FieldAligner<'a> {
    /// 仅用词典（无向量引擎）——用于无模型环境或词典已足够时。
    pub fn dictionary_only(aliases: Aliases) -> Self {
        Self {
            aliases,
            engine: None,
            auto_threshold: 0.85,
            review_threshold: 0.6,
        }
    }

    /// 词典 + 向量引擎。
    pub fn with_engine(aliases: Aliases, engine: &'a mut SemanticEngine) -> Self {
        Self {
            aliases,
            engine: Some(engine),
            auto_threshold: 0.85,
            review_threshold: 0.6,
        }
    }

    /// 对齐单个表头。
    pub fn align(&mut self, raw: &str) -> FieldAlignment {
        // 1. 词典优先
        if let Some((std, conf)) = self.aliases.lookup(raw) {
            return FieldAlignment {
                raw: raw.to_string(),
                standard: Some(std.to_string()),
                confidence: conf,
                source: MatchSource::Dictionary,
                needs_review: false,
            };
        }

        // 2. 向量兜底
        if let Some(engine) = self.engine.as_mut() {
            let standards: Vec<String> = self
                .aliases
                .standards()
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            let refs: Vec<&str> = standards.iter().map(|s| s.as_str()).collect();
            if let Ok(scores) = engine.similarity_to_many(raw, &refs) {
                let (idx, &best) = scores
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                    .unwrap_or((0, &0.0));
                if best >= self.auto_threshold {
                    return FieldAlignment {
                        raw: raw.to_string(),
                        standard: Some(standards[idx].clone()),
                        confidence: best,
                        source: MatchSource::Vector,
                        needs_review: false,
                    };
                }
                if best >= self.review_threshold {
                    return FieldAlignment {
                        raw: raw.to_string(),
                        standard: Some(standards[idx].clone()),
                        confidence: best,
                        source: MatchSource::Vector,
                        needs_review: true,
                    };
                }
            }
        }

        // 3. 未匹配
        FieldAlignment {
            raw: raw.to_string(),
            standard: None,
            confidence: 0.0,
            source: MatchSource::Unmatched,
            needs_review: true,
        }
    }

    /// 批量对齐一组表头。
    pub fn align_all(&mut self, headers: &[&str]) -> Vec<FieldAlignment> {
        headers.iter().map(|h| self.align(h)).collect()
    }

    /// 纯向量相似度（无词典），供测试与阈值调参使用。
    pub fn bare_similarity(engine: &mut SemanticEngine, a: &str, b: &str) -> f32 {
        let va = engine.embed(&[a]).map(|v| v.into_iter().next().unwrap_or_default());
        let vb = engine.embed(&[b]).map(|v| v.into_iter().next().unwrap_or_default());
        match (va, vb) {
            (Ok(va), Ok(vb)) => cosine(&va, &vb),
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_lookup() {
        let a = Aliases::with_defaults();
        assert_eq!(a.lookup("综管资产编码").unwrap().0, "设备编号");
        assert_eq!(a.lookup("SN").unwrap().0, "设备编号");
        assert_eq!(a.lookup("  序列号 ").unwrap().0, "设备编号");
        assert!(a.lookup("完全不存在的字段").is_none());
        assert!(a.len() >= 9);
    }

    #[test]
    fn dictionary_only_align() {
        let mut aligner = FieldAligner::dictionary_only(Aliases::with_defaults());
        let r = aligner.align("综管资产编码");
        assert_eq!(r.standard.as_deref(), Some("设备编号"));
        assert_eq!(r.source, MatchSource::Dictionary);
        assert!(!r.needs_review);

        let miss = aligner.align("某个全新字段");
        assert_eq!(miss.source, MatchSource::Unmatched);
        assert!(miss.needs_review);
    }

    #[test]
    fn learn_updates_dictionary() {
        let mut a = Aliases::with_defaults();
        a.learn("资产唯一标识", "设备编号");
        assert_eq!(a.lookup("资产唯一标识").unwrap().0, "设备编号");
    }
}
