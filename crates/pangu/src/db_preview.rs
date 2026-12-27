//! 资源调度中心只读预览：表结构（字段信息）+ 表内容。
//!
//! 口径与管理口「资源调度中心阅读」一致：
//! - 覆盖资源调度中心 7 张表（users / departments / department_members /
//!   terminals / terminal_macs / terminal_disks / app_log 运行日志），
//!   app_log v3.7 归位资源调度中心；显示器 monitors 作为 IT 资产副本已废除；
//!   会话库不在预览范围；
//! - 结构信息展示真实列（含 password 列名，便于核对建库结果），
//!   但表内容**永不展示 password 哈希**；
//! - 领域 id 转线上字符串、身份证解压、UUID / ProcessorId / 时间列解码后展示，
//!   与管理页看到的内容一致。
//! - 全程只读打开，不写库、不写审计（本地建库工具，A11服务才写审计）。

use a11::rusqlite::types::Value;
use a11::rusqlite::{Connection, OpenFlags};
use eframe::egui;

/// 表内容预览最多渲染的行数，避免大库把 GUI 卡住。
const PREVIEW_ROWS: usize = 200;

/// 一张可读表的取数口径（与管理口 identity_table_spec 对齐）。
struct TableSpec {
    name: &'static str,
    label: &'static str,
    headers: &'static [&'static str],
    sql: &'static str,
}

const TABLE_SPECS: &[TableSpec] = &[
    TableSpec {
        name: "users",
        label: "用户（不含密码哈希；primary_dept 为主部门）",
        headers: &["工号", "姓名", "手机", "邮箱", "主部门号"],
        sql: "SELECT id, name, phone, COALESCE(email,''), primary_dept FROM users ORDER BY name LIMIT 200",
    },
    TableSpec {
        name: "departments",
        label: "部门（parent_id 主父；kind 0=组织/1=会话）",
        headers: &["部门号", "名称", "主父部门号", "类型"],
        sql: "SELECT id, name, parent_id, kind FROM departments ORDER BY name LIMIT 200",
    },
    TableSpec {
        name: "relations",
        label: "组织关系（仅非主关系：兼任/兼父）",
        headers: &["发起 id", "目标部门号", "关系类型"],
        sql: "SELECT from_id, to_id, rel_kind FROM v_relations ORDER BY to_id, from_id LIMIT 200",
    },
    TableSpec {
        name: "terminals",
        label: "终端台账（id 第一锚点 / 责任人为 id、部门走人员-部门关系表 / 资产核对 / MAC·硬盘·显示器已拆独立表）",
        headers: &[
            "id", "machine_guid", "system_uuid", "cpu", "cpu_model",
            "brand_model", "terminal_kind", "memory", "gpu", "os_version",
            "os_install_time", "no", "asset_no", "owner", "owner_suffix",
            "security_level", "usage", "location", "usage_state", "purchase_date",
            "state", "edit_mask", "last_hello", "audit",
        ],
        sql: "SELECT id, machine_guid, system_uuid, cpu, cpu_model, \
              brand_model, terminal_kind, memory, gpu, os_version, os_install_time, \
              no, asset_no, owner, owner_suffix, security_level, usage, location, \
              usage_state, purchase_date, state, edit_mask, last_hello, audit \
              FROM terminals ORDER BY id LIMIT 200",
    },
    TableSpec {
        name: "terminal_macs",
        label: "终端 MAC（多对 1；0=有线 1=无线；先有线后无线、按值升序配 id）",
        headers: &["id", "terminal_id", "mac", "net_type"],
        sql: "SELECT id, terminal_id, mac, net_type \
              FROM terminal_macs ORDER BY id LIMIT 200",
    },
    TableSpec {
        name: "terminal_disks",
        label: "终端硬盘（多对 1；0=机械 1=固态；按 id 排序）",
        headers: &["id", "terminal_id", "serial", "capacity", "disk_type"],
        sql: "SELECT id, terminal_id, serial, capacity, disk_type \
              FROM terminal_disks ORDER BY id LIMIT 200",
    },
    TableSpec {
        // v3.7 起 app_log 归位资源调度中心：id 低 48 位时间 + 高 14 位 kind 类型，无 ts 列。
        // 与管理口同一口径：一列「时间」由 id 还原，一列「类型」由高位 kind 现算。
        name: "app_log",
        label: "运行日志（建库审计 + 启动诊断 + 业务审计，按时间倒序）",
        headers: &["时间", "类型", "级别", "来源", "事件", "主体", "详情"],
        sql: "SELECT id, \
              CASE (id >> 48) & 0x3FFF \
                WHEN 0x0005 THEN '通用(旧)' \
                WHEN 0x0006 THEN '启动诊断' \
                WHEN 0x0007 THEN '业务审计' \
                ELSE '未知' END, \
              level, source, event, subject, detail \
              FROM app_log ORDER BY id DESC LIMIT 200",
    },
];

/// 字段信息（PRAGMA table_info 的一行）。
struct ColumnInfo {
    name: String,
    ty: String,
    notnull: bool,
    pk: i64,
    dflt: String,
}

/// 一张表的完整预览数据。
struct TablePreview {
    name: String,
    label: String,
    columns: Vec<ColumnInfo>,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    total_rows: i64,
}

/// 盘古 GUI 内嵌的资源调度中心预览状态。
pub struct DbPreview {
    tables: Vec<TablePreview>,
    selected: String,
    error: Option<String>,
    /// 当前展示的是哪个库文件（用于界面提示）。
    loaded_path: String,
}

impl Default for DbPreview {
    fn default() -> Self {
        Self {
            tables: Vec::new(),
            selected: String::new(),
            error: None,
            loaded_path: String::new(),
        }
    }
}

impl DbPreview {
    /// 从指定库重新读取结构与表内容（只读，失败只记错误不抛）。
    pub fn refresh(&mut self, path: &str) {
        self.tables.clear();
        self.loaded_path = path.to_string();
        if path.trim().is_empty() {
            self.error = Some("请先选择数据库保存位置".to_string());
            return;
        }
        if !std::path::Path::new(path).exists() {
            self.error = Some(format!("数据库不存在：{path}（先开天建库）"));
            return;
        }
        let conn = match Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(c) => c,
            Err(e) => {
                self.error = Some(format!("打开库失败：{e}"));
                return;
            }
        };
        let mut tables = Vec::new();
        for spec in TABLE_SPECS {
            match load_table(&conn, spec) {
                Ok(t) => tables.push(t),
                Err(e) => {
                    self.error = Some(format!("读取表 {} 失败：{e}", spec.name));
                    return;
                }
            }
        }
        if !tables.iter().any(|t| t.name == self.selected) {
            self.selected = tables
                .first()
                .map(|t| t.name.clone())
                .unwrap_or_default();
        }
        self.tables = tables;
        self.error = None;
    }

    /// 渲染预览面板（放在盘古中央面板）。`current_path` 是界面上的库路径输入框，
    /// 点「刷新」时按它重新读取，用户直接改文本框也能生效。
    pub fn ui(&mut self, ui: &mut egui::Ui, current_path: &str) {
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.strong("⑤ 库结构与表内容（只读预览）");
                if ui.button("刷新").clicked() {
                    self.refresh(current_path);
                }
                if !self.loaded_path.is_empty() && self.loaded_path != current_path {
                    ui.label(
                        egui::RichText::new(format!("（当前显示：{}）", self.loaded_path))
                            .weak()
                            .small(),
                    );
                }
            });

            if let Some(err) = &self.error {
                ui.colored_label(egui::Color32::YELLOW, err);
                return;
            }
            if self.tables.is_empty() {
                ui.label(egui::RichText::new("尚未载入：先开天建库，或选择已有库后点「刷新」").weak());
                return;
            }

            // 表选择：ComboBox 避免 5 个按钮挤占宽度。
            let choices: Vec<(String, String)> = self
                .tables
                .iter()
                .map(|t| (t.name.clone(), t.label.clone()))
                .collect();
            ui.horizontal(|ui| {
                ui.label("表：");
                egui::ComboBox::from_id_salt("db_preview_table")
                    .selected_text(
                        choices
                            .iter()
                            .find(|(n, _)| *n == self.selected)
                            .map(|(_, l)| l.as_str())
                            .unwrap_or(""),
                    )
                    .show_ui(ui, |ui| {
                        for (name, label) in &choices {
                            ui.selectable_value(&mut self.selected, name.clone(), label);
                        }
                    });
            });

            let Some(table) = self.tables.iter().find(|t| t.name == self.selected) else {
                return;
            };

            ui.add_space(6.0);
            ui.collapsing("字段信息（PRAGMA table_info）", |ui| {
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    egui::Grid::new(format!("db_cols_{}", table.name))
                        .striped(true)
                        .show(ui, |ui| {
                            ui.strong("列名");
                            ui.strong("类型");
                            ui.strong("非空");
                            ui.strong("主键");
                            ui.strong("默认值");
                            ui.end_row();
                            for c in &table.columns {
                                ui.label(&c.name);
                                ui.label(&c.ty);
                                ui.label(if c.notnull { "是" } else { "否" });
                                if c.pk > 0 {
                                    ui.label(c.pk.to_string());
                                } else {
                                    ui.label("");
                                }
                                ui.label(truncate(&c.dflt, 40));
                                ui.end_row();
                            }
                        });
                });
            });

            ui.add_space(6.0);
            ui.strong(format!(
                "{}（显示 {} / 共 {} 行）",
                table.label,
                table.rows.len(),
                table.total_rows
            ));
            egui::ScrollArea::both()
                .max_height(320.0)
                .auto_shrink(false)
                .show(ui, |ui| {
                    egui::Grid::new(format!("db_rows_{}", table.name))
                        .striped(true)
                        .show(ui, |ui| {
                            for h in &table.headers {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for row in &table.rows {
                                for cell in row {
                                    ui.label(cell);
                                }
                                ui.end_row();
                            }
                        });
                });
            if table.name == "users" {
                ui.label(
                    egui::RichText::new(
                        "说明：password 列（密码哈希）按管理口同一口径不展示内容。",
                    )
                    .weak()
                    .small(),
                );
            }
        });
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max).collect();
        format!("{head}…")
    }
}

fn load_table(conn: &Connection, spec: &TableSpec) -> anyhow::Result<TablePreview> {
    // 表名来自内部常量（非用户输入），无注入风险。
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", spec.name))?;
    let columns = stmt
        .query_map([], |r| {
            Ok(ColumnInfo {
                name: r.get(1)?,
                ty: r.get(2)?,
                notnull: r.get(3)?,
                pk: r.get(5)?,
                dflt: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);

    let total_rows: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM {}", spec.name),
        [],
        |r| r.get(0),
    )?;

    let ncols = spec.headers.len();
    let rows: Vec<Vec<String>> = {
        let mut stmt = conn.prepare(spec.sql)?;
        let mut mapped = stmt.query_map([], |row| {
            (0..ncols)
                .map(|i| Ok(cell_text(spec.name, i, row.get::<_, Value>(i)?)))
                .collect::<std::result::Result<Vec<_>, a11::rusqlite::Error>>()
        })?;
        let mut out = Vec::new();
        while let Some(row) = mapped.next() {
            out.push(row?);
            if out.len() >= PREVIEW_ROWS {
                break;
            }
        }
        out
    };

    Ok(TablePreview {
        name: spec.name.to_string(),
        label: spec.label.to_string(),
        columns,
        headers: spec.headers.iter().map(|s| s.to_string()).collect(),
        rows,
        total_rows,
    })
}

/// 按管理口同一口径解码单元格（password 列根本没进 SQL，不会到这里）。
fn cell_text(table: &str, col: usize, v: Value) -> String {
    match table {
        "users" if col == 0 || col == 4 => wire(v),
        "departments" if col == 0 || col == 2 => wire(v),
        "relations" if col == 0 || col == 1 => wire(v),
        "relations" => plain(v),
        "terminals" => match col {
            0 | 13 => wire(v),
            1 | 2 => guid(v),
            3 => cpu(v),
            6 => kind(v),
            10 | 19 | 22 => time_text(v),
            _ => plain(v),
        },
        "monitors" => match col {
            0 => id_time_text(v),
            3 | 4 => wire(v),
            8 => time_text(v),
            _ => plain(v),
        },
        "terminal_macs" => match col {
            0 => id_time_text(v),
            1 => wire(v),
            2 => mac(v),
            _ => plain(v),
        },
        "terminal_disks" => match col {
            0 => id_time_text(v),
            1 => wire(v),
            _ => plain(v),
        },
        "app_log" if col == 0 => id_time_text(v),
        _ => plain(v),
    }
}

fn plain(v: Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Integer(i) => i.to_string(),
        Value::Real(f) => f.to_string(),
        Value::Text(t) => t,
        Value::Blob(b) => format!("<blob {} 字节>", b.len()),
    }
}

fn wire(v: Value) -> String {
    match v {
        Value::Integer(i) => a11::util::to_wire(i),
        _ => plain(v),
    }
}

fn guid(v: Value) -> String {
    a11::util::guid_hex_from_value(&v)
}

fn cpu(v: Value) -> String {
    match v {
        Value::Integer(i) => a11::util::cpu_i64_to_hex(i),
        _ => plain(v),
    }
}

fn kind(v: Value) -> String {
    match v {
        Value::Integer(i) => a11::terminal::terminal_kind_text(i).to_string(),
        _ => plain(v),
    }
}

fn mac(v: Value) -> String {
    a11::util::mac_hex_from_value(&v)
}

fn time_text(v: Value) -> String {
    match v {
        Value::Integer(i) => a11::util::datetime_text(i),
        Value::Text(t) => a11::util::datetime_text(a11::util::datetime_i64_from_text(&t)),
        _ => String::new(),
    }
}

/// app_log.id 低 48 位是内部时间毫秒，按 datetime_of_id 还原（与管理口一致）。
fn id_time_text(v: Value) -> String {
    match v {
        Value::Integer(i) => a11::util::datetime_of_id(i),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::SystemTimeId;

    fn temp_db() -> (String, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "a11_pangu_preview_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a11_center.db");
        let path_s = path.to_string_lossy().to_string();
        let mut ids = SystemTimeId::new(1);
        drop(a11::db::create_db_at(&path_s, &mut ids).unwrap());
        (path_s, dir)
    }

    #[test]
    fn preview_reads_identity_tables_without_password_hash() {
        let (path, dir) = temp_db();
        let mut p = DbPreview::default();
        p.refresh(&path);
        assert!(p.error.is_none(), "预览读取失败：{:?}", p.error);
        assert_eq!(
            p.tables.len(),
            7,
            "资源调度中心应有 7 张表（含 app_log 和两张认定锚点表；monitors 已废除）"
        );
        let terminals = p.tables.iter().find(|t| t.name == "terminals").unwrap();
        assert!(terminals.headers.iter().any(|h| h == "state"));
        assert!(terminals.headers.iter().any(|h| h == "edit_mask"));
        assert!(!terminals.headers.iter().any(|h| h == "terminal_sn"));
        assert!(!terminals.headers.iter().any(|h| h == "mac_set"));
        assert!(!terminals.headers.iter().any(|h| h == "status"));
        assert!(!terminals.headers.iter().any(|h| h == "first_seen"));
        for name in ["terminal_macs", "terminal_disks"] {
            assert!(p.tables.iter().any(|t| t.name == name), "缺少认定锚点表 {name}");
        }
        assert!(!p.tables.iter().any(|t| t.name == "monitors"), "monitors 已随 IT 资产副本废除");
        let users = p.tables.iter().find(|t| t.name == "users").unwrap();
        // 结构信息展示真实列（含 password 列名，便于核对建库结果）。
        assert!(users.columns.iter().any(|c| c.name == "password"));
        // 表内容绝不展示 password 值（SQL 未选中该列）。
        assert!(!users.headers.iter().any(|h| h == "password"));
        assert_eq!(users.headers.len(), 5);
        assert!(p.tables.iter().any(|t| t.name == "relations"), "缺少组织关系表预览");
        assert!(users.rows.iter().any(|r| r[1] == "PANGU"), "应能看到创世种子");
        // app_log：盘古建库时会写第一条建库审计（时间由 id 还原，类型=业务审计）。
        let log = p.tables.iter().find(|t| t.name == "app_log").unwrap();
        assert!(!log.rows.is_empty(), "建库审计应写入 app_log");
        assert!(log.rows[0][1] == "业务审计", "建库审计 kind=LogAudit");
        assert!(log.rows[0][4] == "pangu_db_create", "事件应为建库");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cell_decoders_match_management_page() {
        assert_eq!(cell_text("users", 0, Value::Integer(0)), a11::util::to_wire(0));
        assert_eq!(cell_text("users", 1, Value::Text("张三".into())), "张三");
        assert_eq!(
            cell_text("users", 4, Value::Integer(0x0004i64 << 48)),
            a11::util::to_wire(0x0004i64 << 48)
        );
        assert_eq!(
            cell_text("relations", 0, Value::Integer(11)),
            a11::util::to_wire(11)
        );
        assert_eq!(cell_text("terminals", 6, Value::Integer(10)), "笔记本");
        assert_eq!(
            cell_text("terminals", 13, Value::Integer(0x0004i64 << 48)),
            a11::util::to_wire(0x0004i64 << 48)
        );
        assert_eq!(
            cell_text("terminals", 14, Value::Integer(850123456789)),
            a11::util::to_wire(850123456789)
        );
        assert_eq!(
            cell_text("terminal_macs", 2, Value::Integer(0xAABBCCDDEEFF)),
            "AA-BB-CC-DD-EE-FF"
        );
    }
}
