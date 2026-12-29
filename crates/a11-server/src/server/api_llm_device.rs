//! 设备大模型选项（2026-12-29 定调）。
//!
//! - 「大模型是否安装」不是 IT 源库属性：IT 源库 24 列不变，其增量投影到中心库
//!   `main.terminals.llm_option` 时，新设备天然取 `DEFAULT 0` = 无；
//! - 用户对软件配置作出选择时，客户端保存插件后经 `ReportLlmOption` 上报服务器改这一列；
//!   判权沿用「登录者 == 设备拥有人 且 设备 == 本次会话绑定终端」；
//! - 列值三态：`0`=无、`RESOURCE_ID_LOCAL_LLM`（Resource kind 0x0002 + time=6
//!   = 562949953421318）=本机模型启用、`RESOURCE_ID_SERVER_LLM`（锚点 5
//!   = 562949953421317）=本机避让下线（由服务端模型接管）；不存模型字符串、不存布尔；
//! - **同机唯一性（2026-12-29 定调，最简版）**：客户端大模型载入前直接 TCP 探测
//!   `127.0.0.1:42025`（A11 服务管理口），可达即关闭本机 42123 载入通道（安装保留），
//!   并按锚点 5 上报本列；服务端不依赖 MachineGuid 反查宿主设备，仅按登录者==拥有人
//!   且设备==绑定终端写这一列；
//! - `ListLlmDevices` 把中心库中 `llm_option = RESOURCE_ID_LOCAL_LLM` 的设备下发给 A11 桌面
//!   的大模型按钮「设备」组，仅内部逻辑、不进主通讯录、不可作聊天收件人。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{LlmDeviceView, ServerMsg, RESOURCE_ID_LOCAL_LLM, RESOURCE_ID_SERVER_LLM};

use crate::state::{AppState, Session};
use crate::util::{to_raw, to_wire};

const LLM_NONE: i64 = 0;

/// 唯一的选项解析真源：三态 0 / 本机锚点 6 / 避让锚点 5。
fn resolve_llm_option(raw: i64) -> Result<(i64, String)> {
    let message = match raw {
        LLM_NONE => "已清除本机大模型选项".to_string(),
        x if x == RESOURCE_ID_LOCAL_LLM.as_i64() => "已上报本机大模型选项".to_string(),
        x if x == RESOURCE_ID_SERVER_LLM.as_i64() => {
            "已记录本机模型避让（安装保留）".to_string()
        }
        _ => {
            return Err(anyhow!(
                "无效的大模型选项：仅支持 0（无）、{}（本机模型）或 {}（避让）",
                RESOURCE_ID_LOCAL_LLM.as_i64(),
                RESOURCE_ID_SERVER_LLM.as_i64()
            ))
        }
    };
    Ok((raw, message))
}

/// 客户端按本机运行态上报，服务器按绑定终端更新中心库 `llm_option`。
pub(crate) fn report_llm_option(
    state: &AppState,
    session: &Arc<Session>,
    option: &str,
) -> Result<Vec<ServerMsg>> {
    let uid = to_raw(&session.current_uid()?)?;
    let dev = session
        .current_device()
        .ok_or_else(|| anyhow!("无绑定设备，无法上报大模型选项"))?;
    let raw = to_raw(option)?;
    let (effective, message) = resolve_llm_option(raw)?;
    let db = state.db.lock().unwrap();
    let owner: i64 = db
        .query_row(
            "SELECT owner FROM main.terminals WHERE id=?1",
            params![dev.terminal_id],
            |r| r.get(0),
        )
        .map_err(|_| anyhow!("当前设备不在调度中心台账中"))?;
    if owner != uid {
        return Err(anyhow!("仅设备拥有人可上报本机大模型选项"));
    }
    db.execute(
        "UPDATE main.terminals SET llm_option=?1 WHERE id=?2",
        params![effective, dev.terminal_id],
    )?;
    Ok(vec![ServerMsg::Ok { message }])
}

/// 中心库中全部已配置大模型的设备（大模型按钮下「设备」组的数据源）。
pub(crate) fn list_llm_devices(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    let db = state.db.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT t.id, t.owner, COALESCE(u.name,''), t.llm_option \
         FROM main.terminals t LEFT JOIN main.users u ON u.id=t.owner \
         WHERE t.llm_option=?1 ORDER BY t.id",
    )?;
    let devices = stmt
        .query_map(params![RESOURCE_ID_LOCAL_LLM.as_i64()], |r| {
            Ok(LlmDeviceView {
                id: to_wire(r.get::<_, i64>(0)?),
                owner: to_wire(r.get::<_, i64>(1)?),
                owner_name: r.get::<_, String>(2)?,
                llm_option: to_wire(r.get::<_, i64>(3)?),
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(vec![ServerMsg::LlmDevices { devices }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DeviceCtx;
    use a11::model::SystemTimeId;

    fn test_state() -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "a11_llm_option_test_{}_{}",
            std::process::id(),
            a11::util::datetime_i64()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_center.db");
        let mut ids = SystemTimeId::new(0);
        let conn = a11::db::create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();
        let cfg = crate::config::SecurityConfig {
            tls: false,
            tls_cert: String::new(),
            tls_key: String::new(),
            public_https: false,
            allowed_origins: Vec::new(),
            session_ttl: std::time::Duration::from_secs(3600),
            login_max_fail: 5,
            pangu_login_max_fail: 3,
            ip_login_max_fail: 20,
            login_lock: std::time::Duration::from_secs(60),
            audit_log: String::new(),
        };
        (AppState::new(conn, ids, cfg, None), dir)
    }

    #[test]
    fn report_and_list_llm_devices_use_resource_type_id() {
        let (st, dir) = test_state();
        let s = Arc::new(Session::default());
        st.bind_session("t-llm", &s, "11".into());
        let tid = a11::terminal::TERMINAL_ID_PANGU;
        st.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO main.terminals (id, owner, llm_option) VALUES (?1, ?2, 0)",
                params![tid, 11i64],
            )
            .unwrap();
        s.bind_device(DeviceCtx {
            guid: a11::I128::ZERO,
            terminal_id: tid,
            owner: 11,
            role: crate::state::DeviceRole::Owner,
        });

        // 初始 0（无）→ 设备组为空
        let out = list_llm_devices(&st, &s).unwrap();
        assert!(matches!(&out[0], ServerMsg::LlmDevices { devices, .. } if devices.is_empty()));

        // 上报大模型资源类型 ID → 设备组出现 Terminal:11
        report_llm_option(&st, &s, &RESOURCE_ID_LOCAL_LLM.as_i64().to_string()).unwrap();
        let out = list_llm_devices(&st, &s).unwrap();
        match &out[0] {
            ServerMsg::LlmDevices { devices, .. } => {
                assert_eq!(devices.len(), 1);
                assert_eq!(devices[0].id, tid.to_string());
                assert_eq!(devices[0].owner_name, "PANGU");
                assert_eq!(
                    devices[0].llm_option,
                    RESOURCE_ID_LOCAL_LLM.as_i64().to_string()
                );
            }
            _ => panic!("期望 LlmDevices"),
        }

        // 非法值 / 非拥有人拒绝（拥有人真源是中心库 terminals.owner，以登录工号比对）
        assert!(report_llm_option(&st, &s, "1").is_err());
        st.bind_session("t-llm", &s, "99".into());
        assert!(report_llm_option(&st, &s, "0").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn llm_option_accepts_three_states_only() {
        // 0=无 / 本机锚点 6 / 避让锚点 5
        let (v, msg) = resolve_llm_option(RESOURCE_ID_LOCAL_LLM.as_i64()).unwrap();
        assert_eq!(v, RESOURCE_ID_LOCAL_LLM.as_i64());
        assert!(msg.contains("本机"));
        let (v, msg) = resolve_llm_option(RESOURCE_ID_SERVER_LLM.as_i64()).unwrap();
        assert_eq!(v, RESOURCE_ID_SERVER_LLM.as_i64());
        assert!(msg.contains("避让"));
        let (v, _) = resolve_llm_option(LLM_NONE).unwrap();
        assert_eq!(v, LLM_NONE);
        assert!(resolve_llm_option(1).is_err());
    }
}
