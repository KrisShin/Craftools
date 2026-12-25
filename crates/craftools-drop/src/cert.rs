//! 本机身份（自签 ECDSA P-256 证书 + 指纹）与 rustls 配置。
//!
//! LocalSend 设备身份不是账号，而是“自签证书 DER 的 SHA-256 十六进制指纹”+“证书本身”：
//! 证书/私钥保存在 `data_dir/cert.der`、`data_dir/key.der`，重启后指纹不变，附近设备才能记住身份。
//! 客户端默认不信任系统 CA，而是由调用方传入预期指纹做 pin；只有首次扫描发现（还不知道指纹）
//! 时允许接受任意自签证书，并在握手回调里记录实际证书指纹，用于后续展示与发送时校验。
//!
//! 选择 ECDSA P-256 而非 RSA：密钥握手与传输开销更低，`rcgen` 在 `ring` 特性下可直接生成；
//! 证书 SAN 固定为 `localsend`，真正身份校验完全依赖指纹而不是主机名（对端都是 IP 直连）。

use anyhow::{anyhow, Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, ServerConfig, SignatureScheme};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::util::{decode_hex_32, ensure_dir, hex_encode, sha256_hex};

const CERT_FILE: &str = "cert.der";
const KEY_FILE: &str = "key.der";

#[derive(Clone, Debug)]
pub(crate) struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
}

/// 生成或加载本机证书；任一文件缺失时重新生成一对并覆盖，避免半套身份导致启动失败。
pub(crate) fn load_or_create_identity(data_dir: &Path) -> Result<Identity> {
    ensure_dir(data_dir)?;
    let cert_path = data_dir.join(CERT_FILE);
    let key_path = data_dir.join(KEY_FILE);
    let (cert_der, key_der) = if cert_path.is_file() && key_path.is_file() {
        let cert = fs::read(&cert_path)
            .with_context(|| format!("读取证书失败: {}", cert_path.display()))?;
        let key = fs::read(&key_path)
            .with_context(|| format!("读取私钥失败: {}", key_path.display()))?;
        if cert.is_empty() || key.is_empty() {
            generate_and_store(&cert_path, &key_path)?
        } else {
            (cert, key)
        }
    } else {
        generate_and_store(&cert_path, &key_path)?
    };
    let fingerprint = sha256_hex(&cert_der);
    Ok(Identity {
        cert_der,
        key_der,
        fingerprint,
    })
}

fn generate_and_store(cert_path: &Path, key_path: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
    let certified = rcgen::generate_simple_self_signed(vec!["localsend".to_string()])
        .map_err(|e| anyhow!("生成本机证书失败: {e}"))?;
    let cert_der = certified.cert.der().to_vec();
    let key_der = certified.key_pair.serialize_der();
    fs::write(cert_path, &cert_der)
        .with_context(|| format!("写入证书失败: {}", cert_path.display()))?;
    fs::write(key_path, &key_der)
        .with_context(|| format!("写入私钥失败: {}", key_path.display()))?;
    Ok((cert_der, key_der))
}

// rustls 0.23.48 起把 ring 内置 provider 标为 deprecated（缺少后量子算法）；
// 这里沿用工作区锁文件已有的 ring 后端，避免为互传引入 aws-lc-rs 编译链。
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub(crate) fn server_config(identity: &Identity) -> Result<Arc<ServerConfig>> {
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    let config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .context("初始化 TLS 协议版本失败")?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .context("加载本机证书/私钥失败")?;
    Ok(Arc::new(config))
}

pub(crate) struct ClientTls {
    pub config: Arc<ClientConfig>,
    /// 握手时记录服务端证书的实际 SHA-256 指纹（十六进制小写），用于首次发现后固定身份。
    pub captured_fingerprint: Arc<Mutex<Option<String>>>,
}

/// `expected_fingerprint` 为 `None` 时仅用于首次发现/回退扫描：接受自签证书但记录真实指纹；
/// 已知指纹时严格比对，证书不匹配立即中止握手，防中间人替换。
pub(crate) fn client_tls(expected_fingerprint: Option<&str>) -> Result<ClientTls> {
    let expected = match expected_fingerprint {
        Some(fp) => Some(decode_hex_32(fp.trim()).ok_or_else(|| anyhow!("证书指纹格式非法"))?),
        None => None,
    };
    let captured = Arc::new(Mutex::new(None));
    let verifier = Arc::new(FingerprintVerifier {
        expected,
        captured: captured.clone(),
        provider: provider(),
    });
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .context("初始化 TLS 协议版本失败")?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(ClientTls {
        config: Arc::new(config),
        captured_fingerprint: captured,
    })
}

struct FingerprintVerifier {
    expected: Option<[u8; 32]>,
    captured: Arc<Mutex<Option<String>>>,
    provider: Arc<CryptoProvider>,
}

impl fmt::Debug for FingerprintVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FingerprintVerifier")
            .field("pinned", &self.expected.is_some())
            .finish()
    }
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let digest = Sha256::digest(end_entity.as_ref());
        if let Ok(mut slot) = self.captured.lock() {
            *slot = Some(hex_encode(&digest));
        }
        if let Some(expected) = self.expected {
            if digest.as_slice() != expected {
                return Err(TlsError::General(
                    "certificate fingerprint mismatch".to_string(),
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "craftools-drop-cert-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn generated_identity_persists_and_fingerprint_matches_certificate() {
        let dir = TempDir::new("persist");
        let first = load_or_create_identity(&dir.0).unwrap();
        assert_eq!(first.fingerprint.len(), 64);
        assert_eq!(
            first.fingerprint,
            crate::util::sha256_hex(&first.cert_der)
        );
        assert!(server_config(&first).is_ok());

        let second = load_or_create_identity(&dir.0).unwrap();
        assert_eq!(first.cert_der, second.cert_der);
        assert_eq!(first.key_der, second.key_der);
        assert_eq!(first.fingerprint, second.fingerprint);
    }

    #[test]
    fn malformed_pinned_fingerprint_is_rejected_before_handshake() {
        assert!(client_tls(Some("not-hex")).is_err());
        assert!(client_tls(None).is_ok());
        assert!(client_tls(Some(&"ab".repeat(32))).is_ok());
    }
}
