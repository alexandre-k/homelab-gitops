//! TLS for the internal service API (rustls + ring, no sidecar).
//!
//! Certificates come from cert-manager (apps/billing/certificate.yaml, issued by the
//! `internal-services-ca` ClusterIssuer) and are mounted as files. With a client CA
//! configured, callers must also present a certificate from that CA (mutual TLS),
//! on top of their bearer service token. Renewals change the Secret, and Reloader
//! restarts the pod, so certificates are read once at start-up.

use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use rustls::RootCertStore;
use rustls::server::WebPkiClientVerifier;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use std::sync::Arc;
use tokio_rustls::TlsAcceptor;

pub struct TlsFiles {
    pub cert: String,
    pub key: String,
    pub client_ca: Option<String>,
}

pub fn server_config(f: &TlsFiles) -> Result<rustls::ServerConfig, String> {
    // ring: smaller and lighter than aws-lc-rs; X25519 + P-256 are plenty inside the cluster.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&f.cert)
        .map_err(|e| format!("{}: {e}", f.cert))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", f.cert))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate", f.cert));
    }
    let key = PrivateKeyDer::from_pem_file(&f.key).map_err(|e| format!("{}: {e}", f.key))?;
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let builder = match &f.client_ca {
        Some(ca) => {
            let mut roots = RootCertStore::empty();
            for c in CertificateDer::pem_file_iter(ca).map_err(|e| format!("{ca}: {e}"))? {
                roots
                    .add(c.map_err(|e| format!("{ca}: {e}"))?)
                    .map_err(|e| format!("{ca}: {e}"))?;
            }
            let v = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|e| e.to_string())?;
            builder.with_client_cert_verifier(v)
        }
        None => builder.with_no_client_auth(),
    };
    let mut cfg = builder
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}

/// Accept loop: TLS handshake per connection, then HTTP/1.1 on the axum router.
pub async fn serve(
    listener: tokio::net::TcpListener,
    cfg: rustls::ServerConfig,
    router: Router,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<(), String> {
    let acceptor = TlsAcceptor::from(Arc::new(cfg));
    tokio::pin!(shutdown);
    loop {
        let (tcp, _) = tokio::select! {
            r = listener.accept() => r.map_err(|e| e.to_string())?,
            _ = &mut shutdown => return Ok(()),
        };
        let (acceptor, svc) = (acceptor.clone(), router.clone());
        tokio::spawn(async move {
            let Ok(Ok(tls)) =
                tokio::time::timeout(std::time::Duration::from_secs(10), acceptor.accept(tcp))
                    .await
            else {
                return; // failed handshake: no client cert, wrong CA, scanner...
            };
            let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                .http1_only()
                .serve_connection(TokioIo::new(tls), TowerToHyperService::new(svc))
                .await;
        });
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn missing_files_are_reported() {
        let e = server_config(&TlsFiles {
            cert: "/nonexistent/tls.crt".into(),
            key: "/nonexistent/tls.key".into(),
            client_ca: None,
        })
        .unwrap_err();
        assert!(e.contains("/nonexistent/tls.crt"), "{e}");
    }
}
