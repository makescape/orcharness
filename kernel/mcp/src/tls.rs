//! TLS of `https://` servers: rustls on ring, certificates checked by the
//! verifier of the system (Security.framework, CryptoAPI, or the system's
//! roots on Linux), so a corporate root the user trusts is trusted here too.
//! There is no way to turn verification off: a test trusts its own root by
//! [`Tls::trusting`], which verifies just as strictly against that root only.
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use rustls_platform_verifier::BuilderVerifierExt;
use std::io;
use std::net::TcpStream;
use std::sync::{Arc, OnceLock};

/// Which roots an `https://` server's certificate must chain to.
#[derive(Debug, Clone, Default)]
pub enum Tls {
    /// The system's, read once on first use.
    #[default]
    System,
    /// Only these: a test's own certificate authority.
    Roots(Arc<ClientConfig>),
}

pub(crate) fn provider() -> Arc<CryptoProvider> {
    // Select ring explicitly so the MCP crate can still build without AWS-LC and
    // its CMake/NASM toolchain. This provider uses classical key exchange.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Arc::new(provider)
}

fn finish(mut config: ClientConfig) -> Arc<ClientConfig> {
    // The client speaks HTTP/1.1 only.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

impl Tls {
    /// Trusts `roots` and nothing else, with the same verification as the system's.
    pub fn trusting(roots: Vec<CertificateDer<'static>>) -> Result<Self, String> {
        let mut store = RootCertStore::empty();
        for root in roots {
            store
                .add(root)
                .map_err(|e| format!("TLS root refused: {e}"))?;
        }
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider())
            .build()
            .map_err(|e| format!("TLS verifier: {e}"))?;
        let config = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS: {e}"))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        Ok(Self::Roots(finish(config)))
    }

    fn config(&self) -> Result<Arc<ClientConfig>, String> {
        static SYSTEM: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
        match self {
            Tls::Roots(config) => Ok(config.clone()),
            Tls::System => SYSTEM
                .get_or_init(|| {
                    let config = ClientConfig::builder_with_provider(provider())
                        .with_safe_default_protocol_versions()
                        .and_then(|builder| builder.with_platform_verifier())
                        .map_err(|e| format!("system certificates: {e}"))?
                        .with_no_client_auth();
                    Ok(finish(config))
                })
                .clone(),
        }
    }

    /// The TLS session over `socket`; the handshake happens on the first write.
    /// Also the secret broker's (`orcharness-kernel-core`), so both share one verification.
    pub fn wrap(
        &self,
        socket: TcpStream,
        host: &str,
    ) -> io::Result<StreamOwned<ClientConnection, TcpStream>> {
        let config = self.config().map_err(io::Error::other)?;
        let name = ServerName::try_from(host.to_string())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("{host}: {e}")))?;
        let connection = ClientConnection::new(config, name).map_err(io::Error::other)?;
        Ok(StreamOwned::new(connection, socket))
    }
}
