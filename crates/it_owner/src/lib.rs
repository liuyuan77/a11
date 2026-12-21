//! it_owner-core：信息设备台账智能对齐的核心链路（CLI 与 GUI 共用）。
//!
//! 把外部异构台账 Excel 经「字段语义对齐 + 品牌型号归一」转为标准表，
//! 全程复用 a11-semantic 的本地语义能力：不采集、不上传、不联网。
//!
//! 本库只做纯粹的对齐归一计算与导出，不含任何界面 / 命令行渲染；
//! CLI（main.rs）与 GUI（gui.rs）各自调用同一套函数，保证结果一致。
//!
//! 角色定位：这是 IT 资源拥有者（女娲桌面 IT 权限）使用的辅助插件——
//! AI 只做提示与建议，确认权始终在 IT 人员。

pub mod it_flow;
pub mod plugin;

pub use plugin::{serve_managed, InfodevPlugin};

use std::path::{Path, PathBuf};

use a11_semantic::{Aliases, FieldAligner, ModelNormalizer, SemanticConfig, SemanticEngine};
use anyhow::{Context, Result};
use calamine::{open_workbook, Reader, Xlsx};
use rust_xlsxwriter::Workbook;
use serde::Serialize;

/// 表头对齐报告条目。
#[derive(Debug, Clone, Serialize)]
pub struct AlignRow {
    pub raw: String,
    pub standard: Option<String>,
    pub confidence: f32,
    pub source: String,
    pub needs_review: bool,
}

/// 品牌型号归一的单条预览。
#[derive(Debug, Clone, Serialize)]
pub struct NormalizeRow {
    pub raw: String,
    pub short: String,
    /// 归一识别出的标准品牌（IT 确认后作为分组依据；未识别为 None）。
    pub brand: Option<String>,
    pub confidence: f32,
    pub needs_review: bool,
}

/// 品牌筛选分组：按 IT 确认后的标准品牌聚合，低置信项单列"待复核"组。
#[derive(Debug, Clone, Serialize)]
pub struct BrandGroup {
    /// 标准品牌名；待复核组的固定名为 REVIEW_GROUP。
    pub brand: String,
    /// 该组设备行数。
    pub count: usize,
    /// 是否待复核组（低置信，未获 IT 确认）。
    pub needs_review: bool,
}

/// 待复核组的固定品牌名（不参与标准品牌词典，仅作分组占位）。
pub const REVIEW_GROUP: &str = "待复核";

impl BrandGroup {
    /// 构造待复核组。
    pub fn review(count: usize) -> Self {
        Self { brand: REVIEW_GROUP.to_string(), count, needs_review: true }
    }
}

/// 完整对齐归一结果（CLI 打印 / GUI 展示共用）。
#[derive(Debug, Clone, Serialize)]
pub struct AlignResult {
    pub input: String,
    pub header_row: usize,
    pub headers: Vec<String>,
    pub alignments: Vec<AlignRow>,
    pub brand_model_column: Option<String>,
    pub brand_col: Option<usize>,
    pub normalized_rows: usize,
    pub low_confidence_rows: usize,
    /// 品牌型号归一的前若干行预览（供界面展示）。
    pub normalize_preview: Vec<NormalizeRow>,
    /// 全量归一明细（品牌筛选的数据源；每行含标准品牌与是否需复核）。
    pub normalize_rows: Vec<NormalizeRow>,
    /// 按标准品牌聚合的分组统计（高置信入标准品牌组，低置信入待复核组）。
    pub brand_groups: Vec<BrandGroup>,
    /// 数据总行数（表头之后）。
    pub data_rows: usize,
}

/// 对齐归一过程的配置。
#[derive(Debug, Clone)]
pub struct ProcessOptions {
    pub model_dir: PathBuf,
    pub header_row: Option<usize>,
    /// 界面预览保留多少行品牌归一结果。
    pub preview_limit: usize,
}

impl Default for ProcessOptions {
    fn default() -> Self {
        Self {
            model_dir: PathBuf::from("model"),
            header_row: None,
            preview_limit: 8,
        }
    }
}

/// 内置标准字段列表（无需模型）。
pub fn standard_fields() -> Vec<String> {
    Aliases::with_defaults()
        .standards()
        .into_iter()
        .map(|s| s.to_string())
        .collect()
}

/// 检查模型目录是否齐全，返回缺失文件列表（空表示齐全）。
pub fn missing_model_files(model_dir: &Path) -> Vec<&'static str> {
    SemanticConfig::new(model_dir).missing_files()
}

/// 读取工作簿首个 sheet 的全部单元格为字符串矩阵。
pub fn read_sheet(input: &Path) -> Result<Vec<Vec<String>>> {
    let mut book: Xlsx<_> =
        open_workbook(input).with_context(|| format!("打开 {}", input.display()))?;
    let sheet_name = book
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("工作簿无工作表"))?;
    let range = book
        .worksheet_range(&sheet_name)
        .with_context(|| format!("读取工作表 {}", sheet_name))?;
    Ok(range
        .rows()
        .map(|r| r.iter().map(cell_to_string).collect())
        .collect())
}

/// 探测表头行：找包含"序号/设备编号/品牌及型号"等关键字最多的一行（默认自动）。
pub fn detect_header_row(rows: &[Vec<String>], override_row: Option<usize>) -> Result<usize> {
    if let Some(n) = override_row {
        if n == 0 || n > rows.len() {
            anyhow::bail!("表头行 {} 超出范围（1..={}）", n, rows.len());
        }
        return Ok(n - 1);
    }
    let keys = ["序号", "设备编号", "品牌及型号", "cpu", "部门", "责任人", "型号"];
    let mut best = (0usize, 0usize);
    for (i, row) in rows.iter().take(10).enumerate() {
        let hits = row
            .iter()
            .filter(|c| keys.iter().any(|k| c.trim().to_lowercase().contains(k)))
            .count();
        if hits > best.1 {
            best = (i, hits);
        }
    }
    if best.1 < 2 {
        anyhow::bail!("未能自动识别表头行，请在界面指定表头行号");
    }
    Ok(best.0)
}

/// 核心链路：读表 → 探测表头 → 字段对齐 → 品牌型号归一，返回结构化结果（不写文件）。
///
/// 模型按需加载：调用方在「开始」时现建实例，避免常驻内存，也规避
/// `SemanticEngine` 非 Sync 不能跨线程共享的限制。
pub fn process(input: &Path, opts: &ProcessOptions) -> Result<AlignResult> {
    let missing = missing_model_files(&opts.model_dir);
    if !missing.is_empty() {
        anyhow::bail!(
            "模型目录 {} 缺文件：{}。请把模型目录指向含 model.onnx 等文件的目录。",
            opts.model_dir.display(),
            missing.join(", ")
        );
    }

    let rows = read_sheet(input)?;
    if rows.is_empty() {
        anyhow::bail!("台账为空");
    }

    let header_idx = detect_header_row(&rows, opts.header_row)?;
    let headers: Vec<String> = rows[header_idx].iter().map(|s| s.trim().to_string()).collect();

    let cfg = SemanticConfig::new(opts.model_dir.clone());
    let mut engine = SemanticEngine::open(cfg)?;
    let mut aligner = FieldAligner::with_engine(Aliases::with_defaults(), &mut engine);

    let mut alignments = Vec::new();
    let mut brand_col: Option<usize> = None;
    for h in &headers {
        if h.is_empty() {
            alignments.push(AlignRow {
                raw: String::new(),
                standard: None,
                confidence: 0.0,
                source: "unmatched".into(),
                needs_review: false,
            });
            continue;
        }
        let r = aligner.align(h);
        if r.standard.as_deref() == Some("品牌及型号") {
            brand_col = Some(alignments.len());
        }
        alignments.push(AlignRow {
            raw: h.clone(),
            standard: r.standard.clone(),
            confidence: r.confidence,
            source: format!("{:?}", r.source).to_lowercase(),
            needs_review: r.needs_review,
        });
    }

    let normalizer = ModelNormalizer::new();
    let mut normalized = 0usize;
    let mut low_conf = 0usize;
    let mut preview = Vec::new();
    let mut all_rows: Vec<NormalizeRow> = Vec::new();
    let mut data_rows = 0usize;
    if let Some(bc) = brand_col {
        for row in rows.iter().skip(header_idx + 1) {
            let raw = row.get(bc).map(|s| s.trim()).unwrap_or("");
            if raw.is_empty() {
                continue;
            }
            data_rows += 1;
            let m = normalizer.normalize(raw);
            if m.needs_review {
                low_conf += 1;
            }
            normalized += 1;
            let item = NormalizeRow {
                raw: raw.to_string(),
                short: m.short_form(),
                brand: m.brand.clone(),
                confidence: m.confidence,
                needs_review: m.needs_review,
            };
            if preview.len() < opts.preview_limit {
                preview.push(item.clone());
            }
            all_rows.push(item);
        }
    } else {
        data_rows = rows.len().saturating_sub(header_idx + 1);
    }

    let brand_groups = aggregate_brands(&all_rows);

    Ok(AlignResult {
        input: input.display().to_string(),
        header_row: header_idx + 1,
        headers,
        brand_model_column: brand_col.map(|c| alignments[c].raw.clone()),
        brand_col,
        alignments,
        normalized_rows: normalized,
        low_confidence_rows: low_conf,
        normalize_preview: preview,
        normalize_rows: all_rows,
        brand_groups,
        data_rows,
    })
}

/// 按标准品牌聚合归一明细：低置信（未获 IT 确认）项单列"待复核"组，
/// 其余按 `brand`（IT 确认后的标准品牌）分组。结果按台数降序，"待复核"排末尾。
pub fn aggregate_brands(rows: &[NormalizeRow]) -> Vec<BrandGroup> {
    use std::collections::BTreeMap;

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut review_count = 0usize;
    for r in rows {
        if r.needs_review {
            review_count += 1;
        } else {
            let brand = r.brand.clone().filter(|b| !b.is_empty()).unwrap_or_else(|| "未识别".into());
            *counts.entry(brand).or_insert(0) += 1;
        }
    }

    let mut groups: Vec<BrandGroup> = counts
        .into_iter()
        .map(|(brand, count)| BrandGroup { brand, count, needs_review: false })
        .collect();
    groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.brand.cmp(&b.brand)));
    if review_count > 0 {
        groups.push(BrandGroup::review(review_count));
    }
    groups
}

/// 导出标准表：表头用标准字段名（待确认项保留原文），品牌型号列替换为归一短格式。
pub fn export_standard(
    path: &Path,
    input: &Path,
    result: &AlignResult,
) -> Result<()> {
    let rows = read_sheet(input)?;
    if result.header_row == 0 || result.header_row > rows.len() {
        anyhow::bail!("表头行号无效");
    }
    let header_idx = result.header_row - 1;
    let normalizer = ModelNormalizer::new();

    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    ws.set_name("标准信息设备台账")
        .context("设置工作表名失败")?;

    for (c, a) in result.alignments.iter().enumerate() {
        let name = if !a.needs_review {
            a.standard.as_deref().unwrap_or(&a.raw)
        } else {
            &a.raw
        };
        ws.write(0, c as u16, name)?;
    }
    for (r, row) in rows.iter().skip(header_idx + 1).enumerate() {
        for (c, val) in row.iter().enumerate() {
            let mut v = val.clone();
            if Some(c) == result.brand_col && !v.trim().is_empty() {
                v = normalizer.normalize(v.trim()).short_form();
            }
            ws.write((r + 1) as u32, c as u16, v)?;
        }
    }
    wb.save(path)
        .with_context(|| format!("写标准表 {}", path.display()))?;
    Ok(())
}

/// 导出对齐报告（JSON）。
pub fn export_report(path: &Path, result: &AlignResult) -> Result<()> {
    let json = serde_json::to_string_pretty(result)?;
    std::fs::write(path, json).with_context(|| format!("写报告 {}", path.display()))?;
    Ok(())
}

fn cell_to_string<T: calamine::DataType>(c: &T) -> String {
    c.as_string().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(brand: &str, needs_review: bool) -> NormalizeRow {
        NormalizeRow {
            raw: brand.to_string(),
            short: brand.to_string(),
            brand: Some(brand.to_string()),
            confidence: if needs_review { 0.5 } else { 0.9 },
            needs_review,
        }
    }

    #[test]
    fn aggregate_brands_groups_by_confirmed_brand_and_puts_review_last() {
        let rows = vec![
            row("LENOVO", false),
            row("LENOVO", false),
            row("Dell", false),
            row("LENOVO", true),
            row("HP", true),
        ];
        let groups = aggregate_brands(&rows);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].brand, "LENOVO");
        assert_eq!(groups[0].count, 2);
        assert!(!groups[0].needs_review);
        assert_eq!(groups[1].brand, "Dell");
        assert_eq!(groups[2].brand, REVIEW_GROUP);
        assert_eq!(groups[2].count, 2);
        assert!(groups[2].needs_review);
    }

    #[test]
    fn aggregate_brands_treats_missing_brand_as_unrecognized_when_confirmed() {
        let mut r = row("", false);
        r.brand = None;
        let groups = aggregate_brands(&[r]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].brand, "未识别");
        assert_eq!(groups[0].count, 1);
    }
}
