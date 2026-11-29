//! a11 设备采集共享库（设备线核心）。
//!
//! 采集核心只此一份，调用方三种：
//! - **pangu**：建库时把当前运行的一台补录进 `terminals`（confirmed）；
//! - **nvwa**：桌面壳采集本机指纹，供 `terminal_hello` 暗线上报；
//! - **asset**：独立资产盘点工具（原 `pc_ledger`），导出设备信息登记表.xlsx / JSON / 握手报文。
//!
//! 认定规则（主锚点 / 核对字段 / 显示器辅助项）与规范化都在 `a11::terminal`，
//! 本库只负责「本机取值」和「写库 / 组报文」，不再把采集逻辑埋在某个工具里。
//! 采集是 best-effort：字段拿不到就留空，不阻断建库；MachineGuid 缺失则不补录
//! （保留 `Terminal:0` 兜底），同 GUID 重复运行幂等跳过。

use anyhow::Result;
use serde::{Deserialize, Serialize};

use a11::model::{BeijingTimeId, ClientMsg, IdKind};
use a11::rusqlite::{params, Connection};

/// 本机资产指纹（未规范化原值），字段与 `terminals` 台账 / `TerminalHello` 一一对应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LocalTerminal {
    pub machine_guid: String,
    pub system_uuid: String,
    pub terminal_sn: String,
    pub cpu: String,
    /// 逗号分隔的 MAC 集
    pub mac_set: String,
    /// 逗号分隔的硬盘序列号集
    pub disk_serial_set: String,
    pub brand_model: String,
    pub terminal_kind: String,
    pub memory: String,
    pub gpu: String,
    pub disk_capacity: String,
    pub os_version: String,
    pub os_install_time: String,
    pub monitors: String,
}

/// 解析 `key=value` 采集输出（纯函数，便于无 Windows 环境单测）。
fn parse_kv(text: &str, d: &mut LocalTerminal) {
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "machine_guid" => d.machine_guid = v.to_string(),
            "system_uuid" => d.system_uuid = v.to_string(),
            "terminal_sn" => d.terminal_sn = v.to_string(),
            "cpu" => d.cpu = v.to_string(),
            "macs" => d.mac_set = v.to_string(),
            "disks" => d.disk_serial_set = v.to_string(),
            "brand" => d.brand_model = v.to_string(),
            "kind" => d.terminal_kind = v.to_string(),
            "memory" => d.memory = v.to_string(),
            "gpu" => d.gpu = v.to_string(),
            "capacity" => d.disk_capacity = v.to_string(),
            "os" => d.os_version = v.to_string(),
            "install" => d.os_install_time = v.to_string(),
            "monitors" => d.monitors = v.to_string(),
            _ => {}
        }
    }
}

/// Windows 采集：单条 PowerShell 取全部字段，不引入 WMI / 注册表 crate。
#[cfg(windows)]
pub fn collect() -> LocalTerminal {
    let script = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$g = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Cryptography' -Name MachineGuid).MachineGuid
$p = Get-CimInstance Win32_ComputerSystemProduct
$b = Get-CimInstance Win32_BIOS
$c = Get-CimInstance Win32_Processor | Select-Object -First 1
$cs = Get-CimInstance Win32_ComputerSystem
$macs = (Get-NetAdapter | Where-Object { $_.Status -eq 'Up' } | ForEach-Object { $_.MacAddress }) -join ','
$disks = (Get-PhysicalDisk | ForEach-Object { $_.SerialNumber }) -join ','
$gpu = (Get-CimInstance Win32_VideoController | Select-Object -First 1).Name
$os = Get-CimInstance Win32_OperatingSystem
$mons = (Get-CimInstance Win32_DesktopMonitor | ForEach-Object { $_.Name }) -join ','
switch ([int]$cs.PCSystemType) { 1 { $kind = 'desktop' } 2 { $kind = 'laptop' } default { $kind = 'other' } }
$mem = if ($cs.TotalPhysicalMemory) { '{0}GB' -f [math]::Round($cs.TotalPhysicalMemory / 1GB) } else { '' }
$capSum = (Get-PhysicalDisk | Measure-Object -Property Size -Sum).Sum
$cap = if ($capSum) { '{0}GB' -f [math]::Round($capSum / 1GB) } else { '' }
Write-Output "machine_guid=$g"
Write-Output "system_uuid=$($p.UUID)"
Write-Output "terminal_sn=$($b.SerialNumber)"
Write-Output "cpu=$($c.ProcessorId)"
Write-Output "macs=$macs"
Write-Output "disks=$disks"
Write-Output "brand=$($cs.Manufacturer) $($cs.Model)"
Write-Output "kind=$kind"
Write-Output "memory=$mem"
Write-Output "gpu=$gpu"
Write-Output "capacity=$cap"
Write-Output "os=$($os.Caption) $($os.Version)"
Write-Output "install=$($os.InstallDate)"
Write-Output "monitors=$mons"
"#;
    let Ok(out) = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    else {
        return LocalTerminal::default();
    };
    if !out.status.success() {
        return LocalTerminal::default();
    }
    let mut d = LocalTerminal::default();
    parse_kv(&String::from_utf8_lossy(&out.stdout), &mut d);
    d
}

/// 非 Windows 平台暂无采集实现，返回空指纹（调用方按「MachineGuid 缺失」处理）。
#[cfg(not(windows))]
pub fn collect() -> LocalTerminal {
    LocalTerminal::default()
}

impl LocalTerminal {
    /// 六个主锚点走与 `terminal_hello` 相同的规范化，保证后续握手能命中本机记录。
    pub fn anchors(&self) -> a11::terminal::Anchors {
        a11::terminal::Anchors::new(
            &self.machine_guid,
            &self.system_uuid,
            &self.terminal_sn,
            &self.cpu,
            &self.mac_set,
            &self.disk_serial_set,
        )
    }

    /// 组装 `terminal_hello` 报文（可直接作为 `/api/cmd` 的请求体序列化）。
    pub fn client_msg(&self) -> ClientMsg {
        fn list(s: &str) -> Vec<String> {
            s.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect()
        }
        ClientMsg::TerminalHello {
            machine_guid: self.machine_guid.clone(),
            system_uuid: self.system_uuid.clone(),
            terminal_sn: self.terminal_sn.clone(),
            cpu: self.cpu.clone(),
            macs: list(&self.mac_set),
            disk_serials: list(&self.disk_serial_set),
            brand_model: self.brand_model.clone(),
            terminal_kind: self.terminal_kind.clone(),
            memory: self.memory.clone(),
            gpu: self.gpu.clone(),
            disk_capacity: self.disk_capacity.clone(),
            os_version: self.os_version.clone(),
            os_install_time: self.os_install_time.clone(),
            monitors: self.monitors.clone(),
        }
    }
}

/// 把本机这一台补入 `terminals`；已存在同 MachineGuid 则幂等跳过。
/// `source` 只写进审计（如 `pangu` / `asset`），便于追溯是谁补录的。
pub fn seed_local_terminal(
    conn: &Connection,
    ids: &mut BeijingTimeId,
    source: &str,
) -> Result<Option<String>> {
    let d = collect();
    if d.machine_guid.trim().is_empty() {
        return Ok(None);
    }
    let a = d.anchors();
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM terminals WHERE machine_guid=?1",
        params![a.machine_guid],
        |r| r.get(0),
    )?;
    if exists > 0 {
        return Ok(None);
    }

    let id = ids.next_id(IdKind::Terminal).as_i64();
    let at = a11::util::now();
    let by = source.replace(['"', '\\'], "");
    let audit = format!("[{{\"type\":\"seed_local\",\"at\":\"{at}\",\"by\":\"{by}\"}}]");
    conn.execute(
        "INSERT INTO terminals \
         (id, machine_guid, system_uuid, terminal_sn, cpu, mac_set, disk_serial_set, \
          brand_model, terminal_kind, memory, gpu, disk_capacity, os_version, os_install_time, \
          monitors, status, review, first_seen, last_hello, audit) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
        params![
            id,
            a.machine_guid,
            a.system_uuid,
            a.terminal_sn,
            a.cpu,
            a.mac_set,
            a.disk_serial_set,
            d.brand_model.trim(),
            d.terminal_kind.trim(),
            d.memory.trim(),
            d.gpu.trim(),
            d.disk_capacity.trim(),
            d.os_version.trim(),
            d.os_install_time.trim(),
            d.monitors.trim(),
            a11::terminal::STATUS_CONFIRMED,
            0,
            at,
            "",
            audit,
        ],
    )?;
    Ok(Some(format!("本机设备已补录（confirmed，来源={by}）：{}", d.machine_guid)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_kv_ignores_unknown_and_blank_lines() {
        let mut d = LocalTerminal::default();
        parse_kv(
            "machine_guid=ABC-123\nmacs=AA-BB, CC-DD\nunknown=x\n\n  cpu = i7 \n",
            &mut d,
        );
        assert_eq!(d.machine_guid, "ABC-123");
        assert_eq!(d.mac_set, "AA-BB, CC-DD");
        assert_eq!(d.cpu, "i7");
        assert!(d.gpu.is_empty());
    }

    #[test]
    fn client_msg_splits_sets_and_keeps_fields() {
        let d = LocalTerminal {
            machine_guid: "0ea3ea04-1111-2222-3333-444455556666".into(),
            mac_set: "AA-BB, , CC-DD".into(),
            disk_serial_set: "D1,D2".into(),
            brand_model: "ACME Box".into(),
            ..Default::default()
        };
        let ClientMsg::TerminalHello {
            macs,
            disk_serials,
            brand_model,
            ..
        } = d.client_msg()
        else {
            panic!("应为 TerminalHello");
        };
        assert_eq!(macs, vec!["AA-BB", "CC-DD"]);
        assert_eq!(disk_serials, vec!["D1", "D2"]);
        assert_eq!(brand_model, "ACME Box");
    }

    #[test]
    fn anchors_normalize_like_server() {
        let d = LocalTerminal {
            machine_guid: "0EA3EA04-1111-2222-3333-444455556666".into(),
            system_uuid: "ABCDEF01-2222-3333-4444-555566667777".into(),
            ..Default::default()
        };
        let a = d.anchors();
        assert_eq!(a.machine_guid, d.machine_guid.to_lowercase());
        assert_eq!(a.system_uuid, d.system_uuid.to_lowercase());
    }
}
