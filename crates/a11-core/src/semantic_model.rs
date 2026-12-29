//! 语义模型清单与本机插件保存（绿色便携，只落本机、不上传服务器）。
//!
//! # 口径（2026-12-27 定调）
//!
//! - 语义模型按已定调的 `RESOURCE_TYPE_LLM=6` / `code=local_llm` /
//!   显示名「本地语言模型」/`storage_mode=2` 写入 A11（资源类型是数据，id 即插件号）。
//! - 两个候选各一个：Qwen3-1.7B-Q4_K_M（默认，盘古预装至第一个 A11 客户端）与
//!   Qwen3.5-4B-Q4_K_M（可选，质量更高但 CPU 推理更慢）。
//! - 模型代号、显示名与 GGUF 文件名三处统一：默认 `qwen3_1_7b` /
//!   「Qwen3 1.7B（Q4_K_M）」/ `Qwen3-1.7B-Q4_K_M.gguf`；旧代号 `qwen_17b`
//!   仅作兼容映射，不再作为默认。
//! - 设置里单选一个；选即保存插件：写 `a11_semantic_plugin.json`、
//!   资源目录 `<固定资源 ID 十进制>/plugin.json`，并同步 `a11_settings.json` 的
//!   `semantic_model` 字段，供A11桌面下次启动回显。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::resource::{fixed_resource_id, RESOURCE_ID_SERVER_LLM};

/// 本地语言模型资源类型号（id 即插件号，固定小整数）。
pub const RESOURCE_TYPE_LLM: i64 = 6;
/// 资源类型清单中的稳定代号。
pub const LOCAL_LLM_CODE: &str = "local_llm";
/// 资源类型清单中的显示名。
pub const LOCAL_LLM_NAME: &str = "本地语言模型";
/// 全量结果物。
pub const LOCAL_LLM_STORAGE_MODE: i64 = 2;

/// 默认本地语义/语言模型：Qwen3-1.7B-Q4_K_M（由盘古预装到第一个 A11 客户端）。
pub const SEMANTIC_MODEL_QWEN_1_7B: &str = "qwen3_1_7b";
/// 旧代号「阿里千问 17B」兼容别名：历史插件/设置文件自动映射到 1.7B。
pub const SEMANTIC_MODEL_QWEN_17B: &str = "qwen_17b";
/// 可选的本地语义/语言模型：Qwen3.5-4B-Q4_K_M。
pub const SEMANTIC_MODEL_QWEN_4B: &str = "qwen_3_5_4b";
pub const DEFAULT_SEMANTIC_MODEL: &str = SEMANTIC_MODEL_QWEN_1_7B;
/// 默认 GGUF 文件名（与默认模型代号、显示名统一）。
pub const DEFAULT_MODEL_FILE: &str = "Qwen3-1.7B-Q4_K_M.gguf";

/// 把历史代号归一化为现行代号（旧 `qwen_17b` → `qwen3_1_7b`）。
pub fn normalize_model_code(code: &str) -> &str {
    match code {
        SEMANTIC_MODEL_QWEN_17B => SEMANTIC_MODEL_QWEN_1_7B,
        other => other,
    }
}

/// 模型代号 → 实际 GGUF 文件名（所选即所跑，显示名与权重一致）。
pub fn model_file_name(code: &str) -> &'static str {
    match normalize_model_code(code) {
        SEMANTIC_MODEL_QWEN_4B => "Qwen3.5-4B-Q4_K_M.gguf",
        _ => DEFAULT_MODEL_FILE,
    }
}

/// 两个语义模型候选（顺序即设置窗展示顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticModelSpec {
    pub code: &'static str,
    pub name: &'static str,
    pub note: &'static str,
}

pub const SEMANTIC_MODELS: &[SemanticModelSpec] = &[
    SemanticModelSpec {
        code: SEMANTIC_MODEL_QWEN_1_7B,
        name: "Qwen3 1.7B（Q4_K_M）",
        note: "默认 · Qwen3-1.7B-Q4_K_M · 本机回环推理",
    },
    SemanticModelSpec {
        code: SEMANTIC_MODEL_QWEN_4B,
        name: "Qwen3.5-4B（可选）",
        note: "Qwen3.5-4B-Q4_K_M · 质量更高、速度较慢",
    },
];

pub fn model_spec(code: &str) -> Option<&'static SemanticModelSpec> {
    let code = normalize_model_code(code);
    SEMANTIC_MODELS.iter().find(|m| m.code == code)
}

pub fn valid_model(code: &str) -> bool {
    model_spec(code).is_some()
}

/// 插件目录名 = 固定资源 ID（Resource kind << 48 | RESOURCE_TYPE_LLM）的十进制串。
pub fn plugin_resource_dir_name() -> String {
    fixed_resource_id(RESOURCE_TYPE_LLM).as_i64().to_string()
}

/// 已保存的语义模型插件（本机可见视图）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SemanticPluginView {
    pub type_id: i64,
    pub code: String,
    pub name: String,
    pub model_code: String,
    pub model_name: String,
    pub saved_at: i64,
}

/// 设备大模型聊天插件（工具列入口）：与语义模型同属资源类型 6 / local_llm。
/// 盘古开天引导客户端时随默认模型一并预装，用户可在工具列直接打开。
pub const LLM_CHAT_PLUGIN_CODE: &str = "local_llm_chat";
pub const LLM_CHAT_PLUGIN_NAME: &str = "设备大模型聊天";
pub const LLM_CHAT_PLUGIN_FILE: &str = "a11_llm_plugin.json";
/// 本机回环推理默认端口（llama-server.exe --host 127.0.0.1）。
pub const LLM_CHAT_ENDPOINT: &str = "127.0.0.1:42123";

// ===== 服务器定制大模型插件（2026-12-28 定调）=====
// 与客户端插件配置分开存放：客户端用 a11_semantic_plugin.json / a11_llm_plugin.json，
// 服务器用 a11_server_llm.json；同属资源类型 6 / local_llm，但持有独立锚点 ID
// RESOURCE_ID_SERVER_LLM(5)、独立回环端口 42023、独立 llama-server 实例。
// 问答复用 chat_message 流程单，记忆归客户端 a11_llm.db，服务器不建记忆库。

/// 服务器定制大模型插件配置文件名（落在服务端安装目录，与客户端配置隔离）。
pub const SERVER_LLM_PLUGIN_FILE: &str = "a11_server_llm.json";
/// 服务器定制大模型代号：与客户端 `qwen3_1_7b` 区分，标明是服务端实例。
pub const SERVER_LLM_MODEL_CODE: &str = "server_qwen3_1_7b";
/// 服务器定制大模型显示名。
pub const SERVER_LLM_MODEL_NAME: &str = "A11服务大模型 · Qwen3 1.7B";
/// 服务器本机回环推理端口（避开客户端 42123 与业务/管理口 42024/42025）。
pub const SERVER_LLM_DEFAULT_PORT: u16 = 42023;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerLlmPluginView {
    pub type_id: i64,
    pub code: String,
    pub name: String,
    pub model_code: String,
    pub model_name: String,
    /// GGUF 权重文件名（与客户端同款 1.7B，服务端独立部署一份）。
    pub gguf_file: String,
    /// 服务端 llama-server 监听的本机回环端口。
    pub port: u16,
    /// 固定资源锚点 5 的 wire 串；客户端用它作会话目标与本地记忆分区键。
    pub resource_id: String,
    /// 服务端大模型总开关：关闭后服务号会话撤销，服务端宿主设备的客户端本机模型恢复。
    /// 老配置无此字段按 `true` 兼容（2026-12-29 同机唯一性定调）。
    #[serde(default = "default_server_llm_enabled")]
    pub enabled: bool,
    pub saved_at: i64,
}

fn default_server_llm_enabled() -> bool {
    true
}

pub fn default_server_llm_plugin() -> ServerLlmPluginView {
    ServerLlmPluginView {
        type_id: RESOURCE_TYPE_LLM,
        code: "server_llm".to_string(),
        name: "服务器定制大模型".to_string(),
        model_code: SERVER_LLM_MODEL_CODE.to_string(),
        model_name: SERVER_LLM_MODEL_NAME.to_string(),
        gguf_file: DEFAULT_MODEL_FILE.to_string(),
        port: SERVER_LLM_DEFAULT_PORT,
        resource_id: crate::util::to_wire(RESOURCE_ID_SERVER_LLM.as_i64()),
        enabled: true,
        saved_at: 0,
    }
}

/// 服务端大模型是否启用：无配置文件按默认 `true`；配置显式 `enabled=false` 即停用。
pub fn server_llm_enabled(dir: &Path) -> bool {
    match load_server_llm_plugin(dir) {
        Ok(view) => view.enabled,
        Err(_) => false, // 配置损坏按停用处理，不误让客户端避让下线
    }
}

pub fn server_llm_plugin_file(dir: &Path) -> PathBuf {
    dir.join(SERVER_LLM_PLUGIN_FILE)
}

/// 读取服务端大模型插件；无文件时返回默认插件（不擅自写盘）。
pub fn load_server_llm_plugin(dir: &Path) -> Result<ServerLlmPluginView, String> {
    let path = server_llm_plugin_file(dir);
    if !path.is_file() {
        return Ok(default_server_llm_plugin());
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("读取服务器大模型插件失败：{e}"))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("服务器大模型插件格式错误：{e}"))
}

/// 保存服务端大模型插件到服务端安装目录（与客户端插件文件互不覆盖）。
pub fn save_server_llm_plugin(dir: &Path, view: &ServerLlmPluginView) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("创建服务端目录失败：{e}"))?;
    fs::write(
        server_llm_plugin_file(dir),
        serde_json::to_string_pretty(view)
            .map_err(|e| format!("序列化服务器大模型插件失败：{e}"))?,
    )
    .map_err(|e| format!("保存服务器大模型插件失败：{e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LlmChatPluginView {
    pub type_id: i64,
    pub code: String,
    pub name: String,
    /// 固定资源 ID 十进制目录名，前端按它读 icon.svg。
    pub resource_dir: String,
    pub endpoint: String,
    pub model_code: String,
    pub model_name: String,
    pub installed_by: String,
    pub saved_at: i64,
}

pub fn plugin_file(dir: &Path) -> PathBuf {
    dir.join("a11_semantic_plugin.json")
}

pub fn llm_chat_plugin_file(dir: &Path) -> PathBuf {
    dir.join(LLM_CHAT_PLUGIN_FILE)
}

pub fn load_chat_plugin(dir: &Path) -> Result<Option<LlmChatPluginView>, String> {
    let path = llm_chat_plugin_file(dir);
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("读取聊天插件失败：{e}"))?;
    let view = serde_json::from_str(&text).map_err(|e| format!("聊天插件格式错误：{e}"))?;
    Ok(Some(view))
}

/// 保存/刷新设备大模型聊天插件：只落本机目录，不上传服务器。
/// 与所选语义模型共用一个资源目录（id=6），图标由盘古释放的 icon.svg 承担。
pub fn save_chat_plugin(
    dir: &Path,
    model_code: &str,
    installed_by: &str,
) -> Result<LlmChatPluginView, String> {
    let spec = model_spec(model_code)
        .ok_or_else(|| format!("未知的语义模型：{model_code}"))?;
    fs::create_dir_all(dir).map_err(|e| format!("创建客户端目录失败：{e}"))?;
    let view = LlmChatPluginView {
        type_id: RESOURCE_TYPE_LLM,
        code: LLM_CHAT_PLUGIN_CODE.to_string(),
        name: LLM_CHAT_PLUGIN_NAME.to_string(),
        resource_dir: plugin_resource_dir_name(),
        endpoint: LLM_CHAT_ENDPOINT.to_string(),
        model_code: spec.code.to_string(),
        model_name: spec.name.to_string(),
        installed_by: installed_by.to_string(),
        saved_at: crate::util::datetime_i64(),
    };
    let json = serde_json::to_string_pretty(&view)
        .map_err(|e| format!("序列化聊天插件失败：{e}"))?;
    fs::write(llm_chat_plugin_file(dir), &json)
        .map_err(|e| format!("保存聊天插件失败：{e}"))?;
    Ok(view)
}

pub fn load_plugin(dir: &Path) -> Result<Option<SemanticPluginView>, String> {
    let path = plugin_file(dir);
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("读取语义模型插件失败：{e}"))?;
    let mut view: SemanticPluginView =
        serde_json::from_str(&text).map_err(|e| format!("语义模型插件格式错误：{e}"))?;
    // 旧代号 qwen_17b 自动归一化为 1.7B，显示名同步对齐现行模型。
    if view.model_code != normalize_model_code(&view.model_code) {
        let spec = model_spec(&view.model_code).expect("兼容代号必有规格");
        view.model_code = spec.code.to_string();
        view.model_name = spec.name.to_string();
    }
    Ok(Some(view))
}

/// 保存所选语义模型为插件：只写本机目录，不碰服务器。
/// 同时把 `semantic_model` 同步进 `a11_settings.json`（若存在则保留其他字段）。
pub fn save_plugin(dir: &Path, model_code: &str) -> Result<SemanticPluginView, String> {
    let spec = model_spec(model_code)
        .ok_or_else(|| format!("未知的语义模型：{model_code}"))?;
    fs::create_dir_all(dir).map_err(|e| format!("创建客户端目录失败：{e}"))?;

    let view = SemanticPluginView {
        type_id: RESOURCE_TYPE_LLM,
        code: LOCAL_LLM_CODE.to_string(),
        name: LOCAL_LLM_NAME.to_string(),
        model_code: spec.code.to_string(),
        model_name: spec.name.to_string(),
        saved_at: crate::util::datetime_i64(),
    };
    let json = serde_json::to_string_pretty(&view)
        .map_err(|e| format!("序列化语义模型插件失败：{e}"))?;
    fs::write(plugin_file(dir), &json)
        .map_err(|e| format!("保存语义模型插件失败：{e}"))?;

    // 资源目录下同样放一份插件记录（与 HR/IT 图标目录同口径，便于按资源 ID 定位插件）。
    let res_dir = dir.join(plugin_resource_dir_name());
    fs::create_dir_all(&res_dir).map_err(|e| format!("创建插件资源目录失败：{e}"))?;
    fs::write(res_dir.join("plugin.json"), &json)
        .map_err(|e| format!("保存插件资源记录失败：{e}"))?;

    // 同步 a11_settings.json 的 semantic_model 字段，保留已有服务器地址等配置。
    let settings_path = dir.join("a11_settings.json");
    let mut root: serde_json::Value = if settings_path.is_file() {
        let text = fs::read_to_string(&settings_path)
            .map_err(|e| format!("读取本机设置失败：{e}"))?;
        serde_json::from_str(&text).unwrap_or(serde_json::json!({}))
    } else {
        serde_json::json!({})
    };
    if let Some(obj) = root.as_object_mut() {
        obj.insert(
            "semantic_model".to_string(),
            serde_json::Value::String(spec.code.to_string()),
        );
    }
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&root)
            .map_err(|e| format!("序列化本机设置失败：{e}"))?,
    )
    .map_err(|e| format!("写入本机设置失败：{e}"))?;

    // 工具列「设备大模型聊天」插件与语义模型同步（同属 id=6 / local_llm）。
    save_chat_plugin(dir, spec.code, "pangu")?;

    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_models_default_qwen_1_7b() {
        assert_eq!(SEMANTIC_MODELS.len(), 2);
        assert_eq!(DEFAULT_SEMANTIC_MODEL, SEMANTIC_MODEL_QWEN_1_7B);
        assert!(valid_model(SEMANTIC_MODEL_QWEN_1_7B));
        assert!(valid_model(SEMANTIC_MODEL_QWEN_17B)); // 旧代号兼容
        assert!(valid_model(SEMANTIC_MODEL_QWEN_4B));
        assert!(!valid_model("unknown"));
        assert_eq!(plugin_resource_dir_name(), "562949953421318");
    }

    #[test]
    fn model_code_name_and_gguf_are_consistent() {
        assert_eq!(model_file_name(SEMANTIC_MODEL_QWEN_1_7B), DEFAULT_MODEL_FILE);
        assert_eq!(model_file_name(SEMANTIC_MODEL_QWEN_17B), DEFAULT_MODEL_FILE);
        assert_eq!(
            model_file_name(SEMANTIC_MODEL_QWEN_4B),
            "Qwen3.5-4B-Q4_K_M.gguf"
        );
        let spec = model_spec(SEMANTIC_MODEL_QWEN_17B).unwrap();
        assert_eq!(spec.code, SEMANTIC_MODEL_QWEN_1_7B);
        assert_eq!(spec.name, "Qwen3 1.7B（Q4_K_M）");
    }

    #[test]
    fn save_and_load_plugin_local_only() {
        let dir = std::env::temp_dir().join(format!("a11_semantic_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let v = save_plugin(&dir, SEMANTIC_MODEL_QWEN_1_7B).unwrap();
        assert_eq!(v.type_id, RESOURCE_TYPE_LLM);
        assert_eq!(v.model_code, SEMANTIC_MODEL_QWEN_1_7B);
        assert_eq!(load_plugin(&dir).unwrap(), Some(v.clone()));
        let settings: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("a11_settings.json")).unwrap())
                .unwrap();
        assert_eq!(settings["semantic_model"], SEMANTIC_MODEL_QWEN_1_7B);

        // 旧插件文件（qwen_17b）读取时归一化，不乱、不丢
        let mut legacy = v.clone();
        legacy.model_code = SEMANTIC_MODEL_QWEN_17B.to_string();
        legacy.model_name = "阿里千问 17B".to_string();
        fs::write(
            plugin_file(&dir),
            serde_json::to_string_pretty(&legacy).unwrap(),
        )
        .unwrap();
        let loaded = load_plugin(&dir).unwrap().unwrap();
        assert_eq!(loaded.model_code, SEMANTIC_MODEL_QWEN_1_7B);
        assert_eq!(loaded.model_name, "Qwen3 1.7B（Q4_K_M）");

        // 切换选择即覆盖插件与设置
        save_plugin(&dir, SEMANTIC_MODEL_QWEN_4B).unwrap();
        assert_eq!(
            load_plugin(&dir).unwrap().unwrap().model_code,
            SEMANTIC_MODEL_QWEN_4B
        );
        // 聊天插件随语义模型写入，同属资源目录 id=6
        let chat = load_chat_plugin(&dir).unwrap().unwrap();
        assert_eq!(chat.code, LLM_CHAT_PLUGIN_CODE);
        assert_eq!(chat.resource_dir, plugin_resource_dir_name());
        assert_eq!(chat.installed_by, "pangu");
        assert_eq!(chat.model_code, SEMANTIC_MODEL_QWEN_4B);
        assert_eq!(chat.endpoint, LLM_CHAT_ENDPOINT);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_llm_plugin_is_separate_from_client() {
        let def = default_server_llm_plugin();
        assert_eq!(def.type_id, RESOURCE_TYPE_LLM);
        assert_eq!(def.model_code, SERVER_LLM_MODEL_CODE);
        assert_eq!(def.gguf_file, DEFAULT_MODEL_FILE);
        assert_eq!(def.port, SERVER_LLM_DEFAULT_PORT);
        assert_eq!(def.resource_id, crate::util::to_wire(RESOURCE_ID_SERVER_LLM.as_i64()));
        // 与客户端设备派生 service_res_id 来源不同，绝不撞
        let device_derived =
            crate::DefaultTimeId::new(123456).to_id(crate::model::id::IdKind::Resource);
        assert_ne!(RESOURCE_ID_SERVER_LLM.as_i64(), device_derived.as_i64());

        let dir = std::env::temp_dir().join(format!("a11_server_llm_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // 无文件时读默认，不写盘
        assert_eq!(load_server_llm_plugin(&dir).unwrap(), def);
        assert!(!server_llm_plugin_file(&dir).is_file());
        let mut edited = def.clone();
        edited.saved_at = 12345;
        save_server_llm_plugin(&dir, &edited).unwrap();
        assert_eq!(load_server_llm_plugin(&dir).unwrap(), edited);
        // 与客户端插件文件互不覆盖
        save_plugin(&dir, SEMANTIC_MODEL_QWEN_1_7B).unwrap();
        assert_eq!(load_server_llm_plugin(&dir).unwrap(), edited);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_llm_enabled_switch_defaults_true_and_honors_false() {
        let dir = std::env::temp_dir().join(format!(
            "a11_server_llm_switch_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(server_llm_enabled(&dir), "无配置文件按兼容默认启用");

        let mut edited = default_server_llm_plugin();
        edited.enabled = false;
        save_server_llm_plugin(&dir, &edited).unwrap();
        assert!(!server_llm_enabled(&dir), "显式关闭即停用");

        // 老配置缺 enabled 字段仍按启用兼容
        let mut raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(server_llm_plugin_file(&dir)).unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("enabled");
        fs::write(server_llm_plugin_file(&dir), raw.to_string()).unwrap();
        assert!(server_llm_enabled(&dir), "老配置缺字段兼容启用");

        let _ = fs::remove_dir_all(&dir);
    }
}
