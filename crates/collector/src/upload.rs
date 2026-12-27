//! 发终端确认流程（A11桌面补充通道）：hello → login(1号) → submit_flow → logout。
//!
//! 定位（2026-12-06 用户定调）：**资产工具是A11桌面的补充**——网络可达时把本机
//! 采集数据以"终端确认流程"发给 IT 汇总；服务器只缓存转发不合并，
//! IT 资源拥有者上线后拉取并在其设备做 Git 式三方合并写回资源。
//! 网络不可达时退回采集数据 JSON 导出（人工通道，原有能力不动）。
//!
//! 登录语义（2026-12-06 修正）：1 号是资产工具**专用匿名用户账号**（初始密码 1，
//! 预填在 GUI 主窗口），**不是资源 owner、没有写权**——只发流程。
//! collector / nvwa A11服务接口相同，只是 GUI 不同。
//!
//! 后台四步（GUI 采集完成后走 [`push_collected`]；网络状态由 [`probe_server`] 定期检查）：
//! ① `terminal_hello`（免登录，设备线①，认定/登记设备）→ 回执带本机终端 id；
//! ② `login`（1/1，cookie 会话，reqwest cookie_store 自动保持）；
//! ③ `submit_flow`（采集增量原文，服务器只缓存）；
//! ④ `logout`（发完即退，GUI 停在流程视图提示成功，人工点退出按钮）。

use anyhow::{anyhow, Context, Result};
use a11::model::Delta;
use a11_terminal::CollectedData;

/// 上传参数（GUI 表单 / CLI 参数）。
#[derive(Debug, Clone)]
pub struct UploadParams {
    /// A11服务根地址，默认 `a11::DEFAULT_SERVER_URL`（自签证书自动接受）。
    pub server: String,
    /// 登录工号（十进制串，默认 "1" = 资产工具匿名用户）。
    pub login_id: String,
    /// 登录密码（默认 "1"）。
    pub password: String,
}

/// 组装采集增量（纯函数，可单测）。
///
/// - 资源 = 本机终端 id（hello 认定后的 `Terminal` 资源），op = 2（Update：
///   终端已由 hello 建档，本增量覆盖其机器采集字段，人工资产字段由 IT 表单补）；
/// - payload = IT 协议机器采集列 JSON（14 键：11 标量 + `macs` / `disks` / `monitors` 三集合），
///   **采集口只报机器采集字段，人工资产字段与 `__rid` 均不出现**；
/// - `id` / `end` = 当前北京时间 time-id（十进制串，非全量包 `"0"`，不触发归档）。
pub fn build_it_block(terminal_id: i64, d: &CollectedData, now: i64) -> Delta {
    // 采集增量构造已下沉到 `a11-terminal`（collector / nvwa 共用一份，避免两处漂移）。
    d.asset_block(terminal_id, now)
}

fn ensure_ok(v: &serde_json::Value) -> Result<()> {
    if v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false) {
        Ok(())
    } else {
        Err(anyhow!(
            "A11服务拒绝：{}",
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

/// 只读网络检查（GUI 定期调用）：GET A11服务根路径，仅判断 TCP/TLS/HTTP 可达。
/// 不写库、不发 `terminal_hello`、不写 `terminals.audit`——设备认定只在真正上传时发生一次。
/// 任何失败（连接拒绝、超时、TLS 握手失败、非 2xx）都归为「网络不通」。
pub fn probe_server(server: &str, timeout: std::time::Duration) -> Result<()> {
    let url = server.trim_end_matches('/');
    if url.is_empty() {
        return Err(anyhow!("服务器地址为空"));
    }
    let client = reqwest::blocking::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(timeout)
        .build()
        .context("构建网络检查客户端失败")?;
    client
        .get(url)
        .send()
        .with_context(|| format!("连接A11服务失败：{url}"))?
        .error_for_status()
        .with_context(|| format!("A11服务响应异常：{url}"))?;
    Ok(())
}

/// CLI 入口：采集 → 发流程全流程（GUI 已改为后台采集一次后调 [`push_collected`]）。
pub fn push_local_assets(p: &UploadParams) -> Result<String> {
    let d = a11_terminal::collect();
    push_collected(&d, p)
}

/// 用已采集的 `CollectedData` 发流程：hello（认定设备）→ login(1号) → submit_flow → logout。
/// 成功返回给人看的摘要；任何一步失败都带上下文报错（GUI 日志 / CLI stderr）。
pub fn push_collected(d: &CollectedData, p: &UploadParams) -> Result<String> {
    if d.machine_guid.is_zero() {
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
        .with_context(|| format!("连接A11服务失败：{}（网络不可达请改用 --out 导出采集数据 JSON）", p.server))?
        .error_for_status()?
        .json()?;
    ensure_ok(&v)?;
    let terminal_id: i64 = first_response_field(&v, "terminal_id")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("hello 回执缺少 terminal_id：{}", v))?;

    // ② login：1 号匿名用户（GUI 预填 1/1；A11服务接口与 nvwa 相同）。
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "login", "id": p.login_id.trim(), "password": p.password
        }))
        .send()?
        .error_for_status()?
        .json()?;
    ensure_ok(&v).context("登录失败（1 号匿名用户不可用：请确认盘古已播种 1 号、密码为 1）")?;

    // ③ submit_flow：采集增量原文交服务器缓存，服务器不解读、不合并。
    let block = build_it_block(terminal_id, &d, a11::util::datetime_i64());
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "submit_flow", "machine_guid": d.machine_guid.to_wire(), "delta": block
        }))
        .send()?
        .error_for_status()?
        .json()?;
    ensure_ok(&v)?;
    let flow_id = first_response_field(&v, "flow_id").unwrap_or_default();

    // ④ logout：发完即退；GUI 停留在流程视图，人工点退出按钮关闭。
    let _ = client.post(&url).json(&serde_json::json!({ "cmd": "logout" })).send();

    let count: usize = block
        .into_value::<Vec<a11::model::RawChange>>()
        .map(|v| v.len())
        .unwrap_or(0);
    Ok(format!(
        "终端 {terminal_id} 的确认流程已发出（flow={flow_id}，{count} 项采集字段），等待 IT 拥有者合并",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::RawChange;
    use a11::model::ChangeOp;

    fn sample() -> CollectedData {
        CollectedData::from_json(
            &serde_json::json!({
                "machine_guid": "11111111-2222-3333-4444-555555555555",
                "system_uuid": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                "cpu": "BFEBFBFF000306A9",
                "cpu_model": "i5-4590",
                "macs": ["AA-BB-CC-DD-EE-FF"],
                "disks": [{"serial": "WD-abc123", "capacity": "500GB", "disk_type": 0}],
                "brand": "Dell OptiPlex 7020",
                "chassis": 10,
                "memory": "8GB",
                "gpu": "Intel HD 4600",
                "os": "Windows 10",
                "install_ms": 1704164645000i64,
                "monitors": ["DELL P2419H"]
            })
            .to_string(),
        )
    }

    #[test]
    fn it_block_round_trips_through_into_domain() {
        let tid: i64 = 1_797_134_070_001;
        let now: i64 = 1_797_134_070_295;
        let block = build_it_block(tid, &sample(), now);
        // id/next_id = 最小区间（next_id 严格大于 id），非全量包
        assert_eq!(block.resource_id, a11::model::RESOURCE_ID_IT);
        assert_eq!(block.id.time_bits(), now - 1);
        assert_eq!(block.next_id.time_bits(), now);
        assert_ne!(block.id.time_bits(), 0);
        // 负载仍可解码为 RawChange，op = Update（采集 payload 不内嵌 __rid）
        let changes: Vec<RawChange> = block.into_value().expect("负载应按 Vec<RawChange> 解码");
        assert_eq!(changes.len(), 1);
        let c = &changes[0];
        assert_eq!(c.resource_id(), None);
        assert_eq!(c.op, ChangeOp::Update);
        // payload 只含 14 个机器采集字段（11 标量 + 3 集合）
        let fields: serde_json::Value = serde_json::from_slice(&c.payload).unwrap();
        assert_eq!(fields["terminal_id"], tid);
        assert_eq!(fields["terminal_kind"], 10);
        assert_eq!(fields["brand_model"], "Dell OptiPlex 7020");
        assert!(fields["os_install_time"].as_i64().unwrap() > 0);
        assert_eq!(fields["macs"], serde_json::json!(["AA-BB-CC-DD-EE-FF"]));
        assert_eq!(
            fields["disks"],
            serde_json::json!([{"serial": "WD-abc123", "capacity": "500GB", "disk_type": 0}])
        );
        assert_eq!(fields["monitors"], serde_json::json!(["DELL P2419H"]));
        assert_eq!(fields.as_object().unwrap().len(), 14);
        for key in [
            "__rid", "no", "asset_no", "security_level", "usage", "location",
            "usage_state", "purchase_date",
        ] {
            assert!(fields.get(key).is_none(), "采集 payload 不应含字段：{key}");
        }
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
