//! it_owner-gui：信息设备台账智能对齐工具 —— 独立 GUI 离线版。
//!
//! 双击运行：选台账 Excel →（可选）指定模型目录/表头行 → 点「开始对齐」
//! → 查看字段对齐与品牌归一结果 → 点「导出标准表 / 对齐报告」。
//!
//! 定位：IT 资源拥有者（女娲桌面 IT 权限）使用的辅助插件。
//! AI 只做提示与建议，确认权始终在 IT 人员——界面上所有低置信项都标 ⚠ 待确认。
//!
//! 模型按需加载：点「开始对齐」时在后台线程现建实例，不常驻内存，
//! 也规避 SemanticEngine 非 Sync 不能跨线程共享的限制。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

use eframe::egui;
use it_owner::{
    export_report, export_standard, it_flow::{self, FlowDraft}, missing_model_files, process,
    AlignResult, ProcessOptions, REVIEW_GROUP,
};

/// 默认模型目录（与生产部署一致，程序旁 model 文件夹）。
const DEFAULT_MODEL: &str = r"D:\Program Files\a11\model";

/// 明细表最多显示行数（筛选后仍截断，避免大台账拖慢界面）。
const DETAIL_LIMIT: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tab {
    Flow,
    Fields,
    Models,
}

struct GuiApp {
    input: Option<PathBuf>,
    model_dir: String,
    header_row: String,
    tab: Tab,
    status: String,
    busy: bool,
    result: Option<AlignResult>,
    rx: Option<Receiver<Result<AlignResult, String>>>,
    /// asset 流程草稿：有值时进入"IT 编辑并保存到本地 24 列库"模式。
    draft: Option<FlowDraft>,
    flow_status: String,
    /// 品牌筛选：None=全部品牌，Some(品牌名)=只看该组，"待复核"=低置信待确认组。
    brand_filter: Option<String>,
}

impl Default for GuiApp {
    fn default() -> Self {
        Self {
            input: None,
            model_dir: DEFAULT_MODEL.to_string(),
            header_row: String::new(),
            tab: Tab::Fields,
            status: "请选择台账 Excel，然后点击「开始对齐」".to_string(),
            busy: false,
            result: None,
            rx: None,
            draft: None,
            flow_status: String::new(),
            brand_filter: None,
        }
    }
}

impl GuiApp {
    /// 演示模式：启动时即带台账路径，自动开始对齐（窗口打开即见结果）。
    fn with_auto(input: PathBuf, model_dir: PathBuf) -> Self {
        let mut app = Self {
            input: Some(input),
            model_dir: model_dir.display().to_string(),
            ..Default::default()
        };
        app.start_process();
        app
    }

    /// 流程编辑模式：女娲把 asset 流程单写成 JSON 文件后拉起本窗口。
    fn with_flow(draft: FlowDraft, model_dir: PathBuf) -> Self {
        Self {
            draft: Some(draft),
            tab: Tab::Flow,
            model_dir: model_dir.display().to_string(),
            flow_status: "编辑字段后点「保存到本地 IT 库」；上传由女娲完成".to_string(),
            ..Default::default()
        }
    }

    fn save_flow(&mut self) {
        let Some(draft) = self.draft.clone() else { return };
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        self.flow_status = match it_flow::save(&draft, &dir) {
            Ok(msg) => msg,
            Err(e) => format!("保存失败：{e:#}"),
        };
    }

    fn start_process(&mut self) {
        if self.busy {
            return;
        }
        let input = match &self.input {
            Some(p) => p.clone(),
            None => {
                self.status = "请先选择台账 Excel 文件".to_string();
                return;
            }
        };
        let model_dir = PathBuf::from(&self.model_dir);
        let missing = missing_model_files(&model_dir);
        if !missing.is_empty() {
            self.status = format!(
                "模型目录缺文件：{}。请把模型目录指向含 model.onnx 的文件夹。",
                missing.join(", ")
            );
            return;
        }
        let header_row = self.header_row.trim().parse::<usize>().ok();
        if !self.header_row.trim().is_empty() && header_row.is_none() {
            self.status = "表头行须为整数（1 起），留空表示自动探测".to_string();
            return;
        }

        self.busy = true;
        self.status = "正在加载模型并对齐……（首次约 2-3 秒）".to_string();
        self.result = None;

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let opts = ProcessOptions {
                model_dir,
                header_row,
                preview_limit: 40,
            };
            let outcome = process(&input, &opts).map_err(|e| format!("{:#}", e));
            let _ = tx.send(outcome);
        });
    }

    fn poll_result(&mut self) {
        let done = match &self.rx {
            Some(rx) => rx.try_recv().ok(),
            None => None,
        };
        if let Some(outcome) = done {
            self.rx = None;
            self.busy = false;
            match outcome {
                Ok(r) => {
                    self.status = format!(
                        "对齐完成：{} 列字段、{} 行型号，{} 行待人工确认",
                        r.alignments.len(),
                        r.normalized_rows,
                        r.low_confidence_rows
                    );
                    self.brand_filter = None;
                    self.result = Some(r);
                }
                Err(e) => self.status = format!("对齐失败：{}", e),
            }
        }
    }

    fn do_export(&mut self, report: bool) {
        let result = match &self.result {
            Some(r) => r.clone(),
            None => {
                self.status = "请先完成对齐，再导出".to_string();
                return;
            }
        };
        let input = match &self.input {
            Some(p) => p.clone(),
            None => return,
        };
        let default_name = if report { "对齐报告.json" } else { "标准信息设备台账.xlsx" };
        let mut dialog = rfd::FileDialog::new().set_file_name(default_name);
        if report {
            dialog = dialog.add_filter("JSON", &["json"]);
        } else {
            dialog = dialog.add_filter("Excel", &["xlsx"]);
        }
        let path = match dialog.save_file() {
            Some(p) => p,
            None => return,
        };
        let outcome = if report {
            export_report(&path, &result)
        } else {
            export_standard(&path, &input, &result)
        };
        self.status = match outcome {
            Ok(()) => format!("已导出：{}", path.display()),
            Err(e) => format!("导出失败：{}", e),
        };
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_result();

        let mut pick_clicked = false;
        let mut start_clicked = false;
        let mut export_std = false;
        let mut export_rep = false;
        let mut save_flow_clicked = false;

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("信息设备台账智能对齐工具");
            ui.label(
                egui::RichText::new(
                    "IT 辅助插件 · AI 只提示不越权 · 所有待确认项均标 ⚠，确认权在 IT 人员",
                )
                .small()
                .weak(),
            );
            ui.separator();

            if self.draft.is_some() {
                ui.heading("asset 流程 · IT 编辑保存");
                ui.label(
                    egui::RichText::new(
                        "修改字段后保存到 IT 资源目录的 24 列 a11_it.db；Delta 只暂存，不立即上传。",
                    )
                    .small()
                    .weak(),
                );
                ui.separator();
                let labels = it_flow::field_labels();
                egui::Grid::new("it_flow_grid")
                    .striped(true)
                    .num_columns(2)
                    .show(ui, |ui| {
                        for (idx, (label, key)) in labels.iter().enumerate() {
                            ui.label(format!("{label}（{key}）"));
                            if let Some(v) = self.draft.as_mut().and_then(|d| d.values.get_mut(idx)) {
                                ui.add(egui::TextEdit::singleline(v).desired_width(360.0));
                            }
                            ui.end_row();
                        }
                    });
                save_flow_clicked = ui.button("保存到本地 IT 库").clicked();
                ui.colored_label(
                    if self.flow_status.contains("失败") {
                        egui::Color32::from_rgb(200, 60, 60)
                    } else {
                        egui::Color32::from_rgb(40, 130, 60)
                    },
                    &self.flow_status,
                );
                return;
            }

            // 文件选择
            ui.horizontal(|ui| {
                ui.label("台账 Excel：");
                let shown = self
                    .input
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "（未选择）".to_string());
                ui.label(truncate(&shown, 70));
                pick_clicked = ui.button("选择文件…").clicked();
            });

            // 模型目录
            ui.horizontal(|ui| {
                ui.label("模型目录：");
                ui.add(
                    egui::TextEdit::singleline(&mut self.model_dir)
                        .desired_width(420.0)
                        .hint_text(r"D:\Program Files\a11\model"),
                );
            });

            // 表头行
            ui.horizontal(|ui| {
                ui.label("表头行：");
                ui.add(
                    egui::TextEdit::singleline(&mut self.header_row)
                        .desired_width(60.0)
                        .hint_text("自动"),
                );
                ui.label("（1 起；留空自动探测）");
            });

            ui.horizontal(|ui| {
                start_clicked = ui
                    .button(if self.busy { "处理中…" } else { "开始对齐" })
                    .clicked();
                if self.busy {
                    ui.spinner();
                }
            });

            ui.separator();
            ui.colored_label(
                if self.status.contains("失败") || self.status.contains("缺文件") {
                    egui::Color32::from_rgb(200, 60, 60)
                } else {
                    egui::Color32::from_rgb(40, 130, 60)
                },
                &self.status,
            );

            if let Some(r) = &self.result {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::Fields, "字段对齐");
                    ui.selectable_value(&mut self.tab, Tab::Models, "品牌型号归一");
                });

                match self.tab {
                    Tab::Flow => {}
                    Tab::Fields => {
                        egui::Grid::new("fields_grid")
                            .striped(true)
                            .num_columns(5)
                            .show(ui, |ui| {
                                ui.strong("原始列名");
                                ui.strong("识别为标准字段");
                                ui.strong("置信度");
                                ui.strong("来源");
                                ui.strong("状态");
                                ui.end_row();
                                for a in &r.alignments {
                                    ui.label(&a.raw);
                                    ui.label(a.standard.as_deref().unwrap_or("—"));
                                    ui.label(format!("{:.3}", a.confidence));
                                    ui.label(&a.source);
                                    if a.needs_review {
                                        ui.colored_label(
                                            egui::Color32::from_rgb(200, 130, 0),
                                            "⚠ 待确认",
                                        );
                                    } else {
                                        ui.label("自动");
                                    }
                                    ui.end_row();
                                }
                            });
                    }
                    Tab::Models => {
                        if r.normalize_rows.is_empty() {
                            ui.label("（未识别到「品牌及型号」列）");
                        } else {
                            ui.strong(format!(
                                "品牌统计（IT 确认后标准品牌）：共 {} 组，{} 台；{} 台待复核",
                                r.brand_groups.len().saturating_sub(usize::from(
                                    r.low_confidence_rows > 0
                                )),
                                r.normalized_rows,
                                r.low_confidence_rows
                            ));

                            egui::Grid::new("brand_groups_grid")
                                .striped(true)
                                .num_columns(3)
                                .show(ui, |ui| {
                                    ui.strong("标准品牌");
                                    ui.strong("台数");
                                    ui.strong("状态");
                                    ui.end_row();
                                    for g in &r.brand_groups {
                                        let label = format!("{}  {}", g.brand, g.count);
                                        ui.selectable_value(
                                            &mut self.brand_filter,
                                            Some(g.brand.clone()),
                                            label,
                                        );
                                        ui.label(format!("{} 台", g.count));
                                        if g.needs_review {
                                            ui.colored_label(
                                                egui::Color32::from_rgb(200, 130, 0),
                                                "⚠ 待 IT 确认",
                                            );
                                        } else {
                                            ui.label("已确认");
                                        }
                                        ui.end_row();
                                    }
                                });

                            ui.horizontal(|ui| {
                                ui.label("筛选品牌：");
                                let selected = self.brand_filter.clone().unwrap_or_else(|| "全部".into());
                                egui::ComboBox::from_id_salt("brand_filter_combo")
                                    .selected_text(&selected)
                                    .show_ui(ui, |ui| {
                                        if ui.selectable_value(&mut self.brand_filter, None, "全部").clicked() {}
                                        for g in &r.brand_groups {
                                            if ui.selectable_value(
                                                &mut self.brand_filter,
                                                Some(g.brand.clone()),
                                                &g.brand,
                                            ).clicked() {}
                                        }
                                    });
                                if ui.button("清除筛选").clicked() {
                                    self.brand_filter = None;
                                }
                            });

                            let filtered: Vec<&it_owner::NormalizeRow> = r.normalize_rows
                                .iter()
                                .filter(|m| match &self.brand_filter {
                                    None => true,
                                    Some(b) if b == REVIEW_GROUP => m.needs_review,
                                    Some(b) => {
                                        !m.needs_review
                                            && m.brand.as_deref().unwrap_or("未识别") == b.as_str()
                                    }
                                })
                                .collect();

                            egui::Grid::new("models_grid")
                                .striped(true)
                                .num_columns(4)
                                .show(ui, |ui| {
                                    ui.strong("原始型号");
                                    ui.strong("归一短格式");
                                    ui.strong("置信度");
                                    ui.strong("状态");
                                    ui.end_row();
                                    for m in filtered.iter().take(DETAIL_LIMIT) {
                                        ui.label(truncate(&m.raw, 46));
                                        ui.label(&m.short);
                                        ui.label(format!("{:.2}", m.confidence));
                                        if m.needs_review {
                                            ui.colored_label(
                                                egui::Color32::from_rgb(200, 130, 0),
                                                "⚠ 待确认",
                                            );
                                        } else {
                                            ui.label("自动");
                                        }
                                        ui.end_row();
                                    }
                                });
                            ui.label(format!(
                                "当前筛选：{}，显示 {} / {} 行（共归一 {} 行）",
                                self.brand_filter.clone().unwrap_or_else(|| "全部".into()),
                                filtered.len().min(DETAIL_LIMIT),
                                filtered.len(),
                                r.normalized_rows
                            ));
                        }
                    }
                }

                ui.separator();
                ui.horizontal(|ui| {
                    export_std = ui.button("导出标准表…").clicked();
                    export_rep = ui.button("导出对齐报告…").clicked();
                });
            }
        });

        if pick_clicked {
            if let Some(p) = rfd::FileDialog::new()
                .add_filter("Excel", &["xlsx", "xls"])
                .pick_file()
            {
                self.input = Some(p);
                self.status = "已选择台账，点击「开始对齐」".to_string();
            }
        }
        if save_flow_clicked {
            self.save_flow();
        }
        if start_clicked {
            self.start_process();
        }
        if export_std {
            self.do_export(false);
        }
        if export_rep {
            self.do_export(true);
        }
    }
}

/// egui 内置字体不含汉字，加载系统中文字体（找到第一个存在的就用）。
fn load_cjk_fonts(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        r"C:\Windows\Fonts\deng.ttf",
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

fn run_gui_with(initial: GuiApp) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 760.0])
            .with_title("it_owner · 信息设备台账智能对齐（IT 辅助插件）"),
        ..Default::default()
    };
    eframe::run_native(
        "it_owner-gui",
        options,
        Box::new(move |cc| {
            load_cjk_fonts(&cc.egui_ctx);
            Ok(Box::new(initial))
        }),
    )
}

/// 按扩展名/内容分流：女娲下发的 IT 流程单是 JSON（含 delta），台账是 Excel。
/// managed（open_window）与独立模式（main --in）共用，避免流程草稿被当 Excel 用 zip 解析报 EOCD。
fn initial_from_input(auto_in: Option<PathBuf>, auto_model: PathBuf) -> GuiApp {
    let p = match auto_in {
        Some(p) => p,
        None => return GuiApp::default(),
    };
    let is_json = p.extension().and_then(|e| e.to_str()) == Some("json")
        || std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .map(|v| v.get("delta").is_some())
            .unwrap_or(false);
    if is_json {
        match std::fs::read_to_string(&p)
            .map_err(|e| e.to_string())
            .and_then(|s| FlowDraft::from_json(&s).map_err(|e| format!("{e:#}")))
        {
            Ok(draft) => GuiApp::with_flow(draft, auto_model),
            Err(e) => {
                let mut app = GuiApp::default();
                app.flow_status = format!("流程单读取失败：{e}");
                app
            }
        }
    } else {
        GuiApp::with_auto(p, auto_model)
    }
}

/// 打开 GUI（阻塞至窗口关闭）。--managed 模式的入口。
fn open_window(input: Option<String>, model_dir: Option<String>) -> Result<(), String> {
    let auto_in = input.map(PathBuf::from);
    let auto_model = model_dir.map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_MODEL));
    let initial = initial_from_input(auto_in, auto_model);
    run_gui_with(initial).map_err(|e| format!("GUI 启动失败：{e}"))
}

fn main() -> eframe::Result {
    // 受管模式：it_owner-gui --managed —— 被女娲拉起，走 stdio 协议循环。
    // 注意：协议循环返回 io::Result，与 GUI 的 eframe::Result 不同，此处就地处理退出。
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.iter().any(|a| a == "--managed") {
        match it_owner::serve_managed(open_window) {
            Ok(()) => return Ok(()),
            Err(e) => {
                eprintln!("[it_owner managed] 协议循环异常：{e}");
                return Ok(());
            }
        }
    }

    // 独立模式：it_owner-gui [--in <台账.xlsx>] [--model <目录>] 双击即用
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut auto_in: Option<PathBuf> = None;
    let mut auto_model: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--in" if i + 1 < args.len() => {
                auto_in = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--model" if i + 1 < args.len() => {
                auto_model = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    // 与 managed 模式共用分流：IT 流程草稿 json 走流程编辑视图，Excel 台账才走对齐视图。
    let initial = initial_from_input(auto_in, auto_model.unwrap_or_else(|| PathBuf::from(DEFAULT_MODEL)));
    run_gui_with(initial)
}

fn truncate(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        s.to_string()
    } else {
        format!("{}…", chars[..max].iter().collect::<String>())
    }
}
