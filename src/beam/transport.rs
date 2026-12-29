use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

/// Installs the ring-based default CryptoProvider once.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Generates a fresh ephemeral self-signed certificate for this session.
///
/// The certificate is discarded with the session; authentication is provided
/// by the X25519 + SAS pairing step, not by certificate trust.
pub fn generate_cert() -> io::Result<(
    Vec<CertificateDer<'static>>,
    rustls::pki_types::PrivateKeyDer<'static>,
)> {
    let certified_key = rcgen::generate_simple_self_signed(vec!["parchbeam.local".to_string()])
        .map_err(|e| {
            io::Error::new(
                io::ErrorKind::Other,
                format!("certificate generation failed: {}", e),
            )
        })?;
    let cert_der = certified_key.cert.der().clone();
    let key_der = certified_key.key_pair.serialize_der();
    Ok((
        vec![cert_der],
        rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
            key_der,
        )),
    ))
}

/// Builds a QUIC server config (used by the beam *sender*).
pub fn server_config() -> io::Result<quinn::ServerConfig> {
    install_crypto_provider();
    let (certs, key) = generate_cert()?;

    let rustls_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("TLS config failed: {}", e)))?;

    let quic_config = QuicServerConfig::try_from(rustls_config).map_err(|e| {
        io::Error::new(
            io::ErrorKind::Other,
            format!("QUIC server config failed: {}", e),
        )
    })?;

    let mut config = quinn::ServerConfig::with_crypto(Arc::new(quic_config));
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_bidi_streams(quinn::VarInt::from_u32(8));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// Builds a QUIC client config (used by the beam *receiver*).
///
/// Certificate verification is intentionally disabled: the ephemeral
/// self-signed transport cert carries no identity, and a man-in-the-middle is
/// detected by the SAS comparison at the session layer (RFC §8).
pub fn client_config() -> io::Result<quinn::ClientConfig> {
    install_crypto_provider();

    let rustls_config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoCertVerifier))
        .with_no_client_auth();

    let quic_config = QuicClientConfig::try_from(rustls_config).map_err(|e| {
        io::Error::new(
            io::ErrorKind::Other,
            format!("QUIC client config failed: {}", e),
        )
    })?;

    let mut config = quinn::ClientConfig::new(Arc::new(quic_config));
    config.transport_config(Arc::new(quinn::TransportConfig::default()));
    Ok(config)
}

/// Creates a QUIC server endpoint bound to the given address. Callers await
/// [`quinn::Endpoint::accept`] to obtain incoming connections.
pub async fn bind_server(addr: SocketAddr) -> io::Result<quinn::Endpoint> {
    let config = server_config()?;
    let endpoint = quinn::Endpoint::server(config, addr)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("failed to bind: {}", e)))?;
    Ok(endpoint)
}

/// Creates a QUIC client endpoint and connects to `server_addr`.
pub async fn connect(server_addr: SocketAddr) -> io::Result<quinn::Connection> {
    let config = client_config()?;
    let local = match server_addr {
        SocketAddr::V4(_) => SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, 0)),
    };
    let mut endpoint = quinn::Endpoint::client(local).map_err(|e| {
        io::Error::new(
            io::ErrorKind::Other,
            format!("failed to create client endpoint: {}", e),
        )
    })?;
    endpoint.set_default_client_config(config);
    let connection = endpoint
        .connect(server_addr, "parchbeam.local")
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("connect failed: {}", e)))?
        .await
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("connection failed: {}", e)))?;
    Ok(connection)
}

/// A certificate verifier that accepts anything; see [`client_config`].
#[derive(Debug)]
struct NoCertVerifier;

impl ServerCertVerifier for NoCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ED25519,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PKCS1_SHA256,
        ]
    }
}
