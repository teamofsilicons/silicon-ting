//! How Ting's programs open TLS connections.
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use std::sync::{Arc, OnceLock};

/// Trusts the authorities that browsers trust. For requests.
pub fn config() -> ClientConfig {
    static CONFIG: OnceLock<ClientConfig> = OnceLock::new();
    CONFIG.get_or_init(|| offer(false)).clone()
}
/// Also trusts the authorities of this computer, such as a company's own. For live connections and
/// the server. Reading them takes a Mac about 80 ms, too long for every command of the CLI.
pub fn config_with_system_roots() -> ClientConfig {
    static CONFIG: OnceLock<ClientConfig> = OnceLock::new();
    CONFIG.get_or_init(|| offer(true)).clone()
}
/// Every connection offers post-quantum key exchange (X25519MLKEM768) first. The crypto provider is
/// named here, so nothing depends on the one that a program which uses this library installed, or
/// changes it.
fn offer(system_roots: bool) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if system_roots {
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    }
    let mut config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

#[cfg(test)]
mod tests {
    use crate::{Client, websocket::WebSocket};
    use rustls::{NamedGroup, server::Acceptor};
    use tokio::{io::AsyncReadExt, net::TcpListener};

    /// The key exchanges that the next connection offers, best first. It gets no answer.
    async fn offered(listener: &TcpListener) -> Vec<NamedGroup> {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut acceptor = Acceptor::default();
        loop {
            let mut bytes = [0; 4096];
            let read = socket.read(&mut bytes).await.unwrap();
            assert!(read > 0, "the connection ended before its greeting");
            acceptor.read_tls(&mut &bytes[..read]).unwrap();
            if let Some(accepted) = acceptor.accept().map_err(|(error, _)| error).unwrap() {
                return accepted.client_hello().named_groups().unwrap().to_vec();
            }
        }
    }

    #[tokio::test]
    async fn requests_and_live_connections_offer_post_quantum_key_exchange_first() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let client = Client::new(&origin).unwrap();
        let request = client.json("GET", "/v1/me", None, None);
        let (groups, answer) = tokio::join!(offered(&listener), request);
        assert_eq!(groups[0], NamedGroup::X25519MLKEM768);
        assert!(answer.is_err());
        let (groups, socket) = tokio::join!(offered(&listener), WebSocket::connect(&client));
        assert_eq!(groups[0], NamedGroup::X25519MLKEM768);
        assert!(socket.is_err());
    }
}
