//! 女娲侧 collector 流程 → IT 编辑插件 → 本地 25 列库 → 延迟上传 的本地接缝。
//!
//! 资源目录口径（2026-12-19）：IT 是可移交资源，独立放在安装目录同级的
//! `<安装目录名>-resources/it/`。盘古开天时把 IT 编辑插件释放到这里；
//! 女娲从自己的安装目录反推该路径，不写死 D 盘。

use std::path::PathBuf;

use serde_json::Value;

const PENDING_FILE: &str = "a11_it_flow_pending.json";
const EDITOR_EXE: &str = "it_owner-gui.exe";

/// nvwa.exe 所在目录（资源目录体系的根，与 exe 同级）。
pub fn install_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法定位女娲目录：{e}"))?;
    exe.parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "无法定位安装目录".to_string())
}

/// 资源目录：`<nvwa 目录>/<资源 ID 十进制>/`（见《女娲资源目录与装机定调.md》）。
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

fn editor_exe(it: &PathBuf) -> PathBuf {
    let local = it.join(EDITOR_EXE);
    if local.is_file() {
        return local;
    }
    let install = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(EDITOR_EXE)))
        .unwrap_or_else(|| PathBuf::from(EDITOR_EXE));
    install
}

/// 把流程单写到 IT 目录并拉起 IT 编辑插件（窗口 modality 由用户自行处理）。
pub fn open_editor(flow: &Value) -> Result<String, String> {
    let it = it_dir()?;
    std::fs::create_dir_all(&it).map_err(|e| e.to_string())?;
    let flow_id = flow.get("id").and_then(Value::as_str).unwrap_or("flow");
    let stamp = a11::util::datetime_i64();
    let safe: String = flow_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let path = it.join(format!("flow-{safe}-{stamp}.json"));
    std::fs::write(&path, serde_json::to_string_pretty(flow).map_err(|e| e.to_string())?)
        .map_err(|e| format!("写流程草稿失败：{e}"))?;

    let exe = editor_exe(&it);
    let model = if it.join("model").is_dir() {
        it.join("model")
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("model")))
            .unwrap_or_else(|| PathBuf::from("model"))
    };
    let mut cmd = std::process::Command::new(&exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW：不闪控制台，GUI 窗口照常出现
    }
    cmd.arg("--in")
        .arg(&path)
        .arg("--model")
        .arg(&model)
        .spawn()
        .map_err(|e| format!("拉起 IT 编辑插件失败（{}）：{e}", exe.display()))?;
    Ok(format!("已打开 IT 编辑插件：{}", path.display()))
}

/// 网页版编辑：解析流程单为 25 列字段（只读、无副作用、不写文件）。
/// 返回 { flow_id, device_id, fields: [{key,label,value}] }，供第三列表单直接渲染。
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
    Ok(serde_json::json!({
        "flow_id": draft.flow_id,
        "device_id": draft.device_id,
        "fields": fields,
    }))
}

/// 网页版保存：用前端编辑后的字段覆盖草稿 values，写本机 25 列库 + 暂存 Delta。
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
