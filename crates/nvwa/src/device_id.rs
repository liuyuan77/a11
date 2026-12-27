//! 本机设备 id（服务器配发的 i64 领域 Id，线上十进制串）落盘。
//!
//! 与「机器身份 MachineGuid」是两码事：MachineGuid 是装机时写死在注册表的 u128 指纹，
//! 设备 id 是 IT 确认后服务器配发、注入终端程序、与程序共存、可随资源区移交的身份。
//! 落盘位置：安装目录同级资源区 `<安装目录名>-resources/terminal.id`
//! （路径真源复用 `a11::db::resources_root_of_dir`，与A11服务/管理口同一规则）。
//!
//! 不随离线凭据 `nvwa_grant.json` 清除：凭据过期/设备被否只影响离线资格，
//! 已经配发的设备 id 是事实，保留本地供 IT 核对与移交。未确认时文件不存在/为空。

use a11::db::resources_root_of_dir;
use std::path::{Path, PathBuf};

/// 设备 id 文件名（存线上十进制串，即 i64 设备 id 的 wire 形式）。
pub const DEVICE_ID_FILE: &str = "terminal.id";

/// 由安装目录推导设备 id 文件路径。
pub fn path_of(install_dir: &Path) -> PathBuf {
    resources_root_of_dir(install_dir).join(DEVICE_ID_FILE)
}

/// 当前 exe 所在安装目录。
fn install_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "无法定位程序目录".to_string())
}

/// 资源区文件路径（运行时）。
pub fn path() -> Result<PathBuf, String> {
    Ok(path_of(&install_dir()?))
}

/// 确认后写入设备 id；目录不存在则建（绿色便携，无需提权）。
pub fn save(wire_id: &str) -> Result<PathBuf, String> {
    let id = wire_id.trim();
    if id.is_empty() {
        return Err("设备 id 为空，不写入".to_string());
    }
    let p = path()?;
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&p, id).map_err(|e| e.to_string())?;
    Ok(p)
}

/// 读取已落本地的设备 id；文件不存在或空则返回 None。
/// 供 IT 核对 / 移交时读取（当前仅保存侧被调用，读取侧保留 API）。
#[allow(dead_code)]
pub fn load() -> Option<String> {
    let p = path().ok()?;
    let s = std::fs::read_to_string(p).ok()?;
    let id = s.trim().to_string();
    if id.is_empty() { None } else { Some(id) }
}

/// 供测试：向指定安装目录写入。
fn save_to(install_dir: &Path, wire_id: &str) -> Result<PathBuf, String> {
    let id = wire_id.trim();
    if id.is_empty() {
        return Err("设备 id 为空，不写入".to_string());
    }
    let p = path_of(install_dir);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&p, id).map_err(|e| e.to_string())?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_sibling_resources_dir() {
        let install = Path::new("D:/Program Files/a11");
        let p = path_of(install);
        assert_eq!(p, PathBuf::from("D:/Program Files/a11-resources/terminal.id"));
    }

    #[test]
    fn save_then_roundtrip_and_empty_rejected() {
        let base = std::env::temp_dir().join(format!("a11_devid_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let install = base.join("a11");
        let p = save_to(&install, " 123456789 \n").expect("save ok");
        assert!(p.exists(), "文件应写入资源区");
        assert_eq!(std::fs::read_to_string(&p).unwrap().trim(), "123456789");
        assert!(save_to(&install, "  ").is_err(), "空 id 不写入");
        let _ = std::fs::remove_dir_all(&base);
    }
}
