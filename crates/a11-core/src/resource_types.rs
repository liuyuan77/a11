//! 资源类型清单与开天播种。
//!
//! # 口径（2026-12-11 定稿）
//!
//! - **资源类型是数据，不是枚举**：`resource_types` 一行 = 一种资源类型，
//!   `id` 即插件号。新增类型插一行即可，不改代码不重编译。
//! - **内置 IdKind 不在此表**：User / Terminal / Resource / Server / Flow 等
//!   完全集成在代码里，没有插件；本表只放"可插拔"的业务资源/流程类型。
//! - **开天播种**：盘古建库时把标准类型写进 `main.resource_types`，用固定 id
//!   （1/2/3…），与A11服务 `flow_engine::type_id` 的 `INSERT OR IGNORE` 兼容——
//!   已有记录不会被覆盖。
//!
//! 存储策略：`storage_mode` 1=增量（过程物）/ 2=全量（结果物）。
//! 注意"是否全量包"另由 `Delta.id == 0` 判定，与 storage_mode 无关。

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

/// 标准资源类型：开天播种的固定清单。
///
/// id 用固定小整数（非领域时间 id）：它们是类型模板，与实例 id 不同域；
/// A11服务 `type_id` 按 code 查，命中即用这里的 id，不会重复播种。
pub struct ResourceTypeSeed {
    pub id: i64,
    pub code: &'static str,
    pub name: &'static str,
    pub storage_mode: i64,
}

/// 通讯录聊天的资源类型号（**代码内置，非插件**）。
///
/// 聊天正文以流程单 payload 在 flow 库在途缓存，网页端只读、投递到客户端即清
/// （2026-12-18 定调）。取 5，接在四个资源大类 1/2/3/4 之后；消息流程单的
/// `type_id` 恒为此号（A11服务 `type_id()` 对 `chat` 特判，不走动态播种），网页端
/// 据此只读 flow 库。与 IdKind 内置类型一样是代码常量，不占插件动态 id 空间。
pub const RESOURCE_TYPE_CHAT: i64 = 5;

/// 开天标准清单。四类资源大类 + 通讯录聊天 + 本地语言模型。
///
/// - res_hr / res_it / res_identity / res_info：四个广义资源大类，各自是 `main.resources`
///   一行、增量链一条（hr/it/identity/info）。
/// - chat：通讯录聊天（id=5，见 [`RESOURCE_TYPE_CHAT`]），正文走流程单全量包。
/// - local_llm：本地语言模型（id=6，见 [`crate::semantic_model::RESOURCE_TYPE_LLM`]），
///   全量结果物，本机插件。
/// - 流程模板 id 从 100 起，与资源大类 id（1/2/3/4/5/6）错开，便于人肉核对。
pub const STANDARD_RESOURCE_TYPES: &[ResourceTypeSeed] = &[
    ResourceTypeSeed { id: 1, code: "res_hr", name: "人事资源", storage_mode: 1 },
    ResourceTypeSeed { id: 2, code: "res_it", name: "IT资源", storage_mode: 1 },
    ResourceTypeSeed { id: 3, code: "res_identity", name: "资源调度中心资源", storage_mode: 2 },
    ResourceTypeSeed { id: 4, code: "res_info", name: "信息中心资源", storage_mode: 2 },
    ResourceTypeSeed { id: RESOURCE_TYPE_CHAT, code: "chat", name: "通讯录聊天", storage_mode: 2 },
    ResourceTypeSeed {
        id: crate::semantic_model::RESOURCE_TYPE_LLM,
        code: crate::semantic_model::LOCAL_LLM_CODE,
        name: crate::semantic_model::LOCAL_LLM_NAME,
        storage_mode: crate::semantic_model::LOCAL_LLM_STORAGE_MODE,
    },
];

/// 盘古建库时播种标准资源类型（幂等：已有 code 或 id 不覆盖）。
pub fn seed_resource_types(conn: &Connection) -> Result<usize> {
    let mut n = 0;
    for t in STANDARD_RESOURCE_TYPES {
        let changed = conn.execute(
            "INSERT OR IGNORE INTO main.resource_types (id, code, name, storage_mode, schema_json) \
             VALUES (?1, ?2, ?3, ?4, '')",
            params![t.id, t.code, t.name, t.storage_mode],
        )?;
        n += changed;
    }
    Ok(n)
}

/// 插件版本号 KV 前缀：`server_info` 里 key = `plugin_version:<id>`，value = 版本号。
/// 缺省（key 不存在）时版本号 = 资源类型 id 本身，满足"越大版本越高"且零迁移。
pub const PLUGIN_VERSION_PREFIX: &str = "plugin_version:";

/// 读某插件的规则包版本：`server_info(plugin_version:<id>)`，无则 None（调用方回落 = id）。
pub fn plugin_version(conn: &Connection, id: i64) -> Result<Option<u64>> {
    let key = format!("{PLUGIN_VERSION_PREFIX}{id}");
    let v: Option<String> = conn
        .query_row(
            "SELECT v FROM main.server_info WHERE k=?1",
            params![key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.and_then(|s| s.parse::<u64>().ok()))
}

/// 设置某插件的规则包版本（供管理口 / 盘古播种；版本更新走两阶段同步启用）。
pub fn set_plugin_version(conn: &Connection, id: i64, version: u64) -> Result<()> {
    let key = format!("{PLUGIN_VERSION_PREFIX}{id}");
    conn.execute(
        "INSERT INTO main.server_info (k,v) VALUES (?1,?2) \
         ON CONFLICT(k) DO UPDATE SET v=excluded.v",
        params![key, version.to_string()],
    )?;
    Ok(())
}

/// 列出全部资源类型（按 id 升序），供A11服务下发清单、A11桌面按类型装载插件。
pub fn list_resource_types(conn: &Connection) -> Result<Vec<(i64, String, String, i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, code, name, storage_mode, schema_json \
         FROM main.resource_types ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4).unwrap_or_default(),
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_ids_are_unique() {
        let mut ids: Vec<i64> = STANDARD_RESOURCE_TYPES.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), STANDARD_RESOURCE_TYPES.len());
    }

    /// 建库后应能查到开天播种的三类标准资源类型（id 即插件号）。
    #[test]
    fn seed_is_idempotent_and_listable() {
        let dir = std::env::temp_dir().join(format!(
            "a11_restype_seed_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_center.db");
        let mut ids = crate::model::SystemTimeId::new(0);
        let conn = crate::db::create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        let first = list_resource_types(&conn).unwrap();
        assert_eq!(first.len(), 6, "开天应播种 6 条标准资源类型");
        assert_eq!(first[0].1, "res_hr");
        assert_eq!(first[1].1, "res_it");
        assert_eq!(first[2].1, "res_identity");
        assert_eq!(first[3].1, "res_info");
        assert_eq!(first[4].1, "chat", "通讯录聊天固定号常量已播种");
        assert_eq!(first[4].0, RESOURCE_TYPE_CHAT);
        assert_eq!(first[5].1, "local_llm", "本地语言模型固定号常量已播种");
        assert_eq!(first[5].0, crate::semantic_model::RESOURCE_TYPE_LLM);
        assert_eq!(first[5].3, crate::semantic_model::LOCAL_LLM_STORAGE_MODE);

        // 再播种一次应全部忽略，不新增、不覆盖。
        let changed = seed_resource_types(&conn).unwrap();
        assert_eq!(changed, 0);
        let second = list_resource_types(&conn).unwrap();
        assert_eq!(second, first);

        // 插件版本：缺省为 None（调用方回落 = id），设置后可读、可覆盖。
        assert_eq!(plugin_version(&conn, 2).unwrap(), None);
        set_plugin_version(&conn, 2, 9).unwrap();
        assert_eq!(plugin_version(&conn, 2).unwrap(), Some(9));
        set_plugin_version(&conn, 2, 12).unwrap(); // 覆盖（越大越高）
        assert_eq!(plugin_version(&conn, 2).unwrap(), Some(12));
        assert_eq!(plugin_version(&conn, 999).unwrap(), None);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
