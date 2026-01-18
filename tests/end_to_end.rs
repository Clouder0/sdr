use std::io;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use sdr::config::{AsgConfig, AsgEndpoint, CommonOptions, UlsConfig, UlsEndpoint};

#[derive(Default)]
struct Counters {
    c2s: AtomicU64,
    s2c: AtomicU64,
}

async fn start_echo_server() -> io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let handle = tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = match stream.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if stream.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    Ok((addr, handle))
}

async fn start_forwarder(
    listen: SocketAddr,
    connect: SocketAddr,
    counters: Arc<Counters>,
) -> io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind(listen).await?;
    let addr = listener.local_addr()?;

    let handle = tokio::spawn(async move {
        loop {
            let (mut client, _) = match listener.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };

            let server = match TcpStream::connect(connect).await {
                Ok(s) => s,
                Err(_) => {
                    let _ = client.shutdown().await;
                    continue;
                }
            };

            let (mut cr, mut cw) = client.into_split();
            let (mut sr, mut sw) = server.into_split();

            let c2s = counters.clone();
            let s2c = counters.clone();

            let t1 = tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    let n = match cr.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    c2s.c2s.fetch_add(n as u64, Ordering::Relaxed);
                    if sw.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                let _ = sw.shutdown().await;
            });

            let t2 = tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    let n = match sr.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    s2c.s2c.fetch_add(n as u64, Ordering::Relaxed);
                    if cw.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                let _ = cw.shutdown().await;
            });

            let _ = tokio::join!(t1, t2);
        }
    });

    Ok((addr, handle))
}

#[tokio::test]
async fn end_to_end_splits_payload_by_rail() -> io::Result<()> {
    let (echo_addr, _echo_task) = start_echo_server().await?;

    // Start ASG on an ephemeral port.
    let asg_cfg = AsgConfig {
        options: CommonOptions {
            connect_timeout_ms: 2000,
            preface_timeout_ms: 2000,
            pairing_timeout_ms: 5000,
            copy_buf_size: 64 * 1024,
            enable_zero_copy: false,
            brutal_shutdown: false,
            tcp_nodelay: true,
            tcp_keepalive_secs: 0,
        },
        endpoints: vec![AsgEndpoint {
            listen: "127.0.0.1:0".to_string(),
            upstream: echo_addr.to_string(),
            allow_upload_from: vec![],
            allow_download_from: vec![],
        }],
    };

    let asg_eps = sdr::asg::spawn(asg_cfg).await?;
    let asg_addr = asg_eps[0].listen;

    // Start B/C forwarders.
    let b_counts = Arc::new(Counters::default());
    let c_counts = Arc::new(Counters::default());

    let (b_addr, b_fwd) = start_forwarder("127.0.0.1:0".parse().unwrap(), asg_addr, b_counts.clone()).await?;
    let (c_addr, c_fwd) = start_forwarder("127.0.0.1:0".parse().unwrap(), asg_addr, c_counts.clone()).await?;

    // Start ULS on an ephemeral port.
    let uls_cfg = UlsConfig {
        options: CommonOptions {
            connect_timeout_ms: 2000,
            preface_timeout_ms: 2000,
            pairing_timeout_ms: 5000,
            copy_buf_size: 64 * 1024,
            enable_zero_copy: false,
            brutal_shutdown: false,
            tcp_nodelay: true,
            tcp_keepalive_secs: 0,
        },
        endpoints: vec![UlsEndpoint {
            listen_local: "127.0.0.1:0".to_string(),
            upload_peer: c_addr.to_string(),
            download_peer: b_addr.to_string(),
        }],
    };

    let uls_eps = sdr::uls::spawn(uls_cfg).await?;
    let uls_addr = uls_eps[0].listen;

    // Client
    let mut client = timeout(Duration::from_secs(2), TcpStream::connect(uls_addr)).await??;

    let payload = vec![0x5Au8; 128 * 1024];
    client.write_all(&payload).await?;

    let mut recv = vec![0u8; payload.len()];
    client.read_exact(&mut recv).await?;
    assert_eq!(payload, recv);

    // Allow counters to settle.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let b_c2s = b_counts.c2s.load(Ordering::Relaxed);
    let b_s2c = b_counts.s2c.load(Ordering::Relaxed);
    let c_c2s = c_counts.c2s.load(Ordering::Relaxed);
    let c_s2c = c_counts.s2c.load(Ordering::Relaxed);

    // B (download rail): only preface should go from ULS->ASG.
    assert_eq!(b_c2s, 22);
    // B should carry echoed payload back.
    assert_eq!(b_s2c as usize, payload.len());

    // C (upload rail): preface + payload goes from ULS->ASG.
    assert_eq!(c_c2s as usize, 22 + payload.len());
    // C should not carry echoed payload.
    assert_eq!(c_s2c, 0);

    // Cleanup background tasks.
    for ep in asg_eps {
        ep.join.abort();
    }
    for ep in uls_eps {
        ep.join.abort();
    }
    b_fwd.abort();
    c_fwd.abort();

    Ok(())
}
