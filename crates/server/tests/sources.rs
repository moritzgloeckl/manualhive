//! Import sources against the real router, a real SQLite file and
//! store, real files in a real watch folder, a fake IMAP server on
//! localhost (plain text, enabled with the test-only switch) and a local
//! HTTP server for PDF links. Never the internet.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use base64::Engine;
use http_body_util::BodyExt;
use manualhive_core::{Config, Role};
use manualhive_db::Database;
use manualhive_ingest::pdfwrite;
use manualhive_server::auth::{hash_token, new_api_token};
use manualhive_server::sources::{Sources, email, watch};
use manualhive_server::{AppState, router};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tower::ServiceExt;

mod common;

struct App {
    router: Router,
    state: AppState,
    db: Database,
    dir: tempfile::TempDir,
    admin: String,
    editor: String,
    reader: String,
}

fn token(db: &Database, name: &str, role: Role) -> String {
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, name, None, "x", role).unwrap();
    let (token, prefix) = new_api_token();
    manualhive_db::api_tokens::create(&conn, user.id, "t", &hash_token(&token), &prefix, None)
        .unwrap();
    token
}

fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_owned(),
        ..Config::default()
    };
    let db = Database::open_in_dir(&config.data_dir).unwrap();
    let state = AppState::new(config, db.clone()).unwrap();
    state.sources.allow_plain_imap_for_tests();
    App {
        router: router(state.clone()),
        state,
        admin: token(&db, "admin", Role::Admin),
        editor: token(&db, "ed", Role::Editor),
        reader: token(&db, "rd", Role::Reader),
        db,
        dir,
    }
}

impl App {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = match body {
            Some(v) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("non-JSON: {}", String::from_utf8_lossy(&bytes)))
        };
        (status, v)
    }

    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call(method, path, &self.admin, body).await
    }

    fn drop_dir(&self) -> PathBuf {
        self.dir.path().join("inbox-drop")
    }

    fn documents(&self) -> Vec<manualhive_db::documents::Document> {
        manualhive_db::documents::all(&self.db.connect().unwrap()).unwrap()
    }

    fn source(&self, s: &str) -> manualhive_db::import_sources::ImportSource {
        manualhive_db::import_sources::get(&self.db.connect().unwrap(), s).unwrap()
    }

    async fn watch(&self) -> watch::PollReport {
        watch::poll(&self.state).await.unwrap()
    }

    async fn mail(&self) -> email::PollReport {
        email::poll(&self.state).await.unwrap()
    }
}

fn manual_pdf(text: &str) -> Vec<u8> {
    pdfwrite::Document {
        pages: vec![pdfwrite::Page::a4().text(72.0, 720.0, 14.0, text)],
        ..Default::default()
    }
    .to_bytes()
}

fn files_in(dir: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(
                    p.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

// ------------------------------------------------------- watch folder --

#[tokio::test]
async fn a_slowly_copied_file_is_imported_once_when_stable() {
    let app = app();
    let drop = app.drop_dir();
    // The first poll creates the default folder.
    let r = app.watch().await;
    assert!(r.ran && r.error.is_none(), "{r:?}");
    assert!(drop.is_dir());

    let pdf = manual_pdf("Bosch SMV4HCX48E dishwasher");
    let (a, b) = pdf.split_at(pdf.len() / 2);
    std::fs::create_dir_all(drop.join("Dishwasher")).unwrap();
    let path = drop.join("Dishwasher/manual.pdf");
    std::fs::write(&path, a).unwrap();
    let r = app.watch().await;
    assert_eq!(
        (r.counts.imported, r.waiting),
        (0, 1),
        "first sighting waits"
    );
    // Still being written: the size changes, the clock starts again.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b).unwrap();
    }
    let r = app.watch().await;
    assert_eq!((r.counts.imported, r.waiting), (0, 1), "changed: waits");
    assert!(app.documents().is_empty());
    // Unchanged since the last poll: imported, moved to processed/.
    let r = app.watch().await;
    assert_eq!(r.counts.imported, 1, "{r:?}");
    assert_eq!(r.waiting, 0);
    let docs = app.documents();
    assert_eq!(docs.len(), 1);
    let doc = &docs[0];
    assert_eq!(doc.original_filename, "manual.pdf");
    let origin = doc.import.as_ref().unwrap();
    assert_eq!(origin.source, "watch");
    assert_eq!(origin.detail, "Watch folder: Dishwasher/manual.pdf");
    assert_eq!(origin.device_hint.as_deref(), Some("Dishwasher"));
    assert!(!path.exists());
    assert_eq!(
        files_in(&drop),
        BTreeSet::from(["processed/Dishwasher/manual.pdf".to_owned()])
    );
    // Later polls do nothing more.
    let r = app.watch().await;
    assert_eq!((r.counts.imported, r.counts.duplicates), (0, 0));
    assert_eq!(app.documents().len(), 1);

    // The Inbox shows where it came from and the hinted device.
    let dev = {
        let conn = app.db.connect().unwrap();
        manualhive_db::devices::create(
            &conn,
            manualhive_db::spaces::DEFAULT_SPACE_ID,
            &manualhive_db::devices::DeviceInput {
                name: "dishwasher".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    };
    let (s, inbox) = app.call(Method::GET, "/api/inbox", &app.reader, None).await;
    assert_eq!(s, StatusCode::OK);
    let item = &inbox["items"][0];
    assert_eq!(item["import"]["source"], "watch");
    assert_eq!(item["import"]["device_hint"], "Dishwasher");
    assert_eq!(item["hinted_device"]["id"], dev);

    // Status counters.
    let w = app.source("watch");
    assert_eq!(w.imported, 1);
    assert!(w.last_poll_at.is_some() && w.last_import_at.is_some());
    assert!(w.last_error.is_none());
}

#[tokio::test]
async fn duplicates_failures_and_a_restart_mid_import() {
    let app = app();
    let drop = app.drop_dir();
    std::fs::create_dir_all(&drop).unwrap();
    let pdf = manual_pdf("Miele W1 washing machine");
    // Upload it first, then drop the same bytes: not created again.
    std::fs::write(drop.join("again.pdf"), &pdf).unwrap();
    std::fs::write(drop.join("notes.txt"), b"just some notes, not a manual").unwrap();
    std::fs::write(drop.join("empty.pdf"), b"").unwrap();
    // Copy tools' temporary names and hidden files are left alone.
    std::fs::write(drop.join("big.pdf.part"), b"%PDF-1.4 partial").unwrap();
    std::fs::write(drop.join(".DS_Store"), b"x").unwrap();
    app.watch().await;
    let r = app.watch().await;
    assert_eq!((r.counts.imported, r.counts.failed), (1, 2), "{r:?}");
    std::fs::write(drop.join("copy.pdf"), &pdf).unwrap();
    app.watch().await;
    let r = app.watch().await;
    assert_eq!((r.counts.imported, r.counts.duplicates), (0, 1), "{r:?}");
    assert_eq!(app.documents().len(), 1);
    let files = files_in(&drop);
    for f in [
        "processed/again.pdf",
        "processed/copy.pdf",
        "failed/notes.txt",
        "failed/notes.txt.reason.txt",
        "failed/empty.pdf",
        "failed/empty.pdf.reason.txt",
        "big.pdf.part",
        ".DS_Store",
    ] {
        assert!(files.contains(f), "{f} missing in {files:?}");
    }
    let reason = std::fs::read_to_string(drop.join("failed/notes.txt.reason.txt")).unwrap();
    assert!(reason.contains("not a PDF"), "{reason}");
    // A second file with a taken name gets a free one.
    std::fs::write(drop.join("notes.txt"), b"other notes").unwrap();
    app.watch().await;
    app.watch().await;
    assert!(files_in(&drop).contains("failed/notes (2).txt"));

    // "Restart mid-import": the document was stored but the process died
    // before the file was moved. A fresh process (empty memory) finds the
    // file again and must not create a second document.
    let pdf2 = manual_pdf("Liebherr fridge");
    std::fs::write(drop.join("fridge.pdf"), &pdf2).unwrap();
    app.watch().await;
    app.watch().await;
    let id = app.documents().iter().map(|d| d.id).max().unwrap();
    std::fs::rename(drop.join("processed/fridge.pdf"), drop.join("fridge.pdf")).unwrap();
    // A crash between writing a reason note and renaming it left a
    // hidden temporary note: the restarted watcher sweeps it.
    std::fs::write(drop.join("failed/.manualhive-note-999-0.tmp"), b"half").unwrap();
    let mut restarted = app.state.clone();
    restarted.sources = Sources::new();
    watch::poll(&restarted).await.unwrap();
    assert!(!drop.join("failed/.manualhive-note-999-0.tmp").exists());
    let r = watch::poll(&restarted).await.unwrap();
    assert_eq!((r.counts.imported, r.counts.duplicates), (0, 1), "{r:?}");
    assert_eq!(app.documents().len(), 2);
    assert_eq!(app.documents().iter().map(|d| d.id).max(), Some(id));
    // Leftover temporary upload files of a crash are not documents.
    assert!(files_in(&app.dir.path().join("tmp")).is_empty());

    let w = app.source("watch");
    assert_eq!((w.imported, w.duplicates, w.failed), (2, 2, 3));
}

#[tokio::test]
async fn watch_imports_fire_the_document_imported_webhook() {
    let app = app();
    let (s, v) = app
        .admin(
            Method::POST,
            "/api/notify/channels",
            Some(
                json!({"name": "Hook", "kind": "webhook", "secret": "a-webhook-signing-secret-0123",
                        "events": ["document.imported"],
                        "config": {"url": "http://127.0.0.1:9/hook"}}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    std::fs::create_dir_all(app.drop_dir()).unwrap();
    std::fs::write(app.drop_dir().join("m.pdf"), manual_pdf("Oven")).unwrap();
    app.watch().await;
    app.watch().await;
    let rows = manualhive_db::notify::recent(&app.db.connect().unwrap(), 10, None).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].event, "document.imported");
    assert_eq!(rows[0].payload["document"]["import_source"], "watch");
}

#[tokio::test]
async fn watch_folder_switched_off_or_missing() {
    let app = app();
    let (s, v) = app
        .admin(
            Method::PUT,
            "/api/import/sources/watch",
            Some(json!({"enabled": false, "config": {}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    std::fs::create_dir_all(app.drop_dir()).unwrap();
    std::fs::write(app.drop_dir().join("m.pdf"), manual_pdf("Oven")).unwrap();
    for _ in 0..3 {
        assert!(!app.watch().await.ran);
    }
    assert!(app.documents().is_empty());

    // A folder named by the admin that disappears is reported, not created.
    let scans = tempfile::tempdir().unwrap();
    let (s, v) = app
        .admin(
            Method::PUT,
            "/api/import/sources/watch",
            Some(json!({"enabled": true, "config": {"dir": scans.path(), "interval_secs": 5}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["dir"]["from"], "setting");
    let gone = scans.path().to_owned();
    drop(scans);
    let r = app.watch().await;
    assert!(
        r.error.as_deref().unwrap().contains("does not exist"),
        "{r:?}"
    );
    assert!(!gone.exists());
    assert!(app.source("watch").last_error.is_some());
}

// ---------------------------------------------------------------- API --

#[tokio::test]
async fn api_is_admin_only_and_the_password_is_write_only() {
    let app = app();
    for t in [&app.editor, &app.reader] {
        let (s, _) = app.call(Method::GET, "/api/import/sources", t, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = app
            .call(Method::POST, "/api/import/sources/watch/poll", t, None)
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = app
            .call(
                Method::PUT,
                "/api/import/sources/watch",
                t,
                Some(json!({"enabled": true})),
            )
            .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }
    let (s, list) = app.admin(Method::GET, "/api/import/sources", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list[0]["source"], "watch");
    assert_eq!(list[0]["dir"]["from"], "default");
    assert_eq!(list[1]["source"], "email");
    assert_eq!(list[1]["enabled"], false);
    assert_eq!(list[1]["switched_on"], true);

    const PW: &str = "Very-Secret-Imap-Pw-42";
    let cfg = json!({"host": "imap.example.com", "username": "hive",
                     "allowed_senders": ["me@example.com"]});
    let (s, v) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(json!({"enabled": true, "config": cfg, "secret": PW})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["secret_set"], true);
    assert_eq!(v["config"]["port"], 993);
    assert!(!v.to_string().contains(PW));
    let (_, list) = app.admin(Method::GET, "/api/import/sources", None).await;
    assert!(!list.to_string().contains(PW));
    // Keeping the password for the same account works; another server
    // needs it again.
    let (s, v) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(json!({"enabled": false, "config": cfg})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["secret_set"], true);
    let (s, v) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(
                json!({"enabled": true, "config": {"host": "imap.other.example", "username": "hive",
                        "allowed_senders": ["me@example.com"]}}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["message"].as_str().unwrap().contains("password"));
    // Validation.
    for (src, body) in [
        (
            "email",
            json!({"enabled": true, "config": {"host": "x.example"}}),
        ),
        (
            "email",
            json!({"enabled": true, "config": {"host": "x.example", "username": "u", "allowed_senders": ["nope"]}}),
        ),
        (
            "watch",
            json!({"enabled": true, "config": {"dir": "relative"}}),
        ),
        (
            "watch",
            json!({"enabled": true, "config": {"dir": app.dir.path().join("store")}}),
        ),
        ("watch", json!({"enabled": true, "secret": "x"})),
        ("watch", json!({"enabled": true, "config": {"unknown": 1}})),
    ] {
        let (s, v) = app
            .admin(
                Method::PUT,
                &format!("/api/import/sources/{src}"),
                Some(body.clone()),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body} → {v}");
    }
    let (s, _) = app
        .admin(Method::POST, "/api/import/sources/ftp/poll", None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // A poll answers what it did.
    let (s, v) = app
        .admin(Method::POST, "/api/import/sources/watch/poll", None)
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["ran"], true);
    // Empty allow-list: e-mail import does nothing (and says so).
    let (s, _) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(json!({"enabled": true, "config": {"host": "imap.example.com", "username": "hive"}, "secret": PW})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = app
        .admin(Method::POST, "/api/import/sources/email/poll", None)
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["ran"], false);
    assert!(
        v["error"].as_str().unwrap().contains("allowed sender"),
        "{v}"
    );
    let ledger =
        manualhive_db::outbound::list(&app.db.connect().unwrap(), 100, None, None).unwrap();
    assert!(
        ledger.is_empty(),
        "no network without an allow-list: {ledger:?}"
    );
    // The routes are in the OpenAPI document.
    let (_, doc) = app.admin(Method::GET, "/api/openapi.json", None).await;
    for p in [
        "/api/import/sources",
        "/api/import/sources/{source}",
        "/api/import/sources/{source}/poll",
    ] {
        assert!(doc["paths"].get(p).is_some(), "{p} missing");
    }
}

// ------------------------------------------------------- fake IMAP --

struct Msg {
    uid: u32,
    flags: Vec<String>,
    raw: Vec<u8>,
}

#[derive(Default)]
struct Mailbox {
    msgs: Vec<Msg>,
    moved: Vec<(u32, String)>,
    commands: Vec<String>,
    logins: usize,
    /// Sign-ins sent without TLS.
    plain_logins: usize,
    handshake_failures: usize,
    /// Mails whose header fetch leaves out RFC822.SIZE.
    no_size: Vec<u32>,
    /// UID MOVE answers NO.
    refuse_move: bool,
    /// UID STORE gets no answer at all.
    hang_store: bool,
}

type Shared = Arc<Mutex<Mailbox>>;

const USER: &str = "hive";
const PASS: &str = "Imap-Pass-0815-xyz";

fn header_of(raw: &[u8]) -> &[u8] {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(raw.len(), |i| i + 4);
    &raw[..end]
}

fn uid_set(s: &str) -> Vec<u32> {
    s.split(',').filter_map(|p| p.parse().ok()).collect()
}

#[derive(Clone)]
enum Mode {
    Plain,
    Tls(tokio_rustls::TlsAcceptor),
    StartTls(tokio_rustls::TlsAcceptor),
}

/// A scripted IMAP4rev1 server: LOGIN, SELECT, UID SEARCH/FETCH/STORE/MOVE,
/// STARTTLS, LOGOUT — just what the importer uses.
async fn fake_imap() -> (SocketAddr, Shared) {
    fake_imap_with(Mode::Plain).await
}

async fn fake_imap_with(mode: Mode) -> (SocketAddr, Shared) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let shared: Shared = Arc::default();
    let mb = shared.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let (mb, mode) = (mb.clone(), mode.clone());
            tokio::spawn(async move {
                match mode {
                    Mode::Plain => {
                        imap_session(sock, mb, false, false, true).await;
                    }
                    Mode::Tls(acc) => match acc.accept(sock).await {
                        Ok(tls) => {
                            imap_session(tls, mb, true, false, true).await;
                        }
                        Err(_) => mb.lock().unwrap().handshake_failures += 1,
                    },
                    Mode::StartTls(acc) => {
                        if let Some(sock) = imap_session(sock, mb.clone(), false, true, true).await
                        {
                            match acc.accept(sock).await {
                                Ok(tls) => {
                                    imap_session(tls, mb, true, false, false).await;
                                }
                                Err(_) => mb.lock().unwrap().handshake_failures += 1,
                            }
                        }
                    }
                }
            });
        }
    });
    (addr, shared)
}

/// Serves one connection. Returns the stream when the client asked for
/// STARTTLS (offered when `starttls`).
async fn imap_session<S>(
    sock: S,
    mb: Shared,
    secure: bool,
    starttls: bool,
    greet: bool,
) -> Option<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(sock);
    if greet {
        let caps = if starttls {
            "IMAP4rev1 MOVE STARTTLS LOGINDISABLED"
        } else {
            "IMAP4rev1 MOVE"
        };
        lines
            .get_mut()
            .write_all(format!("* OK [CAPABILITY {caps}] fake ready\r\n").as_bytes())
            .await
            .ok()?;
    }
    let mut line = String::new();
    loop {
        line.clear();
        if lines.read_line(&mut line).await.unwrap_or(0) == 0 {
            return None;
        }
        let l = line.trim_end().to_owned();
        let (tag, rest) = l.split_once(' ').unwrap_or((&l, ""));
        let mut out: Vec<u8> = Vec::new();
        let upper = rest.to_ascii_uppercase();
        {
            let mut m = mb.lock().unwrap();
            m.commands.push(if upper.starts_with("LOGIN") {
                "LOGIN".into()
            } else {
                rest.to_owned()
            });
            if upper.starts_with("LOGIN") {
                m.logins += 1;
                if !secure {
                    m.plain_logins += 1;
                }
                if rest == format!("LOGIN \"{USER}\" \"{PASS}\"") {
                    out.extend(format!("{tag} OK LOGIN completed\r\n").bytes());
                } else {
                    out.extend(
                        format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n").bytes(),
                    );
                }
            } else if upper.starts_with("SELECT") {
                let next = m.msgs.iter().map(|x| x.uid).max().unwrap_or(0) + 1;
                out.extend(
                    format!(
                        "* {} EXISTS\r\n* 0 RECENT\r\n* FLAGS (\\Seen \\Deleted)\r\n\
                             * OK [PERMANENTFLAGS (\\Seen \\Deleted \\*)] ok\r\n\
                             * OK [UIDVALIDITY 7] ok\r\n* OK [UIDNEXT {next}] ok\r\n\
                             {tag} OK [READ-WRITE] SELECT completed\r\n",
                        m.msgs.len()
                    )
                    .bytes(),
                );
            } else if upper.starts_with("UID SEARCH UID ") {
                let from: u32 = rest[15..].split(':').next().unwrap().parse().unwrap();
                let mut hits: Vec<u32> = m
                    .msgs
                    .iter()
                    .map(|x| x.uid)
                    .filter(|u| *u >= from)
                    .collect();
                // RFC 3501: "n:*" always includes the last message.
                if hits.is_empty()
                    && let Some(last) = m.msgs.iter().map(|x| x.uid).max()
                {
                    hits.push(last);
                }
                let list: Vec<String> = hits.iter().map(u32::to_string).collect();
                out.extend(format!("* SEARCH {}\r\n", list.join(" ")).bytes());
                out.extend(format!("{tag} OK SEARCH completed\r\n").bytes());
            } else if upper.starts_with("UID FETCH ") {
                let no_size = m.no_size.clone();
                let mut parts = rest[10..].splitn(2, ' ');
                let set = uid_set(parts.next().unwrap());
                let what = parts.next().unwrap_or("").to_ascii_uppercase();
                for (i, msg) in m.msgs.iter().enumerate() {
                    if !set.contains(&msg.uid) {
                        continue;
                    }
                    let seq = i + 1;
                    if what.contains("HEADER") {
                        let h = header_of(&msg.raw);
                        out.extend(
                            format!(
                                "* {seq} FETCH (UID {}{} BODY[HEADER] {{{}}}\r\n",
                                msg.uid,
                                if no_size.contains(&msg.uid) {
                                    String::new()
                                } else {
                                    format!(" RFC822.SIZE {}", msg.raw.len())
                                },
                                h.len()
                            )
                            .bytes(),
                        );
                        out.extend_from_slice(h);
                    } else {
                        out.extend(
                            format!(
                                "* {seq} FETCH (UID {} BODY[] {{{}}}\r\n",
                                msg.uid,
                                msg.raw.len()
                            )
                            .bytes(),
                        );
                        out.extend_from_slice(&msg.raw);
                    }
                    out.extend_from_slice(b")\r\n");
                }
                out.extend(format!("{tag} OK FETCH completed\r\n").bytes());
            } else if upper.starts_with("UID STORE ") && m.hang_store {
                // No answer: the client must give up on this session.
            } else if upper.starts_with("UID STORE ") {
                let mut parts = rest[10..].splitn(3, ' ');
                let set = uid_set(parts.next().unwrap());
                parts.next();
                let flags = parts.next().unwrap_or("").trim_matches(['(', ')']);
                for (i, msg) in m.msgs.iter_mut().enumerate() {
                    if set.contains(&msg.uid) {
                        for f in flags.split(' ') {
                            if !msg.flags.iter().any(|x| x == f) {
                                msg.flags.push(f.to_owned());
                            }
                        }
                        out.extend(
                            format!(
                                "* {} FETCH (UID {} FLAGS ({}))\r\n",
                                i + 1,
                                msg.uid,
                                msg.flags.join(" ")
                            )
                            .bytes(),
                        );
                    }
                }
                out.extend(format!("{tag} OK STORE completed\r\n").bytes());
            } else if upper.starts_with("UID MOVE ") && m.refuse_move {
                out.extend(format!("{tag} NO [CANNOT] moving is not allowed here\r\n").bytes());
            } else if upper.starts_with("UID MOVE ") {
                let mut parts = rest[9..].splitn(2, ' ');
                let set = uid_set(parts.next().unwrap());
                let folder = parts.next().unwrap_or("").trim_matches('"').to_owned();
                m.msgs.retain(|x| !set.contains(&x.uid));
                for u in set {
                    m.moved.push((u, folder.clone()));
                }
                out.extend(format!("{tag} OK MOVE completed\r\n").bytes());
            } else if upper == "STARTTLS" && starttls {
                out.extend(format!("{tag} OK Begin TLS negotiation now\r\n").bytes());
            } else if upper.starts_with("LOGOUT") {
                out.extend(format!("* BYE\r\n{tag} OK LOGOUT completed\r\n").bytes());
            } else {
                out.extend(format!("{tag} BAD unknown command\r\n").bytes());
            }
        }
        let w = lines.get_mut();
        if w.write_all(&out).await.is_err()
            || w.flush().await.is_err()
            || upper.starts_with("LOGOUT")
        {
            return None;
        }
        if upper == "STARTTLS" && starttls {
            return Some(lines.into_inner());
        }
    }
}

fn mail(from: &str, subject: &str, text: &str, pdf: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut m = format!(
        "From: Someone <{from}>\r\nTo: hive@home.example\r\nSubject: {subject}\r\n\
         Message-ID: <{}@test>\r\nMIME-Version: 1.0\r\n",
        subject.len()
    );
    match pdf {
        None => {
            m.push_str("Content-Type: text/plain; charset=utf-8\r\n\r\n");
            m.push_str(text);
            m.push_str("\r\n");
        }
        Some((name, bytes)) => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            let wrapped: Vec<&str> = b64
                .as_bytes()
                .chunks(76)
                .map(|c| std::str::from_utf8(c).unwrap())
                .collect();
            m.push_str("Content-Type: multipart/mixed; boundary=\"XYZ\"\r\n\r\n");
            m.push_str("--XYZ\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n");
            m.push_str(text);
            m.push_str("\r\n--XYZ\r\n");
            m.push_str(&format!(
                "Content-Type: application/pdf; name=\"{name}\"\r\n\
                 Content-Disposition: attachment; filename=\"{name}\"\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\n"
            ));
            m.push_str(&wrapped.join("\r\n"));
            m.push_str("\r\n--XYZ--\r\n");
        }
    }
    m.into_bytes()
}

async fn web_server() -> SocketAddr {
    let app = Router::new().route(
        "/manual.pdf",
        get(|| async {
            (
                [(header::CONTENT_TYPE, "application/pdf")],
                manual_pdf("Linked manual AEG oven"),
            )
                .into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

#[tokio::test]
async fn mail_from_allowed_senders_is_imported_once_and_flagged() {
    let app = app();
    let (imap, mb) = fake_imap().await;
    let web = web_server().await;
    let link = format!("http://{web}/manual.pdf");
    {
        let mut m = mb.lock().unwrap();
        let pdf = manual_pdf("Bosch dishwasher manual by mail");
        m.msgs.push(Msg {
            uid: 3,
            flags: vec![],
            raw: mail(
                "scanner@home.example",
                "Dishwasher manual",
                "Scanned.",
                Some(("Dishwasher.pdf", &pdf)),
            ),
        });
        let other = manual_pdf("Spam attachment");
        m.msgs.push(Msg {
            uid: 4,
            flags: vec![],
            raw: mail(
                "stranger@evil.example",
                "Invoice",
                "Open me",
                Some(("x.pdf", &other)),
            ),
        });
        m.msgs.push(Msg {
            uid: 5,
            flags: vec![],
            raw: mail(
                "Scanner@Home.example",
                "Oven link",
                &format!("Here: {link}"),
                None,
            ),
        });
        m.msgs.push(Msg {
            uid: 6,
            flags: vec![],
            raw: mail("scanner@home.example", "Hello", "nothing to import", None),
        });
    }
    let cfg = json!({"host": "127.0.0.1", "port": imap.port(), "tls": "none",
                     "username": USER, "allowed_senders": ["scanner@home.example"]});
    let (s, v) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(json!({"enabled": true, "config": cfg, "secret": PASS})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    let r = app.mail().await;
    assert!(r.ran, "{r:?}");
    // The PDF attachment is imported; the link is refused (loopback, URL
    // import rules); the stranger's mail and the empty one are skipped.
    assert_eq!(
        (r.counts.imported, r.counts.failed, r.counts.ignored),
        (1, 1, 2),
        "{r:?}"
    );
    assert!(r.error.as_deref().unwrap().contains("loopback"), "{r:?}");
    let docs = app.documents();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].original_filename, "Dishwasher.pdf");
    let origin = docs[0].import.as_ref().unwrap();
    assert_eq!(origin.source, "email");
    assert_eq!(
        origin.detail,
        "E-mail from scanner@home.example, subject Dishwasher manual"
    );
    {
        let m = mb.lock().unwrap();
        let flags = |u: u32| m.msgs.iter().find(|x| x.uid == u).unwrap().flags.clone();
        assert_eq!(flags(3), ["\\Seen", "$ManualHive"]);
        assert!(flags(4).is_empty(), "other senders' mail is not touched");
        assert_eq!(flags(5), ["\\Seen", "$ManualHive"]);
    }
    // Next poll: nothing new (the server still answers "7:*" with mail 6).
    let r = app.mail().await;
    assert_eq!(
        (r.counts.imported, r.counts.ignored, r.counts.failed),
        (0, 0, 0),
        "{r:?}"
    );
    assert!(
        mb.lock()
            .unwrap()
            .commands
            .iter()
            .any(|c| c == "UID SEARCH UID 7:*")
    );
    // Even after a restart (fresh memory) nothing is handled twice.
    let mut restarted = app.state.clone();
    restarted.sources = Sources::new();
    restarted.sources.allow_plain_imap_for_tests();
    let r = email::poll(&restarted).await.unwrap();
    assert_eq!(
        r.counts.imported + r.counts.ignored + r.counts.failed,
        0,
        "{r:?}"
    );
    assert_eq!(app.documents().len(), 1);

    // With private addresses allowed, a PDF link goes through URL import.
    let (s, _) = app
        .admin(
            Method::PUT,
            "/api/settings/outbound",
            Some(json!({"allow_private_network_imports": true})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    mb.lock().unwrap().msgs.push(Msg {
        uid: 9,
        flags: vec![],
        raw: mail("x@home.example", "Oven", &format!("Manual: <{link}>"), None),
    });
    let r = app.mail().await;
    assert_eq!(r.counts.ignored, 1, "x@ is not on the list: {r:?}");
    let (s, _) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(
                json!({"enabled": true, "config": {"host": "127.0.0.1", "port": imap.port(),
                "tls": "none", "username": USER, "allowed_senders": ["home.example"],
                "after": "move", "move_to": "Manuals"}}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    mb.lock().unwrap().msgs.push(Msg {
        uid: 10,
        flags: vec![],
        raw: mail("x@home.example", "Oven", &format!("Manual: <{link}>"), None),
    });
    let r = app.mail().await;
    assert_eq!(r.counts.imported, 1, "{r:?}");
    assert!(r.error.is_none(), "{r:?}");
    let doc = app.documents().into_iter().max_by_key(|d| d.id).unwrap();
    assert_eq!(doc.provenance.source_url.as_deref(), Some(link.as_str()));
    assert_eq!(
        doc.import.unwrap().detail,
        "E-mail from x@home.example, subject Oven"
    );
    assert_eq!(mb.lock().unwrap().moved, [(10, "Manuals".to_owned())]);

    // Ledger: IMAP sessions under email_import, the link under url_import;
    // never the password.
    let ledger =
        manualhive_db::outbound::list(&app.db.connect().unwrap(), 100, None, None).unwrap();
    let imap_rows: Vec<_> = ledger
        .iter()
        .filter(|e| e.feature == "email_import")
        .collect();
    assert_eq!(imap_rows.len(), 5);
    assert!(imap_rows.iter().all(|e| e.method == "IMAP"
        && e.url.as_deref() == Some(&*format!("imap://127.0.0.1:{}/INBOX", imap.port()))));
    assert!(
        ledger
            .iter()
            .any(|e| e.feature == "url_import" && e.status == Some(200))
    );
    assert!(!format!("{ledger:?}").contains(PASS));
    let e = app.source("email");
    assert_eq!((e.imported, e.failed), (2, 1));
    assert!(e.last_error.is_none());
}

#[tokio::test]
async fn a_wrong_password_is_reported_without_revealing_it() {
    let app = app();
    let (imap, mb) = fake_imap().await;
    const WRONG: &str = "Wrong-Password-Never-Shown";
    let (s, _) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(
                json!({"enabled": true, "secret": WRONG, "config": {"host": "127.0.0.1",
                "port": imap.port(), "tls": "none", "username": USER,
                "allowed_senders": ["a@b.example"]}}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let r = app.mail().await;
    let err = r.error.unwrap();
    assert!(err.contains("sign-in failed"), "{err}");
    assert!(!err.contains(WRONG));
    assert_eq!(mb.lock().unwrap().logins, 1);
    let (_, list) = app.admin(Method::GET, "/api/import/sources", None).await;
    assert!(list[1]["last_error"].as_str().unwrap().contains("sign-in"));
    assert!(!list.to_string().contains(WRONG));
    let ledger =
        manualhive_db::outbound::list(&app.db.connect().unwrap(), 100, None, None).unwrap();
    assert_eq!(ledger.len(), 1);
    assert!(ledger[0].error.is_some());
    assert!(!format!("{ledger:?}").contains(WRONG));

    // Without the test-only switch plain IMAP is refused outright.
    let mut strict = app.state.clone();
    strict.sources = Sources::new();
    let r = email::poll(&strict).await.unwrap();
    assert!(r.error.unwrap().contains("without TLS"));
    assert_eq!(mb.lock().unwrap().logins, 1);
}

fn scanner_mail(uid: u32, subject: &str) -> Msg {
    Msg {
        uid,
        flags: vec![],
        raw: mail(
            "scanner@home.example",
            subject,
            "Scanned.",
            Some((
                &format!("{subject}.pdf"),
                &manual_pdf(&format!("Manual {subject} {uid}")),
            )),
        ),
    }
}

async fn configure_mail(app: &App, port: u16, tls: &str, extra: Value) {
    let mut cfg = json!({"host": "127.0.0.1", "port": port, "tls": tls,
                         "username": USER, "allowed_senders": ["scanner@home.example"]});
    for (k, v) in extra.as_object().unwrap() {
        cfg[k] = v.clone();
    }
    let (s, v) = app
        .admin(
            Method::PUT,
            "/api/import/sources/email",
            Some(json!({"enabled": true, "config": cfg, "secret": PASS})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn imap_over_tls_and_starttls_checks_the_certificate() {
    for (tls, scheme) in [("tls", "imaps"), ("starttls", "imap")] {
        let mode = |acc| {
            if tls == "tls" {
                Mode::Tls(acc)
            } else {
                Mode::StartTls(acc)
            }
        };
        // A certificate from a CA the client trusts: imported.
        let good = app();
        let (imap, mb) = fake_imap_with(mode(common::trusted_acceptor())).await;
        mb.lock().unwrap().msgs.push(scanner_mail(3, "Kettle"));
        configure_mail(&good, imap.port(), tls, json!({})).await;
        let r = good.mail().await;
        assert!(r.error.is_none(), "{tls}: {r:?}");
        assert_eq!(r.counts.imported, 1, "{tls}: {r:?}");
        {
            let m = mb.lock().unwrap();
            assert_eq!((m.logins, m.plain_logins), (1, 0), "{tls}");
            if tls == "starttls" {
                assert_eq!(m.commands[0], "STARTTLS");
            }
        }
        let ledger =
            manualhive_db::outbound::list(&good.db.connect().unwrap(), 10, None, None).unwrap();
        assert_eq!(
            ledger[0].url.as_deref(),
            Some(&*format!("{scheme}://127.0.0.1:{}/INBOX", imap.port()))
        );

        // A certificate nobody vouches for: refused before the password
        // is sent.
        let bad = app();
        let (imap, mb) = fake_imap_with(mode(common::untrusted_acceptor())).await;
        mb.lock().unwrap().msgs.push(scanner_mail(3, "Kettle"));
        configure_mail(&bad, imap.port(), tls, json!({})).await;
        let r = bad.mail().await;
        let err = r.error.unwrap_or_default();
        assert!(err.contains("TLS handshake"), "{tls}: {err}");
        assert!(!err.contains(PASS));
        assert_eq!(mb.lock().unwrap().logins, 0, "{tls}");
        assert!(bad.documents().is_empty());
    }
}

#[tokio::test]
async fn unknown_sizes_are_refused_and_a_failed_move_never_repeats_an_import() {
    let app = app();
    let (imap, mb) = fake_imap().await;
    {
        let mut m = mb.lock().unwrap();
        m.msgs.push(scanner_mail(3, "Washer"));
        m.msgs.push(scanner_mail(4, "Dryer"));
        m.no_size = vec![4];
        m.refuse_move = true;
    }
    configure_mail(
        &app,
        imap.port(),
        "none",
        json!({"after": "move", "move_to": "Manuals"}),
    )
    .await;
    let r = app.mail().await;
    // Mail 3 imported (its move refused, so it is only flagged); mail 4
    // has no size and is not downloaded.
    assert_eq!((r.counts.imported, r.counts.failed), (1, 1), "{r:?}");
    assert!(
        r.error
            .as_deref()
            .unwrap()
            .contains("moving the mail failed"),
        "{r:?}"
    );
    {
        let m = mb.lock().unwrap();
        assert!(m.moved.is_empty());
        assert!(!m.commands.iter().any(|c| c == "UID FETCH 4 BODY.PEEK[]"));
        for msg in &m.msgs {
            assert_eq!(msg.flags, ["\\Seen", "$ManualHive"], "{}", msg.uid);
        }
    }
    assert_eq!(app.documents().len(), 1);
    assert!(app.source("email").last_error.is_some());

    // Next poll: nothing again, and the problem is cleared.
    let r = app.mail().await;
    assert_eq!(
        r.counts.imported + r.counts.failed + r.counts.duplicates,
        0,
        "{r:?}"
    );
    assert!(r.error.is_none(), "{r:?}");
    assert!(app.source("email").last_error.is_none());
    assert_eq!(app.documents().len(), 1);

    // Moving works again: the next mail is moved.
    {
        let mut m = mb.lock().unwrap();
        m.refuse_move = false;
        m.msgs.push(scanner_mail(5, "Oven"));
    }
    let r = app.mail().await;
    assert_eq!(r.counts.imported, 1, "{r:?}");
    assert!(r.error.is_none(), "{r:?}");
    assert_eq!(mb.lock().unwrap().moved, [(5, "Manuals".to_owned())]);
}

#[tokio::test]
async fn links_in_the_watch_folder_are_never_followed() {
    use std::os::unix::fs::symlink;
    let app = app();
    let drop = app.drop_dir();
    let victim = app.dir.path().join("victim");
    std::fs::create_dir_all(&drop).unwrap();
    std::fs::create_dir_all(&victim).unwrap();
    let outside_pdf = app.dir.path().join("outside.pdf");
    std::fs::write(&outside_pdf, manual_pdf("Not in the watch folder")).unwrap();
    let poll_twice = || async {
        app.watch().await;
        app.watch().await
    };

    // A linked file is reported, never imported.
    symlink(&outside_pdf, drop.join("link.pdf")).unwrap();
    let r = poll_twice().await;
    assert_eq!((r.links, r.counts.imported), (1, 0), "{r:?}");
    let err = r.error.unwrap();
    assert!(err.contains("symbolic link link.pdf"), "{err}");
    assert!(
        app.source("watch").last_error.unwrap().contains("link.pdf"),
        "the admin sees why"
    );
    assert!(app.documents().is_empty());
    std::fs::remove_file(drop.join("link.pdf")).unwrap();

    // failed/ linked elsewhere: nothing is written there.
    symlink(&victim, drop.join("failed")).unwrap();
    std::fs::write(drop.join("authorized_keys"), b"ssh-ed25519 AAAA attacker").unwrap();
    let r = poll_twice().await;
    assert_eq!(r.counts.failed, 1, "{r:?}");
    assert!(r.error.unwrap().contains("symbolic link"));
    assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 0);
    assert!(drop.join("authorized_keys").exists());
    // Not retried while unchanged.
    let r = app.watch().await;
    assert_eq!(r.counts.failed, 0, "{r:?}");
    std::fs::remove_file(drop.join("failed")).unwrap();
    std::fs::remove_file(drop.join("authorized_keys")).unwrap();

    // A linked subfolder inside failed/.
    std::fs::create_dir_all(drop.join("failed")).unwrap();
    symlink(&victim, drop.join("failed/Kitchen")).unwrap();
    std::fs::create_dir_all(drop.join("Kitchen")).unwrap();
    std::fs::write(drop.join("Kitchen/notes.txt"), b"not a document").unwrap();
    let r = poll_twice().await;
    assert_eq!(r.counts.failed, 1, "{r:?}");
    assert!(r.error.unwrap().contains("symbolic link"));
    assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 0);
    assert!(drop.join("Kitchen/notes.txt").exists());
    std::fs::remove_file(drop.join("Kitchen/notes.txt")).unwrap();

    // processed/ linked elsewhere: the document is stored once, the file
    // stays put.
    symlink(&victim, drop.join("processed")).unwrap();
    std::fs::write(drop.join("manual.pdf"), manual_pdf("Linked processed")).unwrap();
    let r = poll_twice().await;
    assert_eq!(r.counts.imported, 1, "{r:?}");
    assert!(r.error.unwrap().contains("symbolic link"));
    assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 0);
    assert!(drop.join("manual.pdf").exists());
    let r = poll_twice().await;
    assert_eq!(r.counts.imported + r.counts.duplicates, 0, "{r:?}");
    assert_eq!(app.documents().len(), 1);
}

#[tokio::test]
async fn a_mark_that_times_out_ends_the_session_without_repeating_imports() {
    let app = app();
    app.state
        .sources
        .set_imap_timeout(std::time::Duration::from_secs(1));
    let (imap, mb) = fake_imap().await;
    {
        let mut m = mb.lock().unwrap();
        m.msgs.push(scanner_mail(3, "Washer"));
        m.msgs.push(scanner_mail(4, "Dryer"));
        m.hang_store = true;
    }
    configure_mail(&app, imap.port(), "none", json!({})).await;
    let r = app.mail().await;
    assert_eq!(r.counts.imported, 1, "{r:?}");
    let err = r.error.unwrap();
    assert!(err.contains("no answer to marking the mail"), "{err}");
    {
        let m = mb.lock().unwrap();
        // Stopped right there: no keyword-less retry, no next mail.
        assert_eq!(
            m.commands
                .iter()
                .filter(|c| c.starts_with("UID STORE"))
                .count(),
            1
        );
        assert!(!m.commands.iter().any(|c| c == "UID FETCH 4 BODY.PEEK[]"));
    }
    assert!(app.source("email").last_error.is_some());
    assert_eq!(app.documents().len(), 1);

    // Next poll: mail 3 is not read again, mail 4 is imported.
    mb.lock().unwrap().hang_store = false;
    let r = app.mail().await;
    assert_eq!(r.counts.imported, 1, "{r:?}");
    assert!(r.error.is_none(), "{r:?}");
    assert_eq!(app.documents().len(), 2);
    assert_eq!(
        mb.lock()
            .unwrap()
            .commands
            .iter()
            .filter(|c| *c == "UID FETCH 3 BODY.PEEK[]")
            .count(),
        1
    );
    assert!(app.source("email").last_error.is_none());
}

#[tokio::test]
async fn an_immovable_file_is_imported_once_and_reported_until_it_moves() {
    use std::os::unix::fs::symlink;
    let app = app();
    let drop = app.drop_dir();
    let victim = app.dir.path().join("victim");
    std::fs::create_dir_all(&drop).unwrap();
    std::fs::create_dir_all(&victim).unwrap();

    // processed/ is a link (refused), then a plain file (not a folder).
    for case in ["link", "file"] {
        if case == "link" {
            symlink(&victim, drop.join("processed")).unwrap();
        } else {
            std::fs::write(drop.join("processed"), b"not a folder").unwrap();
        }
        let name = format!("manual-{case}.pdf");
        std::fs::write(drop.join(&name), manual_pdf(&format!("Immovable {case}"))).unwrap();
        let before = app.source("watch");
        let mut stored = 0;
        for poll in 1..=6 {
            let r = app.watch().await;
            stored += r.counts.imported + r.counts.duplicates;
            if poll >= 2 {
                assert_eq!(r.stuck, 1, "{case} poll {poll}: {r:?}");
                let err = r.error.unwrap_or_default();
                assert!(
                    err.contains("1 file could not be moved") && err.contains(&name),
                    "{case} poll {poll}: {err}"
                );
                let shown = app.source("watch").last_error.unwrap_or_default();
                assert!(shown.contains("could not be moved"), "{case} poll {poll}");
            }
        }
        assert_eq!(stored, 1, "{case}: stored exactly once");
        let after = app.source("watch");
        assert_eq!(
            (
                after.imported - before.imported,
                after.duplicates - before.duplicates
            ),
            (1, 0),
            "{case}"
        );
        assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 0);

        // Fixed: the file moves on the next poll, without a new import,
        // and the problem goes away.
        std::fs::remove_file(drop.join("processed")).unwrap();
        let r = app.watch().await;
        assert_eq!(
            (r.stuck, r.counts.imported, r.counts.duplicates),
            (0, 0, 0),
            "{case}: {r:?}"
        );
        assert!(r.error.is_none(), "{case}: {r:?}");
        assert!(app.source("watch").last_error.is_none());
        assert!(drop.join("processed").join(&name).exists(), "{case}");
        assert!(!drop.join(&name).exists());
        // Make way for the next case.
        std::fs::remove_dir_all(drop.join("processed")).unwrap();
    }
    assert_eq!(app.documents().len(), 2);
}
