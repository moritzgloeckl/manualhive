//! `manualhive` — the Manual Hive server binary.

use std::path::PathBuf;
use std::process::ExitCode;

use manualhive_core::Config;
use manualhive_core::config::STORE_DIR;
use manualhive_db::Database;
use manualhive_search::{Search, SearchError};
use manualhive_server::ownership::{self, backup};
use manualhive_server::{AppState, assets};

const USAGE: &str = "Usage: manualhive [serve]
       manualhive migrate [--data <dir>]
       manualhive reindex [--data <dir>]
       manualhive backup [--data <dir>] [--out <file.zip>]
       manualhive restore <file.zip> [--data <dir>]
       manualhive export [--data <dir>]
       manualhive mirror [--data <dir>]
       manualhive health [--url <http://host:port>]
       manualhive admin reset-password <username> [--data <dir>]
       manualhive admin enable-password-login [--data <dir>]

Commands:
  serve        Run the HTTP server (default); migrates the database on start
  migrate      Create or upgrade the database in the data directory and exit
  reindex      Rebuild the search index from the database and exit (stop the
               server first; it owns the index while running)
  backup       Write a backup ZIP (database snapshot + stored files); safe
               while the server runs. Default output:
               ./manualhive-backup-<date>-<time>.zip
  restore      Restore a backup ZIP into an empty or new data directory and
               rebuild its search index (never overwrites a library)
  export       Write the open-anywhere static site to <data>/export
  mirror       Update the readable mirror in <data>/library
  health       Check that a server answers /api/health (exit 0 if healthy);
               default address from MANUALHIVE_BIND and MANUALHIVE_PORT.
               For container health checks (the image has no curl)
  admin reset-password <username>
               Recovery when nobody can sign in: give the user a new random
               password (printed once), enable the account and sign it out
               everywhere. Admins can always sign in with a password
  admin enable-password-login
               Let readers and editors sign in with passwords again
               (Manage › Sign-in)

Options:
  -h, --help     Show this help
  -V, --version  Show the version

Environment:
  MANUALHIVE_DATA   data directory (default ./data)
  MANUALHIVE_PORT   TCP port (default 8080, 0 = any free port)
  MANUALHIVE_BIND   bind address (default 0.0.0.0)
  MANUALHIVE_COOKIE_SECURE  auto (default; Secure over HTTPS), true or false
  MANUALHIVE_TRUSTED_PROXIES  comma-separated IPs/CIDRs of reverse proxies whose
                    X-Forwarded-For is used for login rate limiting (default:
                    none; e.g. 172.30.32.2 for Home Assistant Ingress)
  MANUALHIVE_MAX_UPLOAD_MB  largest upload request in MiB (default 512)
  MANUALHIVE_INGEST_WORKERS  ingest worker threads, i.e. OCR runs at once
                    (default 2; 1 on boards with less than 2 GB RAM)
  MANUALHIVE_MAX_PAGES  most pages processed per document (default 5000)
  MANUALHIVE_EXPORT_HOURS  hours between scheduled exports (default 24;
                    0 = off)
  MANUALHIVE_WATCH_DIR  watch folder for automatic imports (default
                    <data>/inbox-drop; fixes it, the admin setting is ignored)
  MANUALHIVE_SANITIZE_CHILDREN  web-page snapshot sanitiser processes at
                    once (default 2; 1 on small boards)
  MANUALHIVE_SANITIZE_MEMORY_MB  memory limit of one sanitiser process in
                    MiB (default 512, 192..4096)
  MANUALHIVE_RENDER_CONCURRENCY  page images rendered at once (default 2)
  MANUALHIVE_PDFIUM path to libpdfium.so
  MANUALHIVE_MCP_NETWORKS  comma-separated IPs/CIDRs whose direct peers may
                    use /mcp with the published app token while the admin
                    switch is off; needs MANUALHIVE_HA_MCP_DISCOVERY=true,
                    ignored otherwise (default: none; the Home Assistant app
                    sets its internal network when assist_discovery is on)
  MANUALHIVE_HA_MCP_DISCOVERY  true inside the Home Assistant app: publish the
                    MCP server to Home Assistant for Assist (default false)
  MANUALHIVE_HA_MCP_URL  the MCP address published that way
  MANUALHIVE_RECALL_CPSC_URL  another address for the recall check's US CPSC
                    source (a mirror; default the official CPSC recall
                    service); its origin is trusted like an admin-configured
                    server (may be on the local network)
  MANUALHIVE_RECALL_SAFETY_GATE_URL  the same for the EU Safety Gate weekly
                    report downloads
  MANUALHIVE_LOG_FORMAT  text (default) or json (one JSON object per line)
  MANUALHIVE_MALLOC_TUNING  0 = do not restart `serve` once with
                    glibc.malloc.mmap_threshold=1048576 and
                    glibc.malloc.arena_max=2 appended to GLIBC_TUNABLES
                    (keeps idle and peak memory low; a tunable that
                    GLIBC_TUNABLES already sets is kept; when both are set
                    there is no restart; child processes such as tesseract
                    inherit the variable)
  RUST_LOG          log filter (default info)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") if args.len() <= 1 => {}
        Some("migrate") => return migrate(&args[1..]),
        Some("reindex") => return reindex(&args[1..]),
        Some("backup") => return backup(&args[1..]),
        Some("restore") => return restore(&args[1..]),
        Some("export") => return export(&args[1..]),
        Some("mirror") => return mirror(&args[1..]),
        Some("health") => return health(&args[1..]),
        Some("admin") => return admin(&args[1..]),
        // Internal (not in the usage): the snapshot sanitiser child the
        // server starts for each saved web page.
        Some("sanitize") => return manualhive_server::snapshot::isolate::child_main(&args[1..]),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("-V" | "--version") => {
            println!("{} {}", manualhive_core::NAME, manualhive_core::VERSION);
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("manualhive: unknown arguments {args:?}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let malloc_notice = reexec_with_malloc_tuning();

    use manualhive_server::logging;
    let format = match std::env::var("MANUALHIVE_LOG_FORMAT").as_deref() {
        Ok("json") => logging::Format::Json,
        Ok("text") | Err(_) => logging::Format::Text,
        Ok(other) => {
            eprintln!("manualhive: MANUALHIVE_LOG_FORMAT must be text or json, not {other:?}");
            return ExitCode::from(2);
        }
    };
    match logging::init(
        std::env::var("RUST_LOG").ok().as_deref(),
        format,
        std::io::stderr,
    ) {
        Ok(Some(warning)) => eprintln!("{warning}"),
        Ok(None) => {}
        Err(e) => {
            eprintln!("manualhive: could not set up logging: {e}");
            return ExitCode::from(2);
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if let Some(notice) = malloc_notice {
        tracing::warn!("{notice}");
    }

    let config = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("manualhive: {e}");
            return ExitCode::from(2);
        }
    };

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("manualhive: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(serve(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("manualhive: {e}");
            ExitCode::FAILURE
        }
    }
}

/// glibc malloc settings for the long-running server: a fixed mmap
/// threshold of 1 MiB and at most two arenas. glibc otherwise raises the
/// threshold each time a large mmapped block is freed, so later large
/// blocks (argon2's 19 MiB per password check, PDFium page bitmaps) come
/// from per-thread arenas and stay resident after use: measured idle RSS
/// after importing the e2e fixtures was ~99 MiB with glibc's default and
/// ~30 MiB with this (`scripts/measure.sh`).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MALLOC_TUNABLES: [(&str, &str); 2] = [
    // Large blocks (PDFium, argon2) go back to the system when freed.
    ("glibc.malloc.mmap_threshold", "1048576"),
    // At most two malloc arenas: freed small blocks of many short-lived
    // threads (spawn_blocking, ingest) are reused instead of staying
    // behind in up to 8 arenas per core (+18 MiB held after a
    // recall check without it, +4 MiB with it; peaks 5 to 15 MiB lower).
    ("glibc.malloc.arena_max", "2"),
];

/// Set on the re-executed process so the re-exec happens at most once,
/// whatever glibc does with `GLIBC_TUNABLES` (it drops the variable for
/// setuid/setgid/file-capability programs, "secure mode"; it keeps this one).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const REEXEC_MARKER: &str = "MANUALHIVE_MALLOC_REEXEC";

/// glibc reads its tunables only at process start, and changing them later
/// needs `mallopt` (unsafe FFI, which this workspace forbids). So `serve`
/// re-executes itself once with [`MALLOC_TUNABLES`] appended to
/// `GLIBC_TUNABLES` (same PID, arguments and file descriptors; child
/// processes such as tesseract inherit the variable); a tunable
/// `GLIBC_TUNABLES` already sets (the image, the user) is kept. Skipped
/// when it already sets all of them, with `MANUALHIVE_MALLOC_TUNING=0`,
/// and on the re-executed process (marked by [`REEXEC_MARKER`]). Returns a
/// notice to log once logging is up when the server runs untuned although
/// tuning was wanted.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn reexec_with_malloc_tuning() -> Option<String> {
    use std::os::unix::process::CommandExt;
    if std::env::var("MANUALHIVE_MALLOC_TUNING").as_deref() == Ok("0") {
        return None;
    }
    let current = std::env::var("GLIBC_TUNABLES").unwrap_or_default();
    let missing: Vec<String> = MALLOC_TUNABLES
        .iter()
        .filter(|(key, _)| {
            !current
                .split(':')
                .any(|t| t.split_once('=').is_some_and(|(k, _)| k == *key))
        })
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let tuned = missing.is_empty();
    if std::env::var_os(REEXEC_MARKER).is_some() {
        return (!tuned).then(|| {
            "glibc ignored GLIBC_TUNABLES (secure mode: setuid, setgid or file \
             capabilities?); running without malloc tuning"
                .to_owned()
        });
    }
    if tuned {
        return None;
    }
    let value = if current.is_empty() {
        missing.join(":")
    } else {
        format!("{current}:{}", missing.join(":"))
    };
    let Ok(exe) = std::env::current_exe() else {
        return Some("cannot find own executable; running without malloc tuning".to_owned());
    };
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_else(|| exe.clone().into_os_string());
    let err = std::process::Command::new(&exe)
        .arg0(arg0)
        .args(args)
        .env("GLIBC_TUNABLES", value)
        .env(REEXEC_MARKER, "1")
        .exec();
    Some(format!(
        "cannot restart with malloc tuning ({err}); running without it"
    ))
}

/// Arguments of a maintenance command.
#[derive(Debug, Default)]
struct Args {
    data: Option<PathBuf>,
    out: Option<PathBuf>,
    positional: Vec<String>,
}

/// Parses `[--data <dir>]` (plus `--out <file>` when `with_out`, and up to
/// `positional` plain arguments) of a maintenance command. The data
/// directory defaults to `MANUALHIVE_DATA`, else `./data`. `Err` carries
/// the exit code.
fn parse_args(
    cmd: &str,
    args: &[String],
    with_out: bool,
    positional: usize,
) -> Result<(PathBuf, Args), ExitCode> {
    let mut parsed = Args::default();
    let mut it = args.iter();
    let usage_err = |msg: String| {
        eprintln!("manualhive {cmd}: {msg}\n\n{USAGE}");
        ExitCode::from(2)
    };
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (arg.as_str(), None),
        };
        match flag {
            "--data" | "--out" if flag == "--data" || with_out => {
                let value = match inline {
                    Some(v) => Some(v),
                    None => it.next().cloned(),
                };
                let Some(v) = value.filter(|v| !v.trim().is_empty()) else {
                    return Err(usage_err(format!("{flag} needs a value")));
                };
                if flag == "--data" {
                    parsed.data = Some(PathBuf::from(v));
                } else {
                    parsed.out = Some(PathBuf::from(v));
                }
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Err(ExitCode::SUCCESS);
            }
            other if !other.starts_with('-') && parsed.positional.len() < positional => {
                parsed.positional.push(arg.clone());
            }
            _ => return Err(usage_err(format!("unknown argument {arg:?}"))),
        }
    }
    let data = match parsed.data.clone() {
        Some(d) => d,
        None => match Config::from_env() {
            Ok(c) => c.data_dir,
            Err(e) => {
                eprintln!("manualhive: {e}");
                return Err(ExitCode::from(2));
            }
        },
    };
    refuse_root_on_foreign_data(cmd, &data)?;
    Ok((data, parsed))
}

/// Maintenance commands run as root (e.g. `docker exec` without `-u`) on a
/// data directory that belongs to another user would leave root-owned
/// files the server cannot use: refused with a hint.
fn refuse_root_on_foreign_data(cmd: &str, data: &std::path::Path) -> Result<(), ExitCode> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !rustix::process::geteuid().is_root() {
            return Ok(());
        }
        let Ok(meta) = std::fs::metadata(data) else {
            return Ok(());
        };
        if meta.uid() != 0 {
            let (uid, gid) = (meta.uid(), meta.gid());
            eprintln!(
                "manualhive {cmd}: running as root, but the data directory {} belongs to \
                 {uid}:{gid}; files written now would belong to root and the server could not \
                 use them. Run it as that user instead, e.g. `docker exec -u {uid}:{gid} \
                 <container> manualhive {cmd} ...` or `sudo -u manualhive \
                 /opt/manualhive/bin/manualhive {cmd} ...`",
                data.display()
            );
            return Err(ExitCode::from(2));
        }
    }
    #[cfg(not(unix))]
    let _ = (cmd, data);
    Ok(())
}

/// Parses `[--data <dir>]` of a maintenance command.
fn data_arg(cmd: &str, args: &[String]) -> Result<PathBuf, ExitCode> {
    parse_args(cmd, args, false, 0).map(|(d, _)| d)
}

/// `YYYYMMDD-HHMMSS` (UTC) for default file names.
fn timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    backup::timestamp(secs)
}

/// `manualhive backup [--data <dir>] [--out <file.zip>]`
fn backup(args: &[String]) -> ExitCode {
    let (data, args) = match parse_args("backup", args, true, 0) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let out = args
        .out
        .unwrap_or_else(|| PathBuf::from(format!("manualhive-backup-{}.zip", timestamp())));
    match backup::create(&data, &out) {
        Ok(r) => {
            println!(
                "{}: {} devices, {} documents, {} files, {} bytes",
                out.display(),
                r.manifest.devices,
                r.manifest.documents,
                r.manifest.files,
                r.bytes
            );
            if !r.manifest.skipped_documents.is_empty() {
                eprintln!(
                    "manualhive backup: {} documents were deleted while the backup ran and are not included",
                    r.manifest.skipped_documents.len()
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("manualhive backup: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `manualhive restore <file.zip> [--data <dir>]`
fn restore(args: &[String]) -> ExitCode {
    let (data, args) = match parse_args("restore", args, false, 1) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let Some(zip) = args.positional.first() else {
        eprintln!("manualhive restore: which backup? (manualhive restore <file.zip>)\n\n{USAGE}");
        return ExitCode::from(2);
    };
    match backup::restore(std::path::Path::new(zip), &data) {
        Ok(r) => {
            println!(
                "{}: restored {} devices, {} documents ({} files), indexed {} pages",
                data.display(),
                r.devices,
                r.documents,
                r.files,
                r.pages
            );
            if let Some(line) = revoked_links_line(&r.revoked_links) {
                println!("{line}");
            }
            println!(
                "Everyone has to sign in again. Passwords, passkeys and accounts are as they \
                 were in the backup: change what you changed since."
            );
            if !r.active_tokens.is_empty() {
                println!(
                    "These API tokens work again, even if you revoked them since the backup; \
                     revoke the ones you no longer want: {}",
                    r.active_tokens.join(", ")
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("manualhive restore: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `n` and the singular or plural noun ("1 share link", "2 share links").
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What `manualhive restore` says about the links it revoked; `None` when
/// the backup held no link that was not revoked yet.
fn revoked_links_line(v: &manualhive_server::sharelinks::RestoreRevocation) -> Option<String> {
    if !v.revoked_any() {
        return None;
    }
    let expired = if v.expired == 0 {
        String::new()
    } else {
        format!(" (and {})", count(v.expired, "expired one", "expired ones"))
    };
    Some(format!(
        "Revoked {} and {} that were active in the backup{expired}: a backup can predate a \
         revocation, so no link from it keeps working. Create new links for anyone who still \
         needs one.",
        count(v.share_links, "share link", "share links"),
        count(v.technician_passes, "technician pass", "technician passes"),
    ))
}

/// Opens (and migrates) an existing data directory for export/mirror.
fn open_existing(cmd: &str, data: &std::path::Path) -> Result<Database, ExitCode> {
    if !data.join(manualhive_core::config::DB_FILE).is_file() {
        eprintln!(
            "manualhive {cmd}: no Manual Hive database in {}",
            data.display()
        );
        return Err(ExitCode::FAILURE);
    }
    Database::open_in_dir(data).map_err(|e| {
        eprintln!("manualhive {cmd}: {}: {e}", data.display());
        ExitCode::FAILURE
    })
}

/// `manualhive export [--data <dir>]`
fn export(args: &[String]) -> ExitCode {
    let data = match data_arg("export", args) {
        Ok(d) => d,
        Err(code) => return code,
    };
    let db = match open_existing("export", &data) {
        Ok(db) => db,
        Err(code) => return code,
    };
    match ownership::export::run(&data, &db) {
        Ok(r) => {
            if let Ok(conn) = db.connect() {
                let _ = manualhive_db::settings::set(
                    &conn,
                    ownership::LAST_EXPORT_KEY,
                    &manualhive_db::now_ms(),
                );
            }
            println!(
                "{}: {} devices, {} documents, {} pages",
                data.join(manualhive_core::config::EXPORT_DIR)
                    .join("index.html")
                    .display(),
                r.devices,
                r.documents,
                r.pages
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("manualhive export: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `manualhive mirror [--data <dir>]`
fn mirror(args: &[String]) -> ExitCode {
    let data = match data_arg("mirror", args) {
        Ok(d) => d,
        Err(code) => return code,
    };
    let db = match open_existing("mirror", &data) {
        Ok(db) => db,
        Err(code) => return code,
    };
    match ownership::mirror::sync(&data, &db) {
        Ok(r) => {
            println!(
                "{}: {} files ({} written, {} removed)",
                data.join(manualhive_core::config::LIBRARY_DIR).display(),
                r.files,
                r.written,
                r.removed
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("manualhive mirror: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `manualhive reindex [--data <dir>]`: rebuilds the search index from the
/// database (migrating it first).
fn reindex(args: &[String]) -> ExitCode {
    let data = match data_arg("reindex", args) {
        Ok(d) => d,
        Err(code) => return code,
    };
    if let Err(e) = manualhive_server::store::prepare_data_dir_logged(&data) {
        eprintln!("manualhive: cannot create {}: {e}", data.display());
        return ExitCode::FAILURE;
    }
    let db = match Database::open_in_dir(&data) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("manualhive: {}: {e}", data.display());
            return ExitCode::FAILURE;
        }
    };
    let started = std::time::Instant::now();
    let result = Search::open(&data, db).and_then(|s| s.rebuild());
    match result {
        Ok(pages) => {
            println!(
                "{}: indexed {pages} pages in {:.1}s",
                manualhive_search::index_dir(&data).display(),
                started.elapsed().as_secs_f64()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("manualhive reindex: {e}");
            ExitCode::FAILURE
        }
    }
}

/// How long `manualhive health` waits for the server.
const HEALTH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// `manualhive health [--url <http://host:port>]`: GETs `/api/health` over
/// plain HTTP and exits 0 when the server reports `"status":"ok"`.
fn health(args: &[String]) -> ExitCode {
    let target = match args {
        [] => {
            let config = match Config::from_env() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("manualhive health: {e}");
                    return ExitCode::from(2);
                }
            };
            let ip = if config.bind.is_unspecified() {
                match config.bind {
                    std::net::IpAddr::V4(_) => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    std::net::IpAddr::V6(_) => std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
                }
            } else {
                config.bind
            };
            std::net::SocketAddr::new(ip, config.port).to_string()
        }
        [flag, url] if flag == "--url" => {
            match url
                .strip_prefix("http://")
                .map(|rest| rest.trim_end_matches('/'))
                .filter(|hp| !hp.is_empty() && !hp.contains('/'))
            {
                Some(hostport) => hostport.to_owned(),
                None => {
                    eprintln!("manualhive health: --url must look like http://host:port");
                    return ExitCode::from(2);
                }
            }
        }
        _ => {
            eprintln!("manualhive health: unknown arguments {args:?}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match check_health(&target) {
        Ok(body) => {
            println!("{body}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("manualhive health: {target}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn check_health(hostport: &str) -> std::io::Result<String> {
    use std::io::{Read, Write};
    use std::net::ToSocketAddrs;
    let addr = hostport
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("no address"))?;
    let mut stream = std::net::TcpStream::connect_timeout(&addr, HEALTH_TIMEOUT)?;
    stream.set_read_timeout(Some(HEALTH_TIMEOUT))?;
    stream.set_write_timeout(Some(HEALTH_TIMEOUT))?;
    write!(
        stream,
        "GET /api/health HTTP/1.1\r\nHost: {hostport}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = Vec::new();
    stream.take(64 * 1024).read_to_end(&mut response)?;
    let text = String::from_utf8_lossy(&response);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.lines().next().unwrap_or_default();
    if !status.starts_with("HTTP/1.1 200") && !status.starts_with("HTTP/1.0 200") {
        return Err(std::io::Error::other(format!(
            "unexpected response {status:?}"
        )));
    }
    if !body.contains("\"status\":\"ok\"") {
        return Err(std::io::Error::other(format!("unhealthy: {}", body.trim())));
    }
    Ok(body.trim().to_owned())
}

/// `manualhive admin reset-password <username>` /
/// `manualhive admin enable-password-login`: local sign-in recovery.
fn admin(args: &[String]) -> ExitCode {
    let (data, parsed) = match parse_args("admin", args, false, 2) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let words: Vec<&str> = parsed.positional.iter().map(String::as_str).collect();
    if !matches!(
        words.as_slice(),
        ["reset-password", _] | ["enable-password-login"]
    ) {
        eprintln!(
            "manualhive admin: use `admin reset-password <username>` or \
             `admin enable-password-login`\n\n{USAGE}"
        );
        return ExitCode::from(2);
    }
    let path = data.join(manualhive_core::config::DB_FILE);
    if !path.exists() {
        eprintln!("manualhive admin: no database at {}", path.display());
        return ExitCode::FAILURE;
    }
    let db = match Database::open(&path) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("manualhive admin: {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    use manualhive_server::signin::recovery;
    match words.as_slice() {
        ["reset-password", username] => match recovery::reset_password(&db, username) {
            Ok(r) => {
                println!(
                    "New password for {} ({}): {}\nSign in with it and change it under Your account.",
                    r.username, r.role, r.password
                );
                if r.password_login_blocked {
                    println!(
                        "Note: password sign-in is limited to admins, so {} cannot use this \
                         password yet. Run `manualhive admin enable-password-login` or let an \
                         admin allow it under Sign-in.",
                        r.username
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("manualhive admin reset-password: {e}");
                ExitCode::FAILURE
            }
        },
        ["enable-password-login"] => match recovery::enable_password_login(&db) {
            Ok(()) => {
                println!("Readers and editors may sign in with their passwords again.");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("manualhive admin enable-password-login: {e}");
                ExitCode::FAILURE
            }
        },
        _ => unreachable!("checked above"),
    }
}

/// `manualhive migrate [--data <dir>]`: data dir from the flag, else
/// `MANUALHIVE_DATA`, else `./data`.
fn migrate(args: &[String]) -> ExitCode {
    let data = match data_arg("migrate", args) {
        Ok(d) => d,
        Err(code) => return code,
    };
    let path = data.join(manualhive_core::config::DB_FILE);
    if let Err(e) = manualhive_server::store::prepare_data_dir_logged(&data) {
        eprintln!("manualhive: cannot create {}: {e}", data.display());
        return ExitCode::FAILURE;
    }
    let before =
        manualhive_db::connect(&path).and_then(|c| manualhive_db::migrate::current_version(&c));
    match Database::open(&path) {
        Ok(_) => {
            let latest = manualhive_db::migrate::latest_version();
            let before = before.unwrap_or(0);
            if before == latest {
                println!("{}: schema version {latest} (up to date)", path.display());
            } else {
                println!(
                    "{}: migrated schema version {before} -> {latest}",
                    path.display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("manualhive: {}: {e}", path.display());
            ExitCode::FAILURE
        }
    }
}

/// Home Assistant App: applies the add-on's Ingress sign-in option
/// (`MANUALHIVE_HA_INGRESS_LOGIN`, `MANUALHIVE_HA_AUTO_PROVISION`) to the
/// trusted-header settings.
fn ha_ingress_sign_in(db: &Database, config: &Config) {
    use manualhive_server::signin::ha_ingress::{self, Outcome};
    let want = ha_ingress::parse_flag(std::env::var(ha_ingress::ENV_LOGIN).ok().as_deref());
    let provision = ha_ingress::parse_flag(
        std::env::var(ha_ingress::ENV_AUTO_PROVISION)
            .ok()
            .as_deref(),
    )
    .unwrap_or(false);
    let res = db
        .connect()
        .map_err(|e| e.to_string())
        .and_then(|mut c| ha_ingress::apply(&mut c, want, provision, &config.trusted_proxies));
    match res {
        Ok(Outcome::Unchanged) => {}
        Ok(Outcome::Enabled { auto_provision }) => tracing::info!(
            auto_provision,
            "Home Assistant Ingress sign-in on (trusted header X-Remote-User-Name from {})",
            ha_ingress::SUPERVISOR_PROXY
        ),
        Ok(Outcome::Disabled) => tracing::info!("Home Assistant Ingress sign-in off"),
        Ok(Outcome::KeptOn) => tracing::warn!(
            "Home Assistant Ingress sign-in stays on: without it no admin could sign in \
             (give an admin a password first, or use `manualhive admin reset-password`)"
        ),
        Ok(Outcome::NoTrustedProxy) => tracing::warn!(
            "Home Assistant Ingress sign-in not turned on: MANUALHIVE_TRUSTED_PROXIES does not \
             include the Supervisor ({})",
            ha_ingress::SUPERVISOR_PROXY
        ),
        Err(e) => tracing::warn!("cannot apply the Home Assistant Ingress sign-in option: {e}"),
    }
}

/// How long a shutdown waits for ingest workers to finish their current page.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

async fn serve(config: Config) -> std::io::Result<()> {
    manualhive_server::store::prepare_data_dir_logged(&config.data_dir)?;
    // Not migrated yet: the index lock below is taken first.
    let db = Database::at_dir(&config.data_dir);
    if !assets::ui_available() {
        tracing::warn!("web UI not embedded (web/build was missing at compile time)");
    }
    match manualhive_ingest::find_pdfium() {
        Some(p) => tracing::info!(path = %p.display(), "PDFium found"),
        None => tracing::warn!("PDFium library not found (set MANUALHIVE_PDFIUM)"),
    }
    if manualhive_ingest::find_tesseract().is_none() {
        tracing::warn!("tesseract not found on PATH; OCR will be unavailable");
    }

    // Before binding: a search index owned by another process (a running
    // server, `manualhive reindex`) is fatal.
    let state = AppState::new(config.clone(), db).map_err(|e| match e {
        SearchError::Locked => std::io::Error::other(format!(
            "the search index in {} is in use by another process \
             (is another manualhive server or `manualhive reindex` running on this data directory?)",
            config.data_dir.display()
        )),
        other => std::io::Error::other(other),
    })?;
    // Startup side effects only from here on, while holding the index lock:
    // a second instance refused above must not touch the running server's
    // files (e.g. its in-flight uploads in tmp/).
    state.db.migrate().map_err(std::io::Error::other)?;
    tracing::info!(path = %state.db.path().display(), "database ready");
    // Made once here, so reads (the Home Assistant summary) never write it.
    if let Err(e) = state
        .db
        .connect()
        .map_err(|e| e.to_string())
        .and_then(|c| manualhive_db::settings::instance_id(&c).map_err(|e| e.to_string()))
    {
        tracing::warn!("cannot read the instance id: {e}");
    }
    match state.db.connect().map_err(|e| e.to_string()).and_then(|c| {
        manualhive_server::cheat::backfill_edit_sources(&c).map_err(|e| e.to_string())
    }) {
        Ok(b) => {
            if b.sourced > 0 {
                tracing::info!(
                    edits = b.sourced,
                    "cheat sheet edits given their source document"
                );
            }
            if b.cleared > 0 {
                tracing::info!(
                    edits = b.cleared,
                    "cheat sheet edits without a readable source lost their AI text"
                );
            }
        }
        Err(e) => tracing::warn!("cannot give cheat sheet edits their source document: {e}"),
    }
    match state
        .db
        .connect()
        .map_err(|e| e.to_string())
        .and_then(|mut c| manualhive_server::signin::recovery::take_notices(&mut c))
    {
        Ok(notices) => {
            for n in notices {
                tracing::warn!(
                    action = %n.action,
                    username = n.username.as_deref().unwrap_or("-"),
                    at = %n.at,
                    "sign-in recovery was run with `manualhive admin` since the last server start \
                     (kept as an audit record)"
                );
            }
        }
        Err(e) => tracing::warn!("cannot read sign-in recovery notices: {e}"),
    }
    match state.db.connect().map_err(|e| e.to_string()).and_then(|c| {
        manualhive_server::sharelinks::take_restore_revocations(&c).map_err(|e| e.to_string())
    }) {
        Ok(records) => {
            for r in records {
                tracing::warn!(
                    at = %r.at,
                    share_links = r.share_links,
                    technician_passes = r.technician_passes,
                    expired = r.expired,
                    "a restore revoked every share link and technician pass of the backup \
                     (kept as an audit record)"
                );
            }
        }
        Err(e) => tracing::warn!("cannot read share-link restore records: {e}"),
    }
    ha_ingress_sign_in(&state.db, &config);
    match manualhive_server::store::make_read_only(&config.data_dir.join(STORE_DIR)) {
        Ok(0) => {}
        Ok(n) => tracing::info!(files = n, "made stored originals read-only"),
        Err(e) => tracing::warn!("cannot make stored originals read-only: {e}"),
    }
    match manualhive_server::store::clean_tmp(&config.tmp_dir()) {
        Ok(0) => {}
        Ok(n) => tracing::info!(files = n, "removed unfinished uploads"),
        Err(e) => tracing::warn!("cannot clean {}: {e}", config.tmp_dir().display()),
    }
    let backups = manualhive_server::api::ownership::backup_download_dir(&config);
    if let Err(e) = manualhive_server::api::ownership::clean_backups(&backups) {
        tracing::warn!("cannot clean {}: {e}", backups.display());
    }
    let handover = manualhive_server::handover::dir_in(&config.data_dir);
    if let Err(e) = manualhive_server::handover::clean_leftovers(&handover) {
        tracing::warn!("cannot clean {}: {e}", handover.display());
    }

    let listener = tokio::net::TcpListener::bind(config.socket_addr()).await?;
    let addr = listener.local_addr()?;
    tracing::info!(data = %config.data_dir.display(), "data directory");
    // Machine-readable line on stdout (used by tests and scripts to find the port).
    println!("manualhive listening on {addr}");

    match state.ingest.recover() {
        Ok(r) if r.requeued + r.failed > 0 => tracing::info!(
            requeued = r.requeued,
            failed = r.failed,
            "resumed interrupted processing jobs"
        ),
        Ok(_) => {}
        Err(e) => tracing::error!("cannot recover the job queue: {e}"),
    }
    state.search.start();
    if state.search.is_rebuilding() {
        tracing::info!("building the search index in the background");
    }
    let workers = state.ingest.start();
    if workers > 0 {
        tracing::info!(workers, "ingest workers started");
    }
    // Readable mirror and the export schedule (background tasks).
    state.ownership.start();
    // Copies of the PDF folder: do nothing until an admin sets one up.
    state.pdf_folder.start();
    state.handover.start_upkeep();
    // Shared files waiting for confirmation: swept when they expire.
    state.shares.start_upkeep();
    // Notifications: one task, a minute tick.
    state.notifier.start();
    // Source watch: does nothing until the link_check switch is on.
    state.linkcheck.start();
    // Recall alerts: does nothing until the recall switch is on.
    state.recall.start();
    // Import sources: watch folder and e-mail pollers (two small tasks).
    state.sources.start(state.clone());
    // AI queue: re-queues interrupted jobs; the worker task only starts
    // while AI is switched on.
    state.ai.start().await;
    // Inside the Home Assistant app only: publish the MCP server to Home
    // Assistant for Assist (or withdraw it when the app option is off).
    manualhive_server::ha_app::spawn(&state, manualhive_server::ha_app::Supervisor::from_env());
    let ai = state.ai.clone();
    let ingest = state.ingest.clone();
    let search = state.search.clone();
    let result = manualhive_server::serve_until(listener, state, shutdown_signal()).await;
    // Running AI calls are cancelled; their jobs go back to the queue.
    ai.shutdown();
    ai.wait_idle(std::time::Duration::from_secs(5)).await;
    // Let the workers finish their current page and hand back the jobs they
    // claimed but did not start (so no attempt is charged for a clean stop).
    let joined = tokio::task::spawn_blocking(move || ingest.shutdown(SHUTDOWN_GRACE))
        .await
        .unwrap_or(false);
    if !joined {
        tracing::warn!(
            "ingest workers still busy after {}s; their jobs resume at the next start",
            SHUTDOWN_GRACE.as_secs()
        );
    }
    // Finish the current index batch; anything still queued is applied at
    // the next start (an unfinished rebuild starts over).
    let stopped = tokio::time::timeout(
        SHUTDOWN_GRACE,
        tokio::task::spawn_blocking(move || search.shutdown()),
    )
    .await;
    if stopped.is_err() {
        tracing::warn!("search indexer still busy; it resumes at the next start");
    }
    result
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;
    use manualhive_server::sharelinks::RestoreRevocation;

    fn revoked(share_links: usize, technician_passes: usize, expired: usize) -> RestoreRevocation {
        RestoreRevocation {
            at: "2026-12-16T10:00:00Z".into(),
            share_links,
            technician_passes,
            expired,
            reported: false,
            dismissed: false,
        }
    }

    #[test]
    fn the_restore_line_counts_in_words() {
        assert_eq!(revoked_links_line(&revoked(0, 0, 0)), None);
        let one = revoked_links_line(&revoked(1, 1, 1)).unwrap();
        assert!(
            one.starts_with(
                "Revoked 1 share link and 1 technician pass that were active in the backup \
                 (and 1 expired one):"
            ),
            "{one}"
        );
        let many = revoked_links_line(&revoked(2, 3, 0)).unwrap();
        assert!(
            many.starts_with(
                "Revoked 2 share links and 3 technician passes that were active in the backup:"
            ),
            "{many}"
        );
        let expired = revoked_links_line(&revoked(0, 0, 4)).unwrap();
        assert!(expired.contains("(and 4 expired ones)"), "{expired}");
    }
}
