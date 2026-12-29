//! Starts the real `manualhive` binary on a free port and talks HTTP to it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server {
    child: Child,
    addr: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(data: &std::path::Path) -> Server {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_manualhive"));
    cmd.stderr(Stdio::null());
    start_with(data, cmd)
}

/// Like [`start`], with extra environment (and stderr, else inherited) set
/// on `cmd` by the caller.
fn start_with(data: &std::path::Path, mut cmd: Command) -> Server {
    let mut child = cmd
        .env("MANUALHIVE_PORT", "0")
        .env("MANUALHIVE_BIND", "127.0.0.1")
        .env("MANUALHIVE_DATA", data)
        .env("RUST_LOG", "warn")
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn manualhive");
    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .strip_prefix("manualhive listening on ")
        .unwrap_or_else(|| panic!("unexpected first line: {line:?}"))
        .to_owned();
    Server { child, addr }
}

/// Minimal HTTP/1.1 GET; returns (status, headers, body).
fn http_get(addr: &str, path: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.to_ascii_lowercase(), body.to_owned())
}

#[test]
fn binary_serves_health_spa_and_json_404() {
    let data = tempfile::tempdir().unwrap();
    let data_dir = data.path().join("nested-data");
    let server = start(&data_dir);
    assert!(data_dir.is_dir(), "data dir is created on start");

    let (status, head, body) = http_get(&server.addr, "/api/health");
    assert_eq!(status, 200);
    assert!(head.contains("content-type: application/json"));
    assert!(body.contains("\"status\":\"ok\""), "{body}");
    assert!(body.contains(&format!("\"version\":\"{}\"", env!("CARGO_PKG_VERSION"))));

    let (status, head, _) = http_get(&server.addr, "/");
    assert_eq!(status, 200);
    assert!(head.contains("content-type: text/html"));

    let (status, head, _) = http_get(&server.addr, "/some/client/route");
    assert_eq!(status, 200);
    assert!(head.contains("content-type: text/html"));

    let (status, head, body) = http_get(&server.addr, "/api/nope");
    assert_eq!(status, 404);
    assert!(head.contains("content-type: application/json"));
    assert!(body.contains("not_found"));
    assert!(
        data_dir.join("manualhive.db").is_file(),
        "serve creates and migrates the database"
    );
}

#[test]
fn version_flag() {
    let out = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        format!("manualhive {}", env!("CARGO_PKG_VERSION"))
    );
    let out = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .arg("--bogus")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

fn journal_mode(db: &std::path::Path) -> String {
    let conn = manualhive_db::rusqlite::Connection::open(db).unwrap();
    conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn migrate_creates_wal_database() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_manualhive"))
            .args(args)
            .env_remove("MANUALHIVE_DATA")
            .output()
            .unwrap()
    };

    let out = run(&["migrate", "--data", data.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("migrated schema version 0 -> "), "{stdout}");
    let db = data.join("manualhive.db");
    assert!(db.is_file());
    assert_eq!(journal_mode(&db), "wal");
    {
        let conn = manualhive_db::connect(&db).unwrap();
        assert_eq!(
            manualhive_db::migrate::current_version(&conn).unwrap(),
            manualhive_db::migrate::latest_version()
        );
    }

    // Idempotent; the --data=<dir> form works too.
    let out = run(&["migrate", &format!("--data={}", data.display())]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("up to date")
    );

    // MANUALHIVE_DATA is the fallback.
    let env_data = tmp.path().join("env-data");
    let out = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .arg("migrate")
        .env("MANUALHIVE_DATA", &env_data)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(env_data.join("manualhive.db").is_file());

    assert_eq!(run(&["migrate", "--data"]).status.code(), Some(2));
    assert_eq!(run(&["migrate", "--bogus"]).status.code(), Some(2));
}

/// Minimal HTTP/1.1 request with a body and headers; returns (status, headers, body bytes).
fn http_request(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    s.write_all(req.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head, raw[split + 4..].to_vec())
}

#[test]
fn uploaded_pdf_is_ready_within_ten_seconds_on_a_running_server() {
    if !manualhive_ingest::pdf::available() {
        if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
        }
        eprintln!("SKIPPED uploaded_pdf_is_ready_within_ten_seconds: PDFium not found");
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let token = editor_token(data.path());
    let server = start(data.path());
    let auth = format!("Bearer {token}");

    let pdf = manualhive_ingest::fixtures::manual_pdf();
    let started = std::time::Instant::now();
    let id = upload(&server.addr, &auth, "wm.pdf", &pdf);
    let doc = loop {
        let (status, _, body) = http_request(
            &server.addr,
            "GET",
            &format!("/api/documents/{id}"),
            &[("Authorization", &auth)],
            b"",
        );
        assert_eq!(status, 200);
        let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        if doc["status"] == "ready" || doc["status"] == "failed" {
            break doc;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "not ready within 10 s: {doc}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(doc["status"], "ready", "{doc}");
    assert_eq!(doc["page_count"], 3);

    let (status, head, png) = http_request(
        &server.addr,
        "GET",
        &format!("/api/documents/{id}/pages/1/thumb"),
        &[("Authorization", &auth)],
        b"",
    );
    assert_eq!(status, 200);
    assert!(head.contains("content-type: image/png"), "{head}");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
}

/// An editor API token, created before the server starts.
fn editor_token(data: &std::path::Path) -> String {
    let db = manualhive_db::Database::open_in_dir(data).unwrap();
    let conn = db.connect().unwrap();
    let user =
        manualhive_db::users::create(&conn, "uploader", None, "x", manualhive_core::Role::Editor)
            .unwrap();
    let (token, prefix) = manualhive_server::auth::new_api_token();
    manualhive_db::api_tokens::create(
        &conn,
        user.id,
        "binary test",
        &manualhive_server::auth::hash_token(&token),
        &prefix,
        None,
    )
    .unwrap();
    token
}

/// Uploads one PDF; returns the document id.
fn upload(addr: &str, auth: &str, name: &str, pdf: &[u8]) -> i64 {
    let boundary = "----mh-binary-test";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\n\
         Content-Type: application/pdf\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(pdf);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let ct = format!("multipart/form-data; boundary={boundary}");
    let (status, _, resp) = http_request(
        addr,
        "POST",
        "/api/documents",
        &[("Authorization", auth), ("Content-Type", &ct)],
        &body,
    );
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&resp));
    let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
    v["documents"][0]["id"].as_i64().unwrap()
}

/// SIGTERM mid-document: the server waits for its ingest workers, which hand
/// back the jobs they claimed but did not start — nothing stays `running`
/// and no waiting job is charged an attempt.
#[cfg(unix)]
#[test]
fn sigterm_mid_processing_leaves_no_running_or_charged_jobs() {
    if !manualhive_ingest::pdf::available() {
        if std::env::var("MANUALHIVE_REQUIRE_PDFIUM").as_deref() == Ok("1") {
            panic!("PDFium is required (MANUALHIVE_REQUIRE_PDFIUM=1) but not found");
        }
        eprintln!("SKIPPED sigterm_mid_processing: PDFium not found");
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let token = editor_token(data.path());
    let mut server = start(data.path());
    let auth = format!("Bearer {token}");
    let pdf = manualhive_ingest::fixtures::numbered_pdf(150);
    let id = upload(&server.addr, &auth, "big.pdf", &pdf);

    let db = manualhive_db::Database::open_in_dir(data.path()).unwrap();
    let conn = db.connect().unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [id], |r| r.get(0)).unwrap() };
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while count("SELECT count(*) FROM pages WHERE document_id = ?1") < 10 {
        assert!(std::time::Instant::now() < deadline, "no progress");
        std::thread::sleep(Duration::from_millis(5));
    }
    let status = Command::new("kill")
        .args(["-TERM", &server.child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let exit = loop {
        if let Some(s) = server.child.try_wait().unwrap() {
            break s;
        }
        assert!(std::time::Instant::now() < deadline, "server did not exit");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exit.success(), "{exit:?}");

    let sql = "SELECT count(*) FROM jobs WHERE document_id = ?1 AND state = ";
    assert_eq!(count(&format!("{sql}'running'")), 0, "nothing left running");
    assert!(count(&format!("{sql}'queued'")) > 0, "stopped mid-document");
    assert_eq!(
        count(&format!("{sql}'queued' AND attempts > 0")),
        0,
        "handed-back jobs are not charged"
    );
    assert_eq!(count(&format!("{sql}'failed'")), 0);
}

/// Hit lists (document, page) for a few queries.
fn hit_lists(s: &manualhive_search::Search) -> Vec<Vec<(i64, i64)>> {
    [
        "E2",
        "E24",
        "FOS",
        "entkalken",
        "detartrer",
        "filtr",
        "desc",
        "\"drain pump\"",
    ]
    .iter()
    .map(|q| {
        s.search(&manualhive_search::SearchRequest::new(*q))
            .unwrap()
            .hits
            .iter()
            .map(|h| (h.document_id, h.page_no))
            .collect()
    })
    .collect()
}

#[test]
fn reindex_command_rebuilds_the_search_index() {
    let data = tempfile::tempdir().unwrap();
    let db = manualhive_db::Database::open_in_dir(data.path()).unwrap();
    manualhive_search::fixtures::insert_corpus(&db.connect().unwrap());
    // The expected hits, from an index built in memory from the same rows.
    let reference = manualhive_search::Search::open_in_ram(db.clone()).unwrap();
    reference.sync().unwrap();
    let expected = hit_lists(&reference);
    assert!(expected.iter().all(|h| !h.is_empty()));

    let run = || {
        Command::new(env!("CARGO_BIN_EXE_manualhive"))
            .args(["reindex", "--data"])
            .arg(data.path())
            .env("RUST_LOG", "warn")
            .output()
            .expect("run manualhive reindex")
    };
    let out = run();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("indexed 10 pages"), "{stdout}");
    // Twice in a row gives the same result.
    assert!(run().status.success());

    let index = manualhive_search::Search::open(data.path(), db.clone()).unwrap();
    assert!(!index.is_rebuilding(), "reindex leaves a complete index");
    assert_eq!(index.num_pages(), 10);
    assert_eq!(hit_lists(&index), expected);

    // While another process owns the index, reindex refuses to touch it.
    let out = run();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("in use"), "{stderr}");
    drop(index);

    let out = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .args(["reindex", "--bogus"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn serve_refuses_a_search_index_owned_by_another_process() {
    let data = tempfile::tempdir().unwrap();
    let db = manualhive_db::Database::open_in_dir(data.path()).unwrap();
    let held = manualhive_search::Search::open(data.path(), db).unwrap();
    // The running owner's in-flight upload and an old index version it may
    // still need: a refused second start must leave both alone.
    let tmp = data.path().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let in_flight = tmp.join("upload-inflight.part");
    std::fs::write(&in_flight, b"%PDF-1.4 half").unwrap();
    let old_index = data.path().join("index").join("v0");
    std::fs::create_dir_all(&old_index).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .env("MANUALHIVE_PORT", "0")
        .env("MANUALHIVE_BIND", "127.0.0.1")
        .env("MANUALHIVE_DATA", data.path())
        .env("RUST_LOG", "warn")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn manualhive");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("the server did not refuse the locked index");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    drop(held);
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("listening"), "{stdout}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("search index") && stderr.contains("in use by another process"),
        "{stderr}"
    );
    assert!(
        in_flight.exists(),
        "the owner's in-flight upload was deleted"
    );
    assert!(old_index.exists(), "a refused start pruned an old index");
}

/// `manualhive health` (the image's HEALTHCHECK, which has no curl): 0
/// while the server answers, 1 once it is gone, 2 for bad arguments.
#[test]
fn health_subcommand_checks_a_running_server() {
    let data = tempfile::tempdir().unwrap();
    let mut server = start(data.path());
    let port = server.addr.rsplit(':').next().unwrap().to_owned();
    let health = |envs: &[(&str, &str)], args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_manualhive"));
        cmd.arg("health").args(args);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    };
    // Address from the environment (0.0.0.0 means "ask localhost").
    let ok = health(
        &[("MANUALHIVE_PORT", &port), ("MANUALHIVE_BIND", "0.0.0.0")],
        &[],
    );
    assert!(ok.status.success(), "{ok:?}");
    assert!(String::from_utf8_lossy(&ok.stdout).contains("\"status\":\"ok\""));
    let url = format!("http://{}/", server.addr);
    assert!(health(&[], &["--url", &url]).status.success());
    assert_eq!(health(&[], &["--url", "ftp://x"]).status.code(), Some(2));
    assert_eq!(health(&[], &["--bogus"]).status.code(), Some(2));

    let _ = server.child.kill();
    let _ = server.child.wait();
    let down = health(&[], &["--url", &url]);
    assert_eq!(down.status.code(), Some(1), "{down:?}");
}

/// GLIBC_TUNABLES of a running server process.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn tunables_of(s: &Server) -> Option<String> {
    let pid = s.child.id();
    let raw = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
    raw.split(|b| *b == 0)
        .map(|v| String::from_utf8_lossy(v).into_owned())
        .find_map(|v| v.strip_prefix("GLIBC_TUNABLES=").map(str::to_owned))
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn assert_answers(server: &Server) {
    let mut s = TcpStream::connect(&server.addr).unwrap();
    s.write_all(b"GET /api/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
}

/// `serve` restarts itself once with a fixed glibc mmap threshold (idle RSS,
/// M15) and two malloc arenas, appended to any GLIBC_TUNABLES
/// already set; a tunable already set is kept.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn serve_runs_with_malloc_tuning() {
    let data = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_manualhive"));
    cmd.env_remove("GLIBC_TUNABLES")
        .env_remove("MANUALHIVE_MALLOC_REEXEC")
        .env_remove("MANUALHIVE_MALLOC_TUNING")
        .stderr(Stdio::null());
    let server = start_with(data.path(), cmd);
    assert_eq!(
        tunables_of(&server).as_deref(),
        Some("glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2")
    );
    // Same process (exec, not a child): it still answers.
    assert_answers(&server);
    drop(server);

    // Unrelated tunables and the user's arena count are kept; the
    // threshold is appended.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_manualhive"));
    cmd.env("GLIBC_TUNABLES", "glibc.malloc.arena_max=2")
        .env_remove("MANUALHIVE_MALLOC_REEXEC")
        .env_remove("MANUALHIVE_MALLOC_TUNING")
        .stderr(Stdio::null());
    let server = start_with(data.path(), cmd);
    assert_eq!(
        tunables_of(&server).as_deref(),
        Some("glibc.malloc.arena_max=2:glibc.malloc.mmap_threshold=1048576")
    );
    drop(server);

    // A threshold the user chose is left alone.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_manualhive"));
    cmd.env("GLIBC_TUNABLES", "glibc.malloc.mmap_threshold=65536")
        .env_remove("MANUALHIVE_MALLOC_REEXEC")
        .env_remove("MANUALHIVE_MALLOC_TUNING")
        .stderr(Stdio::null());
    let server = start_with(data.path(), cmd);
    assert_eq!(
        tunables_of(&server).as_deref(),
        Some("glibc.malloc.mmap_threshold=65536:glibc.malloc.arena_max=2")
    );
    drop(server);

    // Both set (the image, the systemd unit): no restart, nothing added.
    let both = "glibc.malloc.arena_max=4:glibc.malloc.mmap_threshold=1048576";
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_manualhive"));
    cmd.env("GLIBC_TUNABLES", both)
        .env_remove("MANUALHIVE_MALLOC_REEXEC")
        .env_remove("MANUALHIVE_MALLOC_TUNING")
        .stderr(Stdio::null());
    let server = start_with(data.path(), cmd);
    assert_eq!(tunables_of(&server).as_deref(), Some(both));
}

/// The re-executed process never re-executes again, even when glibc dropped
/// GLIBC_TUNABLES (secure mode: setuid/setgid/file capabilities). The marker
/// simulates that second process: it must start untuned with a notice
/// instead of looping on exec.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn reexec_marker_prevents_exec_loop() {
    let data = tempfile::tempdir().unwrap();
    let log = data.path().join("stderr.log");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_manualhive"));
    cmd.env_remove("GLIBC_TUNABLES")
        .env_remove("MANUALHIVE_MALLOC_TUNING")
        .env("MANUALHIVE_MALLOC_REEXEC", "1")
        .stderr(std::fs::File::create(&log).unwrap());
    let server = start_with(&data.path().join("lib"), cmd);
    assert_eq!(tunables_of(&server), None);
    assert_answers(&server);
    let stderr = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        stderr.matches("running without malloc tuning").count(),
        1,
        "{stderr}"
    );
}

/// A user's API token with `role`, created before the server starts.
fn token_with_role(data: &std::path::Path, name: &str, role: manualhive_core::Role) -> String {
    let db = manualhive_db::Database::open_in_dir(data).unwrap();
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = manualhive_server::auth::new_api_token();
    manualhive_db::api_tokens::create(
        &conn,
        user.id,
        "binary test",
        &manualhive_server::auth::hash_token(&token),
        &prefix,
        None,
    )
    .unwrap();
    token
}

/// Replacing the binary file while the server runs (an
/// in-place upgrade: install.sh, a package manager) does not break web-page
/// snapshots until the restart; the sanitiser child is started through
/// /proc/self/exe, not through the (now replaced) path.
#[cfg(target_os = "linux")]
#[test]
fn snapshots_keep_working_after_the_binary_is_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bin = bin_dir.join("manualhive");
    // A hard link (no 600 MB copy) where possible.
    if std::fs::hard_link(env!("CARGO_BIN_EXE_manualhive"), &bin).is_err() {
        std::fs::copy(env!("CARGO_BIN_EXE_manualhive"), &bin).unwrap();
    }
    let admin = token_with_role(&data, "admin", manualhive_core::Role::Admin);

    // A local web page to save.
    let web = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let web_addr = web.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in web.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let page = "<html><head><title>Kettle</title></head>\
                        <body><h1>Descale</h1><p>Use <b>vinegar</b>.</p></body></html>";
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            );
        }
    });

    let mut cmd = Command::new(&bin);
    cmd.stderr(Stdio::null());
    let server = start_with(&data, cmd);
    let auth = format!("Bearer {admin}");
    let json = ("Content-Type", "application/json");
    let (status, _, body) = http_request(
        &server.addr,
        "PUT",
        "/api/settings/outbound",
        &[("Authorization", &auth), json],
        br#"{"allow_private_network_imports": true}"#,
    );
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));

    // The upgrade: a new file is renamed over the binary's path. Running
    // it would fail (it is not a Manual Hive binary).
    let new = bin_dir.join("manualhive.new");
    std::fs::write(&new, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&new, &bin).unwrap();

    let link = format!(r#"{{"url": "http://{web_addr}/kettle", "snapshot": true}}"#);
    let (status, _, body) = http_request(
        &server.addr,
        "POST",
        "/api/links",
        &[("Authorization", &auth), json],
        link.as_bytes(),
    );
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(v["snapshot_error"].is_null(), "{v}");
    let id = v["document"]["id"].as_i64().unwrap();
    let (status, _, copy) = http_request(
        &server.addr,
        "GET",
        &format!("/api/documents/{id}/snapshot"),
        &[("Authorization", &auth)],
        b"",
    );
    assert_eq!(status, 200);
    let copy = String::from_utf8(copy).unwrap();
    assert!(copy.contains("vinegar"), "{copy}");
    assert!(
        !copy.contains("Only the text of this page was saved"),
        "the sanitiser child did not run: {copy}"
    );
    drop(server);
}

/// A maintenance command run as root on a data
/// directory of another user (`docker exec` without `-u`) is refused with
/// a hint instead of leaving root-owned files. Needs root to set up.
#[cfg(unix)]
#[test]
fn maintenance_commands_as_root_refuse_a_foreign_data_directory() {
    if !rustix::process::geteuid().is_root() {
        eprintln!("SKIPPED maintenance_commands_as_root: not running as root");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::os::unix::fs::chown(&data, Some(4242), Some(4343)).unwrap();
    for args in [
        &["migrate", "--data"][..],
        &["backup", "--data"][..],
        &["reindex", "--data"][..],
        &["admin", "enable-password-login", "--data"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_manualhive"))
            .args(args)
            .arg(&data)
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("docker exec -u 4242:4343"), "{err}");
    }
    assert!(
        std::fs::read_dir(&data).unwrap().next().is_none(),
        "nothing was written"
    );
    // Root's own directory is fine.
    std::os::unix::fs::chown(&data, Some(0), Some(0)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .args(["migrate", "--data"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}
