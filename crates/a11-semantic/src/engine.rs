//! 本地语义向量引擎：封装 fastembed + BGE-small-zh-v1.5，离线推理。
//!
//! 从大赛验证 spike（`E:/tmp/a11-ai-spike`）移植，已在 Rust 1.100 + fastembed 7.8.2
//! 实测通过：模型本地加载、中文语义相似度区分有效（近义 0.828 / 无关 0.380）。
//!
//! 线程安全说明：fastembed 的 `TextEmbedding` 非 Sync，`SemanticEngine` 不可跨线程共享。
//! 调用方若在 tokio handler 中用，请用 `spawn_blocking` 包装，或每个任务持一个实例。

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use fastembed::{
    InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};

/// 模型加载所需的配置文件（魔搭 Xenova/bge-small-zh-v1.5 目录结构）。
const MODEL_FILE: &str = "model.onnx";
const TOKENIZER_FILE: &str = "tokenizer.json";
const CONFIG_FILE: &str = "config.json";
const SPECIAL_TOKENS_FILE: &str = "special_tokens_map.json";
const TOKENIZER_CONFIG_FILE: &str = "tokenizer_config.json";

/// 模型目录配置。默认取程序目录下的 `model/`，也可显式指定（便于测试与绿色部署）。
#[derive(Debug, Clone)]
pub struct SemanticConfig {
    model_dir: PathBuf,
}

impl SemanticConfig {
    /// 显式指定模型目录。
    pub fn new(model_dir: impl Into<PathBuf>) -> Self {
        Self {
            model_dir: model_dir.into(),
        }
    }

    /// 默认取当前工作目录下的 `model/`（绿色部署时程序旁放 model 文件夹）。
    pub fn default_dir() -> Self {
        Self::new(PathBuf::from("model"))
    }

    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    /// 检查模型目录是否齐全，返回缺失的文件名列表（空表示齐全）。
    pub fn missing_files(&self) -> Vec<&'static str> {
        [MODEL_FILE, TOKENIZER_FILE, CONFIG_FILE, SPECIAL_TOKENS_FILE, TOKENIZER_CONFIG_FILE]
            .into_iter()
            .filter(|f| !self.model_dir.join(f).is_file())
            .collect()
    }
}

/// 本地语义向量引擎。持有一个已加载模型的 embedder，反复复用（模型加载较重，勿频繁创建）。
pub struct SemanticEngine {
    embedder: TextEmbedding,
    config: SemanticConfig,
}

impl SemanticEngine {
    /// 从本地目录加载模型。缺文件时给出明确错误（含缺失清单），不会静默走网络。
    pub fn open(config: SemanticConfig) -> Result<Self> {
        let missing = config.missing_files();
        if !missing.is_empty() {
            anyhow::bail!(
                "模型目录 {} 缺少文件：{}。请从魔搭 ModelScope 下载 Xenova/bge-small-zh-v1.5 的完整文件。",
                config.model_dir().display(),
                missing.join(", ")
            );
        }

        let dir = config.model_dir();
        let tokenizer_files = TokenizerFiles {
            tokenizer_file: fs::read(dir.join(TOKENIZER_FILE))
                .with_context(|| format!("读取 {}", dir.join(TOKENIZER_FILE).display()))?,
            config_file: fs::read(dir.join(CONFIG_FILE))?,
            special_tokens_map_file: fs::read(dir.join(SPECIAL_TOKENS_FILE))?,
            tokenizer_config_file: fs::read(dir.join(TOKENIZER_CONFIG_FILE))?,
        };
        let model = UserDefinedEmbeddingModel::new(
            fs::read(dir.join(MODEL_FILE))?,
            tokenizer_files,
        )
        // BGE 系列用 CLS pooling（已由 spike 源码确认）
        .with_pooling(Pooling::Cls);

        let embedder = TextEmbedding::try_new_from_user_defined(
            model,
            InitOptionsUserDefined::default(),
        )
        .context("初始化本地语义模型失败")?;

        Ok(Self { embedder, config })
    }

    pub fn config(&self) -> &SemanticConfig {
        &self.config
    }

    /// 批量生成向量。传 `&[&str]`，返回与输入等长的 f32 向量列表。
    pub fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.embedder
            .embed(texts.to_vec(), None)
            .map_err(|e| anyhow::anyhow!("语义推理失败：{}", e))
    }

    /// 计算两段文本的语义相似度（余弦，0~1，越高越相近）。
    pub fn similarity(&mut self, a: &str, b: &str) -> Result<f32> {
        let vectors = self.embed(&[a, b])?;
        Ok(cosine(&vectors[0], &vectors[1]))
    }

    /// 一段文本对一组候选的相似度，返回与 candidates 等长的分数。
    pub fn similarity_to_many(&mut self, text: &str, candidates: &[&str]) -> Result<Vec<f32>> {
        let mut texts = Vec::with_capacity(candidates.len() + 1);
        texts.push(text);
        texts.extend_from_slice(candidates);
        let vectors = self.embed(&texts)?;
        let base = &vectors[0];
        Ok(vectors[1..].iter().map(|v| cosine(base, v)).collect())
    }
}

/// 余弦相似度。纯函数，可独立测试，不依赖模型。
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_basic() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!((cosine(&[1.0, 0.0], &[0.0, 1.0])).abs() < 1e-6);
        assert_eq!(cosine(&[1.0, 0.0], &[0.0]), 0.0); // 维度不等
        assert_eq!(cosine(&[], &[]), 0.0);
    }

    #[test]
    fn config_missing_files() {
        let cfg = SemanticConfig::new("C:/definitely-not-exists-a11-semantic");
        let missing = cfg.missing_files();
        assert_eq!(missing.len(), 5, "缺目录时应列出全部 5 个文件");
    }

    /// 真实模型推理测试：需要 D:/Program Files/a11/model 部署好模型才跑。
    /// 用 --ignored 单独执行：cargo test -p a11-semantic -- --ignored
    #[test]
    #[ignore = "需要本地模型文件，普通测试不跑"]
    fn real_model_similarity() {
        let mut engine = SemanticEngine::open(SemanticConfig::new("D:/Program Files/a11/model"))
            .expect("模型应已部署");
        let s = engine.similarity("综管资产编码", "资产编码").unwrap();
        assert!(s > 0.7, "近义字段相似度应 >0.7，实测 {}", s);
        let s2 = engine.similarity("综管资产编码", "放置地点").unwrap();
        assert!(s2 < 0.5, "无关字段相似度应 <0.5，实测 {}", s2);
    }
}
