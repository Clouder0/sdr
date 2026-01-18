use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use socket2::{SockRef, TcpKeepalive};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{interval, timeout};

use crate::config::{AsgConfig, AsgEndpoint};
use crate::io::{copy_one_way, CopyOptions};
use crate::protocol::{ConnId, Preface, Role, PREFACE_LEN};

pub struct SpawnedEndpoint {
    pub listen: SocketAddr,
    pub join: JoinHandle<io::Result<()>>,
}

pub async fn spawn(cfg: AsgConfig) -> io::Result<Vec<SpawnedEndpoint>> {
    let mut out = Vec::with_capacity(cfg.endpoints.len());

    for ep in cfg.endpoints {
        let opts = cfg.options.clone();

        let AsgEndpoint {
            listen,
            upstream,
            allow_upload_from,
            allow_download_from,
        } = ep;

        let listener = TcpListener::bind(&listen).await?;
        let listen_addr = listener.local_addr()?;

        if !listen_addr.ip().is_loopback() && allow_upload_from.is_empty() && allow_download_from.is_empty() {
            log::warn!(
                "[asg] allowlists are empty for {}, this is an open relay risk; set allow_upload_from/allow_download_from or firewall",
                listen_addr
            );
        }

        let allow_upload_from = parse_allowlist(&allow_upload_from)?;
        let allow_download_from = parse_allowlist(&allow_download_from)?;

        let join = tokio::spawn(async move {
            let state = Arc::new(PortState::new(upstream, allow_upload_from, allow_download_from, opts));
            serve_endpoint(listener, state).await
        });

        out.push(SpawnedEndpoint {
            listen: listen_addr,
            join,
        });
    }

    Ok(out)
}

pub async fn run(cfg: AsgConfig) -> io::Result<()> {
    let endpoints = spawn(cfg).await?;

    for ep in &endpoints {
        log::info!("[asg] listening on {}", ep.listen);
    }

    tokio::signal::ctrl_c().await.map_err(io::Error::other)?;

    for ep in endpoints {
        ep.join.abort();
    }

    Ok(())
}

fn parse_allowlist(raw: &[String]) -> io::Result<Vec<IpAddr>> {
    let mut out = Vec::with_capacity(raw.len());
    for s in raw {
        let ip = s
            .parse::<IpAddr>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid IP in allowlist: {s}")))?;
        out.push(ip);
    }
    Ok(out)
}

fn set_keepalive(stream: &TcpStream, keepalive_secs: u64) {
    if keepalive_secs == 0 {
        return;
    }

    // Keepalive helps long-lived tunnels survive NATs and idle time.
    let secs = Duration::from_secs(keepalive_secs);
    let keepalive = TcpKeepalive::new().with_time(secs).with_interval(secs);
    let _ = SockRef::from(stream).set_tcp_keepalive(&keepalive);
}

struct Pending {
    upload: Option<TcpStream>,
    download: Option<TcpStream>,
    created_at: Instant,
}

struct PortState {
    upstream: Arc<str>,
    allow_upload_from: Vec<IpAddr>,
    allow_download_from: Vec<IpAddr>,

    opts: crate::config::CommonOptions,
    pending: Mutex<HashMap<ConnId, Pending>>,
}

impl PortState {
    fn new(
        upstream: String,
        allow_upload_from: Vec<IpAddr>,
        allow_download_from: Vec<IpAddr>,
        opts: crate::config::CommonOptions,
    ) -> Self {
        Self {
            upstream: Arc::from(upstream),
            allow_upload_from,
            allow_download_from,
            opts,
            pending: Mutex::new(HashMap::new()),
        }
    }
}

async fn cleanup_once(state: &PortState) {
    let now = Instant::now();
    let timeout_dur = Duration::from_millis(state.opts.pairing_timeout_ms);

    let mut map = state.pending.lock().await;
    map.retain(|_, v| now.duration_since(v.created_at) <= timeout_dur);
}

async fn serve_endpoint(listener: TcpListener, state: Arc<PortState>) -> io::Result<()> {
    log::info!("[asg] {} -> {}", listener.local_addr()?, state.upstream);

    let mut cleanup_interval = interval(Duration::from_millis(500));

    loop {
        tokio::select! {
            _ = cleanup_interval.tick() => {
                cleanup_once(&state).await;
            }
            res = listener.accept() => {
                let (stream, peer) = res?;

                if state.opts.tcp_nodelay {
                    let _ = stream.set_nodelay(true);
                }
                set_keepalive(&stream, state.opts.tcp_keepalive_secs);

                let st = state.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_half(stream, peer.ip(), st).await {
                        log::debug!("[asg] {} half ended: {}", peer, e);
                    }
                });
            }
        }
    }
}

fn ip_allowed(ip: IpAddr, allow: &[IpAddr]) -> bool {
    allow.is_empty() || allow.contains(&ip)
}

async fn handle_half(stream: TcpStream, peer_ip: IpAddr, state: Arc<PortState>) -> io::Result<()> {
    let mut stream = stream;

    // Read SDR preface.
    let mut buf = [0u8; PREFACE_LEN];
    let preface_timeout = Duration::from_millis(state.opts.preface_timeout_ms);
    timeout(preface_timeout, stream.read_exact(&mut buf)).await??;

    let preface = Preface::decode(&buf).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad preface"))?;

    // Basic allowlist.
    match preface.role {
        Role::Upload => {
            if !ip_allowed(peer_ip, &state.allow_upload_from) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "upload source not allowed"));
            }
        }
        Role::Download => {
            if !ip_allowed(peer_ip, &state.allow_download_from) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "download source not allowed"));
            }
        }
    }

    let maybe_pair = {
        let mut map = state.pending.lock().await;
        let entry = map.entry(preface.conn_id).or_insert_with(|| Pending {
            upload: None,
            download: None,
            created_at: Instant::now(),
        });

        match preface.role {
            Role::Upload => {
                if entry.upload.is_some() {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "duplicate upload half"));
                }
                entry.upload = Some(stream);
            }
            Role::Download => {
                if entry.download.is_some() {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "duplicate download half"));
                }
                entry.download = Some(stream);
            }
        }

        if entry.upload.is_some() && entry.download.is_some() {
            map.remove(&preface.conn_id)
        } else {
            None
        }
    };

    if let Some(mut pending) = maybe_pair {
        let upload = pending.upload.take().unwrap();
        let download = pending.download.take().unwrap();
        let st = state.clone();
        tokio::spawn(async move {
            if let Err(e) = run_session(upload, download, st).await {
                log::debug!("[asg] session ended: {}", e);
            }
        });
    }

    Ok(())
}

async fn run_session(upload: TcpStream, download: TcpStream, state: Arc<PortState>) -> io::Result<()> {
    let connect_timeout = Duration::from_millis(state.opts.connect_timeout_ms);
    let proxy = timeout(connect_timeout, TcpStream::connect(state.upstream.as_ref())).await??;

    if state.opts.tcp_nodelay {
        let _ = proxy.set_nodelay(true);
        let _ = upload.set_nodelay(true);
        let _ = download.set_nodelay(true);
    }

    let keepalive_secs = state.opts.tcp_keepalive_secs;
    set_keepalive(&proxy, keepalive_secs);
    set_keepalive(&upload, keepalive_secs);
    set_keepalive(&download, keepalive_secs);

    let (u_r, _u_w) = upload.into_split();
    let (_d_r, d_w) = download.into_split();
    let (p_r, p_w) = proxy.into_split();

    let copy_opts = CopyOptions {
        buf_size: state.opts.copy_buf_size,
        brutal_shutdown: state.opts.brutal_shutdown,
        enable_zero_copy: state.opts.enable_zero_copy,
    };

    let mut upload_task = tokio::spawn(copy_one_way(u_r, p_w, copy_opts));
    let mut download_task = tokio::spawn(copy_one_way(p_r, d_w, copy_opts));

    if state.opts.brutal_shutdown {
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
