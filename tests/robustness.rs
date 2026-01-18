use std::io;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use sdr::config::{AsgConfig, AsgEndpoint, CommonOptions};
use sdr::protocol::{ConnId, Preface, Role};

#[tokio::test]
async fn asg_rejects_disallowed_upload_source() -> io::Result<()> {
    let asg_cfg = AsgConfig {
        options: CommonOptions {
            connect_timeout_ms: 200,
            preface_timeout_ms: 200,
            pairing_timeout_ms: 500,
            copy_buf_size: 16 * 1024,
            enable_zero_copy: false,
            brutal_shutdown: false,
            tcp_nodelay: true,
            tcp_keepalive_secs: 0,
        },
        endpoints: vec![AsgEndpoint {
            listen: "127.0.0.1:0".to_string(),
            upstream: "127.0.0.1:1".to_string(), // never reached
            allow_upload_from: vec!["203.0.113.1".to_string()],
            allow_download_from: vec![],
        }],
    };

    let eps = sdr::asg::spawn(asg_cfg).await?;
    let listen = eps[0].listen;

    // Connect from localhost (127.0.0.1), send an Upload preface, should be rejected.
    let mut s = TcpStream::connect(listen).await?;
    let p = Preface {
        role: Role::Upload,
        conn_id: ConnId::random(),
    };

    s.write_all(&p.encode()).await?;

    // Server should close promptly; reading should EOF or error.
    let mut buf = [0u8; 1];
    let res = timeout(Duration::from_secs(1), s.peek(&mut buf)).await;
    assert!(res.is_ok());

    for ep in eps {
        ep.join.abort();
    }

    Ok(())
}

#[tokio::test]
async fn asg_rejects_duplicate_halves() -> io::Result<()> {
    let asg_cfg = AsgConfig {
        options: CommonOptions {
            connect_timeout_ms: 200,
            preface_timeout_ms: 200,
            pairing_timeout_ms: 500,
            copy_buf_size: 16 * 1024,
            enable_zero_copy: false,
            brutal_shutdown: false,
            tcp_nodelay: true,
            tcp_keepalive_secs: 0,
        },
        endpoints: vec![AsgEndpoint {
            listen: "127.0.0.1:0".to_string(),
            upstream: "127.0.0.1:1".to_string(),
            allow_upload_from: vec![],
            allow_download_from: vec![],
        }],
    };

    let eps = sdr::asg::spawn(asg_cfg).await?;
    let listen = eps[0].listen;

    let conn_id = ConnId::random();

    // First upload half
    let mut s1 = TcpStream::connect(listen).await?;
    s1.write_all(
        &Preface {
            role: Role::Upload,
            conn_id,
        }
        .encode(),
    )
    .await?;

    // Duplicate upload half should be rejected.
    let mut s2 = TcpStream::connect(listen).await?;
    s2.write_all(
        &Preface {
            role: Role::Upload,
            conn_id,
        }
        .encode(),
    )
    .await?;

    // Expect ASG to reject the duplicate half. Depending on OS/socket buffering,
    // the immediate write may still succeed, so check that the connection is closed shortly.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut buf = [0u8; 1];
    let n = timeout(Duration::from_secs(1), s2.read(&mut buf)).await??;
    assert_eq!(n, 0);

    for ep in eps {
        ep.join.abort();
    }

    Ok(())
}

#[tokio::test]
async fn asg_pairing_timeout_cleans_up_half_sessions() -> io::Result<()> {
    // This test is mostly "no hang": we create only one half and ensure ASG keeps running.
    let asg_cfg = AsgConfig {
        options: CommonOptions {
            connect_timeout_ms: 200,
            preface_timeout_ms: 200,
            pairing_timeout_ms: 200,
            copy_buf_size: 16 * 1024,
            enable_zero_copy: false,
            brutal_shutdown: false,
            tcp_nodelay: true,
            tcp_keepalive_secs: 0,
        },
        endpoints: vec![AsgEndpoint {
            listen: "127.0.0.1:0".to_string(),
            upstream: "127.0.0.1:1".to_string(),
            allow_upload_from: vec![],
            allow_download_from: vec![],
        }],
    };

    let eps = sdr::asg::spawn(asg_cfg).await?;
    let listen = eps[0].listen;

    let mut s = TcpStream::connect(listen).await?;
    s.write_all(
        &Preface {
            role: Role::Upload,
            conn_id: ConnId::random(),
        }
        .encode(),
    )
    .await?;

    // Wait longer than pairing timeout and ensure new connections still work.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut s2 = TcpStream::connect(listen).await?;
    s2.write_all(
        &Preface {
            role: Role::Upload,
            conn_id: ConnId::random(),
        }
        .encode(),
    )
    .await?;

    for ep in eps {
        ep.join.abort();
    }

    Ok(())
}
