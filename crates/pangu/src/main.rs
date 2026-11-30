//! pangu：a11 数据库本地初始化工具（egui GUI + 无界面 CLI）。
//!
//! **身份库只能由本工具创建**：服务端只打开既有库，不建库、不迁移、不注入
//! 创世账号——避免任何服务端自动建身份的逻辑形成后门（2026-11-29 定调）。
//! 花名册 Excel 解析/批量写入也只在本工具内（服务端无 Excel 导入入口）。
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
use a11::util::{datetime_i64_from_text, datetime_text};
use a11::roster::{parse_roster, write_users, ImportSkipped, RosterUser};
use a11_terminal::{list_terminals, seed_local_terminal, LocalTerminal, TerminalBrief};

mod db_preview;
use db_preview::DbPreview;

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
    if args.first().map(String::as_str) == Some("--device") {
        if let Err(e) = cli_device(&args[1..]) {
            eprintln!("[pangu] 设备补录/查看失败：{e:#}");
            std::process::exit(1);
        }
        return Ok(());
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
    println!("[pangu] 身份库与资源库就绪：{db_path}");
    match a11_terminal::seed_local_terminal(&conn, &mut ids, "pangu") {
        Ok(Some(msg)) => println!("[pangu] {msg}"),
        Ok(None) => println!("[pangu] 本机设备未补录（已存在或无 MachineGuid），其他设备暂不处理"),
        Err(e) => eprintln!("[pangu] 本机设备补录失败（不影响建库）：{e:#}"),
    }

    if let Some(path) = roster_path {
        let bytes = std::fs::read(&path)
            .with_context(|| format!("读取花名册失败：{path}"))?;
        let (users, skipped) = parse_roster(&bytes).context("花名册解析失败")?;
        let (created, _skipped) = write_users(&conn, &mut ids, &users)?;
        println!("[pangu] 花名册写入 {created} 人，落选 {} 行", skipped.len());
        if created > 0 {
            match export_number_csv(&conn, db_path) {
                Ok(p) => println!("[pangu] 姓名-号码对照表：{p}"),
                Err(e) => eprintln!("[pangu] 对照表导出失败：{e:#}"),
            }
        }
    }
    Ok(())
}

/// 无界面设备补录/查看：`pangu.exe --device <身份库路径>`。
/// 对已有库也生效（刷新核对字段、锚点变化标记待核实），并打印设备台账。
fn cli_device(args: &[String]) -> anyhow::Result<()> {
    let db_path = args
        .first()
        .ok_or_else(|| anyhow::anyhow!("用法：pangu.exe --device <身份库路径>"))?;
    anyhow::ensure!(
        std::path::Path::new(db_path).exists(),
        "身份库不存在：{db_path}"
    );
    let mut ids = BeijingTimeId::new(0);
    let conn = a11::rusqlite::Connection::open(db_path).context("打开身份库失败")?;
    let migrated = a11_terminal::migrate_terminal_times(&conn)?;
    if migrated > 0 {
        println!("[pangu] 已把 {migrated} 条旧设备时间换算为内部 i64");
    }
    let cpu_migrated = a11_terminal::migrate_terminal_cpu(&conn)?;
    if cpu_migrated > 0 {
        println!("[pangu] 已把 {cpu_migrated} 条旧设备的 ProcessorId 压缩为 i64");
    }
    let guid_migrated = a11_terminal::migrate_terminal_guids(&conn)?;
    if guid_migrated > 0 {
        println!("[pangu] 已把 {guid_migrated} 条旧设备的 GUID 压缩为 BLOB(16)");
    }
    match seed_local_terminal(&conn, &mut ids, "pangu-cli-device")? {
        Some(msg) => println!("[pangu] {msg}"),
        None => println!("[pangu] 本机设备未补录（MachineGuid 缺失）"),
    }
    let rows = list_terminals(&conn)?;
    println!("[pangu] 设备台账共 {} 条：", rows.len());
    for t in rows {
        println!(
            "  {} | {} | {} | {} | review={} | first_seen={}",
            t.id,
            t.machine_guid,
            t.brand_model,
            t.status,
            t.review,
            datetime_text(t.first_seen)
        );
    }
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

/// 后台导入任务的进度消息。Done 携带（写入数, 落选数, 号码对照表路径）。
enum Progress {
    Log(String),
    Done(Result<(usize, usize, Option<String>), String>),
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
    /// 导入结果 (写入数, 落选数, 对照表路径)
    done: Option<(usize, usize, Option<String>)>,
    /// 本机采集到的设备指纹（启动即取，界面可查）
    local: LocalTerminal,
    /// 目标库里的设备台账（只读展示）
    devices: Vec<TerminalBrief>,
    /// 设备补录/刷新提示
    device_msg: Option<String>,
    /// 身份库结构与表内容只读预览
    preview: DbPreview,
}

impl PanguApp {
    fn new() -> Self {
        let mut app = Self {
            db_path: "a11_identity.db".to_string(),
            local: a11_terminal::collect(),
            ..Default::default()
        };
        app.preview.refresh(&app.db_path.clone());
        app
    }

    /// 读取目标库设备台账；`do_seed=true` 时先把本机补录/刷新进去。
    fn refresh_devices(&mut self, do_seed: bool) {
        let path = self.db_path.trim().to_string();
        if path.is_empty() || !std::path::Path::new(&path).exists() {
            self.devices.clear();
            self.device_msg = Some("数据库不存在：先开天或选择已有库".to_string());
            return;
        }
        let conn = match a11::rusqlite::Connection::open(&path) {
            Ok(c) => c,
            Err(e) => {
                self.devices.clear();
                self.device_msg = Some(format!("打开库失败：{e}"));
                return;
            }
        };
        if let Err(e) = a11_terminal::migrate_terminal_times(&conn) {
            self.log(format!("[设备] 旧时间换算失败：{e:#}"));
        }
        if let Err(e) = a11_terminal::migrate_terminal_cpu(&conn) {
            self.log(format!("[设备] ProcessorId 压缩迁移失败：{e:#}"));
        }
        if let Err(e) = a11_terminal::migrate_terminal_guids(&conn) {
            self.log(format!("[设备] GUID 压缩迁移失败：{e:#}"));
        }
        if do_seed {
            let mut ids = BeijingTimeId::new(0);
            match seed_local_terminal(&conn, &mut ids, "pangu-gui") {
                Ok(Some(msg)) => self.log(format!("[设备] {msg}")),
                Ok(None) => self.log("[设备] 本机设备未补录（MachineGuid 缺失）"),
                Err(e) => self.log(format!("[设备] 补录/刷新失败：{e:#}")),
            }
        }
        match list_terminals(&conn) {
            Ok(rows) => {
                self.device_msg = Some(format!("台账 {} 条（刷新时间以库内为准）", rows.len()));
                self.devices = rows;
            }
            Err(e) => {
                self.devices.clear();
                self.device_msg = Some(format!("读取设备台账失败：{e}"));
            }
        }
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
            self.refresh_devices(false);
            self.preview.refresh(&self.db_path.clone());
        }
    }

    /// 启动后台建库 + 写入任务。
    fn start_creation(&mut self) {
        let db_path = self.db_path.clone();
        let users = self.users.clone();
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
            let run = || -> anyhow::Result<(usize, usize, Option<String>)> {
                if std::path::Path::new(&db_path).exists() {
                    send(Progress::Log(format!("[警告] 目标库已存在，将被打开复用（不删除已有数据）：{db_path}")));
                }
                let mut ids = BeijingTimeId::new(0);
                let conn = a11::db::create_db_at(&db_path, &mut ids)
                    .context("建库失败")?;
                send(Progress::Log("[建库] 完成：身份库 + 资源库就绪，创世账号 PANGU 已注入".to_string()));
                match a11_terminal::seed_local_terminal(&conn, &mut ids, "pangu") {
                    Ok(Some(msg)) => send(Progress::Log(format!("[设备] {msg}"))),
                    Ok(None) => send(Progress::Log("[设备] 本机设备未补录（已存在或无 MachineGuid），其他设备暂不处理".to_string())),
                    Err(e) => send(Progress::Log(format!("[设备] 本机设备补录失败（不影响建库）：{e:#}"))),
                }
                let (created, skipped) = write_users(&conn, &mut ids, &users)?;
                send(Progress::Log(format!(
                    "[写入] 成功 {created} 人，落选 {} 行（原因见预览表）",
                    skipped.len()
                )));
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
                Ok((created, skipped.len(), csv))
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
                        Ok((created, skipped, csv)) => {
                            self.done = Some((created, skipped, csv));
                            self.log(format!("[完成] 共写入 {created} 个用户，落选 {skipped} 行"));
                        }
                        Err(e) => self.log(format!("[失败] {e}")),
                    }
                }
            }
        }
        if finished {
            self.busy = false;
            self.refresh_devices(false);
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
                ui.label("选花名册 → 预览 → 选库位置 → 开天 → 本机设备刷新");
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
            ui.add_space(10.0);
            ui.separator();
            ui.collapsing("本机设备采集（与服务端共用规则）", |ui| {
                egui::Grid::new("local_dev_grid").striped(true).show(ui, |ui| {
                    let d = &self.local;
                    ui.label("machine_guid"); ui.label(&d.machine_guid); ui.end_row();
                    ui.label("system_uuid"); ui.label(&d.system_uuid); ui.end_row();
                    ui.label("terminal_sn"); ui.label(&d.terminal_sn); ui.end_row();
                    ui.label("cpu"); ui.label(&d.cpu); ui.end_row();
                    ui.label("cpu_model"); ui.label(&d.cpu_model); ui.end_row();
                    ui.label("mac_set"); ui.label(&d.mac_set); ui.end_row();
                    ui.label("disk_serial_set"); ui.label(&d.disk_serial_set); ui.end_row();
                    ui.label("brand_model"); ui.label(&d.brand_model); ui.end_row();
                    ui.label("terminal_kind"); ui.label(&d.terminal_kind); ui.end_row();
                    ui.label("memory"); ui.label(&d.memory); ui.end_row();
                    ui.label("gpu"); ui.label(&d.gpu); ui.end_row();
                    ui.label("disk_capacity"); ui.label(&d.disk_capacity); ui.end_row();
                    ui.label("os_version"); ui.label(&d.os_version); ui.end_row();
                    ui.label("os_install_time");
                    ui.label(datetime_text(datetime_i64_from_text(&d.os_install_time))); ui.end_row();
                    ui.label("monitors"); ui.label(&d.monitors); ui.end_row();
                });
            });
            ui.collapsing(format!("库内设备台账（{} 条）", self.devices.len()), |ui| {
                if self.devices.is_empty() {
                    ui.label(egui::RichText::new("库内暂无设备记录").weak());
                } else {
                    egui::Grid::new("devices_grid").striped(true).show(ui, |ui| {
                        ui.strong("id"); ui.strong("machine_guid"); ui.strong("brand_model");
                        ui.strong("status"); ui.strong("review"); ui.strong("first_seen"); ui.end_row();
                        for t in &self.devices {
                            ui.label(t.id.to_string());
                            ui.label(&t.machine_guid);
                            ui.label(&t.brand_model);
                            ui.label(&t.status);
                            ui.label(if t.review { "1" } else { "0" });
                            ui.label(datetime_text(t.first_seen));
                            ui.end_row();
                        }
                    });
                }
            });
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
            ui.add_space(10.0);
            // 第 4 步：设备（独立于开天，已有库也能补录 / 刷新）
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label("④ 本机设备：");
                    if ui.add_enabled(!self.busy, egui::Button::new("刷新/更新本机设备")).clicked() {
                        self.refresh_devices(true);
                    }
                    if let Some(msg) = &self.device_msg {
                        ui.label(msg);
                    }
                });
                ui.label(format!(
                    "machine_guid：{}",
                    if self.local.machine_guid.is_empty() { "未采集到" } else { &self.local.machine_guid }
                ));
                ui.label(
                    "同 GUID 刷新核对字段；锚点变化只标待核实、不覆盖旧值；MachineGuid 变了按同机沿用记录；新机器才建档。",
                );
            });
            if let Some((created, skipped, csv)) = self.done.clone() {
                ui.add_space(8.0);
                ui.colored_label(
                    egui::Color32::LIGHT_GREEN,
                    format!("✔ 完成：写入 {created} 人，落选 {skipped} 行"),
                );
                if let Some(p) = &csv {
                    ui.colored_label(
                        egui::Color32::LIGHT_BLUE,
                        format!("📄 号码对照表：{p}"),
                    );
                }
                ui.label(
                    "把生成的库文件放到 server.exe 同目录（命名 a11_server.db）或设 A11_DB 指向它，即可启动服务端。",
                );
            }
            ui.add_space(10.0);
            let preview_path = self.db_path.clone();
            self.preview.ui(ui, &preview_path);
            });
        });
    }
}
