//! asset：独立资产盘点工具（原 `pc_ledger` 的延续形态）。
//!
//! 采集核心已剥离到 `a11-terminal`，本工具只负责输出，不写身份库——
//! 建库补录仍由盘古负责，握手仍由 nvwa 负责，三方共用同一份采集代码。
//! 资产表沿用原版「设备信息登记表.xlsx」的列结构与颜色标记：
//! 主机一行，每个外接显示器再占一行；式样与原 `asset.rs` 对齐。
//!
//! 用法：
//!   双击 / asset                 采集本机，在 exe 同目录生成「设备信息登记表-时间戳.xlsx」
//!                                并弹窗告知路径、可直接打开（发布版双击走这条）
//!   asset --json                 打印本机资产指纹 JSON（命令行）
//!   asset --hello               打印可直接 POST /api/cmd 的 `terminal_hello` 报文
//!   asset --out <文件>          把指纹 JSON 写到文件（UTF-8）
//!   asset --xlsx <文件>         生成「设备信息登记表.xlsx」到指定路径

// release 作为 Windows GUI 程序发布，双击运行不弹 cmd 窗口（debug 保留控制台便于调试）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use a11::util::{datetime_i64_from_text, datetime_text};
use a11_terminal::LocalTerminal;
use anyhow::{Context, Result};
use rfd::MessageDialog;
use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Workbook, Worksheet};

/// (列名, 列宽) —— 在原版基础上把 cpu 列改为可读型号短名，末列补 ProcessorId（i64 还原的 hex）。
/// 设备 SN 不是固定资产项，不进资产表；仅作为终端辅助指纹留在身份库。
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
    println!("[asset] 设备信息登记表已写入：{path}");
    Ok(())
}

fn usage() {
    println!(
        "asset —— 本机资产盘点（原 pc_ledger）\n\
         用法：\n\
           双击 / asset             采集本机，在 exe 同目录生成「设备信息登记表-时间戳.xlsx」并弹窗\n\
           asset --json             打印本机资产指纹 JSON\n\
           asset --hello            打印 terminal_hello 报文（POST /api/cmd 的请求体）\n\
           asset --out <文件>       把指纹 JSON 写到文件\n\
           asset --xlsx <文件>      生成「设备信息登记表.xlsx」到指定路径\n\
           asset --help             显示本帮助"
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

/// 双击（无控制台）时的完整流程：采集 → 写 xlsx → 用默认程序打开 → 弹窗告知路径。
/// 所有用户可见信息都走弹窗，因为 GUI 子系统下 stdout/stderr 都不可见。
fn double_click_export() -> Result<()> {
    let path = exe_dir().join(default_xlsx_name(chrono::Local::now()));
    let data = a11_terminal::collect();
    save_xlsx(&data, &path.to_string_lossy())?;

    // explorer 会用系统默认程序打开 xlsx（Excel / WPS），让用户立刻看到表格。
    let opened = std::process::Command::new("explorer")
        .arg(&path)
        .spawn()
        .is_ok();

    MessageDialog::new()
        .set_title("固定资产盘点完成")
        .set_description(format!(
            "设备信息登记表已生成：\n{}\n\n{}",
            path.display(),
            if opened {
                "已用默认程序打开，请稍候查看表格。"
            } else {
                "自动打开失败，请到以上路径手动打开。"
            }
        ))
        .show();
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    match mode.as_str() {
        // 双击 / 无参数：发布版是 GUI 子系统，直接产出表格并弹窗，不再往无人的 stdout 打印。
        "" => {
            if let Err(e) = double_click_export() {
                let _ = MessageDialog::new()
                    .set_title("固定资产盘点失败")
                    .set_description(format!("{e:#}"))
                    .set_level(rfd::MessageLevel::Error)
                    .show();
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
            println!("[asset] 指纹 JSON 已写入：{path}");
        }
        "--xlsx" => {
            let path = args.next().context("--xlsx 缺少文件路径")?;
            save_xlsx(&a11_terminal::collect(), &path)?;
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
        // 设备 SN 是终端辅助指纹，不是固定资产项，不进资产表。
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
