//! 盘古：a11 本地初始化工具（egui GUI + 无界面 CLI）。
//!
//! 唯一建库入口：花名册解析、批量写库、设备补录、移交只在这里做；A11服务只打开
//! 既有库，不建库、不迁移、不注入种子（避免A11服务自动生成身份的后门）。
//! 设备采集由 `collector.exe`（原 asset.exe）承接：导出资产表 / 采集数据 JSON，或以 1 号匿名用户发终端确认流程；开天时只顺手补录本机设备。
//!
//! 保留号：0 = 无资源哨兵，1 = 资产匿名用户，11 = 创世账号 PANGU。
//! 四个固定资源锚点（信息 1 / 调度 2 / HR 3 / IT 4）owner 均挂 PANGU。
//!
//! 建库产出：资源调度中心 `a11_center.db`（人/部门/设备的派生副本），
//! 三源（人事 `a11_hr.db` / IT `a11_it.db` / 信息 `a11_info.db`），
//! 以及增量链 `a11_chain.db`、会话库 `a11_message.db`、独立流程库 `a11_flow.db`。
//!
//! GUI 三页签：
//! - 开天：选花名册 → 预览 → 选库位置 → 建库 → 起服务器 → 注入通讯录 → 盘古发首次全量包 → 起 A11桌面 → 提示保留/删除盘古；
//! - 分发：勾选人事/设备 → 填目标工号 → 上传挂流程，等设备上线再下发；
//! - 移交：中心库交本机服务器（自持），HR/IT 交具体人（对方在 A11 确认）。
//!
//! 装机顺序（12-18 定调，CLI 与 GUI 一致）：建库（含双写/锚点绑机）→ 起服务器 →
//! 注入通讯录（花名册 Excel）→ 盘古带设备发 start=0 全量包（按普通判权、无特殊通道）→
//! 起 A11桌面 → 完成后提示保留/删除盘古 exe。口令取建库 seed 同一常量。
//!
//! CLI（供 e2e 等自动化使用，不开窗口）：
//! - `--init <库路径> [--roster <花名册.xlsx>]`    完整建库 + 上述装机链路；
//! - `--init-slim <库路径>`                       瘦身建库（重建，不在线迁移）；
//! - `--transfer <库路径> --hr <工号> --it <工号>`  移交（须停服）。
//!
//! 导入/写库/上传/移交走后台线程（argon2 逐个哈希），进度经 channel 回传，界面不假死。

// release 作为 Windows GUI 程序发布，双击运行不弹 cmd 窗口（debug 保留控制台便于调试）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::mpsc::{channel, Receiver};
use std::thread;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
// 无窗口启动A11服务/A11 客户端：GUI 工具双击时不闪控制台。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

use anyhow::Context as _;
use eframe::egui;
use rfd::FileDialog;

use a11::model::SystemTimeId;
use a11::roster::{parse_roster, write_users, ImportSkipped, RosterUser};

mod db_preview;
mod dispatch;
mod migration;
use db_preview::DbPreview;

// build.rs 生成：开天时释放到安装目录的运行时程序（server/a11/collector）。
// 发布包由 scripts/sync-release.ps1 把 exe 放进 crates/pangu/assets/ 编进本工具；
// 开发构建缺资源时为空切片，释放逻辑跳过。
mod embedded_runtime {
    include!(concat!(env!("OUT_DIR"), "/embedded_runtime.rs"));
}

/// 默认A11服务配置：让开天目录拷到A11服务后可直接启动（阈值/端口走内置默认）。
const DEFAULT_SERVER_JSON: &str = "{\n  \"addr\": \"0.0.0.0:42024\",\n  \"manage_port\": 42025\n}\n";

/// 安装目录 = 中心库所在目录。相对路径（如 a11_center.db）取当前工作目录。
fn install_dir_of(db_path: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(db_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
    }
}

/// 默认服务目录 / 终端目录：普通用户可写、无需管理员权限的用户目录。
/// 旧默认 C:\Program Files\a11 在普通用户下无写权限（create_dir_all 报 os error 5），
/// 改为 %LOCALAPPDATA%\a11（当前用户 FullControl，任何 Windows 机器都存在）。
/// 两者默认相同即合并部署；分开时：
/// - 服务目录：server.exe + 中心库/链库/流程库/info + HR 源库（A11服务 open_db 强制 ATTACH）+ server.json/tls/日志；
/// - 终端目录：a11.exe + collector.exe + it_owner×2 + IT 源库 + HR/IT 图标 + 设备 id。
/// pangu.exe 所在的发布包子目录只作为散装源，不决定安装目标。
static DEFAULT_INSTALL_DIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn default_install_dir() -> &'static str {
    DEFAULT_INSTALL_DIR
        .get_or_init(|| {
            #[cfg(windows)]
            if let Ok(base) = std::env::var("LOCALAPPDATA") {
                if !base.trim().is_empty() {
                    return std::path::Path::new(&base).join("a11").display().to_string();
                }
            }
            // 非 Windows 或环境变量缺失时的回退（自定义安装仍可在 GUI 里手填任意路径）。
            if let Some(home) = std::env::var_os("HOME") {
                if !home.is_empty() {
                    return std::path::Path::new(&home).join("a11").display().to_string();
                }
            }
            "a11".to_string()
        })
        .as_str()
}

fn default_service_dir() -> String {
    default_install_dir().to_string()
}

fn default_terminal_dir() -> String {
    default_install_dir().to_string()
}

/// GUI 默认中心库路径 = 服务目录\a11_center.db（中心库归A11服务）。
fn default_db_path() -> String {
    std::path::Path::new(&default_service_dir())
        .join("a11_center.db")
        .display()
        .to_string()
}

/// 本机设备补录到 IT 源库（盘古本地 IT 资源，不移交服务器）。
///
/// 开天铺路（2026-12-21 定调）严格走「源库 → 增量链库 → 中心库」三步：设备只在这里写 IT 源库，
/// 随后由 `bootstrap_center_via_chain` 打包成 IT 全量包、本地入链、`project_sources` 投影进中心库，
/// **不在本函数直接写中心库**（否则跳过链库、破坏投影口径）。
/// `center` 参数仅为旧调用点兼容保留，现行开天路径一律传 None。
fn seed_local_terminals(
    db_path: &str,
    center: Option<&a11::rusqlite::Connection>,
    ids: &mut SystemTimeId,
    source: &str,
    log: impl Fn(String),
    it_path_override: Option<std::path::PathBuf>,
) {
    let it_path = it_path_override.unwrap_or_else(|| a11::db::resource_db_path(db_path));
    if let Ok(it_conn) = a11::rusqlite::Connection::open(&it_path) {
        let _ = a11::db::ensure_guid_le_format(&it_conn, "main");
        match a11_terminal::seed_local_terminal_as_pangu(&it_conn, ids, source) {
            Ok(Some(msg)) => log(format!("[设备/IT源库] {msg}")),
            Ok(None) => log("[设备/IT源库] 未补录（已存在或无 MachineGuid）".to_string()),
            Err(e) => log(format!("[设备/IT源库] 补录失败（不影响建库）：{e:#}")),
        }
    }
    if let Some(conn) = center {
        match a11_terminal::seed_local_terminal_as_pangu(conn, ids, source) {
            Ok(Some(msg)) => log(format!("[设备/中心库] {msg}")),
            Ok(None) => log("[设备/中心库] 未补录（已存在或无 MachineGuid）".to_string()),
            Err(e) => log(format!("[设备/中心库] 补录失败（不影响建库）：{e:#}")),
        }
        // 双写之后终端 id 已落中心库，紧接着把 HR/IT 锚点资源绑到这台本机终端。
        bind_anchor_resources_to_terminal(conn, &log);
    }
}

/// 开天铺路（2026-12-21 定调）：按「源库 → 增量链库 → 中心库」三步把铺路数据落进中心库。
///
/// 次序严格对齐用户口径，**不直接写中心库**：
/// 1. 本地用户 1/11：写 HR 源库（从中心库创世种子搬运，密码哈希原样保留）；
/// 2. 本机设备：`seed_local_terminals` 已写 IT 源库（调用方须先调用）；
/// 3. 两条源库各打一条 `start=0` 全量包，本地直写 `chain.deltas`（「采集后发给自己的省略」），
///    再由 `project_sources` 从链库投影出中心库的 users(1/11) 与 terminals(本机设备)；
/// 4. 最后把 HR/IT 锚点资源绑到本机设备，判权链闭合。
///
/// 这样中心库里 1/11 与设备都来自链库投影、与运行期同一口径，无直接注入旁路；
/// 盘古随后按 A11 规则登录上传全量包时即可走普通判权。
///
/// `conn` 须是建库时 ATTACH 了 hr/chain 的连接（create_db_at_slim 返回值），且为可变借用。
fn bootstrap_center_via_chain(
    conn: &mut a11::rusqlite::Connection,
    hr_path: &std::path::Path,
    it_path: &std::path::Path,
    log: impl Fn(String),
) -> anyhow::Result<()> {
    let now = a11::util::datetime_i64();

    // ① 本地用户 1/11 → HR 源库。中心库 main.users 已有建库 seed（含密码哈希），
    //    列结构与 hr.users 一致（id/password/name/phone/email），原样搬运、幂等。
    match conn.execute(
        "INSERT OR IGNORE INTO hr.users (id,password,name,phone,email) \
         SELECT id,password,name,phone,email FROM main.users WHERE id IN (?1,?2)",
        a11::rusqlite::params![a11::db::ASSET_ANON_ID, a11::db::PANGU_ID],
    ) {
        Ok(n) => log(format!("[铺路/HR源库] 创世账号 1/11 写入 {n} 行")),
        Err(e) => log(format!("[铺路/HR源库] 写账号失败：{e:#}")),
    }

    // ② 两条源库 → 两条全量包 → 本地写链库并投影中心库。
    //    HR 包含种子（1/11），IT 包含上一步已 seed 的本机设备。
    let hr_block = dispatch::build_hr_full_with_seeds(
        &hr_path.to_string_lossy(), now,
    ).context("铺路构造 HR 全量包失败")?;
    let it_block = dispatch::build_it_full(
        &it_path.to_string_lossy(), now,
    ).context("铺路构造 IT 全量包失败")?;

    // 链库留痕按A11服务正常上传同口径：device_id=本机 MachineGuid，uploader=盘古工号 wire。
    // 与后续盘古普通登录上传的两条正式包保持一致，历史里不留占位串。
    let device_id = a11_terminal::collect().machine_guid.to_wire();
    let uploader = a11::util::to_wire(a11::db::PANGU_ID);
    for (name, block) in [("人事", &hr_block), ("IT", &it_block)] {
        a11::db::seed_chain_full_and_project(conn, block, now, &device_id, &uploader)
            .with_context(|| format!("铺路 {name} 全量包入链/投影失败"))?;
        log(format!("[铺路/链库] {name}全量包已入链并从链库投影中心库"));
    }

    // ③ 锚点资源绑到本机设备：判权链（设备已登记 + 显式绑定 + owner 一致）闭合。
    bind_anchor_resources_to_terminal(conn, &log);
    Ok(())
}

/// 锚点资源（HR/IT）绑定当前设备：`main.resources.terminal_id` ← 本机终端 id。
///
/// 为什么必须绑（12-18 09:08 用户定调，12-21 修正铺路口径）：
/// - 盘古首次上传与普通客户端走**同一套**服务器写权检查 `check_write_auth`
///   （设备已登记 → 资源有显式修改终端 → 绑定终端==当前设备 → 设备归属==资源拥有者），
///   **不设特殊通道、不存在绕开**；
/// - 开天初期服务器尚未启动，**盘古就是服务器**——设备经 `bootstrap_center_via_chain`
///   走「IT 源库 → 增量链库 → 投影」进 `main.terminals`（owner=11），这里再补上资源绑定，
///   写权链由此闭合，装机后盘古自己上传（`start=0` 全量包）即按普通规则通过。
/// - 漏绑的后果：`check_write_auth` 的 `explicit.ok_or_else` 直接报「尚未绑定修改终端」
///   （`resource_route` 不再回退名下首个终端）。
fn bind_anchor_resources_to_terminal(conn: &a11::rusqlite::Connection, log: impl Fn(String)) {
    let guid = a11_terminal::collect().machine_guid;
    if guid.is_zero() {
        log("[资源绑定] HR/IT 锚点未绑定（本机无 MachineGuid）".to_string());
        return;
    }
    let tid: Option<i64> = conn
        .query_row(
            "SELECT id FROM main.terminals WHERE machine_guid=?1",
            a11::rusqlite::params![guid.to_sql()],
            |r| r.get(0),
        )
        .ok();
    let Some(tid) = tid else {
        log("[资源绑定] HR/IT 锚点未绑定（中心库终端表未命中本机设备）".to_string());
        return;
    };
    // 只绑仍属盘古且未绑的锚点（幂等：已有绑定/已移交不动）。
    match conn.execute(
        "UPDATE main.resources SET terminal_id=?1 \
         WHERE id IN (?2, ?3) AND owner_id=?4 AND terminal_id=0",
        a11::rusqlite::params![
            tid,
            a11::model::RESOURCE_ID_HR.as_i64(),
            a11::model::RESOURCE_ID_IT.as_i64(),
            a11::db::PANGU_ID,
        ],
    ) {
        Ok(n) => log(format!(
            "[资源绑定] HR/IT 锚点资源已绑定当前设备（terminal={tid}，改动 {n} 行）"
        )),
        Err(e) => log(format!("[资源绑定] HR/IT 锚点绑定失败（不影响建库）：{e:#}")),
    }
}

/// 停掉正在运行的A11服务（建库前必须先停，否则库文件被占用/覆盖）。
/// 探测业务口/管理口，在监听则用 taskkill 结束 server.exe；返回是否实际停了。
fn stop_server_if_running(log: &impl Fn(String)) -> bool {
    if !port_listening(42024) && !port_listening(42025) {
        return false;
    }
    log("[检查] 检测到A11服务正在运行，先停服再建库…".to_string());
    #[cfg(windows)]
    {
        match std::process::Command::new("taskkill")
            .args(["/F", "/IM", "server.exe"])
            .output()
        {
            Ok(o) if o.status.success() => log("[检查] A11服务已停止".to_string()),
            Ok(o) => log(format!(
                "[检查] 停服命令未成功：{}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => log(format!("[检查] 停服失败：{e}")),
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
    true
}

/// 建库前的覆盖保护：停服 + 把已存在的库改名备份（带时间戳），绝不覆盖原内容。
/// 返回提示列表（含每个旧库的备份路径与迁移提示）。
fn prepare_for_create(
    db_path: &str,
    res_root: Option<&std::path::Path>,
    log: &impl Fn(String),
) -> anyhow::Result<Vec<String>> {
    let mut notes = Vec::new();
    stop_server_if_running(log);

    let stamp = a11::util::datetime_i64();
    // HR/IT 源库属用户侧可移交资源：两目录分离时从终端目录派生，单目录（CLI）回退到 db_path。
    let (hr_path, it_path) = match res_root {
        Some(root) => (
            a11::db::hr_db_path_of_dir(root),
            a11::db::resource_db_path_of_dir(root),
        ),
        None => (a11::db::hr_db_path(db_path), a11::db::resource_db_path(db_path)),
    };
    let targets = [
        std::path::PathBuf::from(db_path),
        a11::db::chain_db_path(db_path),
        a11::db::flow_db_path(db_path),
        a11::db::info_db_path(db_path),
        // 会话库 a11_message.db 已废除（2026-12-18）：如旧库残留，单独清理，不再纳入开天备份链。
        hr_path,
        it_path,
    ];
    for path in targets {
        if !path.is_file() {
            continue;
        }
        let mut backup = path.clone().into_os_string();
        backup.push(format!(".bak.{stamp}"));
        let backup = std::path::PathBuf::from(backup);
        std::fs::rename(&path, &backup)
            .with_context(|| format!("备份旧库失败：{} → {}", path.display(), backup.display()))?;
        notes.push(format!(
            "[保护] 旧库已备份：{} → {}（如含他人资源，请把备份整体迁移到目标设备）",
            path.display(),
            backup.display()
        ));
    }
    if notes.is_empty() {
        notes.push("[保护] 未发现同名库，直接新建".to_string());
    }
    Ok(notes)
}

/// 发布包目录 = pangu.exe 所在目录。运行时 exe 与 pangu.exe 散装同放于此，
/// 开天时从这里复制到安装目录（不再 include_bytes! 内嵌进 pangu.exe）。
fn package_dir() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|x| x.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// 把散装运行时 exe 从发布包目录复制到服务目录与终端目录（两套各自完整）。
/// 源缺失时明确报错列出文件名（不再静默跳过——缺运行时会导致开完天无法启动）。
/// 返回释放说明供 GUI/CLI 输出。
fn release_runtime(service_dir: &std::path::Path, terminal_dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
    release_runtime_from(&package_dir(), service_dir, terminal_dir)
}

/// 全部运行时 exe 名单（发布包里与 pangu.exe 散装同放）。
const RUNTIME_EXES: [&str; 4] = ["server.exe", "collector.exe", "a11.exe", "it_owner.exe"];

/// 源与目标是否同一个已存在文件。CLI 单目录语义下发布包=安装目录，
/// 此时 `fs::copy` 会报 os error 32 并中断整个释放流程；先识别再跳过。
fn same_existing_file(from: &std::path::Path, to: &std::path::Path) -> bool {
    match (from.canonicalize(), to.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// 递归复制前端网页核心：顶层 `dl/` 是下载包（约 1GB，与页面访问无关），不随开天释放。
/// 源=目标的文件跳过（发布包=安装目录的幂等语义，避免 os error 32 与重复写）。返回复制文件数。
fn copy_frontend_core(
    src_root: &std::path::Path,
    dst_root: &std::path::Path,
) -> anyhow::Result<usize> {
    use std::fs;
    let mut copied = 0usize;
    let mut stack = vec![std::path::PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let from_dir = src_root.join(&rel);
        let to_dir = dst_root.join(&rel);
        fs::create_dir_all(&to_dir)
            .with_context(|| format!("创建前端目录失败：{}", to_dir.display()))?;
        for ent in fs::read_dir(&from_dir)
            .with_context(|| format!("读取前端目录失败：{}", from_dir.display()))?
        {
            let ent = ent.with_context(|| "读取前端条目失败")?;
            let name = ent.file_name();
            // 仅排除顶层 dl/；子目录同名不影响网页资源。
            if rel.as_os_str().is_empty() && name.as_os_str() == std::ffi::OsStr::new("dl") {
                continue;
            }
            let from = ent.path();
            let rel_next = rel.join(&name);
            let ft = ent
                .file_type()
                .with_context(|| format!("读取文件类型失败：{}", from.display()))?;
            if ft.is_dir() {
                stack.push(rel_next);
            } else if ft.is_file() {
                let to = dst_root.join(&rel_next);
                if same_existing_file(&from, &to) {
                    continue;
                }
                fs::copy(&from, &to).with_context(|| {
                    format!("复制前端资源失败：{} → {}", from.display(), to.display())
                })?;
                copied += 1;
            }
        }
    }
    Ok(copied)
}

/// release_runtime 的可测核心：src=发布包目录；service_dir/terminal_dir=两个安装目录。
/// 两目录都放全套 exe（"两套各自完整"）；server.json/图标两边都放，各自可独立拷走；
/// IT 插件 exe 额外放终端目录的资源区（与 IT 源库同区，供 A11 按自身目录反推定位）。
fn release_runtime_from(
    src: &std::path::Path,
    service_dir: &std::path::Path,
    terminal_dir: &std::path::Path,
) -> anyhow::Result<Vec<String>> {
    use std::fs;
    for (label, dir) in [("服务目录", service_dir), ("终端目录", terminal_dir)] {
        fs::create_dir_all(dir)
            .with_context(|| format!("创建{label}失败：{}", dir.display()))?;
    }
    let mut notes = Vec::new();
    let mut missing: Vec<String> = Vec::new();

    // 先核对源齐全，缺则一次性列全（避免复制到一半才失败）。
    for name in RUNTIME_EXES {
        if !src.join(name).is_file() {
            missing.push(name.to_string());
        }
    }
    if !missing.is_empty() {
        anyhow::bail!(
            "发布包缺少运行时程序：{}。请把这些 exe 与 pangu.exe 放在同一目录（{}）",
            missing.join("、"),
            src.display()
        );
    }

    // 两套各自完整：每个目录都放全套 4 个 exe。
    for (label, dir) in [("服务", service_dir), ("终端", terminal_dir)] {
        for name in RUNTIME_EXES {
            let from = src.join(name);
            let target = dir.join(name);
            if same_existing_file(&from, &target) {
                notes.push(format!(
                    "[安装] {name} 已在{label}目录（发布包=安装目录），跳过自复制"
                ));
                continue;
            }
            fs::copy(&from, &target).with_context(|| {
                format!("复制 {name} 失败：{} → {}", from.display(), target.display())
            })?;
            notes.push(format!("[安装] 已复制 {name} → {label}目录 {}", target.display()));
        }
    }

    // IT 编辑插件 → 终端目录的独立 IT 资源区（可整体移交，与 IT 源库同区）。
    let it_res_dir = a11::db::resource_db_path_of_dir(terminal_dir)
        .parent()
        .unwrap_or(terminal_dir)
        .to_path_buf();
    fs::create_dir_all(&it_res_dir)
        .with_context(|| format!("创建 IT 资源目录失败：{}", it_res_dir.display()))?;
    for name in ["it_owner.exe"] {
        let from = src.join(name);
        let target = it_res_dir.join(name);
        if same_existing_file(&from, &target) {
            notes.push(format!("[安装] {name} 已在 {}", target.display()));
            continue;
        }
        fs::copy(&from, &target)
            .with_context(|| format!("复制 {name} 失败：{} → {}", from.display(), target.display()))?;
        notes.push(format!("[安装] 已复制 {name} → {}", target.display()));
    }

    // 插件图标：与 a11.exe 同级的「资源 ID 十进制」目录下，统一文件名 icon.svg。
    // 目录口径见《A11桌面资源目录与装机定调.md》：HR id=3 → 562949953421315，
    // IT id=4 → 562949953421316；前端「有就显示、没有就不显示」。
    // 两套都放图标，保证各自完整（A11 实际读终端目录那份）。
    for (area, dir_name, bytes) in [
        (
            "HR",
            a11::model::RESOURCE_ID_HR.as_i64().to_string(),
            embedded_runtime::HR_ICON_SVG,
        ),
        (
            "IT",
            a11::model::RESOURCE_ID_IT.as_i64().to_string(),
            embedded_runtime::IT_ICON_SVG,
        ),
        (
            "LLM",
            a11::semantic_model::plugin_resource_dir_name(),
            embedded_runtime::LLM_ICON_SVG,
        ),
    ] {
        if bytes.is_empty() {
            notes.push(format!("[安装] {area} 图标未打包（开发构建），跳过"));
            continue;
        }
        for dir in [service_dir, terminal_dir] {
            let target_dir = dir.join(&dir_name);
            fs::create_dir_all(&target_dir)
                .with_context(|| format!("创建 {area} 资源目录失败：{}", target_dir.display()))?;
            let target = target_dir.join("icon.svg");
            fs::write(&target, bytes)
                .with_context(|| format!("释放 {area} 图标失败：{}", target.display()))?;
            notes.push(format!("[安装] 已释放 {area} 图标 → {}", target.display()));
        }
    }

    // 前端网页核心：42024 业务口靠 cwd 下的 frontend/ 提供页面（http.rs ServeDir）。
    // 发布包 pangu\frontend\ 只带网页核心（排除 dl/ 下载包），开天时释放到两套目录；
    // 发布包没带前端（开发构建）则跳过，不阻断开天。
    let src_frontend = src.join("frontend");
    if src_frontend.is_dir() {
        for (label, dir) in [("服务", service_dir), ("终端", terminal_dir)] {
            let dst_frontend = dir.join("frontend");
            let n = copy_frontend_core(&src_frontend, &dst_frontend)
                .with_context(|| format!("释放{label}目录前端失败"))?;
            notes.push(format!(
                "[安装] 已释放前端网页核心（{n} 个文件）→ {label}目录 {}",
                dst_frontend.display()
            ));
        }
    } else {
        notes.push(format!(
            "[安装] 发布包未带 frontend（开发构建），跳过前端释放：{}",
            src_frontend.display()
        ));
    }

    // 下载页两个程序：index.html 的 dl/a11.exe 与 dl/collector.exe 由业务口（42024）
    // 从 cwd/frontend 提供；前端核心刻意排除 dl/（下载包体积大），故这里从发布包根目录
    // 把它们补复制到服务目录 frontend/dl/，让下载页开箱可用。只放服务目录——下载是业务口能力。
    let dl_dir = service_dir.join("frontend").join("dl");
    fs::create_dir_all(&dl_dir)
        .with_context(|| format!("创建下载目录失败：{}", dl_dir.display()))?;
    for name in ["a11.exe", "collector.exe"] {
        let from = src.join(name);
        let to = dl_dir.join(name);
        if same_existing_file(&from, &to) {
            notes.push(format!("[安装] 下载程序 {name} 已在 {}", to.display()));
            continue;
        }
        fs::copy(&from, &to).with_context(|| {
            format!("复制下载程序 {name} 失败：{} → {}", from.display(), to.display())
        })?;
        notes.push(format!("[安装] 已补复制下载程序 {name} → {}", to.display()));
    }

    // server.json 不覆盖用户已有配置（拷到A11服务后可能已按现场改过）。两套都写。
    for (label, dir) in [("服务", service_dir), ("终端", terminal_dir)] {
        let cfg = dir.join("server.json");
        if !cfg.exists() {
            fs::write(&cfg, DEFAULT_SERVER_JSON)
                .with_context(|| format!("写入默认 server.json 失败：{}", cfg.display()))?;
            notes.push(format!("[安装] 已写入默认 server.json → {label}目录 {}", cfg.display()));
        } else {
            notes.push(format!("[安装] {label}目录 server.json 已存在，保留现场配置"));
        }
    }
    // 默认语义模型插件（Qwen3 1.7B / Qwen3-1.7B-Q4_K_M.gguf）→ 第一个 A11 客户端（终端目录）。
    // 幂等：已有用户选定的模型则保留，首次装机预装默认。
    let plugin = match a11::semantic_model::load_plugin(terminal_dir)
        .map_err(|e| anyhow::anyhow!("读取语义模型插件失败：{e}"))?
    {
        Some(existing) => existing,
        None => a11::semantic_model::save_plugin(
            terminal_dir,
            a11::semantic_model::DEFAULT_SEMANTIC_MODEL,
        )
        .map_err(|e| anyhow::anyhow!("添加默认语义模型插件失败：{e}"))?,
    };
    notes.push(format!(
        "[安装] 已添加默认语义模型插件：{} → 第一个 A11 客户端 {}",
        plugin.model_name,
        terminal_dir.display()
    ));
    let chat = a11::semantic_model::load_chat_plugin(terminal_dir)
        .map_err(|e| anyhow::anyhow!("读取聊天插件失败：{e}"))?;
    if let Some(chat) = chat {
        notes.push(format!(
            "[安装] 已预装工具列插件：{}（{} / 图标 {}）→ {}",
            chat.name, chat.code, chat.resource_dir, terminal_dir.display()
        ));
    }
    Ok(notes)
}

/// CLI：把默认语义模型（Qwen3 1.7B）作为插件添加到第一个 A11 客户端。
/// 用法：pangu.exe --add-semantic-plugin [客户端目录] [--model qwen3_1_7b|qwen_3_5_4b]
fn cli_add_semantic_plugin(args: &[String]) -> anyhow::Result<()> {
    let mut dir: Option<std::path::PathBuf> = None;
    let mut model = a11::semantic_model::DEFAULT_SEMANTIC_MODEL.to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--model" if i + 1 < args.len() => {
                model = args[i + 1].clone();
                i += 2;
            }
            other if !other.starts_with("--") => {
                dir = Some(std::path::PathBuf::from(other));
                i += 1;
            }
            other => anyhow::bail!("未知参数：{other}"),
        }
    }
    let target = match dir {
        Some(d) => d,
        None => std::env::current_exe()?
            .parent()
            .ok_or_else(|| anyhow::anyhow!("无法定位程序目录"))?
            .to_path_buf(),
    };
    let view = a11::semantic_model::save_plugin(&target, &model)
        .map_err(|e| anyhow::anyhow!("添加语义模型插件失败（{}）：{e}", target.display()))?;
    println!(
        "[pangu] 已添加语义模型插件：{}（{}，类型 {} / {}）→ 第一个 A11 客户端 {}",
        view.model_name, view.model_code, view.type_id, view.code, target.display()
    );
    if let Ok(Some(chat)) = a11::semantic_model::load_chat_plugin(&target) {
        if !embedded_runtime::LLM_ICON_SVG.is_empty() {
            let icon_dir = target.join(&chat.resource_dir);
            let _ = std::fs::create_dir_all(&icon_dir);
            let _ = std::fs::write(icon_dir.join("icon.svg"), embedded_runtime::LLM_ICON_SVG);
        }
        println!(
            "[pangu] 工具列插件已就绪：{}（{} / 图标 {}）",
            chat.name, chat.code, chat.resource_dir
        );
    }
    // 中心库可写时顺带补播种 id=6 local_llm 类型（不改程序、不覆盖已有记录）。
    let center_db = target.join("a11_center.db");
    if center_db.is_file() {
        match a11::rusqlite::Connection::open(&center_db) {
            Ok(conn) => match a11::resource_types::seed_resource_types(&conn) {
                Ok(n) => println!("[pangu] local_llm 资源类型播种：新增 {n} 条"),
                Err(e) => eprintln!("[pangu] 资源类型播种跳过：{e}"),
            },
            Err(e) => eprintln!("[pangu] 中心库暂不可写，跳过资源类型播种：{e}"),
        }
    }
    Ok(())
}

/// 探测本机端口是否已监听（避免与登录自启的计划任务重复起服务）。
fn port_listening(port: u16) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let addr = ("127.0.0.1", port).to_socket_addrs().ok().and_then(|mut a| a.next());
    match addr {
        Some(a) => TcpStream::connect_timeout(&a, std::time::Duration::from_millis(300)).is_ok(),
        None => false,
    }
}

/// 一键拉起A11服务：设好库/证书环境变量，无窗口脱离启动 server.exe。
///
/// 业务口 42024 已监听（服务在跑）则跳过，避免与登录自启计划任务双开抢端口。
/// 返回一句说明供 GUI 日志 / CLI 输出。
fn launch_server(dir: &std::path::Path, center_db: &str) -> anyhow::Result<String> {
    let exe = dir.join("server.exe");
    if !exe.is_file() {
        anyhow::bail!("安装目录缺少 server.exe：{}（发布包未打包该资源？）", exe.display());
    }
    if port_listening(42024) {
        return Ok("[服务] 业务口 42024 已在监听，服务运行中，跳过拉起".to_string());
    }
    // 子进程的 stdout/stderr/stdin 不继承父进程：CLI 调用时若继承会挂住调用方管道
    // （server 生命周期长于 pangu）。stdout 追加到 server.log，stderr 到独立文件。
    use std::fs::OpenOptions;
    use std::process::Stdio;
    let out = OpenOptions::new()
        .create(true).append(true).open(dir.join("server.log"))
        .context("打开 server.log 失败")?;
    let err = OpenOptions::new()
        .create(true).append(true).open(dir.join("server.err.log"))
        .context("打开 server.err.log 失败")?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("0.0.0.0:42024")
        .current_dir(dir)
        .env("A11_TLS", "1")
        .env("A11_DB", center_db)
        .env("A11_AUDIT_LOG", dir.join("a11_audit.log"))
        .env("A11_TLS_CERT", dir.join("tls").join("a11_cert.pem"))
        .env("A11_TLS_KEY", dir.join("tls").join("a11_key.pem"))
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let child = cmd
        .spawn()
        .with_context(|| format!("启动 server.exe 失败：{}", exe.display()))?;
    Ok(format!("[服务] server.exe 已拉起（PID {}），监听 0.0.0.0:42024", child.id()))
}

/// 启动安装目录里的 A11桌面（工作目录设为安装目录，它据此找中心库与设置）。
fn launch_nvwa(dir: &std::path::Path) -> anyhow::Result<()> {
    let exe = dir.join("a11.exe");
    if !exe.is_file() {
        anyhow::bail!("安装目录缺少 a11.exe：{}（发布包未打包该资源？）", exe.display());
    }
    std::process::Command::new(&exe)
        .current_dir(dir)
        .spawn()
        .with_context(|| format!("启动 a11.exe 失败：{}", exe.display()))?;
    Ok(())
}

/// 等待A11服务业务口就绪：`launch_server` 是异步拉起，上传前要等端口真正监听。
/// 端口本已在监听（服务在跑）则立即返回 true。超时只警告不致命。
fn wait_for_server_ready(log: &impl Fn(String)) -> bool {
    for _ in 0..30 {
        if port_listening(42024) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    log("[服务] 等待 15 秒后业务口 42024 仍未监听，跳过首次全量包上传".to_string());
    false
}

/// 装机后半段（12-18 定调顺序）：等服务器就绪 → 盘古带设备登录发首次全量包 →
/// 启动 A11桌面。口令取建库 seed 同一初始口令（`PANGU_INITIAL_PASSWORD`），
/// 设备取本机 MachineGuid（与双写/锚点补绑同一台），全部按普通客户端规则、无特殊通道。
fn upload_full_and_launch_nvwa(
    _db_path: &str,
    service_dir: &std::path::Path,
    terminal_dir: &std::path::Path,
    log: &impl Fn(String),
) -> anyhow::Result<()> {
    if !wait_for_server_ready(log) {
        return Ok(()); // 库已建好、服务可能由计划任务稍后拉起；不阻断装机
    }
    let machine_guid = a11_terminal::collect().machine_guid.to_wire();
    if machine_guid.is_empty() {
        log("[全量包] 未取到本机 MachineGuid，跳过首次全量包上传".to_string());
    } else {
        let now = a11::util::datetime_i64();
        // 铁律：服务与用户是两个独立单元、库不公用。HR / IT 源库都跟终端目录
        // （用户侧可移交资源，A11 按自身目录反推资源区）；A11服务只从 chain 投影，不读源库。
        let hr_db = a11::db::hr_db_path_of_dir(terminal_dir).to_string_lossy().into_owned();
        let it_db = a11::db::resource_db_path_of_dir(terminal_dir).to_string_lossy().into_owned();
        let hr_block = dispatch::build_hr_full(&hr_db, now)?;
        let it_block = dispatch::build_it_full(&it_db, now)?;
        dispatch::upload_full_blocks(
            &machine_guid,
            a11::db::PANGU_INITIAL_PASSWORD,
            &hr_block,
            &it_block,
            log,
        )?;
    }
    let _ = service_dir; // A11 从终端目录启动；服务目录仅用于上面的库路径口径说明
    match launch_nvwa(terminal_dir) {
        Ok(()) => log("[安装] A11桌面已启动".to_string()),
        Err(e) => log(format!("[安装] 启动 A11 失败（可手动运行 a11.exe）：{e:#}")),
    }
    Ok(())
}

/// 安排盘古工具延迟自删：Windows 运行中的 exe 不能直接删自己，写一个延迟脚本
/// （只删盘古自身 exe，严格限定路径），启动后退出；下一轮盘古进程已结束即可删净。
#[cfg(windows)]
fn schedule_pangu_self_delete(log: &impl Fn(String)) -> anyhow::Result<()> {
    let exe = std::env::current_exe()
        .with_context(|| "取当前盘古 exe 路径失败")?;
    let script = std::env::temp_dir().join(format!(
        "a11_pangu_selfdel_{}.bat",
        std::process::id()
    ));
    // ping 做约 3 秒延迟（timeout 在非交互会话可能失败）；只删盘古本体与脚本自身。
    let body = format!(
        "@echo off\r\nping -n 4 127.0.0.1 >nul\r\ndel /F /Q \"{}\"\r\ndel /F /Q \"%~f0\"\r\n",
        exe.display()
    );
    std::fs::write(&script, body).with_context(|| "写自删脚本失败")?;
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/c", "start", "", "/min"])
        .arg(&script)
        .creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().with_context(|| "启动自删脚本失败")?;
    log(format!("[收尾] 已安排删除盘古工具：{}", exe.display()));
    Ok(())
}

#[cfg(not(windows))]
fn schedule_pangu_self_delete(log: &impl Fn(String)) -> anyhow::Result<()> {
    log("[收尾] 非 Windows 平台，请手动删除盘古工具".to_string());
    Ok(())
}

/// 开天期服务器校时（第一位）：以 `A11_TIME_REF_URL` 的 HTTP `Date` 头核对本机时钟，
/// 偏差超过 `A11_TIME_MAX_SKEW_MS`（默认 5000ms）直接阻断开天，要求先校正 OS 时间；
/// 未配置参考源则按本机时钟为基准继续，并明确标记未外部核对。
fn calibrate_for_create(log: &impl Fn(String)) -> anyhow::Result<a11::clock::ClockBaseline> {
    let local = a11::clock::local_unix_ms();
    let max_skew = std::env::var(a11::clock::ENV_TIME_MAX_SKEW_MS)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(a11::clock::DEFAULT_MAX_SKEW_MS);
    let url = std::env::var(a11::clock::ENV_TIME_REF_URL)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let (ref_ms, src) = match url {
        Some(u) => {
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(3))
                .build()?;
            let resp = client
                .get(&u)
                .send()
                .with_context(|| format!("校时参考源 {u} 不可达，无法开天"))?;
            let date = resp
                .headers()
                .get(reqwest::header::DATE)
                .and_then(|v| v.to_str().ok())
                .and_then(a11::clock::parse_http_date)
                .ok_or_else(|| anyhow::anyhow!("校时参考源 {u} 未返回有效 Date 头"))?;
            (date, u)
        }
        None => (local, "local_os".to_string()),
    };
    let baseline = a11::clock::ClockBaseline::calibrate(local, ref_ms, src, max_skew)?;
    log(format!(
        "[校时] 基准已定：来源 {}，偏差 {} ms，校准后内部时间 {}，{}",
        baseline.ref_source,
        baseline.offset_ms,
        baseline.calibrated_at_ms,
        if baseline.verified {
            "已外部核对".to_string()
        } else {
            "未外部核对（开天前可设 A11_TIME_REF_URL）".to_string()
        }
    ));
    Ok(baseline)
}

/// 校时基准固化到中心库 `main.server_info`，并记一条 `app_log` 审计。
fn persist_clock_baseline(
    conn: &a11::rusqlite::Connection,
    baseline: &a11::clock::ClockBaseline,
) -> anyhow::Result<()> {
    baseline.save(conn)?;
    let mut ids = SystemTimeId::new(0);
    let id = ids.next_id(a11::model::IdKind::LogAudit).as_i64();
    let detail = format!(
        "开天校时基准：来源={} 偏差={}ms 校准时刻={} 外部核对={}",
        baseline.ref_source, baseline.offset_ms, baseline.calibrated_at_ms, baseline.verified
    );
    conn.execute(
        "INSERT INTO main.app_log(id,level,source,event,subject,detail) \
         VALUES (?1,'AUDIT','pangu','clock_baseline','pangu',?2)",
        a11::rusqlite::params![id, detail],
    )?;
    Ok(())
}

fn main() -> eframe::Result {
    // 无界面建库：pangu.exe --init <中心库路径> [--roster <花名册.xlsx>]
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--init") {
        if let Err(e) = cli_init(&args[1..]) {
            eprintln!("[pangu] 建库失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // 瘦身建库（须停服；只建空库结构，不做在线迁移）：
    // pangu.exe --init-slim <中心库路径>
    if args.first().map(String::as_str) == Some("--init-slim") {
        if let Err(e) = cli_init_slim(&args[1..]) {
            eprintln!("[pangu] 瘦身建库失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // 移交（盘古传承万物；须停服后执行）：
    // pangu.exe --transfer <中心库路径> --hr <HR拥有者工号> --it <IT管理员工号>
    if args.first().map(String::as_str) == Some("--transfer") {
        if let Err(e) = cli_transfer(&args[1..]) {
            eprintln!("[pangu] 移交失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // 添加默认语义模型插件到第一个 A11 客户端：
    // pangu.exe --add-semantic-plugin [客户端目录] [--model qwen3_1_7b|qwen_3_5_4b]
    if args.first().map(String::as_str) == Some("--add-semantic-plugin") {
        if let Err(e) = cli_add_semantic_plugin(&args[1..]) {
            eprintln!("[pangu] 添加语义模型插件失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(first) = args.first() {
        eprintln!("[pangu] 未知参数：{first}（设备提取/查看已移交 collector.exe；建库用 --init）");
        std::process::exit(1);
    }
    // 窗口图标用 a11 紫点，覆盖 eframe 默认的 "e" 图标（exe 文件图标由 build.rs 嵌入）。
    const ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG)
        .expect("内置 a11 图标损坏");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 680.0])
            .with_title("pangu · a11 数据库初始化")
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("pangu", options, Box::new(|cc| {
        load_cjk_fonts(&cc.egui_ctx);
        Ok(Box::new(PanguApp::new()))
    }))
}

/// 无界面建库：供 e2e 与命令行运维使用。固定流程：建库 → 补本机设备 →
/// 可选导入花名册与人事表 → 投影刷新中心副本 → 导出号码表 → 释放运行时。
fn cli_init(args: &[String]) -> anyhow::Result<()> {
    let db_path = args
        .first()
        .ok_or_else(|| anyhow::anyhow!("用法：pangu.exe --init <中心库路径> [--roster <花名册.xlsx>]"))?;
    let mut roster_path = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--roster" {
            roster_path = args.get(i + 1).cloned();
            i += 2;
        } else {
            anyhow::bail!("未知参数：{}（用法：pangu.exe --init <库路径> [--roster <花名册>]）", args[i]);
        }
    }

    // 覆盖保护：停服 + 同名库改名备份（CLI 调用 --init 即视为确认）。
    match prepare_for_create(db_path, None, &|s| println!("[pangu] {s}")) {
        Ok(notes) => for n in notes { println!("[pangu] {n}"); },
        Err(e) => anyhow::bail!("建库前保护失败（未动任何库）：{e:#}"),
    }
    // 开天第一位：服务器校时；偏差超容差时在建任何库之前阻断。
    let clock = calibrate_for_create(&|s| println!("[pangu] {s}"))?;
    let mut ids = SystemTimeId::new(0);
    // 2026-12-21 定调：调度中心 terminals 收敛 slim 11 列（含 llm_option）；CLI 与 GUI 口径统一。
    let mut conn = a11::db::create_db_at_slim(db_path, &mut ids).context("建库失败")?;
    persist_clock_baseline(&conn, &clock)?;
    println!("[pangu] 三源 + 资源调度中心(slim 11列) + 增量链 + 独立流程库就绪：{db_path}");
    println!(
        "[pangu] 三源：人事 {} / IT {} / 信息中心 {}",
        a11::db::hr_db_path(db_path).display(),
        a11::db::resource_db_path(db_path).display(),
        a11::db::info_db_path(db_path).display(),
    );
    println!(
        "[pangu] 增量链 {} / 流程库 {}",
        a11::db::chain_db_path(db_path).display(),
        a11::db::flow_db_path(db_path).display(),
    );
    // 资源类型清单（资源类型是数据、id 即插件号）；内置 IdKind 不在此清单。
    match a11::resource_types::list_resource_types(&conn) {
        Ok(types) => {
            let summary: Vec<String> = types
                .iter()
                .map(|(id, code, _, mode, _)| format!("{code}(id={id},mode={mode})"))
                .collect();
            println!("[pangu] 资源类型清单（id 即插件号）：{}", summary.join("、"));
        }
        Err(e) => eprintln!("[pangu] 资源类型清单读取失败（不影响建库）：{e:#}"),
    }
    // 开天期铺路（2026-12-21 定调，严格按「源库 → 增量链库 → 中心库」三步，不直接写中心库）：
    // ① 本机设备写 IT 源库（完整 24 列）；② 花名册（若有）写 HR 源库；③ 创世账号 1/11 写 HR 源库；
    // ④ HR 源库整库（花名册 + 1/11）与 IT 源库各打 start=0 全量包本地入链、再由 project_sources 投影中心库；
    // ⑤ HR/IT 锚点绑到本机设备。判权链由此闭合，随后按 A11 规则登录上传（普通判权）。
    // 2026-12-21 修正：花名册导入提前到起服前、铺路前——与 1/11 一起写库、一起入链投影，
    // 去掉原先起服后 project_sources_from_hr 旁路投影；号码表在投影完成后导出。
    seed_local_terminals(db_path, None, &mut ids, "pangu", |s| println!("[pangu] {s}"), None);
    let hr_path = a11::db::hr_db_path(db_path);
    let it_path = a11::db::resource_db_path(db_path);

    // ① 注入通讯录（提前到起服前、铺路前）：花名册只写 HR 源库 + 人事表导入，不投影、不建中心副本。
    //    花名册人员随后随铺路 HR 全量包与 1/11 一起入链、一起投影进中心库。
    let mut created = 0usize;
    if let Some(path) = roster_path {
        let bytes = std::fs::read(&path)
            .with_context(|| format!("读取花名册失败：{path}"))?;
        let (users, skipped) = parse_roster(&bytes).context("花名册解析失败")?;
        let hr_conn = a11::rusqlite::Connection::open(&hr_path)
            .context("打开人事源库失败")?;
        a11::hr_views::register_hr_functions(&hr_conn)?;
        // 打开已有库复用时，先清掉旧版补建的幽灵 user（password 空），避免残留。
        match a11::roster::purge_ghost_users(&hr_conn) {
            Ok(n) if n > 0 => println!("[pangu] 已清理幽灵账号 {n} 个（非花名册主表人员）"),
            Ok(_) => {}
            Err(e) => eprintln!("[pangu] 清理幽灵账号失败：{e:#}"),
        }
        let (n, _skipped) = write_users(&hr_conn, &users)?;
        created = n;
        println!("[pangu] 花名册写入人事库 {created} 人，落选 {} 行", skipped.len());
        match a11::hr_xlsx::import_hr(&hr_conn, &mut ids, &bytes) {
            Ok(rep) => println!(
                "[pangu] 人事表导入：hr_staff {} / 变动 {} / 履历 {} / 合同 {} / 证书 {} / 离职归档 {} / 籍贯待确认 {} / 跳过无账号 {}",
                rep.staff, rep.change, rep.position, rep.contract, rep.certificate,
                rep.retire_archived, rep.native_unresolved, rep.unknown_user
            ),
            Err(e) => eprintln!("[pangu] 人事表导入失败（不影响账号建库）：{e:#}"),
        }
        drop(hr_conn);
    }

    // ② 铺路：花名册人员与 1/11 一起从 HR 源库打包入链、投影进中心库；设备从 IT 源库入链投影。
    bootstrap_center_via_chain(&mut conn, &hr_path, &it_path, |s| println!("[pangu] {s}"))?;
    drop(conn);

    // ③ 姓名-号码对照表：投影完成后从中心库导出（此时中心库已含花名册人员）。
    if created > 0 {
        let conn = a11::db::open_db_at(db_path)?;
        match export_number_csv(&conn, db_path) {
            Ok(p) => println!("[pangu] 姓名-号码对照表：{p}"),
            Err(e) => eprintln!("[pangu] 对照表导出失败：{e:#}"),
        }
    }

    // 释放运行时程序到中心库同目录：CLI 单目录语义（服务目录=终端目录）。
    let install_dir = install_dir_of(db_path);
    match release_runtime(&install_dir, &install_dir) {
        Ok(notes) => for n in notes { println!("[pangu] {n}"); },
        Err(e) => eprintln!("[pangu] 释放运行时程序失败（不影响建库）：{e:#}"),
    }
    // ④ 一键拉起A11服务（端口已监听则跳过）。
    match launch_server(&install_dir, db_path) {
        Ok(msg) => println!("[pangu] {msg}"),
        Err(e) => eprintln!("[pangu] 拉起A11服务失败（可双击 _run_server_hidden.vbs 手动起）：{e:#}"),
    }
    // ⑤ 盘古发首次全量包（start=0，带设备、普通判权）→ 启动 A11桌面。
    let log = |s: String| println!("[pangu] {s}");
    upload_full_and_launch_nvwa(db_path, &install_dir, &install_dir, &log)?;
    println!("[pangu] 安装目录已就绪。");
    println!("[pangu] 盘古工具保留供日后「库盘古重开」；如需清除请手动删除 pangu.exe。");
    Ok(())
}

/// 瘦身建库：terminals 11 列（含 llm_option）、monitors 外迁资源库。
/// 须停服重建，不做在线迁移；数据搬库是独立工作，本命令只建空结构。
/// 现行库仍用 `--init`。
fn cli_init_slim(args: &[String]) -> anyhow::Result<()> {
    let db_path = args
        .first()
        .filter(|p| !p.starts_with("--"))
        .ok_or_else(|| anyhow::anyhow!("用法：pangu.exe --init-slim <资源调度中心路径>"))?;
    if args.len() > 1 {
        anyhow::bail!("未知参数：{}（--init-slim 只建空库结构，不带花名册）", args[1]);
    }
    let clock = calibrate_for_create(&|s| println!("[pangu] {s}"))?;
    let mut ids = SystemTimeId::new(0);
    let conn = a11::db::create_db_at_slim(db_path, &mut ids)
        .with_context(|| format!("瘦身建库失败：{db_path}"))?;
    persist_clock_baseline(&conn, &clock)?;
    // 瘦库中心库 terminals 仅 11 列、装不下补录字段，只写 IT 源库（完整字段）。
    // 终端信息非必需：采不到（无 MachineGuid/WMI）不影响建库与移交。
    seed_local_terminals(db_path, None, &mut ids, "pangu", |s| println!("[pangu] {s}"), None);
    a11::db::project_sources_from_hr(&conn).context("本机终端投影进身份副本失败")?;
    // 移交前置：读者表就绪（三类 own 挂 PANGU，幂等；见 a11::transfer）。
    a11::transfer::ensure_block_readers(&conn)?;
    println!("[pangu] 瘦身调度中心就绪：{db_path}（terminals 10 列；IT 资产副本已废除，只有 chain.deltas 增量链；认定锚点 main.terminal_macs / main.terminal_disks；读者表已初始化）");
    Ok(())
}

/// 移交（须停服）：PANGU 把三类资源传承给真实拥有人——中心库→新生成的
/// Server:id，HR→HR 拥有者，IT→IT 管理员。移交后写权按真实拥有者校验。
fn cli_transfer(args: &[String]) -> anyhow::Result<()> {
    let mut db_path: Option<String> = None;
    let mut hr: Option<i64> = None;
    let mut it: Option<i64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hr" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| anyhow::anyhow!("--hr 缺少工号参数"))?;
                hr = Some(v.parse::<i64>().map_err(|_| anyhow::anyhow!("--hr 工号非法：{v}"))?);
                i += 2;
            }
            "--it" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| anyhow::anyhow!("--it 缺少工号参数"))?;
                it = Some(v.parse::<i64>().map_err(|_| anyhow::anyhow!("--it 工号非法：{v}"))?);
                i += 2;
            }
            other if db_path.is_none() && !other.starts_with("--") => {
                db_path = Some(other.to_string());
                i += 1;
            }
            other => anyhow::bail!(
                "未知参数：{other}（用法：pangu.exe --transfer <资源调度中心路径> --hr <工号> --it <工号>）"
            ),
        }
    }
    let db_path = db_path
        .ok_or_else(|| anyhow::anyhow!("缺少中心库路径（用法：pangu.exe --transfer <库路径> --hr <工号> --it <工号>）"))?;
    let hr = hr.ok_or_else(|| anyhow::anyhow!("缺少 --hr <HR拥有者工号>"))?;
    let it = it.ok_or_else(|| anyhow::anyhow!("缺少 --it <IT管理员工号>"))?;

    let mut ids = SystemTimeId::new(0);
    // 只打开既有库校验：create_db_at 按 full schema 补表，会破坏瘦身库。
    let conn = a11::db::open_db_at(&db_path)
        .with_context(|| format!("打开资源调度中心失败：{db_path}"))?;
    let rep = a11::transfer::transfer_all(&conn, &mut ids, hr, it)?;
    println!(
        "[pangu] 移交完成（传承万物）：资源调度中心→Server:{}，HR→{}，IT→{}",
        rep.server_id, rep.hr_owner, rep.it_owner
    );
    println!("[pangu] 审计已写 main.app_log（source=transfer）；请重启A11服务使新写权校验生效。");
    Ok(())
}

/// CSV 字段转义：含逗号/引号/换行时加引号包裹，内部引号翻倍。
fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// 导出「姓名-号码」对照 CSV（供打印/工牌）。
/// 落在库同目录、文件名带时间戳防覆盖；UTF-8 BOM 保证 Excel 直接打开不乱码。
/// 列：姓名/号码（纯数字）/分组显示（4 位一组）；0/1/11 系统号不列入。
fn export_number_csv(conn: &a11::rusqlite::Connection, db_path: &str) -> anyhow::Result<String> {
    use a11::db::group_digits;
    use const_time::DefaultDateTime as SystemDateTime;
    use std::fmt::Write as _;

    let mut stmt = conn.prepare(&format!(
        "SELECT name, id FROM users WHERE id NOT IN (0,1,{}) ORDER BY id",
        a11::db::PANGU_ID
    ))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let now = SystemDateTime::now();
    let stem = std::path::Path::new(db_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a11_identity")
        .to_string();
    let path = format!(
        "{}-号码对照-{}.csv",
        stem,
        now.to_date_string().replace('-', "")
    );

    let mut out = String::from("\u{FEFF}姓名,号码,分组显示\n");
    for (name, id) in &rows {
        let _ = writeln!(
            out,
            "{},{},{}",
            csv_field(name),
            id,
            group_digits(&id.to_string())
        );
    }
    std::fs::write(&path, out.as_bytes())?;
    Ok(path)
}

/// 加载系统中文字体（egui 内置字体不含汉字）；取第一个存在的候选。
fn load_cjk_fonts(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        r"C:\Windows\Fonts\msyh.ttc",   // 微软雅黑
        r"C:\Windows\Fonts\simhei.ttf", // 黑体
        r"C:\Windows\Fonts\simsun.ttc", // 宋体
        r"C:\Windows\Fonts\deng.ttf",   // 等线
    ];
    for path in CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "cjk".to_owned(),
                egui::FontData::from_owned(bytes).into(),
            );
            // 追加到所有 proportional 字体之后作回退（拉丁仍走原字体）
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("cjk".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
    eprintln!("[警告] 未找到系统中文字体，界面中文可能显示为方框");
}

/// 开天结果：(写入数, 落选数, 号码对照表路径, 安装目录)。
type CreateResult = (usize, usize, Option<String>, String);

/// 后台任务进度：Log 逐条回显，Done 携带最终结果。
enum Progress {
    Log(String),
    Done(Result<CreateResult, String>),
}

/// 顶部页签：开天（建库）、分发（指定内容给某人）、移交（源库资源交给管理员）。
#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Create,
    Dispatch,
    Migrate,
}

/// 分发页的持久设置：服务器地址与 PANGU 口令（与 exe 同目录的 pangu_settings.json）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct DispatchSettings {
    #[serde(default = "default_server")]
    server: String,
    #[serde(default)]
    password: String,
}

/// 分发页/移交页预填的固定服务器地址。
fn default_server() -> String {
    a11::DEFAULT_SERVER_URL.to_string()
}

impl Default for DispatchSettings {
    fn default() -> Self {
        Self { server: default_server(), password: String::new() }
    }
}

impl DispatchSettings {
    fn path() -> Option<std::path::PathBuf> {
        let exe = std::env::current_exe().ok()?;
        Some(exe.parent()?.join("pangu_settings.json"))
    }
    fn load() -> Self {
        let mut st: Self = Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // 老配置留空时不再要求手填，直接补固定服务器地址。
        if st.server.trim().is_empty() {
            st.server = default_server();
        }
        st
    }
    fn save(&self) {
        if let Some(p) = Self::path() {
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(p, json);
            }
        }
    }
}

/// 分发页状态：本地库路径、待选清单、勾选项、目标人与后台上传通道。
struct DispatchUi {
    server: String,
    password: String,
    hr_db: String,
    it_db: String,
    people: Vec<dispatch::HrPerson>,
    terminals: Vec<dispatch::ItTerminal>,
    picked_people: std::collections::BTreeSet<i64>,
    picked_terminals: std::collections::BTreeSet<i64>,
    target: String,
    busy: bool,
    rx: Option<Receiver<String>>,
    logs: Vec<String>,
}

impl Default for Tab {
    fn default() -> Self {
        Tab::Create
    }
}

/// 移交页状态：可移交资源、接收人清单、选中项与服务器上的移交单。
struct MigrationUi {
    server: String,
    password: String,
    identity_db: String,
    hr_db: String,
    resources: Vec<migration::ScopeResource>,
    people: Vec<dispatch::HrPerson>,
    picked_res: Option<i64>,
    picked_person: Option<i64>,
    note: String,
    items: Vec<migration::MigrationItem>,
    busy: bool,
    rx: Option<Receiver<String>>,
    logs: Vec<String>,
}

impl Default for MigrationUi {
    fn default() -> Self {
        Self::new(&default_db_path(), &default_terminal_dir())
    }
}

impl MigrationUi {
    /// hr_db 属用户侧可移交资源，按终端目录定位（铁律：库不公用）。
    fn new(db_path: &str, terminal_dir: &str) -> Self {
        let st = DispatchSettings::load();
        MigrationUi {
            server: st.server,
            password: st.password,
            identity_db: db_path.to_string(),
            hr_db: a11::db::hr_db_path_of_dir(std::path::Path::new(terminal_dir))
                .to_string_lossy()
                .into_owned(),
            resources: Vec::new(),
            people: Vec::new(),
            picked_res: None,
            picked_person: None,
            note: String::new(),
            items: Vec::new(),
            busy: false,
            rx: None,
            logs: Vec::new(),
        }
    }
}

impl Default for DispatchUi {
    fn default() -> Self {
        DispatchUi::new(&default_db_path(), &default_terminal_dir())
    }
}

impl DispatchUi {
    /// hr_db/it_db 属用户侧可移交资源，按终端目录定位（铁律：库不公用、只靠链库同步）。
    fn new(_db_path: &str, terminal_dir: &str) -> Self {
        let st = DispatchSettings::load();
        let tr = std::path::Path::new(terminal_dir);
        DispatchUi {
            server: st.server,
            password: st.password,
            hr_db: a11::db::hr_db_path_of_dir(tr).to_string_lossy().into_owned(),
            it_db: a11::db::resource_db_path_of_dir(tr).to_string_lossy().into_owned(),
            people: Vec::new(),
            terminals: Vec::new(),
            picked_people: Default::default(),
            picked_terminals: Default::default(),
            target: String::new(),
            busy: false,
            rx: None,
            logs: Vec::new(),
        }
    }
}

#[derive(Default)]
struct PanguApp {
    /// 服务目录（默认 C:\Program Files\a11）：server + 中心库/链库/流程库/info + HR 源库
    service_dir: String,
    /// 终端目录（默认 C:\Program Files\a11）：A11桌面 + collector + it_owner + IT 源库/图标
    terminal_dir: String,
    /// 中心库路径（= 服务目录\a11_center.db，随服务目录派生）
    db_path: String,
    /// 花名册 xlsx 路径
    roster_path: String,
    /// 解析出的用户清单（预览）
    users: Vec<RosterUser>,
    /// 未导入清单（含原因）
    skipped: Vec<ImportSkipped>,
    /// 解析失败原因
    parse_error: Option<String>,
    /// 已存在数据库，等待覆盖确认
    confirm_overwrite: bool,
    /// 后台任务进行中
    busy: bool,
    rx: Option<Receiver<Progress>>,
    logs: Vec<String>,
    /// 开天结果 (写入数, 落选数, 对照表路径, 安装目录)
    done: Option<CreateResult>,
    /// 启动 A11 失败提示
    launch_error: Option<String>,
    /// 收尾：删除盘古 exe 的二次确认（防误删重建工具）
    confirm_delete_pangu: bool,
    /// 中心库结构与表内容只读预览
    preview: DbPreview,
    /// 当前页签
    tab: Tab,
    /// 分发页状态
    dispatch: DispatchUi,
    /// 移交页状态
    migrate: MigrationUi,
}

impl PanguApp {
    fn new() -> Self {
        let mut app = Self {
            service_dir: default_service_dir(),
            terminal_dir: default_terminal_dir(),
            db_path: default_db_path(),
            ..Default::default()
        };
        app.preview.refresh(&app.db_path.clone());
        app.dispatch = DispatchUi::new(&app.db_path.clone(), &app.terminal_dir.clone());
        app.migrate = MigrationUi::new(&app.db_path.clone(), &app.terminal_dir.clone());
        app
    }

    fn log(&mut self, line: impl Into<String>) {
        self.logs.push(line.into());
    }

    fn pick_roster(&mut self) {
        if let Some(path) = FileDialog::new()
            .add_filter("Excel 花名册", &["xlsx"])
            .set_title("选择花名册 xlsx")
            .pick_file()
        {
            self.roster_path = path.display().to_string();
            match std::fs::read(&path) {
                Ok(bytes) => match parse_roster(&bytes) {
                    Ok((users, skipped)) => {
                        self.log(format!(
                            "[解析] {}：可导入 {} 人，未导入 {} 行",
                            self.roster_path,
                            users.len(),
                            skipped.len()
                        ));
                        self.users = users;
                        self.skipped = skipped;
                        self.parse_error = None;
                    }
                    Err(e) => {
                        self.log(format!("[解析] 失败：{e}"));
                        self.users.clear();
                        self.skipped.clear();
                        self.parse_error = Some(e.to_string());
                    }
                },
                Err(e) => {
                    self.log(format!("[读取] 失败：{e}"));
                    self.parse_error = Some(e.to_string());
                }
            }
        }
    }

    /// 刷新所有依赖中心库路径的页签状态（库路径变动后统一调用）。
    fn refresh_paths(&mut self) {
        self.confirm_overwrite = false;
        self.preview.refresh(&self.db_path.clone());
        self.dispatch = DispatchUi::new(&self.db_path.clone(), &self.terminal_dir.clone());
        self.migrate = MigrationUi::new(&self.db_path.clone(), &self.terminal_dir.clone());
    }

    /// 服务目录变更：中心库路径 = 服务目录\a11_center.db，随之派生。
    fn set_service_dir(&mut self, dir: String) {
        let dir = dir.trim_end_matches(['\\', '/']).to_string();
        self.service_dir = dir.clone();
        self.db_path = std::path::Path::new(&dir)
            .join("a11_center.db")
            .display()
            .to_string();
        self.refresh_paths();
    }

    /// 终端目录变更：不影响中心库路径，只更新字段本身。
    fn set_terminal_dir(&mut self, dir: String) {
        self.terminal_dir = dir.trim_end_matches(['\\', '/']).to_string();
    }

    /// 文件夹选择窗口。title 由调用方给，current 作为初始目录。
    fn pick_folder(title: &str, current: &str) -> Option<String> {
        let mut dialog = FileDialog::new().set_title(title);
        if !current.trim().is_empty() {
            dialog = dialog.set_directory(std::path::Path::new(current));
        }
        dialog.pick_folder().map(|p| p.display().to_string())
    }

    fn pick_service_dir(&mut self) {
        if let Some(dir) = Self::pick_folder("选择服务目录（A11服务 + 中心库）", &self.service_dir) {
            self.set_service_dir(dir);
            self.log(format!("[安装] 服务目录设为：{}", self.service_dir));
        }
    }

    fn pick_terminal_dir(&mut self) {
        if let Some(dir) = Self::pick_folder("选择终端目录（A11桌面 + IT/HR 资源）", &self.terminal_dir) {
            self.set_terminal_dir(dir);
            self.log(format!("[安装] 终端目录设为：{}", self.terminal_dir));
        }
    }

    fn pick_db(&mut self) {
        if let Some(path) = FileDialog::new()
            .set_file_name("a11_center.db")
            .set_title("选择中心库位置（在服务目录）")
            .save_file()
        {
            self.db_path = path.display().to_string();
            // 手动指定库位置时，服务目录反向取库文件所在目录，保持两者一致。
            if let Some(parent) = std::path::Path::new(&self.db_path).parent() {
                if !parent.as_os_str().is_empty() {
                    self.service_dir = parent.display().to_string();
                }
            }
            self.refresh_paths();
        }
    }

    /// 启动后台建库 + 写入任务。
    fn start_creation(&mut self) {
        let db_path = self.db_path.clone();
        let service_dir = self.service_dir.clone();
        let terminal_dir = self.terminal_dir.clone();
        let users = self.users.clone();
        let roster_path = self.roster_path.clone();
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.busy = true;
        self.confirm_overwrite = false;
        self.done = None;
        self.log(format!(
            "[开天] 开始：数据库 {db_path}，{}",
            if users.is_empty() {
                "无花名册，建空库（创世账号 + 本机设备），之后在网页逐人录入".to_string()
            } else {
                format!("待写入 {} 人", users.len())
            }
        ));

        thread::spawn(move || {
            let send = |m: Progress| {
                let _ = tx.send(m);
            };
            let run = || -> anyhow::Result<CreateResult> {
                // 覆盖保护：停服 + 同名库改名备份（确认已由 UI 二次点击完成）。
                // 铁律：服务/用户库不公用，HR/IT 源库在终端目录，按终端目录备份。
                let terminal_path = std::path::PathBuf::from(&terminal_dir);
                let notes = prepare_for_create(&db_path, Some(&terminal_path), &|s| send(Progress::Log(s)))?;
                for n in notes { send(Progress::Log(n)); }
                // 开天第一位：服务器校时并固化基准；偏差超容差在建库前阻断。
                let clock = calibrate_for_create(&|s| send(Progress::Log(s)))?;
                let mut ids = SystemTimeId::new(0);
                let mut conn = a11::db::create_db_at_slim_with_res_roots(&db_path, &terminal_path, &mut ids)
                    .context("建库失败")?;
                persist_clock_baseline(&conn, &clock)?;
                send(Progress::Log(format!(
                    "[建库] 完成：中心库/链库/流程库/info 在服务目录 {}；HR/IT 源库在终端目录 {} / {}",
                    service_dir,
                    a11::db::hr_db_path_of_dir(&terminal_path).display(),
                    a11::db::resource_db_path_of_dir(&terminal_path).display()
                )));
                // 开天期铺路（2026-12-21 定调，严格按「源库 → 增量链库 → 中心库」三步，不直接写中心库）：
                // ① 本机设备写 IT 源库（完整 24 列）；② 花名册（若有）写 HR 源库；③ 创世账号 1/11 写 HR 源库；
                // ④ HR 源库整库（花名册 + 1/11）与 IT 源库各打 start=0 全量包本地入链、再由 project_sources 投影中心库；
                // ⑤ HR/IT 锚点绑到本机设备。判权链由此闭合，随后按 A11 规则登录上传（普通判权）。
                // 2026-12-21 修正：花名册导入提前到起服前、铺路前——与 1/11 一起写库、一起入链投影，
                // 去掉原先 project_sources_from_hr 旁路投影；号码表在投影完成后导出。
                seed_local_terminals(&db_path, None, &mut ids, "pangu", |s| {
                    send(Progress::Log(s));
                }, Some(a11::db::resource_db_path_of_dir(&terminal_path)));
                let hr_path = a11::db::hr_db_path_of_dir(&terminal_path);
                let it_path = a11::db::resource_db_path_of_dir(&terminal_path);

                // ① 注入通讯录（提前到起服前、铺路前）：花名册只写 HR 源库 + 8 工作表导入，不投影、不建中心副本。
                //    人事源库属用户单元，落终端目录资源区（铁律：库不公用）。users 在预览阶段已解析好，
                //    与设备 seed 共用同一个 ids 生成器（SystemTimeId），避免撞 id。
                let hr_conn = a11::rusqlite::Connection::open(&hr_path)
                    .context("打开人事源库失败")?;
                a11::hr_views::register_hr_functions(&hr_conn)?;
                match a11::roster::purge_ghost_users(&hr_conn) {
                    Ok(n) if n > 0 => send(Progress::Log(format!(
                        "[清理] 幽灵账号 {n} 个（非花名册主表人员）"
                    ))),
                    Ok(_) => {}
                    Err(e) => send(Progress::Log(format!("[清理] 幽灵账号失败：{e:#}"))),
                }
                let (created, skipped) = write_users(&hr_conn, &users)?;
                send(Progress::Log(format!(
                    "[写入] 人事库成功 {created} 人，落选 {} 行（原因见预览表）",
                    skipped.len()
                )));
                if !roster_path.is_empty() {
                    match std::fs::read(&roster_path)
                        .context("重读花名册失败（人事表导入需要原始 xlsx）")
                        .and_then(|bytes| a11::hr_xlsx::import_hr(&hr_conn, &mut ids, &bytes))
                    {
                        Ok(rep) => send(Progress::Log(format!(
                            "[人事] hr_staff {} / 变动 {} / 履历 {} / 合同 {} / 证书 {} / 离职归档 {} / 籍贯待确认 {} / 跳过无账号 {}",
                            rep.staff, rep.change, rep.position, rep.contract, rep.certificate,
                            rep.retire_archived, rep.native_unresolved, rep.unknown_user
                        ))),
                        Err(e) => send(Progress::Log(format!("[人事] 导入失败（不影响账号建库）：{e:#}"))),
                    }
                }
                drop(hr_conn);

                // ② 铺路：花名册人员与 1/11 一起从 HR 源库打包入链、投影进中心库；设备从 IT 源库入链投影。
                bootstrap_center_via_chain(&mut conn, &hr_path, &it_path, |s| {
                    send(Progress::Log(s));
                })?;
                drop(conn);

                // ③ 姓名-号码对照表：投影完成后从中心库导出（此时中心库已含花名册人员）。
                let csv = if created > 0 {
                    let conn2 = a11::db::open_db_at(&db_path)?;
                    match export_number_csv(&conn2, &db_path) {
                        Ok(p) => {
                            send(Progress::Log(format!("[导出] 姓名-号码对照表：{p}")));
                            Some(p)
                        }
                        Err(e) => {
                            send(Progress::Log(format!("[导出] 对照表失败：{e:#}")));
                            None
                        }
                    }
                } else {
                    None
                };

                // 释放运行时程序到服务目录与终端目录（两套各自完整）。
                let service_path = std::path::PathBuf::from(&service_dir);
                match release_runtime(&service_path, &terminal_path) {
                    Ok(notes) => for n in notes { send(Progress::Log(n)); },
                    Err(e) => send(Progress::Log(format!(
                        "[安装] 释放运行时程序失败（不影响建库）：{e:#}"
                    ))),
                }
                // ④ 一键拉起A11服务（从服务目录，端口已监听则跳过）。
                match launch_server(&service_path, &db_path) {
                    Ok(msg) => send(Progress::Log(msg)),
                    Err(e) => send(Progress::Log(format!("[服务] 拉起失败：{e:#}"))),
                }
                // ⑤ 盘古发首次全量包（start=0，带设备、普通判权）→ 从终端目录启动 A11桌面。
                upload_full_and_launch_nvwa(&db_path, &service_path, &terminal_path, &|s| send(Progress::Log(s)))?;
                send(Progress::Log("[安装] 服务目录/终端目录已就绪（含首次全量包上传 + A11 启动）。".to_string()));
                Ok((created, skipped.len(), csv, service_dir.clone()))
            };
            match run() {
                Ok(r) => send(Progress::Done(Ok(r))),
                Err(e) => send(Progress::Done(Err(format!("{e:#}")))),
            }
        });
    }

    /// 轮询开天后台消息；take-reput 模式避开与 log 的可变借用冲突。
    fn poll(&mut self) {
        let Some(rx) = self.rx.take() else { return };
        let mut finished = false;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                Progress::Log(line) => self.log(line),
                Progress::Done(res) => {
                    finished = true;
                    match res {
                        Ok((created, skipped, csv, install_dir)) => {
                            self.log(format!("[完成] 共写入 {created} 个用户，落选 {skipped} 行"));
                            self.done = Some((created, skipped, csv, install_dir));
                        }
                        Err(e) => self.log(format!("[失败] {e}")),
                    }
                }
            }
        }
        if finished {
            self.busy = false;
            self.preview.refresh(&self.db_path.clone());
        } else {
            self.rx = Some(rx);
        }
    }

    // ---------------- 分发页 ----------------

    /// 读本地人事/IT 源库，刷新可分发清单（纯读，同步即可）。
    fn dispatch_refresh(&mut self) {
        let d = &mut self.dispatch;
        d.logs.push(format!("[读取] 人事库：{}", d.hr_db));
        match dispatch::list_hr_people(&d.hr_db) {
            Ok(v) => {
                d.logs.push(format!("[读取] 人事 {} 人", v.len()));
                d.people = v;
                d.picked_people.clear();
            }
            Err(e) => d.logs.push(format!("[读取] 人事库失败：{e:#}")),
        }
        d.logs.push(format!("[读取] IT 库：{}", d.it_db));
        match dispatch::list_it_terminals(&d.it_db) {
            Ok(v) => {
                d.logs.push(format!("[读取] 设备 {} 台", v.len()));
                d.terminals = v;
                d.picked_terminals.clear();
            }
            Err(e) => d.logs.push(format!("[读取] IT 库失败：{e:#}")),
        }
    }

    /// 上传一个 scope 的已勾选内容（后台线程，网络不卡界面）。
    fn dispatch_send(&mut self, scope: &'static str) {
        let d = &mut self.dispatch;
        if d.busy {
            return;
        }
        let ids: Vec<i64> = if scope == "hr" {
            d.picked_people.iter().copied().collect()
        } else {
            d.picked_terminals.iter().copied().collect()
        };
        if ids.is_empty() {
            d.logs.push(format!("[提示] 还没有勾选 {}", if scope == "hr" { "人事记录" } else { "设备" }));
            return;
        }
        let target = match d.target.trim().parse::<i64>() {
            Ok(t) => t,
            Err(_) => {
                d.logs.push("[提示] 请填写目标人工号（纯数字）".to_string());
                return;
            }
        };
        if target == 0 || target == 1 || target == a11::db::PANGU_ID {
            d.logs.push("[提示] 0/1/11 是系统保留号（无资源/匿名/PANGU），不能接收内容".to_string());
            return;
        }
        let server = d.server.trim().to_string();
        let password = d.password.clone();
        if server.is_empty() || password.is_empty() {
            d.logs.push("[提示] 请先填写服务器地址与 PANGU 口令".to_string());
            return;
        }
        DispatchSettings { server: server.clone(), password: password.clone() }.save();
        let (hr_db, it_db) = (d.hr_db.clone(), d.it_db.clone());
        let summary = if scope == "hr" {
            format!("人事记录 {} 人", ids.len())
        } else {
            format!("设备资料 {} 台", ids.len())
        };
        d.logs.push(format!("[上传] {} {} 条 → 目标 {target}…", scope, ids.len()));
        d.busy = true;
        let (tx, rx) = channel();
        d.rx = Some(rx);
        std::thread::spawn(move || {
            let now = a11::util::datetime_i64();
            let built = if scope == "hr" {
                dispatch::build_hr_blocks(&hr_db, &ids, now)
            } else {
                dispatch::build_it_blocks(&it_db, &ids, now)
            };
            let msg = match built {
                Ok(block) => match dispatch::upload_dispatch(
                    &server, &password, scope, target, &summary, &block,
                ) {
                    Ok(flow) => format!(
                        "[完成] {} 条已上传，流程 {}（{}）；目标设备出现后自动下发",
                        ids.len(),
                        flow,
                        summary
                    ),
                    Err(e) => format!("[失败] 上传失败：{e:#}"),
                },
                Err(e) => format!("[失败] 组装增量失败：{e:#}"),
            };
            let _ = tx.send(msg);
        });
    }

    /// 收上传线程的日志（与建库的 poll 分开，避免互抢 channel）。
    fn poll_dispatch(&mut self) {
        let Some(rx) = self.dispatch.rx.take() else { return };
        let mut done = false;
        while let Ok(line) = rx.try_recv() {
            self.dispatch.logs.push(line);
            done = true;
        }
        if done {
            self.dispatch.busy = false;
        } else {
            self.dispatch.rx = Some(rx);
        }
    }

    fn can_create(&self) -> bool {
        // 有花名册就建库+写人；没有花名册也允许建空库（创世账号 + 本机设备），
        // 之后在网页端逐人录入。只要不在忙、库路径非空即可。
        !self.busy && !self.db_path.trim().is_empty()
    }
}

impl PanguApp {
    /// 分发页界面：左人事、右设备，勾选 + 填目标工号 → 上传（后台）。
    fn dispatch_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "把人事记录 / 设备资料指定给某个人：上传后挂在流程上，等那个人的设备上线才下发。",
            )
            .weak(),
        );
        ui.add_space(6.0);
        let mut refresh = false;
        let mut send_hr = false;
        let mut send_it = false;
        {
            let d = &mut self.dispatch;
            ui.horizontal(|ui| {
                ui.label("服务器地址：");
                ui.add(
                    egui::TextEdit::singleline(&mut d.server)
                        .desired_width(260.0)
                        .hint_text(a11::DEFAULT_SERVER_URL),
                );
                ui.label("PANGU 口令：");
                ui.add(
                    egui::TextEdit::singleline(&mut d.password)
                        .password(true)
                        .desired_width(150.0),
                );
            });
            ui.horizontal(|ui| {
                refresh = ui.button("刷新本地清单").clicked();
                ui.label(
                    egui::RichText::new(format!("人事库 {} ｜ IT 库 {}", d.hr_db, d.it_db)).weak(),
                );
            });
            ui.add_space(6.0);
            ui.separator();
            let height = (ui.available_height() - 190.0).max(120.0);
            ui.columns(2, |cols| {
                cols[0].heading(format!("人事记录（{}）", d.people.len()));
                cols[1].heading(format!("设备（{}）", d.terminals.len()));
                let people = &d.people;
                let picked_p = &mut d.picked_people;
                egui::ScrollArea::vertical().id_salt("hr_list").max_height(height).show(&mut cols[0], |ui| {
                    for p in people {
                        let mut on = picked_p.contains(&p.id);
                        let label = format!(
                            "{}（{}）{}{}",
                            p.name,
                            p.id,
                            p.dept,
                            if p.has_staff { " · 有档案" } else { "" }
                        );
                        if ui.checkbox(&mut on, label).changed() {
                            if on { picked_p.insert(p.id); } else { picked_p.remove(&p.id); }
                        }
                    }
                });
                let terms = &d.terminals;
                let picked_t = &mut d.picked_terminals;
                egui::ScrollArea::vertical().id_salt("it_list").max_height(height).show(&mut cols[1], |ui| {
                    for t in terms {
                        let mut on = picked_t.contains(&t.id);
                        let label = format!(
                            "{} ｜ 归属 {}{}",
                            if t.name.is_empty() { "未知机型".to_string() } else { t.name.clone() },
                            t.owner,
                            if t.asset.is_empty() { String::new() } else { format!(" ｜ 资产号 {}", t.asset) }
                        );
                        if ui.checkbox(&mut on, label).changed() {
                            if on { picked_t.insert(t.id); } else { picked_t.remove(&t.id); }
                        }
                    }
                });
            });
            ui.add_space(6.0);
            ui.separator();
            let n_hr = d.picked_people.len();
            let n_it = d.picked_terminals.len();
            ui.horizontal(|ui| {
                ui.label("目标人工号：");
                ui.add(egui::TextEdit::singleline(&mut d.target).desired_width(120.0));
                if ui
                    .add_enabled(!d.busy && n_hr > 0, egui::Button::new(format!("上传人事（{n_hr}）")))
                    .clicked()
                {
                    send_hr = true;
                }
                if ui
                    .add_enabled(!d.busy && n_it > 0, egui::Button::new(format!("上传设备（{n_it}）")))
                    .clicked()
                {
                    send_it = true;
                }
                if d.busy {
                    ui.spinner();
                    ui.label("正在上传…");
                }
            });
            ui.add_space(4.0);
            egui::ScrollArea::vertical().id_salt("dispatch_log").max_height(110.0).stick_to_bottom(true).show(ui, |ui| {
                for line in &d.logs {
                    ui.monospace(line);
                }
            });
        }
        if refresh {
            self.dispatch_refresh();
        }
        if send_hr {
            self.dispatch_send("hr");
        }
        if send_it {
            self.dispatch_send("it");
        }
    }
}

impl PanguApp {
    /// 刷新移交页：本地读可移交资源 + 接收人清单；填了服务器就顺带拉移交单。
    fn migration_refresh(&mut self) {
        self.migrate.identity_db = self.db_path.clone();
        self.migrate.hr_db = a11::db::hr_db_path_of_dir(std::path::Path::new(&self.terminal_dir))
            .to_string_lossy()
            .into_owned();
        let m = &mut self.migrate;
        match migration::list_scope_resources(&m.identity_db) {
            Ok(v) => {
                m.logs.push(format!("[读取] 待移交资源 {} 条（含资源调度中心）", v.len()));
                m.resources = v;
            }
            Err(e) => m.logs.push(format!("[读取] 资源调度中心失败：{e:#}")),
        }
        match dispatch::list_hr_people(&m.hr_db) {
            Ok(v) => {
                m.logs.push(format!("[读取] 可接收人 {} 人", v.len()));
                m.people = v;
            }
            Err(e) => m.logs.push(format!("[读取] 人事库失败：{e:#}")),
        }
        if !m.server.trim().is_empty() && !m.password.is_empty() {
            match migration::list_migrations(&m.server, &m.password) {
                Ok(v) => {
                    m.logs.push(format!("[读取] 移交单 {} 条", v.len()));
                    m.items = v;
                }
                Err(e) => m.logs.push(format!("[读取] 移交单失败：{e:#}")),
            }
        }
    }

    /// 提出移交（后台线程）：HR/IT 交接收人（等确认）；中心库交服务器一次办完。
    fn migration_send(&mut self) {
        let m = &mut self.migrate;
        if m.busy {
            return;
        }
        let Some(res) = m.picked_res else {
            m.logs
                .push("[提示] 请先选中要移交的资源".to_string());
            return;
        };
        let to_server = m
            .resources
            .iter()
            .find(|r| r.id == res)
            .map(migration::ScopeResource::to_server)
            .unwrap_or(false);
        let target = if to_server {
            String::new()
        } else {
            match m.picked_person {
                Some(p) => p.to_string(),
                None => {
                    m.logs
                        .push("[提示] 人事 / IT 源库需要选择接收人".to_string());
                    return;
                }
            }
        };
        let server = m.server.trim().to_string();
        let password = m.password.clone();
        if server.is_empty() || password.is_empty() {
            m.logs
                .push("[提示] 请先填写服务器地址与 PANGU 口令".to_string());
            return;
        }
        DispatchSettings {
            server: server.clone(),
            password: password.clone(),
        }
        .save();
        let note = m.note.clone();
        m.logs.push(if to_server {
            format!("[移交] 资源调度中心 → 本机服务器（服务器自持，提出即提交）")
        } else {
            format!("[移交] 资源 {res} → 接收人 {target}（等对方确认）")
        });
        m.busy = true;
        let (tx, rx) = channel();
        m.rx = Some(rx);
        std::thread::spawn(move || {
            let msg = match migration::propose(&server, &password, res, &target, &note) {
                Ok(id) if to_server => {
                    format!("[完成] 资源调度中心已交服务器，单号 {id}（归属即A11服务，无需他人确认）")
                }
                Ok(id) => format!("[完成] 已提出移交，单号 {id}；等接收人在 A11 确认接收"),
                Err(e) => format!("[失败] 提出移交失败：{e:#}"),
            };
            let _ = tx.send(msg);
        });
    }

    fn poll_migration(&mut self) {
        let Some(rx) = self.migrate.rx.take() else {
            return;
        };
        let mut done = false;
        while let Ok(line) = rx.try_recv() {
            self.migrate.logs.push(line);
            done = true;
        }
        if done {
            self.migrate.busy = false;
        } else {
            self.migrate.rx = Some(rx);
        }
    }

    /// 移交页：左资源、右接收人，选中 → 提出；下方是服务器上的移交单进度。
    fn migration_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "三份库开天初期都归盘古。资源调度中心 → 本机服务器（服务器自持，提出即提交，\
                 不选人）；人事 / IT → 选具体接收人，对方在 A11 确认接收后才冻结并搬数据。",
            )
            .weak(),
        );
        ui.add_space(6.0);
        let mut refresh = false;
        let mut send = false;
        {
            let m = &mut self.migrate;
            ui.horizontal(|ui| {
                ui.label("服务器地址：");
                ui.add(
                    egui::TextEdit::singleline(&mut m.server)
                        .desired_width(260.0)
                        .hint_text(a11::DEFAULT_SERVER_URL),
                );
                ui.label("PANGU 口令：");
                ui.add(
                    egui::TextEdit::singleline(&mut m.password)
                        .password(true)
                        .desired_width(150.0),
                );
                refresh = ui.button("刷新（本地 + 移交单）").clicked();
            });
            ui.add_space(6.0);
            ui.separator();
            let to_server = m
                .picked_res
                .and_then(|id| m.resources.iter().find(|r| r.id == id))
                .map(migration::ScopeResource::to_server)
                .unwrap_or(false);
            ui.columns(2, |cols| {
                cols[0].heading(format!("资源（{}）", m.resources.len()));
                for r in &m.resources {
                    let on = m.picked_res == Some(r.id);
                    let label = format!(
                        "{}（{}）｜拥有者 {}{}",
                        if r.name.is_empty() { "未命名" } else { &r.name },
                        r.code,
                        if r.owner_name.is_empty() {
                            r.owner.to_string()
                        } else {
                            format!("{}（{}）", r.owner_name, r.owner)
                        },
                        if r.to_server() { " → 本机服务器" } else { "" }
                    );
                    if cols[0].selectable_label(on, label).clicked() {
                        m.picked_res = Some(r.id);
                    }
                }
                cols[1].heading(format!(
                    "接收人（{}）",
                    if to_server { 0 } else { m.people.len() }
                ));
                if to_server {
                    cols[1].label("资源调度中心交给保存它的这台服务器，无需选人。");
                }
                egui::ScrollArea::vertical()
                    .id_salt("mig_people")
                    .max_height(180.0)
                    .show(&mut cols[1], |ui| {
                        for p in &m.people {
                            let on = m.picked_person == Some(p.id);
                            let label = format!("{}（{}）{}", p.name, p.id, p.dept);
                            if ui.selectable_label(on, label).clicked() {
                                m.picked_person = Some(p.id);
                            }
                        }
                    });
            });
            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("备注：");
                ui.add(egui::TextEdit::singleline(&mut m.note).desired_width(320.0));
                if ui
                    .add_enabled(
                        !m.busy
                            && m.picked_res.is_some()
                            && (to_server || m.picked_person.is_some()),
                        egui::Button::new("提出移交"),
                    )
                    .clicked()
                {
                    send = true;
                }
                if m.busy {
                    ui.spinner();
                    ui.label("正在提出…");
                }
            });
            ui.add_space(6.0);
            ui.separator();
            ui.heading(format!("移交单（{}）", m.items.len()));
            egui::Grid::new("mig_items").striped(true).show(ui, |ui| {
                ui.strong("单号");
                ui.strong("资源");
                ui.strong("从");
                ui.strong("到");
                ui.strong("阶段");
                ui.strong("封存保留至");
                ui.end_row();
                for it in &m.items {
                    ui.label(&it.migration_id);
                    ui.label(&it.resource_name);
                    ui.label(&it.from_name);
                    ui.label(&it.to_name);
                    ui.label(&it.stage);
                    ui.label(if it.sealed_until.is_empty() {
                        "—"
                    } else {
                        &it.sealed_until
                    });
                    ui.end_row();
                }
            });
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("mig_log")
                .max_height(110.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &m.logs {
                        ui.monospace(line);
                    }
                });
        }
        if refresh {
            self.migration_refresh();
        }
        if send {
            self.migration_send();
        }
    }
}

impl eframe::App for PanguApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        self.poll_dispatch();
        self.poll_migration();

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("pangu · a11 数据库初始化");
                ui.separator();
                if ui.selectable_label(self.tab == Tab::Create, "开天").clicked() {
                    self.tab = Tab::Create;
                }
                if ui.selectable_label(self.tab == Tab::Dispatch, "分发").clicked()
                    && self.tab != Tab::Dispatch
                {
                    self.tab = Tab::Dispatch;
                    // 切到分发页：HR/IT 源库属用户单元，按终端目录重新定位并读一次清单。
                    let tr = std::path::Path::new(&self.terminal_dir);
                    self.dispatch.hr_db = a11::db::hr_db_path_of_dir(tr)
                        .to_string_lossy()
                        .into_owned();
                    self.dispatch.it_db = a11::db::resource_db_path_of_dir(tr)
                        .to_string_lossy()
                        .into_owned();
                    self.dispatch_refresh();
                }
                if ui.selectable_label(self.tab == Tab::Migrate, "移交").clicked()
                    && self.tab != Tab::Migrate
                {
                    self.tab = Tab::Migrate;
                    self.migrate.identity_db = self.db_path.clone();
                    self.migrate.hr_db = a11::db::hr_db_path_of_dir(
                        std::path::Path::new(&self.terminal_dir),
                    )
                    .to_string_lossy()
                    .into_owned();
                    self.migration_refresh();
                }
                ui.separator();
                ui.label(match self.tab {
                    Tab::Create => "选花名册 → 预览 → 选库位置 → 开天（设备/人事随开天落地）",
                    Tab::Dispatch => "勾选内容 → 填目标工号 → 上传，等对方设备上线再下发",
                    Tab::Migrate => "选源资源 + 接收人 → 提出，等对方在 A11 确认接收才开始搬",
                });
            });
            ui.add_space(6.0);
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height(140.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.logs {
                        ui.monospace(line);
                    }
                });
            ui.add_space(4.0);
        });

        if self.tab == Tab::Create {
            egui::SidePanel::right("preview").show(ctx, |ui| {
            ui.heading("预览");
            ui.separator();
            if self.users.is_empty() && self.skipped.is_empty() {
                ui.label(if let Some(e) = &self.parse_error {
                    egui::RichText::new(format!("解析失败：{e}")).color(egui::Color32::RED)
                } else {
                    egui::RichText::new("尚未选择花名册").weak()
                });
            } else {
                ui.label(format!("可导入 {} 人，未导入 {} 行", self.users.len(), self.skipped.len()));
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    if !self.users.is_empty() {
                        ui.strong("用户清单");
                        egui::Grid::new("users_grid").striped(true).show(ui, |ui| {
                            for u in &self.users {
                                ui.label(&u.name);
                                ui.label(&u.dept);
                                ui.label(&u.phone);
                                ui.label(&u.email);
                                ui.end_row();
                            }
                        });
                    }
                    if !self.skipped.is_empty() {
                        ui.add_space(8.0);
                        ui.strong(egui::RichText::new("未导入（整行拒绝）").color(egui::Color32::YELLOW));
                        egui::Grid::new("skipped_grid").striped(true).show(ui, |ui| {
                            for s in &self.skipped {
                                ui.label(&s.name);
                                ui.label(&s.dept);
                                ui.label(egui::RichText::new(&s.reason).weak());
                                ui.end_row();
                            }
                        });
                    }
                });
            }
            });
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.tab == Tab::Dispatch {
                self.dispatch_ui(ui);
                return;
            }
            if self.tab == Tab::Migrate {
                self.migration_ui(ui);
                return;
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(8.0);
            // 第 1 步：花名册
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label("① 花名册 xlsx：");
                    let w = ui.available_width() - 200.0;
                    ui.add_sized([w, 20.0], egui::TextEdit::singleline(&mut self.roster_path));
                    if ui.add_enabled(!self.busy, egui::Button::new("浏览…")).clicked() {
                        self.pick_roster();
                    }
                });
            });
            ui.add_space(8.0);
            // 第 2 步：服务目录 / 终端目录（一般安装程序惯例，默认均 C:\Program Files\a11）。
            // 中心库路径由服务目录派生；两目录相同即合并部署，不同则A11服务/终端分离部署。
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label("② 服务目录：");
                    let w = ui.available_width() - 220.0;
                    let edit = ui.add_sized(
                        [w, 20.0],
                        egui::TextEdit::singleline(&mut self.service_dir)
                            .hint_text(default_service_dir()),
                    );
                    if ui.add_enabled(!self.busy, egui::Button::new("选择…")).clicked() {
                        self.pick_service_dir();
                    }
                    if edit.lost_focus() {
                        let typed = self.service_dir.clone();
                        self.set_service_dir(typed);
                    }
                });
                ui.label(
                    egui::RichText::new("    A11服务 + 中心库 / 链库 / 流程库 / info + HR 源库").weak().small(),
                );
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("    中心库：{}", self.db_path)).weak(),
                    );
                    if ui.small_button("另选库位置…").clicked() && !self.busy {
                        self.pick_db();
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("③ 终端目录：");
                    let w = ui.available_width() - 220.0;
                    let edit = ui.add_sized(
                        [w, 20.0],
                        egui::TextEdit::singleline(&mut self.terminal_dir)
                            .hint_text(default_terminal_dir()),
                    );
                    if ui.add_enabled(!self.busy, egui::Button::new("选择…")).clicked() {
                        self.pick_terminal_dir();
                    }
                    if edit.lost_focus() {
                        let typed = self.terminal_dir.clone();
                        self.set_terminal_dir(typed);
                    }
                });
                ui.label(
                    egui::RichText::new("    A11桌面 + collector + it_owner + IT 源库 / 图标 + 设备 id").weak().small(),
                );
            });
            ui.add_space(12.0);
            // 第 4 步：开天
            ui.horizontal(|ui| {
                let target_exists = std::path::Path::new(&self.db_path).exists();
                let label = if self.confirm_overwrite {
                    "⚠ 目标库已存在，再次点击确认（将停服并备份旧库，不覆盖）"
                } else if self.users.is_empty() {
                    "④ 开天（建空库，之后在网页逐人录入）"
                } else {
                    "④ 开天（建库并写入用户）"
                };
                let btn = egui::Button::new(egui::RichText::new(label).size(16.0));
                if self.busy {
                    ui.spinner();
                    ui.label("正在后台写入（argon2 逐个哈希，人多时请稍候）…");
                } else if ui.add_enabled(self.can_create(), btn).clicked() {
                    if target_exists && !self.confirm_overwrite {
                        self.confirm_overwrite = true;
                        self.log(format!("[提示] {}/ 目标库已存在，请再次点击确认", self.db_path));
                    } else {
                        self.start_creation();
                    }
                }
                if !self.busy && self.users.is_empty() && !self.confirm_overwrite {
                    ui.label(
                        egui::RichText::new("（不选花名册=建空库，之后在网页逐人录入）").weak(),
                    );
                }
            });
            if let Some((created, skipped, csv, install_dir)) = self.done.clone() {
                ui.add_space(8.0);
                ui.colored_label(
                    egui::Color32::LIGHT_GREEN,
                    format!("✔ 开天完成：写入 {created} 人，落选 {skipped} 行"),
                );
                if let Some(p) = &csv {
                    ui.colored_label(
                        egui::Color32::LIGHT_BLUE,
                        format!("📄 号码对照表：{p}"),
                    );
                }
                ui.label(format!("📦 安装目录：{install_dir}（含资源调度中心 + server / a11 / collector.exe + server.json）"));
                ui.label(
                    "已完成：起服务器 → 注入通讯录 → 盘古首次全量包 → 启动 A11桌面。整目录可拷到A11服务部署。",
                );
                ui.horizontal(|ui| {
                    if ui.button("🚀 重新启动 A11").clicked() {
                        match launch_nvwa(std::path::Path::new(&install_dir)) {
                            Ok(()) => self.launch_error = None,
                            Err(e) => self.launch_error = Some(format!("{e:#}")),
                        }
                    }
                    if ui.button("📂 打开安装目录").clicked() {
                        let _ = std::process::Command::new("explorer.exe")
                            .arg(&install_dir).spawn();
                    }
                });
                if let Some(e) = &self.launch_error {
                    ui.colored_label(egui::Color32::RED, format!("A11 启动失败：{e}"));
                }
                // 收尾（12-18 定调）：完成后提示保留 / 删除盘古 exe，不自动删也不默认留。
                ui.add_space(6.0);
                ui.separator();
                ui.label(egui::RichText::new("盘古工具如何处理？").strong());
                ui.label(
                    "保留：日后可用「库盘古重开」就地重建/恢复；删除：清掉可停服清库的工具本体。",
                );
                ui.horizontal(|ui| {
                    if ui.button("✅ 保留盘古并退出").clicked() {
                        std::process::exit(0);
                    }
                    if self.confirm_delete_pangu {
                        if ui.button(egui::RichText::new("⚠ 确认删除盘古并退出").color(egui::Color32::RED)).clicked() {
                            let no_log = |_s: String| {};
                            match schedule_pangu_self_delete(&no_log) {
                                Ok(()) => std::process::exit(0),
                                Err(e) => self.launch_error = Some(format!("自删失败：{e:#}")),
                            }
                        }
                        if ui.button("取消").clicked() {
                            self.confirm_delete_pangu = false;
                        }
                    } else if ui.button("🗑 删除盘古").clicked() {
                        self.confirm_delete_pangu = true;
                    }
                });
            }
            ui.add_space(10.0);
            let preview_path = self.db_path.clone();
            self.preview.ui(ui, &preview_path);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn default_dirs_are_user_writable_and_db_derives_from_service_dir() {
        // 默认目录须落在普通用户可写处（无需管理员），且服务/终端一致、库随服务目录派生。
        let expected = format!(
            "{}\\a11",
            std::env::var("LOCALAPPDATA").unwrap_or_else(|_| "C:\\Users\\test\\AppData\\Local".into())
        );
        assert_eq!(default_service_dir(), expected);
        assert_eq!(default_terminal_dir(), expected);
        assert_eq!(default_db_path(), format!("{expected}\\a11_center.db"));
    }

    #[test]
    fn set_dirs_derive_db_independently() {
        let mut app = PanguApp::new();
        let svc = std::env::temp_dir().join("a11_service_dir_test");
        let term = std::env::temp_dir().join("a11_terminal_dir_test");
        app.set_service_dir(svc.display().to_string());
        app.set_terminal_dir(term.display().to_string());
        // 中心库只随服务目录派生，不受终端目录影响。
        assert_eq!(app.db_path, svc.join("a11_center.db").display().to_string());
        assert_eq!(app.service_dir, svc.display().to_string());
        assert_eq!(app.terminal_dir, term.display().to_string());
        // 末尾斜杠被规整掉。
        app.set_service_dir(format!("{}\\", svc.display()));
        app.set_terminal_dir(format!("{}\\", term.display()));
        assert_eq!(app.service_dir, svc.display().to_string());
        assert_eq!(app.terminal_dir, term.display().to_string());
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "a11_pangu_release_{}_{}_{}",
            tag,
            std::process::id(),
            a11::util::datetime_i64()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn release_copies_full_set_to_both_dirs_and_it_plugin_to_terminal_resource() {
        let root = temp_dir("ok");
        let src = root.join("pangu");
        let svc = root.join("service");
        let term = root.join("terminal");
        fs::create_dir_all(&src).unwrap();
        for name in RUNTIME_EXES {
            fs::write(src.join(name), format!("binary-{name}")).unwrap();
        }
        let notes = release_runtime_from(&src, &svc, &term).unwrap();
        assert!(notes.iter().any(|n| n.contains("server.exe")), "{notes:?}");
        // 两套各自完整：两个目录都有全套 5 个 exe。
        for dir in [&svc, &term] {
            for name in RUNTIME_EXES {
                assert_eq!(
                    fs::read(dir.join(name)).unwrap(),
                    format!("binary-{name}").into_bytes(),
                    "{name} 未在 {} 中正确复制", dir.display()
                );
            }
            assert!(dir.join("server.json").is_file(), "{} 缺 server.json", dir.display());
        }
        // IT 插件 → 终端目录的独立资源区（与资源区同规则）。
        let it_dir = a11::db::resource_db_path_of_dir(&term).parent().unwrap().to_path_buf();
        for name in ["it_owner.exe"] {
            assert_eq!(fs::read(it_dir.join(name)).unwrap(), format!("binary-{name}").into_bytes());
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn release_from_package_dir_skips_self_copy_and_still_writes_config() {
        // CLI 单目录语义：发布包目录就是安装目录，自复制会 os error 32。
        let root = temp_dir("self");
        let dir = root.join("pangu");
        fs::create_dir_all(&dir).unwrap();
        for name in RUNTIME_EXES {
            fs::write(dir.join(name), format!("binary-{name}")).unwrap();
        }
        let notes = release_runtime_from(&dir, &dir, &dir).unwrap();
        assert!(
            notes.iter().any(|n| n.contains("跳过自复制")),
            "应明确跳过源=目标的复制：{notes:?}"
        );
        assert!(dir.join("server.json").is_file(), "自复制跳过不能中断后续释放");
        let it_dir = a11::db::resource_db_path_of_dir(&dir).parent().unwrap().to_path_buf();
        assert!(it_dir.join("it_owner.exe").is_file(), "IT 插件必须照常释放");
        for rid in [a11::model::RESOURCE_ID_HR, a11::model::RESOURCE_ID_IT] {
            assert!(
                dir.join(rid.as_i64().to_string()).join("icon.svg").is_file(),
                "资源图标必须照常释放"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn release_from_pangu_subdir_installs_into_parent_dir() {
        // 12-21 发布布局：编译结果（pangu + 配套运行时 exe）散装在 pangu\ 子目录，
        // 点 pangu.exe 开天时从该子目录把程序释放到上级目录（安装目录）。
        let root = temp_dir("parent");
        let src = root.join("pangu");
        fs::create_dir_all(&src).unwrap();
        for name in RUNTIME_EXES {
            fs::write(src.join(name), format!("binary-{name}")).unwrap();
        }
        // 上级目录即安装目录（CLI 单目录语义）：源=root\pangu，目标=root。
        let notes = release_runtime_from(&src, &root, &root).unwrap();
        assert!(
            !notes.iter().any(|n| n.contains("跳过自复制")),
            "源目录≠安装目录时不应跳过复制：{notes:?}"
        );
        for name in RUNTIME_EXES {
            assert_eq!(
                fs::read(root.join(name)).unwrap(),
                format!("binary-{name}").into_bytes(),
                "{name} 未从 pangu 子目录释放到上级安装目录"
            );
        }
        // 源目录自身保持发布包原样（配套 exe 仍在 pangu\ 里）。
        for name in RUNTIME_EXES {
            assert!(src.join(name).is_file(), "发布包目录 {name} 不应被移走");
        }
        assert!(root.join("server.json").is_file(), "上级安装目录缺 server.json");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn release_copies_frontend_core_excluding_dl_and_is_idempotent() {
        let root = temp_dir("frontend");
        let src = root.join("pangu");
        let svc = root.join("service");
        let term = root.join("terminal");
        fs::create_dir_all(&src).unwrap();
        for name in RUNTIME_EXES {
            fs::write(src.join(name), format!("binary-{name}")).unwrap();
        }
        // 发布包前端：网页核心 + 一个体积大的 dl/ 下载包（不应被释放）。
        fs::create_dir_all(src.join("frontend/css")).unwrap();
        fs::create_dir_all(src.join("frontend/js")).unwrap();
        fs::create_dir_all(src.join("frontend/dl")).unwrap();
        fs::write(src.join("frontend/index.html"), "<html>a11</html>").unwrap();
        fs::write(src.join("frontend/css/app.css"), "body{}").unwrap();
        fs::write(src.join("frontend/js/app.js"), "console.log(1)").unwrap();
        fs::write(src.join("frontend/dl/pangu.exe"), "BIG-DOWNLOAD-PACKAGE").unwrap();

        let notes = release_runtime_from(&src, &svc, &term).unwrap();
        assert!(
            notes.iter().any(|n| n.contains("前端网页核心")),
            "应记录前端释放：{notes:?}"
        );
        for dir in [&svc, &term] {
            assert_eq!(fs::read(dir.join("frontend/index.html")).unwrap(), b"<html>a11</html>");
            assert_eq!(fs::read(dir.join("frontend/css/app.css")).unwrap(), b"body{}");
            assert_eq!(fs::read(dir.join("frontend/js/app.js")).unwrap(), b"console.log(1)");
            // 发布包前端里的大下载包（frontend/dl/）不应随前端核心复制过来。
            assert!(
                !dir.join("frontend/dl/pangu.exe").exists(),
                "前端核心复制不应带出发布包 dl/ 大包到 {}",
                dir.display()
            );
        }
        // 发布包源保持原样。
        assert!(src.join("frontend/dl/pangu.exe").is_file(), "发布包 dl/ 不应被改动");

        // 幂等：发布包=安装目录时前端自复制跳过，不报错也不破坏源文件。
        let notes2 = release_runtime_from(&src, &src, &src).unwrap();
        assert!(notes2.iter().any(|n| n.contains("前端网页核心")), "{notes2:?}");
        assert_eq!(fs::read(src.join("frontend/index.html")).unwrap(), b"<html>a11</html>");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn release_copies_download_page_exes_into_service_frontend_dl() {
        let root = temp_dir("download");
        let src = root.join("pangu");
        let svc = root.join("service");
        let term = root.join("terminal");
        fs::create_dir_all(&src).unwrap();
        for name in RUNTIME_EXES {
            fs::write(src.join(name), format!("binary-{name}")).unwrap();
        }
        release_runtime_from(&src, &svc, &term).unwrap();
        // 下载页两个程序落在服务目录 frontend/dl/。
        for name in ["a11.exe", "collector.exe"] {
            assert_eq!(
                fs::read(svc.join("frontend/dl").join(name)).unwrap(),
                format!("binary-{name}").into_bytes(),
                "下载程序 {name} 未落在服务目录 frontend/dl/"
            );
        }
        // 终端目录不承担下载页，不必放 dl/。
        assert!(!term.join("frontend/dl").exists(), "终端目录不应放下载包");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn release_reports_missing_exe_names() {
        let root = temp_dir("missing");
        let src = root.join("pangu");
        let svc = root.join("service");
        let term = root.join("terminal");
        fs::create_dir_all(&src).unwrap();
        // 只放一个，其余三个缺失
        fs::write(src.join("server.exe"), "only-server").unwrap();
        let err = release_runtime_from(&src, &svc, &term).unwrap_err().to_string();
        assert!(err.contains("collector.exe"), "{err}");
        assert!(err.contains("a11.exe"), "{err}");
        assert!(err.contains("it_owner.exe"), "{err}");
        assert!(!err.contains("server.exe"), "已存在的不应报缺失：{err}");
        let _ = fs::remove_dir_all(&root);
    }
}
