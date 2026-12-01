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
    anchor_changes, anchors_likely_same, offline_allowed, state_mark_soft_id_changed,
    state_with_abnormal, Anchors, STATUS_BUILTIN, STATUS_CONFIRMED, STATUS_PENDING,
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
        monitors: _monitors,
    } = msg
    else {
        return Err(anyhow!("terminal_hello 收到非设备指纹消息"));
    };

    // 原始 MAC 串保留无线前缀（用于 net_type 判定与排序），指纹规范化会剥离前缀。
    let mac_csv = macs.join(",");
    // 规范化指纹
    let fp = Anchors::new(
        machine_guid,
        system_uuid,
        terminal_sn,
        cpu,
        &mac_csv,
        &disk_serials.join(","),
    );
    // 核对字段：显示器（monitors）已拆独立表、需人工资产编号，采集上报的型号只作参考不入库。
    let check = (
        brand_model.trim(),
        terminal_kind.trim(),
        memory.trim(),
        gpu.trim(),
        disk_capacity.trim(),
        os_version.trim(),
    );
    let now_str = now();                    // 审计 JSON 仍用可读时间
    let at_i64 = datetime_i64();            // 表内时间列存内部 i64
    let install_i64 = datetime_i64_from_text(os_install_time.trim());

    // 兜底：MachineGuid 缺失（nil/空/无法解析）→ 兜底设备 Terminal:0，无真实 id → 拦截离线。
    if fp.machine_guid.is_empty() {
        state.audit("terminal_hello", peer_ip, "MachineGuid 缺失，回落兜底设备 Terminal:0");
        return Ok(vec![ServerMsg::TerminalAck {
            terminal_id: to_wire(TERMINAL_FALLBACK_ID),
            status: STATUS_BUILTIN.to_string(),
            review: false,
            offline_allowed: offline_allowed(a11::terminal::STATE_NO_TERMINAL),
        }]);
    }

    let db = state.db.lock().unwrap();

    // ---------- 路径一：MachineGuid 命中 ----------
    let hit: Option<(i64, String, String, String, i64, i64, String)> = db
        .query_row(
            "SELECT id, system_uuid, terminal_sn, cpu, os_install_time, state, audit \
             FROM terminals WHERE machine_guid=?1",
            params![guid_text_to_blob(&fp.machine_guid)],
            |r| {
                let uuid: rusqlite::types::Value = r.get(1)?;
                let cpu: rusqlite::types::Value = r.get(3)?;
                Ok((
                    r.get(0)?, guid_hex_from_value(&uuid), r.get(2)?, cpu_hex_from_value(&cpu),
                    r.get::<_, i64>(4)?, r.get::<_, i64>(5)?, r.get(6)?,
                ))
            },
        )
        .ok();

    if let Some((tid, old_uuid, old_sn, old_cpu, old_install, state_bits, old_audit)) = hit {
        let old_macs = a11::db::load_terminal_macs(&db, tid)?;
        let old_disks = a11::db::load_terminal_disks(&db, tid)?;
        let stored = Anchors::new("", &old_uuid, &old_sn, &old_cpu, &old_macs, &old_disks);
        let changes = anchor_changes(&stored, &fp);
        // 锚点变化 → bit0 核实异常；os_install_time 变化 → bit1 软件ID变化存疑（仅报警）。
        let mut new_state = state_with_abnormal(state_bits, !changes.is_empty());
        if old_install != 0 && old_install != install_i64 {
            new_state = state_mark_soft_id_changed(new_state);
        }
        let audit_event = if changes.is_empty() {
            serde_json::json!({ "type": "hello", "at": now_str, "state": new_state })
        } else {
            serde_json::json!({
                "type": "anchor_change", "at": now_str, "changes": changes,
                "old": { "system_uuid": old_uuid, "terminal_sn": old_sn, "cpu": old_cpu,
                         "mac_set": old_macs, "disk_serial_set": old_disks },
                "new": { "system_uuid": fp.system_uuid, "terminal_sn": fp.terminal_sn, "cpu": fp.cpu,
                         "mac_set": fp.mac_set, "disk_serial_set": fp.disk_serial_set }
            })
        };
        // 锚点变化时同步覆盖独立指纹表；无变化则保留旧锚点（等 IT 实地核实）。
        if !changes.is_empty() {
            a11::db::replace_terminal_macs(&db, tid, &mac_csv, || {
                to_raw_id(&state.new_id(a11::model::IdKind::Mac)).unwrap_or(0)
            })?;
            a11::db::replace_terminal_disks(
                &db, tid, &fp.disk_serial_set, &disk_capacity,
                || to_raw_id(&state.new_id(a11::model::IdKind::Disk)).unwrap_or(0),
            )?;
        }
        db.execute(
            "UPDATE terminals SET cpu_model=?1, brand_model=?2, terminal_kind=?3, memory=?4, gpu=?5, \
             disk_capacity=?6, os_version=?7, os_install_time=?8, \
             state=?9, last_hello=?10, audit=?11 WHERE id=?12",
            params![
                cpu_model.trim(), check.0, check.1, check.2, check.3, check.4, check.5,
                install_i64, // os_install_time（?8）
                new_state, at_i64, push_audit(&old_audit, &audit_event.to_string()), tid,
            ],
        )?;
        if !changes.is_empty() {
            state.audit(
                "terminal_anchor_change",
                peer_ip,
                &format!("设备 {} 锚点变化 {:?}，已标记待核实（权限不变）", tid, changes),
            );
        }
        let abnormal = new_state & a11::terminal::STATE_ABNORMAL != 0;
        return Ok(vec![ServerMsg::TerminalAck {
            terminal_id: to_wire(tid),
            status: STATUS_CONFIRMED.to_string(),
            review: abnormal,
            offline_allowed: offline_allowed(new_state),
        }]);
    }

    // ---------- 路径二：MachineGuid 不中，锚点吻合 = 同机重装 ----------
    // 候选：强匹配（SystemUUID / SN 相等）先查，再全表扫弱匹配（cpu/mac/disk ≥ 2）。
    // mac/disk 已拆到独立表，这里先取主表锚点，再逐条 load 拼成 Anchors。
    let mut candidates: Vec<(i64, String, String, String, String)> = {
        let mut stmt = db.prepare(
            "SELECT id, machine_guid, system_uuid, terminal_sn, cpu \
             FROM terminals WHERE id<>?1 AND (\
             (length(system_uuid)=16 AND system_uuid=?2) OR (terminal_sn<>'' AND terminal_sn=?3))",
        )?;
        stmt.query_map(params![TERMINAL_FALLBACK_ID, guid_text_to_blob(&fp.system_uuid), fp.terminal_sn], |r| {
            let guid: rusqlite::types::Value = r.get(1)?;
            let uuid: rusqlite::types::Value = r.get(2)?;
            let cpu: rusqlite::types::Value = r.get(4)?;
            Ok((
                r.get::<_, i64>(0)?,
                guid_hex_from_value(&guid),
                guid_hex_from_value(&uuid),
                r.get::<_, String>(3)?,
                cpu_hex_from_value(&cpu),
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    if candidates.is_empty() {
        let mut stmt = db.prepare(
            "SELECT id, machine_guid, system_uuid, terminal_sn, cpu FROM terminals WHERE id<>?1",
        )?;
        let rows: Vec<(i64, String, String, String, String)> = stmt
            .query_map(params![TERMINAL_FALLBACK_ID], |r| {
                let guid: rusqlite::types::Value = r.get(1)?;
                let uuid: rusqlite::types::Value = r.get(2)?;
                let cpu: rusqlite::types::Value = r.get(4)?;
                Ok((
                    r.get::<_, i64>(0)?,
                    guid_hex_from_value(&guid),
                    guid_hex_from_value(&uuid),
                    r.get::<_, String>(3)?,
                    cpu_hex_from_value(&cpu),
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        candidates = rows
            .into_iter()
            .filter(|(tid, _, _, _, c)| {
                let macs = a11::db::load_terminal_macs(&db, *tid).unwrap_or_default();
                let disks = a11::db::load_terminal_disks(&db, *tid).unwrap_or_default();
                let stored = Anchors::new("", "", "", c, &macs, &disks);
                let fp_only = Anchors::new("", "", "", &fp.cpu, &fp.mac_set, &fp.disk_serial_set);
                anchors_likely_same(&stored, &fp_only)
            })
            .collect();
    }

    if let Some((tid, old_guid, old_uuid, old_sn, old_cpu)) = candidates.into_iter().next() {
        // 同机重装：MachineGuid 已变，锚点吻合 → 沿用记录、更新 MachineGuid、置待核实。
        let old_macs = a11::db::load_terminal_macs(&db, tid)?;
        let old_disks = a11::db::load_terminal_disks(&db, tid)?;
        let stored = Anchors::new(&old_guid, &old_uuid, &old_sn, &old_cpu, &old_macs, &old_disks);
        let mut changes = anchor_changes(&stored, &fp);
        changes.push("machine_guid");
        let (state_bits, old_install, old_audit): (i64, i64, String) = db.query_row(
            "SELECT state, os_install_time, audit FROM terminals WHERE id=?1",
            params![tid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut new_state = state_with_abnormal(state_bits, true);
        if old_install != 0 && old_install != install_i64 {
            new_state = state_mark_soft_id_changed(new_state);
        }
        let audit_event = serde_json::json!({
            "type": "reinstall_pending_review", "at": now_str, "changes": changes,
            "old": { "machine_guid": old_guid, "system_uuid": old_uuid, "terminal_sn": old_sn,
                     "cpu": old_cpu, "mac_set": old_macs, "disk_serial_set": old_disks },
            "new": { "machine_guid": fp.machine_guid, "system_uuid": fp.system_uuid,
                     "terminal_sn": fp.terminal_sn, "cpu": fp.cpu, "mac_set": fp.mac_set,
                     "disk_serial_set": fp.disk_serial_set }
        });
        // 重装更新全部锚点：独立表覆盖写。
        a11::db::replace_terminal_macs(&db, tid, &mac_csv, || {
            to_raw_id(&state.new_id(a11::model::IdKind::Mac)).unwrap_or(0)
        })?;
        a11::db::replace_terminal_disks(
            &db, tid, &fp.disk_serial_set, &disk_capacity,
            || to_raw_id(&state.new_id(a11::model::IdKind::Disk)).unwrap_or(0),
        )?;
        db.execute(
            "UPDATE terminals SET machine_guid=?1, system_uuid=?2, terminal_sn=?3, cpu=?4, \
             cpu_model=?5, brand_model=?6, terminal_kind=?7, memory=?8, \
             gpu=?9, disk_capacity=?10, os_version=?11, os_install_time=?12, \
             state=?13, last_hello=?14, audit=?15 WHERE id=?16",
            params![
                guid_text_to_blob(&fp.machine_guid), guid_text_to_blob(&fp.system_uuid),
                fp.terminal_sn, cpu_hex_to_i64(&fp.cpu), cpu_model.trim(),
                check.0, check.1, check.2, check.3, check.4, check.5,
                install_i64, // os_install_time（?12）
                new_state, at_i64, push_audit(&old_audit, &audit_event.to_string()), tid,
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
        let abnormal = new_state & a11::terminal::STATE_ABNORMAL != 0;
        return Ok(vec![ServerMsg::TerminalAck {
            terminal_id: to_wire(tid),
            status: STATUS_CONFIRMED.to_string(),
            review: abnormal,
            offline_allowed: offline_allowed(new_state),
        }]);
    }

    // ---------- 路径三：新设备 → 分配 id 登记（id 即信任根，可离线） ----------
    let tid_raw = to_raw_id(&state.new_id(a11::model::IdKind::Terminal))?;
    db.execute(
        "INSERT INTO terminals (id, machine_guid, system_uuid, terminal_sn, cpu, cpu_model, \
         brand_model, terminal_kind, memory, gpu, disk_capacity, os_version, os_install_time, \
         state, edit_mask, last_hello, audit) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,0,?15,?16)",
        params![
            tid_raw, guid_text_to_blob(&fp.machine_guid), guid_text_to_blob(&fp.system_uuid),
            fp.terminal_sn, cpu_hex_to_i64(&fp.cpu), cpu_model.trim(),
            check.0, check.1, check.2, check.3, check.4, check.5, install_i64,
            0i64, at_i64,
            serde_json::json!([{ "type": "new_terminal", "at": now_str }]).to_string(),
        ],
    )?;
    a11::db::replace_terminal_macs(&db, tid_raw, &mac_csv, || {
        to_raw_id(&state.new_id(a11::model::IdKind::Mac)).unwrap_or(0)
    })?;
    a11::db::replace_terminal_disks(
        &db, tid_raw, &fp.disk_serial_set, &disk_capacity,
        || to_raw_id(&state.new_id(a11::model::IdKind::Disk)).unwrap_or(0),
    )?;
    state.audit(
        "terminal_new",
        peer_ip,
        &format!("新设备登记：MachineGuid {}（已配发 id，可离线）", fp.machine_guid),
    );
    Ok(vec![ServerMsg::TerminalAck {
        terminal_id: to_wire(tid_raw),
        status: STATUS_PENDING.to_string(),
        review: false,
        offline_allowed: offline_allowed(0),
    }])
}

/// 线上 id 十进制串 → i64（设备 id 全为领域 Id，kind=Terminal）。
fn to_raw_id(wire: &str) -> Result<i64> {
    wire.parse::<i64>()
        .map_err(|_| anyhow!("非法设备 id：{wire}"))
}
