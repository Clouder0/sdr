use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct CommonOptions {
    /// TCP connect timeout in milliseconds.
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,

    /// Preface read/write timeout in milliseconds.
    #[serde(default = "default_preface_timeout_ms")]
    pub preface_timeout_ms: u64,

    /// Pairing timeout in milliseconds (ASG only).
    #[serde(default = "default_pairing_timeout_ms")]
    pub pairing_timeout_ms: u64,

    /// Copy buffer size for non-zero-copy fallback.
    #[serde(default = "default_copy_buf_size")]
    pub copy_buf_size: usize,

    /// Enable Linux splice-based zero-copy where supported.
    #[serde(default = "default_enable_zero_copy")]
    pub enable_zero_copy: bool,

    /// Close the whole session when either direction finishes.
    #[serde(default)]
    pub brutal_shutdown: bool,

    /// Set TCP_NODELAY on accepted and outbound sockets.
    #[serde(default = "default_tcp_nodelay")]
    pub tcp_nodelay: bool,

    /// Enable TCP keepalive (seconds). 0 disables.
    #[serde(default = "default_tcp_keepalive_secs")]
    pub tcp_keepalive_secs: u64,
}

fn default_connect_timeout_ms() -> u64 {
    5000
}

fn default_preface_timeout_ms() -> u64 {
    5000
}

fn default_pairing_timeout_ms() -> u64 {
    10_000
}

fn default_copy_buf_size() -> usize {
    64 * 1024
}

fn default_enable_zero_copy() -> bool {
    true
}

fn default_tcp_nodelay() -> bool {
    true
}

fn default_tcp_keepalive_secs() -> u64 {
    // Favor stability for long-lived tunnels (NAT-friendly). Set to 0 to disable.
    15
}

impl Default for CommonOptions {
    fn default() -> Self {
        Self {
            connect_timeout_ms: default_connect_timeout_ms(),
            preface_timeout_ms: default_preface_timeout_ms(),
            pairing_timeout_ms: default_pairing_timeout_ms(),
            copy_buf_size: default_copy_buf_size(),
            enable_zero_copy: default_enable_zero_copy(),
            brutal_shutdown: false,
            tcp_nodelay: default_tcp_nodelay(),
            tcp_keepalive_secs: default_tcp_keepalive_secs(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UlsEndpoint {
    /// Local listen address, e.g. "127.0.0.1:10000".
    pub listen_local: String,

    /// Upload rail peer (C), e.g. "C_IP:10000".
    pub upload_peer: String,

    /// Download rail peer (B), e.g. "B_IP:10000".
    pub download_peer: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UlsConfig {
    #[serde(default)]
    pub options: CommonOptions,

    pub endpoints: Vec<UlsEndpoint>,
}

impl UlsConfig {
    pub fn load_toml(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&content)?;
        Ok(cfg)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AsgEndpoint {
    /// Listen address on A, e.g. "0.0.0.0:10000".
    pub listen: String,

    /// Upstream proxy endpoint, e.g. "proxy1.example.com:443".
    pub upstream: String,

    /// Optional allowlist: only accept upload rail connections from these IPs.
    #[serde(default)]
    pub allow_upload_from: Vec<String>,

    /// Optional allowlist: only accept download rail connections from these IPs.
    #[serde(default)]
    pub allow_download_from: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AsgConfig {
    #[serde(default)]
    pub options: CommonOptions,

    pub endpoints: Vec<AsgEndpoint>,
}

impl AsgConfig {
    pub fn load_toml(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&content)?;
        Ok(cfg)
    }
}
