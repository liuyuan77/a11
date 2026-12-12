//! 三方合并（Git 式 merge-one-file 的领域版）
//!
//! 用于"终端确认流程"：asset 采集块 = theirs，资源现状 = ours，发起时的
//! 基线 = base（见知识库《IT资源库与服务器身份设计定稿说明》与用户 2026-12-06
//! 定调："用流程传递数据给 it 资源拥有者，他判断和合并到资源内，逻辑参考 git"）。
//!
//! # 规则（对齐 `git-merge-one-file` 的逐文件四分支）
//!
//! | base | ours | theirs | 结果 |
//! |------|------|--------|------|
//! | 无   | 无   | 有     | 取 theirs（新增） |
//! | 无   | 有   | 无     | 保留 ours |
//! | 有   | =base | ≠base | 取 theirs（快进） |
//! | 有   | ≠base | =base | 保留 ours |
//! | 有   | =ours | =theirs | 取之（一致） |
//! | 有   | ≠base | ≠base 且 ≠ours | **冲突**：保留 ours，列出 theirs 待人工裁决 |
//!
//! 删除语义：一方删另一方未改→删；双方都改且不同→冲突（保留 ours）。
//! 本模块是纯领域逻辑：不做 IO、不碰数据库，服务器与拥有者设备共用。

use super::{find_change, normalize_changes, RawChange};

/// 一条待人工裁决的冲突（Git 冲突标记的领域对应物）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeConflict {
    /// 冲突资源 id（raw i64）
    pub resource: i64,
    /// 拥有者当前值（ours；整行快照字节）
    pub ours: Vec<u8>,
    /// 采集上报值（theirs；整行快照字节）
    pub theirs: Vec<u8>,
}

/// 三方合并结果。
#[derive(Debug, Clone)]
pub struct MergeResult {
    /// 合并后的变更项集合（规范化 Vec，可直接进块）
    pub changes: Vec<RawChange>,
    /// 需拥有者人工裁决的资源（非空时不应直接写回）
    pub conflicts: Vec<MergeConflict>,
}

/// 比较两个变更是否"相同"（op + payload；resource 已由调用方按 key 对齐）。
fn same(a: Option<&RawChange>, b: Option<&RawChange>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.op == y.op && x.payload == y.payload,
        _ => false,
    }
}

/// 三方合并：base = 共同祖先，ours = 资源现状，theirs = 采集上报。
///
/// 返回 `changes` 为可以直接构造结果块的净变化（保留有序唯一），
/// `conflicts` 非空时表示这些资源必须人工裁决后才可写回。
pub fn merge3(base: &[RawChange], ours: &[RawChange], theirs: &[RawChange]) -> MergeResult {
    let mut out: Vec<RawChange> = Vec::new();
    let mut conflicts = Vec::new();

    // 三方的资源 id 并集（输入须已按 abs_id 规范化）
    let mut ids: Vec<i64> = Vec::new();
    for c in base.iter().chain(ours.iter()).chain(theirs.iter()) {
        let id = c.abs_id();
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    ids.dedup();

    for id in ids {
        let b = find_change(base, id);
        let o = find_change(ours, id);
        let t = find_change(theirs, id);

        let pick = if same(o, t) {
            // 两边一致（含双方都删）→ 取之
            o.or_else(|| t)
        } else if same(o, b) {
            // ours 未改 → 快进取 theirs（含 theirs 删除）
            t
        } else if same(t, b) {
            // theirs 未改 → 保留 ours
            o
        } else {
            // 双方都改且不同 → 冲突：保留 ours，记录 theirs 候选
            if let (Some(oc), Some(tc)) = (o, t) {
                conflicts.push(MergeConflict {
                    resource: oc.resource.as_i64(),
                    ours: oc.payload.clone(),
                    theirs: tc.payload.clone(),
                });
            }
            o.or_else(|| t)
        };

        // 删除项在快照语义下用 Delete 表达（payload 空）；其余原样入结果。
        if let Some(c) = pick {
            out.push(c.clone());
        }
    }

    MergeResult { changes: normalize_changes(out), conflicts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::principal::ResourceId;
    use crate::id::TimeId;
    use crate::system::SYSTEM_TZ_OFFSET_MS;
    use crate::model::ChangeOp;

    const U: i64 = SYSTEM_TZ_OFFSET_MS;

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(TimeId::<U>::new(v))
    }
    fn upd(id: i64, payload: &str) -> RawChange {
        RawChange {
            op: ChangeOp::Update,
            resource: rid(id),
            payload: payload.as_bytes().to_vec(),
        }
    }
    fn changes(v: Vec<RawChange>) -> Vec<RawChange> {
        normalize_changes(v)
    }

    #[test]
    fn fast_forward_when_ours_unchanged() {
        let base = changes(vec![upd(1, "old")]);
        let theirs = changes(vec![upd(1, "collected")]);
        let r = merge3(&base, &Vec::new(), &theirs);
        assert!(r.conflicts.is_empty());
        assert_eq!(find_change(&r.changes, 1).unwrap().payload, b"collected");
    }

    #[test]
    fn keep_ours_when_theirs_unchanged() {
        let base = changes(vec![upd(1, "old")]);
        let ours = changes(vec![upd(1, "manual")]);
        let r = merge3(&base, &ours, &base);
        assert!(r.conflicts.is_empty());
        assert_eq!(find_change(&r.changes, 1).unwrap().payload, b"manual");
    }

    #[test]
    fn both_changed_same_is_not_conflict() {
        let base = changes(vec![upd(1, "old")]);
        let r = merge3(&base, &changes(vec![upd(1, "same")]), &changes(vec![upd(1, "same")]));
        assert!(r.conflicts.is_empty());
        assert_eq!(find_change(&r.changes, 1).unwrap().payload, b"same");
    }

    #[test]
    fn both_changed_different_is_conflict_keeping_ours() {
        let base = changes(vec![upd(1, "old")]);
        let ours = changes(vec![upd(1, "manual")]);
        let theirs = changes(vec![upd(1, "collected")]);
        let r = merge3(&base, &ours, &theirs);
        assert_eq!(r.conflicts.len(), 1);
        assert_eq!(r.conflicts[0].resource, 1);
        assert_eq!(r.conflicts[0].ours, b"manual");
        assert_eq!(r.conflicts[0].theirs, b"collected");
        assert_eq!(find_change(&r.changes, 1).unwrap().payload, b"manual", "冲突先保留 ours");
    }

    #[test]
    fn new_theirs_resource_added() {
        let r = merge3(&Vec::new(), &Vec::new(), &changes(vec![upd(7, "new")]));
        assert!(r.conflicts.is_empty());
        assert_eq!(find_change(&r.changes, 7).unwrap().payload, b"new");
    }

    #[test]
    fn delete_by_one_side_wins() {
        let base = changes(vec![upd(1, "old")]);
        let r = merge3(&base, &changes(vec![RawChange::delete(rid(1))]), &base);
        assert!(r.conflicts.is_empty());
        assert!(find_change(&r.changes, 1).unwrap().is_delete());
    }
}
