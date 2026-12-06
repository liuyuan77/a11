//! 发终端确认流程（女娲补充通道）：hello → login(1号) → submit_flow → logout。
//!
//! 定位（2026-12-06 用户定调）：**资产工具是女娲的补充**——网络可达时把本机
//! 采集数据以"终端确认流程"发给 IT 汇总；服务器只缓存转发不合并，
//! IT 资源拥有者上线后拉取并在其设备做 Git 式三方合并写回资源。
//! 网络不可达时退回 Excel/JSON 导出（人工通道，原有能力不动）。
//!
//! 登录语义（2026-12-06 修正）：1 号是资产工具**专用匿名用户账号**（初始密码 1，
//! 预填在 GUI 主窗口），**不是资源 owner、没有写权**——只发流程。
//! asset / nvwa 服务端接口相同，只是 GUI 不同。
//!
//! 后台四步（前端一个"确定"按钮）：
//! ① `terminal_hello`（免登录，设备线①，同时判断服务器可达）→ 回执带本机终端 id；
//! ② `login`（1/1，cookie 会话，reqwest cookie_store 自动保持）；
//! ③ `submit_flow`（采集块原文，服务器只缓存）；
//! ④ `logout`（发完即退，GUI 停在流程视图提示成功，人工点退出按钮）。

use anyhow::{anyhow, Context, Result};
use a11::model::{block_id_to_wire, payload_to_wire, BeijingTimeId, WireBlock, WireChange};
use a11_terminal::LocalTerminal;

/// 上传参数（GUI 表单 / CLI 参数）。
#[derive(Debug, Clone)]
pub struct UploadParams {
    /// 服务端根地址，如 `https://192.168.1.10:42024`（自签证书自动接受）。
    pub server: String,
    /// 登录工号（十进制串，默认 "1" = 资产工具匿名用户）。
    pub login_id: String,
    /// 登录密码（默认 "1"）。
    pub password: String,
}

/// 组装采集块（纯函数，可单测）。
///
/// - 资源 = 本机终端 id（hello 认定后的 `Terminal` 资源），op = 2（Update：
///   终端已由 hello 建档，本块覆盖其资产字段，IT 确认后人工字段再由 IT 补）；
/// - payload = IT 协议固定列 JSON（与服务端 `IT_ASSET_COLUMNS` 对齐），
///   人工确认字段一律留空 / 0——**机器采集的字段机器填，人工确认的字段 IT 填**；
/// - `id` / `end` = 当前北京时间 time-id（十进制串，非全量包 `"0"`，不触发归档）。
pub fn build_it_block(terminal_id: i64, d: &LocalTerminal, now: i64) -> WireBlock {
    let payload = serde_json::json!({
        "terminal_id": terminal_id,
        // 机器采集字段
        "cpu_model": d.cpu_model,
        "brand_model": d.brand_model,
        "terminal_kind": d.terminal_kind,
        "memory": d.memory,
        "gpu": d.gpu,
        "os_version": d.os_version,
        "os_install_time": a11::util::datetime_i64_from_text(&d.os_install_time),
        // 人工确认字段：留空待 IT 补
        "no": 0,
        "asset_no": "",
        "security_level": "",
        "usage": "",
        "location": "",
        "usage_state": "",
        "purchase_date": 0,
    });
    let end = BeijingTimeId::new(now);
    // 单条变更的最小区间：end 必须严格大于 id（into_domain 校验块区间）。
    WireBlock {
        id: (now - 1).to_string(),
        end: end.as_i64().to_string(),
        changes: vec![WireChange {
            op: 2, // Update：hello 已建档，覆盖资产字段
            resource: block_id_to_wire(terminal_id),
            payload: payload_to_wire(payload.to_string().as_bytes()),
        }],
    }
}

fn ensure_ok(v: &serde_json::Value) -> Result<()> {
    if v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false) {
        Ok(())
    } else {
        Err(anyhow!(
            "服务端拒绝：{}",
            v.get("error").and_then(|e| e.as_str()).unwrap_or("未知错误")
        ))
    }
}

/// response 中提取首个指定字段的字符串值（hello 回执 / 流程回执通用）。
fn first_response_field(v: &serde_json::Value, key: &str) -> Option<String> {
    v["responses"]
        .as_array()
        .and_then(|a| {
            a.iter().find_map(|m| {
                m.get(key).and_then(|t| t.as_str()).map(|s| s.to_string())
            })
        })
}

/// 发流程全流程：采集 → hello（探活）→ login(1号) → submit_flow → logout。
/// 成功返回给人看的摘要；任何一步失败都带上下文报错（GUI 日志 / CLI stderr）。
pub fn push_local_assets(p: &UploadParams) -> Result<String> {
    let d = a11_terminal::collect();
    if d.machine_guid.is_empty() {
        return Err(anyhow!("MachineGuid 未采集到，无法认定设备；请先排查 WMI"));
    }

    let client = reqwest::blocking::Client::builder()
        // 局域网自签证书（A11_TLS=1）：接受即可，不做证书链校验。
        .danger_accept_invalid_certs(true)
        .cookie_store(true)
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .context("构建 HTTP 客户端失败")?;
    let url = format!("{}/api/cmd", p.server.trim_end_matches('/'));

    // ① terminal_hello：判断服务器可达 + 认定/登记设备，回执带本机终端 id。
    let hello_body = serde_json::to_value(d.client_msg()).context("序列化 hello 报文失败")?;
    let v: serde_json::Value = client
        .post(&url)
        .json(&hello_body)
        .send()
        .with_context(|| format!("连接服务端失败：{}（网络不可达请改用 Excel 导出）", p.server))?
        .error_for_status()?
        .json()?;
    ensure_ok(&v)?;
    let terminal_id: i64 = first_response_field(&v, "terminal_id")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("hello 回执缺少 terminal_id：{}", v))?;

    // ② login：1 号匿名用户（GUI 预填 1/1；服务端接口与 nvwa 相同）。
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "login", "id": p.login_id.trim(), "password": p.password
        }))
        .send()?
        .error_for_status()?
        .json()?;
    ensure_ok(&v).context("登录失败（1 号匿名用户不可用：请确认盘古已播种 1 号、密码为 1）")?;

    // ③ submit_flow：采集块原文交服务器缓存，服务器不解读、不合并。
    let block = build_it_block(terminal_id, &d, a11::util::datetime_i64());
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "submit_flow", "device_id": d.machine_guid, "block": block
        }))
        .send()?
        .error_for_status()?
        .json()?;
    ensure_ok(&v)?;
    let flow_id = first_response_field(&v, "flow_id").unwrap_or_default();

    // ④ logout：发完即退；GUI 停留在流程视图，人工点退出按钮关闭。
    let _ = client.post(&url).json(&serde_json::json!({ "cmd": "logout" })).send();

    Ok(format!(
        "终端 {terminal_id} 的确认流程已发出（flow={flow_id}，{} 项采集字段），等待 IT 拥有者合并",
        block.changes.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::sync::ChangeOp;

    fn sample() -> LocalTerminal {
        serde_json::from_value(serde_json::json!({
            "machine_guid": "11111111-2222-3333-4444-555555555555",
            "system_uuid": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "cpu": "BFEBFBFF000306A9",
            "cpu_model": "i5-4590",
            "mac_set": "AA:BB:CC:DD:EE:FF",
            "disk_serial_set": "WD-abc123",
            "brand_model": "Dell OptiPlex 7020",
            "terminal_kind": 1,
            "memory": "8GB",
            "gpu": "Intel HD 4600",
            "disk_capacity": "500GB",
            "os_version": "Windows 10",
            "os_install_time": "2024-01-02 03:04:05",
            "monitors": "DELL P2419H"
        }))
        .unwrap()
    }

    #[test]
    fn it_block_round_trips_through_into_domain() {
        let tid: i64 = 1971169510190001;
        let block = build_it_block(tid, &sample(), 1971169510192795);
        // id/end = 最小区间十进制串（end 严格大于 id），非全量包
        assert_eq!(block.id, "1971169510192794");
        assert_eq!(block.end, "1971169510192795");
        assert_ne!(block.id, "0");
        // 协议往返：into_domain 应还原 resource = 终端 id、op = Update
        let domain = block.into_domain().expect("into_domain 应成功");
        let changes = domain.changes.into_vec();
        assert_eq!(changes.len(), 1);
        let c = &changes[0];
        assert_eq!(c.resource.as_i64(), tid);
        assert_eq!(c.op, ChangeOp::Update);
        // payload 字段与服务端 IT_ASSET_COLUMNS 对齐
        let fields: serde_json::Value = serde_json::from_slice(&c.payload).unwrap();
        assert_eq!(fields["terminal_id"], tid);
        assert_eq!(fields["terminal_kind"], 1);
        assert_eq!(fields["brand_model"], "Dell OptiPlex 7020");
        assert!(fields["os_install_time"].as_i64().unwrap() > 0);
        // 人工确认字段留空
        assert_eq!(fields["asset_no"], "");
        assert_eq!(fields["purchase_date"], 0);
        // 资源编码是 base64（内部句柄口径），不是十进制
        assert!(!block.changes[0].resource.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn first_response_field_reads_flow_id() {
        let v = serde_json::json!({
            "ok": true,
            "responses": [{"evt": "flow_submitted", "flow_id": "abc123", "state": "pending"}]
        });
        assert_eq!(first_response_field(&v, "flow_id").as_deref(), Some("abc123"));
        assert_eq!(first_response_field(&v, "missing"), None);
    }
}
