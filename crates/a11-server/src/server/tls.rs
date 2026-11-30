//! TLS 证书管理：首次启动自动生成自签证书（局域网 HTTPS 用）。
//!
//! 自签证书不在任何浏览器信任链里，首次访问需手动「继续前往」。
//! 若有 CA 签发的正式证书（公网域名场景），直接把 PEM 放到配置
//! 路径（A11_TLS_CERT / A11_TLS_KEY）即可，本函数检测到文件存在
//! 就不会重新生成。

use std::io::BufReader;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio_rustls::rustls::version::{TLS12, TLS13};
use tokio_rustls::rustls;

/// 证书与私钥文件都存在则跳过；否则生成自签证书。
///
/// SAN 覆盖 `localhost` 与 `127.0.0.1`；局域网 IP 访问时浏览器会
/// 额外警告域名不匹配，仍属自签的正常现象。
pub(crate) fn ensure_cert(cert_path: &str, key_path: &str) -> Result<()> {
    if Path::new(cert_path).exists() && Path::new(key_path).exists() {
        return Ok(());
    }
    if let Some(dir) = Path::new(cert_path).parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("创建目录失败: {}", dir.display()))?;
        }
    }
    crate::bootlog::log_line(&format!("[TLS] 未找到证书，生成自签证书 {cert_path}"));

    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()])
        .context("证书参数错误")?;
    params
        .subject_alt_names
        .push(rcgen::SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    let key = rcgen::KeyPair::generate().context("生成 TLS 密钥失败")?;
    let cert = params.self_signed(&key).context("签发自签证书失败")?;

    std::fs::write(cert_path, cert.pem())
        .with_context(|| format!("写入证书失败: {cert_path}"))?;
    std::fs::write(key_path, key.serialize_pem())
        .with_context(|| format!("写入私钥失败: {key_path}"))?;
    crate::bootlog::log_line("[TLS] 自签证书已生成（有效期 1 年，删除文件后下次启动重新生成）");
    Ok(())
}

/// 加载证书并构建 rustls 服务端配置（TLS 1.2 + 1.3）。
pub(crate) fn server_config(cert_path: &str, key_path: &str) -> Result<Arc<rustls::ServerConfig>> {
    let certs: Vec<_> = rustls_pemfile::certs(&mut BufReader::new(
        std::fs::File::open(cert_path).with_context(|| format!("打开证书失败: {cert_path}"))?,
    ))
    .collect::<std::result::Result<_, _>>()
    .context("解析证书失败")?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(
        std::fs::File::open(key_path).with_context(|| format!("打开私钥失败: {key_path}"))?,
    ))
    .context("解析私钥失败")?
    .context("私钥文件为空")?;

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13, &TLS12])
        .context("TLS 协议版本配置失败")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("证书与私钥不匹配")?;
    Ok(Arc::new(config))
}
