//! 原始变更
//!
//! 块内的净变化项。操作类型由资源 ID 的符号编码：
//!
//! - 正数：正常资源（新增 / 修改，由 `Block::id` 进一步判定）
//! - 负数：删除标记（`-ID`，绝对值为资源 ID）

use serde::{Deserialize, Serialize};

use crate::principal::ResourceId;

// ============================================================
// RawChange
// ============================================================

/// 原始变更（块内的净变化项）
///
/// - `resource`：
///   - 正数：正常资源（新增或修改，由与 `block.id` 比较决定）
///   - 负数：删除标记（`-ID`，绝对值为资源 ID）
/// - `payload`：资源的序列化形式，格式由资源类型的 `K::encode` 决定。
///   删除时为空。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawChange {
    /// 资源标识（正数 = 正常，负数 = 删除）
    pub resource: ResourceId,
    /// 数据（删除时为空）
    pub payload: Vec<u8>,
}

impl RawChange {
    /// 新增或修改（`resource` 为正）
    ///
    /// # Panics (debug)
    ///
    /// `resource` 为负数时 panic。
    pub fn alive(resource: ResourceId, payload: Vec<u8>) -> Self {
        debug_assert!(
            !resource.time_id.is_delete(),
            "RawChange::alive: resource must be positive"
        );
        Self { resource, payload }
    }

    /// 删除（`resource` 取负）
    ///
    /// # Panics (debug)
    ///
    /// `resource` 为负数时 panic。
    pub fn deleted(resource: ResourceId) -> Self {
        debug_assert!(
            !resource.time_id.is_delete(),
            "RawChange::deleted: resource must be positive"
        );
        Self {
            resource: ResourceId::new(resource.time_id.to_delete()),
            payload: Vec::new(),
        }
    }

    /// 是否删除标记
    pub const fn is_delete(&self) -> bool {
        self.resource.time_id.is_delete()
    }

    /// 资源的绝对 ID（无论正负）
    pub const fn abs_id(&self) -> i64 {
        self.resource.time_id.abs()
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{TimeId, BEIJING_OFFSET_MS};

    const U: i64 = BEIJING_OFFSET_MS;

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(TimeId::<U>::new(v))
    }

    #[test]
    fn test_alive() {
        let c = RawChange::alive(rid(100), vec![1, 2, 3]);
        assert!(!c.is_delete());
        assert_eq!(c.abs_id(), 100);
        assert_eq!(c.resource.time_id.as_i64(), 100);
        assert_eq!(c.payload, vec![1, 2, 3]);
    }

    #[test]
    fn test_deleted() {
        let c = RawChange::deleted(rid(100));
        assert!(c.is_delete());
        assert_eq!(c.abs_id(), 100);
        assert_eq!(c.resource.time_id.as_i64(), -100);
        assert!(c.payload.is_empty());
    }

    #[test]
    fn test_abs_id_negative() {
        let c = RawChange::deleted(rid(42));
        assert_eq!(c.abs_id(), 42);
    }
}