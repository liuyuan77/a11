//! IT 终端确认流程：流程草稿解析 → 24 列字段 → 保存本机 IT 库 → 暂存上传 Delta。
//! 从 it_owner 下沉到 a11-core，A11桌面网页版编辑器（第三列表单）独占使用同一份实现。
//!
//! IT 网页版编辑：处理 collector 流程单 → 修改并保存到本地 24 列 IT 源库 → 生成待上传 Delta。
//!
//! 定位（2026-12-19 定调，2026-12-24 独立 GUI 弃用后口径）：
//! - collector 只采集并把流程发给 **IT 资源拥有人**；开天期 owner = PANGU(11)。
//! - A11桌面在该 owner 下用网页表单编辑流程单；IT 人员是"修改并保存"的执行者。
//! - 保存落在 IT 资源目录 `a11_it.db`（完整 24 列 terminals），**不立即联网**。
//! - Delta 先暂存为 `a11_it_flow_pending.json`，A11桌面点"上传"时才发给服务器。

use anyhow::{anyhow, Context, Result};
use crate::model::{ChangeOp, Delta, RawChange};
use crate::rusqlite::Connection;
use crate::util::guid_text_to_blob;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 完整 24 列 `terminals` 列序（与 `a11-core/schema.rs::IDENTITY_SCHEMA` 一致）。
pub const TERMINAL_COLUMNS: &[&str] = &[
    "id",
    "machine_guid",
    "system_uuid",
    "cpu",
    "cpu_model",
    "brand_model",
    "terminal_kind",
    "memory",
    "gpu",
    "os_version",
    "os_install_time",
    "no",
    "asset_no",
    "owner",
    "owner_suffix",
    "security_level",
    "usage",
    "location",
    "usage_state",
    "purchase_date",
    "state",
    "edit_mask",
    "last_hello",
    "audit",
];

const NUMERIC_COLUMNS: &[&str] = &[
    "id",
    "cpu",
    "terminal_kind",
    "os_install_time",
    "no",
    "owner",
    "purchase_date",
    "state",
    "edit_mask",
    "last_hello",
];

const DB_FILE: &str = "a11_it.db";
const PENDING_FILE: &str = "a11_it_flow_pending.json";

/// 给界面展示的字段（key 与 24 列同名，label 是中文说明）。
pub fn field_labels() -> &'static [(&'static str, &'static str)] {
    &[
        ("id", "终端 ID"),
        ("machine_guid", "MachineGuid"),
        ("system_uuid", "System UUID"),
        ("cpu", "CPU 指纹"),
        ("cpu_model", "CPU 型号"),
        ("brand_model", "品牌及型号"),
        ("terminal_kind", "设备类型"),
        ("memory", "内存"),
        ("gpu", "显卡"),
        ("os_version", "操作系统"),
        ("os_install_time", "安装时间"),
        ("no", "序号"),
        ("asset_no", "资产编号"),
        ("owner", "责任人 ID"),
        ("owner_suffix", "责任人后缀"),
        ("security_level", "密级"),
        ("usage", "用途"),
        ("location", "放置地点"),
        ("usage_state", "使用情况"),
        ("purchase_date", "购机日期"),
        ("state", "状态位"),
        ("edit_mask", "人工确认位"),
        ("last_hello", "最近握手"),
        ("audit", "审计 JSON"),
    ]
}

/// 三个时间列：底层存毫秒 i64，界面显示 ISO `YYYY-MM-DDTHH:MM:SS`（T 分隔）。
const TIME_COLUMNS: &[&str] = &["os_install_time", "purchase_date", "last_hello"];

/// 存储值 → 界面展示值：毫秒列转 ISO，设备类型代码转"台式机/笔记本"。
/// 无法识别的原样保留，避免损坏人工填写的内容。
fn to_display(key: &str, text: &str) -> String {
    if TIME_COLUMNS.contains(&key) {
        if text.trim().is_empty() {
            return String::new();
        }
        return match text.trim().parse::<i64>() {
            // 接口处换算：内部 i64（const-time 绝对毫秒）→ 系统时区可读串再下发；
            // 前端只做显示，不再二次换算（约定见《IT资源库与服务器身份设计定稿说明》§19.3/§19.5）。
            Ok(ms) if ms > 0 => crate::util::datetime_text(ms),
            // 0=未填、负毫秒=历史脏值（seed 期写入），一律显示为空，绝不把原始数字暴露给 IT。
            Ok(ms) if ms <= 0 => String::new(),
            // 非纯数字（历史 ISO / WMI / 人工文本）原样下发，由 from_display 解析回 i64。
            _ => text.to_string(),
        };
    }
    if key == "terminal_kind" {
        if let Ok(code) = text.trim().parse::<i64>() {
            let label = crate::terminal::terminal_kind_text(code);
            if !label.is_empty() {
                return label.to_string();
            }
        }
    }
    if key == "cpu" {
        // CPU 指纹按 I64 统一口径下发 base64 不透明串，网页只格式化显示、不编辑不回写。
        return crate::I64::from_wire(text.trim())
            .map(|x| x.to_wire())
            .unwrap_or_default();
    }
    text.to_string()
}

/// 界面展示值 → 存储值：ISO 转回毫秒，设备类型中文转回代码。
/// 已是数字的原样保留（兼容未编辑直接保存、外部传入存储值）。
fn from_display(key: &str, text: &str) -> String {
    if TIME_COLUMNS.contains(&key) {
        if text.trim().is_empty() {
            return "0".to_string();
        }
        if let Ok(ms) = text.trim().parse::<i64>() {
            return ms.to_string(); // 已是毫秒
        }
        return crate::util::datetime_i64_from_text(text).to_string();
    }
    if key == "terminal_kind" {
        if let Ok(code) = text.trim().parse::<i64>() {
            return code.to_string(); // 已是代码
        }
        return crate::terminal::terminal_kind_code_from_text(text).to_string();
    }
    if key == "cpu" {
        return crate::I64::from_wire(text.trim())
            .map(|x| x.to_decimal())
            .unwrap_or_else(|| "0".to_string());
    }
    text.to_string()
}

/// 一份可编辑的流程草稿（从 `PullFlows` 返回的单条 FlowView 解析）。
#[derive(Debug, Clone)]
pub struct FlowDraft {
    pub flow_id: String,
    pub machine_guid: String,
    pub base: String,
    pub delta: Delta,
    /// 24 列字段的当前文本值（与 `TERMINAL_COLUMNS` 同序）。
    pub values: Vec<String>,
}

impl FlowDraft {
    pub fn from_json(text: &str) -> Result<Self> {
        let v: Value = serde_json::from_str(text).context("流程 JSON 解析失败")?;
        let flow_id = v
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("流程缺 id"))?
            .to_string();
        let machine_guid = v
            .get("machine_guid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let base = v
            .get("base")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let delta: Delta = serde_json::from_value(
            v.get("delta").cloned().ok_or_else(|| anyhow!("流程缺 delta"))?,
        )
        .context("流程 delta 解析失败")?;
        let changes: Vec<RawChange> = delta.clone().into_value().context("流程负载解析失败")?;
        let first = changes.first().ok_or_else(|| anyhow!("流程负载为空"))?;
        let row: Map<String, Value> =
            serde_json::from_slice(&first.payload).context("采集行不是 JSON 对象")?;
        // collector 采集行用 terminal_id 携带终端 id，没有 24 列里的 "id"。
        // 兼容保留 __rid 读旧流程单 / 0 包；不回填的话编辑保存时 row_json() 取 id=0 → 报「终端 ID 必须为正」。
        let rid = row
            .get("id")
            .filter(|v| v.is_number())
            .or_else(|| row.get("terminal_id"))
            .or_else(|| row.get("__rid"));
        let values = TERMINAL_COLUMNS
            .iter()
            .map(|k| {
                let raw = if *k == "id" {
                    value_to_text(rid)
                } else {
                    value_to_text(row.get(*k))
                };
                to_display(k, &raw)
            })
            .collect();
        Ok(Self { flow_id, machine_guid, base, delta, values })
    }

    /// 用界面当前文本重建整行 JSON（含 `__rid` / `terminal_id`）。
    pub fn row_json(&self) -> Result<Map<String, Value>> {
        let mut row = Map::new();
        for (k, text) in TERMINAL_COLUMNS.iter().zip(self.values.iter()) {
            // 界面值是 ISO 时间 / 中文设备类型，写库与增量需还原为毫秒 / 代码。
            row.insert((*k).to_string(), text_to_value(k, &from_display(k, text)));
        }
        let rid = row
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("终端 ID 非法"))?;
        if rid <= 0 {
            return Err(anyhow!("终端 ID 必须为正"));
        }
        row.insert("__rid".into(), Value::from(rid));
        row.insert("terminal_id".into(), Value::from(rid));
        Ok(row)
    }
}

fn value_to_text(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(n) if n.is_number() => n.to_string(),
        Some(Value::Null) => String::new(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn text_to_value(key: &str, text: &str) -> Value {
    if key == "cpu" {
        // I64 三口径（base64 / 十进制 / 裸数字）统一还原为 i64 位模式再落库。
        return Value::from(
            crate::I64::from_wire(text.trim())
                .map(|x| x.as_i64())
                .unwrap_or(0),
        );
    }
    if NUMERIC_COLUMNS.contains(&key) {
        return Value::from(text.trim().parse::<i64>().unwrap_or(0));
    }
    if key == "audit" && text.trim().starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(text) {
            return v;
        }
    }
    Value::String(text.to_string())
}

fn db_value(key: &str, text: &str) -> crate::rusqlite::types::Value {
    use crate::rusqlite::types::Value as Sql;
    if key == "machine_guid" || key == "system_uuid" {
        return Sql::Blob(guid_text_to_blob(text));
    }
    let v = text_to_value(key, text);
    match v {
        Value::Number(n) => Sql::Integer(n.as_i64().unwrap_or(0)),
        Value::String(s) => Sql::Text(s),
        other => Sql::Text(other.to_string()),
    }
}

/// 暂存 Delta：A11桌面点"上传"时才把它交给服务器。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingItFlow {
    pub flow_id: String,
    pub machine_guid: String,
    pub delta: Delta,
    pub saved_at: i64,
}

pub fn pending_path(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join(PENDING_FILE)
}

/// 插件保存：整行写入本地 24 列 `a11_it.db`，并把修改后的 Delta 暂存待上传。
pub fn save(draft: &FlowDraft, dir: &std::path::Path) -> Result<String> {
    let row = draft.row_json()?;
    let db_path = dir.join(DB_FILE);
    std::fs::create_dir_all(dir).with_context(|| format!("创建 IT 资源目录失败：{}", dir.display()))?;
    let conn = Connection::open(&db_path).with_context(|| format!("打开 {} 失败", db_path.display()))?;
    crate::db::ensure_guid_le_format(&conn, "main")
        .with_context(|| format!("IT 源库 GUID 小端迁移失败：{}", db_path.display()))?;
    // 源库由盘古开天创建；这里幂等补建，保证独立拷贝的 IT 目录也能用。
    conn.execute_batch(&crate::schema::identity_schema())?;

    let rid = row
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("缺少终端 id"))?;
    let cols = TERMINAL_COLUMNS.join(",");
    let marks = std::iter::repeat_n("?", TERMINAL_COLUMNS.len()).collect::<Vec<_>>().join(",");
    let updates = TERMINAL_COLUMNS
        .iter()
        .filter(|c| **c != "id")
        .map(|c| format!("{c}=excluded.{c}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "INSERT INTO main.terminals ({cols}) VALUES ({marks}) \
         ON CONFLICT(id) DO UPDATE SET {updates}"
    );
    let values: Vec<crate::rusqlite::types::Value> = TERMINAL_COLUMNS
        .iter()
        .map(|k| db_value(k, &value_to_text(row.get(*k))))
        .collect();
    conn.execute(&sql, crate::rusqlite::params_from_iter(values.iter()))
        .context("写入本地 24 列 IT 源库失败")?;

    // 用修改后的整行替换采集增量的首条 payload，其余字段与区间坐标保持不变。
    let mut changes: Vec<RawChange> = draft
        .delta
        .clone()
        .into_value()
        .context("原流程增量无法解码")?;
    if changes.is_empty() {
        return Err(anyhow!("原流程增量为空"));
    }
    let bytes = serde_json::to_vec(&row)?;
    changes[0] = RawChange::new(ChangeOp::Update, rid, bytes);
    let delta = Delta::from_value(draft.delta.resource_id, draft.delta.id, draft.delta.next_id, &changes)
        .context("重建待上传增量失败")?;

    let pending = PendingItFlow {
        flow_id: draft.flow_id.clone(),
        machine_guid: draft.machine_guid.clone(),
        delta,
        saved_at: crate::util::datetime_i64(),
    };
    let path = pending_path(dir);
    std::fs::write(&path, serde_json::to_string_pretty(&pending)?)
        .with_context(|| format!("写待上传 Delta 失败：{}", path.display()))?;
    Ok(format!(
        "已保存到本地 IT 源库（id={rid}，24 列），Delta 暂存于 {}，等待A11桌面点上传",
        path.display()
    ))
}

/// 读取本机 IT 源库 `a11_it.db` 的全部设备（只读，返回界面展示值）。
///
/// 与 [`load_draft`] 同口径：三个时间列与设备类型在接口处转成可读文本，
/// 前端只显示不换算；GUID 由 BLOB(16) 还原为连字符文本。
/// 另附 `mac_set` / `disk_serial_set` / `disk_capacity`（认定锚点表），
/// 供「IT 本地库 → 显示全部设备 → 导出信息设备」复用 collector 的 21 列登记表。
/// 库文件不存在返回空列表（未确认过设备时不报错）。
pub fn list_local_devices(dir: &std::path::Path) -> Result<Vec<Value>> {
    let db = dir.join(DB_FILE);
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let conn = Connection::open_with_flags(&db, crate::rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("打开本地 IT 源库失败：{}", db.display()))?;
    let cols = TERMINAL_COLUMNS.join(",");
    let mut stmt = conn
        .prepare(&format!("SELECT {cols} FROM main.terminals ORDER BY id"))
        .context("读取本地 IT 源库设备失败")?;
    let raw = stmt
        .query_map([], |r| {
            (0..TERMINAL_COLUMNS.len())
                .map(|i| r.get::<_, crate::rusqlite::types::Value>(i))
                .collect::<std::result::Result<Vec<_>, _>>()
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);

    fn cell_text(key: &str, v: &crate::rusqlite::types::Value) -> String {
        use crate::rusqlite::types::Value as Sql;
        let raw = match v {
            Sql::Null => String::new(),
            Sql::Integer(n) => n.to_string(),
            Sql::Real(f) => f.to_string(),
            Sql::Text(s) => s.clone(),
            Sql::Blob(b) if key == "machine_guid" || key == "system_uuid" => {
                crate::util::guid_hex_from_value(v)
            }
            Sql::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        };
        to_display(key, &raw)
    }

    let mut out = Vec::with_capacity(raw.len());
    for row in raw {
        let mut obj = serde_json::Map::new();
        for (key, v) in TERMINAL_COLUMNS.iter().zip(row.iter()) {
            obj.insert((*key).to_string(), Value::String(cell_text(key, v)));
        }
        let tid = obj.get("id").and_then(Value::as_str).unwrap_or_default();
        let tid = tid.parse::<i64>().unwrap_or(0);
        let (macs, serials, caps) = anchor_texts(&conn, tid);
        obj.insert("mac_set".into(), Value::String(macs));
        obj.insert("disk_serial_set".into(), Value::String(serials));
        obj.insert("disk_capacity".into(), Value::String(caps));
        out.push(Value::Object(obj));
    }
    Ok(out)
}

/// 认定锚点表文本（库缺表时静默返回空，兼容早期 IT 源库）。
fn anchor_texts(conn: &Connection, tid: i64) -> (String, String, String) {
    use crate::rusqlite::types::Value as Sql;
    let macs = conn
        .prepare("SELECT mac FROM main.terminal_macs WHERE terminal_id=?1 ORDER BY id")
        .ok()
        .and_then(|mut st| {
            st.query_map(crate::rusqlite::params![tid], |r| r.get::<_, Sql>(0))
                .ok()
                .map(|rows| {
                    rows.filter_map(|r| r.ok())
                        .map(|v| crate::util::mac_hex_from_value(&v))
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
        })
        .unwrap_or_default();
    let (serials, caps) = conn
        .prepare("SELECT serial, capacity FROM main.terminal_disks WHERE terminal_id=?1 ORDER BY id")
        .ok()
        .and_then(|mut st| {
            st.query_map(crate::rusqlite::params![tid], |r| {
                r.get::<_, String>(0).and_then(|s| r.get::<_, String>(1).map(|c| (s, c)))
            })
            .ok()
            .map(|rows| {
                let mut ss = Vec::new();
                let mut cc = Vec::new();
                for r in rows.flatten() {
                    if !r.0.trim().is_empty() {
                        ss.push(r.0.trim().to_string());
                    }
                    if !r.1.trim().is_empty() {
                        cc.push(r.1.trim().to_string());
                    }
                }
                (ss.join(", "), cc.join(", "))
            })
        })
        .unwrap_or_default();
    (macs, serials, caps)
}

/// A11桌面上传前读取暂存 Delta（只读）。
pub fn load_pending(dir: &std::path::Path) -> Result<PendingItFlow> {
    let path = pending_path(dir);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("没有待上传的 Delta：{}", path.display()))?;
    serde_json::from_str(&text).context("待上传 Delta 格式错误")
}

/// 上传成功后清掉暂存。
pub fn clear_pending(dir: &std::path::Path) -> Result<()> {
    let path = pending_path(dir);
    if path.exists() {
        std::fs::remove_file(&path).context("清除待上传 Delta 失败")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{IdKind, SystemTimeId};

    fn sample_draft() -> FlowDraft {
        let mut row = Map::new();
        row.insert("__rid".into(), Value::from(12345));
        row.insert("terminal_id".into(), Value::from(12345));
        row.insert("id".into(), Value::from(12345));
        row.insert("machine_guid".into(), Value::from("11111111-2222-3333-4444-555555555555"));
        row.insert("brand_model".into(), Value::from("Dell OptiPlex"));
        row.insert("cpu_model".into(), Value::from("i7-12700"));
        let delta = Delta::from_value(
            crate::model::RESOURCE_ID_IT,
            SystemTimeId::new(100).to_id(IdKind::Delta),
            SystemTimeId::new(101).to_id(IdKind::Delta),
            &[RawChange::new(ChangeOp::Update, 12345, serde_json::to_vec(&row).unwrap())],
        )
        .unwrap();
        let flow = serde_json::json!({
            "id": "flow-1",
            "machine_guid": "11111111-2222-3333-4444-555555555555",
            "base": "100",
            "delta": delta,
        });
        FlowDraft::from_json(&flow.to_string()).unwrap()
    }

    #[test]
    fn draft_from_collector_row_backfills_id() {
        // 采集行只含 terminal_id（不含 __rid，也没有 24 列的 id）—— from_json 必须回填。
        let row = serde_json::json!({
            "terminal_id": 282320820929156i64,
            "brand_model": "LENOVO 7D4ZCTO1WW",
        });
        let delta = Delta::from_value(
            crate::model::RESOURCE_ID_IT,
            SystemTimeId::new(100).to_id(IdKind::Delta),
            SystemTimeId::new(101).to_id(IdKind::Delta),
            &[RawChange {
                op: ChangeOp::Update,
                payload: row.to_string().into_bytes(),
            }],
        )
        .unwrap();
        let flow = serde_json::json!({
            "id": "4785920448299737",
            "machine_guid": "c12d6597-9e65-4d93-a695-9361a0366044",
            "base": "100",
            "delta": delta,
        });
        let draft = FlowDraft::from_json(&flow.to_string()).unwrap();
        let idx = TERMINAL_COLUMNS.iter().position(|c| *c == "id").unwrap();
        assert_eq!(draft.values[idx], "282320820929156", "id 应从 terminal_id 回填");
        // 回填后 row_json 能拿到正 id，保存链路不会断。
        assert_eq!(draft.row_json().unwrap()["id"].as_i64(), Some(282320820929156));
    }

    #[test]
    fn display_time_text_roundtrip_keeps_millis() {
        // 三个时间列：接口处把内部 i64（const-time 绝对毫秒）换成系统时区可读串再下发；
        // 前端只显示、不二次换算；保存时 from_display 把可读串解析回毫秒，往返不丢到秒。
        let ms = crate::util::datetime_i64_from_text("2026-12-20 05:08:47");
        let text = to_display("os_install_time", &ms.to_string());
        assert_eq!(text, "2026-12-20 05:08:47");
        assert_eq!(from_display("os_install_time", &text), ms.to_string());
        // 历史 ISO 串也能被 from_display 解析回同一时刻（兼容老数据）。
        let iso = crate::util::datetime_iso(ms);
        assert_eq!(from_display("os_install_time", &iso), ms.to_string());
        // 数字直传（未编辑保存）也保持原样。
        assert_eq!(from_display("purchase_date", &ms.to_string()), ms.to_string());
        assert_eq!(from_display("last_hello", &ms.to_string()), ms.to_string());
        // 空值 → 0，不产生脏数据；0 与负毫秒（历史脏值）显示为空，不暴露原始数字。
        assert_eq!(from_display("os_install_time", ""), "0");
        assert_eq!(to_display("os_install_time", "0"), "");
        assert_eq!(to_display("os_install_time", "-27502277397000"), "");
    }

    #[test]
    fn display_kind_roundtrip_desktop_laptop() {
        assert_eq!(to_display("terminal_kind", "3"), "台式机");
        assert_eq!(to_display("terminal_kind", "10"), "笔记本");
        assert_eq!(from_display("terminal_kind", "台式机"), "3");
        assert_eq!(from_display("terminal_kind", "笔记本"), "10");
        // 未知代码保留原文本，不误判。
        assert_eq!(to_display("terminal_kind", "77"), "77");
    }

    #[test]
    fn draft_save_writes_25_columns_and_pending_delta() {
        let dir = std::env::temp_dir().join(format!("a11_it_flow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut draft = sample_draft();
        let idx = TERMINAL_COLUMNS.iter().position(|c| *c == "asset_no").unwrap();
        draft.values[idx] = "ZC-001".into();

        let msg = save(&draft, &dir).unwrap();
        assert!(msg.contains("24 列"));
        let conn = Connection::open(dir.join(DB_FILE)).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM main.terminals WHERE id=12345", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let asset_no: String = conn
            .query_row("SELECT asset_no FROM main.terminals WHERE id=12345", [], |r| r.get(0))
            .unwrap();
        assert_eq!(asset_no, "ZC-001");
        drop(conn);

        let pending = load_pending(&dir).unwrap();
        assert_eq!(pending.flow_id, "flow-1");
        let changes: Vec<RawChange> = pending.delta.into_value().unwrap();
        let row: Value = serde_json::from_slice(&changes[0].payload).unwrap();
        assert_eq!(row["asset_no"], "ZC-001");
        clear_pending(&dir).unwrap();
        assert!(load_pending(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_local_devices_reads_all_rows_and_anchors() {
        let dir = std::env::temp_dir().join(format!("a11_it_list_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(list_local_devices(&dir).unwrap().is_empty(), "无库时返回空列表");

        std::fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join(DB_FILE)).unwrap();
        conn.execute_batch(&crate::schema::identity_schema()).unwrap();
        let ms = crate::util::datetime_i64_from_text("2026-12-20 05:08:47");
        conn.execute(
            "INSERT INTO main.terminals (id,machine_guid,system_uuid,terminal_kind,brand_model,os_install_time,owner) \
             VALUES (12345,?1,?2,3,'LENOVO V14',?3,11)",
            crate::rusqlite::params![
                crate::util::guid_text_to_blob("11111111-2222-3333-4444-555555555555"),
                crate::util::guid_text_to_blob("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
                ms,
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO main.terminal_macs (id,terminal_id,mac,net_type) VALUES (1,12345,?1,0)",
            crate::rusqlite::params![0xAABBCCDDEEFFi64],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO main.terminal_disks (id,terminal_id,serial,capacity,disk_type) VALUES (1,12345,'WD-123','1TB',1)",
            [],
        )
        .unwrap();
        drop(conn);

        let rows = list_local_devices(&dir).unwrap();
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r["machine_guid"], "11111111-2222-3333-4444-555555555555");
        assert_eq!(r["system_uuid"], "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        assert_eq!(r["terminal_kind"], "台式机");
        assert_eq!(r["os_install_time"], "2026-12-20 05:08:47");
        assert_eq!(r["owner"], "11");
        assert_eq!(r["mac_set"], "AA-BB-CC-DD-EE-FF");
        assert_eq!(r["disk_serial_set"], "WD-123");
        assert_eq!(r["disk_capacity"], "1TB");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
