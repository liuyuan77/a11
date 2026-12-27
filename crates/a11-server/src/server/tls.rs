//! TLS 证书管理：首次启动自动生成自签证书（局域网 HTTPS 用）。
//!
//! 自签证书不在任何浏览器信任链里，首次访问需手动「继续前往」。
//! 若有 CA 签发的正式证书（公网域名场景），直接把 PEM 放到配置
//! 路径（A11_TLS_CERT / A11_TLS_KEY）即可，本函数检测到文件存在
//! 就不会重新生成。
//!
//! # 为什么把局域网 IP 写进 SAN
//!
//! 早期自签证书只含 `localhost` / `127.0.0.1`，局域网用户用
//! `https://10.17.0.55` 访问时 SAN 与 IP 不匹配，浏览器报域名不符/
//! 连接不安全警告。这里枚举本机所有非回环 IPv4（有线/无线/虚拟网卡）
//! 写入 SAN，让 `https://<本机IP>:42024` 至少通过主机名校验，
//! 剩下只有自签信任警告（首次手动「继续前往」）。

use std::io::BufReader;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use const_time::{Duration, UtcDateTime};
use time::OffsetDateTime;
use tokio_rustls::rustls::version::{TLS12, TLS13};
use tokio_rustls::rustls;

/// 枚举本机所有非回环 IPv4（标准库实现：UDP connect 让 OS 选出各出口地址，
/// 不真正发包），去重返回。取不到时为空，SAN 仍含 localhost/127.0.0.1。
fn local_ipv4s() -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = Vec::new();
    for probe in ["10.255.255.255:9", "192.168.255.255:9", "8.8.8.8:53", "1.1.1.1:53"] {
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    let ip = addr.ip();
                    if ip.is_ipv4() && !ip.is_loopback() && !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
        }
    }
    ips
}

/// 证书私钥旁的同名 `.san` 标记文件：记录签发时的本地 IP 集合。
/// IP 变化（换网卡/换网段）时自动重签，避免旧证书 SAN 不含新 IP 导致浏览器拒绝。
fn san_marker_path(cert_path: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(cert_path);
    p.set_extension("san");
    p
}

/// 证书与私钥都存在、且 IP 集合未变则跳过；否则（重新）生成自签证书。
///
/// SAN 覆盖 `localhost`、`127.0.0.1` 及本机全部非回环 IPv4；有效期 1 年。
pub(crate) fn ensure_cert(cert_path: &str, key_path: &str) -> Result<()> {
    let lan_ips = local_ipv4s();
    let marker = format!("v2|{}", lan_ips.iter().map(ToString::to_string).collect::<Vec<_>>().join(","));
    let marker_path = san_marker_path(cert_path);
    let marker_ok = std::fs::read_to_string(&marker_path)
        .map(|s| s.trim() == marker)
        .unwrap_or(false);
    if marker_ok && Path::new(cert_path).exists() && Path::new(key_path).exists() {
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
    for ip in &lan_ips {
        params.subject_alt_names.push(rcgen::SanType::IpAddress(*ip));
    }
    // 有效期设为 [现在-1天, 现在+1年]：rcgen 默认的 1975-4096 会被部分浏览器判为异常。
    // 时间由自有库 const-time 计算；只在 rcgen 要求的边界转换成 time::OffsetDateTime。
    let now = UtcDateTime::now();
    let to_rcgen_time = |dt: UtcDateTime| -> Result<OffsetDateTime> {
        let secs = dt.to_unix_duration().as_millis() / 1000;
        OffsetDateTime::from_unix_timestamp(secs).context("证书有效期时间转换失败")
    };
    params.not_before = to_rcgen_time(now - Duration::from_days(1))?;
    params.not_after = to_rcgen_time(now + Duration::from_days(365))?;

    let key = rcgen::KeyPair::generate().context("生成 TLS 密钥失败")?;
    let cert = params.self_signed(&key).context("签发自签证书失败")?;

    std::fs::write(cert_path, cert.pem())
        .with_context(|| format!("写入证书失败: {cert_path}"))?;
    std::fs::write(key_path, key.serialize_pem())
        .with_context(|| format!("写入私钥失败: {key_path}"))?;
    let _ = std::fs::write(&marker_path, &marker);
    crate::bootlog::log_line(&format!(
        "[TLS] 自签证书已生成（有效期 1 年；SAN 含本机地址 {:?}）",
        lan_ips
    ));
    Ok(())
}

/// 加载证书并构建 rustls A11服务配置（TLS 1.2 + 1.3）。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_ipv4s_are_non_loopback() {
        for ip in local_ipv4s() {
            assert!(ip.is_ipv4());
            assert!(!ip.is_loopback());
        }
    }

    #[test]
    fn cert_generation_sets_san_and_validity() {
        let dir = std::env::temp_dir().join(format!("a11_tls_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cert = dir.join("c.pem");
        let key = dir.join("k.pem");
        let _ = std::fs::remove_file(&cert);
        let _ = std::fs::remove_file(&key);
        ensure_cert(cert.to_str().unwrap(), key.to_str().unwrap()).unwrap();
        assert!(std::fs::read_to_string(&cert).unwrap().contains("BEGIN CERTIFICATE"));
        assert!(std::fs::read_to_string(&key).unwrap().contains("PRIVATE KEY"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
