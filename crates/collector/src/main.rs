//! collector：独立终端信息采集工具（egui GUI + CLI），本机设备采集与发送入口。
//! 原名 asset（更早 pc_ledger），2026-12-19 按用户定调统一更名为 collector。
//!
//! 采集核心只此一份，放在 `a11-terminal`：pangu / nvwa / collector 三方共用。
//! 盘古只在开天时把当前设备补录进资源调度中心并绑 owner=PANGU；本工具不写资源调度中心、
//! 不做建库补录（仍由盘古负责），握手仍由 nvwa 负责。
//! 界面左右两栏：左=本机采集信息（后台异步采集、可重新采集），右=「采集并上传」/「采集并导出 JSON」
//! 两个单选按钮 + 一个「确认」按钮；启动即弹窗并同步开始 60 秒倒计时与定期网络检查（全程常驻），
//! 点「确认」只锁定意图、采集完成后执行（导出 JSON 时弹保存文件选择框，由人定路径与文件名）；
//! 60 秒未确认先关闭选择控件，再按默认「采集并上传」自动执行一次
//! （自动结算只发生一次，执行完控件恢复、窗口不关闭，可继续单选+确认）；网络不通时关闭上传单选项并提示人工导出；
//! 不再提供 Excel 导出。
//!
//! 用法：
//!   双击 / collector             打开 egui 窗口：导出采集数据 JSON，
//!                                或 **以 1 号匿名用户发终端确认流程**（网络可达时首选）
//!   collector --json             打印本机采集数据 JSON（与终端确认流程 payload 同内容）
//!   collector --hello            打印可直接 POST /api/cmd 的 `terminal_hello` 报文
//!   collector --out <文件>       把采集数据 JSON 写到文件（UTF-8）
//!   collector --push <地址> [--id <工号> --pw <密码>]
//!                                发终端确认流程：hello→login(1号)→submit_flow→logout。
//!                                默认 1/1（采集工具专用匿名用户，只发流程不写资源）；
//!                                A11服务缓存后由 IT 拥有者做 Git 式三方合并；
//!                                网络不可达用 --out 导出采集数据 JSON 人工报送。
//!                                密码缺省读环境变量 A11_COLLECTOR_PW（避免留在命令行历史）。

// release 作为 Windows GUI 程序发布，双击运行不弹 cmd 窗口（debug 保留控制台便于调试）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod upload;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use a11::util::{compact_stamp, datetime_iso};
use a11_terminal::CollectedData;
use anyhow::{Context, Result};
use eframe::egui;

/// 启动后等待用户选择的倒计时；到期未选默认「采集并上传」。
const COUNTDOWN: Duration = Duration::from_secs(60);
/// 单次只读网络检查的超时与定期检查间隔。
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_INTERVAL: Duration = Duration::from_secs(3);

fn usage() {
    println!(
        "collector —— 终端信息采集（原 asset / pc_ledger），双击打开 egui 窗口异步采集、上传或导出\n\
         用法：\n\
           双击 / collector         打开 egui 窗口（60 秒倒计时；两单选 + 确认按钮，导出时弹保存框）\n\
           collector --json         打印采集数据 JSON（与终端确认流程 payload 同内容）\n\
           collector --hello        打印 terminal_hello 报文（POST /api/cmd 的请求体）\n\
           collector --out <文件>   把采集数据 JSON 写到文件\n\
           collector --push <地址> [--id <工号> --pw <密码>]\n\
                                    发终端确认流程（默认 1/1 匿名用户，A11服务缓存，\n\
                                    待 IT 拥有者合并）；网络不可达用 --out 导出采集数据 JSON\n\
           collector --help         显示本帮助"
    );
}

/// 采集数据 JSON 默认文件名：采集数据-本地时间戳.json（与终端确认流程 payload 同内容）。
fn default_data_json_name(now: const_time::DefaultDateTime) -> String {
    format!("采集数据-{}.json", compact_stamp(now))
}

/// 导出采集数据 JSON：与 `submit_flow` 的采集增量 payload 同真源（a11-terminal），
/// 内容与发给服务器的完全一致，仅终端 id 值为 0（离线导出尚未 hello 认定）。
fn export_data_json(d: &CollectedData, path: &str) -> Result<()> {
    let json = serde_json::to_string_pretty(&d.export_data_json())?;
    std::fs::write(path, format!("{json}\n"))
        .with_context(|| format!("写入采集数据失败：{path}"))?;
    Ok(())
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

/// 单选按钮的报送方式；点「确认」后才成为待执行意图。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Upload,
    ExportJson,
}

fn choice_name(c: Choice) -> &'static str {
    match c {
        Choice::Upload => "采集并上传",
        Choice::ExportJson => "采集并导出 JSON",
    }
}

/// 倒计时结算（全程只发生一次）：未确认则按当前单选（默认「采集并上传」）锁定并执行一次；
/// 网络不通时不擅自上传、也不自动导出，提示人工选导出并点确认。
/// `countdown_done` 防止后续帧重锁导致反复发送；自动执行结束后单选与确认控件恢复，窗口不关闭。
fn settle_countdown(
    countdown_done: &mut bool,
    selected: &mut Option<Choice>,
    pending: &mut Option<Choice>,
    online: bool,
    elapsed: Duration,
) -> Option<&'static str> {
    if *countdown_done || elapsed < COUNTDOWN {
        return None;
    }
    *countdown_done = true;
    if pending.is_some() {
        return None; // 用户已在倒计时期内点过确认，不覆盖
    }
    let choice = selected.unwrap_or(Choice::Upload);
    if choice == Choice::Upload && !online {
        return Some("[倒计时] 60 秒到，但网络不通且上传已关闭；请选「采集并导出 JSON」后点「确认」人工报送");
    }
    *selected = Some(choice);
    *pending = Some(choice);
    Some(match choice {
        Choice::Upload => "[倒计时] 60 秒到，先关闭单选与确认按钮，再按默认「采集并上传」执行（采集完成后发出）",
        Choice::ExportJson => "[倒计时] 60 秒到，先关闭单选与确认按钮，再按已选「采集并导出 JSON」执行（采集完成后导出）",
    })
}

/// 定期网络检查的状态机（纯逻辑，可单测）。
/// 初始为在线（乐观）：首次检查失败立即关闭上传按钮；
/// 离线后需连续两次检查成功才重新打开，避免网络抖动导致按钮反复闪烁。
#[derive(Clone, Debug)]
struct ProbeState {
    online: bool,
    ok_streak: u8,
    last_error: Option<String>,
}

impl Default for ProbeState {
    fn default() -> Self {
        Self { online: true, ok_streak: 2, last_error: None }
    }
}

impl ProbeState {
    fn apply(&mut self, ok: bool, err: Option<String>) {
        if ok {
            self.ok_streak = self.ok_streak.saturating_add(1).min(2);
            if self.online || self.ok_streak >= 2 {
                self.online = true;
                self.last_error = None;
            }
        } else {
            self.ok_streak = 0;
            self.online = false;
            self.last_error = err;
        }
    }
}

/// 界面按钮产生的动作（避开 egui 闭包内可变借用冲突）。
#[derive(Clone, Copy)]
enum Action {
    Refresh,
    Choose(Choice),
    Confirm,
    /// 发送成功后由人工点"退出"关闭窗口（非自动退出）。
    Quit,
}

struct CollectorApp {
    /// 后台异步采集的本机指纹；上传与导出 JSON 共用这一份。
    local: CollectedData,
    collecting: bool,
    collected_ok: bool,
    /// 后台采集线程的落点：Some = 已完成（Ok/Err 都在）。
    collect_result: Arc<Mutex<Option<Result<CollectedData>>>>,
    /// 倒计时起点（启动瞬间设定）。
    countdown_start: Instant,
    /// 单选按钮当前选中项（尚未确认）。
    selected: Option<Choice>,
    /// 已确认（或倒计时自动结算）的待执行意图；采集完成后执行。
    pending: Option<Choice>,
    /// 倒计时已自动结算（只结算一次，避免 take() 消费后反复触发上传）。
    countdown_done: bool,
    /// 定期网络检查状态、最近检查时间与当前服务器地址（供检查线程读取）。
    probe: Arc<Mutex<ProbeState>>,
    last_probe_at: Arc<Mutex<String>>,
    last_online: bool,
    server_addr: Arc<Mutex<String>>,
    logs: Vec<String>,
    last_json: Option<String>,
    /// 直传A11服务（A11桌面补充通道）表单状态。
    up_server: String,
    up_login_id: String,
    up_password: String,
    /// 后台上传线程的落点：Some = 已完成（Ok/Err 都在）。
    upload_result: Arc<Mutex<Option<Result<String>>>>,
    uploading: bool,
    /// 发送成功的提示（停留在本界面，等人工点"退出"）。
    upload_done_message: Option<String>,
}

impl CollectorApp {
    fn new(ctx: egui::Context) -> Self {
        let collect_result = Arc::new(Mutex::new(None));
        let probe = Arc::new(Mutex::new(ProbeState::default()));
        let last_probe_at = Arc::new(Mutex::new("尚未检查".to_string()));
        let server_addr = Arc::new(Mutex::new(a11::DEFAULT_SERVER_URL.to_string()));
        let mut app = Self {
            local: CollectedData::default(),
            collecting: true,
            collected_ok: false,
            collect_result: collect_result.clone(),
            countdown_start: Instant::now(),
            selected: None,
            pending: None,
            countdown_done: false,
            probe: probe.clone(),
            last_probe_at: last_probe_at.clone(),
            last_online: true,
            server_addr: server_addr.clone(),
            logs: Vec::new(),
            last_json: None,
            up_server: a11::DEFAULT_SERVER_URL.to_string(),
            // 1 号 = 资产工具专用匿名用户，GUI 主窗口预填 1/1（用户 2026-12-06 定调）
            up_login_id: "1".to_string(),
            up_password: "1".to_string(),
            upload_result: Arc::new(Mutex::new(None)),
            uploading: false,
            upload_done_message: None,
        };
        app.log("[启动] 后台采集中，60 秒内未点确认将默认「采集并上传」一次；定期网络检查全程常驻，网络不通时仅提示，不自动导出");
        app.start_collect(ctx.clone());

        // 定期只读网络检查（全程常驻，不因选择、确认或执行结束而停止）：
        // GET 根路径判连通，不写A11服务、不发 terminal_hello。
        let repaint = ctx;
        std::thread::spawn(move || loop {
            let server = server_addr.lock().unwrap().clone();
            let r = upload::probe_server(&server, PROBE_TIMEOUT);
            let ok = r.is_ok();
            let err = r.err().map(|e| format!("{e:#}"));
            probe.lock().unwrap().apply(ok, err);
            let (_, _, _, h, mi, s, _) = const_time::DefaultDateTime::now().ymd_hms();
            *last_probe_at.lock().unwrap() = format!("{h:02}:{mi:02}:{s:02}");
            repaint.request_repaint();
            std::thread::sleep(PROBE_INTERVAL);
        });
        app
    }

    fn log(&mut self, line: impl Into<String>) {
        self.logs.push(line.into());
    }

    fn start_collect(&mut self, ctx: egui::Context) {
        self.collecting = true;
        self.collected_ok = false;
        self.selected = None; // 重新采集清空单选与未执行意图
        self.pending = None;
        self.countdown_done = false;
        self.countdown_start = Instant::now(); // 重采重新给 60 秒选择窗口
        let result = self.collect_result.clone();
        *result.lock().unwrap() = None;
        std::thread::spawn(move || {
            let r = a11_terminal::collect();
            *result.lock().unwrap() = Some(Ok(r));
            ctx.request_repaint();
        });
    }

    /// 弹系统保存文件选择框，默认落在 exe 同目录、文件名 `采集数据-时间戳.json`；取消则不写文件。
    fn do_export_json(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .set_title("保存采集数据 JSON")
            .set_directory(exe_dir())
            .set_file_name(default_data_json_name(const_time::DefaultDateTime::now()))
            .save_file()
        else {
            self.log("[导出] 已取消保存采集数据 JSON");
            return;
        };
        match export_data_json(&self.local, &path.to_string_lossy()) {
            Ok(()) => {
                let s = path.to_string_lossy().into_owned();
                self.log(format!("[导出] 采集数据：{s}（与终端确认流程内容一致）"));
                self.last_json = Some(s);
            }
            Err(e) => self.log(format!("[导出] 采集数据失败：{e:#}")),
        }
    }

    fn do_start_upload(&mut self, ctx: &egui::Context, probe: &ProbeState) {
        if !probe.online {
            self.log("[发送] 网络不通，上传按钮已关闭；请点「采集并导出 JSON」人工报送");
            return;
        }
        if self.uploading {
            return; // 已有上传在跑，防重复点击
        }
        let params = upload::UploadParams {
            server: self.up_server.trim().to_string(),
            login_id: self.up_login_id.trim().to_string(),
            password: self.up_password.clone(),
        };
        if params.server.is_empty() {
            self.log("[发送] 服务器地址不能为空（网络不通可点「采集并导出 JSON」人工报送）");
            return;
        }
        self.upload_done_message = None;
        self.uploading = true;
        self.log(format!(
            "[发送] {}（hello → 登录 {} → submit_flow → 退出登录）…",
            params.server, params.login_id
        ));
        let d = self.local.clone();
        let result = self.upload_result.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = upload::push_collected(&d, &params);
            *result.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }

    /// 点「确认」只锁定意图，采集完成后才执行；网络不通时不擅自导出。
    /// 执行后 `pending` 清空，单选与确认控件恢复可用，窗口不关闭。
    fn run_intent(&mut self, ctx: &egui::Context, probe: &ProbeState) {
        if self.collecting || !self.collected_ok || self.uploading {
            return;
        }
        let Some(choice) = self.pending.take() else { return };
        match choice {
            Choice::ExportJson => self.do_export_json(),
            Choice::Upload => self.do_start_upload(ctx, probe),
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Refresh => {
                if self.collecting {
                    return;
                }
                self.log("[采集] 后台重新采集中…");
                self.start_collect(ctx.clone());
            }
            Action::Choose(c) => {
                if self.pending.is_some() {
                    return;
                }
                if c == Choice::Upload && !self.probe.lock().unwrap().online {
                    self.log("[选择] 网络不通，上传选项已关闭；请选择「采集并导出 JSON」人工报送");
                    return;
                }
                self.selected = Some(c);
                self.log(format!("[选择] 已选中「{}」，点「确认」后执行", choice_name(c)));
            }
            Action::Confirm => {
                if self.pending.is_some() {
                    return;
                }
                let Some(c) = self.selected else {
                    self.log("[确认] 请先单选「采集并上传」或「采集并导出 JSON」");
                    return;
                };
                let probe = self.probe.lock().unwrap().clone();
                if c == Choice::Upload && !probe.online {
                    self.log("[确认] 网络不通，上传选项已关闭；请改选「采集并导出 JSON」人工报送");
                    return;
                }
                self.pending = Some(c);
                self.log(format!("[确认] 已确认「{}」，采集完成后执行", choice_name(c)));
            }
            Action::Quit => {
                // 人工点退出按钮才关闭（发送成功不自动退，符合用户定调）。
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

impl eframe::App for CollectorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 倒计时在 UI 绘制前结算：到点先把单选与确认按钮置为关闭态，下一帧再执行默认动作。
        let probe_before = self.probe.lock().unwrap().clone();
        let just_settled = settle_countdown(
            &mut self.countdown_done,
            &mut self.selected,
            &mut self.pending,
            probe_before.online,
            self.countdown_start.elapsed(),
        );
        if let Some(line) = just_settled {
            self.log(line);
        }
        // 网络状态发生切换时记一条，便于直观确认定期网络检查全程常驻（不写A11服务审计）。
        if probe_before.online != self.last_online {
            self.last_online = probe_before.online;
            self.log(if probe_before.online {
                "[网络] 已恢复：连续两次检查成功，上传选项与确认按钮已重新开启"
            } else {
                "[网络] 不通：已关闭上传选项（上传待确认也不可执行），导出选项仍可用"
            });
        }
        let last_probe_text = self.last_probe_at.lock().unwrap().clone();
        // 先克隆出展示数据，避免与下面各面板闭包里的 &mut self 借用冲突。
        let local = self.local.clone();
        let logs = self.logs.clone();
        let last_json = self.last_json.clone();
        let mut up_server = self.up_server.clone();
        let mut up_login_id = self.up_login_id.clone();
        let mut up_password = self.up_password.clone();
        let upload_done_display = self.upload_done_message.clone();
        let self_uploading = self.uploading;
        let self_collecting = self.collecting;
        let self_collected_ok = self.collected_ok;
        let ui_selected = self.selected;
        let ui_pending = self.pending;
        let ui_countdown_done = self.countdown_done;
        let probe = self.probe.lock().unwrap().clone();
        let remaining_secs = COUNTDOWN.saturating_sub(self.countdown_start.elapsed()).as_secs();
        let mut actions: Vec<Action> = Vec::new();

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("collector · 终端信息采集");
                ui.separator();
                ui.label("后台异步采集 · 60 秒倒计时 · 定期检查网络状态 · 1 号匿名用户只发流程");
            });
            ui.add_space(6.0);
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
                // 左右两栏：左=本机采集信息（后台异步、可重新采集），右=报送选择与网络状态。
                ui.columns(2, |cols| {
                    // ---- 左栏：本机采集信息 ----
                    cols[0].group(|ui| {
                        ui.horizontal(|ui| {
                            ui.heading("本机采集信息");
                            if ui.add_enabled(!self_collecting, egui::Button::new("重新采集")).clicked() {
                                actions.push(Action::Refresh);
                            }
                        });
                        ui.label("与A11服务共用采集规则；品牌型号需人工确认，不参与指纹认定。");
                        ui.separator();
                        if self_collecting {
                            ui.colored_label(egui::Color32::LIGHT_BLUE, "采集中…（窗口不阻塞，可先在右栏选择报送方式）");
                            return;
                        }
                        if !self_collected_ok {
                            ui.colored_label(egui::Color32::LIGHT_RED, "采集失败：MachineGuid 无效或未采到，请排查 WMI 或点「重新采集」");
                            return;
                        }
                        egui::Grid::new("local_dev_grid").striped(true).show(ui, |ui| {
                            ui.label("machine_guid"); ui.label(local.machine_guid.to_guid()); ui.end_row();
                            ui.label("system_uuid"); ui.label(local.system_uuid.to_guid()); ui.end_row();
                            ui.label("cpu"); ui.label(local.cpu.to_hex()); ui.end_row();
                            ui.label("cpu_model"); ui.label(&local.cpu_model); ui.end_row();
                            ui.label("macs"); ui.label(local.macs.iter().map(|m| m.to_text()).collect::<Vec<_>>().join(", ")); ui.end_row();
                            ui.label("disks"); ui.label(local.disks.iter().map(|d| format!("{}({})", d.serial, d.capacity)).collect::<Vec<_>>().join(", ")); ui.end_row();
                            ui.label("brand_model"); ui.label(&local.brand_model); ui.end_row();
                            ui.label("terminal_kind"); ui.label(format!("{} ({})", local.terminal_kind, a11::terminal::terminal_kind_text(local.terminal_kind))); ui.end_row();
                            ui.label("memory"); ui.label(&local.memory); ui.end_row();
                            ui.label("gpu"); ui.label(&local.gpu); ui.end_row();
                            ui.label("os_version"); ui.label(&local.os_version); ui.end_row();
                            ui.label("os_install_time"); ui.label(datetime_iso(local.os_install_time)); ui.end_row();
                            ui.label("monitors"); ui.label(local.monitors.join(", ")); ui.end_row();
                        });
                    });

                    // ---- 右栏：两个单选按钮 + 一个确认按钮 ----
                    cols[1].group(|ui| {
                        ui.heading("报送方式（单选 + 确认，与A11桌面同一A11服务接口）");
                        ui.label("启动即后台采集并开始 60 秒倒计时；先单选报送方式，再点「确认」才执行\
                                 （采集完成后落地）。未确认则 60 秒到按默认「采集并上传」自动执行一次，\
                                 之后单选与确认按钮恢复可用，可继续操作。定期只读检查网络状态全程常驻，\
                                 网络不通时关闭上传选项，请改选「采集并导出 JSON」人工报送。\
                                 选「采集并导出 JSON」并确认后弹保存文件选择框，由人定保存位置与文件名；\
                                 1 号是资产工具专用匿名用户（预填 1/1，只发流程）。");
                        ui.horizontal(|ui| {
                            ui.label("服务器：");
                            ui.add_sized([180.0, 20.0], egui::TextEdit::singleline(&mut up_server));
                        });
                        ui.horizontal(|ui| {
                            ui.label("工号：");
                            ui.add_sized([90.0, 20.0], egui::TextEdit::singleline(&mut up_login_id));
                            ui.label("密码：");
                            ui.add_sized([110.0, 20.0],
                                egui::TextEdit::singleline(&mut up_password).password(true));
                        });
                        if probe.online {
                            ui.colored_label(egui::Color32::LIGHT_GREEN,
                                format!("网络状态：正常（定期检查全程常驻，最近检查 {last_probe_text}）"));
                        } else if probe.ok_streak == 1 {
                            ui.colored_label(egui::Color32::LIGHT_BLUE,
                                format!("网络恢复中：正在补探确认，连续两次成功后开启上传（最近检查 {last_probe_text}）"));
                        } else {
                            ui.colored_label(egui::Color32::LIGHT_RED,
                                format!("网络不通：上传选项已关闭，请选「采集并导出 JSON」（最近检查 {last_probe_text}）"));
                        }
                        if !ui_countdown_done {
                            ui.label(format!("倒计时：剩余 {remaining_secs} 秒；未点确认则默认「采集并上传」"));
                        } else {
                            ui.weak("倒计时已结束（默认动作只自动执行一次；仍可单选 + 确认）");
                        }
                        if let Some(choice) = ui_pending {
                            ui.colored_label(egui::Color32::LIGHT_BLUE,
                                format!("已确认「{}」，等待采集完成后执行…", choice_name(choice)));
                        }
                        let collect_failed = !self_collecting && !self_collected_ok;
                        // 只有「已确认待执行 / 上传中 / 倒计时结算帧」临时关闭选择控件；
                        // 执行结束后恢复，绝不因 countdown_done 永久锁死。
                        let controls_locked = ui_pending.is_some() || self_uploading || just_settled.is_some();
                        ui.horizontal(|ui| {
                            let upload_enabled = !controls_locked && probe.online && !collect_failed;
                            let upload_text = if probe.online {
                                "采集并上传"
                            } else {
                                "采集并上传（网络不通）"
                            };
                            if ui.add_enabled(upload_enabled,
                                egui::RadioButton::new(ui_selected == Some(Choice::Upload), upload_text)).clicked() {
                                actions.push(Action::Choose(Choice::Upload));
                            }
                            let export_enabled = !controls_locked && !collect_failed;
                            if ui.add_enabled(export_enabled,
                                egui::RadioButton::new(ui_selected == Some(Choice::ExportJson), "采集并导出 JSON")).clicked() {
                                actions.push(Action::Choose(Choice::ExportJson));
                            }
                        });
                        ui.add_space(4.0);
                        let confirm_enabled = !controls_locked && !collect_failed
                            && ui_selected.is_some()
                            && (ui_selected != Some(Choice::Upload) || probe.online);
                        let confirm_label = match ui_selected {
                            Some(c) => format!("确认：{}", choice_name(c)),
                            None => "确认".to_string(),
                        };
                        if ui.add_enabled(confirm_enabled,
                            egui::Button::new(confirm_label).min_size(egui::vec2(200.0, 28.0))).clicked() {
                            actions.push(Action::Confirm);
                        }
                        if let Some(p) = &last_json {
                            ui.colored_label(egui::Color32::LIGHT_BLUE, format!("采集数据：{p}"));
                        }
                        if let Some(r) = &upload_done_display {
                            ui.colored_label(egui::Color32::LIGHT_GREEN, r.clone());
                            if ui.button("退出").clicked() {
                                actions.push(Action::Quit);
                            }
                        }
                    });
                });
            });
        });

        self.up_server = up_server;
        self.up_login_id = up_login_id;
        self.up_password = up_password;
        *self.server_addr.lock().unwrap() = self.up_server.clone();

        // 先收割后台采集 / 上传结果，再处理本轮动作（避免日志顺序错乱）。
        // 注意先 take 出来再进 if：MutexGuard 临时值在 if-let 里会延长存活期，与 &mut self 冲突。
        let collect_done = self.collect_result.lock().unwrap().take();
        if let Some(r) = collect_done {
            self.collecting = false;
            match r {
                Ok(d) if !d.machine_guid.is_zero() => {
                    self.log(format!("[采集] 已完成：machine_guid={}", d.machine_guid.to_guid()));
                    self.local = d;
                    self.collected_ok = true;
                }
                Ok(_) => {
                    self.collected_ok = false;
                    self.log("[采集] 失败：MachineGuid 未采集到，无法认定设备；请排查 WMI 或点「重新采集」");
                }
                Err(e) => {
                    self.collected_ok = false;
                    self.log(format!("[采集] 失败：{e:#}；请点「重新采集」"));
                }
            }
        }
        let upload_done = self.upload_result.lock().unwrap().take();
        if let Some(r) = upload_done {
            self.uploading = false;
            match r {
                Ok(msg) => {
                    self.log(format!("[发送] {msg}"));
                    self.upload_done_message = Some(msg);
                }
                Err(e) => self.log(format!("[发送] 失败：{e:#}（网络不通可点「采集并导出 JSON」人工报送）")),
            }
        }

        for action in actions {
            self.apply(ctx, action);
        }
        // 结算帧只关闭按钮，下一帧再执行意图（确保界面先呈现禁用态，再运行内容）。
        if just_settled.is_none() {
            let probe_now = self.probe.lock().unwrap().clone();
            self.run_intent(ctx, &probe_now);
        }
    }
}

fn run_gui() -> eframe::Result {
    const ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).expect("内置 a11 图标损坏");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 760.0])
            .with_title("collector · 终端信息采集")
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("collector", options, Box::new(|cc| {
        load_cjk_fonts(&cc.egui_ctx);
        Ok(Box::new(CollectorApp::new(cc.egui_ctx.clone())))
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
        // 双击 / 无参数：打开 egui 窗口，导出采集数据 JSON / 登录发送（发布版 GUI 子系统不弹 cmd）。
        "" => {
            if !acquire_single_instance() {
                return Ok(()); // 已有一个 collector 窗口，静默退出
            }
            if let Err(e) = run_gui() {
                eprintln!("[collector] 界面启动失败：{e:#}");
            }
        }
        "--json" => println!(
            "{}",
            serde_json::to_string_pretty(&a11_terminal::collect().export_data_json())?
        ),
        "--hello" => println!(
            "{}",
            serde_json::to_string_pretty(&a11_terminal::collect().client_msg())?
        ),
        "--out" => {
            let path = args.next().context("--out 缺少文件路径")?;
            export_data_json(&a11_terminal::collect(), &path)?;
            println!("[collector] 采集数据 JSON 已写入：{path}");
        }
        "--push" => {
            let server = args
                .next()
                .context(format!("--push 缺少A11服务地址（如 {}）", a11::DEFAULT_SERVER_URL))?;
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
                    eprintln!("[collector] 网络不可达时请改用：collector --out 采集数据.json（人工报送）");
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

    #[test]
    fn countdown_settles_only_once_and_never_rearms_upload() {
        assert_eq!(COUNTDOWN.as_secs(), 60);
        let before = COUNTDOWN - Duration::from_secs(1);
        let mut done = false;
        let mut selected = None;
        let mut pending = None;
        assert!(settle_countdown(&mut done, &mut selected, &mut pending, true, before).is_none(), "未到 60 秒不得结算");
        assert_eq!(pending, None);
        assert!(settle_countdown(&mut done, &mut selected, &mut pending, true, COUNTDOWN).is_some());
        assert_eq!(selected, Some(Choice::Upload));
        assert_eq!(pending, Some(Choice::Upload));
        // 模拟采集完成后 run_intent 消费意图；pending 清空后控件可恢复，但不得重新自动锁定
        assert_eq!(pending.take(), Some(Choice::Upload));
        for _ in 0..10 {
            assert!(settle_countdown(&mut done, &mut selected, &mut pending, true, COUNTDOWN).is_none());
        }
        assert_eq!(pending, None);

        // 网络不通：只提示一次，即便后续网络恢复也不自动补发
        let mut done = false;
        let mut selected = None;
        let mut pending = None;
        assert!(settle_countdown(&mut done, &mut selected, &mut pending, false, COUNTDOWN).is_some());
        assert_eq!(pending, None);
        assert!(settle_countdown(&mut done, &mut selected, &mut pending, true, COUNTDOWN).is_none());
        assert_eq!(pending, None);

        // 用户在倒计时期内已单选导出但未点确认：到期尊重已选，不覆盖为上传
        let mut done = false;
        let mut selected = Some(Choice::ExportJson);
        let mut pending = None;
        assert!(settle_countdown(&mut done, &mut selected, &mut pending, true, COUNTDOWN).is_some());
        assert_eq!(pending, Some(Choice::ExportJson));

        // 用户在倒计时期内已点确认：不覆盖已确认内容
        let mut done = false;
        let mut selected = Some(Choice::ExportJson);
        let mut pending = Some(Choice::ExportJson);
        assert!(settle_countdown(&mut done, &mut selected, &mut pending, true, COUNTDOWN).is_none());
        assert_eq!(pending, Some(Choice::ExportJson));
    }

    #[test]
    fn probe_state_fails_fast_and_requires_two_successes_to_reopen() {
        let mut s = ProbeState::default();
        assert!(s.online, "初始乐观在线，首次检查不通即关闭上传");
        s.apply(false, Some("连接失败".into()));
        assert!(!s.online);
        assert_eq!(s.ok_streak, 0);

        s.apply(true, None);
        assert!(!s.online, "离线后补探一次成功仍不开启上传");
        assert_eq!(s.ok_streak, 1);
        s.apply(true, None);
        assert!(s.online, "连续两次成功恢复上传按钮");
        assert!(s.last_error.is_none());

        s.apply(false, Some("超时".into()));
        assert!(!s.online);
        s.apply(true, None);
        s.apply(false, Some("抖动".into()));
        assert_eq!(s.ok_streak, 0, "补探期间失败须清零重来");
        assert!(!s.online);
    }

    #[test]
    fn data_json_name_is_not_fingerprint() {
        let dt = const_time::DefaultDateTime::from_ymd(2026, 11, 29)
            .h(18)
            .min(56)
            .s(19);
        let name = default_data_json_name(dt);
        assert_eq!(name, "采集数据-20261129-185619.json");
        assert!(!name.contains("指纹"));
    }

    #[test]
    fn exported_fields_match_flow_payload_shape() {
        // 导出内容走 a11-terminal 同真源：cpu 为 i64 位模式，不含人工资产字段与 __rid。
        let d = CollectedData::from_json(
            &serde_json::json!({
                "machine_guid": "11111111-2222-3333-4444-555555555555",
                "system_uuid": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                "cpu": "BFEBFBFF000306A9",
                "cpu_model": "i5-4590",
                "macs": ["AA-BB-CC-DD-EE-FF"],
                "disks": [{"serial": "WD-abc", "capacity": "500GB", "disk_type": 0}],
                "brand": "Dell OptiPlex 7020",
                "chassis": 3,
                "memory": "8GB",
                "gpu": "Intel HD 4600",
                "os": "Windows 10",
                "install_ms": 0,
                "monitors": ["DELL P2419H"]
            })
            .to_string(),
        );
        let v = d.export_data_json();
        assert_eq!(v["cpu"], a11::I64::from_hex("BFEBFBFF000306A9").to_wire());
        assert!(v.get("asset_no").is_none(), "采集口不填人工资产字段");
        assert!(v.get("__rid").is_none(), "采集 payload 不重复内嵌 __rid");
        assert_eq!(v["terminal_id"], 0);
        assert_eq!(v["macs"], serde_json::json!(["AA-BB-CC-DD-EE-FF"]));
        assert_eq!(
            v["disks"],
            serde_json::json!([{"serial": "WD-abc", "capacity": "500GB", "disk_type": 0}])
        );
        assert_eq!(v["monitors"], serde_json::json!(["DELL P2419H"]));
        assert_eq!(v.as_object().unwrap().len(), 14);
    }
}
