//! 设备信息登记表.xlsx 写出：IT 资源插件 it_owner 专用，供A11桌面「IT 本地库 → 显示全部设备 →
//! 导出信息设备」调用的 21 列台账与配色（归属遵循「一资源一插件」，不放采集库 a11-terminal）。
//! collector 采集导出已改为 14 键 JSON（见 `CollectedData::asset_payload`），不再使用本模块。
//!
//! 21 列固定口径（与旧版设备信息登记表一致）；红=缺失/必填、黄=需复核、白=正常。
//! 设备 SN 不进资产表；末列 ProcessorId 供程序核对。

use anyhow::{Context, Result};
use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Workbook, Worksheet};

/// (列名, 列宽) —— 在原版基础上把 cpu 列改为可读型号短名，末列补 ProcessorId（i64 还原的 hex）。
pub const LEDGER_COLUMNS: [(&str, u16); 21] = [
    ("no", 6),
    ("asset_no", 12),
    ("device_name", 15),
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellMark {
    Missing,
    Warn,
    Normal,
}

pub fn marked(s: String) -> (String, CellMark) {
    if s.is_empty() || s == "未知" || s == "无" {
        (s, CellMark::Missing)
    } else {
        (s, CellMark::Normal)
    }
}

pub fn blank() -> (String, CellMark) {
    (String::new(), CellMark::Missing)
}

/// 逗号分隔列表规整（采集串规范化显示）。
pub fn list(s: &str) -> String {
    s.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// 双击导出时的默认文件名：设备信息登记表-本地时间戳.xlsx（本地时间，便于按日期找）。
pub fn default_ledger_xlsx_name() -> String {
    format!(
        "设备信息登记表-{}.xlsx",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    )
}

/// 「IT 本地库 → 全部设备」导出的默认文件名，与采集工具同格式但标明来源。
pub fn default_all_devices_xlsx_name() -> String {
    format!(
        "设备信息登记表-全部设备-{}.xlsx",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    )
}

fn write_cell(
    sheet: &mut Worksheet,
    row: u32,
    col: u16,
    cell: &(String, CellMark),
    missing: &Format,
    warn: &Format,
    normal: &Format,
) -> Result<()> {
    let fmt = match cell.1 {
        CellMark::Missing => missing,
        CellMark::Warn => warn,
        CellMark::Normal => normal,
    };
    sheet
        .write_with_format(row, col, &cell.0, fmt)
        .map_err(|e| anyhow::anyhow!("写入单元格失败：{e}"))?;
    Ok(())
}

/// 写出标准 21 列「设备信息登记表.xlsx」。每行必须正好 21 个单元格。
pub fn save_ledger_xlsx(rows: &[Vec<(String, CellMark)>], path: &str) -> Result<()> {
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

    for (col, (title, width)) in LEDGER_COLUMNS.iter().enumerate() {
        sheet.write_with_format(0, col as u16, *title, &header)?;
        sheet.set_column_width(col as u16, *width)?;
    }
    for (r, row) in rows.iter().enumerate() {
        anyhow::ensure!(
            row.len() == LEDGER_COLUMNS.len(),
            "登记表第 {} 行有 {} 列，应为 {}",
            r + 1,
            row.len(),
            LEDGER_COLUMNS.len()
        );
        for (c, cell) in row.iter().enumerate() {
            write_cell(sheet, (r + 1) as u32, c as u16, cell, &missing, &warn, &normal)?;
        }
    }
    book.save(path)
        .with_context(|| format!("保存资产表失败：{path}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_name_has_date_and_xlsx_ext() {
        let name = default_ledger_xlsx_name();
        assert!(name.starts_with("设备信息登记表-"), "{name}");
        assert!(name.ends_with(".xlsx"), "{name}");
        let all = default_all_devices_xlsx_name();
        assert!(all.contains("全部设备"), "{all}");
        assert!(all.ends_with(".xlsx"), "{all}");
    }

    #[test]
    fn save_ledger_xlsx_writes_exact_columns() {
        let dir = std::env::temp_dir().join(format!("a11_ledger_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.xlsx");
        let row = vec![blank(); LEDGER_COLUMNS.len()];
        save_ledger_xlsx(&[row], &path.to_string_lossy()).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 1000);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
