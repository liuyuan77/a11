//! Web 版增量包
//!
//! [`WebDelta`] 是领域 [`Delta`] 的线上传输视图：数据来源是领域增量包，
//! 去向是 Web 接口。领域类型留在 `delta`，Web 侧协议单独成文，两者不混。
//!
//! # id 承载
//!
//! 线上 id 超过 JS `Number` 的安全整数，故 `resource_id` / `id` / `next_id`
//! 一律走 base64（8 字节小端）不透明句柄，前端原样回传、不做数值解读；
//! 编解码用 `block_id_to_wire` / `block_id_from_wire`，与全站十进制 id 隔离。

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::id::{IdKind, TimeId};
use crate::model::{block_id_from_wire, block_id_to_wire, ChangeOp, ResourceId, WireChange};
use crate::sync::{normalize_changes, Delta, RawChange};
use crate::DefaultId;

/// 线上 payload 使用的 base64 引擎（标准字母表，带 padding）。
fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// Web 版增量包：领域 `sync::Delta` 的传输视图。
///
/// - `resource_id`：这块是谁的货（目标资源 id），base64(8 字节小端) 承载；
///   服务器据此查路由分发、终端据此做接收身份比对。
/// - `id` / `next_id`：资源内序号，左闭右开 `[id, next_id)`，base64 承载；
///   前端当不透明串回传，不做数值解读。
/// - `changes`：净变化集合。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebDelta {
    pub resource_id: String,
    pub id: String,
    pub next_id: String,
    pub changes: Vec<WireChange>,
}

impl WebDelta {
    /// 领域增量包 → Web 增量包。resource_id / id / next_id 以 base64 承载，payload 转 base64。
    ///
    /// 领域 `Delta.payload` 是不透明字节；这里显式按 `Vec<RawChange>` 解码，
    /// 再转成线上结构。编解码知识属于**转换层**，不属于 `Delta` 本身。
    /// 行资源 id 由写端内嵌 `__rid`，wire 不用单列字段。
    pub fn from_domain<const OFFSET_MS: i64>(cs: &Delta<OFFSET_MS>) -> Result<Self, String> {
        let items: Vec<RawChange> = cs
            .into_value()
            .map_err(|e| format!("增量包载荷解码失败：{e}"))?;
        let changes = items
            .iter()
            .map(|c| WireChange {
                op: c.op.as_u8(),
                payload: b64().encode(&c.payload),
            })
            .collect();
        Ok(Self {
            resource_id: block_id_to_wire(cs.resource_id.as_i64()),
            id: block_id_to_wire(cs.id.time_bits()),
            next_id: block_id_to_wire(cs.next_id.time_bits()),
            changes,
        })
    }

    /// Web 增量包 → 领域增量包（base64 与十进制均可解，见 [`block_id_from_wire`]）。
    ///
    /// 校验：resource_id 必填且可解、op ∈ 1..=4、区间非空（next_id > id）、payload base64 合法；
    /// 领域载荷 payload 原样保留（资源 id 已由写端内嵌 `__rid`）；
    /// 同名重复项由 [`normalize_changes`] 去重。
    pub fn into_domain<const OFFSET_MS: i64>(&self) -> Result<Delta<OFFSET_MS>, String> {
        if self.resource_id.is_empty() {
            return Err("块缺少 resource_id（上层归属必填）".to_string());
        }
        let resource_id_raw = block_id_from_wire(&self.resource_id)
            .ok_or_else(|| format!("块 resource_id 非法：{}", self.resource_id))?;
        let id_raw = block_id_from_wire(&self.id)
            .ok_or_else(|| format!("块 id 非法：{}", self.id))?;
        let next_id_raw = block_id_from_wire(&self.next_id)
            .ok_or_else(|| format!("块 next_id 非法：{}", self.next_id))?;
        if next_id_raw <= id_raw {
            return Err(format!("块区间非法：next_id({next_id_raw}) <= id({id_raw})"));
        }

        let mut changes = Vec::with_capacity(self.changes.len());
        for c in &self.changes {
            let op = ChangeOp::from_u8(c.op)
                .ok_or_else(|| format!("非法 op：{}", c.op))?;
            let payload = b64()
                .decode(&c.payload)
                .map_err(|_| "payload base64 非法".to_string())?;
            changes.push(RawChange { op, payload });
        }

        Delta::from_value(
            ResourceId::new(DefaultId::from_raw(resource_id_raw)),
            TimeId::new(id_raw).to_id(IdKind::Delta),
            TimeId::new(next_id_raw).to_id(IdKind::Delta),
            &normalize_changes(changes),
        )
        .map_err(|e| format!("增量包载荷编码失败：{e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::SYSTEM_TZ_OFFSET_MS;

    const U: i64 = SYSTEM_TZ_OFFSET_MS;
    const OWNER: i64 = 123456;

    fn tid(v: i64) -> crate::id::Id<U> {
        TimeId::<U>::new(v).to_id(IdKind::Delta)
    }

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(DefaultId::from_raw(v))
    }

    #[test]
    fn test_web_delta_from_domain_base64_and_roundtrip() {
        let start = tid(100);
        let next = tid(200);
        let owner = rid(OWNER);
        let changes = normalize_changes(vec![RawChange::alive(150, br#"{"msg":"hello"}"#.to_vec())]);
        let cs = Delta::from_value(owner, start, next, &changes).unwrap();

        let wire = WebDelta::from_domain(&cs).unwrap();
        // resource_id/id/next_id 走 base64（块协议专用），不再是裸十进制
        assert_eq!(wire.resource_id, block_id_to_wire(OWNER));
        assert_eq!(wire.id, block_id_to_wire(100));
        assert_eq!(wire.next_id, block_id_to_wire(200));
        assert_ne!(wire.id, "100");
        assert_eq!(wire.changes.len(), 1);
        let wire_payload = b64().decode(&wire.changes[0].payload).unwrap();
        let wire_row: serde_json::Value = serde_json::from_slice(&wire_payload).unwrap();
        assert_eq!(wire_row["msg"], "hello");
        assert_eq!(wire_row["__rid"], 150);

        // 反向：domain → wire → domain 无损往返
        let back = wire.into_domain::<U>().unwrap();
        assert_eq!(back.resource_id, owner);
        assert_eq!(back.id.time_bits(), 100);
        assert_eq!(back.next_id.time_bits(), 200);
        let back_items: Vec<RawChange> = back.into_value().unwrap();
        assert_eq!(back_items.len(), 1);
        let found = back_items.iter().find(|c| c.resource_id() == Some(150)).unwrap();
        assert_eq!(found.payload, wire_payload, "wire 往返 payload 原样无损");
    }

    #[test]
    fn test_web_delta_into_domain_rejects_bad() {
        fn wire(resource_id: &str, id: &str, next_id: &str, op: u8, payload: &str) -> WebDelta {
            WebDelta {
                resource_id: resource_id.to_string(),
                id: id.to_string(),
                next_id: next_id.to_string(),
                changes: vec![WireChange { op, payload: payload.to_string() }],
            }
        }
        let rid_wire = block_id_to_wire(OWNER);
        // 缺 resource_id（上层归属必填）
        assert!(wire("", "100", "200", 1, "aGVsbG8=").into_domain::<U>().is_err());
        // 非法区间
        assert!(wire(&rid_wire, "200", "100", 1, "aGVsbG8=").into_domain::<U>().is_err());
        // 非法 op
        assert!(wire(&rid_wire, "100", "200", 9, "aGVsbG8=").into_domain::<U>().is_err());
        // 非法 payload base64
        assert!(wire(&rid_wire, "100", "200", 1, "!!!").into_domain::<U>().is_err());
        // 全量包十进制 "0" 作起点可解
        assert!(wire(&rid_wire, "0", "200", 1, "aGVsbG8=").into_domain::<U>().is_ok());
    }

    #[test]
    fn test_web_delta_carries_op() {
        let start = tid(100);
        let next = tid(200);
        let changes = normalize_changes(vec![
            RawChange::new(crate::model::ChangeOp::Insert, 150, b"a".to_vec()),
            RawChange::new(crate::model::ChangeOp::Delete, 160, vec![]),
        ]);
        let cs = Delta::from_value(rid(OWNER), start, next, &changes).unwrap();
        let wire = WebDelta::from_domain(&cs).unwrap();
        assert_eq!(wire.resource_id, block_id_to_wire(OWNER));
        assert_eq!(wire.changes[0].op, 1);
        assert_eq!(wire.changes[1].op, 3);
    }
}
