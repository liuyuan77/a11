//! a11 设备采集共享库（设备线核心）。
//!
//! 采集核心只此一份，调用方三种：
//! - **pangu**：开天时把当前运行的一台补录进 `terminals`（confirmed）并绑 owner=PANGU；
//!   设备信息的独立提取/查看已移交 collector；
//! - **nvwa**：桌面壳采集本机指纹，供 `terminal_hello` 暗线上报；
//! - **collector**：终端信息采集工具（egui GUI），导出 14 键采集数据 JSON
//!   （与终端确认流程 payload 同内容）/ 握手报文，或以 1 号匿名用户发终端确认流程；
//!   样本查看与 Excel 台账导出已取消（21 列台账导出归 IT 资源插件 it_owner）。
//!
//! 认定规则（主锚点 / 核对字段 / 显示器辅助项）与规范化都在 `a11::terminal`，
//! 本库只负责「本机取值」和「写库 / 组报文」，不再把采集逻辑埋在某个工具里。
//! 采集是 best-effort：字段拿不到就留空，不阻断建库；MachineGuid 缺失则不补录
//! （保留 `Terminal:0` 兜底），同 GUID 重复运行幂等跳过。

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// 让采集用的 PowerShell 静默运行，GUI 程序双击时不闪出控制台窗口。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

use a11::model::{SystemTimeId, ClientMsg, IdKind};
use a11::rusqlite::{params, Connection};
use a11::{I128, I64};
use a11::terminal::terminal_kind_code_from_text;

/// 本机资产指纹（未规范化原值），字段与 `terminals` 台账 / `TerminalHello` 一一对应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct CollectedData {
    /// MachineGuid：I128 位模式（采集源 GUID 文本解析；库内 BLOB(16) 小端、线上 base64）。
    pub machine_guid: I128,
    /// System UUID：I128 位模式（同 MachineGuid 口径）。
    pub system_uuid: I128,
    /// CPU 指纹锚点：采集源 hex 解析为 I64；库内 INTEGER、线上 base64，与 Id 类型隔离。
    pub cpu: I64,
    /// CPU 完整型号（展示用，如 `Intel(R) Core(TM) i5-4590 CPU @ 3.30GHz`），不参与认定。
    pub cpu_model: String,
    /// MAC 集合：强类型 `MacEntry`（48 位压缩值 `I64` + 有线/无线枚举），无线前缀已入 `net_type`。
    pub macs: Vec<a11::MacEntry>,
    /// 硬盘集合：强类型 `DiskEntry`（序列号 + 容量显示值 + 机械/固态枚举）。
    pub disks: Vec<a11::DiskEntry>,
    pub brand_model: String,
    /// 设备形态：SMBIOS ChassisTypes 原始数字（库内 i64），展示时换算笔记本/台式机。
    /// 一体机按台式机统计（显示屏在显示器行单列）；服务器/未知为 0，由其它表格统计。
    pub terminal_kind: i64,
    pub memory: String,
    pub gpu: String,
    pub os_version: String,
    /// 系统安装时间：const-time 内部绝对毫秒 i64（0 = 未填），采集端直接换算。
    pub os_install_time: i64,
    /// 显示器名称集合（采集原值）
    pub monitors: Vec<String>,
}

/// PowerShell 直出 JSON → `CollectedData` 的中间结构（字段名与采集脚本对齐）。
/// 单元素数组在 Windows PowerShell 5.1 `ConvertTo-Json` 下会压成标量，
/// 故三个集合统一走 `one_or_many` 兼容标量与数组。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawCollected {
    // 锚点保留原始文本，非法值由 from_wire 归零，不让单字段异常毁掉整份采集内容。
    machine_guid: Option<String>,
    system_uuid: Option<String>,
    cpu: Option<String>,
    cpu_model: Option<String>,
    #[serde(default, deserialize_with = "one_or_many")]
    macs: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many")]
    disks: Vec<a11::DiskEntry>,
    brand: Option<String>,
    chassis: Option<serde_json::Value>,
    terminal_kind: Option<String>,
    memory: Option<String>,
    gpu: Option<String>,
    os: Option<String>,
    install: Option<String>,
    /// 注册表 InstallDate 的 Unix 毫秒，Rust 侧换算为 const-time 内部毫秒。
    install_ms: Option<i64>,
    #[serde(default, deserialize_with = "one_or_many")]
    monitors: Vec<String>,
}

fn one_or_many<'de, D, T>(de: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany<T> {
        One(T),
        Many(Vec<T>),
    }
    Ok(match OneOrMany::<T>::deserialize(de)? {
        OneOrMany::One(v) => vec![v],
        OneOrMany::Many(v) => v,
    })
}

impl CollectedData {
    /// 解析采集脚本直出的结构化 JSON（纯函数，便于无 Windows 环境单测）。
    /// `install_ms` 直接在采集端换算为 const-time 内部 i64；`install` 文本仅作兜底。
    pub fn from_json(text: &str) -> Self {
        let text = text.trim_start_matches('\u{feff}');
        let Ok(raw) = serde_json::from_str::<RawCollected>(text) else {
            return Self::default();
        };
        let chassis = raw.chassis.as_ref().map(|v| match v {
            serde_json::Value::String(s) => kind_from_chassis(s),
            serde_json::Value::Number(n) => kind_from_chassis(&n.to_string()),
            _ => 0,
        });
        let install_ms = raw
            .install_ms
            .and_then(|ms| {
                let ms = a11::util::datetime_i64_from_unix_ms(ms);
                (ms > 0).then_some(ms)
            })
            .or_else(|| {
                raw.install
                    .as_deref()
                    .map(a11::util::datetime_i64_from_text)
                    .filter(|ms| *ms > 0)
            })
            .unwrap_or(0);
        Self {
            machine_guid: raw
                .machine_guid
                .as_deref()
                .and_then(I128::from_wire)
                .unwrap_or(I128::ZERO),
            system_uuid: raw
                .system_uuid
                .as_deref()
                .and_then(I128::from_wire)
                .unwrap_or(I128::ZERO),
            cpu: raw
                .cpu
                .as_deref()
                .and_then(I64::from_wire)
                .unwrap_or(I64::from_i64(0)),
            cpu_model: raw.cpu_model.unwrap_or_default(),
            // 兼容数组、单元素压扁标量以及历史逗号串三种形态。
            macs: raw
                .macs
                .iter()
                .flat_map(|s| s.split(','))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .filter_map(a11::MacEntry::from_text)
                .collect(),
            disks: raw.disks,
            brand_model: raw.brand.unwrap_or_default(),
            terminal_kind: raw
                .terminal_kind
                .as_deref()
                .map(terminal_kind_code_from_text)
                .or(chassis)
                .unwrap_or(0),
            memory: raw.memory.unwrap_or_default(),
            gpu: raw.gpu.unwrap_or_default(),
            os_version: raw.os.unwrap_or_default(),
            os_install_time: install_ms,
            monitors: raw
                .monitors
                .iter()
                .flat_map(|s| s.split(','))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
        }
    }
}

/// 机箱类型（SMBIOS ChassisTypes / `Win32_SystemEnclosure.ChassisTypes`）→ 库内数字。
/// 只保留笔记本/台式机两类的原始代码；一体机归台式机，服务器/未知返回 0 由其它表格统计。
/// 展示时统一用 `a11::terminal::terminal_kind_text` 换算中文设备名。
fn kind_from_chassis(raw: &str) -> i64 {
    let Ok(code) = raw.trim().parse::<i64>() else {
        return 0;
    };
    match code {
        8 | 9 | 10 | 14 | 30 | 31 | 32 => code,
        3 | 4 | 5 | 6 | 7 | 13 | 15 | 16 | 24 => code,
        _ => 0,
    }
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// 在字节串中大小写不敏感地查找子串，返回字节偏移。
fn find_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// CPU 完整型号 → 短名（资产 Excel 展示用）。
///
/// 移植自旧 pc_ledger 的 `short_name`，改为纯 std 实现，零依赖。
/// 按优先级匹配：Intel Core `i5-4590` → Xeon `E-2224G` → AMD Ryzen `Ryzen 7 5800X`；
/// 都不命中（Celeron / Pentium / 老 FX 等）则回退完整型号，不丢原值。
pub fn short_cpu_model(full: &str) -> String {
    let s = full.trim();
    let b = s.as_bytes();

    // 优先级1：Intel Core —— i[3579][ -]?\d{4,5}[a-z0-9]*
    for i in 0..b.len() {
        if !matches!(b[i], b'i' | b'I') || (i > 0 && is_word(b[i - 1])) {
            continue;
        }
        let mut p = i + 1;
        if p >= b.len() || !matches!(b[p], b'3' | b'5' | b'7' | b'9') {
            continue;
        }
        p += 1;
        if p < b.len() && (b[p].is_ascii_whitespace() || b[p] == b'-') {
            p += 1;
        }
        let d0 = p;
        while p < b.len() && b[p].is_ascii_digit() {
            p += 1;
        }
        if p - d0 < 4 {
            continue;
        }
        while p < b.len() && b[p].is_ascii_alphanumeric() {
            p += 1;
        }
        if p == b.len() || !is_word(b[p]) {
            return s[i..p].to_string();
        }
    }

    // 优先级2：Xeon[(R)] <model> CPU → "Xeon <model>"
    if let Some(pos) = find_ci(b, b"xeon") {
        if pos == 0 || !is_word(b[pos - 1]) {
            let mut p = pos + 4;
            if b[p..].starts_with(b"(R)") {
                p += 3;
            }
            let ws0 = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > ws0 {
                let m0 = p;
                while p < b.len() && !b[p].is_ascii_whitespace() {
                    p += 1;
                }
                let model = &s[m0..p];
                let ws1 = p;
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p > ws1
                    && b[p..].len() >= 3
                    && b[p..p + 3].eq_ignore_ascii_case(b"cpu")
                    && (p + 3 == b.len() || !is_word(b[p + 3]))
                {
                    return format!("Xeon {model}");
                }
            }
        }
    }

    // 优先级3：AMD Ryzen —— Ryzen\s+\d\s+\d{4}[a-z0-9]*
    if let Some(pos) = find_ci(b, b"ryzen") {
        if pos == 0 || !is_word(b[pos - 1]) {
            let mut p = pos + 5;
            let w0 = p;
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            if p > w0 && p < b.len() && b[p].is_ascii_digit() {
                p += 1;
                let w1 = p;
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p > w1 {
                    let d0 = p;
                    while p < b.len() && b[p].is_ascii_digit() {
                        p += 1;
                    }
                    if p - d0 >= 4 {
                        while p < b.len() && b[p].is_ascii_alphanumeric() {
                            p += 1;
                        }
                        if p == b.len() || !is_word(b[p]) {
                            return s[pos..p].to_string();
                        }
                    }
                }
            }
        }
    }

    // 无法识别：回退完整型号
    s.to_string()
}

/// Windows 采集：单条 PowerShell 取全部字段，不引入 WMI / 注册表 crate。
#[cfg(windows)]
pub fn collect() -> CollectedData {
    let script = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = 'SilentlyContinue'
$g = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Cryptography' -Name MachineGuid).MachineGuid
$p = Get-CimInstance Win32_ComputerSystemProduct
$c = Get-CimInstance Win32_Processor | Select-Object -First 1
$cs = Get-CimInstance Win32_ComputerSystem
$macItems = @(Get-NetAdapter | Where-Object { $_.Status -eq 'Up' -and $_.MacAddress } | ForEach-Object {
  $prefix = if ($_.InterfaceType -match 'Wireless|Wi-Fi') { '无线' } else { '' }
  "$prefix$($_.MacAddress.Trim())"
})
$diskItems = @(Get-PhysicalDisk | Sort-Object DeviceId | ForEach-Object {
  $serial = if ($_.SerialNumber) { $_.SerialNumber.Trim() } else { '' }
  $cap = if ($_.Size) { '{0}GB' -f [math]::Round($_.Size / 1GB) } else { '' }
  $diskType = if ($_.MediaType -eq 'SSD') { 1 } else { 0 }
  if ($diskType -eq 1 -and $cap) { $cap = "$cap SSD" }
  [pscustomobject]@{ serial = $serial; capacity = $cap; disk_type = $diskType }
} | Where-Object { $_.serial })
$gpu = (Get-CimInstance Win32_VideoController | Select-Object -First 1).Name
$os = Get-CimInstance Win32_OperatingSystem
$monItems = @(Get-CimInstance Win32_DesktopMonitor | ForEach-Object { $_.Name } | Where-Object { $_ })
$chassis = @((Get-CimInstance Win32_SystemEnclosure | Select-Object -First 1).ChassisTypes)[0]
$mem = if ($cs.TotalPhysicalMemory) { '{0}GB' -f [math]::Round($cs.TotalPhysicalMemory / 1GB) } else { '' }
# 安装时间的规范来源：注册表 InstallDate 是 Unix 秒（无本地化歧义），
# 直接 ×1000 交给 Rust 用 const-time 换算；WMI InstallDate 仅作兜底文本。
$installMs = 0
try {
  $instSec = (Get-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -Name InstallDate -ErrorAction Stop).InstallDate
  if ($instSec -gt 0) { $installMs = [int64]$instSec * 1000 }
} catch { }
if ($installMs -le 0) {
  try { $installMs = ([DateTimeOffset]$os.InstallDate).ToUnixTimeMilliseconds() } catch { }
}
$payload = [ordered]@{
  machine_guid = $g
  system_uuid  = $p.UUID
  cpu          = $c.ProcessorId
  cpu_model    = $c.Name
  macs         = $macItems
  disks        = $diskItems
  brand        = "$($cs.Manufacturer) $($cs.Model)"
  chassis      = $chassis
  memory       = $mem
  gpu          = $gpu
  os           = "$($os.Caption) $($os.Version)"
  install      = if ($os.InstallDate) { [string]$os.InstallDate } else { '' }
  install_ms   = $installMs
  monitors     = $monItems
}
$payload | ConvertTo-Json -Compress -Depth 4
"#;
    let Ok(out) = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return CollectedData::default();
    };
    if !out.status.success() {
        return CollectedData::default();
    }
    CollectedData::from_json(&String::from_utf8_lossy(&out.stdout))
}

/// 非 Windows 平台暂无采集实现，返回空指纹（调用方按「MachineGuid 缺失」处理）。
#[cfg(not(windows))]
pub fn collect() -> CollectedData {
    CollectedData::default()
}

/// 采集数据 JSON（IT 协议机器采集列）强类型输出结构：终端确认流程 payload 的唯一真源。
/// 14 键：11 个标量 + `macs`（文本数组）/ `disks`（单盘对象数组）/ `monitors`（文本数组）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct AssetPayload {
    pub terminal_id: i64,
    pub machine_guid: String,
    pub system_uuid: String,
    pub cpu: String,
    pub cpu_model: String,
    pub brand_model: String,
    pub terminal_kind: i64,
    pub memory: String,
    pub gpu: String,
    pub os_version: String,
    /// const-time 内部绝对毫秒 i64（0 = 未填）
    pub os_install_time: i64,
    /// MAC 文本集合（无线项带 `无线 ` 前缀）
    pub macs: Vec<String>,
    /// 单盘对象数组：`{"serial","capacity","disk_type"}`
    pub disks: Vec<a11::DiskEntry>,
    pub monitors: Vec<String>,
}

impl CollectedData {
    /// MAC 集合 → 采集上报文本集合（无线项带 `无线 ` 前缀），供 `Anchors` / `TerminalHello` 使用。
    fn mac_texts(&self) -> Vec<String> {
        self.macs.iter().map(|m| m.to_text()).collect()
    }

    /// 硬盘序列号文本集合（供 `Anchors` 指纹比对，容量/介质不参与认定）。
    fn disk_serials(&self) -> Vec<String> {
        self.disks.iter().map(|d| d.serial.clone()).collect()
    }

    /// 按盘容量显示值拼接（供 `terminal_hello.disk_capacity` 握手协议兼容）。
    fn disk_capacity_text(&self) -> String {
        self.disks
            .iter()
            .map(|d| d.capacity.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" + ")
    }

    /// 五个辅助锚点走与 `terminal_hello` 相同的规范化，保证后续握手能命中本机记录。
    pub fn anchors(&self) -> a11::terminal::Anchors {
        let mac_csv = self.mac_texts().join(",");
        let disk_csv = self.disk_serials().join(",");
        a11::terminal::Anchors::new_i128(
            self.machine_guid,
            self.system_uuid,
            self.cpu,
            &mac_csv,
            &disk_csv,
        )
    }

    /// 组装 `terminal_hello` 报文（可直接作为 `/api/cmd` 的请求体序列化）。
    pub fn client_msg(&self) -> ClientMsg {
        ClientMsg::TerminalHello {
            machine_guid: self.machine_guid,
            system_uuid: self.system_uuid,
            cpu: self.cpu,
            cpu_model: self.cpu_model.clone(),
            macs: self.mac_texts(),
            disk_serials: self.disk_serials(),
            brand_model: self.brand_model.clone(),
            terminal_kind: self.terminal_kind,
            memory: self.memory.clone(),
            gpu: self.gpu.clone(),
            disk_capacity: self.disk_capacity_text(),
            os_version: self.os_version.clone(),
            os_install_time: a11::util::datetime_text(self.os_install_time),
            monitors: self.monitors.join(","),
        }
    }

    /// 强类型采集输出结构（14 键），serde 直出即采集 JSON。
    pub fn to_asset_payload(&self, terminal_id: i64) -> AssetPayload {
        AssetPayload {
            terminal_id,
            machine_guid: self.machine_guid.to_wire(),
            system_uuid: self.system_uuid.to_wire(),
            cpu: self.cpu.to_wire(),
            cpu_model: self.cpu_model.clone(),
            brand_model: self.brand_model.clone(),
            terminal_kind: self.terminal_kind,
            memory: self.memory.clone(),
            gpu: self.gpu.clone(),
            os_version: self.os_version.clone(),
            os_install_time: self.os_install_time,
            macs: self.mac_texts(),
            disks: self.disks.clone(),
            monitors: self.monitors.clone(),
        }
    }

    /// 采集数据 JSON（IT 协议机器采集列）：终端确认流程 payload 的**唯一真源**。
    ///
    /// 与 `submit_flow` 发给服务器的采集增量逐字段、逐编码一致：
    /// 只含机器采集字段（14 键：11 个标量 + `macs` / `disks` / `monitors` 三个集合），
    /// 人工资产字段（序号 / 资产编号 / 密级 / 用途 / 放置地点 / 使用情况 / 购机日期）
    /// 不由采集口填写，由 IT 在A11桌面 IT 表单补录；导出与发送共用这一份，杜绝两处漂移。
    /// `__rid` 不在采集 payload 重复——行归属由 `terminal_id` 表达，
    /// 协议层 `ROW_ID_KEY` 仍供 IT 0 包 / 增量链使用。
    /// （`terminal_id` 仅作台账行归属，导出时以 0 占位，见 [`Self::export_data_json`]。）
    pub fn asset_payload(&self, terminal_id: i64) -> serde_json::Value {
        serde_json::to_value(self.to_asset_payload(terminal_id))
            .expect("采集 payload 编码不应失败")
    }

    /// 离线「导出采集数据」：内容与终端确认流程 payload 完全一致（同一真源），
    /// 仅 `terminal_id` 用 0 占位（导出时尚未 hello 认定设备）。
    pub fn export_data_json(&self) -> serde_json::Value {
        self.asset_payload(0)
    }

    /// 组装终端确认流程的采集增量（collector / nvwa 共用，唯一一份）。
    ///
    /// - 资源 = 本机终端 id（hello 认定后的 `Terminal` 资源），op = 2（Update）；
    /// - payload = [`Self::asset_payload`]（IT 协议机器采集列 JSON，与导出采集数据同真源）；
    ///   只含机器采集字段，人工字段不在采集口出现，由 IT 表单补录；
    /// - `id` / `end` = 当前北京时间 time-id（非全量包 `"0"`，不触发归档）。
    pub fn asset_block(&self, terminal_id: i64, now: i64) -> a11::model::Delta {
        use a11::model::{ChangeOp, Delta, IdKind, RawChange, SystemTimeId};
        let payload = self.asset_payload(terminal_id);
        // 包级归属：采集内容是 IT 资产台账，走 IT 资源固定 ID（以流程发给 IT）。
        // 单条变更的最小区间：next_id 必须严格大于 id（Delta::new 校验增量区间）。
        Delta::from_value(
            a11::model::RESOURCE_ID_IT,
            SystemTimeId::new(now - 1).to_id(IdKind::Delta),
            SystemTimeId::new(now).to_id(IdKind::Delta),
            &vec![RawChange {
                op: ChangeOp::Update, // 设备已握手登记，本增量覆盖资产字段
                payload: payload.to_string().into_bytes(),
            }],
        )
        .expect("采集增量负载编码不应失败")
    }
}

/// 台账里的设备摘要（终端信息采集工具 collector 只读展示用；不做管理，认定改动仍由 IT 手工处置）。
/// 状态由 `state` 位图派生，不再有 status/review/first_seen 独立列。
#[derive(Debug, Clone)]
pub struct TerminalBrief {
    pub id: i64,
    pub machine_guid: String,
    pub brand_model: String,
    pub state: i64,
    /// DateTime 内部 i64 毫秒；显示时用 `a11::util::datetime_text` 换算。
    pub last_hello: i64,
}

impl TerminalBrief {
    /// 展示用的状态串（协议兼容）：无终端 ID = builtin，其余 = confirmed。
    pub fn status_text(&self) -> &'static str {
        if self.state & a11::terminal::STATE_NO_TERMINAL != 0 {
            a11::terminal::STATUS_BUILTIN
        } else {
            a11::terminal::STATUS_CONFIRMED
        }
    }
    /// 是否核实异常（state bit0，原 review）。
    pub fn is_abnormal(&self) -> bool {
        self.state & a11::terminal::STATE_ABNORMAL != 0
    }
    /// 建档时间：编码在领域 id 低 48 位（内部 i64 毫秒）。
    pub fn created_at(&self) -> i64 {
        self.id & ((1i64 << 48) - 1)
    }
}

/// 读出现有设备台账（只读，不建表、不改数据）。
pub fn list_terminals(conn: &Connection) -> Result<Vec<TerminalBrief>> {
    let mut stmt = conn.prepare(
        "SELECT id, machine_guid, brand_model, state, last_hello \
         FROM terminals ORDER BY id DESC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            use a11::rusqlite::types::Value;
            let guid: Value = r.get(1)?;
            Ok(TerminalBrief {
                id: r.get(0)?,
                machine_guid: a11::util::guid_hex_from_value(&guid),
                brand_model: r.get(2)?,
                state: r.get::<_, i64>(3)?,
                last_hello: a11::util::datetime_i64_from_row(r, 4)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// 往 `terminals.audit` 追加事件（JSON 数组，保留最近 50 条），与A11服务握手保持一致。
fn push_audit(existing: &str, event: serde_json::Value) -> String {
    let mut list: Vec<serde_json::Value> = serde_json::from_str(existing).unwrap_or_default();
    list.push(event);
    if list.len() > 50 {
        list = list.split_off(list.len() - 50);
    }
    serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())
}

/// 把本机这一台补入或刷新到 `terminals`，返回一句可直接展示的结果。
/// `source` 只写进审计（如 `pangu` / `pangu-cli-device`），便于追溯是谁补录的。
///
/// 规则与A11服务 `terminal_hello` 一致、异常不自动断权：
/// - 同 MachineGuid：刷新核对字段与显示器；主锚点变化只置 `review=1` 并记审计，
///   **不覆盖旧锚点**（留给 IT 实地核实）；没有变化则只更新刷新时间。
/// - MachineGuid 变了但其它锚点吻合（重装）：沿用原记录、更新 GUID 与锚点、
///   置 `review=1`，权限不衰减，不新建重复设备。
/// - 全新机器：新建 `confirmed` 记录。
pub fn seed_local_terminal(
    conn: &Connection,
    ids: &mut SystemTimeId,
    source: &str,
) -> Result<Option<String>> {
    seed_local_terminal_with(conn, ids, source, &collect())
}

/// 可注入指纹的补录/刷新实现（`seed_local_terminal` 的包壳，便于单测）。
pub fn seed_local_terminal_with(
    conn: &Connection,
    ids: &mut SystemTimeId,
    source: &str,
    d: &CollectedData,
) -> Result<Option<String>> {
    seed_local_terminal_inner(conn, ids, source, d, None)
}

/// 盘古开天期本机设备补录：新建分支固定用 `Terminal:11`（281474976710667，owner=PANGU 11）。
/// IT 源库与中心库走同一锚点，客户端与服务器同机不另立服务器设备。
pub fn seed_local_terminal_as_pangu(
    conn: &Connection,
    ids: &mut SystemTimeId,
    source: &str,
) -> Result<Option<String>> {
    seed_local_terminal_inner(conn, ids, source, &collect(), Some(a11::terminal::TERMINAL_ID_PANGU))
}

fn seed_local_terminal_inner(
    conn: &Connection,
    ids: &mut SystemTimeId,
    source: &str,
    d: &CollectedData,
    fixed_id: Option<i64>,
) -> Result<Option<String>> {
    if d.machine_guid.is_zero() {
        return Ok(None);
    }
    let a = d.anchors();
    let at = a11::util::now();              // 审计 JSON 仍用可读时间
    let at_i64 = a11::util::datetime_i64(); // 表内时间列存内部 i64
    let by = source.replace(['"', '\\'], "");
    // 核对字段：品牌/内存/显卡/系统版本为文本，末项 os_install_time 是内部 i64。
    // 终端形态 terminal_kind 是 SMBIOS 数字，硬盘容量由 terminal_disks 现场计算，均不在此元组。
    // 显示器型号（d.monitors）不再入主表——显示器已独立成表、需人工资产编号。
    let check = (
        d.brand_model.trim(),
        d.memory.trim(),
        d.gpu.trim(),
        d.os_version.trim(),
        d.os_install_time,
    );

    // ---- 路径一：MachineGuid 命中 → 刷新核对字段，锚点变化只标记待核实 ----
    let hit: Option<(i64, String, I64, i64, String)> = conn
        .query_row(
            "SELECT id, system_uuid, cpu, state, audit \
             FROM terminals WHERE machine_guid=?1",
            params![a.machine_guid.to_sql()],
            |r| {
                use a11::rusqlite::types::Value;
                let uuid: Value = r.get(1)?;
                let cpu: Value = r.get(2)?;
                Ok((
                    r.get(0)?, a11::util::guid_hex_from_value(&uuid),
                    I64::from_sql(&cpu).unwrap_or_default(), r.get(3)?, r.get(4)?,
                ))
            },
        )
        .ok();

    if let Some((tid, old_uuid, old_cpu, state, old_audit)) = hit {
        let old_macs = a11::db::load_terminal_macs(conn, tid)?;
        let old_disks = a11::db::load_terminal_disks(conn, tid)?;
        let stored = a11::terminal::Anchors::new("", &old_uuid, old_cpu, &old_macs, &old_disks);
        let changes = a11::terminal::anchor_changes(&stored, &a);
        // 锚点变化 → bit0 核实异常；os_install_time 变化 → bit1 软件ID变化存疑。
        let mut new_state = a11::terminal::state_with_abnormal(state, !changes.is_empty());
        let old_install: i64 = conn
            .query_row("SELECT os_install_time FROM terminals WHERE id=?1", params![tid], |r| r.get(0))?;
        if old_install != 0 && old_install != check.4 {
            new_state = a11::terminal::state_mark_soft_id_changed(new_state);
        }
        let event = if changes.is_empty() {
            serde_json::json!({"type":"seed_refresh","at":at,"by":by})
        } else {
            serde_json::json!({
                "type": "seed_anchor_change", "at": at, "by": by, "changes": changes,
                "old": {"system_uuid":old_uuid,"cpu":old_cpu.to_wire(),
                        "mac_set":old_macs,"disk_serial_set":old_disks},
                "new": {"system_uuid":a.system_uuid.to_guid(),"cpu":a.cpu.to_wire(),
                        "mac_set":a.mac_set,"disk_serial_set":a.disk_serial_set}
            })
        };
        // 锚点变化时同步覆盖独立指纹表；无变化则保留原样（不覆盖旧锚点）。
        if !changes.is_empty() {
            a11::db::replace_terminal_macs(conn, tid, &d.macs, || {
                ids.next_id(IdKind::Mac).as_i64()
            })?;
            a11::db::replace_terminal_disks(conn, tid, &d.disks, || {
                ids.next_id(IdKind::Disk).as_i64()
            })?;
        }
        conn.execute(
            "UPDATE terminals SET cpu_model=?1, brand_model=?2, terminal_kind=?3, memory=?4, gpu=?5, \
             os_version=?6, os_install_time=?7, \
             state=?8, last_hello=?9, audit=?10 WHERE id=?11",
            params![
                d.cpu_model.trim(), check.0, d.terminal_kind, check.1, check.2, check.3,
                check.4, // os_install_time（?7）
                new_state, at_i64, push_audit(&old_audit, event), tid,
            ],
        )?;
        return Ok(Some(if changes.is_empty() {
            format!("本机设备已刷新（无锚点变化，来源={by}）：{}", a.machine_guid.to_guid())
        } else {
            format!(
                "本机设备已更新：锚点变化 {:?}，已标记待核实（权限不变，来源={by}）",
                changes
            )
        }));
    }

    // ---- 路径二：MachineGuid 不中但锚点吻合 = 同机重装，沿用记录 ----
    // 终端表只存真实设备；仍排除协议哨兵 Terminal:0（兼容旧库残留），mac/disk 从独立表读。
    let mut stmt = conn.prepare(
        "SELECT id, machine_guid, system_uuid, cpu, state, audit \
         FROM terminals WHERE id<>?1",
    )?;
    let fallback = a11::terminal::TERMINAL_FALLBACK_ID;
    let candidates: Vec<(i64, String, String, I64, i64, String)> = stmt
        .query_map(params![fallback], |r| {
            use a11::rusqlite::types::Value;
            let guid: Value = r.get(1)?;
            let uuid: Value = r.get(2)?;
            let cpu: Value = r.get(3)?;
            Ok((
                r.get(0)?, a11::util::guid_hex_from_value(&guid),
                a11::util::guid_hex_from_value(&uuid),
                I64::from_sql(&cpu).unwrap_or_default(), r.get(4)?, r.get(5)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    for (tid, old_guid, old_uuid, old_cpu, state, old_audit) in candidates {
        let old_macs = a11::db::load_terminal_macs(conn, tid)?;
        let old_disks = a11::db::load_terminal_disks(conn, tid)?;
        let stored = a11::terminal::Anchors::new("", &old_uuid, old_cpu, &old_macs, &old_disks);
        if !a11::terminal::anchors_likely_same(&stored, &a) {
            continue;
        }
        let event = serde_json::json!({
            "type": "seed_machine_guid_changed", "at": at, "by": by,
            "old_guid": old_guid, "new_guid": a.machine_guid.to_guid(),
        });
        // 重装：机器已变 → bit0 核实异常；os_install_time 变化 → bit1。
        let mut new_state = a11::terminal::state_with_abnormal(state, true);
        let old_install: i64 = conn
            .query_row("SELECT os_install_time FROM terminals WHERE id=?1", params![tid], |r| r.get(0))?;
        if old_install != 0 && old_install != check.4 {
            new_state = a11::terminal::state_mark_soft_id_changed(new_state);
        }
        // 重装更新全部锚点：独立表覆盖写。
        a11::db::replace_terminal_macs(conn, tid, &d.macs, || {
            ids.next_id(IdKind::Mac).as_i64()
        })?;
        a11::db::replace_terminal_disks(conn, tid, &d.disks, || {
            ids.next_id(IdKind::Disk).as_i64()
        })?;
        conn.execute(
            "UPDATE terminals SET machine_guid=?1, system_uuid=?2, cpu=?3, \
             cpu_model=?4, brand_model=?5, terminal_kind=?6, memory=?7, \
             gpu=?8, os_version=?9, os_install_time=?10, \
             state=?11, last_hello=?12, audit=?13 WHERE id=?14",
            params![
                a.machine_guid.to_sql(),
                a.system_uuid.to_sql(),
                a.cpu.to_sql(), d.cpu_model.trim(),
                check.0, d.terminal_kind, check.1, check.2, check.3,
                check.4, // os_install_time（?10）
                new_state, at_i64, push_audit(&old_audit, event), tid,
            ],
        )?;
        return Ok(Some(format!(
            "本机设备已更新（MachineGuid 变化，按同机沿用原记录，待核实，来源={by}）：{old_guid} → {}",
            a.machine_guid.to_guid()
        )));
    }

    // ---- 路径三：全新设备，建 confirmed 记录（id 即信任根，登记即可离线）----
    // 盘古开天传 Some(TERMINAL_ID_PANGU) 固定 Terminal:11；其余调用仍按时间戳分配。
    let id = fixed_id.unwrap_or_else(|| ids.next_id(IdKind::Terminal).as_i64());
    let audit = serde_json::json!({"type":"seed_local","at":at,"by":by}).to_string();
    conn.execute(
        "INSERT INTO terminals \
         (id, machine_guid, system_uuid, cpu, cpu_model, brand_model, terminal_kind, \
          memory, gpu, os_version, os_install_time, \
          state, edit_mask, last_hello, audit, owner) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,0,?13,?14,?15)",
        params![
            id,
            a.machine_guid.to_sql(),
            a.system_uuid.to_sql(),
            a.cpu.to_sql(),
            d.cpu_model.trim(),
            check.0, d.terminal_kind, check.1, check.2, check.3,
            check.4, // os_install_time（?11）
            0i64,    // state（?12）：新设备无异常位
            at_i64,  // last_hello（?13）
            audit,   // ?14
            // 开天期拥有者显式绑定 PANGU（id=11）：设备是A11桌面离线认可的信任根，
            // owner 决定写权归属，不能只靠 DEFAULT 隐式落 0（0 现为无资源哨兵）。
            a11::db::PANGU_ID as i64, // ?15
        ],
    )?;
    // 独立指纹表：新设备写入 mac/disk。
    a11::db::replace_terminal_macs(conn, id, &d.macs, || ids.next_id(IdKind::Mac).as_i64())?;
    a11::db::replace_terminal_disks(conn, id, &d.disks, || {
        ids.next_id(IdKind::Disk).as_i64()
    })?;
    Ok(Some(format!("本机设备已补录（confirmed，来源={by}）：{}", a.machine_guid.to_guid())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_from_chassis_keeps_smbios_codes() {
        // 笔记本：便携 / 笔记本 / 平板 / 可翻转 / 可拆卸；库内保留原始数字。
        for code in [8i64, 9, 10, 14, 30, 31, 32] {
            assert_eq!(kind_from_chassis(&code.to_string()), code, "code={code}");
            assert_eq!(a11::terminal::terminal_kind_text(code), "笔记本");
        }
        // 台式机：桌面 / 矮式 / pizza box / 迷你塔 / 塔式 / 节省空间 / lunch box / 密封机箱 / 一体机
        for code in [3i64, 4, 5, 6, 7, 13, 15, 16, 24] {
            assert_eq!(kind_from_chassis(&code.to_string()), code, "code={code}");
            assert_eq!(a11::terminal::terminal_kind_text(code), "台式机");
        }
        // 服务器机架/刀片/扩展机箱由其它表格统计 → 0
        for code in [17, 18, 19, 20, 21, 22, 23, 25, 26, 27, 28, 29, 33, 34] {
            assert_eq!(kind_from_chassis(&code.to_string()), 0, "code={code}");
        }
        // 未知 / 手持 / 扩展坞 / 虚拟机 / 非法 / 空 → 0
        for raw in ["", "1", "2", "11", "12", "35", "36", "0", "-1", "abc"] {
            assert_eq!(kind_from_chassis(raw), 0, "raw={raw}");
        }
    }

    #[test]
    fn short_cpu_model_intel_core() {
        assert_eq!(
            short_cpu_model("Intel(R) Core(TM) i5-5200U CPU @ 2.20GHz"),
            "i5-5200U"
        );
        assert_eq!(
            short_cpu_model("12th Gen Intel(R) Core(TM) i7-12700K"),
            "i7-12700K"
        );
        assert_eq!(short_cpu_model("Intel(R) Core(TM) i9 13900KS"), "i9 13900KS");
        assert_eq!(
            short_cpu_model("11th Gen Intel(R) Core(TM) i5-1135G7 @ 2.40GHz"),
            "i5-1135G7"
        );
        assert_eq!(short_cpu_model("Intel(R) Core(TM) i5-4590 CPU @ 3.30GHz"), "i5-4590");
    }

    #[test]
    fn short_cpu_model_xeon() {
        assert_eq!(
            short_cpu_model("Intel(R) Xeon(R) E-2224G CPU @ 3.50GHz"),
            "Xeon E-2224G"
        );
    }

    #[test]
    fn short_cpu_model_amd_ryzen() {
        assert_eq!(
            short_cpu_model("AMD Ryzen 7 5800X 8-Core Processor"),
            "Ryzen 7 5800X"
        );
        assert_eq!(
            short_cpu_model("AMD Ryzen 5 5600G with Radeon Graphics"),
            "Ryzen 5 5600G"
        );
        assert_eq!(
            short_cpu_model("AMD Ryzen 7 7800X3D 8-Core Processor"),
            "Ryzen 7 7800X3D"
        );
    }

    #[test]
    fn short_cpu_model_fallback_full_brand() {
        let brand = "Intel(R) Celeron(R) N4020 CPU @ 1.10GHz";
        assert_eq!(short_cpu_model(brand), brand);
        // 空与纯空白
        assert_eq!(short_cpu_model("  "), "");
    }

    #[test]
    fn from_json_parses_sets_and_accepts_single_item_arrays() {
        // PowerShell 5.1 单元素数组会压成标量，one_or_many 必须兼容。
        let d = CollectedData::from_json(
            r#"{"machine_guid":"ABC-123","cpu":"BFEBFBFF000906EA",
                "macs":"AA-BB-CC-DD-EE-01, 无线 AA-BB-CC-DD-EE-02, INVALID",
                "disks":{"serial":"DSK1","capacity":"256GB SSD","disk_type":1},
                "monitors":"DELL P2419H"}"#,
        );
        assert_eq!(d.machine_guid, I128::ZERO); // 非标准 GUID 归为缺席
        assert_eq!(
            d.macs,
            vec![
                a11::MacEntry::new(I64::from_i64(0xAABBCCDDEE01), a11::MacNetType::Wired),
                a11::MacEntry::new(I64::from_i64(0xAABBCCDDEE02), a11::MacNetType::Wireless),
            ]
        );
        assert_eq!(d.cpu, I64::from_hex("BFEBFBFF000906EA"));
        assert_eq!(
            d.disks,
            vec![a11::DiskEntry::new("DSK1", "256GB SSD", a11::DiskType::Ssd)]
        );
        assert_eq!(d.monitors, vec!["DELL P2419H"]);
        assert!(d.gpu.is_empty());
        assert!(CollectedData::from_json("not json").machine_guid.is_zero());
    }

    #[test]
    fn from_json_install_ms_converts_to_const_time_directly() {
        // 规范来源注册表 Unix 毫秒直接换算为 const-time 内部 i64，不经文本往返。
        let d = CollectedData::from_json(
            r#"{"install":"11/27/2026 14:30:03","install_ms":1795761003000}"#,
        );
        assert_eq!(d.os_install_time, 843_921_003_000);
        assert_eq!(a11::util::datetime_text(d.os_install_time), "2026-11-27 14:30:03");
        // 无 install_ms → 文本兜底。
        let old = CollectedData::from_json(r#"{"install":"2026-11-27 14:30:03"}"#);
        assert_eq!(old.os_install_time, 843_921_003_000);
        // install_ms=0 → 文本兜底不被覆盖。
        let zero = CollectedData::from_json(
            r#"{"install":"2026-11-27 14:30:03","install_ms":0}"#,
        );
        assert_eq!(zero.os_install_time, 843_921_003_000);
    }

    #[test]
    fn from_json_chassis_stores_numeric_kind() {
        assert_eq!(CollectedData::from_json(r#"{"chassis":13}"#).terminal_kind, 13);
        assert_eq!(CollectedData::from_json(r#"{"chassis":10}"#).terminal_kind, 10);
        assert_eq!(
            CollectedData::from_json(r#"{"terminal_kind":"笔记本"}"#).terminal_kind,
            10
        );
        assert_eq!(CollectedData::from_json(r#"{"chassis":null}"#).terminal_kind, 0);
    }

    #[test]
    fn client_msg_splits_sets_and_keeps_fields() {
        let d = CollectedData {
            machine_guid: I128::from_hex("0ea3ea04-1111-2222-3333-444455556666"),
            macs: vec![a11::MacEntry::from_text("AA-BB-CC-DD-EE-01").unwrap()],
            disks: vec![
                a11::DiskEntry::new("D1", "256GB SSD", a11::DiskType::Ssd),
                a11::DiskEntry::new("D2", "2TB", a11::DiskType::Hdd),
            ],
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
        assert_eq!(macs, vec!["AA-BB-CC-DD-EE-01"]);
        assert_eq!(disk_serials, vec!["D1", "D2"]);
        assert_eq!(brand_model, "ACME Box");
    }

    #[test]
    fn asset_block_payload_carries_identity_anchors() {
        // IT 确认流程按 TERMINAL_COLUMNS 逐列取值：三个锚点缺列会显示为空。
        // machine_guid/system_uuid 传文本，cpu 按 I64 线上口径传 base64 串（FlowDraft 还原 i64）。
        let d = CollectedData {
            machine_guid: I128::from_hex("c12d6597-9e65-4d93-a695-9361a0366044"),
            system_uuid: I128::from_hex("904F8C2B-2DA2-EC11-A283-D8BBC1C1BDA2"),
            cpu: I64::from_hex("BFEBFBFF000906EA"),
            ..Default::default()
        };
        let delta = d.asset_block(11, a11::util::datetime_i64());
        let changes: Vec<a11::model::RawChange> = delta.into_value().unwrap();
        let row: serde_json::Value = serde_json::from_slice(&changes[0].payload).unwrap();
        assert_eq!(row["machine_guid"], I128::from_hex("c12d6597-9e65-4d93-a695-9361a0366044").to_wire());
        assert_eq!(row["system_uuid"], I128::from_hex("904F8C2B-2DA2-EC11-A283-D8BBC1C1BDA2").to_wire());
        // cpu 必须按 I64 统一 base64 串承载（FlowDraft 的 text_to_value 会还原为 i64 落库）。
        let cpu = I64::from_hex("BFEBFBFF000906EA");
        assert_eq!(row["cpu"], cpu.to_wire());
        assert_eq!(I64::from_wire(row["cpu"].as_str().unwrap()), Some(cpu));
    }

    #[test]
    fn export_data_json_equals_flow_payload() {
        // 离线导出与 submit_flow 采集增量同真源：除终端 id 外逐字段一致。
        let d = CollectedData {
            machine_guid: I128::from_hex("c12d6597-9e65-4d93-a695-9361a0366044"),
            system_uuid: I128::from_hex("904F8C2B-2DA2-EC11-A283-D8BBC1C1BDA2"),
            cpu: I64::from_hex("BFEBFBFF000906EA"),
            cpu_model: "i5-4590".into(),
            brand_model: "Dell OptiPlex".into(),
            memory: "8GB".into(),
            gpu: "Intel HD".into(),
            os_version: "Windows 10".into(),
            macs: vec![
                a11::MacEntry::from_text("AA-BB-CC-DD-EE-01").unwrap(),
                a11::MacEntry::from_text("无线 AA-BB-CC-DD-EE-02").unwrap(),
            ],
            disks: vec![
                a11::DiskEntry::new("SSD-1", "512GB SSD", a11::DiskType::Ssd),
                a11::DiskEntry::new("HDD-2", "2TB", a11::DiskType::Hdd),
            ],
            monitors: vec!["DELL P2419H".into(), "默认监视器".into()],
            ..Default::default()
        };
        let exported = d.export_data_json();
        let delta = d.asset_block(0, a11::util::datetime_i64());
        let changes: Vec<a11::model::RawChange> = delta.into_value().unwrap();
        let in_flow: serde_json::Value = serde_json::from_slice(&changes[0].payload).unwrap();
        assert_eq!(exported, in_flow, "导出的采集数据必须与流程 payload 完全一致");
        // 离线导出无终端 id：terminal_id 为 0。
        assert_eq!(exported["terminal_id"], 0);
        // 三个集合按 JSON 数组表达，无线 MAC 前缀保留。
        assert_eq!(exported["macs"], serde_json::json!(["AA-BB-CC-DD-EE-01", "无线 AA-BB-CC-DD-EE-02"]));
        assert_eq!(
            exported["disks"],
            serde_json::json!([
                {"serial": "SSD-1", "capacity": "512GB SSD", "disk_type": 1},
                {"serial": "HDD-2", "capacity": "2TB", "disk_type": 0}
            ])
        );
        assert_eq!(exported["monitors"], serde_json::json!(["DELL P2419H", "默认监视器"]));
        // 采集 payload 仅 14 个机器采集字段（11 标量 + 3 集合）；__rid 与人工资产字段不在采集口出现。
        for key in [
            "machine_guid", "system_uuid", "cpu", "cpu_model", "brand_model",
            "terminal_kind", "memory", "gpu", "os_version", "os_install_time",
            "macs", "disks", "monitors",
        ] {
            assert!(exported.get(key).is_some(), "导出缺少字段：{key}");
        }
        assert_eq!(exported.as_object().unwrap().len(), 14);
        for key in [
            "__rid", "no", "asset_no", "security_level", "usage", "location",
            "usage_state", "purchase_date",
        ] {
            assert!(exported.get(key).is_none(), "采集 payload 不应含字段：{key}");
        }
    }

    #[test]
    fn anchors_normalize_like_server() {
        let d = CollectedData {
            machine_guid: I128::from_hex("0EA3EA04-1111-2222-3333-444455556666"),
            system_uuid: I128::from_hex("ABCDEF01-2222-3333-4444-555566667777"),
            ..Default::default()
        };
        let a = d.anchors();
        assert_eq!(a.machine_guid, d.machine_guid);
        assert_eq!(a.system_uuid, d.system_uuid);
    }

    fn test_conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE terminals (\
             id INTEGER PRIMARY KEY, machine_guid BLOB, system_uuid BLOB, \
             cpu INTEGER, cpu_model TEXT, brand_model TEXT, terminal_kind INTEGER, \
             memory TEXT, gpu TEXT, os_version TEXT, os_install_time INTEGER, \
             no INTEGER, asset_no TEXT, owner INTEGER, owner_suffix TEXT, \
             security_level TEXT, usage TEXT, location TEXT, usage_state TEXT, purchase_date INTEGER, \
             state INTEGER, edit_mask INTEGER, last_hello INTEGER, audit TEXT);\
             CREATE TABLE terminal_macs (\
             id INTEGER PRIMARY KEY, terminal_id INTEGER, mac INTEGER, net_type INTEGER);\
             CREATE TABLE terminal_disks (\
             id INTEGER PRIMARY KEY, terminal_id INTEGER, serial TEXT, capacity TEXT, disk_type INTEGER);",
        )
        .unwrap();
        c
    }

    fn dev(guid: &str, uuid: &str, cpu: &str) -> CollectedData {
        CollectedData {
            machine_guid: I128::from_hex(guid),
            system_uuid: I128::from_hex(uuid),
            cpu: I64::from_hex(cpu),
            brand_model: "ACME Box".into(),
            memory: "16GB".into(),
            ..Default::default()
        }
    }

    #[test]
    fn pangu_seed_uses_fixed_terminal_11_anchor() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        let d = dev(
            "11111111-1111-1111-1111-111111111111",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "0000000000000001",
        );
        seed_local_terminal_inner(&c, &mut ids, "pangu", &d, Some(a11::terminal::TERMINAL_ID_PANGU))
            .unwrap();
        let (id, owner): (i64, i64) = c
            .query_row("SELECT id, owner FROM terminals", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(id, 281474976710667);
        assert_eq!(owner, a11::db::PANGU_ID);
    }

    #[test]
    fn seed_then_refresh_updates_check_fields_without_duplicate() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        let d = dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "0000000000000001");
        assert!(seed_local_terminal_with(&c, &mut ids, "test", &d)
            .unwrap()
            .is_some());
        // 开天期设备拥有者显式绑定 PANGU（id=11），为A11桌面离线写权铺路。
        let owner: i64 = c.query_row("SELECT owner FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(owner, a11::db::PANGU_ID, "本机设备 owner 必须绑定 PANGU");
        let mut d2 = d.clone();
        d2.memory = "32GB".into();
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &d2)
            .unwrap()
            .unwrap();
        assert!(msg.contains("刷新"), "{msg}");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let (mem, state, audit): (String, i64, String) = c
            .query_row("SELECT memory, state, audit FROM terminals", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(mem, "32GB");
        assert_eq!(state & a11::terminal::STATE_ABNORMAL, 0);
        assert!(audit.contains("seed_refresh"), "{audit}");
    }

    #[test]
    fn anchor_change_marks_review_and_keeps_old_anchor() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        let d = dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "0000000000000001");
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let mut d2 = d.clone();
        d2.cpu = I64::from_hex("00000000000000FF");
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &d2)
            .unwrap()
            .unwrap();
        assert!(msg.contains("待核实"), "{msg}");
        let (cpu, state, audit): (String, i64, String) = c
            .query_row("SELECT cpu, state, audit FROM terminals", [], |r| {
                let cpu: a11::rusqlite::types::Value = r.get(0)?;
                Ok((I64::from_sql(&cpu).unwrap().to_hex(), r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(cpu, "0000000000000001", "锚点变化不覆盖旧值");
        assert_ne!(state & a11::terminal::STATE_ABNORMAL, 0);
        assert!(audit.contains("seed_anchor_change"), "{audit}");
    }

    #[test]
    fn changed_guid_same_machine_reuses_row() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        let d = dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "0000000000000001");
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let d2 = dev("22222222-2222-2222-2222-222222222222", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "0000000000000001");
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &d2)
            .unwrap()
            .unwrap();
        assert!(msg.contains("MachineGuid 变化"), "{msg}");
        let (n, guid, max_state): (i64, String, i64) = c
            .query_row(
                "SELECT COUNT(*), MAX(machine_guid), MAX(state) FROM terminals",
                [],
                |r| {
                    use a11::rusqlite::types::Value;
                    let g: Value = r.get(1)?;
                    Ok((r.get(0)?, a11::util::guid_hex_from_value(&g), r.get(2)?))
                },
            )
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(guid, "22222222-2222-2222-2222-222222222222");
        assert_ne!(max_state & a11::terminal::STATE_ABNORMAL, 0);
    }

    #[test]
    fn different_machine_inserts_new_row() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        seed_local_terminal_with(&c, &mut ids, "test", &dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "0000000000000001")).unwrap();
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &dev("33333333-3333-3333-3333-333333333333", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", "0000000000000003"))
            .unwrap()
            .unwrap();
        assert!(msg.contains("补录"), "{msg}");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        let rows = list_terminals(&c).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.status_text() == "confirmed" && !r.is_abnormal()));
    }

    #[test]
    fn time_columns_store_internal_i64() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        seed_local_terminal_with(&c, &mut ids, "test", &dev(
            "11111111-1111-1111-1111-111111111111",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "0000000000000001",
        ))
        .unwrap();
        // 建档时间编码在 id 低 48 位；os_install_time / last_hello 为内部 i64 毫秒。
        let (install_ty, last_ty): (String, String) = c
            .query_row(
                "SELECT typeof(os_install_time), typeof(last_hello) FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((install_ty.as_str(), last_ty.as_str()), ("integer", "integer"));
        let (install, last): (i64, i64) = c
            .query_row(
                "SELECT os_install_time, last_hello FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(install >= 0 && last > 0);
        let rows = list_terminals(&c).unwrap();
        assert!(rows[0].created_at() > 0, "建档时间应从 id 还原");
    }

    #[test]
    fn cpu_stored_as_i64_and_cpu_model_persisted() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        let mut d = dev(
            "11111111-1111-1111-1111-111111111111",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "BFEBFBFF000306C3",
        );
        d.cpu_model = "Intel(R) Core(TM) i5-4590 CPU @ 3.30GHz".into();
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        // cpu 列是整数位模式，cpu_model 列保存完整型号。
        let (ty, model): (String, String) = c
            .query_row(
                "SELECT typeof(cpu), cpu_model FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(ty, "integer");
        assert_eq!(model, "Intel(R) Core(TM) i5-4590 CPU @ 3.30GHz");
        // 读回时按位模式还原成 16 位 hex，与锚点一致。
        let stored: i64 = c.query_row("SELECT cpu FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(I64::from_i64(stored).to_hex(), "BFEBFBFF000306C3");
    }

    #[test]
    fn guids_stored_as_blob_and_roundtrip_via_list() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        let d = dev(
            "0ea3ea04-b02a-4155-a749-0e34802eca66",
            "abcdef01-2222-3333-4444-555566667777",
            "0000000000000001",
        );
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let (gt, ut): (String, String) = c
            .query_row(
                "SELECT typeof(machine_guid), typeof(system_uuid) FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(gt, "blob");
        assert_eq!(ut, "blob");
        let rows = list_terminals(&c).unwrap();
        assert_eq!(rows[0].machine_guid, d.machine_guid.to_guid());
        // 再次补录（同 guid）应命中路径一，不重复建行。
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn macs_and_disks_stored_in_separate_tables() {
        let c = test_conn();
        let mut ids = SystemTimeId::new(0);
        let mut d = dev(
            "11111111-1111-1111-1111-111111111111",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "0000000000000001",
        );
        d.macs = vec![
            a11::MacEntry::from_text("无线11-22-33-44-55-66").unwrap(),
            a11::MacEntry::from_text("AA-BB-CC-DD-EE-FF").unwrap(),
        ];
        d.disks = vec![
            a11::DiskEntry::new("DSK1", "256GB SSD", a11::DiskType::Ssd),
            a11::DiskEntry::new("DSK2", "2TB", a11::DiskType::Hdd),
        ];
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let tid: i64 = c.query_row("SELECT id FROM terminals", [], |r| r.get(0)).unwrap();
        // 独立表按先有线后无线存两行 MAC、两行硬盘；无线前缀入库时剥离。
        // 读出为 i64 规范串（数值升序），与上报 Anchors 同口径。
        let macs = a11::db::load_terminal_macs(&c, tid).unwrap();
        let disks = a11::db::load_terminal_disks(&c, tid).unwrap();
        assert_eq!(
            macs,
            a11::terminal::normalize_i64_values(&[0xAABBCCDDEEFF, 0x112233445566])
        );
        let net_types: Vec<i64> = c
            .prepare("SELECT net_type FROM terminal_macs WHERE terminal_id=?1 ORDER BY id")
            .unwrap()
            .query_map([tid], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(net_types, [0, 1]);
        assert_eq!(disks, "DSK1,DSK2");
        let (nm, nd): (i64, i64) = c
            .query_row(
                "SELECT (SELECT COUNT(*) FROM terminal_macs), (SELECT COUNT(*) FROM terminal_disks)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((nm, nd), (2, 2));
    }
}