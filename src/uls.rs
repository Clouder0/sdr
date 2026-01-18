use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::config::{CommonOptions, UlsConfig, UlsEndpoint};
use crate::io::{copy_one_way, CopyOptions};
use crate::protocol::{ConnId, Preface, Role};

pub struct SpawnedEndpoint {
    pub listen: SocketAddr,
    pub join: JoinHandle<io::Result<()>>,
}

pub async fn spawn(cfg: UlsConfig) -> io::Result<Vec<SpawnedEndpoint>> {
    let mut out = Vec::with_capacity(cfg.endpoints.len());

    for ep in cfg.endpoints {
        let opts = cfg.options.clone();
        let listener = TcpListener::bind(&ep.listen_local).await?;
        let listen = listener.local_addr()?;

        let join = tokio::spawn(async move { serve_endpoint(listener, ep, opts).await });
        out.push(SpawnedEndpoint { listen, join });
    }

    Ok(out)
}

pub async fn run(cfg: UlsConfig) -> io::Result<()> {
    let endpoints = spawn(cfg).await?;

    for ep in &endpoints {
        log::info!("[uls] listening on {}", ep.listen);
    }

    tokio::signal::ctrl_c().await.map_err(io::Error::other)?;

    for ep in endpoints {
        ep.join.abort();
    }

    Ok(())
}

async fn serve_endpoint(listener: TcpListener, endpoint: UlsEndpoint, opts: CommonOptions) -> io::Result<()> {
    loop {
        let (local, peer) = listener.accept().await?;
        if opts.tcp_nodelay {
            let _ = local.set_nodelay(true);
        }
        set_keepalive(&local, &opts);

        let ep = endpoint.clone();
        let opts2 = opts.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_local(local, ep, opts2).await {
                log::debug!("[uls] {} session ended: {}", peer, e);
            }
        });
    }
}

fn set_keepalive(stream: &TcpStream, opts: &CommonOptions) {
    if opts.tcp_keepalive_secs == 0 {
        return;
    }

    // Keepalive helps long-lived tunnels survive NATs and idle time.
    let secs = Duration::from_secs(opts.tcp_keepalive_secs);
    let keepalive = TcpKeepalive::new().with_time(secs).with_interval(secs);
    let _ = SockRef::from(stream).set_tcp_keepalive(&keepalive);
}

async fn handle_local(local: TcpStream, endpoint: UlsEndpoint, opts: CommonOptions) -> io::Result<()> {
    let conn_id = ConnId::random();

    let connect_timeout = Duration::from_millis(opts.connect_timeout_ms);

    let upload = timeout(connect_timeout, TcpStream::connect(&endpoint.upload_peer)).await??;
    let download = timeout(connect_timeout, TcpStream::connect(&endpoint.download_peer)).await??;

    if opts.tcp_nodelay {
        let _ = upload.set_nodelay(true);
        let _ = download.set_nodelay(true);
    }
    set_keepalive(&upload, &opts);
    set_keepalive(&download, &opts);

    let (local_r, local_w) = local.into_split();

    let (_upload_r, mut upload_w) = upload.into_split();

    let (download_r, mut download_w) = download.into_split();

    let preface_timeout = Duration::from_millis(opts.preface_timeout_ms);

    let up = Preface {
        role: Role::Upload,
        conn_id,
    };
    let down = Preface {
        role: Role::Download,
        conn_id,
    };

    timeout(preface_timeout, upload_w.write_all(&up.encode())).await??;
    timeout(preface_timeout, download_w.write_all(&down.encode())).await??;

    // Close D write half; payload never goes from ULS->ASG on D rail.
    let _ = download_w.shutdown().await;
    drop(download_w);

    let copy_opts = CopyOptions {
        buf_size: opts.copy_buf_size,
        brutal_shutdown: opts.brutal_shutdown,
        enable_zero_copy: opts.enable_zero_copy,
    };

    let mut upload_task = tokio::spawn(copy_one_way(local_r, upload_w, copy_opts));
    let mut download_task = tokio::spawn(copy_one_way(download_r, local_w, copy_opts));

    if opts.brutal_shutdown {
        tokio::select! {
            r = &mut upload_task => {
                download_task.abort();
                r??;
            }
            r = &mut download_task => {
                upload_task.abort();
                r??;
            }
        }
        return Ok(());
    }

    let (a, b) = tokio::join!(upload_task, download_task);
    a??;
    b??;

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::protocol::PREFACE_LEN;

    #[test]
    fn preface_len_constant_matches() {
        assert_eq!(PREFACE_LEN, 22);
    }
}
