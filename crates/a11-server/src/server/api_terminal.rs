//! 设备握手（设备线①）：`terminal_hello` 资产指纹认定状态机。
//!
//! nvwa Rust 直连上报指纹（免登录、免 Cookie），服务端按三层资产核对模型
//! （见 `a11::terminal`）处理：
//! - MachineGuid 命中 = 正常：核对字段变化只记审计；主锚点变化置 review=1（待核实）
//! - MachineGuid 不中但锚点吻合 = 同机待核实（重装系统）：沿用原记录、权限不衰减
//! - 锚点大面积不吻合 = 新设备：登记 pending，兜底权限（同浏览器）
//! **异常不自动断权，处理权在 IT**；主机名与显示器不参与认定（用户定调）。
//!
//! 上报值须先经 `a11::terminal` 规范化（GUID 小写、MAC 统一 `AA-BB-...`、
//! 序列号大写），比较全部基于规范化后的值。

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::terminal::{
    anchor_changes, anchors_likely_same, Anchors, STATUS_BUILTIN, STATUS_CONFIRMED,
    TERMINAL_FALLBACK_ID,
};
use a11::model::{ClientMsg, ServerMsg};

use crate::state::AppState;
use crate::util::{
    cpu_hex_from_value, cpu_hex_to_i64, datetime_i64, datetime_i64_from_text,
    guid_hex_from_value, guid_text_to_blob, now, to_wire,
};

/// 把审计事件追加进 terminals.audit（JSON 数组，保留最近 50 条防膨胀）。
fn push_audit(existing: &str, event: &str) -> String {
    let mut list: Vec<serde_json::Value> =
        serde_json::from_str(existing).unwrap_or_default();
    list.push(serde_json::from_str(event).expect("event must be valid json"));
    if list.len() > 50 {
        list = list.split_off(list.len() - 50);
    }
    serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())
}

/// 处理 `TerminalHello`：认定或登记设备，返回 `TerminalAck`。
pub(crate) fn terminal_hello(
    state: &AppState,
    msg: &ClientMsg,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    let ClientMsg::TerminalHello {
        machine_guid,
        system_uuid,
        terminal_sn,
        cpu,
        cpu_model,
        macs,
        disk_serials,
        brand_model,
        terminal_kind,
        memory,
        gpu,
        disk_capacity,
        os_version,
        os_install_time,
        monitors,
    } = msg
    else {
        return Err(anyhow!("terminal_hello 收到非设备指纹消息"));
    };

    // 规范化指纹
    let fp = Anchors::new(
        machine_guid,
        system_uuid,
        terminal_sn,
        cpu,
        &macs.join(","),
        &disk_serials.join(","),
    );
    let check = (
        brand_model.trim(),
        terminal_kind.trim(),
        memory.trim(),
        gpu.trim(),
        disk_capacity.trim(),
        os_version.trim(),
        os_install_time.trim(),
        monitors.trim(),
    );
    let now_str = now();                    // 审计 JSON 仍用可读时间
    let at_i64 = datetime_i64();            // 表内时间列存内部 i64
    let install_i64 = datetime_i64_from_text(os_install_time.trim());

    // 兜底：MachineGuid 缺失（nil/空/无法解析）→ 兜底设备 Terminal:0
    if fp.machine_guid.is_empty() {
        state.audit("terminal_hello", peer_ip, "MachineGuid 缺失，回落兜底设备 Terminal:0");
        return Ok(vec![ServerMsg::TerminalAck {
            terminal_id: to_wire(TERMINAL_FALLBACK_ID),
            status: STATUS_BUILTIN.to_string(),
            review: false,
            offline_allowed: false,
        }]);
    }

    let db = state.db.lock().unwrap();

    // ---------- 路径一：MachineGuid 命中 ----------
    let hit: Option<(i64, String, String, String, String, String, String, String, i64)> = db
        .query_row(
            "SELECT id, machine_guid, system_uuid, terminal_sn, cpu, mac_set, disk_serial_set, status, review \
             FROM terminals WHERE machine_guid=?1",
            params![guid_text_to_blob(&fp.machine_guid)],
            |r| {
                let guid: rusqlite::types::Value = r.get(1)?;
                let uuid: rusqlite::types::Value = r.get(2)?;
                let cpu: rusqlite::types::Value = r.get(4)?;
                Ok((
                    r.get(0)?, guid_hex_from_value(&guid), guid_hex_from_value(&uuid),
                    r.get(3)?, cpu_hex_from_value(&cpu),
                    r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?,
                ))
            },
        )
        .ok();

    if let Some((
        tid, _old_guid, old_uuid, old_sn, old_cpu, old_macs, old_disks, status, review,
    )) = hit
    {
        let stored = Anchors::new("", &old_uuid, &old_sn, &old_cpu, &old_macs, &old_disks);
        let changes = anchor_changes(&stored, &fp);
        // 锚点变化 → 置待核实（权限不衰减，只记审计等 IT 实地核实）
        let new_review = if changes.is_empty() { review } else { 1 };
        let audit_event = if changes.is_empty() {
            serde_json::json!({ "type": "hello", "at": now_str, "review": new_review })
        } else {
            serde_json::json!({
                "type": "anchor_change", "at": now_str, "changes": changes,
                "old": { "system_uuid": old_uuid, "terminal_sn": old_sn, "cpu": old_cpu,
                         "mac_set": old_macs, "disk_serial_set": old_disks },
                "new": { "system_uuid": fp.system_uuid, "terminal_sn": fp.terminal_sn, "cpu": fp.cpu,
                         "mac_set": fp.mac_set, "disk_serial_set": fp.disk_serial_set }
            })
        };
        let old_audit: String =
            db.query_row("SELECT audit FROM terminals WHERE id=?1", params![tid], |r| r.get(0))?;
        db.execute(
            "UPDATE terminals SET cpu_model=?1, brand_model=?2, terminal_kind=?3, memory=?4, gpu=?5, \
             disk_capacity=?6, os_version=?7, os_install_time=?8, monitors=?9, \
             review=?10, last_hello=?11, audit=?12 WHERE id=?13",
            params![
                cpu_model.trim(), check.0, check.1, check.2, check.3, check.4, check.5, check.6, check.7,
                new_review, at_i64, push_audit(&old_audit, &audit_event.to_string()), tid,
            ],
        )?;
        if !changes.is_empty() {
            state.audit(
                "terminal_anchor_change",
                peer_ip,
                &format!("设备 {} 锚点变化 {:?}，已标记待核实（权限不变）", tid, changes),
            );
        }
        return Ok(vec![ServerMsg::TerminalAck {
            terminal_id: to_wire(tid),
            status: status.clone(),
            review: new_review != 0,
            offline_allowed: status == STATUS_CONFIRMED,
        }]);
    }

    // ---------- 路径二：MachineGuid 不中，锚点吻合 = 同机待核实（重装） ----------
    // 候选：强匹配（SystemUUID / SN 相等）先查，再全表扫弱匹配（cpu/mac/disk ≥ 2）。
    let mut candidates: Vec<(i64, String, String, String, String, String, String)> = {
        let mut stmt = db.prepare(
            "SELECT id, machine_guid, system_uuid, terminal_sn, cpu, mac_set, disk_serial_set \
             FROM terminals WHERE status<>'builtin' AND (\
             (length(system_uuid)=16 AND system_uuid=?1) OR (terminal_sn<>'' AND terminal_sn=?2))",
        )?;
        let rows: Vec<(i64, String, String, String, String, String, String)> = stmt
            .query_map(params![guid_text_to_blob(&fp.system_uuid), fp.terminal_sn], |r| {
                let guid: rusqlite::types::Value = r.get(1)?;
                let uuid: rusqlite::types::Value = r.get(2)?;
                let cpu: rusqlite::types::Value = r.get(4)?;
                Ok((
                    r.get::<_, i64>(0)?,
                    guid_hex_from_value(&guid),
                    guid_hex_from_value(&uuid),
                    r.get::<_, String>(3)?,
                    cpu_hex_from_value(&cpu),
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    if candidates.is_empty() {
        let mut stmt = db.prepare(
            "SELECT id, machine_guid, system_uuid, terminal_sn, cpu, mac_set, disk_serial_set \
             FROM terminals WHERE status<>'builtin'",
        )?;
        let rows: Vec<(i64, String, String, String, String, String, String)> = stmt
            .query_map([], |r| {
                let guid: rusqlite::types::Value = r.get(1)?;
                let uuid: rusqlite::types::Value = r.get(2)?;
                let cpu: rusqlite::types::Value = r.get(4)?;
                Ok((
                    r.get::<_, i64>(0)?,
                    guid_hex_from_value(&guid),
                    guid_hex_from_value(&uuid),
                    r.get::<_, String>(3)?,
                    cpu_hex_from_value(&cpu),
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        candidates = rows
            .into_iter()
            .filter(|(_, _, _, _, c, m, d)| {
                let stored =
                    Anchors::new("", "", "", c, m, d);
                let fp_only = Anchors::new(
                    "",
                    "",
                    "",
                    &fp.cpu,
                    &fp.mac_set,
                    &fp.disk_serial_set,
                );
                anchors_likely_same(&stored, &fp_only)
            })
            .collect();
    }

    if let Some((tid, old_guid, old_uuid, old_sn, old_cpu, old_macs, old_disks)) =
        candidates.into_iter().next()
    {
        // 同机重装：MachineGuid 已变，锚点吻合 → 沿用记录、更新 MachineGuid、置待核实
        let stored = Anchors::new(&old_guid, &old_uuid, &old_sn, &old_cpu, &old_macs, &old_disks);
        let mut changes = anchor_changes(&stored, &fp);
        changes.push("machine_guid");
        let status: String = db
            .query_row("SELECT status FROM terminals WHERE id=?1", params![tid], |r| r.get(0))?;
        let old_audit: String = db
            .query_row("SELECT audit FROM terminals WHERE id=?1", params![tid], |r| r.get(0))?;
        let audit_event = serde_json::json!({
            "type": "reinstall_pending_review", "at": now_str, "changes": changes,
            "old": { "machine_guid": old_guid, "system_uuid": old_uuid, "terminal_sn": old_sn,
                     "cpu": old_cpu, "mac_set": old_macs, "disk_serial_set": old_disks },
            "new": { "machine_guid": fp.machine_guid, "system_uuid": fp.system_uuid,
                     "terminal_sn": fp.terminal_sn, "cpu": fp.cpu, "mac_set": fp.mac_set,
                     "disk_serial_set": fp.disk_serial_set }
        });
        db.execute(
            "UPDATE terminals SET machine_guid=?1, system_uuid=?2, terminal_sn=?3, cpu=?4, \
             mac_set=?5, disk_serial_set=?6, cpu_model=?7, brand_model=?8, terminal_kind=?9, memory=?10, \
             gpu=?11, disk_capacity=?12, os_version=?13, os_install_time=?14, monitors=?15, \
             review=1, last_hello=?16, audit=?17 WHERE id=?18",
            params![
                guid_text_to_blob(&fp.machine_guid), guid_text_to_blob(&fp.system_uuid),
                fp.terminal_sn, cpu_hex_to_i64(&fp.cpu),
                fp.mac_set, fp.disk_serial_set, cpu_model.trim(),
                check.0, check.1, check.2, check.3, check.4, check.5,
                install_i64, check.7, at_i64, push_audit(&old_audit, &audit_event.to_string()), tid,
            ],
        )?;
        state.audit(
            "terminal_reinstall",
            peer_ip,
            &format!(
                "设备 {} MachineGuid 变更（{} → {}）但锚点吻合，标记待核实（权限不衰减）",
                tid, old_guid, fp.machine_guid
            ),
        );
        return Ok(vec![ServerMsg::TerminalAck {
            terminal_id: to_wire(tid),
            status: status.clone(),
            review: true,
            offline_allowed: status == STATUS_CONFIRMED,
        }]);
    }

    // ---------- 路径三：新设备 → 登记 pending ----------
    let tid_raw = to_raw_id(&state.new_id(a11::model::IdKind::Terminal))?;
    db.execute(
        "INSERT INTO terminals (id, machine_guid, system_uuid, terminal_sn, cpu, mac_set, \
         disk_serial_set, cpu_model, brand_model, terminal_kind, memory, gpu, disk_capacity, os_version, \
         os_install_time, monitors, status, review, first_seen, last_hello, audit) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,'pending',0,?17,?17,?18)",
        params![
            tid_raw, guid_text_to_blob(&fp.machine_guid), guid_text_to_blob(&fp.system_uuid),
            fp.terminal_sn, cpu_hex_to_i64(&fp.cpu),
            fp.mac_set, fp.disk_serial_set, cpu_model.trim(),
            check.0, check.1, check.2, check.3, check.4, check.5, install_i64,
            check.7, at_i64,
            serde_json::json!([{ "type": "new_terminal", "at": now_str }]).to_string(),
        ],
    )?;
    state.audit(
        "terminal_new",
        peer_ip,
        &format!("新设备登记：MachineGuid {}（pending，兜底权限）", fp.machine_guid),
    );
    Ok(vec![ServerMsg::TerminalAck {
        terminal_id: to_wire(tid_raw),
        status: a11::terminal::STATUS_PENDING.to_string(),
        review: false,
        offline_allowed: false,
    }])
}

/// 线上 id 十进制串 → i64（设备 id 全为领域 Id，kind=Terminal）。
fn to_raw_id(wire: &str) -> Result<i64> {
    wire.parse::<i64>()
        .map_err(|_| anyhow!("非法设备 id：{wire}"))
}
