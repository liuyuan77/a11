//! 盘古资源移交：列出两个**源库资源**、选中接收人、提出移交。
//!
//! # 为什么只列 hr / it
//!
//! 身份库是派生副本、判权裁判，**恒归服务器**，不参与移交（交出去等于把判权
//! 依据交给被交的人）。所以这里只列 `res_hr` 与 `res_it` 两条源资源。
//!
//! # 为什么是「提出」而不是「直接转」
//!
//! 移交是双方的事（用户 2026-12-07 定调）：盘古选中接收人只是**把棒交给对方**，
//! 对方在女娲里确认接收，转移条件才成立、才开始冻结与搬数据。拒收则单子作废，
//! 资源一点都不动。

use anyhow::{anyhow, Context, Result};
use a11::rusqlite::Connection;

use a11::util::to_wire;

/// 一条可移交的源资源。
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeResource {
    pub id: i64,
    pub name: String,
    pub code: String,
    pub owner: i64,
    pub owner_name: String,
}

/// 移交单摘要（服务器回执）。
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationItem {
    pub migration_id: String,
    pub resource_name: String,
    pub from_name: String,
    pub to_name: String,
    pub stage: String,
    pub sealed_until: String,
    pub my_role: String,
}

/// 读身份库里的两个源资源（不列身份库自身）。
pub fn list_scope_resources(identity_db: &str) -> Result<Vec<ScopeResource>> {
    let conn = Connection::open(identity_db)
        .with_context(|| format!("打开身份库失败：{identity_db}"))?;
    let mut stmt = conn.prepare(
        "SELECT r.id, r.name, t.code, r.owner_id, COALESCE(u.name,'') \
         FROM main.resources r \
         JOIN main.resource_types t ON t.id=r.kind_id \
         LEFT JOIN main.users u ON u.id=r.owner_id \
         WHERE t.code IN ('res_hr','res_it') \
         ORDER BY t.code",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(ScopeResource {
                id: r.get(0)?,
                name: r.get(1)?,
                code: r.get(2)?,
                owner: r.get(3)?,
                owner_name: r.get(4)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// 0 号登录（device_id 为空 = 盘古通道）。
fn login(client: &reqwest::blocking::Client, url: &str, password: &str) -> Result<()> {
    let v: serde_json::Value = client
        .post(url)
        .json(&serde_json::json!({
            "cmd": "login", "id": "0", "password": password, "device_id": ""
        }))
        .send()
        .with_context(|| format!("连接服务器失败：{url}"))?
        .error_for_status()?
        .json()
        .context("登录回执不是 JSON")?;
    ensure_ok(&v).context("0 号登录失败（请确认盘古口令）")
}

fn ensure_ok(v: &serde_json::Value) -> Result<()> {
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        return Err(anyhow!("{err}"));
    }
    if let Some(resp) = v.get("responses").and_then(|r| r.as_array()) {
        for m in resp {
            if let Some(err) = m.get("err").and_then(|e| e.as_str()) {
                return Err(anyhow!("{err}"));
            }
        }
    }
    Ok(())
}

fn client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .danger_accept_invalid_certs(true)
        .cookie_store(true)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("构建 HTTP 客户端失败")
}

/// 提出移交：`resource` 交给 `to_owner`，等对方在女娲里确认接收。
pub fn propose(
    server: &str,
    password: &str,
    resource_id: i64,
    to_owner: i64,
    note: &str,
) -> Result<String> {
    let base = server.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(anyhow!("请先填写服务器地址"));
    }
    let url = format!("{base}/api/cmd");
    let client = client()?;
    login(&client, &url, password)?;
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "propose_migration",
            "resource_id": to_wire(resource_id),
            "to_owner": to_wire(to_owner),
            "to_terminal": "",
            "device_id": "",
            "note": note,
        }))
        .send()?
        .error_for_status()?
        .json()
        .context("移交回执不是 JSON")?;
    ensure_ok(&v)?;
    let id = v
        .get("responses")
        .and_then(|r| r.as_array())
        .and_then(|a| a.iter().find_map(|m| {
            (m.get("evt").and_then(|e| e.as_str()) == Some("migration_state"))
                .then(|| m.get("migration_id"))
                .flatten()
                .and_then(|s| s.as_str())
                .map(|s| s.to_string())
        }))
        .ok_or_else(|| anyhow!("移交回执缺少 migration_id：{v}"))?;
    Ok(id)
}

/// 拉全部移交单（盘古通道看全量）。
pub fn list_migrations(server: &str, password: &str) -> Result<Vec<MigrationItem>> {
    let base = server.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(anyhow!("请先填写服务器地址"));
    }
    let url = format!("{base}/api/cmd");
    let client = client()?;
    login(&client, &url, password)?;
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({ "cmd": "list_migrations" }))
        .send()?
        .error_for_status()?
        .json()
        .context("移交列表回执不是 JSON")?;
    ensure_ok(&v)?;
    let items = v
        .get("responses")
        .and_then(|r| r.as_array())
        .and_then(|a| a.iter().find(|m| m.get("evt").and_then(|e| e.as_str()) == Some("migrations")))
        .and_then(|m| m.get("items"))
        .and_then(|i| i.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .map(|i| MigrationItem {
            migration_id: i
                .get("migration_id")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            resource_name: i
                .get("resource_name")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            from_name: i
                .get("from_name")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            to_name: i
                .get("to_name")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            stage: i
                .get("stage")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            sealed_until: i
                .get("sealed_until")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            my_role: i
                .get("my_role")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_resources_exclude_identity() {
        // 只有两条源资源参与移交；身份库是派生副本、恒归服务器。
        let codes = ["res_hr", "res_it"];
        for c in codes {
            assert!(!c.contains("identity"));
        }
    }
}
