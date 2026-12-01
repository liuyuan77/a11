//! 设备认定（设备线①）：指纹规范化与锚点比对纯逻辑。
//!
//! 资产核对模型（用户 2026-11-28 定调）三层：
//! - **主锚点**（认定依据，软件重装不动或变化即重装信号）：
//!   MachineGuid / System UUID / 设备SN / CPU / MAC 集 / 硬盘序列号集
//! - **资产核对字段**（变化只记审计不动作）：品牌型号 / 设备形态 / 内存 /
//!   显卡 / 硬盘容量 / 操作系统版本 / 系统安装时间
//! - **软件辅助项**（永不参与认定）：显示器（读取不稳定，仅设备统计参考）
//!
//! 状态机（`terminal_hello`）：
//! - MachineGuid 命中 = 正常（核对字段变化记审计，锚点变化置待核实）
//! - MachineGuid 不中但锚点吻合 = 同机待核实（重装系统，权限不衰减）
//! - 锚点大面积不吻合 = 新设备（pending，兜底权限）
//! **异常不自动断权，处理权在 IT**：review 只是标记，confirmed 权限保持。

/// 兜底设备 id（IdKind::Terminal = 0x0001 + time 位全 0），
/// 与 PANGU（User:0）同构的系统内置记录，全库一条、不属任何人。
pub const TERMINAL_FALLBACK_ID: i64 = 1i64 << 48; // 281474976710656

// ---- state 位图（terminals.state，机器产生的设备身份/信任状态）----
/// bit0：核实异常（原 `review`），锚点漂移时置位；只标记，权限不衰减。
pub const STATE_ABNORMAL: i64 = 1 << 0;
/// bit1：软件 ID 变化存疑（`os_install_time` 变化 = 系统重装）；仅报警，不封号。
pub const STATE_SOFT_ID_CHANGED: i64 = 1 << 1;
/// bit2：无终端 ID / 待核实 —— 唯一拦截离线的位（MachineGuid 缺失回落 Terminal:0）。
pub const STATE_NO_TERMINAL: i64 = 1 << 2;

// ---- edit_mask 位图（terminals.edit_mask，资产字段人工「改+确认」进度）----
/// 0 = 未确认（计算机语义 0=假），1 = 已确认；整值 0 = 全部未确认。
pub const EDIT_NO: i64 = 1 << 0;            // 序号
pub const EDIT_ASSET_NO: i64 = 1 << 1;      // 固定资产编号
pub const EDIT_CPU_MODEL: i64 = 1 << 2;     // cpu_model
pub const EDIT_OS_VERSION: i64 = 1 << 3;    // os_version
pub const EDIT_OS_INSTALL_TIME: i64 = 1 << 4; // os_install_time
pub const EDIT_BRAND_MODEL: i64 = 1 << 5;   // brand_model

// ---- 协议兼容常量（TerminalAck.status 仍用字符串，服务端按新逻辑填值）----
/// 兜底记录（Terminal:0，无真实终端 ID）——离线拦截。
pub const STATUS_BUILTIN: &str = "builtin";
/// 已认定真实终端（有 id）——可离线。新设备登记即分配 id，故直接为该状态。
pub const STATUS_CONFIRMED: &str = "confirmed";
/// 兼容保留：旧协议里新设备的待核实态；新逻辑以 id 为中心，登记即有 id。
pub const STATUS_PENDING: &str = "pending";

// ---- 终端形态：库内存 SMBIOS ChassisTypes 原始数字，展示时换算中文设备名 ----
/// 未知/不统计的设备形态（服务器、虚拟机、取不到机箱类型等）。
pub const TERMINAL_KIND_UNKNOWN: i64 = 0;

/// SMBIOS ChassisTypes → 中文设备名；只分笔记本/台式机，一体机归台式机。
pub fn terminal_kind_text(code: i64) -> &'static str {
    match code {
        8 | 9 | 10 | 14 | 30 | 31 | 32 => "笔记本",
        3 | 4 | 5 | 6 | 7 | 13 | 15 | 16 | 24 => "台式机",
        _ => "",
    }
}

/// 兼容旧采集文件的中文设备名 → 数字代码（取同类代表值，仅供过渡解析）。
pub fn terminal_kind_code_from_text(text: &str) -> i64 {
    match text.trim() {
        "笔记本" => 10,
        "台式机" => 3,
        _ => TERMINAL_KIND_UNKNOWN,
    }
}

/// 由 state 位图判定是否允许离线：无终端 ID（bit2）拦截，其余放行。
pub fn offline_allowed(state: i64) -> bool {
    state & STATE_NO_TERMINAL == 0
}

/// 从旧的锚点变化布尔量构造 state 的 bit0（核实异常）。
pub fn state_with_abnormal(state: i64, abnormal: bool) -> i64 {
    if abnormal {
        state | STATE_ABNORMAL
    } else {
        state & !STATE_ABNORMAL
    }
}

/// os_install_time 变化 → 置 state bit1（软件 ID 变化存疑）。
pub fn state_mark_soft_id_changed(state: i64) -> i64 {
    state | STATE_SOFT_ID_CHANGED
}

// ============================================================
// 指纹规范化
// ============================================================

/// GUID / UUID 规范化：小写去空格；占位值（全 0 / 全 F / 哨兵）一律视为空。
///
/// 采集端已把无效 UUID 归一为 nil；这里再兜底一次全 0 / 全 F / 哨兵形态，
/// 防止旧客户端直接传字符串。大小写不敏感（Windows 注册表常见大写）。
pub fn normalize_guid(s: &str) -> String {
    let t = s.trim().to_lowercase();
    if t.is_empty() {
        return String::new();
    }
    let hex: String = t.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return String::new(); // 非标准 UUID 形态，视为缺失
    }
    if hex.chars().all(|c| c == '0') || hex.chars().all(|c| c == 'f') {
        return String::new();
    }
    if t == "03000200-0400-0500-0006-000700080009" {
        return String::new(); // SMBIOS 哨兵值
    }
    t
}

/// 序列号规范化：大写去空格（MAC / 硬盘 SN / 设备SN 比对用）。
pub fn normalize_serial(s: &str) -> String {
    s.trim().to_uppercase()
}

/// 显示器使用情况枚举（monitors.usage）：0=未填，1=在用，2=报废。
pub const MONITOR_USAGE_IN_USE: i64 = 1;
pub const MONITOR_USAGE_SCRAPPED: i64 = 2;

/// 识别 MAC 上报文本里的无线前缀，返回 `(net_type, 去掉前缀的 MAC 文本)`。
/// `wifi`/`wireless` 含十六进制字符 `f`/`e`，必须先剥前缀再压 i64，
/// 否则会被误当成 MAC 的一部分导致 12 位校验失败。
pub fn mac_net_type_and_text(text: &str) -> (i64, &str) {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("无线") {
        return (1, rest.trim());
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("wireless") {
        return (1, t[8..].trim());
    }
    if lower.starts_with("wifi") {
        return (1, t[4..].trim());
    }
    (0, t)
}

/// MAC 列表规范化：统一 `AA-BB-CC-DD-EE-FF` 大写形态，排序去重，逗号连接。
/// 客户端可能传 `:` 或 `-` 分隔、带大小写、带无线前缀；不足/超过 6 字节的项丢弃。
pub fn normalize_macs(items: &[String]) -> String {
    let mut out: Vec<String> = items
        .iter()
        .filter_map(|s| {
            let (_, clean) = mac_net_type_and_text(s);
            let digits: Vec<char> = clean
                .chars()
                .filter(|c| c.is_ascii_hexdigit())
                .map(|c| c.to_ascii_uppercase())
                .collect();
            if digits.len() != 12 {
                return None;
            }
            Some(format!(
                "{}{}-{}{}-{}{}-{}{}-{}{}-{}{}",
                digits[0], digits[1], digits[2], digits[3], digits[4], digits[5],
                digits[6], digits[7], digits[8], digits[9], digits[10], digits[11]
            ))
        })
        .collect();
    out.sort();
    out.dedup();
    out.join(",")
}

/// i64 列表 → 指纹规范串：按数值升序去重，十进制逗号连接（0 视为未填丢弃）。
/// 上报侧与读库侧共用，保证指纹比对在 i64 层面同口径。
pub fn normalize_i64_values(values: &[i64]) -> String {
    let mut vals: Vec<i64> = values.iter().copied().filter(|v| *v != 0).collect();
    vals.sort_unstable();
    vals.dedup();
    vals.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(",")
}

/// MAC 列表 → i64 指纹规范串：每条压成 48 位 i64，按数值升序去重，十进制逗号连接。
/// 指纹比对在 i64 层面进行（库内存 i64，上报文本也压 i64），不受分隔符/大小写/前缀影响。
pub fn normalize_macs_i64(items: &[String]) -> String {
    let vals: Vec<i64> = items
        .iter()
        .map(|s| {
            let (_, clean) = mac_net_type_and_text(s);
            crate::util::mac_text_to_i64(clean)
        })
        .collect();
    normalize_i64_values(&vals)
}

/// 序列号集合规范化：大写排序去重，逗号连接。
pub fn normalize_serials(items: &[String]) -> String {
    let mut out: Vec<String> = items
        .iter()
        .map(|s| normalize_serial(s))
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out.join(",")
}

// ============================================================
// 锚点比对
// ============================================================

/// 已入库（或新上报）的六条主锚点（已规范化）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Anchors {
    pub machine_guid: String,
    pub system_uuid: String,
    pub terminal_sn: String,
    pub cpu: String,
    pub mac_set: String,
    pub disk_serial_set: String,
}

impl Anchors {
    /// 各字段先规范化再存入；集合字段按逗号拆分后逐项规范化。
    pub fn new(
        machine_guid: &str,
        system_uuid: &str,
        terminal_sn: &str,
        cpu: &str,
        mac_set: &str,
        disk_serial_set: &str,
    ) -> Self {
        let list = |s: &str| -> Vec<String> {
            s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
        };
        Self {
            machine_guid: normalize_guid(machine_guid),
            system_uuid: normalize_guid(system_uuid),
            terminal_sn: normalize_serial(terminal_sn),
            cpu: cpu.trim().to_string(),
            // MAC 指纹存 i64 规范串，比对在 i64 层进行（非文本形态）。
            mac_set: normalize_macs_i64(&list(mac_set)),
            disk_serial_set: normalize_serials(&list(disk_serial_set)),
        }
    }

    /// 除 MachineGuid 外的锚点是否非空可用（兜底判断质量用）
    fn is_blank(s: &str) -> bool {
        s.trim().is_empty()
    }
}

/// 锚点差异清单：stored（库内）与 fp（本次上报）不一致的主锚点字段名。
///
/// `machine_guid` 只在重装路径比较（Known 路径 MachineGuid 必然相等）。
pub fn anchor_changes(stored: &Anchors, fp: &Anchors) -> Vec<&'static str> {
    let mut out = Vec::new();
    if !Anchors::is_blank(&stored.system_uuid)
        && !Anchors::is_blank(&fp.system_uuid)
        && stored.system_uuid != fp.system_uuid
    {
        out.push("system_uuid");
    }
    if !Anchors::is_blank(&stored.terminal_sn)
        && !Anchors::is_blank(&fp.terminal_sn)
        && stored.terminal_sn != fp.terminal_sn
    {
        out.push("terminal_sn");
    }
    if !Anchors::is_blank(&stored.cpu) && !Anchors::is_blank(&fp.cpu) && stored.cpu != fp.cpu {
        out.push("cpu");
    }
    if !Anchors::is_blank(&stored.mac_set)
        && !Anchors::is_blank(&fp.mac_set)
        && stored.mac_set != fp.mac_set
    {
        out.push("mac_set");
    }
    if !Anchors::is_blank(&stored.disk_serial_set)
        && !Anchors::is_blank(&fp.disk_serial_set)
        && stored.disk_serial_set != fp.disk_serial_set
    {
        out.push("disk_serial_set");
    }
    out
}

/// MachineGuid 之外：两份锚点是否「同一台机器」。
///
/// 规则（用户定调：锚点吻合 = 同机待核实，权限不衰减）：
/// - **强匹配**：System UUID 相等 或 设备SN 相等（二者重装都不变）
/// - **弱匹配**：CPU / MAC 集 / 硬盘序列号集中 ≥ 2 项吻合
/// 空（未采集到）的项不参与比对，避免误判。
pub fn anchors_likely_same(stored: &Anchors, fp: &Anchors) -> bool {
    if !Anchors::is_blank(&stored.system_uuid)
        && !Anchors::is_blank(&fp.system_uuid)
        && stored.system_uuid == fp.system_uuid
    {
        return true;
    }
    if !Anchors::is_blank(&stored.terminal_sn)
        && !Anchors::is_blank(&fp.terminal_sn)
        && stored.terminal_sn == fp.terminal_sn
    {
        return true;
    }
    let mut weak = 0;
    if !Anchors::is_blank(&stored.cpu)
        && !Anchors::is_blank(&fp.cpu)
        && stored.cpu == fp.cpu
    {
        weak += 1;
    }
    if !Anchors::is_blank(&stored.mac_set)
        && !Anchors::is_blank(&fp.mac_set)
        && stored.mac_set == fp.mac_set
    {
        weak += 1;
    }
    if !Anchors::is_blank(&stored.disk_serial_set)
        && !Anchors::is_blank(&fp.disk_serial_set)
        && stored.disk_serial_set == fp.disk_serial_set
    {
        weak += 1;
    }
    weak >= 2
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    const UUID_A: &str = "a1b2c3d4-e5f6-4a5b-8c9d-0e1f2a3b4c5d";
    const UUID_A_UP: &str = "A1B2C3D4-E5F6-4A5B-8C9D-0E1F2A3B4C5D";

    #[test]
    fn normalize_guid_rules() {
        assert_eq!(normalize_guid(UUID_A_UP), UUID_A);
        assert_eq!(normalize_guid(&format!("  {} ", UUID_A)), UUID_A);
        assert_eq!(normalize_guid(""), ""); // 空 → 缺失（走兜底）
        assert_eq!(normalize_guid("00000000-0000-0000-0000-000000000000"), "");
        assert_eq!(normalize_guid("not-a-uuid"), "");
        assert_eq!(normalize_guid("03000200-0400-0500-0006-000700080009"), "");
    }

    #[test]
    fn normalize_macs_rules() {
        assert_eq!(
            normalize_macs(&["aa:bb:cc:dd:ee:ff".into(), "11-22-33-44-55-66".into()]),
            "11-22-33-44-55-66,AA-BB-CC-DD-EE-FF"
        );
        // 重复去重
        assert_eq!(
            normalize_macs(&["AA-BB-CC-DD-EE-FF".into(), "aa:bb:cc:dd:ee:ff".into()]),
            "AA-BB-CC-DD-EE-FF"
        );
        // 残缺项丢弃
        assert_eq!(normalize_macs(&["AA-BB-CC".into()]), "");
        assert_eq!(normalize_macs(&[]), "");
    }

    #[test]
    fn normalize_macs_i64_rules() {
        // i64 规范串：按数值升序（不是文本序），十进制逗号连接，大小写/分隔符/前缀无关。
        let a = normalize_macs_i64(&["aa:bb:cc:dd:ee:ff".into(), "11-22-33-44-55-66".into()]);
        assert_eq!(a, "18838586676582,187723572702975"); // 0x1122... < 0xAABB...
        assert_eq!(
            normalize_macs_i64(&["AA-BB-CC-DD-EE-FF".into(), "aa:bb:cc:dd:ee:ff".into()]),
            "187723572702975"
        );
        // 无线前缀不影响 i64 指纹（前缀不参与压值）。
        assert_eq!(
            normalize_macs_i64(&["AA-BB-CC-DD-EE-FF".into(), "无线AA-BB-CC-DD-EE-FF".into()]),
            "187723572702975"
        );
        assert_eq!(normalize_macs_i64(&["AA-BB-CC".into()]), "");
        // 与库内 load_terminal_macs 同口径：Anchors 两侧都是 i64 串。
        let s = Anchors::new("g", "u", "sn", "cpu", "AA-BB-CC-DD-EE-FF", "");
        let f = Anchors::new("g", "u", "sn", "cpu", "aa:bb:cc:dd:ee:ff", "");
        assert_eq!(s.mac_set, f.mac_set);
    }

    #[test]
    fn normalize_serials_rules() {
        assert_eq!(
            normalize_serials(&[" s1n ".into(), "S2N".into(), "s1n".into()]),
            "S1N,S2N"
        );
    }

    #[test]
    fn anchor_changes_detected() {
        let stored = Anchors::new("g1", UUID_A, "SN1", "i5-5200U", "AA-BB-CC-DD-EE-FF", "DSK1");
        let same = Anchors::new("g1", UUID_A_UP, "sn1", "i5-5200U", "aa:bb:cc:dd:ee:ff", "dsk1");
        assert!(anchor_changes(&stored, &same).is_empty()); // 大小写差异不算变化

        let diff = Anchors::new("g1", UUID_A, "SN9", "i7-12700K", "AA-BB-CC-DD-EE-FF", "DSK1");
        assert_eq!(anchor_changes(&stored, &diff), vec!["terminal_sn", "cpu"]);
    }

    #[test]
    fn anchors_likely_same_rules() {
        // 强匹配：System UUID 相等
        let s = Anchors::new("g1", UUID_A, "SN1", "cpuA", "AA-BB-CC-DD-EE-FF", "D1");
        let f = Anchors::new("g2", UUID_A, "SN2", "cpuB", "11-22-33-44-55-66", "D2");
        assert!(anchors_likely_same(&s, &f));

        // 强匹配：设备SN 相等
        let f = Anchors::new("g2", "", "sn1", "cpuB", "11-22-33-44-55-66", "D2");
        assert!(anchors_likely_same(&s, &f));

        // 弱匹配：cpu + mac 两项吻合
        let f = Anchors::new("g2", "", "SN2", "cpuA", "aa:bb:cc:dd:ee:ff", "D2");
        assert!(anchors_likely_same(&s, &f));

        // 单项弱匹配不足
        let f = Anchors::new("g2", "", "SN2", "cpuA", "11-22-33-44-55-66", "D2");
        assert!(!anchors_likely_same(&s, &f));

        // 全空锚点不误判
        let blank = Anchors::default();
        assert!(!anchors_likely_same(&s, &blank));
        assert!(!anchors_likely_same(&blank, &blank));
    }

    #[test]
    fn fallback_id_encoding() {
        // Terminal:0 = kind 0x0001 + time 0
        use crate::model::{Id, IdKind};
        use crate::util::to_wire;
        let raw = 1i64 << 48;
        let id = Id::<0>::from_raw(raw);
        assert_eq!(id.kind(), Some(IdKind::Terminal));
        assert_eq!(id.time_bits(), 0);
        assert_eq!(to_wire(raw), "281474976710656");
    }
}
