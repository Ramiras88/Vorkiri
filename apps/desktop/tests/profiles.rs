//! Executed by tools/test_profiles.py with disposable loopback servers only.
#[cfg(feature = "ice-tcp")]
extern crate livekit as _;
use base64::{Engine, engine::general_purpose::STANDARD};
use sivryn_client_core::{ApiClient, pilot, server_profile};
use std::io::Read;

#[tokio::test]
#[ignore = "requires isolated local mTLS fixtures"]
async fn two_local_homes() {
    let mode = std::env::var("VK_FIXTURE_MODE").unwrap();
    let pin = std::env::var("VORKIRI_SERVER").unwrap();
    let preview = server_profile::preview(&pin);
    assert!(server_profile::id().is_none());
    assert!(pilot::endpoint().is_empty());
    let loaded = server_profile::activate();
    if mode == "invalid" {
        assert!(preview.is_err());
        assert!(loaded.is_err());
        assert!(pilot::membership_client().is_err());
        return;
    }
    loaded.unwrap();
    let url = pilot::endpoint();
    assert_eq!(preview.unwrap(), url);
    assert!(url.starts_with("https://127.0.0.1:"));
    assert!(server_profile::activate().is_err());
    let mut encoded = String::new();
    std::io::stdin().read_to_string(&mut encoded).unwrap();
    pilot::configure("Host", STANDARD.decode(encoded.trim()).unwrap()).unwrap();
    if mode == "proxy-denied" {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        pilot::set_socks5(&listener.local_addr().unwrap().to_string(), None).unwrap();
        // A rejecting fixture only: never forward a connection or accept credentials.
        let deny = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert_eq!(socket.read_u8().await.unwrap(), 5);
                let mut methods = vec![0; socket.read_u8().await.unwrap() as usize];
                socket.read_exact(&mut methods).await.unwrap();
                assert!(methods.contains(&0));
                socket.write_all(&[5, 255]).await.unwrap();
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let http = pilot::membership_client().unwrap();
            assert!(http.get(format!("{url}/probe")).send().await.is_err());
            let api = ApiClient::new(url).unwrap().with_token("local-fixture".into());
            assert!(matches!(
                sivryn_client_core::connect_gateway(&api, None).await,
                Err(sivryn_client_core::ClientError::ProxyUnavailable)
            ));
            deny.await.unwrap();
        })
        .await
        .unwrap();
        assert!(!pilot::direct_enabled());
        return;
    }
    assert!(ApiClient::new("https://127.0.0.1:1").is_err());
    let result = pilot::membership_client().unwrap().get(format!("{url}/probe")).send().await;
    if mode == "wrong-root" {
        assert!(result.is_err());
    } else {
        let response = result.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), mode);
    }
}
