//! A11桌面侧 collector 流程 → IT 编辑插件 → 本地 24 列库 → 延迟上传 的本地接缝。
//!
//! 资源目录口径（2026-12-19）：IT 是可移交资源，独立放在安装目录同级的
//! `<安装目录名>-resources/it/`。盘古开天时把 IT 编辑插件释放到这里；
//! A11桌面从自己的安装目录反推该路径，不写死 D 盘。

use std::path::PathBuf;

use serde_json::Value;

const PENDING_FILE: &str = "a11_it_flow_pending.json";
const PRECEDENTS_FILE: &str = "a11_brand_precedents.json";
const CPU_PRECEDENTS_FILE: &str = "a11_cpu_precedents.json";
const GPU_PRECEDENTS_FILE: &str = "a11_gpu_precedents.json";

/// a11.exe 所在目录（资源目录体系的根，与 exe 同级）。
pub fn install_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法定位 A11 目录：{e}"))?;
    exe.parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "无法定位安装目录".to_string())
}

/// 资源目录：`<nvwa 目录>/<资源 ID 十进制>/`（见《A11桌面资源目录与装机定调.md》）。
/// HR id=3 → 562949953421315；IT id=4 → 562949953421316。
pub fn resource_dir(resource_id: i64) -> Result<PathBuf, String> {
    Ok(install_dir()?.join(resource_id.to_string()))
}

/// 读取资源目录里的插件图标（统一文件名 icon.svg）；没有则返回 None，
/// 前端按「有就显示、没有就不显示」处理。仅读文件、不写、不缓存。
pub fn plugin_icon(resource_id: i64) -> Option<String> {
    let path = resource_dir(resource_id).ok()?.join("icon.svg");
    std::fs::read_to_string(path).ok()
}

/// IT 资源目录：`<安装目录名>-resources/it/`（IT 编辑插件/本地源库所在，
/// 与上面的「资源 id 目录」是两套口径，勿混）。
pub fn it_dir() -> Result<PathBuf, String> {
    let install = install_dir()?;
    let center = install.join("a11_center.db");
    a11::db::resource_db_path(&center.to_string_lossy())
        .parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "无法推导 IT 资源目录".to_string())
}

/// IT 插件 `it_owner.exe` 路径（版本同步与 IPC 导出共用同一真源）。
/// `A11_IT_OWNER_EXE` → IT 资源目录 → 当前 exe 同级回落。
pub fn it_owner_exe_path() -> PathBuf {
    let exe = std::env::var("A11_IT_OWNER_EXE").unwrap_or_else(|_| "it_owner.exe".into());
    let it_exe = it_dir().map(|d| d.join(&exe)).unwrap_or_default();
    if std::path::Path::new(&exe).is_absolute() {
        return PathBuf::from(&exe);
    }
    if it_exe.is_file() {
        return it_exe;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(&exe)))
        .unwrap_or_else(|| PathBuf::from(&exe))
}

/// 保存框默认文件名：与插件 21 列台账口径一致。
fn default_all_devices_xlsx_name() -> String {
    format!(
        "设备信息登记表-全部设备-{}.xlsx",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    )
}

/// 判例库路径（IT 资源目录，与本地 24 列库同处，随资源整体移交）。
fn precedents_path() -> Result<PathBuf, String> {
    Ok(it_dir()?.join(PRECEDENTS_FILE))
}

/// 读判例库；文件不存在或损坏时视为空库（判例是增量资产，丢失不影响主流程）。
pub fn load_precedents() -> Vec<a11::brand_hint::BrandPrecedent> {
    let path = match precedents_path() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// 写判例库（原子替换：先写临时文件再改名，避免写一半损坏）。
fn save_precedents(list: &[a11::brand_hint::BrandPrecedent]) -> Result<(), String> {
    let path = precedents_path()?;
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("写判例库失败：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("判例库落盘失败：{e}"))
}

// ---- CPU 型号简化判例库（独立于品牌判例库，互不污染） ----

fn cpu_precedents_path() -> Result<PathBuf, String> {
    Ok(it_dir()?.join(CPU_PRECEDENTS_FILE))
}

pub fn load_cpu_precedents() -> Vec<a11::cpu_hint::CpuPrecedent> {
    let path = match cpu_precedents_path() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_cpu_precedents(list: &[a11::cpu_hint::CpuPrecedent]) -> Result<(), String> {
    let path = cpu_precedents_path()?;
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("写 CPU 判例库失败：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("CPU 判例库落盘失败：{e}"))
}

// ---- GPU 型号简化判例库（独立于品牌 / CPU 判例库，互不污染） ----

fn gpu_precedents_path() -> Result<PathBuf, String> {
    Ok(it_dir()?.join(GPU_PRECEDENTS_FILE))
}

pub fn load_gpu_precedents() -> Vec<a11::gpu_hint::GpuPrecedent> {
    let path = match gpu_precedents_path() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_gpu_precedents(list: &[a11::gpu_hint::GpuPrecedent]) -> Result<(), String> {
    let path = gpu_precedents_path()?;
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("写 GPU 判例库失败：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("GPU 判例库落盘失败：{e}"))
}

/// 品牌预判：对一段原始「品牌及型号」串给出标准品牌预选 + 拆出的型号（只读）。
/// 返回 { raw, brand, model, confidence, level, source, reason }。
pub fn brand_preview(raw: &str) -> Result<Value, String> {
    let precedents = load_precedents();
    let hint = a11::brand_hint::predict(raw, &precedents);
    let (brand, model) = a11::brand_hint::split_brand_model(raw, &hint);
    Ok(serde_json::json!({
        "raw": raw,
        "brand": brand,
        "model": model,
        "confidence": hint.confidence,
        "level": hint.level,
        "source": hint.source,
        "reason": hint.reason,
        // 候选集 = 内置标准名 ∪ IT 新增品牌（开放输入后自动扩充）
        "candidates": a11::brand_hint::all_candidates(&load_precedents()),
    }))
}

/// IT 确认反馈：把 (原始写法 → 标准品牌) 记入判例库，供下次预判。
/// 品牌开放输入：候选集之外的新品牌也接受，规范化后落库。
pub fn brand_feedback(raw: &str, brand: &str) -> Result<usize, String> {
    let mut list = load_precedents();
    if !a11::brand_hint::record_feedback(&mut list, raw, brand) {
        return Err(format!("无效的反馈：品牌「{brand}」为空，或原文为空"));
    }
    save_precedents(&list)?;
    Ok(list.len())
}

/// CPU 型号简化预判（只读）：原始采集串 → 建议简化值 + 背景色 + 依据。
/// 返回 { raw, short, confidence, level, source, reason }。
pub fn cpu_preview(raw: &str) -> Result<Value, String> {
    let precedents = load_cpu_precedents();
    let hint = a11::cpu_hint::predict(raw, &precedents);
    Ok(serde_json::json!({
        "raw": raw,
        "short": hint.short,
        "confidence": hint.confidence,
        "level": hint.level,
        "source": hint.source,
        "reason": hint.reason,
    }))
}

/// IT 确认反馈：把 (原始 CPU 串 → IT 采用的简化值) 记入 CPU 判例库。
pub fn cpu_feedback(raw: &str, short: &str) -> Result<usize, String> {
    let mut list = load_cpu_precedents();
    if !a11::cpu_hint::record_feedback(&mut list, raw, short) {
        return Err(format!("无效的反馈：简化值为空，或原文为空"));
    }
    save_cpu_precedents(&list)?;
    Ok(list.len())
}

/// GPU 型号简化预判（只读）：原始采集串 → 建议简化值 + 背景色 + 依据。
/// 采集层不碰原始串；这里只给 IT 确认界面的建议（黄底），确认权在 IT。
pub fn gpu_preview(raw: &str) -> Result<Value, String> {
    let precedents = load_gpu_precedents();
    let hint = a11::gpu_hint::predict(raw, &precedents);
    Ok(serde_json::json!({
        "raw": raw,
        "short": hint.short,
        "confidence": hint.confidence,
        "level": hint.level,
        "source": hint.source,
        "reason": hint.reason,
    }))
}

/// IT 确认反馈：把 (原始 GPU 串 → IT 采用的简化值) 记入 GPU 判例库。
pub fn gpu_feedback(raw: &str, short: &str) -> Result<usize, String> {
    let mut list = load_gpu_precedents();
    if !a11::gpu_hint::record_feedback(&mut list, raw, short) {
        return Err(format!("无效的反馈：简化值为空，或原文为空"));
    }
    save_gpu_precedents(&list)?;
    Ok(list.len())
}

/// 操作系统预判（只读）：采集原文 → Win10/Win11 二选一建议 + 背景色档位。
/// 判断逻辑移植自旧 pc_ledger（版本串包含判定 + build 阈值），不写判例库，原文保持不变。
pub fn os_preview(raw: &str) -> Result<Value, String> {
    let hint = a11::os_hint::predict(raw);
    Ok(serde_json::json!({
        "raw": raw,
        "value": hint.value,
        "confidence": hint.confidence,
        "level": hint.level,
        "source": hint.source,
        "reason": hint.reason,
        "choices": a11::os_hint::OS_CHOICES,
    }))
}

/// 网页版编辑：解析流程单为 24 列字段（只读、无副作用、不写文件）。
/// 返回 { flow_id, machine_guid, fields: [{key,label,value}] }，供第三列表单直接渲染。
pub fn load_draft(flow: &Value) -> Result<Value, String> {
    let text = serde_json::to_string(flow).map_err(|e| e.to_string())?;
    let draft = a11::it_flow::FlowDraft::from_json(&text)
        .map_err(|e| format!("流程单解析失败：{e:#}"))?;
    let labels = a11::it_flow::field_labels();
    let fields: Vec<Value> = a11::it_flow::TERMINAL_COLUMNS
        .iter()
        .enumerate()
        .map(|(i, key)| {
            serde_json::json!({
                "key": key,
                "label": labels.get(i).map(|(_, l)| *l).unwrap_or(key),
                "value": draft.values.get(i).cloned().unwrap_or_default(),
            })
        })
        .collect();
    // 品牌预判随草稿一起下发：前端把 brand_model 一格拆成「品牌下拉(带背景色)+型号文本」两控件。
    let raw_bm = draft
        .values
        .get(a11::it_flow::TERMINAL_COLUMNS.iter().position(|c| *c == "brand_model").unwrap_or(0))
        .cloned()
        .unwrap_or_default();
    let brand_preview = brand_preview(&raw_bm)?;
    // CPU 预判随草稿一起下发：前端把 cpu_model 一格换成「简化建议(带背景色)+采集原文」。
    let raw_cpu = draft
        .values
        .get(a11::it_flow::TERMINAL_COLUMNS.iter().position(|c| *c == "cpu_model").unwrap_or(0))
        .cloned()
        .unwrap_or_default();
    let cpu_preview = cpu_preview(&raw_cpu)?;
    // GPU 预判随草稿一起下发：前端把 gpu 一格换成「简化建议(带背景色)+采集原文」。
    let raw_gpu = draft
        .values
        .get(a11::it_flow::TERMINAL_COLUMNS.iter().position(|c| *c == "gpu").unwrap_or(0))
        .cloned()
        .unwrap_or_default();
    let gpu_preview = gpu_preview(&raw_gpu)?;
    // 操作系统预判随草稿一起下发：前端把 os_version 一格换成「二选一+可输入」控件。
    let raw_os = draft
        .values
        .get(a11::it_flow::TERMINAL_COLUMNS.iter().position(|c| *c == "os_version").unwrap_or(0))
        .cloned()
        .unwrap_or_default();
    let os_preview = os_preview(&raw_os)?;
    Ok(serde_json::json!({
        "flow_id": draft.flow_id,
        "machine_guid": draft.machine_guid,
        "fields": fields,
        "brand_preview": brand_preview,
        "cpu_preview": cpu_preview,
        "gpu_preview": gpu_preview,
        "os_preview": os_preview,
    }))
}

/// 网页版保存：用前端编辑后的字段覆盖草稿 values，写本机 24 列库 + 暂存 Delta。
/// flow 为原始流程单（含 delta），fields 为 [{key,value}]。
pub fn save_draft(flow: &Value, fields: &[Value]) -> Result<String, String> {
    let text = serde_json::to_string(flow).map_err(|e| e.to_string())?;
    let mut draft = a11::it_flow::FlowDraft::from_json(&text)
        .map_err(|e| format!("流程单解析失败：{e:#}"))?;
    // 前端只回传改动过的字段也支持：按 key 定位并覆盖，未出现的列保留原值。
    for f in fields {
        let key = f.get("key").and_then(Value::as_str).unwrap_or_default();
        let value = f.get("value").and_then(Value::as_str).unwrap_or_default();
        if let Some(idx) = a11::it_flow::TERMINAL_COLUMNS.iter().position(|c| *c == key) {
            draft.values[idx] = value.to_string();
        }
    }
    // IT 品牌确认反馈：前端两个控件（品牌下拉 + 型号文本）拼回 brand_model 后，
    // 额外回传 __brand_feedback {raw, brand}，记入判例库供下次预判（确认权永远在 IT）。
    if let Some(fb) = fields.iter().find(|f| {
        f.get("key").and_then(Value::as_str) == Some("__brand_feedback")
    }) {
        let raw = fb.get("raw").and_then(Value::as_str).unwrap_or_default();
        let brand = fb.get("brand").and_then(Value::as_str).unwrap_or_default();
        if !raw.is_empty() && !brand.is_empty() {
            let _ = brand_feedback(raw, brand); // 反馈失败不阻断主保存流程
        }
    }
    // IT CPU 简化反馈：前端回传 __cpu_feedback {raw, short}，记入 CPU 判例库。
    if let Some(fb) = fields.iter().find(|f| {
        f.get("key").and_then(Value::as_str) == Some("__cpu_feedback")
    }) {
        let raw = fb.get("raw").and_then(Value::as_str).unwrap_or_default();
        let short = fb.get("short").and_then(Value::as_str).unwrap_or_default();
        if !raw.is_empty() && !short.is_empty() {
            let _ = cpu_feedback(raw, short); // 反馈失败不阻断主保存流程
        }
    }
    // IT GPU 简化反馈：前端回传 __gpu_feedback {raw, short}，记入 GPU 判例库。
    if let Some(fb) = fields.iter().find(|f| {
        f.get("key").and_then(Value::as_str) == Some("__gpu_feedback")
    }) {
        let raw = fb.get("raw").and_then(Value::as_str).unwrap_or_default();
        let short = fb.get("short").and_then(Value::as_str).unwrap_or_default();
        if !raw.is_empty() && !short.is_empty() {
            let _ = gpu_feedback(raw, short); // 反馈失败不阻断主保存流程
        }
    }
    let dir = it_dir()?;
    a11::it_flow::save(&draft, &dir).map_err(|e| format!("{e:#}"))
}

/// IT 插件保存后暂存的 Delta（只读）。
pub fn pending() -> Result<Value, String> {
    let path = it_dir()?.join(PENDING_FILE);
    let text = std::fs::read_to_string(&path)
        .map_err(|_| format!("没有待上传的 Delta，请先在 IT 编辑插件里保存：{}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("待上传 Delta 格式错误：{e}"))
}

/// 上传成功后清掉暂存。
pub fn clear_pending() -> Result<(), String> {
    let path = it_dir()?.join(PENDING_FILE);
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 「IT 本地库 → 显示全部设备」：只读列出 a11_it.db 全部设备（展示值 + MAC/硬盘锚点）。
pub fn list_devices() -> Result<Value, String> {
    let dir = it_dir()?;
    let devices = a11::it_flow::list_local_devices(&dir).map_err(|e| format!("{e:#}"))?;
    Ok(serde_json::json!({
        "db": dir.join("a11_it.db").to_string_lossy(),
        "count": devices.len(),
        "devices": devices,
    }))
}

/// 「导出信息设备」：宿主只弹保存框，把 IT 资源目录与目标路径经 IPC 交给独立
/// `it_owner.exe --managed` 进程；读库 → 21 列映射 → 写 xlsx 全在插件进程内完成。
/// 用户取消返回 Ok(None)。
pub fn export_devices_xlsx() -> Result<Option<String>, String> {
    let dir = it_dir()?;
    let Some(path) = rfd::FileDialog::new()
        .add_filter("Excel", &["xlsx"])
        .set_title("导出信息设备（IT 本地库全部设备）")
        .set_file_name(default_all_devices_xlsx_name())
        .save_file()
    else {
        return Ok(None);
    };
    let path_str = path.to_string_lossy().into_owned();
    let exe = it_owner_exe_path().to_string_lossy().into_owned();
    let dir_str = dir.to_string_lossy().into_owned();
    crate::plugin_sync::export_ledger_once(&exe, &dir_str, &path_str)?;
    Ok(Some(path_str))
}
