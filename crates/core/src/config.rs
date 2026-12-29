//! Runtime configuration from environment variables.
//!
//! - `MANUALHIVE_DATA`: data directory (default `./data`)
//! - `MANUALHIVE_PORT`: TCP port (default `8080`; `0` picks a free port)
//! - `MANUALHIVE_BIND`: bind address (default `0.0.0.0`)
//! - `MANUALHIVE_COOKIE_SECURE`: `auto` (default: Secure when the request came
//!   over HTTPS, directly or per `X-Forwarded-Proto`), `true` or `false`
//! - `MANUALHIVE_TRUSTED_PROXIES`: comma-separated IPs or CIDR ranges of reverse
//!   proxies (e.g. `172.30.32.2` for Home Assistant Ingress). Only for requests
//!   whose peer is in this list is the client IP taken from `X-Forwarded-For`
//!   (for login rate limiting). Default: empty, proxy headers are not trusted.
//! - `MANUALHIVE_MAX_UPLOAD_MB`: largest accepted upload request in MiB
//!   (default 512)
//! - `MANUALHIVE_INGEST_WORKERS`: ingest worker threads (default 2, 1..=64)
//! - `MANUALHIVE_MAX_PAGES`: most pages processed per document (default 5000)
//! - `MANUALHIVE_EXPORT_HOURS`: hours between scheduled open-anywhere exports
//!   (default 24, i.e. nightly; 0 turns the schedule off)
//! - `MANUALHIVE_WATCH_DIR`: the watch folder for automatic imports (default
//!   `<data>/inbox-drop`); when set, the admin setting cannot change it
//! - `MANUALHIVE_SANITIZE_CHILDREN`: web-page snapshot sanitiser processes
//!   that may run at once (default 2, 1..=8)
//! - `MANUALHIVE_SANITIZE_MEMORY_MB`: memory limit of one sanitiser process
//!   in MiB (default 512, 192..=4096)
//! - `MANUALHIVE_RENDER_CONCURRENCY`: page images (PDFium bitmaps) rendered
//!   at once (default 2, 1..=8)
//!
//! - `MANUALHIVE_MCP_NETWORKS`: comma-separated IPs or CIDR ranges whose
//!   direct peers may use `/mcp` even while the admin switch is off, with
//!   the Home Assistant app's own discovery token only (trusted proxies
//!   never count): the app sets Home Assistant Core's address here
//!   (default: empty, `/mcp` follows the admin switch only)
//! - `MANUALHIVE_HA_MCP_DISCOVERY`: `true` inside the Home Assistant app
//!   (option `assist_discovery`): publish the MCP server to Home Assistant
//!   through the Supervisor's discovery (default `false`)
//! - `MANUALHIVE_HA_MCP_URL`: the MCP address published that way (the app's
//!   internal host name, e.g. `http://local-manualhive:8099/mcp`)
//!
//! - `MANUALHIVE_RECALL_CPSC_URL`, `MANUALHIVE_RECALL_SAFETY_GATE_URL`: other
//!   addresses for the recall check's two sources (a mirror; tests use local
//!   fake servers). Default: the official CPSC recall service and the Safety
//!   Gate weekly report downloads. The outbound address rules still apply.
//!
//! For 1–2 GB boards, `MANUALHIVE_INGEST_WORKERS=1` (one OCR/tesseract run at
//! a time), `MANUALHIVE_SANITIZE_CHILDREN=1`,
//! `MANUALHIVE_SANITIZE_MEMORY_MB=256` and `MANUALHIVE_RENDER_CONCURRENCY=1`
//! keep peaks low (the DietPi installer writes these when RAM < 2 GB).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

pub const ENV_DATA: &str = "MANUALHIVE_DATA";
pub const ENV_PORT: &str = "MANUALHIVE_PORT";
pub const ENV_BIND: &str = "MANUALHIVE_BIND";
pub const ENV_COOKIE_SECURE: &str = "MANUALHIVE_COOKIE_SECURE";
pub const ENV_TRUSTED_PROXIES: &str = "MANUALHIVE_TRUSTED_PROXIES";
pub const ENV_MAX_UPLOAD_MB: &str = "MANUALHIVE_MAX_UPLOAD_MB";
pub const ENV_INGEST_WORKERS: &str = "MANUALHIVE_INGEST_WORKERS";
pub const ENV_MAX_PAGES: &str = "MANUALHIVE_MAX_PAGES";
pub const ENV_EXPORT_HOURS: &str = "MANUALHIVE_EXPORT_HOURS";
pub const ENV_WATCH_DIR: &str = "MANUALHIVE_WATCH_DIR";
pub const ENV_SANITIZE_CHILDREN: &str = "MANUALHIVE_SANITIZE_CHILDREN";
pub const ENV_SANITIZE_MEMORY_MB: &str = "MANUALHIVE_SANITIZE_MEMORY_MB";
pub const ENV_RENDER_CONCURRENCY: &str = "MANUALHIVE_RENDER_CONCURRENCY";
pub const ENV_MCP_NETWORKS: &str = "MANUALHIVE_MCP_NETWORKS";
pub const ENV_HA_MCP_DISCOVERY: &str = "MANUALHIVE_HA_MCP_DISCOVERY";
pub const ENV_HA_MCP_URL: &str = "MANUALHIVE_HA_MCP_URL";
pub const ENV_RECALL_CPSC_URL: &str = "MANUALHIVE_RECALL_CPSC_URL";
pub const ENV_RECALL_SAFETY_GATE_URL: &str = "MANUALHIVE_RECALL_SAFETY_GATE_URL";

pub const DEFAULT_DATA_DIR: &str = "./data";
pub const DEFAULT_PORT: u16 = 8080;
pub const DEFAULT_BIND: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
/// Default upload limit per request (bytes).
pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 512 * MIB;
const MIB: u64 = 1024 * 1024;
pub const DEFAULT_INGEST_WORKERS: usize = 2;
pub const DEFAULT_MAX_PAGES: usize = 5000;
pub const DEFAULT_EXPORT_HOURS: u64 = 24;
/// Snapshot sanitiser processes that may run at once.
pub const DEFAULT_SANITIZE_CHILDREN: usize = 2;
/// Memory (address space) limit of one sanitiser process.
pub const DEFAULT_SANITIZE_MEMORY_BYTES: u64 = 512 * MIB;
/// Smallest sanitiser memory limit accepted: below this the child cannot
/// even map its own binary and libraries reliably.
pub const MIN_SANITIZE_MEMORY_MB: u64 = 192;
/// Page renders (PDFium bitmaps) at once.
pub const DEFAULT_RENDER_CONCURRENCY: usize = 2;

/// Database file name inside the data directory.
pub const DB_FILE: &str = "manualhive.db";
/// Content-addressed store directory inside the data directory.
pub const STORE_DIR: &str = "store";
/// Temporary directory (uploads in progress) inside the data directory.
pub const TMP_DIR: &str = "tmp";
/// Derived files that must survive (PDFs wrapped around uploaded images).
pub const DERIVED_DIR: &str = "derived";
/// Disposable cache (thumbnails); safe to delete at any time.
pub const CACHE_DIR: &str = "cache";
/// Generated readable mirror of the library.
pub const LIBRARY_DIR: &str = "library";
/// Generated open-anywhere static export.
pub const EXPORT_DIR: &str = "export";
/// Default watch folder inside the data directory.
pub const WATCH_DIR: &str = "inbox-drop";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub data_dir: PathBuf,
    pub port: u16,
    pub bind: IpAddr,
    pub cookie_secure: CookieSecure,
    /// Reverse proxies whose `X-Forwarded-For` is believed (empty: none).
    pub trusted_proxies: Vec<IpNet>,
    /// Largest accepted upload request body (bytes).
    pub max_upload_bytes: u64,
    /// Ingest worker threads.
    pub ingest_workers: usize,
    /// Most pages processed per document.
    pub max_pages: usize,
    /// Hours between scheduled exports (0: no schedule).
    pub export_hours: u64,
    /// Watch folder fixed by `MANUALHIVE_WATCH_DIR` (`None`: the admin
    /// setting, else [`Config::default_watch_dir`]).
    pub watch_dir: Option<PathBuf>,
    /// Snapshot sanitiser processes at once.
    pub sanitize_children: usize,
    /// Memory limit of one sanitiser process (bytes).
    pub sanitize_memory_bytes: u64,
    /// Page renders at once.
    pub render_concurrency: usize,
    /// Direct peers that may use `/mcp` (with a token) while the admin
    /// switch is off: the Home Assistant app's internal network.
    pub mcp_networks: Vec<IpNet>,
    /// Publish the MCP server to Home Assistant (Supervisor discovery).
    pub ha_mcp_discovery: bool,
    /// The address published to Home Assistant.
    pub ha_mcp_url: Option<String>,
    /// Another address for the CPSC recall service.
    pub recall_cpsc_url: Option<String>,
    /// Another base address for the Safety Gate downloads.
    pub recall_safety_gate_url: Option<String>,
}

/// An IP network (`10.0.0.0/8`, `fd00::/8`, or a single address).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    /// Parses `ip` or `ip/prefix`; IPv4-mapped IPv6 addresses count as IPv4
    /// (`::ffff:192.168.0.0/112` is `192.168.0.0/16`).
    pub fn parse(s: &str) -> Option<IpNet> {
        let s = s.trim();
        let (ip, prefix) = match s.split_once('/') {
            Some((ip, p)) => (ip, Some(p.parse::<u8>().ok()?)),
            None => (s, None),
        };
        let given = ip.parse::<IpAddr>().ok()?;
        let addr = given.to_canonical();
        let prefix = match (given, prefix) {
            // A mapped address: its prefix counts the 96 bits of the
            // `::ffff:0:0/96` frame.
            (IpAddr::V6(_), Some(p)) if addr.is_ipv4() => p.checked_sub(96)?,
            _ => prefix.unwrap_or(if addr.is_ipv4() { 32 } else { 128 }),
        };
        let max = if addr.is_ipv4() { 32 } else { 128 };
        (prefix <= max).then_some(IpNet { addr, prefix })
    }

    /// The address as given (host bits are not cleared).
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The prefix length (32 or 128 for a single address).
    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// Whether every address of `self` lies in `other`.
    pub fn within(&self, other: &IpNet) -> bool {
        self.addr.is_ipv4() == other.addr.is_ipv4()
            && self.prefix >= other.prefix
            && other.contains(self.addr)
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let bits = |a: u128, max: u32| {
            let shift = max - u32::from(self.prefix);
            if shift >= 128 { 0 } else { a >> shift }
        };
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(n), IpAddr::V4(ip)) => {
                bits(u128::from(u32::from(n)), 32) == bits(u128::from(u32::from(ip)), 32)
            }
            (IpAddr::V6(n), IpAddr::V6(ip)) => {
                bits(u128::from(n), 128) == bits(u128::from(ip), 128)
            }
            _ => false,
        }
    }
}

impl fmt::Display for IpNet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// Whether session cookies carry the `Secure` attribute.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CookieSecure {
    /// Secure when the request arrived over HTTPS (plain-HTTP LAN installs work).
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    InvalidPort(String),
    InvalidBind(String),
    InvalidCookieSecure(String),
    InvalidTrustedProxy(String),
    InvalidMaxUpload(String),
    InvalidIngestWorkers(String),
    InvalidMaxPages(String),
    InvalidExportHours(String),
    InvalidSanitizeChildren(String),
    InvalidSanitizeMemory(String),
    InvalidRenderConcurrency(String),
    InvalidMcpNetwork(String),
    InvalidHaMcpDiscovery(String),
    InvalidHaMcpUrl(String),
    InvalidRecallUrl(&'static str, String),
    EmptyDataDir,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::InvalidPort(v) => write!(f, "{ENV_PORT}: invalid port {v:?}"),
            ConfigError::InvalidBind(v) => write!(f, "{ENV_BIND}: invalid IP address {v:?}"),
            ConfigError::InvalidCookieSecure(v) => {
                write!(
                    f,
                    "{ENV_COOKIE_SECURE}: expected auto, true or false, got {v:?}"
                )
            }
            ConfigError::InvalidTrustedProxy(v) => write!(
                f,
                "{ENV_TRUSTED_PROXIES}: invalid IP address or CIDR range {v:?}"
            ),
            ConfigError::InvalidMaxUpload(v) => write!(
                f,
                "{ENV_MAX_UPLOAD_MB}: expected a whole number of MiB (1..=1048576), got {v:?}"
            ),
            ConfigError::InvalidIngestWorkers(v) => write!(
                f,
                "{ENV_INGEST_WORKERS}: expected a number of threads (1..=64), got {v:?}"
            ),
            ConfigError::InvalidMaxPages(v) => write!(
                f,
                "{ENV_MAX_PAGES}: expected a page count (1..=100000), got {v:?}"
            ),
            ConfigError::InvalidExportHours(v) => write!(
                f,
                "{ENV_EXPORT_HOURS}: expected hours between exports (0..=8760, 0 = off), got {v:?}"
            ),
            ConfigError::InvalidSanitizeChildren(v) => write!(
                f,
                "{ENV_SANITIZE_CHILDREN}: expected a number of processes (1..=8), got {v:?}"
            ),
            ConfigError::InvalidSanitizeMemory(v) => write!(
                f,
                "{ENV_SANITIZE_MEMORY_MB}: expected MiB ({MIN_SANITIZE_MEMORY_MB}..=4096), got {v:?}"
            ),
            ConfigError::InvalidRenderConcurrency(v) => write!(
                f,
                "{ENV_RENDER_CONCURRENCY}: expected a number of renders (1..=8), got {v:?}"
            ),
            ConfigError::InvalidMcpNetwork(v) => write!(
                f,
                "{ENV_MCP_NETWORKS}: invalid IP address or CIDR range {v:?}"
            ),
            ConfigError::InvalidHaMcpDiscovery(v) => {
                write!(
                    f,
                    "{ENV_HA_MCP_DISCOVERY}: expected true or false, got {v:?}"
                )
            }
            ConfigError::InvalidHaMcpUrl(v) => write!(
                f,
                "{ENV_HA_MCP_URL}: expected an http:// or https:// address ending in /mcp, got {v:?}"
            ),
            ConfigError::InvalidRecallUrl(key, v) => {
                write!(
                    f,
                    "{key}: expected an http:// or https:// address, got {v:?}"
                )
            }
            ConfigError::EmptyDataDir => write!(f, "{ENV_DATA}: must not be empty"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl Default for Config {
    fn default() -> Self {
        Config {
            data_dir: PathBuf::from(DEFAULT_DATA_DIR),
            port: DEFAULT_PORT,
            bind: DEFAULT_BIND,
            cookie_secure: CookieSecure::Auto,
            trusted_proxies: Vec::new(),
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            ingest_workers: DEFAULT_INGEST_WORKERS,
            max_pages: DEFAULT_MAX_PAGES,
            export_hours: DEFAULT_EXPORT_HOURS,
            watch_dir: None,
            sanitize_children: DEFAULT_SANITIZE_CHILDREN,
            sanitize_memory_bytes: DEFAULT_SANITIZE_MEMORY_BYTES,
            render_concurrency: DEFAULT_RENDER_CONCURRENCY,
            mcp_networks: Vec::new(),
            ha_mcp_discovery: false,
            ha_mcp_url: None,
            recall_cpsc_url: None,
            recall_safety_gate_url: None,
        }
    }
}

impl Config {
    /// Reads the configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Reads the configuration through `lookup` (testable without touching the
    /// process environment). Empty values count as unset, except for the data dir.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let mut cfg = Config::default();
        if let Some(dir) = lookup(ENV_DATA) {
            if dir.trim().is_empty() {
                return Err(ConfigError::EmptyDataDir);
            }
            cfg.data_dir = PathBuf::from(dir);
        }
        if let Some(port) = lookup(ENV_PORT).filter(|v| !v.trim().is_empty()) {
            cfg.port = port
                .trim()
                .parse()
                .map_err(|_| ConfigError::InvalidPort(port.clone()))?;
        }
        if let Some(bind) = lookup(ENV_BIND).filter(|v| !v.trim().is_empty()) {
            cfg.bind = bind
                .trim()
                .parse()
                .map_err(|_| ConfigError::InvalidBind(bind.clone()))?;
        }
        if let Some(v) = lookup(ENV_COOKIE_SECURE).filter(|v| !v.trim().is_empty()) {
            cfg.cookie_secure = match v.trim().to_ascii_lowercase().as_str() {
                "auto" => CookieSecure::Auto,
                "true" | "1" | "yes" | "on" => CookieSecure::Always,
                "false" | "0" | "no" | "off" => CookieSecure::Never,
                _ => return Err(ConfigError::InvalidCookieSecure(v.clone())),
            };
        }
        if let Some(v) = lookup(ENV_TRUSTED_PROXIES) {
            cfg.trusted_proxies = v
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| IpNet::parse(p).ok_or_else(|| ConfigError::InvalidTrustedProxy(p.into())))
                .collect::<Result<_, _>>()?;
        }
        if let Some(v) = lookup(ENV_MAX_UPLOAD_MB).filter(|v| !v.trim().is_empty()) {
            let mb: u64 = v
                .trim()
                .parse()
                .ok()
                .filter(|mb| (1..=1024 * 1024).contains(mb))
                .ok_or_else(|| ConfigError::InvalidMaxUpload(v.clone()))?;
            cfg.max_upload_bytes = mb * MIB;
        }
        if let Some(v) = lookup(ENV_INGEST_WORKERS).filter(|v| !v.trim().is_empty()) {
            cfg.ingest_workers = v
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=64).contains(n))
                .ok_or_else(|| ConfigError::InvalidIngestWorkers(v.clone()))?;
        }
        if let Some(v) = lookup(ENV_MAX_PAGES).filter(|v| !v.trim().is_empty()) {
            cfg.max_pages = v
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=100_000).contains(n))
                .ok_or_else(|| ConfigError::InvalidMaxPages(v.clone()))?;
        }
        if let Some(v) = lookup(ENV_EXPORT_HOURS).filter(|v| !v.trim().is_empty()) {
            cfg.export_hours = v
                .trim()
                .parse()
                .ok()
                .filter(|n| *n <= 8760)
                .ok_or_else(|| ConfigError::InvalidExportHours(v.clone()))?;
        }
        if let Some(v) = lookup(ENV_WATCH_DIR).filter(|v| !v.trim().is_empty()) {
            cfg.watch_dir = Some(PathBuf::from(v.trim()));
        }
        if let Some(v) = lookup(ENV_SANITIZE_CHILDREN).filter(|v| !v.trim().is_empty()) {
            cfg.sanitize_children = v
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=8).contains(n))
                .ok_or_else(|| ConfigError::InvalidSanitizeChildren(v.clone()))?;
        }
        if let Some(v) = lookup(ENV_SANITIZE_MEMORY_MB).filter(|v| !v.trim().is_empty()) {
            let mb: u64 = v
                .trim()
                .parse()
                .ok()
                .filter(|mb| (MIN_SANITIZE_MEMORY_MB..=4096).contains(mb))
                .ok_or_else(|| ConfigError::InvalidSanitizeMemory(v.clone()))?;
            cfg.sanitize_memory_bytes = mb * MIB;
        }
        if let Some(v) = lookup(ENV_RENDER_CONCURRENCY).filter(|v| !v.trim().is_empty()) {
            cfg.render_concurrency = v
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=8).contains(n))
                .ok_or_else(|| ConfigError::InvalidRenderConcurrency(v.clone()))?;
        }
        if let Some(v) = lookup(ENV_MCP_NETWORKS) {
            cfg.mcp_networks = v
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| IpNet::parse(p).ok_or_else(|| ConfigError::InvalidMcpNetwork(p.into())))
                .collect::<Result<_, _>>()?;
        }
        if let Some(v) = lookup(ENV_HA_MCP_DISCOVERY).filter(|v| !v.trim().is_empty()) {
            cfg.ha_mcp_discovery = match v.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => true,
                "false" | "0" | "no" | "off" => false,
                _ => return Err(ConfigError::InvalidHaMcpDiscovery(v.clone())),
            };
        }
        if let Some(v) = lookup(ENV_HA_MCP_URL).filter(|v| !v.trim().is_empty()) {
            let v = v.trim();
            let ok = (v.starts_with("http://") || v.starts_with("https://"))
                && v.ends_with("/mcp")
                && !v.contains(char::is_whitespace);
            if !ok {
                return Err(ConfigError::InvalidHaMcpUrl(v.to_owned()));
            }
            cfg.ha_mcp_url = Some(v.to_owned());
        }
        for (key, slot) in [
            (ENV_RECALL_CPSC_URL, &mut cfg.recall_cpsc_url),
            (ENV_RECALL_SAFETY_GATE_URL, &mut cfg.recall_safety_gate_url),
        ] {
            if let Some(v) = lookup(key).filter(|v| !v.trim().is_empty()) {
                let v = v.trim();
                let ok = url::Url::parse(v)
                    .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host());
                if !ok {
                    return Err(ConfigError::InvalidRecallUrl(key, v.to_owned()));
                }
                *slot = Some(v.to_owned());
            }
        }
        Ok(cfg)
    }

    /// The watch folder when neither `MANUALHIVE_WATCH_DIR` nor the admin
    /// setting names one (`<data>/inbox-drop`).
    pub fn default_watch_dir(&self) -> PathBuf {
        self.data_dir.join(WATCH_DIR)
    }

    pub fn socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.bind, self.port)
    }

    /// Content-addressed file store (`<data>/store`).
    pub fn store_dir(&self) -> PathBuf {
        self.data_dir.join(STORE_DIR)
    }

    /// Scratch space for uploads in progress (`<data>/tmp`); same file system
    /// as the store, so finished files are moved in with an atomic rename.
    pub fn tmp_dir(&self) -> PathBuf {
        self.data_dir.join(TMP_DIR)
    }

    /// Derived files kept with the library (`<data>/derived`).
    pub fn derived_dir(&self) -> PathBuf {
        self.data_dir.join(DERIVED_DIR)
    }

    /// Disposable cache (`<data>/cache`).
    pub fn cache_dir(&self) -> PathBuf {
        self.data_dir.join(CACHE_DIR)
    }

    /// Readable mirror (`<data>/library`).
    pub fn library_dir(&self) -> PathBuf {
        self.data_dir.join(LIBRARY_DIR)
    }

    /// Open-anywhere export (`<data>/export`).
    pub fn export_dir(&self) -> PathBuf {
        self.data_dir.join(EXPORT_DIR)
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join(DB_FILE)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn defaults_when_unset() {
        let cfg = Config::from_lookup(lookup(&[])).unwrap();
        assert_eq!(cfg.data_dir, PathBuf::from("./data"));
        assert_eq!(cfg.port, 8080);
        assert_eq!(cfg.bind, DEFAULT_BIND);
        assert_eq!(cfg.cookie_secure, CookieSecure::Auto);
        assert!(cfg.trusted_proxies.is_empty());
        assert_eq!(cfg.max_upload_bytes, DEFAULT_MAX_UPLOAD_BYTES);
        assert_eq!(cfg.export_hours, 24);
        assert_eq!(cfg.sanitize_children, 2);
        assert_eq!(cfg.sanitize_memory_bytes, 512 * 1024 * 1024);
        assert_eq!(cfg.render_concurrency, 2);
        assert!(Config::from_lookup(lookup(&[(ENV_EXPORT_HOURS, "8761")])).is_err());
        assert!(Config::from_lookup(lookup(&[(ENV_EXPORT_HOURS, "-1")])).is_err());
        assert_eq!(cfg.db_path(), PathBuf::from("./data/manualhive.db"));
    }

    #[test]
    fn reads_values() {
        let cfg = Config::from_lookup(lookup(&[
            (ENV_DATA, "/srv/mh"),
            (ENV_PORT, " 9000 "),
            (ENV_BIND, "127.0.0.1"),
            (ENV_COOKIE_SECURE, "True"),
            (ENV_TRUSTED_PROXIES, " 172.30.32.2, 10.0.0.0/8 ,fd00::/8"),
            (ENV_MAX_UPLOAD_MB, "64"),
            (ENV_INGEST_WORKERS, "4"),
            (ENV_MAX_PAGES, "100"),
            (ENV_EXPORT_HOURS, "0"),
            (ENV_SANITIZE_CHILDREN, "1"),
            (ENV_SANITIZE_MEMORY_MB, " 256 "),
            (ENV_RENDER_CONCURRENCY, "1"),
        ]))
        .unwrap();
        assert_eq!(cfg.sanitize_children, 1);
        assert_eq!(cfg.sanitize_memory_bytes, 256 * 1024 * 1024);
        assert_eq!(cfg.render_concurrency, 1);
        assert_eq!(cfg.export_hours, 0);
        assert_eq!(cfg.library_dir(), PathBuf::from("/srv/mh/library"));
        assert_eq!(cfg.export_dir(), PathBuf::from("/srv/mh/export"));
        assert_eq!(cfg.ingest_workers, 4);
        assert_eq!(cfg.max_pages, 100);
        assert_eq!(cfg.cache_dir(), PathBuf::from("/srv/mh/cache"));
        assert_eq!(cfg.derived_dir(), PathBuf::from("/srv/mh/derived"));
        assert_eq!(cfg.max_upload_bytes, 64 * 1024 * 1024);
        assert_eq!(cfg.trusted_proxies.len(), 3);
        assert_eq!(cfg.trusted_proxies[0].to_string(), "172.30.32.2/32");
        assert_eq!(cfg.cookie_secure, CookieSecure::Always);
        assert_eq!(cfg.data_dir, PathBuf::from("/srv/mh"));
        assert_eq!(cfg.socket_addr().to_string(), "127.0.0.1:9000");
    }

    #[test]
    fn ip_networks() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let n = IpNet::parse("10.1.0.0/16").unwrap();
        assert!(n.contains(ip("10.1.200.3")));
        assert!(n.contains(ip("::ffff:10.1.0.1")), "IPv4-mapped");
        assert!(!n.contains(ip("10.2.0.1")));
        assert!(!n.contains(ip("fd00::1")));
        let single = IpNet::parse("172.30.32.2").unwrap();
        assert!(single.contains(ip("172.30.32.2")));
        assert!(!single.contains(ip("172.30.32.3")));
        let all = IpNet::parse("0.0.0.0/0").unwrap();
        assert!(all.contains(ip("8.8.8.8")));
        let v6 = IpNet::parse("fd00::/8").unwrap();
        assert!(v6.contains(ip("fdab::1")));
        assert!(!v6.contains(ip("fe80::1")));
        assert!(IpNet::parse("::/0").unwrap().contains(ip("2001:db8::1")));
        assert_eq!(IpNet::parse("1.2.3.4/x"), None);
        // IPv4-mapped IPv6 networks are IPv4 networks.
        let mapped = IpNet::parse("::ffff:192.168.0.0/112").unwrap();
        assert_eq!(mapped.to_string(), "192.168.0.0/16");
        assert!(mapped.contains(ip("::ffff:192.168.7.1")));
        assert!(mapped.contains(ip("192.168.7.1")));
        assert_eq!(
            IpNet::parse("::ffff:10.0.0.1").unwrap().to_string(),
            "10.0.0.1/32"
        );
        assert_eq!(IpNet::parse("::ffff:10.0.0.0/64"), None);
        assert!(
            IpNet::parse("192.168.1.0/24")
                .unwrap()
                .within(&IpNet::parse("192.168.0.0/16").unwrap())
        );
        assert!(
            !IpNet::parse("192.0.0.0/8")
                .unwrap()
                .within(&IpNet::parse("192.168.0.0/16").unwrap())
        );
    }

    #[test]
    fn empty_port_uses_default() {
        let cfg = Config::from_lookup(lookup(&[(ENV_PORT, "")])).unwrap();
        assert_eq!(cfg.port, DEFAULT_PORT);
    }

    #[test]
    fn rejects_invalid_values() {
        assert_eq!(
            Config::from_lookup(lookup(&[(ENV_PORT, "70000")])),
            Err(ConfigError::InvalidPort("70000".into()))
        );
        assert_eq!(
            Config::from_lookup(lookup(&[(ENV_BIND, "localhost")])),
            Err(ConfigError::InvalidBind("localhost".into()))
        );
        assert_eq!(
            Config::from_lookup(lookup(&[(ENV_COOKIE_SECURE, "sometimes")])),
            Err(ConfigError::InvalidCookieSecure("sometimes".into()))
        );
        assert_eq!(
            Config::from_lookup(lookup(&[(ENV_TRUSTED_PROXIES, "10.0.0.0/33")])),
            Err(ConfigError::InvalidTrustedProxy("10.0.0.0/33".into()))
        );
        assert_eq!(
            Config::from_lookup(lookup(&[(ENV_TRUSTED_PROXIES, "proxy.local")])),
            Err(ConfigError::InvalidTrustedProxy("proxy.local".into()))
        );
        for bad in ["0", "-5", "1.5", "lots"] {
            assert_eq!(
                Config::from_lookup(lookup(&[(ENV_MAX_UPLOAD_MB, bad)])),
                Err(ConfigError::InvalidMaxUpload(bad.into()))
            );
        }
        for bad in ["0", "65", "x"] {
            assert_eq!(
                Config::from_lookup(lookup(&[(ENV_INGEST_WORKERS, bad)])),
                Err(ConfigError::InvalidIngestWorkers(bad.into()))
            );
        }
        for bad in ["0", "100001", "-1", "x"] {
            assert_eq!(
                Config::from_lookup(lookup(&[(ENV_MAX_PAGES, bad)])),
                Err(ConfigError::InvalidMaxPages(bad.into()))
            );
        }
        for good in ["1", "65", "100000"] {
            let cfg = Config::from_lookup(lookup(&[(ENV_MAX_PAGES, good)])).unwrap();
            assert_eq!(cfg.max_pages.to_string(), good);
        }
        assert_eq!(
            Config::from_lookup(lookup(&[(ENV_DATA, " ")])),
            Err(ConfigError::EmptyDataDir)
        );
        for bad in ["0", "9", "-1", "x"] {
            assert_eq!(
                Config::from_lookup(lookup(&[(ENV_SANITIZE_CHILDREN, bad)])),
                Err(ConfigError::InvalidSanitizeChildren(bad.into()))
            );
            assert_eq!(
                Config::from_lookup(lookup(&[(ENV_RENDER_CONCURRENCY, bad)])),
                Err(ConfigError::InvalidRenderConcurrency(bad.into()))
            );
        }
        for bad in ["0", "191", "4097", "256M", "x"] {
            assert_eq!(
                Config::from_lookup(lookup(&[(ENV_SANITIZE_MEMORY_MB, bad)])),
                Err(ConfigError::InvalidSanitizeMemory(bad.into()))
            );
        }
    }

    #[test]
    fn home_assistant_app_mcp_settings() {
        let cfg = Config::from_lookup(lookup(&[])).unwrap();
        assert!(cfg.mcp_networks.is_empty(), "nothing new is on by default");
        assert!(!cfg.ha_mcp_discovery);
        assert_eq!(cfg.ha_mcp_url, None);
        assert_eq!(cfg.recall_cpsc_url, None);
        let cfg =
            Config::from_lookup(lookup(&[(ENV_RECALL_CPSC_URL, "http://127.0.0.1:9/r")])).unwrap();
        assert_eq!(cfg.recall_cpsc_url.as_deref(), Some("http://127.0.0.1:9/r"));
        for bad in ["ftp://x/", "not a url", "file:///etc/passwd"] {
            assert!(matches!(
                Config::from_lookup(lookup(&[(ENV_RECALL_SAFETY_GATE_URL, bad)])),
                Err(ConfigError::InvalidRecallUrl(..))
            ));
        }
        let cfg = Config::from_lookup(lookup(&[
            (ENV_MCP_NETWORKS, "172.30.32.0/23, 10.1.2.3"),
            (ENV_HA_MCP_DISCOVERY, "true"),
            (ENV_HA_MCP_URL, "http://local-manualhive:8099/mcp"),
        ]))
        .unwrap();
        assert_eq!(cfg.mcp_networks.len(), 2);
        assert!(cfg.mcp_networks[0].contains("172.30.33.7".parse().unwrap()));
        assert!(cfg.ha_mcp_discovery);
        assert_eq!(
            cfg.ha_mcp_url.as_deref(),
            Some("http://local-manualhive:8099/mcp")
        );
        assert!(Config::from_lookup(lookup(&[(ENV_MCP_NETWORKS, "intranet")])).is_err());
        assert!(Config::from_lookup(lookup(&[(ENV_HA_MCP_DISCOVERY, "maybe")])).is_err());
        for bad in [
            "local-manualhive:8099/mcp",
            "http://x/api",
            "ftp://x/mcp",
            "http://a b/mcp",
        ] {
            assert_eq!(
                Config::from_lookup(lookup(&[(ENV_HA_MCP_URL, bad)])),
                Err(ConfigError::InvalidHaMcpUrl(bad.into()))
            );
        }
    }
}
