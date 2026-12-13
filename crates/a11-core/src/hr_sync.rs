//! 人事增量同步：编辑动作 → 增量记录 → 压缩块。
//!
//! 严格对齐 `docs/人事库结构模板.md` §0A / §0B 的定稿口径：
//!
//! - **每个动作一条增量记录**：一次编辑动作 = 一条 [`RawChange`] =
//!   `op`（显式 [`ChangeOp`]，不再靠 id 正负编码）+ `payload`（整行快照 JSON，
//!   资源 id 以 `__rid` 内嵌行内，高 14 位 IdKind 表明归属表）。
//! - **上传前压缩时间段内数据**：一段待上传动作里，同 `__rid`
//!   只保留最后一次（`normalize_changes` 按内嵌 rid 后者覆盖），压成一个块。
//!   HR 是多表多行块，块级 `resource_id` 仍用固定人事锚点，不指向单行。
//! - **出站裁剪**：身份证原文（`id_card`）不进 payload；字段集与列顺序
//!   按建表列顺序固定（§4 待定项 9）。
//!
//! 写权 / 会话 / 存储不在这里：本模块只做「动作怎么变成块」的纯领域逻辑，
//! 便于单测，客户端与服务端共用。

use serde_json::{Map, Value};

use crate::model::{
    block_id_to_wire, normalize_changes, parse_id, RawChange, WireDelta,
    WireChange, RESOURCE_ID_HR,
};
use crate::model::ChangeOp;

/// 一次编辑动作（尚未编码成增量记录）。
///
/// `resource` 是十进制资源 id 串（恒正）；`fields` 是整行快照（列名→值）。
/// 删除动作的 `fields` 为空，由 [`encode_action`] 按 op 决定 payload 是否携带。
#[derive(Debug, Clone, PartialEq)]
pub struct HrAction {
    pub op: ChangeOp,
    pub resource: String,
    pub fields: Map<String, Value>,
}

impl HrAction {
    /// 增：新资源首次出现，payload = 整行快照。
    pub fn insert(resource: impl Into<String>, fields: Map<String, Value>) -> Self {
        Self { op: ChangeOp::Insert, resource: resource.into(), fields }
    }
    /// 改：按 id 覆盖，payload = 整行快照。
    pub fn update(resource: impl Into<String>, fields: Map<String, Value>) -> Self {
        Self { op: ChangeOp::Update, resource: resource.into(), fields }
    }
    /// 删：payload 为空。
    pub fn delete(resource: impl Into<String>) -> Self {
        Self { op: ChangeOp::Delete, resource: resource.into(), fields: Map::new() }
    }
}

/// 出站敏感字段：这些列不进增量 payload（身份证原文仅本地留存，见 §4.7）。
const STRIPPED_FIELDS: &[&str] = &["id_card", "password", "password_hash"];

/// 各表 payload 字段集与列顺序（§4.9：按建表列顺序固定，跨版本一致）。
/// key = 资源 id 高 14 位 IdKind 的十六进制值。
/// 值为空表示未知类型：按调用方给的字段原样裁剪输出（兼容扩展）。
fn ordered_columns(kind: u16) -> &'static [&'static str] {
    match kind {
        0x000B => &[
            // hr_staff
            "user_id", "dept_id", "id_card_i64", "ethnicity", "native_code",
            "political_status", "position", "major", "education", "degree",
            "major_studied", "school", "schooling_years", "graduation_date",
            "work_start_date", "hire_date", "title", "title_review_org",
            "title_major", "title_appoint_date", "title_review_date", "title_doc",
            "professional_qual", "reg_major", "reg_no", "reg_date",
            "cert_destination", "cert_use_expiry", "cert_expiry", "job_cert",
            "cert_no", "cert_issue_date", "cert_expiry_date", "leave_time", "audit",
        ],
        0x000C => &[ // hr_contract
            "id", "user_id", "staff_type", "seq", "sign_date", "sign_date_raw",
            "term_years", "remark", "project",
        ],
        0x000D => &[ // hr_position
            "id", "user_id", "seq", "position", "start_date", "pub_doc",
        ],
        0x000E => &[ // hr_change
            "id", "user_id", "change_type", "major", "tech_title", "in_date",
            "change_date", "id_card", "remark",
        ],
        0x000F => &[ // hr_certificate
            "id", "user_id", "title", "reg_cert",
        ],
        _ => &[],
    }
}

/// 从资源 id 取高 14 位 IdKind。
fn id_kind(raw: i64) -> u16 {
    ((raw >> 48) & 0x3FFF) as u16
}

/// 把整行快照按「固定列顺序 + 出站裁剪」编码成 payload JSON 字节。
///
/// 手写 JSON 而非 `serde_json::to_vec(&Map)`：serde_json 的 Map 默认是 BTreeMap
/// （按 key 排序），无法保证 §4.9 要求的建表列顺序。这里按 `cols` 顺序逐项写，
/// 顺序确定、跨版本一致。
pub fn encode_payload(raw_id: i64, fields: &Map<String, Value>) -> Vec<u8> {
    let cols = ordered_columns(id_kind(raw_id));
    // (列名, 值) 的有序序列；敏感列裁剪。
    let pairs: Vec<(&str, Value)> = if cols.is_empty() {
        // 未知类型：原样输出（Map 自身有序），仍做敏感字段裁剪
        fields
            .iter()
            .filter(|(k, _)| !STRIPPED_FIELDS.contains(&k.as_str()))
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect()
    } else {
        // 固定列顺序：只输出 schema 列，缺列补 null（id_card_i64 保留，原文 id_card 裁剪）
        cols.iter()
            .filter(|&&c| !STRIPPED_FIELDS.contains(&c))
            .map(|&c| (c, fields.get(c).cloned().unwrap_or(Value::Null)))
            .collect()
    };
    let mut out = String::with_capacity(256);
    out.push('{');
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 { out.push(','); }
        out.push('"');
        out.push_str(k);
        out.push_str("\":");
        if let Ok(s) = serde_json::to_string(v) { out.push_str(&s); }
    }
    out.push('}');
    out.into_bytes()
}

/// 一次编辑动作 → 一条增量记录（`RawChange`）。
pub fn encode_action(action: &HrAction) -> Result<RawChange, String> {
    let id = parse_id(&action.resource)
        .ok_or_else(|| format!("资源 id 非法：{}", action.resource))?;
    let raw = id.as_i64();
    if raw <= 0 {
        return Err(format!("资源 id 必须为正：{}", action.resource));
    }
    // 整行快照（增/改）或空行（删/标记）；rid 统一内嵌，标记加在每行上。
    let row = if action.op.carries_snapshot() {
        encode_payload(raw, &action.fields)
    } else {
        Vec::new()
    };
    Ok(RawChange::new(action.op, raw, row))
}

/// 压缩一段时间内的动作：同 `resource` 只保留最后一次，按 resource 升序。
/// 这就是「上传前先压缩时间段内的数据」——`normalize_changes` 按内嵌 __rid 唯一 + 升序。
pub fn compress_actions(actions: &[HrAction]) -> Result<Vec<RawChange>, String> {
    let changes = actions.iter().map(encode_action).collect::<Result<Vec<_>, _>>()?;
    Ok(normalize_changes(changes))
}

/// 把压缩后的变更项集合封装成线上增量包。
///
/// `start` / `next_id` 是区间坐标（十进制串，单调）：保留十进制——全量包哨兵
/// `start == "0"` 被服务端与前端直接识别（§0A），且 `next_id` 作为游标透传。
/// 块级 `resource_id` 固定为人事资源锚点（这些块来自人事库）；
/// `changes[].resource` 是内部句柄，按 12/05 定稿用 **base64** 承载。
pub fn to_wire_changes(changes: Vec<RawChange>, start: &str, next_id: &str) -> WireDelta {
    WireDelta {
        resource_id: block_id_to_wire(RESOURCE_ID_HR.as_i64()),
        id: start.to_string(),
        next_id: next_id.to_string(),
        changes: changes
            .into_iter()
            .map(|c| {
                let rid = c.resource_id().expect("变更行必须内嵌资源 id");
                WireChange {
                    op: c.op.as_u8(),
                    resource: block_id_to_wire(rid),
                    payload: base64::Engine::encode(
                        &base64::engine::general_purpose::STANDARD,
                        &c.payload,
                    ),
                }
            })
            .collect(),
    }
}

/// 一步到位：动作列表 → 压缩 → 线上增量包。
pub fn actions_to_changes(actions: &[HrAction], start: &str, next_id: &str) -> Result<WireDelta, String> {
    let changes = compress_actions(actions)?;
    Ok(to_wire_changes(changes, start, next_id))
}

/// 把整行 JSON 从 Value 转成 Map（前端传对象时用）。
pub fn fields(v: Value) -> Result<Map<String, Value>, String> {
    v.as_object()
        .cloned()
        .ok_or_else(|| "整行快照必须是 JSON 对象".to_string())
}

/// 便捷构造：从列名→值的键值对建整行快照（测试 / 前端桥接用）。
#[allow(dead_code)]
pub fn row(pairs: &[(&str, Value)]) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in pairs { m.insert((*k).to_string(), v.clone()); }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::IdKind;
    use crate::DefaultTimeId;
    use serde_json::json;

    fn rid(time: i64, kind: IdKind) -> String {
        DefaultTimeId::new(time)
            .to_id(kind)
            .as_i64()
            .to_string()
    }

    #[test]
    fn one_action_one_change() {
        let r = rid(100, IdKind::Staff);
        let a = HrAction::update(r.clone(), row(&[
            ("user_id", json!(parse_id(&r).unwrap().as_i64())),
            ("position", json!("工程师")),
        ]));
        let c = encode_action(&a).unwrap();
        assert_eq!(c.op, ChangeOp::Update);
        assert_eq!(c.resource_id(), Some(parse_id(&r).unwrap().as_i64()));
        // payload 是整行快照 JSON（schema 内列保留）
        let v: Value = serde_json::from_slice(&c.payload).unwrap();
        assert_eq!(v["position"], "工程师");
    }

    #[test]
    fn compress_same_resource_keeps_last() {
        let r = rid(100, IdKind::Staff);
        let actions = vec![
            HrAction::insert(r.clone(), row(&[("position", json!("旧职务"))])),
            HrAction::update(r.clone(), row(&[("position", json!("新职务"))])),
            HrAction::update(r.clone(), row(&[("position", json!("最终职务"))])),
        ];
        let changes = compress_actions(&actions).unwrap();
        assert_eq!(changes.len(), 1, "同一资源压缩成一条");
        let v: Value = serde_json::from_slice(changes.as_slice()[0].payload.as_slice()).unwrap();
        assert_eq!(v["position"], "最终职务");
    }

    #[test]
    fn compress_insert_then_delete_is_delete() {
        let r = rid(100, IdKind::Contract);
        let actions = vec![
            HrAction::insert(r.clone(), row(&[("seq", json!(1))])),
            HrAction::delete(r.clone()),
        ];
        let changes = compress_actions(&actions).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes.as_slice()[0].op, ChangeOp::Delete, "最后一次动作定净操作");
        // 删除行不再为空：payload 至少含 __rid，供 wire 还原 change.resource
        assert_eq!(changes.as_slice()[0].resource_id(), Some(parse_id(&r).unwrap().as_i64()));
    }

    #[test]
    fn compress_delete_then_insert_is_insert() {
        let r = rid(100, IdKind::Contract);
        let actions = vec![
            HrAction::delete(r.clone()),
            HrAction::insert(r.clone(), row(&[("seq", json!(2))])),
        ];
        let changes = compress_actions(&actions).unwrap();
        assert_eq!(changes.as_slice()[0].op, ChangeOp::Insert);
    }

    #[test]
    fn compress_distinct_resources_sorted() {
        let r1 = rid(300, IdKind::Staff);
        let r2 = rid(100, IdKind::Staff);
        let actions = vec![
            HrAction::update(r1.clone(), row(&[("position", json!("A"))])),
            HrAction::update(r2.clone(), row(&[("position", json!("B"))])),
        ];
        let changes = compress_actions(&actions).unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes.as_slice()[0].resource_id(), Some(parse_id(&r2).unwrap().as_i64()), "按 id 升序");
    }

    #[test]
    fn strip_raw_id_card_not_in_payload() {
        let r = rid(100, IdKind::Change); // hr_change 有 id_card 原文列
        let a = HrAction::update(r.clone(), row(&[
            ("id_card", json!("340123199001011234")),
            ("id_card_i64", json!(123456789)),
            ("remark", json!("转岗")),
        ]));
        let c = encode_action(&a).unwrap();
        let v: Value = serde_json::from_slice(&c.payload).unwrap();
        assert!(v.get("id_card").is_none(), "身份证原文不进 payload");
        assert_eq!(v["remark"], "转岗");
    }

    #[test]
    fn staff_payload_uses_fixed_column_order() {
        let r = rid(100, IdKind::Staff);
        let a = HrAction::update(r.clone(), row(&[
            ("name", json!("不存在的列")), // 非 schema 列应被丢弃
            ("user_id", json!(parse_id(&r).unwrap().as_i64())),
            ("dept_id", json!(7)),
        ]));
        let c = encode_action(&a).unwrap();
        let txt = String::from_utf8(c.payload).unwrap();
        assert!(txt.starts_with("{\"user_id\":"), "首列是 user_id：{}", txt);
        assert!(!txt.contains("name"), "非 schema 列不进 payload");
        assert!(txt.contains("\"dept_id\":7"));
    }

    #[test]
    fn wire_block_roundtrip_payload() {
        let r = rid(100, IdKind::Staff);
        let actions = vec![HrAction::update(r.clone(), row(&[
            ("user_id", json!(parse_id(&r).unwrap().as_i64())),
        ]))];
        let block = actions_to_changes(&actions, "0", "999").unwrap();
        assert_eq!(block.resource_id, block_id_to_wire(RESOURCE_ID_HR.as_i64()));
        assert_eq!(block.id, "0");
        assert_eq!(block.next_id, "999");
        assert_eq!(block.changes.len(), 1);
        assert_eq!(block.changes[0].op, ChangeOp::Update.as_u8());
        let dec = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &block.changes[0].payload,
        ).unwrap();
        let v: Value = serde_json::from_slice(&dec).unwrap();
        assert_eq!(v["user_id"], parse_id(&r).unwrap().as_i64());
    }

    #[test]
    fn invalid_resource_id_is_error() {
        let a = HrAction::update("not-a-number", Map::new());
        assert!(encode_action(&a).is_err());
    }
}
