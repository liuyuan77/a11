//! it_owner：信息设备台账智能对齐工具（大赛演示子程序，CLI 入口）。
//!
//! 把外部异构台账 Excel 经「字段语义对齐 + 品牌型号归一」导出为标准表，
//! 全程复用 a11-semantic 的本地语义能力，不采集、不上传、不联网。
//! 核心链路在 lib.rs，GUI（gui.rs）与 CLI 共用同一套函数。
//!
//! 用法（大赛演示）：
//!   it_owner --list-fields
//!       打印内置标准字段与别名（无需模型）
//!   it_owner --model <目录> --in <台账.xlsx> --dry-run
//!       探测表头 → 字段对齐 → 品牌归一，打印结果不写文件（演示首选）
//!   it_owner --model <目录> --in <台账.xlsx> --out <标准表.xlsx> [--report <报告.json>]
//!       完整链路：对齐归一后导出标准表 + 对齐报告

use std::path::PathBuf;

use anyhow::{Context, Result};
use it_owner::{export_report, export_standard, missing_model_files, process, standard_fields, ProcessOptions};

#[derive(Debug, Default)]
struct Args {
    model: Option<PathBuf>,
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    report: Option<PathBuf>,
    header_row: Option<usize>,
    dry_run: bool,
    list_fields: bool,
    /// 受管模式：被A11桌面拉起，走 stdio 换行 JSON 协议循环（版本协商 / 两阶段同步）。
    managed: bool,
}

fn parse_args() -> Result<Args> {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1).peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--model" => a.model = Some(PathBuf::from(next(&mut it, "--model")?)),
            "--in" => a.input = Some(PathBuf::from(next(&mut it, "--in")?)),
            "--out" => a.output = Some(PathBuf::from(next(&mut it, "--out")?)),
            "--report" => a.report = Some(PathBuf::from(next(&mut it, "--report")?)),
            "--header-row" => {
                let v = next(&mut it, "--header-row")?;
                a.header_row = Some(v.parse().context("--header-row 须为整数")?);
            }
            "--dry-run" => a.dry_run = true,
            "--list-fields" => a.list_fields = true,
            "--managed" => a.managed = true,
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => anyhow::bail!("未知参数：{}（用 --help 查看用法）", other),
        }
    }
    Ok(a)
}

fn next(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    it.next().ok_or_else(|| anyhow::anyhow!("{} 缺少取值", flag))
}

fn print_help() {
    println!(
        "it_owner — 信息设备台账智能对齐工具\n\n\
         用法：\n\
           it_owner --list-fields\n\
           it_owner --model <目录> --in <台账.xlsx> --dry-run\n\
           it_owner --model <目录> --in <台账.xlsx> --out <标准表.xlsx> [--report <报告.json>]\n\n\
         选项：\n\
           --model <目录>      模型目录（含 model.onnx 等 5 文件），默认 ./model\n\
           --in <台账.xlsx>    外部异构台账 Excel\n\
           --out <标准表.xlsx> 对齐归一后导出的标准表\n\
           --report <json>     字段对齐报告（含置信度与来源）\n\
           --header-row <N>    表头所在行（1 起），默认自动探测\n\
           --dry-run           只打印结果，不写文件\n\
           --list-fields       打印内置标准字段词典（无需模型）\n\
           --managed           受管模式：被A11桌面拉起，走 stdio 协议循环\n\n\
         注：独立 GUI 已弃用，A11桌面内 IT 编辑走网页表单（it_draft_load / it_draft_save）"
    );
}

fn main() -> Result<()> {
    let args = parse_args()?;

    // 受管模式：被A11桌面宿主拉起，走 stdio 换行 JSON 协议循环。
    // 独立 GUI 已弃用，收到 OpenWindow 时只记审计、不往 stdout 写任何内容
    // （stdout 是协议通道）；ExportLedger 在本进程内读 IT 库并写 21 列 xlsx。
    if args.managed {
        let hooks = it_owner::plugin::ManagedHooks::new(
            |_input, _model_dir| Ok(()),
            |it_dir, output| {
                let devices = a11::it_flow::list_local_devices(&std::path::PathBuf::from(&it_dir))
                    .map_err(|e| format!("读取 IT 本地库失败：{e:#}"))?;
                it_owner::ledger_export::export_devices_ledger(&devices, &output)?;
                Ok(devices.len())
            },
        );
        return it_owner::serve_managed(hooks)
            .map_err(|e| anyhow::anyhow!("受管协议循环异常：{e}"));
    }

    if args.list_fields {
        let fields = standard_fields();
        println!("内置标准字段（{} 组）：", fields.len());
        for std in fields {
            println!("  - {}", std);
        }
        return Ok(());
    }

    let input = args.input.as_ref().ok_or_else(|| {
        anyhow::anyhow!("缺少 --in <台账.xlsx>（--list-fields 除外）；用 --help 查看用法")
    })?;

    let model_dir = args
        .model
        .clone()
        .unwrap_or_else(|| PathBuf::from("model"));
    let missing = missing_model_files(&model_dir);
    if !missing.is_empty() {
        anyhow::bail!(
            "模型目录 {} 缺文件：{}。用 --model 指定正确目录，或从魔搭下载模型。",
            model_dir.display(),
            missing.join(", ")
        );
    }

    let opts = ProcessOptions {
        model_dir: model_dir.clone(),
        header_row: args.header_row,
        preview_limit: 8,
    };
    let result = process(input, &opts)?;

    println!("表头行：第 {} 行，共 {} 列", result.header_row, result.headers.len());
    println!("\n=== 字段语义对齐 ===");
    for (i, a) in result.alignments.iter().enumerate() {
        let flag = if a.needs_review { " ⚠待确认" } else { "" };
        println!(
            "  [{:>2}] {:<14} → {:<12} {:.3} {}{}",
            i, a.raw, a.standard.as_deref().unwrap_or("—"), a.confidence, a.source, flag
        );
    }

    println!("\n=== 品牌型号归一 ===");
    if result.brand_col.is_some() {
        for m in &result.normalize_preview {
            println!(
                "  {:<44} → {:<28} [{:.2}]{}",
                truncate(&m.raw, 44), truncate(&m.short, 28), m.confidence,
                if m.needs_review { " ⚠" } else { "" }
            );
        }
        println!("  …… 共归一 {} 行，低置信 {} 行", result.normalized_rows, result.low_confidence_rows);

        println!("\n=== 品牌筛选统计（IT 确认后标准品牌） ===");
        for g in &result.brand_groups {
            let flag = if g.needs_review { "  ⚠ 待 IT 确认" } else { "" };
            println!("  {:<16} {:>4} 台{}", g.brand, g.count, flag);
        }
    } else {
        println!("（未识别到「品牌及型号」列，跳过型号归一）");
    }

    if args.dry_run {
        println!("\n[dry-run] 未写文件。演示时可去掉 --dry-run 加 --out 导出标准表。");
        return Ok(());
    }

    let out = args.output.ok_or_else(|| anyhow::anyhow!("非 dry-run 需 --out <标准表.xlsx>"))?;
    export_standard(&out, input, &result)?;
    println!("\n已导出标准表：{}", out.display());

    if let Some(report_path) = &args.report {
        export_report(report_path, &result)?;
        println!("已导出对齐报告：{}", report_path.display());
    }

    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        s.to_string()
    } else {
        format!("{}…", chars[..max].iter().collect::<String>())
    }
}
