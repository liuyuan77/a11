//! a11-semantic：本地语义理解底座（十一科技 AI 大赛成果核心）。
//!
//! 定位：一套**可复用的本地语义能力**，当前落地两个点在信息设备台账治理：
//! - 落点一 [`alias`]：列名层字段语义对齐（向量 + 业务词典融合）；
//! - 落点二 [`brand`]：值层品牌识别与型号主干归一（提取式规则 + 语义兜底）。
//! 远景：项目记忆体（历史日志向量检索、坑点预警）——同一底座复用，见大赛设计文档。
//!
//! 设计约束：
//! - **离线**：模型随部署包本地存放，运行时零网络；数据不出内网。
//! - **隔离**：本 crate 不进 a11-core，fastembed/ONNX 依赖只在这里，不污染 server/pangu/nvwa。
//! - **不侵入**：只提供纯函数 / 无副作用结构，调用方（collector）决定何时何地用。
//! - **可解释**：每个判定都带置信度与来源（词典命中 / 向量相似 / 规则），便于人工复核。
//!
//! 典型用法：
//! ```no_run
//! use a11_semantic::{SemanticEngine, SemanticConfig};
//! # fn f() -> anyhow::Result<()> {
//! // model_dir 含 model.onnx + tokenizer*.json 等 5 个文件（魔搭下载，见设计文档）
//! let mut engine = SemanticEngine::open(SemanticConfig::new("D:/Program Files/a11/model"))?;
//! let sim = engine.similarity("综管资产编码", "资产编码")?; // 实测约 0.828
//! # Ok(()) }
//! ```

pub mod engine;
pub mod alias;
pub mod brand;

pub use engine::{SemanticConfig, SemanticEngine, cosine};
pub use alias::{Aliases, FieldAlignment, FieldAligner, MatchSource};
pub use brand::{BrandAlias, DeviceModel, ModelNormalizer, StopWords};
