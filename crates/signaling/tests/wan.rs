//! Loopback end-to-end test of the WAN path: rendezvous server +
//! host_loop + client_connect must yield a direct QUIC connection.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pt_protocol::{RV_ALPN, SESSION_ALPN};
use pt_security::Identity;
use pt_signaling::{Path, RelayConfig, Server, client_connect, host_loop};

#[tokio::test]
async fn wan_direct_connect() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("info,pt_signaling=debug")
        .try_init();
    // Rendezvous server on an ephemeral port.
    let srv_id = Identity::generate("srv").unwrap();
    let server = Server::new(
        RelayConfig {
            public_ip: Some(std::net::IpAddr::from([127, 0, 0, 1])),
            listen_ip: std::net::IpAddr::from([127, 0, 0, 1]),
            ..Default::default()
        },
        srv_id.clone(),
    );
    server.spawn_reaper();
    let srv_ep =
        pt_transport::endpoint::server(&srv_id, "127.0.0.1:0".parse().unwrap(), &[RV_ALPN])
            .unwrap();
    let srv_addr = srv_ep.local_addr().unwrap();
    tokio::spawn(async move {
        while let Some(inc) = srv_ep.accept().await {
            let s = server.clone();
            tokio::spawn(async move {
                if let Ok(conn) = inc.await {
                    let _ = s.peer_session(conn).await;
                }
            });
        }
    });

    // Host: session endpoint (accepts + dials), rendezvous client loop.
    let host_id = Identity::generate("host").unwrap();
    let (host_ep, host_raw) = pt_transport::endpoint::endpoint_with_raw(
        "127.0.0.1:0".parse().unwrap(),
        &host_id,
        true,
        &[SESSION_ALPN],
    )
    .unwrap();
    // The session endpoint must consume accept() promptly: an Incoming
    // only spawns its connection driver once awaited, so inbound QUIC
    // handshakes stall while accept() is not being polled.
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<quinn::Connection>();
    tokio::spawn({
        let host_ep = host_ep.clone();
        async move {
            if let Some(inc) = host_ep.accept().await
                && let Ok(conn) = inc.await
            {
                let _ = seen_tx.send(conn);
            }
        }
    });
    let (reg_tx, reg_rx) = tokio::sync::watch::channel(None);
    tokio::spawn(host_loop(
        host_ep.clone(),
        host_raw,
        srv_addr.to_string(),
        host_id.clone(),
        Arc::new(Mutex::new(Vec::new())),
        reg_tx,
    ));
    tokio::time::timeout(
        Duration::from_secs(5),
        reg_rx.clone().wait_for(|v| v.is_some()),
    )
    .await
    .expect("host never registered")
    .unwrap();

    // Client: connect to the host's id through the rendezvous.
    let client_id = Identity::generate("client").unwrap();
    let (client_ep, client_raw) = pt_transport::endpoint::endpoint_with_raw(
        "127.0.0.1:0".parse().unwrap(),
        &client_id,
        false,
        &[SESSION_ALPN],
    )
    .unwrap();
    let (conn, path) = tokio::time::timeout(
        Duration::from_secs(15),
        client_connect(
            &client_ep,
            &client_raw,
            srv_addr,
            &client_id,
            &host_id.host_id(),
            false,
        ),
    )
    .await
    .expect("client_connect timed out")
    .expect("client_connect failed");
    assert_eq!(path, Path::Direct);

    // The host's session endpoint sees the incoming connection.
    let host_conn = tokio::time::timeout(Duration::from_secs(5), seen_rx)
        .await
        .expect("host saw no incoming connection")
        .expect("accept stream ended");
    assert_eq!(host_conn.remote_address(), client_ep.local_addr().unwrap());
    drop(conn);
}

#[tokio::test]
async fn lookup_unknown_host_errors() {
    let srv_id = Identity::generate("srv").unwrap();
    let server = Server::new(RelayConfig::default(), srv_id.clone());
    let srv_ep =
        pt_transport::endpoint::server(&srv_id, "127.0.0.1:0".parse().unwrap(), &[RV_ALPN])
            .unwrap();
    let srv_addr = srv_ep.local_addr().unwrap();
    tokio::spawn(async move {
        while let Some(inc) = srv_ep.accept().await {
            let s = server.clone();
            tokio::spawn(async move {
                if let Ok(conn) = inc.await {
                    let _ = s.peer_session(conn).await;
                }
            });
        }
    });

    let client_id = Identity::generate("client").unwrap();
    let (client_ep, client_raw) = pt_transport::endpoint::endpoint_with_raw(
        "127.0.0.1:0".parse().unwrap(),
        &client_id,
        false,
        &[SESSION_ALPN],
    )
    .unwrap();
    let err = client_connect(
        &client_ep,
        &client_raw,
        srv_addr,
        &client_id,
        "pt-nope-nope-nope",
        false,
    )
    .await
    .expect_err("unknown host should fail");
    assert!(err.to_string().contains("isn't registered"));
}

#[tokio::test]
async fn wan_relayed_connect() {
    // Same setup as `wan_direct_connect` but with the direct dial
    // skipped — the client must ask the server for a relay port and
    // reach the host through it.
    let srv_id = Identity::generate("srv").unwrap();
    let server = Server::new(
        RelayConfig {
            public_ip: Some(std::net::IpAddr::from([127, 0, 0, 1])),
            listen_ip: std::net::IpAddr::from([127, 0, 0, 1]),
            ..Default::default()
        },
        srv_id.clone(),
    );
    server.spawn_reaper();
    let srv_ep =
        pt_transport::endpoint::server(&srv_id, "127.0.0.1:0".parse().unwrap(), &[RV_ALPN])
            .unwrap();
    let srv_addr = srv_ep.local_addr().unwrap();
    tokio::spawn(async move {
        while let Some(inc) = srv_ep.accept().await {
            let s = server.clone();
            tokio::spawn(async move {
                if let Ok(conn) = inc.await {
                    let _ = s.peer_session(conn).await;
                }
            });
        }
    });

    let host_id = Identity::generate("host").unwrap();
    let (host_ep, host_raw) = pt_transport::endpoint::endpoint_with_raw(
        "127.0.0.1:0".parse().unwrap(),
        &host_id,
        true,
        &[SESSION_ALPN],
    )
    .unwrap();
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<quinn::Connection>();
    tokio::spawn({
        let host_ep = host_ep.clone();
        async move {
            if let Some(inc) = host_ep.accept().await
                && let Ok(conn) = inc.await
            {
                let _ = seen_tx.send(conn);
            }
        }
    });
    let (reg_tx, reg_rx) = tokio::sync::watch::channel(None);
    tokio::spawn(host_loop(
        host_ep.clone(),
        host_raw,
        srv_addr.to_string(),
        host_id.clone(),
        Arc::new(Mutex::new(Vec::new())),
        reg_tx,
    ));
    tokio::time::timeout(
        Duration::from_secs(5),
        reg_rx.clone().wait_for(|v| v.is_some()),
    )
    .await
    .expect("host never registered")
    .unwrap();

    let client_id = Identity::generate("client").unwrap();
    let (client_ep, client_raw) = pt_transport::endpoint::endpoint_with_raw(
        "127.0.0.1:0".parse().unwrap(),
        &client_id,
        false,
        &[SESSION_ALPN],
    )
    .unwrap();
    let (conn, path) = tokio::time::timeout(
        Duration::from_secs(15),
        client_connect(
            &client_ep,
            &client_raw,
            srv_addr,
            &client_id,
            &host_id.host_id(),
            true,
        ),
    )
    .await
    .expect("client_connect timed out")
    .expect("client_connect failed");
    assert_eq!(path, Path::Relayed);
    // The host's session endpoint sees the connection arriving through
    // the relay port — the peer address is the relay's, not ours.
    let host_conn = tokio::time::timeout(Duration::from_secs(5), seen_rx)
        .await
        .expect("host saw no incoming connection")
        .expect("accept stream ended");
    assert_ne!(host_conn.remote_address(), client_ep.local_addr().unwrap());
    drop(conn);
}
