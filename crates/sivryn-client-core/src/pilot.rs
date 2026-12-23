//! Vorkiri pilot: private trust bundle only. No machine-level certificate installation.
use crate::ClientError;
pub use crate::route::{MediaBridge, ProbeError, pin_route, probe_socks5, set_socks5, validate_socks5};
pub use crate::server_profile::endpoint;
use futures::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use livekit_net::{Header, HttpMethod, HttpResponse, TransportError as Error, WsConnectResult, WsConnection};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use std::{
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderName},
};
static TLS: RwLock<Option<Arc<ClientConfig>>> = RwLock::new(None);
const BAD: &str = "Неверный код доступа";
fn denied() -> ClientError {
    ClientError::InvalidUrl("private endpoint only".into())
}
fn fail<T>(_: T) -> Error {
    Error::Connection("private transport unavailable".into())
}
pub fn configure(role: &str, der: Vec<u8>) -> Result<(), &'static str> {
    crate::install_crypto_provider();
    let leaf = crate::server_profile::leaf(role).ok_or(BAD)?;
    configure_identity(leaf, der)
}
pub(crate) fn private_roots() -> Result<RootCertStore, &'static str> {
    crate::server_profile::roots()
}
/// A temporary admission leaf or a member certificate; neither can change server trust.
pub fn configure_identity(leaf: Vec<u8>, der: Vec<u8>) -> Result<(), &'static str> {
    crate::install_crypto_provider();
    let roots = private_roots()?;
    let mut config = ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
        .with_root_certificates(roots)
        .with_client_auth_cert(vec![CertificateDer::from(leaf)], PrivatePkcs8KeyDer::from(der).into())
        .map_err(|_| BAD)?;
    config.resumption = rustls::client::Resumption::disabled();
    *TLS.write().map_err(|_| BAD)? = Some(Arc::new(config));
    livekit_net::set_ws_client(Arc::new(Private));
    livekit_net::set_http_client(Arc::new(Private));
    Ok(())
}
/// A malformed explicit profile must not enable unrelated direct HTTP requests.
pub fn direct_enabled() -> bool {
    matches!(crate::route::proxy(), Ok(None))
}

pub fn membership_client() -> Result<reqwest::Client, ClientError> {
    http(endpoint())
}
fn config() -> Result<Arc<ClientConfig>, ClientError> {
    TLS.read().map_err(|_| denied())?.clone().ok_or_else(denied)
}
pub(crate) fn connector() -> Result<Connector, ClientError> {
    Ok(Connector::Rustls(config()?))
}
pub(crate) fn http(base: &str) -> Result<reqwest::Client, ClientError> {
    if base != endpoint() {
        return Err(denied());
    }
    let mut builder = reqwest::Client::builder().no_proxy();
    if let Some(proxy) = crate::route::proxy()? {
        builder = builder.proxy(proxy.http()?);
    }
    Ok(builder
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(60))
        .tls_backend_preconfigured((*config()?).clone())
        .build()?)
}
fn trusted(url: &str, ws: bool) -> bool {
    let endpoint = if ws { endpoint().replacen("https://", "wss://", 1) } else { endpoint().to_owned() };
    url.strip_prefix(&endpoint).is_some_and(|p| p.starts_with("/rtc") || p.starts_with("/twirp/"))
}
struct Private;
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
struct Connection {
    tx: Mutex<SplitSink<Socket, Message>>,
    rx: Mutex<SplitStream<Socket>>,
}
#[async_trait::async_trait]
impl livekit_net::WsClient for Private {
    async fn connect(&self, url: String, headers: Vec<Header>, timeout_ms: u64) -> Result<WsConnectResult, Error> {
        if !trusted(&url, true) {
            return Err(fail(()));
        }
        let mut req = url.into_client_request().map_err(fail)?;
        for h in headers {
            req.headers_mut().insert(h.name.parse::<HeaderName>().map_err(fail)?, h.value.parse().map_err(fail)?);
        }
        let dial = crate::route::websocket(req);
        let (socket, _) = tokio::time::timeout(Duration::from_millis(timeout_ms), dial)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(fail)?;
        let (tx, rx) = socket.split();
        Ok(WsConnectResult { connection: Arc::new(Connection { tx: Mutex::new(tx), rx: Mutex::new(rx) }) })
    }
}
#[async_trait::async_trait]
impl WsConnection for Connection {
    async fn send(&self, frame: Vec<u8>) -> Result<(), Error> {
        self.tx.lock().await.send(Message::Binary(frame.into())).await.map_err(fail)
    }
    async fn recv(&self) -> Result<Option<Vec<u8>>, Error> {
        let mut reader = self.rx.lock().await;
        while let Some(frame) = reader.next().await {
            match frame.map_err(fail)? {
                Message::Binary(b) => return Ok(Some(b.to_vec())),
                Message::Close(_) => break,
                Message::Ping(_) => self.tx.lock().await.flush().await.map_err(fail)?,
                _ => {}
            }
        }
        Ok(None)
    }
    async fn close(&self) {
        let _ = self.tx.lock().await.close().await;
    }
}
#[async_trait::async_trait]
impl livekit_net::HttpClient for Private {
    async fn request(
        &self,
        method: HttpMethod,
        url: String,
        headers: Vec<Header>,
        body: Option<Vec<u8>>,
    ) -> Result<HttpResponse, Error> {
        if !trusted(&url, false) {
            return Err(fail(()));
        }
        let client = http(endpoint()).map_err(fail)?;
        let mut req = match method {
            HttpMethod::Get => client.get(url),
            HttpMethod::Post => client.post(url),
        };
        for h in headers {
            req = req.header(h.name, h.value);
        }
        if let Some(data) = body {
            req = req.body(data);
        }
        let res = req.send().await.map_err(fail)?;
        let headers = res
            .headers()
            .iter()
            .filter_map(|(k, v)| Some(Header { name: k.to_string(), value: v.to_str().ok()?.into() }))
            .collect();
        Ok(HttpResponse { status: res.status().as_u16(), headers, body: res.bytes().await.map_err(fail)?.to_vec() })
    }
}
#[test]
fn private_only() {
    let ws = endpoint().replacen("https://", "wss://", 1);
    assert!(trusted(&format!("{ws}/rtc/v1?foo"), true));
    for suffix in ["@untrusted.invalid/rtc", ".invalid/rtc", "/gateway"] {
        assert!(!trusted(&format!("{ws}{suffix}"), true));
    }
    assert!(!trusted("ws://127.0.0.1/rtc", true));
    assert!(configure("Host", vec![0; 48]).is_err());
    assert!(http("https://untrusted.invalid").is_err());
}
