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
//!
//! **瘦身库适配（2026-12-06）**：身份库 terminals 只留 11 列（4 锚点 + 归属 +
//! 状态审计）；14 个资产参数列（cpu_model/brand_model/memory/gpu/os_version/
//! os_install_time 等）已外迁到 `res.it_assets`，由 asset 工具发流程 → IT 拥有者
//! 三方合并 → `push_it_block` 投影写入（见定稿 4.3/7.2）。本模块只做**设备认定**，
//! 不再把资产字段写回主表——否则瘦身库会因缺列报错。`os_install_time` 的 bit1
//! 软件ID变化判定改为从 `res.it_assets` 可选读取（无记录视为未登记，不误报）。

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

/// 从资源库读终端已登记的 os_install_time（瘦身库主表已无此列）。
/// 未建表 / 未投影 / 无记录均返回 0 —— 视为"尚未登记"，不做软件ID变化误报。
fn stored_install_time(db: &rusqlite::Connection, tid: i64) -> i64 {
    db.query_row(
        "SELECT os_install_time FROM res.it_assets WHERE terminal_id=?1",
        params![tid],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
}

/// 处理 `TerminalHello`：认定或登记设备，返回 `TerminalAck`。
///
/// 包装层：先在身份副本上跑认定状态机，再把命中的设备锚点同步回 IT 源库
/// （用户 12/06 定调：IT 库是设备/资产的源，身份库只是提取后的副本）。
pub(crate) fn terminal_hello(
    state: &AppState,
    msg: &ClientMsg,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    let out = terminal_hello_inner(state, msg, peer_ip)?;
    sync_hello_to_it_source(state, msg, &out)?;
    Ok(out)
}

/// 把握手命中的设备锚点 upsert 到 IT 源库 `res.terminals`（完整 25 列中的锚点部分）。
/// 资产参数（cpu_model/brand_model 等）不在此写——它们走 asset 流程 → IT 合并 → 块投影。
///
/// **只同步已入库的设备**（用户 2026-12-06 定调）：待确认设备只在身份库暂存，
/// IT 确认后才由 `api_flow::resolve_flow` 调用 [`publish_terminal_to_it_source`] 落源库。
fn sync_hello_to_it_source(
    state: &AppState,
    msg: &ClientMsg,
    out: &[ServerMsg],
) -> Result<()> {
    let ClientMsg::TerminalHello {
        machine_guid, system_uuid, cpu, ..
    } = msg else { return Ok(()) };
    let mut ids: Vec<i64> = Vec::new();
    for m in out {
        if let ServerMsg::TerminalAck { terminal_id, status, .. } = m {
            if status == STATUS_CONFIRMED {
                if let Ok(raw) = terminal_id.parse::<i64>() {
                    ids.push(raw);
                }
            }
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    let guid = guid_text_to_blob(machine_guid);
    let uuid = guid_text_to_blob(system_uuid);
    let cpu_i = cpu_hex_to_i64(cpu);
    let db = state.db.lock().unwrap();
    for id in ids {
        publish_terminal_to_it_source(&db, id, &guid, &uuid, cpu_i)?;
    }
    Ok(())
}

/// 把一台**已入库**设备的锚点写进 IT 源库（id 与身份库行一一对应）。
/// 确认入库时（`api_flow::resolve_flow`）与握手续报时共用，保证两处同构。
pub(crate) fn publish_terminal_to_it_source(
    db: &rusqlite::Connection,
    id: i64,
    guid: &[u8],
    uuid: &[u8],
    cpu_i: i64,
) -> Result<()> {
    db.execute(
        "INSERT INTO res.terminals (id,machine_guid,system_uuid,cpu) \
         VALUES (?1,?2,?3,?4) \
         ON CONFLICT(id) DO UPDATE SET machine_guid=excluded.machine_guid, \
         system_uuid=excluded.system_uuid, cpu=excluded.cpu",
        params![id, guid, uuid, cpu_i],
    )?;
    // macs/disks 从身份副本同步到 IT 源库（id 与行一一对应，保持同构）。
    db.execute(
        "DELETE FROM res.terminal_macs WHERE terminal_id=?1",
        params![id],
    )?;
    db.execute(
        "INSERT INTO res.terminal_macs (id,terminal_id,mac,net_type) \
         SELECT id,terminal_id,mac,net_type FROM main.terminal_macs WHERE terminal_id=?1",
        params![id],
    )?;
    db.execute(
        "DELETE FROM res.terminal_disks WHERE terminal_id=?1",
        params![id],
    )?;
    db.execute(
        "INSERT INTO res.terminal_disks (id,terminal_id,serial,capacity,disk_type) \
         SELECT id,terminal_id,serial,capacity,disk_type FROM main.terminal_disks \
         WHERE terminal_id=?1",
        params![id],
    )?;
    Ok(())
}

fn terminal_hello_inner(
    state: &AppState,
    msg: &ClientMsg,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    let ClientMsg::TerminalHello {
        machine_guid,
        system_uuid,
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
        cpu,
        &mac_csv,
        &disk_serials.join(","),
    );
    // 核对字段：显示器（monitors）已拆独立表、需人工资产编号，采集上报的型号只作参考不入库。
    // 终端形态是 SMBIOS 数字；硬盘容量只写入 terminal_disks，主表不再存 disk_capacity。
    let check = (
        brand_model.trim(),
        memory.trim(),
        gpu.trim(),
        os_version.trim(),
    );
    let now_str = now();                    // 审计 JSON 仍用可读时间
    let at_i64 = datetime_i64();            // 表内时间列存内部 i64
    let install_i64 = datetime_i64_from_text(os_install_time.trim());
    // 资产采集字段不入库（外迁到 res.it_assets，走流程投影），但写入 hello 审计留痕，
    // 供 IT 核实时与流程块对照。
    let reported = serde_json::json!({
        "cpu_model": cpu_model.trim(),
        "brand_model": check.0,
        "terminal_kind": *terminal_kind,
        "memory": check.1,
        "gpu": check.2,
        "os_version": check.3,
        "os_install_time": os_install_time.trim(),
    });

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
    // 只取主表锚点/状态/审计列；os_install_time 已外迁，另从资源库读。
    let hit: Option<(i64, String, String, i64, String)> = db
        .query_row(
            "SELECT id, system_uuid, cpu, state, audit \
             FROM terminals WHERE machine_guid=?1",
            params![guid_text_to_blob(&fp.machine_guid)],
            |r| {
                let uuid: rusqlite::types::Value = r.get(1)?;
                let cpu: rusqlite::types::Value = r.get(2)?;
                Ok((
                    r.get(0)?, guid_hex_from_value(&uuid), cpu_hex_from_value(&cpu),
                    r.get::<_, i64>(3)?, r.get(4)?,
                ))
            },
        )
        .ok();

    if let Some((tid, old_uuid, old_cpu, state_bits, old_audit)) = hit {
        let old_install = stored_install_time(&db, tid);
        let old_macs = a11::db::load_terminal_macs(&db, tid)?;
        let old_disks = a11::db::load_terminal_disks(&db, tid)?;
        let stored = Anchors::new("", &old_uuid, &old_cpu, &old_macs, &old_disks);
        let changes = anchor_changes(&stored, &fp);
        // 锚点变化 → bit0 核实异常；os_install_time 变化 → bit1 软件ID变化存疑（仅报警）。
        let mut new_state = state_with_abnormal(state_bits, !changes.is_empty());
        if old_install != 0 && old_install != install_i64 {
            new_state = state_mark_soft_id_changed(new_state);
        }
        let audit_event = if changes.is_empty() {
            serde_json::json!({
                "type": "hello", "at": now_str, "state": new_state, "reported": reported
            })
        } else {
            serde_json::json!({
                "type": "anchor_change", "at": now_str, "changes": changes,
                "reported": reported,
                "old": { "system_uuid": old_uuid, "cpu": old_cpu,
                         "mac_set": old_macs, "disk_serial_set": old_disks },
                "new": { "system_uuid": fp.system_uuid, "cpu": fp.cpu,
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
        // 瘦身库只写主表 11 列中的可变部分：state / last_hello / audit。
        // 资产字段（cpu_model 等）由 IT 合并后的流程块投影到 res.it_assets，不在此写。
        db.execute(
            "UPDATE terminals SET state=?1, last_hello=?2, audit=?3 WHERE id=?4",
            params![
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
    // 候选：SystemUUID 强匹配先查，再全表扫弱匹配（cpu/mac/disk ≥ 2）。
    // mac/disk 已拆到独立表，这里先取主表锚点，再逐条 load 拼成 Anchors。
    let mut candidates: Vec<(i64, String, String, String)> = {
        let mut stmt = db.prepare(
            "SELECT id, machine_guid, system_uuid, cpu \
             FROM terminals WHERE id<>?1 AND length(system_uuid)=16 AND system_uuid=?2",
        )?;
        stmt.query_map(params![TERMINAL_FALLBACK_ID, guid_text_to_blob(&fp.system_uuid)], |r| {
            let guid: rusqlite::types::Value = r.get(1)?;
            let uuid: rusqlite::types::Value = r.get(2)?;
            let cpu: rusqlite::types::Value = r.get(3)?;
            Ok((
                r.get::<_, i64>(0)?,
                guid_hex_from_value(&guid),
                guid_hex_from_value(&uuid),
                cpu_hex_from_value(&cpu),
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    if candidates.is_empty() {
        let mut stmt = db.prepare(
            "SELECT id, machine_guid, system_uuid, cpu FROM terminals WHERE id<>?1",
        )?;
        let rows: Vec<(i64, String, String, String)> = stmt
            .query_map(params![TERMINAL_FALLBACK_ID], |r| {
                let guid: rusqlite::types::Value = r.get(1)?;
                let uuid: rusqlite::types::Value = r.get(2)?;
                let cpu: rusqlite::types::Value = r.get(3)?;
                Ok((
                    r.get::<_, i64>(0)?,
                    guid_hex_from_value(&guid),
                    guid_hex_from_value(&uuid),
                    cpu_hex_from_value(&cpu),
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        candidates = rows
            .into_iter()
            .filter(|(tid, _, _, c)| {
                let macs = a11::db::load_terminal_macs(&db, *tid).unwrap_or_default();
                let disks = a11::db::load_terminal_disks(&db, *tid).unwrap_or_default();
                let stored = Anchors::new("", "", c, &macs, &disks);
                let fp_only = Anchors::new("", "", &fp.cpu, &fp.mac_set, &fp.disk_serial_set);
                anchors_likely_same(&stored, &fp_only)
            })
            .collect();
    }

    if let Some((tid, old_guid, old_uuid, old_cpu)) = candidates.into_iter().next() {
        // 同机重装：MachineGuid 已变，锚点吻合 → 沿用记录、更新 MachineGuid、置待核实。
        let old_macs = a11::db::load_terminal_macs(&db, tid)?;
        let old_disks = a11::db::load_terminal_disks(&db, tid)?;
        let stored = Anchors::new(&old_guid, &old_uuid, &old_cpu, &old_macs, &old_disks);
        let mut changes = anchor_changes(&stored, &fp);
        changes.push("machine_guid");
        let (state_bits, old_audit): (i64, String) = db.query_row(
            "SELECT state, audit FROM terminals WHERE id=?1",
            params![tid], |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let old_install = stored_install_time(&db, tid);
        let mut new_state = state_with_abnormal(state_bits, true);
        if old_install != 0 && old_install != install_i64 {
            new_state = state_mark_soft_id_changed(new_state);
        }
        let audit_event = serde_json::json!({
            "type": "reinstall_pending_review", "at": now_str, "changes": changes,
            "reported": reported,
            "old": { "machine_guid": old_guid, "system_uuid": old_uuid,
                     "cpu": old_cpu, "mac_set": old_macs, "disk_serial_set": old_disks },
            "new": { "machine_guid": fp.machine_guid, "system_uuid": fp.system_uuid,
                     "cpu": fp.cpu, "mac_set": fp.mac_set,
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
        // 重装同样只更新主表锚点/状态/审计 7 列；资产字段走流程投影。
        db.execute(
            "UPDATE terminals SET machine_guid=?1, system_uuid=?2, cpu=?3, \
             state=?4, last_hello=?5, audit=?6 WHERE id=?7",
            params![
                guid_text_to_blob(&fp.machine_guid), guid_text_to_blob(&fp.system_uuid),
                cpu_hex_to_i64(&fp.cpu),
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

    // ---------- 路径三：新设备 → 只进「待确认」暂存，不进设备台账 ----------
    // 用户 2026-12-06 定调：**IT 不确认，设备不能入库**；确认前女娲始终网页版。
    // id 预分配（便于流程/前端引用），但 terminals / res.terminals 一行都不写。
    let tid_new = to_raw_id(&state.new_id(a11::model::IdKind::Terminal))?;
    // 同 machine_guid 已有暂存行 → 复用 id（避免每次握手换 id，也保住 IT 已看到的单子）。
    let existing: Option<(i64, i64, String)> = db
        .query_row(
            "SELECT id, state, audit FROM terminal_requests WHERE machine_guid=?1",
            params![guid_text_to_blob(&fp.machine_guid)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let tid = match existing {
        Some((id, prev_state, old_audit)) => {
            let note = match prev_state {
                1 => "resubmit_after_approved",
                2 => "resubmit_after_rejected",
                _ => "hello_pending",
            };
            let ev = serde_json::json!({
                "type": note, "at": now_str, "reported": reported
            });
            db.execute(
                "UPDATE terminal_requests SET system_uuid=?1, cpu=?2, macs=?3, disks=?4, \
                 disk_capacity=?5, brand_model=?6, terminal_kind=?7, memory=?8, gpu=?9, \
                 os_version=?10, os_install_time=?11, state=0, last_seen=?12, audit=?13 \
                 WHERE id=?14",
                params![
                    guid_text_to_blob(&fp.system_uuid),
                    cpu_hex_to_i64(&fp.cpu),
                    fp.mac_set,
                    fp.disk_serial_set,
                    disk_capacity,
                    check.0,
                    terminal_kind,
                    check.1,
                    check.2,
                    check.3,
                    install_i64,
                    at_i64,
                    push_audit(&old_audit, &ev.to_string()),
                    id,
                ],
            )?;
            id
        }
        None => {
            let ev = serde_json::json!({
                "type": "new_request", "at": now_str, "reported": reported
            });
            db.execute(
                "INSERT INTO terminal_requests \
                 (id,machine_guid,system_uuid,cpu,macs,disks,disk_capacity,brand_model,\
                  terminal_kind,memory,gpu,os_version,os_install_time,submitter,owner_id,state,\
                  created_at,last_seen,audit) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,0,0,0,?14,?14,?15)",
                params![
                    tid_new,
                    guid_text_to_blob(&fp.machine_guid),
                    guid_text_to_blob(&fp.system_uuid),
                    cpu_hex_to_i64(&fp.cpu),
                    fp.mac_set,
                    fp.disk_serial_set,
                    disk_capacity,
                    check.0,
                    terminal_kind,
                    check.1,
                    check.2,
                    check.3,
                    install_i64,
                    at_i64,
                    serde_json::json!([ev]).to_string(),
                ],
            )?;
            tid_new
        }
    };
    // 锚点表（macs / disks）随暂存一起落，确认入库时无需再迁移。
    a11::db::replace_terminal_macs(&db, tid, &mac_csv, || {
        to_raw_id(&state.new_id(a11::model::IdKind::Mac)).unwrap_or(0)
    })?;
    a11::db::replace_terminal_disks(
        &db, tid, &fp.disk_serial_set, &disk_capacity,
        || to_raw_id(&state.new_id(a11::model::IdKind::Disk)).unwrap_or(0),
    )?;
    state.audit(
        "terminal_request",
        peer_ip,
        &format!(
            "新设备待确认：MachineGuid {}（id={}，未入库，确认前不可离线）",
            fp.machine_guid,
            to_wire(tid)
        ),
    );
    Ok(vec![ServerMsg::TerminalAck {
        terminal_id: to_wire(tid),
        status: STATUS_PENDING.to_string(),
        review: false,
        // 未确认 → 不允许离线（女娲只能走网页版）。
        offline_allowed: false,
    }])
}

/// 线上 id 十进制串 → i64（设备 id 全为领域 Id，kind=Terminal）。
fn to_raw_id(wire: &str) -> Result<i64> {
    wire.parse::<i64>()
        .map_err(|_| anyhow!("非法设备 id：{wire}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use a11::model::{BeijingTimeId, ClientMsg};
    use std::time::Duration;

    /// 用瘦身 schema 建真库 + AppState（不落审计文件）。
    fn slim_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_hello_slim_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_identity.db");
        let mut ids = BeijingTimeId::new(0);
        let conn = a11::db::create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();
        let cfg = crate::config::SecurityConfig {
            tls: false,
            tls_cert: String::new(),
            tls_key: String::new(),
            public_https: false,
            allowed_origins: Vec::new(),
            session_ttl: Duration::from_secs(3600),
            login_max_fail: 5,
            pangu_login_max_fail: 3,
            ip_login_max_fail: 20,
            login_lock: Duration::from_secs(60),
            audit_log: String::new(),
        };
        (AppState::new(conn, ids, cfg, None), dir)
    }

    fn hello_msg(guid: &str, uuid: &str, cpu: &str) -> ClientMsg {
        ClientMsg::TerminalHello {
            machine_guid: guid.to_string(),
            system_uuid: uuid.to_string(),
            cpu: cpu.to_string(),
            cpu_model: "i7-12700".to_string(),
            macs: vec!["AA-BB-CC-DD-EE-FF".to_string()],
            disk_serials: vec!["DISK001".to_string()],
            brand_model: "Dell OptiPlex".to_string(),
            terminal_kind: 3,
            memory: "16GB".to_string(),
            gpu: "Intel UHD".to_string(),
            disk_capacity: "512GB".to_string(),
            os_version: "Windows 11".to_string(),
            os_install_time: "2026-01-02 03:04:05".to_string(),
            monitors: String::new(),
        }
    }

    /// 握手三态：新设备**只暂存不入库**（IT 未确认），确认后才进台账并可离线。
    #[test]
    fn hello_pends_then_admits_after_confirmation() {
        let guid = "11111111-2222-3333-4444-555555555555";
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let cpu = "BFEBFBFF000A0655";
        let (state, dir) = slim_state("three_paths");

        // ① 新设备：进 terminal_requests，不进 terminals；pending 且不许离线。
        let r = terminal_hello(&state, &hello_msg(guid, uuid, cpu), "127.0.0.1").unwrap();
        let (tid, status, offline) = match &r[0] {
            ServerMsg::TerminalAck { terminal_id, status, offline_allowed, .. } => {
                (terminal_id.clone(), status.clone(), *offline_allowed)
            }
            _ => panic!("期望 TerminalAck"),
        };
        assert_eq!(status, STATUS_PENDING);
        assert!(!offline, "未确认设备不得离线（女娲只能走网页版）");
        {
            let db = state.db.lock().unwrap();
            let n: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM terminals WHERE machine_guid=?1",
                    params![guid_text_to_blob(guid)],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "IT 未确认，设备不能入台账");
            let audit: String = db
                .query_row(
                    "SELECT audit FROM terminal_requests WHERE machine_guid=?1",
                    params![guid_text_to_blob(guid)],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(audit.contains("new_request"), "暂存审计应写入：{audit}");
            assert!(audit.contains("cpu_model"), "采集字段应在审计留痕：{audit}");
            // 瘦身库不应有外迁资产列
            assert!(db
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('terminals') WHERE name='cpu_model'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap()
                == 0);
        }

        // ② 同 GUID 再来：复用同一条暂存，不重复分配 id，仍是 pending。
        let r = terminal_hello(&state, &hello_msg(guid, uuid, cpu), "127.0.0.1").unwrap();
        match &r[0] {
            ServerMsg::TerminalAck { terminal_id, status, .. } => {
                assert_eq!(terminal_id, &tid);
                assert_eq!(status, STATUS_PENDING);
            }
            _ => panic!("期望 TerminalAck"),
        }
        {
            let db = state.db.lock().unwrap();
            let audit: String = db
                .query_row(
                    "SELECT audit FROM terminal_requests WHERE machine_guid=?1",
                    params![guid_text_to_blob(guid)],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(audit.contains("hello_pending"), "再次握手应留痕：{audit}");
        }

        // ③ 模拟 IT 确认入库（resolve_flow 做的事）：写 terminals 行 + 暂存置 1。
        {
            let db = state.db.lock().unwrap();
            db.execute(
                "INSERT INTO terminals (id,machine_guid,system_uuid,cpu,department,owner,\
                 owner_suffix,state,edit_mask,last_hello,audit) \
                 VALUES (?1,?2,?3,?4,0,0,'',0,0,0,'[]')",
                params![
                    tid.parse::<i64>().unwrap(),
                    guid_text_to_blob(guid),
                    guid_text_to_blob(uuid),
                    cpu_hex_to_i64(cpu),
                ],
            )
            .unwrap();
            db.execute(
                "UPDATE terminal_requests SET state=1 WHERE machine_guid=?1",
                params![guid_text_to_blob(guid)],
            )
            .unwrap();
        }
        // ④ 入库后同一 GUID：confirmed，可离线。
        let r = terminal_hello(&state, &hello_msg(guid, uuid, cpu), "127.0.0.1").unwrap();
        match &r[0] {
            ServerMsg::TerminalAck { terminal_id, status, offline_allowed, .. } => {
                assert_eq!(terminal_id, &tid);
                assert_eq!(status, STATUS_CONFIRMED);
                assert!(offline_allowed, "确认入库后应允许离线");
            }
            _ => panic!("期望 TerminalAck"),
        }

        // ⑤ 重装：MachineGuid 变了但锚点吻合 → 沿用原 id，标待核实（权限不衰减）。
        let guid2 = "99999999-8888-7777-6666-555555555555";
        let r = terminal_hello(&state, &hello_msg(guid2, uuid, cpu), "127.0.0.1").unwrap();
        match &r[0] {
            ServerMsg::TerminalAck { terminal_id, status, review, .. } => {
                assert_eq!(terminal_id, &tid);
                assert_eq!(status, STATUS_CONFIRMED);
                assert!(*review, "重装应标待核实");
            }
            _ => panic!("期望 TerminalAck"),
        }
        {
            let db = state.db.lock().unwrap();
            let (n, audit): (i64, String) = db
                .query_row(
                    "SELECT COUNT(*), audit FROM terminals WHERE id=?1",
                    params![tid.parse::<i64>().unwrap()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(n, 1);
            assert!(audit.contains("reinstall_pending_review"), "重装审计应写入：{audit}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
