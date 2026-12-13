//! 原始变更
//!
//! 块内的净变化项 = **一行数据 + 一列操作标记**：
//! - `payload` 是完整行（行自带 id，具体字段由环境/插件解释）；
//! - `op` 是加在行前面的标记（增 / 改 / 删 / 修改标记）。
//!
//! 资源 id 不单列字段，而是以 [`ROW_ID_KEY`] 内嵌在 payload 里：块级与行级
//! 同为资源 id，wire 转换层据此还原 `change.resource`（对外协议不变），
//! 各具体环境的列照常留在 payload 中，互不干扰。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::ChangeOp;

/// payload 内嵌的资源 id 键（跨环境统一，写插件写入、读插件提取）。
pub const ROW_ID_KEY: &str = "__rid";

/// 把资源 id 追加到行 JSON 对象末尾，保持原有列顺序与字节不变。
///
/// - 行是 `{...}`：在末尾 `}` 前插入 `,"__rid":N`；
/// - 行是 `{}`：插入后为 `{"__rid":N}`（无多余逗号）；
/// - 行非 JSON 对象（删除/标记的空行或任意字节）：造 `{"__rid":N}`。
fn embed_row_id(resource_id: i64, row: Vec<u8>) -> Vec<u8> {
    let tail = format!(",\"{ROW_ID_KEY}\":{resource_id}");
    if row.first() == Some(&b'{') && row.last() == Some(&b'}') && row.len() >= 2 {
        let inner = &row[1..row.len() - 1];
        if inner.iter().all(u8::is_ascii_whitespace) {
            format!("{{\"{ROW_ID_KEY}\":{resource_id}}}").into_bytes()
        } else {
            let mut out = Vec::with_capacity(row.len() + tail.len());
            out.extend_from_slice(&row[..row.len() - 1]);
            out.extend_from_slice(tail.as_bytes());
            out.push(b'}');
            out
        }
    } else {
        format!("{{\"{ROW_ID_KEY}\":{resource_id}}}").into_bytes()
    }
}

// ============================================================
// RawChange
// ============================================================

/// 原始变更（块内的净变化项）：操作标记 + 完整行字节（含内嵌资源 id）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawChange {
    /// 操作类型（1 增 / 2 改 / 3 删 / 4 修改标记）
    pub op: ChangeOp,
    /// 完整行数据（含 [`ROW_ID_KEY`] 资源 id，其余列由环境/插件解释）
    pub payload: Vec<u8>,
}

impl RawChange {
    /// 从整行 JSON 构造：把资源 id 以 [`ROW_ID_KEY`] 内嵌进 payload 末尾。
    ///
    /// 字节级注入、**不重序列化**——HR 的 payload 按建表列顺序手写（§4.9），
    /// 经 serde Value 会退化成 BTreeMap 排序，破坏跨版本列序不变量。
    /// 行不是 JSON 对象（含删除/标记的整行）时，造一个仅含 `__rid` 的对象。
    pub fn new(op: ChangeOp, resource_id: i64, row: Vec<u8>) -> Self {
        Self { op, payload: embed_row_id(resource_id, row) }
    }

    /// 消息同步：一条新消息即一次 Insert，行数据自带 id。
    pub fn alive(resource_id: i64, payload: Vec<u8>) -> Self {
        Self::new(ChangeOp::Insert, resource_id, payload)
    }

    /// 取 payload 内嵌的资源 id。
    pub fn resource_id(&self) -> Option<i64> {
        serde_json::from_slice::<Value>(&self.payload)
            .ok()?
            .get(ROW_ID_KEY)?
            .as_i64()
    }
}

// ============================================================
// 集合工具：Vec<RawChange> 直接作为载荷值类型
// ============================================================

/// 规范化变更列表：按 payload 内嵌的资源 id 去重（后者覆盖前者）+ 升序排列。
///
/// 同一资源在一段区间内只保留最后一次净变化（画了又删只剩删、删了又画只剩画）。
/// 无资源 id 的项（异常/手工构造）按原顺序保留，不参与去重。
pub fn normalize_changes(v: Vec<RawChange>) -> Vec<RawChange> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<i64, RawChange> = BTreeMap::new();
    let mut no_id = Vec::new();
    for c in v {
        match c.resource_id() {
            Some(id) => { map.insert(id, c); }
            None => no_id.push(c),
        }
    }
    let mut out: Vec<RawChange> = map.into_values().collect();
    out.extend(no_id);
    out
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_alive_embeds_resource_id() {
        let c = RawChange::alive(100, br#"{"msg":"hi"}"#.to_vec());
        assert_eq!(c.op, ChangeOp::Insert);
        assert_eq!(c.resource_id(), Some(100));
        let v: Value = serde_json::from_slice(&c.payload).unwrap();
        assert_eq!(v["msg"], "hi");
        assert_eq!(v[ROW_ID_KEY], 100);
    }

    #[test]
    fn test_new_on_empty_row() {
        let c = RawChange::new(ChangeOp::Delete, 150, Vec::new());
        assert_eq!(c.op, ChangeOp::Delete);
        assert_eq!(c.resource_id(), Some(150));
    }

    #[test]
    fn test_resource_id_missing() {
        let c = RawChange { op: ChangeOp::Update, payload: b"{}".to_vec() };
        assert_eq!(c.resource_id(), None);
        let bad = RawChange { op: ChangeOp::Update, payload: b"not json".to_vec() };
        assert_eq!(bad.resource_id(), None);
    }

    #[test]
    fn test_normalize_dedup_by_embedded_rid_and_sort() {
        let v = vec![
            RawChange::new(ChangeOp::Insert, 300, br#"{"v":3}"#.to_vec()),
            RawChange::new(ChangeOp::Insert, 100, br#"{"v":1}"#.to_vec()),
            RawChange::new(ChangeOp::Update, 300, br#"{"v":9}"#.to_vec()),
        ];
        let n = normalize_changes(v);
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].resource_id(), Some(100));
        assert_eq!(n[1].resource_id(), Some(300));
        let v: Value = serde_json::from_slice(&n[1].payload).unwrap();
        assert_eq!(v["v"], 9, "同 rid 后者覆盖");
    }

    #[test]
    fn test_serde_roundtrip() {
        for (op, rid) in [
            (ChangeOp::Insert, 100),
            (ChangeOp::Update, 101),
            (ChangeOp::Delete, 102),
            (ChangeOp::Mark, 103),
        ] {
            let c = RawChange::new(op, rid, br#"{"x":1}"#.to_vec());
            let j = serde_json::to_string(&c).unwrap();
            let back: RawChange = serde_json::from_str(&j).unwrap();
            assert_eq!(back.op, c.op);
            assert_eq!(back.resource_id(), Some(rid));
            assert_eq!(back.payload, c.payload);
        }
    }
}
