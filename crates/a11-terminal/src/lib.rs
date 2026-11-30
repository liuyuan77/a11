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

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// 让采集用的 PowerShell 静默运行，GUI 程序双击时不闪出控制台窗口。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

use a11::model::{BeijingTimeId, ClientMsg, IdKind};
use a11::rusqlite::{params, Connection};

/// 本机资产指纹（未规范化原值），字段与 `terminals` 台账 / `TerminalHello` 一一对应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LocalTerminal {
    pub machine_guid: String,
    pub system_uuid: String,
    pub terminal_sn: String,
    /// ProcessorId 十六进制串（认定锚点，16 位 hex）；库内以 i64 位模式压缩存储。
    pub cpu: String,
    /// CPU 完整型号（展示用，如 `Intel(R) Core(TM) i5-4590 CPU @ 3.30GHz`），不参与认定。
    pub cpu_model: String,
    /// 逗号分隔的 MAC 集
    pub mac_set: String,
    /// 逗号分隔的硬盘序列号集
    pub disk_serial_set: String,
    pub brand_model: String,
    /// 设备形态（中文：笔记本 / 台式机；未知留空）。
    /// 由机箱类型 SMBIOS ChassisTypes 判定，见 `kind_from_chassis`。
    /// 一体机按台式机统计（显示屏在显示器行单列）；服务器由其它表格统计，此处留空。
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
            "cpu_model" => d.cpu_model = v.to_string(),
            "macs" => d.mac_set = v.to_string(),
            "disks" => d.disk_serial_set = v.to_string(),
            "brand" => d.brand_model = v.to_string(),
            "chassis" => d.terminal_kind = kind_from_chassis(v),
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

/// 机箱类型（SMBIOS ChassisTypes / `Win32_SystemEnclosure.ChassisTypes`）→ 设备形态。
/// 只分「笔记本 / 台式机」两类：一体机按主机形态归台式机（显示屏在显示器行单列）；
/// 服务器由其它表格统计，此处留空。取不到或未知同样留空，交由 best-effort 缺项处理。
fn kind_from_chassis(raw: &str) -> String {
    let Ok(code) = raw.trim().parse::<i32>() else {
        return String::new();
    };
    let kind = match code {
        // 便携形态：Portable / Laptop / Notebook / Sub-Notebook / Tablet / Convertible / Detachable
        8 | 9 | 10 | 14 | 30 | 31 | 32 => "笔记本",
        // 固定办公形态：桌面/矮式/pizza box/迷你塔/塔式/节省空间/lunch box/密封机箱 + All-in-One 一体机
        3 | 4 | 5 | 6 | 7 | 13 | 15 | 16 | 24 => "台式机",
        // 服务器机架/刀片/扩展机箱交给其它表格；Other/Unknown/手持/扩展坞/虚拟机/云主机也不计 → 留空
        _ => "",
    };
    kind.to_string()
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
$chassis = @((Get-CimInstance Win32_SystemEnclosure | Select-Object -First 1).ChassisTypes)[0]
$mem = if ($cs.TotalPhysicalMemory) { '{0}GB' -f [math]::Round($cs.TotalPhysicalMemory / 1GB) } else { '' }
$capSum = (Get-PhysicalDisk | Measure-Object -Property Size -Sum).Sum
$cap = if ($capSum) { '{0}GB' -f [math]::Round($capSum / 1GB) } else { '' }
Write-Output "machine_guid=$g"
Write-Output "system_uuid=$($p.UUID)"
Write-Output "terminal_sn=$($b.SerialNumber)"
Write-Output "cpu=$($c.ProcessorId)"
Write-Output "cpu_model=$($c.Name)"
Write-Output "macs=$macs"
Write-Output "disks=$disks"
Write-Output "brand=$($cs.Manufacturer) $($cs.Model)"
Write-Output "chassis=$chassis"
Write-Output "memory=$mem"
Write-Output "gpu=$gpu"
Write-Output "capacity=$cap"
Write-Output "os=$($os.Caption) $($os.Version)"
Write-Output "install=$($os.InstallDate)"
Write-Output "monitors=$mons"
"#;
    let Ok(out) = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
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
            cpu_model: self.cpu_model.clone(),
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

/// 台账里的设备摘要（盘古界面展示用；不做管理，认定改动仍由 IT 手工处置）。
#[derive(Debug, Clone)]
pub struct TerminalBrief {
    pub id: i64,
    pub machine_guid: String,
    pub brand_model: String,
    pub status: String,
    pub review: bool,
    /// DateTime 内部 i64 毫秒；显示时用 `a11::util::datetime_text` 换算。
    pub first_seen: i64,
    pub last_hello: i64,
}

/// 读出现有设备台账（只读，不建表、不改数据）。
pub fn list_terminals(conn: &Connection) -> Result<Vec<TerminalBrief>> {
    let mut stmt = conn.prepare(
        "SELECT id, machine_guid, brand_model, status, review, first_seen, last_hello \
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
                status: r.get(3)?,
                review: r.get::<_, i64>(4)? != 0,
                first_seen: a11::util::datetime_i64_from_row(r, 5)?,
                last_hello: a11::util::datetime_i64_from_row(r, 6)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// 往 `terminals.audit` 追加事件（JSON 数组，保留最近 50 条），与服务端握手保持一致。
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
/// 规则与服务端 `terminal_hello` 一致、异常不自动断权：
/// - 同 MachineGuid：刷新核对字段与显示器；主锚点变化只置 `review=1` 并记审计，
///   **不覆盖旧锚点**（留给 IT 实地核实）；没有变化则只更新刷新时间。
/// - MachineGuid 变了但其它锚点吻合（重装）：沿用原记录、更新 GUID 与锚点、
///   置 `review=1`，权限不衰减，不新建重复设备。
/// - 全新机器：新建 `confirmed` 记录。
pub fn seed_local_terminal(
    conn: &Connection,
    ids: &mut BeijingTimeId,
    source: &str,
) -> Result<Option<String>> {
    seed_local_terminal_with(conn, ids, source, &collect())
}

/// 可注入指纹的补录/刷新实现（`seed_local_terminal` 的包壳，便于单测）。
pub fn seed_local_terminal_with(
    conn: &Connection,
    ids: &mut BeijingTimeId,
    source: &str,
    d: &LocalTerminal,
) -> Result<Option<String>> {
    if d.machine_guid.trim().is_empty() {
        return Ok(None);
    }
    let a = d.anchors();
    let at = a11::util::now();              // 审计 JSON 仍用可读时间
    let at_i64 = a11::util::datetime_i64(); // 表内时间列存内部 i64
    let by = source.replace(['"', '\\'], "");
    // 前 6 项与最后一项是文本，第 7 项是安装时间的内部 i64。
    let check = (
        d.brand_model.trim(),
        d.terminal_kind.trim(),
        d.memory.trim(),
        d.gpu.trim(),
        d.disk_capacity.trim(),
        d.os_version.trim(),
        a11::util::datetime_i64_from_text(d.os_install_time.trim()),
        d.monitors.trim(),
    );

    // ---- 路径一：MachineGuid 命中 → 刷新核对字段，锚点变化只标记待核实 ----
    let hit: Option<(i64, String, String, String, String, String, i64, String)> = conn
        .query_row(
            "SELECT id, system_uuid, terminal_sn, cpu, mac_set, disk_serial_set, review, audit \
             FROM terminals WHERE machine_guid=?1",
            params![a11::util::guid_text_to_blob(&a.machine_guid)],
            |r| {
                use a11::rusqlite::types::Value;
                let uuid: Value = r.get(1)?;
                let cpu: Value = r.get(3)?;
                Ok((
                    r.get(0)?, a11::util::guid_hex_from_value(&uuid), r.get(2)?,
                    a11::util::cpu_hex_from_value(&cpu),
                    r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?,
                ))
            },
        )
        .ok();

    if let Some((tid, old_uuid, old_sn, old_cpu, old_macs, old_disks, review, old_audit)) = hit {
        let stored = a11::terminal::Anchors::new("", &old_uuid, &old_sn, &old_cpu, &old_macs, &old_disks);
        let changes = a11::terminal::anchor_changes(&stored, &a);
        let new_review = if changes.is_empty() { review } else { 1 };
        let event = if changes.is_empty() {
            serde_json::json!({"type":"seed_refresh","at":at,"by":by})
        } else {
            serde_json::json!({
                "type": "seed_anchor_change", "at": at, "by": by, "changes": changes,
                "old": {"system_uuid":old_uuid,"terminal_sn":old_sn,"cpu":old_cpu,
                        "mac_set":old_macs,"disk_serial_set":old_disks},
                "new": {"system_uuid":a.system_uuid,"terminal_sn":a.terminal_sn,"cpu":a.cpu,
                        "mac_set":a.mac_set,"disk_serial_set":a.disk_serial_set}
            })
        };
        conn.execute(
            "UPDATE terminals SET cpu_model=?1, brand_model=?2, terminal_kind=?3, memory=?4, gpu=?5, \
             disk_capacity=?6, os_version=?7, os_install_time=?8, monitors=?9, \
             review=?10, last_hello=?11, audit=?12 WHERE id=?13",
            params![
                d.cpu_model.trim(), check.0, check.1, check.2, check.3, check.4, check.5, check.6, check.7,
                new_review, at_i64, push_audit(&old_audit, event), tid,
            ],
        )?;
        return Ok(Some(if changes.is_empty() {
            format!("本机设备已刷新（无锚点变化，来源={by}）：{}", a.machine_guid)
        } else {
            format!(
                "本机设备已更新：锚点变化 {:?}，已标记待核实（权限不变，来源={by}）",
                changes
            )
        }));
    }

    // ---- 路径二：MachineGuid 不中但锚点吻合 = 同机重装，沿用记录 ----
    let mut stmt = conn.prepare(
        "SELECT id, machine_guid, system_uuid, terminal_sn, cpu, mac_set, disk_serial_set, audit \
         FROM terminals WHERE status<>'builtin'",
    )?;
    let candidates: Vec<(i64, String, String, String, String, String, String, String)> = stmt
        .query_map([], |r| {
            use a11::rusqlite::types::Value;
            let guid: Value = r.get(1)?;
            let uuid: Value = r.get(2)?;
            let cpu: Value = r.get(4)?;
            Ok((
                r.get(0)?, a11::util::guid_hex_from_value(&guid),
                a11::util::guid_hex_from_value(&uuid), r.get(3)?,
                a11::util::cpu_hex_from_value(&cpu),
                r.get(5)?, r.get(6)?, r.get(7)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    for (tid, old_guid, old_uuid, old_sn, old_cpu, old_macs, old_disks, old_audit) in candidates {
        let stored = a11::terminal::Anchors::new("", &old_uuid, &old_sn, &old_cpu, &old_macs, &old_disks);
        if !a11::terminal::anchors_likely_same(&stored, &a) {
            continue;
        }
        let event = serde_json::json!({
            "type": "seed_machine_guid_changed", "at": at, "by": by,
            "old_guid": old_guid, "new_guid": a.machine_guid,
        });
        conn.execute(
            "UPDATE terminals SET machine_guid=?1, system_uuid=?2, terminal_sn=?3, cpu=?4, \
             mac_set=?5, disk_serial_set=?6, cpu_model=?7, brand_model=?8, terminal_kind=?9, memory=?10, \
             gpu=?11, disk_capacity=?12, os_version=?13, os_install_time=?14, monitors=?15, \
             review=1, last_hello=?16, audit=?17 WHERE id=?18",
            params![
                a11::util::guid_text_to_blob(&a.machine_guid),
                a11::util::guid_text_to_blob(&a.system_uuid),
                a.terminal_sn, a11::util::cpu_hex_to_i64(&a.cpu),
                a.mac_set, a.disk_serial_set, d.cpu_model.trim(),
                check.0, check.1, check.2, check.3, check.4, check.5, check.6, check.7,
                at_i64, push_audit(&old_audit, event), tid,
            ],
        )?;
        return Ok(Some(format!(
            "本机设备已更新（MachineGuid 变化，按同机沿用原记录，待核实，来源={by}）：{old_guid} → {}",
            a.machine_guid
        )));
    }

    // ---- 路径三：全新设备，建 confirmed 记录 ----
    let id = ids.next_id(IdKind::Terminal).as_i64();
    let audit = serde_json::json!({"type":"seed_local","at":at,"by":by}).to_string();
    conn.execute(
        "INSERT INTO terminals \
         (id, machine_guid, system_uuid, terminal_sn, cpu, mac_set, disk_serial_set, cpu_model, \
          brand_model, terminal_kind, memory, gpu, disk_capacity, os_version, os_install_time, \
          monitors, status, review, first_seen, last_hello, audit) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
        params![
            id,
            a11::util::guid_text_to_blob(&a.machine_guid),
            a11::util::guid_text_to_blob(&a.system_uuid),
            a.terminal_sn,
            a11::util::cpu_hex_to_i64(&a.cpu),
            a.mac_set,
            a.disk_serial_set,
            d.cpu_model.trim(),
            check.0,
            check.1,
            check.2,
            check.3,
            check.4,
            check.5,
            check.6,
            check.7,
            a11::terminal::STATUS_CONFIRMED,
            0,
            at_i64,
            at_i64,
            audit,
        ],
    )?;
    Ok(Some(format!("本机设备已补录（confirmed，来源={by}）：{}", a.machine_guid)))
}

/// 把旧库里仍以 TEXT 保存的 `os_install_time` / `first_seen` / `last_hello`
/// 一次性换算成 DateTime 内部 i64。SQLite 动态 typing，列声明无需 ALTER。
/// 由盘古在打开/刷新台账时调用；服务端只读兼容由 `datetime_i64_from_row` 兜底。
pub fn migrate_terminal_times(conn: &Connection) -> Result<usize> {
    use a11::rusqlite::types::Value;
    let mut stmt = conn.prepare(
        "SELECT id, os_install_time, first_seen, last_hello FROM terminals",
    )?;
    let rows: Vec<(i64, Value, Value, Value)> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    let mut changed = 0usize;
    for (id, install, first, last) in rows {
        let install_i = a11::util::datetime_i64_from_value(&install);
        let first_i = a11::util::datetime_i64_from_value(&first);
        let last_i = a11::util::datetime_i64_from_value(&last);
        if !matches!(install, Value::Integer(_))
            || !matches!(first, Value::Integer(_))
            || !matches!(last, Value::Integer(_))
        {
            conn.execute(
                "UPDATE terminals SET os_install_time=?1, first_seen=?2, last_hello=?3 WHERE id=?4",
                params![install_i, first_i, last_i, id],
            )?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// 把旧库里仍以 TEXT 保存的 `cpu`（16 位 ProcessorId hex）转成 i64 位模式压缩存储。
/// SQLite 动态 typing，列声明已是 INTEGER，只需逐行写回整数值。与 migrate_terminal_times
/// 一样由盘古在打开/刷新台账时调用；服务端读取侧用 `cpu_hex_from_value` 兼容未迁移的旧库。
pub fn migrate_terminal_cpu(conn: &Connection) -> Result<usize> {
    use a11::rusqlite::types::Value;
    let mut stmt = conn.prepare("SELECT id, cpu FROM terminals")?;
    let rows: Vec<(i64, Value)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    let mut changed = 0usize;
    for (id, cpu) in rows {
        if !matches!(cpu, Value::Integer(_)) {
            conn.execute(
                "UPDATE terminals SET cpu=?1 WHERE id=?2",
                params![a11::util::cpu_hex_to_i64(&a11::util::cpu_hex_from_value(&cpu)), id],
            )?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// 把旧库里仍以 TEXT 保存的 `machine_guid` / `system_uuid`（36 位连字符 UUID）
/// 转成 BLOB(16) 压缩存储。SQLite 动态 typing，列声明无需 ALTER，逐行写回即可。
/// 与 `migrate_terminal_times` / `migrate_terminal_cpu` 一样由盘古在打开/刷新台账时调用；
/// 读取侧（`guid_hex_from_value`）兼容未迁移的旧库。
pub fn migrate_terminal_guids(conn: &Connection) -> Result<usize> {
    use a11::rusqlite::types::Value;
    let mut stmt = conn.prepare("SELECT id, machine_guid, system_uuid FROM terminals")?;
    let rows: Vec<(i64, Value, Value)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    let mut changed = 0usize;
    for (id, guid, uuid) in rows {
        let guid_blob = a11::util::guid_text_to_blob(&a11::util::guid_hex_from_value(&guid));
        let uuid_blob = a11::util::guid_text_to_blob(&a11::util::guid_hex_from_value(&uuid));
        if !matches!(guid, Value::Blob(_)) || !matches!(uuid, Value::Blob(_)) {
            conn.execute(
                "UPDATE terminals SET machine_guid=?1, system_uuid=?2 WHERE id=?3",
                params![guid_blob, uuid_blob, id],
            )?;
            changed += 1;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_from_chassis_maps_smbios_codes() {
        // 笔记本：便携 / 笔记本 / 平板 / 可翻转 / 可拆卸
        for code in [8, 9, 10, 14, 30, 31, 32] {
            assert_eq!(kind_from_chassis(&code.to_string()), "笔记本", "code={code}");
        }
        // 台式机：桌面 / 矮式 / pizza box / 迷你塔 / 塔式 / 节省空间 / lunch box / 密封机箱 / 一体机
        for code in [3, 4, 5, 6, 7, 13, 15, 16, 24] {
            assert_eq!(kind_from_chassis(&code.to_string()), "台式机", "code={code}");
        }
        // 服务器机架/刀片/扩展机箱由其它表格统计 → 留空
        for code in [17, 18, 19, 20, 21, 22, 23, 25, 26, 27, 28, 29, 33, 34] {
            assert!(kind_from_chassis(&code.to_string()).is_empty(), "code={code}");
        }
        // 未知 / 手持 / 扩展坞 / 虚拟机 / 非法 / 空 → 留空
        for raw in ["", "1", "2", "11", "12", "35", "36", "0", "-1", "abc"] {
            let got = kind_from_chassis(raw);
            assert!(got.is_empty(), "raw={raw} got={got}");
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
    fn parse_kv_chassis_becomes_chinese_kind() {
        let mut d = LocalTerminal::default();
        parse_kv("chassis=13\n", &mut d); // 一体机 → 台式机
        assert_eq!(d.terminal_kind, "台式机");
        parse_kv("chassis=10\n", &mut d);
        assert_eq!(d.terminal_kind, "笔记本");
        parse_kv("chassis=\n", &mut d);
        assert!(d.terminal_kind.is_empty());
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

    fn test_conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE terminals (\
             id INTEGER PRIMARY KEY, machine_guid BLOB, system_uuid BLOB, terminal_sn TEXT, \
             cpu INTEGER, mac_set TEXT, disk_serial_set TEXT, cpu_model TEXT, \
             brand_model TEXT, terminal_kind TEXT, \
             memory TEXT, gpu TEXT, disk_capacity TEXT, os_version TEXT, os_install_time INTEGER, \
             monitors TEXT, status TEXT, review INTEGER, first_seen INTEGER, last_hello INTEGER, audit TEXT)",
        )
        .unwrap();
        c
    }

    fn dev(guid: &str, uuid: &str, sn: &str, cpu: &str) -> LocalTerminal {
        LocalTerminal {
            machine_guid: guid.into(),
            system_uuid: uuid.into(),
            terminal_sn: sn.into(),
            cpu: cpu.into(),
            brand_model: "ACME Box".into(),
            memory: "16GB".into(),
            ..Default::default()
        }
    }

    #[test]
    fn seed_then_refresh_updates_check_fields_without_duplicate() {
        let c = test_conn();
        let mut ids = BeijingTimeId::new(0);
        let d = dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "sn-1", "0000000000000001");
        assert!(seed_local_terminal_with(&c, &mut ids, "test", &d)
            .unwrap()
            .is_some());
        let mut d2 = d.clone();
        d2.memory = "32GB".into();
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &d2)
            .unwrap()
            .unwrap();
        assert!(msg.contains("刷新"), "{msg}");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let (mem, review, audit): (String, i64, String) = c
            .query_row("SELECT memory, review, audit FROM terminals", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(mem, "32GB");
        assert_eq!(review, 0);
        assert!(audit.contains("seed_refresh"), "{audit}");
    }

    #[test]
    fn anchor_change_marks_review_and_keeps_old_anchor() {
        let c = test_conn();
        let mut ids = BeijingTimeId::new(0);
        let d = dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "sn-1", "0000000000000001");
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let mut d2 = d.clone();
        d2.cpu = "00000000000000FF".into();
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &d2)
            .unwrap()
            .unwrap();
        assert!(msg.contains("待核实"), "{msg}");
        let (cpu, review, audit): (String, i64, String) = c
            .query_row("SELECT cpu, review, audit FROM terminals", [], |r| {
                let cpu: a11::rusqlite::types::Value = r.get(0)?;
                Ok((a11::util::cpu_hex_from_value(&cpu), r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(cpu, "0000000000000001", "锚点变化不覆盖旧值");
        assert_eq!(review, 1);
        assert!(audit.contains("seed_anchor_change"), "{audit}");
    }

    #[test]
    fn changed_guid_same_machine_reuses_row() {
        let c = test_conn();
        let mut ids = BeijingTimeId::new(0);
        let d = dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "sn-1", "0000000000000001");
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let d2 = dev("22222222-2222-2222-2222-222222222222", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "sn-1", "0000000000000001");
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &d2)
            .unwrap()
            .unwrap();
        assert!(msg.contains("MachineGuid 变化"), "{msg}");
        let (n, guid, review): (i64, String, i64) = c
            .query_row(
                "SELECT COUNT(*), MAX(machine_guid), MAX(review) FROM terminals",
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
        assert_eq!(review, 1);
    }

    #[test]
    fn different_machine_inserts_new_row() {
        let c = test_conn();
        let mut ids = BeijingTimeId::new(0);
        seed_local_terminal_with(&c, &mut ids, "test", &dev("11111111-1111-1111-1111-111111111111", "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "sn-1", "0000000000000001")).unwrap();
        let msg = seed_local_terminal_with(&c, &mut ids, "test", &dev("33333333-3333-3333-3333-333333333333", "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", "sn-3", "0000000000000003"))
            .unwrap()
            .unwrap();
        assert!(msg.contains("补录"), "{msg}");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        let rows = list_terminals(&c).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.status == "confirmed" && !r.review));
    }

    #[test]
    fn time_columns_store_internal_i64() {
        let c = test_conn();
        let mut ids = BeijingTimeId::new(0);
        seed_local_terminal_with(&c, &mut ids, "test", &dev(
            "11111111-1111-1111-1111-111111111111",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "sn-1",
            "0000000000000001",
        ))
        .unwrap();
        // typeof 返回文本，这里验证三列都已是整数存储，且值可用作 i64。
        let types: (String, String, String) = c
            .query_row(
                "SELECT typeof(os_install_time), typeof(first_seen), typeof(last_hello) FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(types, ("integer".into(), "integer".into(), "integer".into()));
        let (install, first, last): (i64, i64, i64) = c
            .query_row(
                "SELECT os_install_time, first_seen, last_hello FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(install >= 0 && first > 0 && last > 0);
    }

    #[test]
    fn migrate_legacy_text_times_to_i64() {
        let c = test_conn();
        c.execute(
            "INSERT INTO terminals (id, machine_guid, brand_model, status, review, os_install_time, first_seen, last_hello) \
             VALUES (1, 'g', '', 'confirmed', 0, '2026-01-01 12:00:00', '2026-01-02 12:00:00', '2026-01-03 12:00:00')",
            [],
        )
        .unwrap();
        assert_eq!(migrate_terminal_times(&c).unwrap(), 1);
        let types: (String, String, String) = c
            .query_row(
                "SELECT typeof(os_install_time), typeof(first_seen), typeof(last_hello) FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(types, ("integer".into(), "integer".into(), "integer".into()));
        let rows = list_terminals(&c).unwrap();
        assert_eq!(a11::util::datetime_text(rows[0].first_seen), "2026-01-02 12:00:00");
    }

    #[test]
    fn cpu_stored_as_i64_and_cpu_model_persisted() {
        let c = test_conn();
        let mut ids = BeijingTimeId::new(0);
        let mut d = dev(
            "11111111-1111-1111-1111-111111111111",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            "sn-1",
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
        assert_eq!(a11::util::cpu_i64_to_hex(stored), "BFEBFBFF000306C3");
    }

    #[test]
    fn migrate_legacy_text_cpu_to_i64() {
        let c = test_conn();
        // 旧库把 ProcessorId 存成 TEXT。
        c.execute(
            "INSERT INTO terminals (id, machine_guid, cpu, status, review) \
             VALUES (1, 'g', 'BFEBFBFF000306C3', 'confirmed', 0)",
            [],
        )
        .unwrap();
        assert_eq!(migrate_terminal_cpu(&c).unwrap(), 1);
        // 迁移后是整数，且读回 hex 一致；再迁移一次幂等返回 0。
        let ty: String = c
            .query_row("SELECT typeof(cpu) FROM terminals", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ty, "integer");
        let stored: i64 = c.query_row("SELECT cpu FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(a11::util::cpu_i64_to_hex(stored), "BFEBFBFF000306C3");
        assert_eq!(migrate_terminal_cpu(&c).unwrap(), 0);
    }

    #[test]
    fn guids_stored_as_blob_and_roundtrip_via_list() {
        let c = test_conn();
        let mut ids = BeijingTimeId::new(0);
        let d = dev(
            "0ea3ea04-b02a-4155-a749-0e34802eca66",
            "abcdef01-2222-3333-4444-555566667777",
            "sn-1",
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
        assert_eq!(rows[0].machine_guid, d.machine_guid);
        // 再次补录（同 guid）应命中路径一，不重复建行。
        seed_local_terminal_with(&c, &mut ids, "test", &d).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn migrate_legacy_text_guids_to_blob() {
        let c = test_conn();
        // 旧库把两个 GUID 存成 36 位 TEXT。
        c.execute(
            "INSERT INTO terminals (id, machine_guid, system_uuid, brand_model, status, review) \
             VALUES (1, '0EA3EA04-B02A-4155-A749-0E34802ECA66', 'ABCDEF01-2222-3333-4444-555566667777', 'ACME Box', 'confirmed', 0)",
            [],
        )
        .unwrap();
        assert_eq!(migrate_terminal_guids(&c).unwrap(), 1);
        let (gt, ut): (String, String) = c
            .query_row(
                "SELECT typeof(machine_guid), typeof(system_uuid) FROM terminals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((gt.as_str(), ut.as_str()), ("blob", "blob"));
        let rows = list_terminals(&c).unwrap();
        assert_eq!(rows[0].machine_guid, "0ea3ea04-b02a-4155-a749-0e34802eca66");
        // 幂等：再迁移一次返回 0。
        assert_eq!(migrate_terminal_guids(&c).unwrap(), 0);
    }
}
