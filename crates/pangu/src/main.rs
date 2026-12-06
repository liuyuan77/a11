//! pangu：a11 数据库本地初始化工具（egui GUI + 无界面 CLI）。
//!
//! **身份库只能由本工具创建**：服务端只打开既有库，不建库、不迁移、不注入
//! 创世账号——避免任何服务端自动建身份的逻辑形成后门（2026-11-29 定调）。
//! 花名册 Excel 解析/批量写入也只在本工具内（服务端无 Excel 导入入口）。
//! 设备信息的独立提取与样本查看已移交固定资产工具 `asset`（同为 egui）；
//! 本工具只在「开天」时把当前设备补录进身份库并绑 owner=PANGU，不再提供设备查看界面。
//!
//! GUI 流程（宁少勿错）：
//! 1. 选择花名册 xlsx → [`a11::roster::parse_roster`] 解析 + 严格校验，
//!    表格预览「用户清单 / 未导入清单（含中文原因）」；
//! 2. 选择数据库保存位置（默认 `a11_identity.db`）；
//! 3. 「开天」→ [`a11::db::create_db_at`] 建库（含创世账号 PANGU）→
//!    [`a11::roster::write_users`] 批量写库（写库前逐行复核 + 与库内查重）。
//!
//! CLI 模式：`pangu.exe --init <身份库路径> [--roster <花名册.xlsx>]`
//! 只建库（可选带花名册），供 e2e 等自动化场景使用，不开 GUI 窗口。
//!
//! 导入是后台线程执行的（argon2 哈希逐个算，人多时需要点时间），
//! 进度经 channel 回传 UI，避免界面假死。

// release 作为 Windows GUI 程序发布，双击运行不弹 cmd 窗口（debug 保留控制台便于调试）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::mpsc::{channel, Receiver};
use std::thread;

use anyhow::Context as _;
use eframe::egui;
use rfd::FileDialog;

use a11::model::BeijingTimeId;
use a11::roster::{parse_roster, write_users, ImportSkipped, RosterUser};

mod db_preview;
use db_preview::DbPreview;

// build.rs 生成：开天时释放到安装目录的运行时程序（server/nvwa/asset）。
// 发布包里这几个 exe 由 scripts/sync-release.ps1 填进 crates/pangu/assets/，
// 编进 pangu.exe；开发构建缺资源时为空切片，释放逻辑相应跳过。
mod embedded_runtime {
    include!(concat!(env!("OUT_DIR"), "/embedded_runtime.rs"));
}

/// 默认服务端配置：让开天目录拷到服务端后可直接启动（阈值/端口走内置默认）。
const DEFAULT_SERVER_JSON: &str = "{\n  \"addr\": \"0.0.0.0:42024\",\n  \"manage_port\": 42025\n}\n";

/// 安装目录 = 身份库所在目录。相对路径（如 a11_identity.db）取当前工作目录。
fn install_dir_of(db_path: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(db_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
    }
}

/// 把编进盘古的运行时程序释放到安装目录，使其成为可整体拷贝的安装程序。
/// 返回释放说明列表（供 GUI 日志 / CLI 输出）。空资源（开发构建）会被跳过。
fn release_runtime(dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
    use std::fs;
    fs::create_dir_all(dir)
        .with_context(|| format!("创建安装目录失败：{}", dir.display()))?;
    let mut notes = Vec::new();
    for (name, bytes) in [
        ("server.exe", embedded_runtime::SERVER_EXE),
        ("asset.exe", embedded_runtime::ASSET_EXE),
        ("nvwa.exe", embedded_runtime::NVWA_EXE),
    ] {
        if bytes.is_empty() {
            notes.push(format!("[安装] {name} 未打包（开发构建），跳过"));
            continue;
        }
        let target = dir.join(name);
        fs::write(&target, bytes)
            .with_context(|| format!("释放 {name} 失败：{}", target.display()))?;
        notes.push(format!("[安装] 已释放 {name} → {}", target.display()));
    }
    // server.json 不覆盖用户已有配置（拷到服务端后可能已按现场改过）。
    let cfg = dir.join("server.json");
    if !cfg.exists() {
        fs::write(&cfg, DEFAULT_SERVER_JSON)
            .with_context(|| format!("写入默认 server.json 失败：{}", cfg.display()))?;
        notes.push(format!("[安装] 已写入默认 server.json → {}", cfg.display()));
    } else {
        notes.push("[安装] server.json 已存在，保留现场配置".to_string());
    }
    Ok(notes)
}

/// 启动安装目录里的女娲（工作目录设为安装目录，它据此找身份库与设置）。
fn launch_nvwa(dir: &std::path::Path) -> anyhow::Result<()> {
    let exe = dir.join("nvwa.exe");
    if !exe.is_file() {
        anyhow::bail!("安装目录缺少 nvwa.exe：{}（发布包未打包该资源？）", exe.display());
    }
    std::process::Command::new(&exe)
        .current_dir(dir)
        .spawn()
        .with_context(|| format!("启动 nvwa.exe 失败：{}", exe.display()))?;
    Ok(())
}

fn main() -> eframe::Result {
    // 无界面建库模式：pangu.exe --init <身份库路径> [--roster <花名册.xlsx>]
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--init") {
        if let Err(e) = cli_init(&args[1..]) {
            eprintln!("[pangu] 建库失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // 瘦身建库（阶段二，须重建库、不做在线迁移；执行前须停服并确认）：
    // pangu.exe --init-slim <身份库路径>
    if args.first().map(String::as_str) == Some("--init-slim") {
        if let Err(e) = cli_init_slim(&args[1..]) {
            eprintln!("[pangu] 瘦身建库失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // 移交模块（阶段二，盘古传承万物；须停服后执行）：
    // pangu.exe --transfer <身份库路径> --hr <HR拥有者工号> --it <IT管理员工号>
    if args.first().map(String::as_str) == Some("--transfer") {
        if let Err(e) = cli_transfer(&args[1..]) {
            eprintln!("[pangu] 移交失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(first) = args.first() {
        eprintln!("[pangu] 未知参数：{first}（设备提取/查看已移交 asset.exe；建库用 --init）");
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

/// 无界面建库：供自动化测试与命令行运维使用（不写死任何服务端后门开关）。
fn cli_init(args: &[String]) -> anyhow::Result<()> {
    let db_path = args
        .first()
        .ok_or_else(|| anyhow::anyhow!("用法：pangu.exe --init <身份库路径> [--roster <花名册.xlsx>]"))?;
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

    let mut ids = BeijingTimeId::new(0);
    let conn = a11::db::create_db_at(db_path, &mut ids).context("建库失败")?;
    println!("[pangu] 人事库 / IT 源库 / 身份副本就绪：{db_path}");
    // 本机设备补录写 IT 源库（完整字段），再随投影进入身份副本。
    let it_path = a11::db::resource_db_path(db_path);
    if let Ok(it_conn) = a11::rusqlite::Connection::open(&it_path) {
        match a11_terminal::seed_local_terminal(&it_conn, &mut ids, "pangu") {
            Ok(Some(msg)) => println!("[pangu] {msg}"),
            Ok(None) => println!("[pangu] 本机设备未补录（已存在或无 MachineGuid），其他设备暂不处理"),
            Err(e) => eprintln!("[pangu] 本机设备补录失败（不影响建库）：{e:#}"),
        }
    }

    if let Some(path) = roster_path {
        let bytes = std::fs::read(&path)
            .with_context(|| format!("读取花名册失败：{path}"))?;
        let (users, skipped) = parse_roster(&bytes).context("花名册解析失败")?;
        // 花名册写人事源库（独立文件），不直接写身份副本。
        let hr_path = a11::db::hr_db_path(db_path);
        let hr_conn = a11::rusqlite::Connection::open(&hr_path)
            .context("打开人事源库失败")?;
        a11::hr_views::register_hr_functions(&hr_conn)?;
        let (created, _skipped) = write_users(&hr_conn, &mut ids, &users)?;
        println!("[pangu] 花名册写入人事库 {created} 人，落选 {} 行", skipped.len());
        // 人事表导入（导入归盘古）：8 工作表 → hr_* 表 + 离职归档，均在人事源库。
        match a11::hr_xlsx::import_hr(&hr_conn, &mut ids, &bytes) {
            Ok(rep) => println!(
                "[pangu] 人事表导入：hr_staff {} / 变动 {} / 履历 {} / 合同 {} / 证书 {} / 离职归档 {} / 籍贯待确认 {}",
                rep.staff, rep.change, rep.position, rep.contract, rep.certificate,
                rep.retire_archived, rep.native_unresolved
            ),
            Err(e) => eprintln!("[pangu] 人事表导入失败（不影响账号建库）：{e:#}"),
        }
        drop(hr_conn);
        if created > 0 {
            match export_number_csv(&conn, db_path) {
                Ok(p) => println!("[pangu] 姓名-号码对照表：{p}"),
                Err(e) => eprintln!("[pangu] 对照表导出失败：{e:#}"),
            }
        }
    }
    // 人事 / IT 源库导入完成后，统一投影刷新身份副本。
    a11::db::project_sources(&conn)?;
    drop(conn);
    // 释放运行时三件套到身份库同目录：整目录拷到服务端即为安装包。
    match release_runtime(&install_dir_of(db_path)) {
        Ok(notes) => for n in notes { println!("[pangu] {n}"); },
        Err(e) => eprintln!("[pangu] 释放运行时程序失败（不影响建库）：{e:#}"),
    }
    println!("[pangu] 安装目录已就绪，整目录拷贝即可部署服务端/启动女娲。");
    Ok(())
}

/// 瘦身建库（阶段二）：terminals 11 列、monitors 外迁资源库（定稿 4.3）。
/// **须重建库、不做在线迁移**；现行库仍用 `--init`。重建前须停服并确认。
/// 数据迁移（用户/终端/资产搬库）是重建时的独立工作，本命令只建空库结构。
fn cli_init_slim(args: &[String]) -> anyhow::Result<()> {
    let db_path = args
        .first()
        .filter(|p| !p.starts_with("--"))
        .ok_or_else(|| anyhow::anyhow!("用法：pangu.exe --init-slim <身份库路径>"))?;
    if args.len() > 1 {
        anyhow::bail!("未知参数：{}（--init-slim 只建空库结构，不带花名册）", args[1]);
    }
    let mut ids = BeijingTimeId::new(0);
    let conn = a11::db::create_db_at_slim(db_path, &mut ids)
        .with_context(|| format!("瘦身建库失败：{db_path}"))?;
    // 移交前置：读者表就绪（三类 own 挂 0 号，幂等；见 a11::transfer）。
    a11::transfer::ensure_block_readers(&conn)?;
    println!("[pangu] 瘦身身份库就绪：{db_path}（terminals 11 列；monitors→res.monitors；读者表已初始化）");
    Ok(())
}

/// 移交模块（阶段二，定稿 5.1）：0 号把三类资源传承给真实拥有人。
/// 身份库→新生成的 Server:id；HR→HR 拥有者账号；IT→IT管理员账号（与人事类似）。
/// **执行前须停服**；移交后写权校验对真实拥有者生效（移交前 own=0 仅 0 号可写）。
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
                "未知参数：{other}（用法：pangu.exe --transfer <身份库路径> --hr <工号> --it <工号>）"
            ),
        }
    }
    let db_path = db_path
        .ok_or_else(|| anyhow::anyhow!("缺少身份库路径（用法：pangu.exe --transfer <库路径> --hr <工号> --it <工号>）"))?;
    let hr = hr.ok_or_else(|| anyhow::anyhow!("缺少 --hr <HR拥有者工号>"))?;
    let it = it.ok_or_else(|| anyhow::anyhow!("缺少 --it <IT管理员工号>"))?;

    let mut ids = BeijingTimeId::new(0);
    // 只打开既有库校验，不重建结构：create_db_at 会按 full schema 补表、破坏瘦身库。
    let conn = a11::db::open_db_at(&db_path)
        .with_context(|| format!("打开身份库失败：{db_path}"))?;
    let rep = a11::transfer::transfer_all(&conn, &mut ids, hr, it)?;
    println!(
        "[pangu] 移交完成（传承万物）：身份库→Server:{}，HR→{}，IT→{}",
        rep.server_id, rep.hr_owner, rep.it_owner
    );
    println!("[pangu] 审计已写 main.app_log（source=transfer）；请重启服务端使新写权校验生效。");
    Ok(())
}

/// CSV 字段转义：含逗号 / 引号 / 换行的字段用引号包裹（内部引号翻倍）。
fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// 导出「姓名-号码」对照 CSV（登录改号码直登后的配套，供打印 / 工牌）。
///
/// 落在数据库同目录，文件名带时间戳避免覆盖；UTF-8 BOM 保证 Excel 直接打开不乱码。
/// 列：姓名 / 号码（纯数字）/ 分组显示（4 位一组）。PANGU（0 号）是系统账号不列入。
fn export_number_csv(conn: &a11::rusqlite::Connection, db_path: &str) -> anyhow::Result<String> {
    use a11::db::group_digits;
    use a11::model::BeijingDateTime;
    use std::fmt::Write as _;

    let mut stmt = conn.prepare(
        "SELECT name, id FROM users WHERE id != 0 ORDER BY id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let now = BeijingDateTime::now();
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

/// egui 内置字体不含汉字，加载系统中文字体（找到第一个存在的就用）。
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

/// 后台导入任务的进度消息。Done 携带开天结果。
enum Progress {
    Log(String),
    Done(Result<CreateResult, String>),
}

#[derive(Default)]
struct PanguApp {
    /// 数据库保存位置（用户可选 / 浏览）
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
    /// 启动女娲失败提示
    launch_error: Option<String>,
    /// 身份库结构与表内容只读预览
    preview: DbPreview,
}

impl PanguApp {
    fn new() -> Self {
        let mut app = Self {
            db_path: "a11_identity.db".to_string(),
            ..Default::default()
        };
        app.preview.refresh(&app.db_path.clone());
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

    fn pick_db(&mut self) {
        if let Some(path) = FileDialog::new()
            .set_file_name("a11_identity.db")
            .set_title("选择数据库保存位置")
            .save_file()
        {
            self.db_path = path.display().to_string();
            self.confirm_overwrite = false;
            self.preview.refresh(&self.db_path.clone());
        }
    }

    /// 启动后台建库 + 写入任务。
    fn start_creation(&mut self) {
        let db_path = self.db_path.clone();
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
                if std::path::Path::new(&db_path).exists() {
                    send(Progress::Log(format!("[警告] 目标库已存在，将被打开复用（不删除已有数据）：{db_path}")));
                }
                let mut ids = BeijingTimeId::new(0);
                let conn = a11::db::create_db_at(&db_path, &mut ids)
                    .context("建库失败")?;
                send(Progress::Log("[建库] 完成：人事库 / IT 源库 / 身份副本就绪，创世账号 PANGU 已注入".to_string()));
                // 本机设备补录写 IT 源库（完整字段），再随投影进入身份副本。
                let it_path = a11::db::resource_db_path(&db_path);
                if let Ok(it_conn) = a11::rusqlite::Connection::open(&it_path) {
                    match a11_terminal::seed_local_terminal(&it_conn, &mut ids, "pangu") {
                        Ok(Some(msg)) => send(Progress::Log(format!("[设备] {msg}"))),
                        Ok(None) => send(Progress::Log("[设备] 本机设备未补录（已存在或无 MachineGuid），其他设备暂不处理".to_string())),
                        Err(e) => send(Progress::Log(format!("[设备] 本机设备补录失败（不影响建库）：{e:#}"))),
                    }
                }
                // 花名册写人事源库（独立文件），不直接写身份副本。
                let hr_path = a11::db::hr_db_path(&db_path);
                let hr_conn = a11::rusqlite::Connection::open(&hr_path)
                    .context("打开人事源库失败")?;
                a11::hr_views::register_hr_functions(&hr_conn)?;
                let (created, skipped) = write_users(&hr_conn, &mut ids, &users)?;
                send(Progress::Log(format!(
                    "[写入] 人事库成功 {created} 人，落选 {} 行（原因见预览表）",
                    skipped.len()
                )));
                // 人事表导入（导入归盘古）：8 工作表 → hr_* 表 + 离职归档，均在人事源库。
                if !roster_path.is_empty() {
                    match std::fs::read(&roster_path)
                        .context("重读花名册失败（人事表导入需要原始 xlsx）")
                        .and_then(|bytes| a11::hr_xlsx::import_hr(&hr_conn, &mut ids, &bytes))
                    {
                        Ok(rep) => send(Progress::Log(format!(
                            "[人事] hr_staff {} / 变动 {} / 履历 {} / 合同 {} / 证书 {} / 离职归档 {} / 籍贯待确认 {}",
                            rep.staff, rep.change, rep.position, rep.contract, rep.certificate,
                            rep.retire_archived, rep.native_unresolved
                        ))),
                        Err(e) => send(Progress::Log(format!("[人事] 导入失败（不影响账号建库）：{e:#}"))),
                    }
                }
                drop(hr_conn);
                // 人事 / IT 源库导入完成后，统一投影刷新身份副本。
                a11::db::project_sources(&conn)?;
                // 导出「姓名-号码」对照 CSV（供打印 / 工牌，登录改号码直登后的配套）
                let csv = if created > 0 {
                    match export_number_csv(&conn, &db_path) {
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
                drop(conn);
                // 释放运行时三件套到身份库同目录：整目录拷到服务端即为安装包。
                let dir = install_dir_of(&db_path);
                match release_runtime(&dir) {
                    Ok(notes) => for n in notes { send(Progress::Log(n)); },
                    Err(e) => send(Progress::Log(format!(
                        "[安装] 释放运行时程序失败（不影响建库）：{e:#}"
                    ))),
                }
                send(Progress::Log("[安装] 安装目录已就绪：整目录拷贝即可部署服务端或直接启动女娲".to_string()));
                Ok((created, skipped.len(), csv, dir.to_string_lossy().into_owned()))
            };
            match run() {
                Ok(r) => send(Progress::Done(Ok(r))),
                Err(e) => send(Progress::Done(Err(format!("{e:#}")))),
            }
        });
    }

    /// 轮询后台消息（take-reput 模式避免与 log 的可变借用冲突）。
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

    fn can_create(&self) -> bool {
        // 有花名册就建库+写人；没有花名册也允许建空库（创世账号 + 本机设备），
        // 之后在网页端逐人录入。只要不在忙、库路径非空即可。
        !self.busy && !self.db_path.trim().is_empty()
    }
}

impl eframe::App for PanguApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("pangu · a11 数据库初始化");
                ui.separator();
                ui.label("选花名册 → 预览 → 选库位置 → 开天（设备/人事随开天落地）");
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

        egui::CentralPanel::default().show(ctx, |ui| {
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
            // 第 2 步：库位置
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label("② 数据库保存位置：");
                    let w = ui.available_width() - 200.0;
                    ui.add_sized([w, 20.0], egui::TextEdit::singleline(&mut self.db_path));
                    if ui.add_enabled(!self.busy, egui::Button::new("浏览…")).clicked() {
                        self.pick_db();
                    }
                });
            });
            ui.add_space(12.0);
            // 第 3 步：开天
            ui.horizontal(|ui| {
                let target_exists = std::path::Path::new(&self.db_path).exists();
                let label = if self.confirm_overwrite {
                    "⚠ 目标库已存在，再次点击确认继续（不删除已有数据）"
                } else if self.users.is_empty() {
                    "③ 开天（建空库，之后在网页逐人录入）"
                } else {
                    "③ 开天（建库并写入用户）"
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
                ui.label(format!("📦 安装目录：{install_dir}（含身份库 + server/nvwa/asset.exe + server.json）"));
                ui.label(
                    "整目录拷到服务端预定位置即可部署；本机可直接启动女娲做人事录入。",
                );
                ui.horizontal(|ui| {
                    if ui.button("🚀 启动女娲并退出盘古").clicked() {
                        match launch_nvwa(std::path::Path::new(&install_dir)) {
                            Ok(()) => std::process::exit(0),
                            Err(e) => self.launch_error = Some(format!("{e:#}")),
                        }
                    }
                    if ui.button("📂 打开安装目录").clicked() {
                        let _ = std::process::Command::new("explorer.exe")
                            .arg(&install_dir).spawn();
                    }
                });
                if let Some(e) = &self.launch_error {
                    ui.colored_label(egui::Color32::RED, format!("启动失败：{e}"));
                }
            }
            ui.add_space(10.0);
            let preview_path = self.db_path.clone();
            self.preview.ui(ui, &preview_path);
            });
        });
    }
}
