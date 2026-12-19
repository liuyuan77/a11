//! collector：独立终端信息采集工具（egui GUI + CLI），设备信息的提取与查看入口。
//! 原名 asset（更早 pc_ledger），2026-12-19 按用户定调统一更名为 collector。
//!
//! 采集核心只此一份，放在 `a11-terminal`：pangu / nvwa / collector 三方共用。
//! 盘古只在开天时把当前设备补录进身份库并绑 owner=PANGU；设备信息的独立提取、
//! 采集样本查看、库内设备台账只读查看，已完全从盘古移交到本工具（同为 egui）。
//! 本工具不写身份库——建库补录仍由盘古负责，握手仍由 nvwa 负责。
//! 资产表沿用原版「设备信息登记表.xlsx」的列结构与颜色标记：
//! 主机一行，每个外接显示器再占一行；式样与原 `asset.rs` 对齐（列名属业务字段，不随工具更名）。
//!
//! 用法：
//!   双击 / collector             打开 egui 窗口：查看采集样本、导出资产表 / 指纹、
//!                                **上传给 IT 确认**（女娲补充通道，网络可达时首选）
//!   collector --json             打印本机资产指纹 JSON（命令行）
//!   collector --hello            打印可直接 POST /api/cmd 的 `terminal_hello` 报文
//!   collector --out <文件>       把指纹 JSON 写到文件（UTF-8）
//!   collector --xlsx <文件>      生成「设备信息登记表.xlsx」到指定路径
//!   collector --push <地址> [--id <工号> --pw <密码>]
//!                                发终端确认流程：hello→login(1号)→submit_flow→logout。
//!                                默认 1/1（采集工具专用匿名用户，只发流程不写资源）；
//!                                服务端缓存后由 IT 拥有者做 Git 式三方合并。
//!                                密码缺省读环境变量 A11_COLLECTOR_PW（避免留在命令行历史）。

// release 作为 Windows GUI 程序发布，双击运行不弹 cmd 窗口（debug 保留控制台便于调试）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod upload;

use a11::util::{datetime_i64_from_text, datetime_text};
use a11_terminal::{LocalTerminal, TerminalBrief};
use anyhow::{Context, Result};
use eframe::egui;
use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Workbook, Worksheet};

/// (列名, 列宽) —— 在原版基础上把 cpu 列改为可读型号短名，末列补 ProcessorId（i64 还原的 hex）。
/// 设备 SN 已取消：不进资产表，也不在采集/协议/身份库中保留。
const COLUMNS: [(&str, u16); 22] = [
    ("no", 6),
    ("asset_no", 12),
    ("device_name", 15),
    ("department", 12),
    ("owner", 12),
    ("brand_model", 25),
    ("cpu", 25),
    ("memory", 15),
    ("gpu", 30),
    ("disk_capacity", 20),
    ("disk_serial_set", 30),
    ("mac_set", 30),
    ("os_version", 20),
    ("os_install_time", 20),
    ("security_level", 10),
    ("usage", 15),
    ("location", 20),
    ("usage_state", 15),
    ("purchase_date", 25),
    ("software_id", 40),
    ("hardware_id", 40),
    ("processor_id", 20),
];

/// 单元格标记：红色=缺失/必填，黄色=需复核，白色=正常。
#[derive(Clone, Copy)]
enum Mark {
    Missing,
    Warn,
    Normal,
}

fn marked(s: String) -> (String, Mark) {
    if s.is_empty() || s == "未知" || s == "无" {
        (s, Mark::Missing)
    } else {
        (s, Mark::Normal)
    }
}

fn blank() -> (String, Mark) {
    (String::new(), Mark::Missing)
}

fn list(s: &str) -> String {
    s.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// 主机行 + 显示器行；每行必须正好 COLUMNS.len() 个单元格。
fn build_rows(d: &LocalTerminal) -> Vec<Vec<(String, Mark)>> {
    let mut host = vec![
        blank(),                  // 序号
        blank(),                  // 设备编号
        (a11::terminal::terminal_kind_text(d.terminal_kind).to_string(), Mark::Normal), // 设备名称：i64 换算
        blank(),                  // 部门
        blank(),                  // 责任人
        (d.brand_model.clone(), Mark::Warn), // 品牌及型号（可能读到 SKU，提示复核）
        // CPU 列显示可读型号短名（如 i5-4590）；缺型号时回退到 ProcessorId 短名，避免整列红。
        {
            let short = a11_terminal::short_cpu_model(&d.cpu_model);
            let shown = if short.is_empty() {
                a11_terminal::short_cpu_model(&d.cpu)
            } else {
                short
            };
            marked(shown)
        },
        marked(d.memory.clone()),
        marked(d.gpu.clone()),
        marked(d.disk_capacity.clone()), // 按盘容量现场拼接；主表不再存聚合值
        marked(list(&d.disk_serial_set)),
        marked(list(&d.mac_set)),
        marked(d.os_version.clone()),
        marked(datetime_text(datetime_i64_from_text(&d.os_install_time))),
        ("互联网".to_string(), Mark::Normal), // 密级
        ("办公".to_string(), Mark::Normal),   // 用途
        blank(),                  // 放置地点
        ("在用".to_string(), Mark::Normal),   // 使用情况
        blank(),                  // 购机日期
        marked(d.machine_guid.clone()), // 软件ID = MachineGuid
        marked(d.system_uuid.clone()),  // 硬件ID = System UUID
        marked(a11::util::cpu_i64_to_hex(a11::util::cpu_hex_to_i64(&d.cpu))), // ProcessorId（末列，给程序核对用）
    ];
    assert_eq!(host.len(), COLUMNS.len());

    let mut rows = vec![std::mem::take(&mut host)];
    for name in d
        .monitors
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let mut row = vec![blank(), blank(), ("monitor".to_string(), Mark::Normal)];
        row.extend(std::iter::repeat_n(blank(), 2)); // 部门 / 责任人
        row.push((name.to_string(), Mark::Normal));  // 品牌及型号
        row.extend(std::iter::repeat_n(blank(), 8)); // CPU … 安装时间
        row.push(blank());                 // 密级
        row.push(("办公".to_string(), Mark::Normal));
        row.push(blank());                 // 放置地点
        row.push(("在用".to_string(), Mark::Normal));
        row.push(blank());                 // 购机日期
        row.push(blank());                 // 软件ID
        row.push(blank());                 // 硬件ID
        row.push(blank());                 // ProcessorId（显示器无）
        assert_eq!(row.len(), COLUMNS.len());
        rows.push(row);
    }
    rows
}

fn write_cell(
    sheet: &mut Worksheet,
    row: u32,
    col: u16,
    cell: &(String, Mark),
    missing: &Format,
    warn: &Format,
    normal: &Format,
) -> Result<()> {
    let fmt = match cell.1 {
        Mark::Missing => missing,
        Mark::Warn => warn,
        Mark::Normal => normal,
    };
    sheet
        .write_with_format(row, col, &cell.0, fmt)
        .map_err(|e| anyhow::anyhow!("写入单元格失败：{e}"))?;
    Ok(())
}

fn save_xlsx(d: &LocalTerminal, path: &str) -> Result<()> {
    let mut book = Workbook::new();
    let sheet = book.add_worksheet();
    sheet.set_name("设备信息登记表")?;

    let header = Format::new()
        .set_bold()
        .set_align(FormatAlign::Center)
        .set_border(FormatBorder::Thin);
    let cell_format = |rgb: u32| {
        Format::new()
            .set_align(FormatAlign::Center)
            .set_background_color(Color::RGB(rgb))
            .set_font_color(Color::Black)
            .set_text_wrap()
            .set_border(FormatBorder::Thin)
    };
    let missing = cell_format(0xFFC7CE); // 淡红：缺失/必填
    let warn = cell_format(0xFFEB9C);    // 淡黄：需复核
    let normal = cell_format(0xFFFFFF);  // 白色：正常

    for (col, (title, width)) in COLUMNS.iter().enumerate() {
        sheet.write_with_format(0, col as u16, *title, &header)?;
        sheet.set_column_width(col as u16, *width)?;
    }
    for (r, row) in build_rows(d).into_iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            write_cell(sheet, (r + 1) as u32, c as u16, cell, &missing, &warn, &normal)?;
        }
    }
    book.save(path)
        .with_context(|| format!("保存资产表失败：{path}"))?;
    println!("[collector] 设备信息登记表已写入：{path}");
    Ok(())
}

fn usage() {
    println!(
        "collector —— 终端信息采集（原 asset / pc_ledger），双击打开 egui 窗口查看采集样本并导出\n\
         用法：\n\
           双击 / collector         打开 egui 窗口（采集样本 / 导出资产表 / 只读台账）\n\
           collector --json         打印本机资产指纹 JSON\n\
           collector --hello        打印 terminal_hello 报文（POST /api/cmd 的请求体）\n\
           collector --out <文件>   把指纹 JSON 写到文件\n\
           collector --xlsx <文件>  生成「设备信息登记表.xlsx」到指定路径\n\
           collector --push <地址> [--id <工号> --pw <密码>]\n\
                                    发终端确认流程（默认 1/1 匿名用户，服务端缓存，\n\
                                    待 IT 拥有者合并）；网络不可达用 --xlsx\n\
           collector --help         显示本帮助"
    );
}

/// 双击导出时的默认文件名：设备信息登记表-本地时间戳.xlsx（本地时间，便于按日期找）。
fn default_xlsx_name(now: chrono::DateTime<chrono::Local>) -> String {
    format!("设备信息登记表-{}.xlsx", now.format("%Y%m%d-%H%M%S"))
}

/// exe 所在目录；取不到时退回当前工作目录。
fn exe_dir() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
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
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("cjk".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
    eprintln!("[警告] 未找到系统中文字体，界面中文可能显示为方框");
}

/// 界面按钮产生的动作（避开 egui 闭包内可变借用冲突）。
#[derive(Clone, Copy)]
enum Action {
    Refresh,
    ExportXlsx,
    ExportJson,
    ReadLedger,
    Upload,
    /// 发送成功后由人工点"退出"关闭窗口（非自动退出）。
    Quit,
}

#[derive(Default)]
struct CollectorApp {
    /// 启动即采集的本机指纹样本（原盘古「本机设备采集」面板已移到这里）。
    local: LocalTerminal,
    /// 身份库路径（只读查看设备台账用）
    db_path: String,
    /// 身份库里的设备台账（只读）
    devices: Vec<TerminalBrief>,
    ledger_msg: Option<String>,
    logs: Vec<String>,
    last_xlsx: Option<String>,
    last_json: Option<String>,
    /// 直传服务端（女娲补充通道）表单状态。
    up_server: String,
    up_login_id: String,
    up_password: String,
    /// 后台上传线程的落点：Some = 已完成（Ok/Err 都在）。
    upload_result: std::sync::Arc<std::sync::Mutex<Option<Result<String>>>>,
    uploading: bool,
    /// 发送成功的提示（停留在本界面，等人工点"退出"）。
    upload_done_message: Option<String>,
}

impl CollectorApp {
    fn new() -> Self {
        Self {
            db_path: "a11_center.db".to_string(),
            local: a11_terminal::collect(),
            up_server: a11::DEFAULT_SERVER_URL.to_string(),
            // 1 号 = 资产工具专用匿名用户，GUI 主窗口预填 1/1（用户 2026-12-06 定调）
            up_login_id: "1".to_string(),
            up_password: "1".to_string(),
            ..Default::default()
        }
    }

    fn log(&mut self, line: impl Into<String>) {
        self.logs.push(line.into());
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Refresh => {
                self.local = a11_terminal::collect();
                self.log(format!(
                    "[采集] 已重新采集：machine_guid={}",
                    if self.local.machine_guid.is_empty() {
                        "未采集到"
                    } else {
                        &self.local.machine_guid
                    }
                ));
            }
            Action::ExportXlsx => {
                let path = exe_dir().join(default_xlsx_name(chrono::Local::now()));
                match save_xlsx(&self.local, &path.to_string_lossy()) {
                    Ok(()) => {
                        let s = path.to_string_lossy().into_owned();
                        self.log(format!("[导出] 设备信息登记表：{s}"));
                        self.last_xlsx = Some(s);
                        let _ = std::process::Command::new("explorer").arg(&path).spawn();
                    }
                    Err(e) => self.log(format!("[导出] 资产表失败：{e:#}")),
                }
            }
            Action::ExportJson => {
                let path = exe_dir().join(format!(
                    "设备指纹-{}.json",
                    chrono::Local::now().format("%Y%m%d-%H%M%S")
                ));
                match serde_json::to_string_pretty(&self.local) {
                    Ok(json) => match std::fs::write(&path, format!("{json}\n")) {
                        Ok(()) => {
                            let s = path.to_string_lossy().into_owned();
                            self.log(format!("[导出] 指纹 JSON：{s}"));
                            self.last_json = Some(s);
                        }
                        Err(e) => self.log(format!("[导出] 写 JSON 失败：{e:#}")),
                    },
                    Err(e) => self.log(format!("[导出] JSON 序列化失败：{e:#}")),
                }
            }
            Action::Upload => {
                if self.uploading {
                    return; // 已有上传在跑，防重复点击
                }
                let params = upload::UploadParams {
                    server: self.up_server.trim().to_string(),
                    login_id: self.up_login_id.trim().to_string(),
                    password: self.up_password.clone(),
                };
                if params.server.is_empty() {
                    self.log("[发送] 服务器地址不能为空（网络不可达可用 Excel 导出）");
                    return;
                }
                self.upload_done_message = None;
                self.uploading = true;
                self.log(format!(
                    "[发送] {}（hello → 登录 {} → submit_flow → 退出登录）…",
                    params.server, params.login_id
                ));
                let result = self.upload_result.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let r = upload::push_local_assets(&params);
                    *result.lock().unwrap() = Some(r);
                    ctx.request_repaint();
                });
            }
            Action::Quit => {
                // 人工点退出按钮才关闭（发送成功不自动退，符合用户定调）。
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Action::ReadLedger => {
                let path = self.db_path.trim().to_string();
                if !std::path::Path::new(&path).exists() {
                    self.devices.clear();
                    self.ledger_msg = Some(format!("身份库不存在：{path}"));
                    return;
                }
                match a11::rusqlite::Connection::open(&path)
                    .context("打开身份库失败")
                    .and_then(|conn| a11_terminal::list_terminals(&conn))
                {
                    Ok(rows) => {
                        self.ledger_msg = Some(format!("台账 {} 条（只读）", rows.len()));
                        self.devices = rows;
                    }
                    Err(e) => {
                        self.devices.clear();
                        self.ledger_msg = Some(format!("读取台账失败：{e:#}"));
                    }
                }
            }
        }
    }
}

impl eframe::App for CollectorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 先克隆出展示数据，避免与下面各面板闭包里的 &mut self 借用冲突。
        let local = self.local.clone();
        let devices = self.devices.clone();
        let logs = self.logs.clone();
        let ledger_msg = self.ledger_msg.clone();
        let last_xlsx = self.last_xlsx.clone();
        let last_json = self.last_json.clone();
        let mut db_path = self.db_path.clone();
        let mut up_server = self.up_server.clone();
        let mut up_login_id = self.up_login_id.clone();
        let mut up_password = self.up_password.clone();
        let upload_done_display = self.upload_done_message.clone();
        let self_uploading = self.uploading;
        let mut actions: Vec<Action> = Vec::new();

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("collector · 终端信息采集");
                ui.separator();
                ui.label("设备信息提取 / 样本查看 / 台账只读（建库补录仍由盘古负责）");
            });
            ui.add_space(6.0);
        });

        egui::SidePanel::right("sample").show(ctx, |ui| {
            ui.heading("本机设备采集样本");
            ui.label("与服务端共用采集规则；品牌型号需人工确认，不参与指纹认定。");
            if ui.button("重新采集").clicked() {
                actions.push(Action::Refresh);
            }
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                egui::Grid::new("local_dev_grid").striped(true).show(ui, |ui| {
                    ui.label("machine_guid"); ui.label(&local.machine_guid); ui.end_row();
                    ui.label("system_uuid"); ui.label(&local.system_uuid); ui.end_row();
                    ui.label("cpu"); ui.label(&local.cpu); ui.end_row();
                    ui.label("cpu_model"); ui.label(&local.cpu_model); ui.end_row();
                    ui.label("mac_set"); ui.label(&local.mac_set); ui.end_row();
                    ui.label("disk_serial_set"); ui.label(&local.disk_serial_set); ui.end_row();
                    ui.label("brand_model"); ui.label(&local.brand_model); ui.end_row();
                    ui.label("terminal_kind"); ui.label(format!("{} ({})", local.terminal_kind, a11::terminal::terminal_kind_text(local.terminal_kind))); ui.end_row();
                    ui.label("memory"); ui.label(&local.memory); ui.end_row();
                    ui.label("gpu"); ui.label(&local.gpu); ui.end_row();
                    ui.label("disk_capacities"); ui.label(&local.disk_capacity); ui.end_row();
                    ui.label("os_version"); ui.label(&local.os_version); ui.end_row();
                    ui.label("os_install_time"); ui.label(datetime_text(datetime_i64_from_text(&local.os_install_time))); ui.end_row();
                    ui.label("monitors"); ui.label(&local.monitors); ui.end_row();
                });
            });
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(120.0).stick_to_bottom(true).show(ui, |ui| {
                for line in &logs {
                    ui.monospace(line);
                }
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.heading("导出");
                    ui.horizontal(|ui| {
                        if ui.button("生成设备信息登记表.xlsx").clicked() {
                            actions.push(Action::ExportXlsx);
                        }
                        if ui.button("导出指纹 JSON").clicked() {
                            actions.push(Action::ExportJson);
                        }
                    });
                    if let Some(p) = &last_xlsx {
                        ui.colored_label(egui::Color32::LIGHT_BLUE, format!("📄 资产表：{p}"));
                    }
                    if let Some(p) = &last_json {
                        ui.colored_label(egui::Color32::LIGHT_BLUE, format!("📄 指纹：{p}"));
                    }
                    ui.label("表落在 exe 同目录；命令行还可用 --xlsx / --json / --out / --hello / --push。");
                });

                ui.add_space(10.0);
                ui.group(|ui| {
                    ui.heading("登录 · 采集 · 发送（与女娲同一服务端接口）");
                    ui.label("1 号是资产工具专用匿名用户（预填 1/1，不是资源拥有者，只发流程）。\
                             点确定后后台：判断服务器可达 → 登录 → 发终端确认流程 → 退出登录；\
                             服务器只缓存，IT 拥有者上线后拉取并在其设备做 Git 式三方合并。\
                             机器采集字段自动填，人工字段由 IT 合并时确认。");
                    ui.horizontal(|ui| {
                        ui.label("服务器：");
                        ui.add_sized([220.0, 20.0], egui::TextEdit::singleline(&mut up_server));
                        ui.label("工号：");
                        ui.add_sized([90.0, 20.0], egui::TextEdit::singleline(&mut up_login_id));
                        ui.label("密码：");
                        ui.add_sized([110.0, 20.0],
                            egui::TextEdit::singleline(&mut up_password).password(true));
                    });
                    ui.horizontal(|ui| {
                        let btn = if self_uploading {
                            "发送中…"
                        } else {
                            "确定：登录并发送终端确认流程"
                        };
                        if ui.add_enabled(!self_uploading, egui::Button::new(btn)).clicked() {
                            actions.push(Action::Upload);
                        }
                        if !self_uploading {
                            ui.weak("（网络不可达请改用上方 Excel 导出）");
                        }
                    });
                    if let Some(r) = &upload_done_display {
                        ui.colored_label(egui::Color32::LIGHT_GREEN, r.clone());
                        if ui.button("退出").clicked() {
                            actions.push(Action::Quit);
                        }
                    }
                });

                ui.add_space(10.0);
                ui.group(|ui| {
                    ui.heading("身份库设备台账（只读）");
                    ui.horizontal(|ui| {
                        ui.label("身份库：");
                        ui.add_sized([ui.available_width() - 90.0, 20.0], egui::TextEdit::singleline(&mut db_path));
                        if ui.button("读取台账").clicked() {
                            actions.push(Action::ReadLedger);
                        }
                    });
                    if let Some(msg) = &ledger_msg {
                        ui.label(msg);
                    }
                    if devices.is_empty() {
                        ui.label(egui::RichText::new("库内暂无设备记录（或尚未读取）").weak());
                    } else {
                        egui::Grid::new("devices_grid").striped(true).show(ui, |ui| {
                            ui.strong("id"); ui.strong("machine_guid"); ui.strong("brand_model");
                            ui.strong("state"); ui.strong("状态"); ui.strong("建档时间"); ui.end_row();
                            for t in &devices {
                                ui.label(t.id.to_string());
                                ui.label(&t.machine_guid);
                                ui.label(&t.brand_model);
                                ui.label(format!("{:#x}", t.state));
                                ui.label(t.status_text());
                                ui.label(datetime_text(t.created_at()));
                                ui.end_row();
                            }
                        });
                    }
                });
            });
        });

        self.db_path = db_path;
        self.up_server = up_server;
        self.up_login_id = up_login_id;
        self.up_password = up_password;
        // 先收割后台线程的上传结果，再处理本轮动作（避免日志顺序错乱）。
        // 注意先 take 出来再进 if：MutexGuard 临时值在 if-let 里会延长存活期，与 &mut self 冲突。
        let upload_done = self.upload_result.lock().unwrap().take();
        if let Some(r) = upload_done {
            self.uploading = false;
            match r {
                Ok(msg) => {
                    self.log(format!("[发送] {msg}"));
                    self.upload_done_message = Some(msg);
                }
                Err(e) => self.log(format!("[发送] 失败：{e:#}（网络不可达可先用「生成设备信息登记表.xlsx」人工报送）")),
            }
        }
        for action in actions {
            self.apply(ctx, action);
        }
    }
}

fn run_gui() -> eframe::Result {
    const ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).expect("内置 a11 图标损坏");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1000.0, 720.0])
            .with_title("collector · 终端信息采集")
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("collector", options, Box::new(|cc| {
        load_cjk_fonts(&cc.egui_ctx);
        Ok(Box::new(CollectorApp::new()))
    }))
}

/// 单实例守卫（Windows 命名互斥体）：true = 本进程抢到唯一实例。
/// 仅 GUI 模式调用；--json/--hello/--push 等 CLI 调用不受限，脚本可并发。
#[cfg(windows)]
fn acquire_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    const NAME: &str = "Local\\A11_COLLECTOR_SINGLE_INSTANCE";
    let wide: Vec<u16> = NAME.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, wide.as_ptr());
        if handle.is_null() {
            return true; // 创建失败不拦截，避免误挡正常启动
        }
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn acquire_single_instance() -> bool { true }

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    match mode.as_str() {
        // 双击 / 无参数：打开 egui 窗口，查看采集样本并导出（发布版 GUI 子系统不弹 cmd）。
        "" => {
            if !acquire_single_instance() {
                return Ok(()); // 已有一个 collector 窗口，静默退出
            }
            if let Err(e) = run_gui() {
                eprintln!("[collector] 界面启动失败：{e:#}");
            }
        }
        "--json" => println!("{}", serde_json::to_string_pretty(&a11_terminal::collect())?),
        "--hello" => println!(
            "{}",
            serde_json::to_string_pretty(&a11_terminal::collect().client_msg())?
        ),
        "--out" => {
            let path = args.next().context("--out 缺少文件路径")?;
            let json = serde_json::to_string_pretty(&a11_terminal::collect())?;
            std::fs::write(&path, format!("{json}\n"))
                .with_context(|| format!("写入失败：{path}"))?;
            println!("[collector] 指纹 JSON 已写入：{path}");
        }
        "--xlsx" => {
            let path = args.next().context("--xlsx 缺少文件路径")?;
            save_xlsx(&a11_terminal::collect(), &path)?;
        }
        "--push" => {
            let server = args
                .next()
                .context(format!("--push 缺少服务端地址（如 {}）", a11::DEFAULT_SERVER_URL))?;
            // 默认 1 号匿名用户 1/1（GUI 同口径）；--id/--pw 仅用于覆盖。
            let mut login_id = "1".to_string();
            let mut password = std::env::var("A11_COLLECTOR_PW").unwrap_or_else(|_| "1".to_string());
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--id" => login_id = args.next().context("--id 缺少工号")?,
                    "--pw" => password = args.next().context("--pw 缺少密码")?,
                    other => anyhow::bail!("--push 未知参数：{other}"),
                }
            }
            let params = upload::UploadParams { server, login_id, password };
            match upload::push_local_assets(&params) {
                Ok(msg) => println!("[collector] {msg}"),
                Err(e) => {
                    eprintln!("[collector] 直传失败：{e:#}");
                    eprintln!("[collector] 网络不可达时请改用：collector --xlsx 设备信息登记表.xlsx（人工报送）");
                    std::process::exit(1);
                }
            }
        }
        "--help" | "-h" => usage(),
        other => anyhow::bail!("未知参数：{other}（用 --help 查看用法）"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn asset_columns_exclude_terminal_sn() {
        // 设备 SN 已彻底取消，不是固定资产项，也不应出现在资产表中。
        assert!(!COLUMNS.iter().any(|(name, _)| *name == "terminal_sn"));
        assert_eq!(COLUMNS.len(), 22);
    }

    #[test]
    fn default_name_has_date_and_xlsx_ext() {
        // 固定一个本地时间，验证文件名形态与扩展名。
        let dt = chrono::Local.with_ymd_and_hms(2026, 11, 29, 18, 56, 19).unwrap();
        let name = default_xlsx_name(dt);
        assert!(name.starts_with("设备信息登记表-20261129-185619"), "{name}");
        assert!(name.ends_with(".xlsx"), "{name}");
    }
}
