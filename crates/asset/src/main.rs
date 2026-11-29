//! asset：独立资产盘点工具（原 `pc_ledger` 的延续形态）。
//!
//! 采集核心已剥离到 `a11-terminal`，本工具只负责输出，不写身份库——
//! 建库补录仍由盘古负责，握手仍由 nvwa 负责，三方共用同一份采集代码。
//! 资产表沿用原版「设备信息登记表.xlsx」的列结构与颜色标记：
//! 主机一行，每个外接显示器再占一行；式样与原 `asset.rs` 对齐。
//!
//! 用法：
//!   asset                       打印本机资产指纹 JSON（默认）
//!   asset --hello               打印可直接 POST /api/cmd 的 `terminal_hello` 报文
//!   asset --out <文件>          把指纹 JSON 写到文件（UTF-8）
//!   asset --xlsx <文件>         生成「设备信息登记表.xlsx」

// release 作为 Windows GUI 程序发布，双击运行不弹 cmd 窗口（debug 保留控制台便于调试）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use a11_terminal::LocalTerminal;
use anyhow::{Context, Result};
use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Workbook, Worksheet};

/// (列名, 列宽) —— 与原版 pc_ledger/src/asset.rs 的 asset_columns() 一致。
const COLUMNS: [(&str, u16); 22] = [
    ("序号", 6),
    ("设备编号", 12),
    ("设备名称", 15),
    ("部门", 12),
    ("责任人", 12),
    ("品牌及型号", 25),
    ("CPU", 25),
    ("内存", 15),
    ("显卡", 30),
    ("硬盘容量", 20),
    ("硬盘序列号", 30),
    ("MAC地址", 30),
    ("操作系统及版本", 20),
    ("操作系统安装时间", 20),
    ("密级", 10),
    ("用途", 15),
    ("放置地点", 20),
    ("使用情况", 15),
    ("购机日期（启用日期）", 25),
    ("设备SN", 25),
    ("软件ID", 40),
    ("硬件ID", 40),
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
        (d.terminal_kind.clone(), Mark::Normal), // 设备名称
        blank(),                  // 部门
        blank(),                  // 责任人
        (d.brand_model.clone(), Mark::Warn), // 品牌及型号（可能读到 SKU，提示复核）
        marked(d.cpu.clone()),
        marked(d.memory.clone()),
        marked(d.gpu.clone()),
        marked(d.disk_capacity.clone()),
        marked(list(&d.disk_serial_set)),
        marked(list(&d.mac_set)),
        marked(d.os_version.clone()),
        marked(d.os_install_time.clone()),
        ("互联网".to_string(), Mark::Normal), // 密级
        ("办公".to_string(), Mark::Normal),   // 用途
        blank(),                  // 放置地点
        ("在用".to_string(), Mark::Normal),   // 使用情况
        blank(),                  // 购机日期
        marked(d.terminal_sn.clone()),
        marked(d.machine_guid.clone()), // 软件ID = MachineGuid
        marked(d.system_uuid.clone()),  // 硬件ID = System UUID
    ];
    assert_eq!(host.len(), COLUMNS.len());

    let mut rows = vec![std::mem::take(&mut host)];
    for name in d
        .monitors
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let mut row = vec![blank(), blank(), ("显示器".to_string(), Mark::Normal)];
        row.extend(std::iter::repeat_n(blank(), 2)); // 部门 / 责任人
        row.push((name.to_string(), Mark::Normal));  // 品牌及型号
        row.extend(std::iter::repeat_n(blank(), 8)); // CPU … 安装时间
        row.push(blank());                 // 密级
        row.push(("办公".to_string(), Mark::Normal));
        row.push(blank());                 // 放置地点
        row.push(("在用".to_string(), Mark::Normal));
        row.push(blank());                 // 购机日期
        row.push(blank());                 // 设备SN（显示器标识已并入品牌型号）
        row.push(blank());                 // 软件ID
        row.push(blank());                 // 硬件ID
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
           asset                    打印本机资产指纹 JSON（默认）\n\
           asset --hello            打印 terminal_hello 报文（POST /api/cmd 的请求体）\n\
           asset --out <文件>       把指纹 JSON 写到文件\n\
           asset --xlsx <文件>      生成「设备信息登记表.xlsx」\n\
           asset --help             显示本帮助"
    );
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    match mode.as_str() {
        "" => println!("{}", serde_json::to_string_pretty(&a11_terminal::collect())?),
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
