//! A route is fixed for the process lifetime, before any connection pool exists.
//! No proxy auto-detection, URL credentials in environment or direct retries.
use crate::{ClientError, pilot};
use std::{
    net::{IpAddr, SocketAddr},
    sync::OnceLock,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{client::IntoClientRequest, handshake::client::Response},
};

pub(crate) struct Socks {
    addr: SocketAddr,
    credentials: Option<(String, String)>,
}
// Malformed explicit configuration must never be treated like an absent profile.
static ROUTE: OnceLock<Result<Option<Socks>, ()>> = OnceLock::new();
fn target() -> Result<SocketAddr, ()> {
    pilot::endpoint().strip_prefix("https://").ok_or(())?.parse().map_err(|_| ())
}
fn parse(raw: &str, credentials: Option<(String, String)>) -> Result<Option<Socks>, ()> {
    let addr: SocketAddr = raw.parse().map_err(|_| ())?;
    let dst = target()?;
    let ip = addr.ip().to_canonical();
    if addr.port() == 0
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip == IpAddr::from([255; 4])
        || (ip == dst.ip().to_canonical() && (!ip.is_loopback() || addr.port() == dst.port()))
        || matches!(addr,SocketAddr::V6(v) if v.scope_id()!=0)
        || credentials.as_ref().is_some_and(|(u, p)| {
            [u, p].iter().any(|s| s.is_empty() || s.len() > 255 || s.chars().any(char::is_control))
        })
    {
        return Err(());
    }
    Ok(Some(Socks { addr, credentials }))
}
/// Explicit in-memory profile, before first connection. Changing route requires restart.
pub fn set_socks5(address: &str, credentials: Option<(String, String)>) -> Result<(), ClientError> {
    let candidate = parse(address, credentials);
    ROUTE.set(candidate).map_err(|_| ClientError::InvalidProxy)?;
    proxy().map(|_| ())
}
/// Set an explicit direct or blocked policy before any HTTP pools exist.
/// None is direct only when explicitly selected; errors cannot re-enable it.
pub fn pin_route(direct: bool) -> Result<(), ClientError> {
    ROUTE.set(if direct { Ok(None) } else { Err(()) }).map_err(|_| ClientError::InvalidProxy)
}

pub fn validate_socks5(address: &str, credentials: Option<(String, String)>) -> bool {
    parse(address, credentials).is_ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    Invalid,
    Unavailable,
    Auth,
    Denied,
    Timeout,
}

/// Test a candidate without mutating ROUTE. CONNECT alone is not TLS,
/// a Gateway Ready event, or proof of media. No user token crosses the socket.
pub async fn probe_socks5(address: &str, credentials: Option<(String, String)>) -> Result<(), ProbeError> {
    let profile = parse(address, credentials).ok().flatten().ok_or(ProbeError::Invalid)?;
    let dst = target().map_err(|_| ProbeError::Invalid)?;
    tokio::time::timeout(Duration::from_secs(8), profile.connect(dst))
        .await
        .map_err(|_| ProbeError::Timeout)?
        .map(drop)
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::PermissionDenied => ProbeError::Auth,
            std::io::ErrorKind::ConnectionAborted => ProbeError::Denied,
            _ => ProbeError::Unavailable,
        })
}

pub(crate) fn proxy() -> Result<Option<&'static Socks>, ClientError> {
    ROUTE.get_or_init(|| Ok(None)).as_ref().map(Option::as_ref).map_err(|_| ClientError::InvalidProxy)
}
/// A lease is exclusive for the lifetime of a call. Revocation is synchronous,
/// even if an async join is cancelled before the listener task first runs.
#[cfg(feature = "ice-tcp")]
mod native {
    use super::Duration;

    unsafe extern "C" {
        fn vk_ice_open(service: u32, port: u16) -> i32;
        fn vk_ice_close(port: u16);
        fn vk_ice_claim(port: u16, source: u16) -> i32;
    }
    // Keep the native deleter with the resource. Non-media users (e.g. TLS-only
    // binaries) also compile Drop glue, but never link a WebRTC factory.
    pub(super) struct Lease(pub u16, unsafe extern "C" fn(u16));
    impl Lease {
        pub fn acquire(ip: std::net::Ipv4Addr, port: u16) -> Result<Self, i32> {
            // SAFETY: pinned native ABI, value arguments, no pointer is retained.
            match unsafe { vk_ice_open(u32::from(ip), port) } {
                1 => Ok(Self(port, vk_ice_close)),
                e => Err(e),
            }
        }
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            // SAFETY: the native registry only revokes the exact port; no reuse.
            unsafe { (self.1)(self.0) }
        }
    }
    pub(super) async fn claim(port: u16, source: u16) -> bool {
        // accept() can run just before the native factory registers its source.
        for _ in 0..25 {
            // SAFETY: this atomically consumes a one-shot loopback tuple, no callbacks.
            if unsafe { vk_ice_claim(port, source) } == 1 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
        false
    }
}

#[must_use]
pub struct MediaBridge {
    #[cfg(feature = "ice-tcp")]
    lease: native::Lease,
    addr: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl MediaBridge {
    #[cfg(not(feature = "ice-tcp"))]
    pub async fn start(_: u16) -> Result<Self, ClientError> {
        Err(ClientError::RelayRequired)
    }

    #[cfg(feature = "ice-tcp")]
    pub async fn start(port: u16) -> Result<Self, ClientError> {
        let profile = proxy()?.ok_or(ClientError::RelayRequired)?;
        for _ in 0..16 {
            match Self::bind(profile, port).await {
                Err(ClientError::RelayRequired) if port == 0 => tokio::task::yield_now().await,
                result => return result,
            }
        }
        Err(ClientError::RelayRequired)
    }

    #[cfg(feature = "ice-tcp")]
    pub fn marker(&self) -> String {
        format!("vorkiri-ice:{}", self.lease.0)
    }

    #[cfg(feature = "ice-tcp")]
    pub(crate) fn ready(&self) -> bool {
        !self.task.is_finished()
    }

    #[cfg(any(feature = "ice-tcp", test))]
    async fn bind(profile: &'static Socks, port: u16) -> Result<Self, ClientError> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| ClientError::RelayRequired)?;
        let addr = listener.local_addr().map_err(|_| ClientError::RelayRequired)?;
        if profile.addr.ip().to_canonical().is_loopback() && addr.port() == profile.addr.port() {
            return Err(ClientError::InvalidProxy);
        }
        #[cfg(feature = "ice-tcp")]
        let lease = {
            let IpAddr::V4(service) = target().map_err(|_| ClientError::RelayRequired)?.ip() else {
                return Err(ClientError::RelayRequired);
            };
            native::Lease::acquire(service, addr.port()).map_err(|_| ClientError::RelayRequired)?
        };
        let (stop, mut shutdown) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut jobs = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = &mut shutdown => break,
                    Some(_) = jobs.join_next() => (),
                    accepted = listener.accept(), if jobs.len() < 8 => {
                        let Ok((mut incoming, peer)) = accepted else { break };
                        if peer.ip() != addr.ip() || incoming.set_nodelay(true).is_err() {continue;}
                        jobs.spawn(async move {
                            #[cfg(feature="ice-tcp")]
                            if !native::claim(addr.port(),peer.port()).await {return;}
                            if let Ok(mut outgoing) = profile.media_connect().await {
                                let _ = tokio::io::copy_bidirectional(&mut incoming, &mut outgoing).await;
                            }
                        });
                    }
                }
            }
            drop(listener);
            jobs.shutdown().await;
        });
        Ok(Self {
            #[cfg(feature = "ice-tcp")]
            lease,
            addr,
            stop,
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub async fn close(self) {
        #[cfg(feature = "ice-tcp")]
        drop(self.lease);
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

impl Socks {
    #[cfg(any(feature = "ice-tcp", test))]
    async fn media_connect(&self) -> Result<TcpStream, ClientError> {
        let mut dst = target().map_err(|_| ClientError::RelayRequired)?;
        dst.set_port(7881);
        if dst == self.addr {
            return Err(ClientError::InvalidProxy);
        }
        let socket = tokio::time::timeout(Duration::from_secs(8), self.connect(dst))
            .await
            .map_err(|_| ClientError::ProxyUnavailable)?
            .map_err(|_| ClientError::ProxyUnavailable)?;
        socket.set_nodelay(true).map_err(|_| ClientError::ProxyUnavailable)?;
        Ok(socket)
    }

    pub(crate) fn http(&self) -> Result<reqwest::Proxy, ClientError> {
        let mut url =
            reqwest::Url::parse(&format!("socks5h://{}", self.addr)).map_err(|_| ClientError::InvalidProxy)?;
        if let Some((user, pass)) = &self.credentials {
            // URL setters retain '%' sequences; the proxy matcher decodes once.
            // Preserve a literal "%41" exactly as on the WebSocket path.
            url.set_username(&user.replace('%', "%25")).map_err(|_| ClientError::InvalidProxy)?;
            url.set_password(Some(&pass.replace('%', "%25"))).map_err(|_| ClientError::InvalidProxy)?;
        }
        reqwest::Proxy::all(url).map_err(|_| ClientError::InvalidProxy)
    }
    async fn connect(&self, dst: SocketAddr) -> std::io::Result<TcpStream> {
        use std::io::ErrorKind::InvalidData;
        let mut s = TcpStream::connect(self.addr).await?;
        let method = if self.credentials.is_some() { 2 } else { 0 };
        s.write_all(&[5, 1, method]).await?;
        let mut reply = [0; 2];
        s.read_exact(&mut reply).await?;
        if reply != [5, method] {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        if let Some((user, pass)) = &self.credentials {
            s.write_all(&[1, user.len() as u8]).await?;
            s.write_all(user.as_bytes()).await?;
            s.write_u8(pass.len() as u8).await?;
            s.write_all(pass.as_bytes()).await?;
            s.read_exact(&mut reply).await?;
            if reply != [1, 0] {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
        }
        let mut request = vec![5, 1, 0];
        match dst.ip() {
            IpAddr::V4(v) => {
                request.push(1);
                request.extend(v.octets());
            }
            IpAddr::V6(v) => {
                request.push(4);
                request.extend(v.octets());
            }
        }
        request.extend(dst.port().to_be_bytes());
        s.write_all(&request).await?;
        let mut head = [0; 4];
        s.read_exact(&mut head).await?;
        if head[..3] != [5, 0, 0] {
            return Err(std::io::ErrorKind::ConnectionAborted.into());
        }
        let n = match head[3] {
            1 => 4,
            4 => 16,
            3 => s.read_u8().await? as usize,
            _ => 0,
        };
        if n == 0 {
            return Err(InvalidData.into());
        }
        let mut bound = [0; 257];
        s.read_exact(&mut bound[..n + 2]).await?;
        Ok(s)
    }
}

#[cfg(test)]
/// Stop after rustls verifies the server Finished message. No account, client
/// identity, login request, session reuse or HTTP traffic in this check.
async fn check_server_tls(
    io: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
    ip: IpAddr,
) -> Result<(), ProbeError> {
    use rustls::{ClientConfig, ClientConnection, pki_types::ServerName};
    crate::install_crypto_provider();
    let config = ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
        .with_root_certificates(pilot::private_roots().map_err(|_| ProbeError::Invalid)?)
        .with_no_client_auth();
    let mut conn = ClientConnection::new(std::sync::Arc::new(config), ServerName::IpAddress(ip.into()))
        .map_err(|_| ProbeError::Invalid)?;
    let mut buf = [0; 8192];
    let mut out = Vec::new();
    while conn.is_handshaking() {
        while conn.wants_write() {
            out.clear();
            conn.write_tls(&mut out).map_err(|_| ProbeError::Unavailable)?;
            io.write_all(&out).await.map_err(|_| ProbeError::Unavailable)?;
            #[cfg(test)]
            println!("DIAG204_TLS_WRITTEN {}", out.len());
        }
        let size = io.read(&mut buf).await.map_err(|_| ProbeError::Unavailable)?;
        #[cfg(test)]
        println!("DIAG204_TLS_READ {}", size);
        if size == 0 {
            return Err(ProbeError::Unavailable);
        }
        let mut input = &buf[..size];
        while !input.is_empty() {
            if conn.read_tls(&mut input).map_err(|_| ProbeError::Unavailable)? == 0 {
                return Err(ProbeError::Unavailable);
            }
            conn.process_new_packets().map_err(|_| ProbeError::Denied)?;
        }
    }
    if conn.peer_certificates().is_none() {
        return Err(ProbeError::Denied);
    }
    Ok(())
}

#[tokio::test]
async fn login202_socks_success_alone_does_not_authorize_login() {
    for payload in [&b""[..], &b"HTTP/1.1 200 OK\r\n\r\n"[..]] {
        let (mut client, mut fake) = tokio::io::duplex(8192);
        let server = tokio::spawn(async move {
            let mut first = [0; 5];
            fake.read_exact(&mut first).await.unwrap();
            assert_eq!(first[0], 22);
            fake.write_all(payload).await.unwrap();
            fake.shutdown().await.unwrap();
        });
        let ip = IpAddr::from([127, 0, 0, 1]);
        let result = tokio::time::timeout(Duration::from_secs(2), check_server_tls(&mut client, ip)).await.unwrap();
        assert_eq!(result, Err(if payload.is_empty() { ProbeError::Unavailable } else { ProbeError::Denied }));
        server.await.unwrap();
    }
}

pub(crate) async fn websocket(
    request: impl IntoClientRequest + Unpin,
) -> Result<(WebSocketStream<MaybeTlsStream<TcpStream>>, Response), ClientError> {
    let req = request.into_client_request().map_err(|_| ClientError::InvalidUrl("private websocket".into()))?;
    let dst = target().map_err(|_| ClientError::InvalidUrl("private endpoint".into()))?;
    if req.uri().scheme_str() != Some("wss")
        || req.uri().authority().map(|a| a.as_str()) != pilot::endpoint().strip_prefix("https://")
    {
        return Err(ClientError::InvalidUrl("private websocket".into()));
    }
    let route = proxy()?;
    let failed = || {
        if route.is_some() {
            ClientError::ProxyUnavailable
        } else {
            ClientError::InvalidUrl("private websocket unavailable".into())
        }
    };
    let tls = pilot::connector()?;
    let dial = async {
        let stream = match route {
            Some(p) => p.connect(dst).await,
            None => TcpStream::connect(dst).await,
        }
        .map_err(|_| failed())?;
        stream.set_nodelay(true).map_err(|_| failed())?;
        tokio_tungstenite::client_async_tls_with_config(req, stream, None, Some(tls)).await.map_err(|_| failed())
    };
    tokio::time::timeout(Duration::from_secs(8), dial).await.map_err(|_| failed())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn draft_probe_only_dials_socks_and_preserves_active_route() {
        use tokio::net::TcpListener;
        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = local.local_addr().unwrap().to_string();
        // Other tests may initialize the process route concurrently.
        let _ = proxy();
        let original = ROUTE.get().map(|p| p as *const _);
        for (response, expected) in [(0, Ok(())), (5, Err(ProbeError::Denied)), (255, Err(ProbeError::Auth))] {
            let server = async {
                let (mut client, _) = local.accept().await.unwrap();
                let mut hello = [0; 3];
                client.read_exact(&mut hello).await.unwrap();
                assert_eq!(hello, [5, 1, 2]);
                client.write_all(&[5, 2]).await.unwrap();
                let mut auth = [0; 5];
                client.read_exact(&mut auth).await.unwrap();
                assert!(auth == [1, 1, b'x', 1, b'y']);
                client.write_all(&[1, if response == 255 { 1 } else { 0 }]).await.unwrap();
                if response == 255 {
                    return;
                }
                let mut dst = [0; 10];
                client.read_exact(&mut dst).await.unwrap();
                let dest = target().unwrap();
                assert_eq!(&dst[..4], &[5, 1, 0, 1]);
                assert!(dst[4..8] == dest.ip().to_string().parse::<std::net::Ipv4Addr>().unwrap().octets());
                assert!(dst[8..] == dest.port().to_be_bytes());
                client.write_all(&[5, response, 0, 1, 127, 0, 0, 1, 0, 1]).await.unwrap();
            };
            let probe = probe_socks5(&address, Some(("x".into(), "y".into())));
            let (_, actual) =
                tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(server, probe) }).await.unwrap();
            assert_eq!(actual, expected);
        }
        drop(local);
        assert_eq!(probe_socks5(&address, None).await, Err(ProbeError::Unavailable));
        assert_eq!(probe_socks5("bad", None).await, Err(ProbeError::Invalid));
        assert_eq!(original, ROUTE.get().map(|p| p as *const _));
    }

    #[tokio::test]
    async fn media_connect_is_pinned_and_never_retries_directly() {
        use tokio::net::TcpListener;
        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = Socks { addr: local.local_addr().unwrap(), credentials: None };
        let server = async {
            let (mut client, _) = local.accept().await.unwrap();
            let mut hello = [0; 3];
            client.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 1, 0]);
            client.write_all(&[5, 0]).await.unwrap();
            let mut header = [0; 4];
            client.read_exact(&mut header).await.unwrap();
            let mut dest = target().unwrap();
            dest.set_port(7881);
            let ip = match dest.ip() {
                IpAddr::V4(v) => v.octets().to_vec(),
                IpAddr::V6(v) => v.octets().to_vec(),
            };
            assert_eq!(header, [5, 1, 0, if ip.len() == 4 { 1 } else { 4 }]);
            let mut buf = vec![0; ip.len()];
            client.read_exact(&mut buf).await.unwrap();
            assert!(buf == ip);
            assert_eq!(client.read_u16().await.unwrap(), 7881);
            client.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        };
        let ((), result) = tokio::join!(server, p.media_connect());
        assert!(matches!(result, Err(ClientError::ProxyUnavailable)));
    }

    #[cfg(not(feature = "ice-tcp"))]
    #[tokio::test]
    async fn media_bridge_close_cancels_pending_handshake_and_releases_port() {
        use tokio::{net::TcpListener, time::timeout};
        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Socks { addr: local.local_addr().unwrap(), credentials: None };
        static PROFILE: OnceLock<Socks> = OnceLock::new();
        let profile = PROFILE.get_or_init(|| profile);
        assert!(MediaBridge::bind(profile, profile.addr.port()).await.is_err());
        let bridge = MediaBridge::bind(profile, 0).await.unwrap();
        let addr = bridge.local_addr();
        assert!(addr.ip().is_loopback() && addr.port() != 0);
        assert!(MediaBridge::bind(profile, addr.port()).await.is_err());
        let mut client = TcpStream::connect(addr).await.unwrap();
        let (mut pending, _) = timeout(Duration::from_secs(2), local.accept()).await.unwrap().unwrap();
        let mut hello = [0; 3];
        pending.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello, [5, 1, 0]);
        timeout(Duration::from_secs(2), bridge.close()).await.unwrap();
        for stream in [&mut client, &mut pending] {
            let mut buf = [0; 1];
            assert!(!matches!(timeout(Duration::from_secs(2), stream.read(&mut buf)).await.unwrap(), Ok(1)));
        }
        assert!(TcpStream::connect(addr).await.is_err());
    }

    #[test]
    fn service_host_cannot_be_a_proxy() {
        let mut service = target().unwrap();
        assert!(parse(&service.to_string(), None).is_err());
        assert!(!service.ip().is_loopback());
        service.set_port(if service.port() == 1080 { 1081 } else { 1080 });
        assert!(parse(&service.to_string(), None).is_err());
        if let IpAddr::V4(ip) = service.ip() {
            let mapped = SocketAddr::new(ip.to_ipv6_mapped().into(), service.port());
            assert!(parse(&mapped.to_string(), None).is_err());
        }
    }

    #[test]
    fn rejects_incomplete_profiles_and_bad_lengths() {
        for bad in
            ["", "0.0.0.0:1080", "127.0.0.1:0", "user:pass@127.0.0.1:1", "proxy.invalid:1080", "[::]:1", "224.0.0.1:1"]
        {
            assert!(parse(bad, None).is_err());
        }
        for bad in [String::new(), "x".repeat(256), "я".repeat(128), "\n".to_string()] {
            assert!(parse("127.0.0.1:1080", Some(("name".to_string(), bad))).is_err());
        }
        assert!(parse("127.0.0.1:1080", Some(("name".to_string(), "a".repeat(255)))).is_ok());
    }
}
