//! MCP conformance: the official Python MCP client (the `mcp`
//! package Home Assistant uses) against the real `manualhive` binary, in the
//! legacy `initialize` era and the stateless 2026-07-28 era
//! (`scripts/mcp_conformance.py`).
//!
//! Skips when `python3` or the `mcp` package is missing, unless
//! `MANUALHIVE_REQUIRE_MCP_CLIENT=1` requires it.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use manualhive_core::{DocType, Role};
use manualhive_db::api_tokens::{self, Scope};
use manualhive_db::documents::{self, NewDocument};
use manualhive_db::spaces::DEFAULT_SPACE_ID;
use manualhive_db::{Database, code_cards, devices, settings};
use manualhive_ingest::codecards::extract_cards;
use manualhive_search::fixtures::add_page;
use manualhive_server::auth::{hash_token, new_api_token};
use serde_json::{Value, json};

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

fn start(data: &Path) -> Server {
    start_with(data, &[])
}

fn start_with(data: &Path, env: &[(&str, &str)]) -> Server {
    let mut child = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .envs(env.iter().copied())
        .env("MANUALHIVE_PORT", "0")
        .env("MANUALHIVE_BIND", "127.0.0.1")
        .env("MANUALHIVE_DATA", data)
        .env("RUST_LOG", "warn")
        .stderr(Stdio::null())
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

/// A household with a dishwasher whose manual explains E24, MCP on and an
/// `mcp` token; the token.
fn seed(data: &Path) -> String {
    seed_with(data, true)
}

/// [`seed`], with the MCP switch as given; the dishwasher is in the
/// kitchen ("Küche").
fn seed_with(data: &Path, mcp_on: bool) -> String {
    let db = Database::open_in_dir(data).unwrap();
    let conn = db.connect().unwrap();
    let user = manualhive_db::users::create(&conn, "assistant", None, "x", Role::Reader).unwrap();
    let (token, prefix) = new_api_token();
    let created = api_tokens::create_scoped(
        &conn,
        user.id,
        "Home Assistant",
        &hash_token(&token),
        &prefix,
        None,
        Scope::Mcp,
    )
    .unwrap();
    settings::set(&conn, "mcp", &json!({"enabled": mcp_on})).unwrap();
    if !mcp_on {
        // With the switch off only the app's published token is served
        // on the app-managed network: this one stands in for it.
        settings::set(
            &conn,
            manualhive_server::ha_app::STATE_KEY,
            &manualhive_server::ha_app::Published {
                token_id: Some(created.id),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let kitchen = manualhive_db::locations::create(&conn, DEFAULT_SPACE_ID, None, "Küche").unwrap();
    let dishwasher = devices::create(
        &conn,
        DEFAULT_SPACE_ID,
        &devices::DeviceInput {
            name: "Dishwasher".into(),
            location_id: Some(kitchen.id),
            ..Default::default()
        },
    )
    .unwrap();
    let cellar = manualhive_db::locations::create(&conn, DEFAULT_SPACE_ID, None, "Keller").unwrap();
    devices::create(
        &conn,
        DEFAULT_SPACE_ID,
        &devices::DeviceInput {
            name: "Waschmaschine".into(),
            location_id: Some(cellar.id),
            ..Default::default()
        },
    )
    .unwrap();
    let manual = documents::insert_or_get(
        &conn,
        &NewDocument {
            space_id: DEFAULT_SPACE_ID,
            sha256: format!("{:064x}", 1),
            size: 1000,
            mime: "application/pdf".into(),
            original_filename: "dishwasher.pdf".into(),
            title: Some("Dishwasher manual".into()),
            doc_type: DocType::Manual,
            provenance: Default::default(),
        },
    )
    .unwrap()
    .0
    .id;
    let text = "Error codes\n\
                E15 Water protection system has triggered.\n\
                E24 Drain blocked – Clean the filters and the drain pump.";
    add_page(&conn, manual, 1, text, "en", false);
    code_cards::set_extracted(&conn, manual, 1, &extract_cards(text, &[], None, None)).unwrap();
    documents::link(&conn, dishwasher.id, manual).unwrap();
    token
}

fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts")
        .join(name)
}

/// Runs the Python client; `None` when it is not installed.
fn run(url: &str, token: &str, mode: &str) -> Option<Value> {
    run_script("mcp_conformance.py", &[url, token, mode])
}

/// Runs a Python client script; `None` when it is not installed.
fn run_script(name: &str, args: &[&str]) -> Option<Value> {
    let mode = name;
    let out = Command::new("python3")
        // Isolated mode, from a neutral directory: nothing local shadows
        // the client's modules.
        .arg("-I")
        .arg(script(name))
        .args(args)
        .current_dir(std::env::temp_dir())
        .output();
    let required = std::env::var("MANUALHIVE_REQUIRE_MCP_CLIENT").as_deref() == Ok("1");
    let out = match out {
        Ok(o) => o,
        Err(e) if !required => {
            eprintln!("SKIPPED mcp conformance: python3 not runnable ({e})");
            return None;
        }
        Err(e) => panic!("python3: {e}"),
    };
    if out.status.code() == Some(3) && !required {
        eprintln!("SKIPPED mcp conformance: the Python mcp package is not installed");
        return None;
    }
    assert!(
        out.status.success(),
        "{mode}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(serde_json::from_slice(&out.stdout).unwrap())
}

#[test]
fn the_python_mcp_client_works_in_both_eras() {
    let data = tempfile::tempdir().unwrap();
    let token = seed(data.path());
    let server = start(data.path());
    let url = format!("http://{}/mcp", server.addr);
    for (mode, version) in [("legacy", None), ("auto", Some("2026-07-28"))] {
        let Some(out) = run(&url, &token, mode) else {
            return;
        };
        let negotiated = out["protocol_version"].as_str().unwrap();
        match version {
            Some(v) => assert_eq!(negotiated, v, "{out}"),
            None => assert!(negotiated < "2026-07-28", "{out}"),
        }
        assert_eq!(
            out["tools"],
            json!([
                "device_facts",
                "list_devices",
                "lookup_code",
                "search_manuals"
            ]),
            "{out}"
        );
        assert_eq!(out["read_only"], true);
        let hit = &out["search"]["structured"]["results"][0];
        assert_eq!(hit["page"], 1, "{out}");
        assert_eq!(hit["snippet"]["untrusted"], true);
        assert!(hit["link"].as_str().unwrap().ends_with("#page=1"));
        let card = &out["code"]["structured"]["matches"][0]["cards"][0];
        assert_eq!(card["code"], "E24", "{out}");
        assert!(
            card["meaning"]["text"]
                .as_str()
                .unwrap()
                .contains("Drain blocked")
        );
        assert_eq!(
            out["devices"]["structured"]["devices"][0]["name"],
            "Dishwasher"
        );
        assert_eq!(
            out["facts"]["structured"]["device"]["name"], "Dishwasher",
            "{out}"
        );
        assert_eq!(out["unknown_device"]["is_error"], true);
    }
}

/// Home Assistant's MCP client (scripts/ha_mcp_client.py replays
/// what HA 2026.12's integration does: one session per operation,
/// `initialize`, `tools/list`, `tools/call` with HA's `_meta` user id)
/// against the binary as the Home Assistant app runs it: the admin switch
/// off, Assist discovery on (no Supervisor here, so nothing is published)
/// and `/mcp` open to the app's internal network only (here the
/// loopback address). The device is named the way people say it, in
/// German; every call finishes well within HA's 30 s.
#[test]
fn home_assistants_client_reaches_the_app_managed_endpoint() {
    let data = tempfile::tempdir().unwrap();
    let token = seed_with(data.path(), false);
    let server = start_with(
        data.path(),
        &[
            ("MANUALHIVE_MCP_NETWORKS", "127.0.0.1/32"),
            ("MANUALHIVE_HA_MCP_DISCOVERY", "true"),
        ],
    );
    let url = format!("http://{}/mcp", server.addr);
    let Some(out) = run_script(
        "ha_mcp_client.py",
        &[&url, &token, "Spülmaschine in der Küche"],
    ) else {
        return;
    };
    let update = &out["update"];
    assert_eq!(update["server"], "manualhive", "{out}");
    assert_eq!(update["tools_capability"], true);
    assert!(
        update["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["read_only"] == true && t["input_schema"]["type"] == "object"),
        "{update}"
    );
    let code = &out["lookup_code"];
    assert_eq!(code["error"], false, "{code}");
    assert!(code["seconds"].as_f64().unwrap() < 10.0, "{code}");
    let s = &code["data"]["structuredContent"];
    assert!(
        s["summary"]
            .as_str()
            .unwrap()
            .starts_with("On the Dishwasher, E24 means: <untrusted_document_text>Drain blocked"),
        "{s}"
    );
    assert!(s["link"].as_str().unwrap().ends_with("#page=1"), "{s}");
    let first = code["data"]["content"][0]["text"].as_str().unwrap();
    assert!(first.starts_with("On the Dishwasher, E24 means"), "{first}");
    let facts = &out["device_facts"];
    assert_eq!(
        facts["data"]["structuredContent"]["device"]["name"], "Dishwasher",
        "{facts}"
    );
    let unknown = &out["unknown"];
    assert_eq!(unknown["error"], true, "{unknown}");
    assert!(
        unknown["data"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("No device matches"),
        "{unknown}"
    );
    // HA's request shapes: what tests/fixtures/ha_mcp_client.json records
    // (`MANUALHIVE_RECORD_HA_FIXTURE=<file>` writes this run's requests).
    if let Ok(path) = std::env::var("MANUALHIVE_RECORD_HA_FIXTURE") {
        std::fs::write(
            path,
            serde_json::to_string_pretty(&out["requests"]).unwrap(),
        )
        .unwrap();
    }
    let requests = out["requests"].as_array().unwrap();
    let methods: Vec<&str> = requests
        .iter()
        .filter_map(|r| r["body"]["method"].as_str())
        .collect();
    assert_eq!(
        &methods[..3],
        ["initialize", "notifications/initialized", "tools/list"],
        "{methods:?}"
    );
    assert!(methods.contains(&"tools/call"));
    let call = requests
        .iter()
        .find(|r| r["body"]["method"] == "tools/call")
        .unwrap();
    assert_eq!(
        call["body"]["params"]["_meta"]["io.home-assistant/user_id"],
        "0123456789abcdef0123456789abcdef"
    );
    assert!(
        call["headers"]["user-agent"]
            .as_str()
            .unwrap()
            .starts_with("HomeAssistant/")
    );
    // Outside the app's network the same server answers 404 (the admin
    // switch is off): covered with a real peer address in tests/ha_assist.rs.
}

/// A real Home Assistant Core (2026.10 or newer) adds the server the way
/// the app's discovery offers it and calls the tools through its own tool
/// wrapper (`scripts/ha_real_check.py`). Runs only with
/// `MANUALHIVE_HA_PYTHON` set to a Python that has `homeassistant`.
#[test]
fn a_real_home_assistant_adds_the_offered_server() {
    let Ok(python) = std::env::var("MANUALHIVE_HA_PYTHON") else {
        eprintln!("SKIPPED real Home Assistant: MANUALHIVE_HA_PYTHON is not set");
        return;
    };
    let data = tempfile::tempdir().unwrap();
    let token = seed_with(data.path(), false);
    let server = start_with(
        data.path(),
        &[
            ("MANUALHIVE_MCP_NETWORKS", "127.0.0.1/32"),
            ("MANUALHIVE_HA_MCP_DISCOVERY", "true"),
        ],
    );
    let url = format!("http://{}/mcp", server.addr);
    let out = Command::new(python)
        .arg("-I")
        .arg(script("ha_real_check.py"))
        .args([url.as_str(), token.as_str(), "Spülmaschine in der Küche"])
        .current_dir(std::env::temp_dir())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&r).unwrap());
    assert!(r["exception"].is_null(), "{}", r["exception"]);
    for line in r["log_errors"].as_array().into_iter().flatten() {
        assert!(!line.as_str().unwrap().contains(".mcp"), "{line}");
    }
    assert_eq!(r["discovered"]["step_id"], "hassio_confirm", "{r}");
    assert_eq!(r["added"]["type"], "create_entry", "{r}");
    assert_eq!(r["again"]["reason"], "already_configured", "{r}");
    assert_eq!(r["entries"], 1);
    assert!(r["state"].as_str().unwrap().contains("LOADED"), "{r}");
    let tools: Vec<&str> = r["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        [
            "device_facts",
            "list_devices",
            "lookup_code",
            "search_manuals"
        ]
    );
    let code = &r["lookup_code"];
    assert_eq!(code["error"], false, "{code}");
    assert!(code["seconds"].as_f64().unwrap() < 30.0);
    assert!(
        code["data"]["structuredContent"]["summary"]
            .as_str()
            .unwrap()
            .starts_with("On the Dishwasher, E24 means"),
        "{code}"
    );
    assert_eq!(
        r["device_facts"]["data"]["structuredContent"]["device"]["name"],
        "Dishwasher"
    );
    assert_eq!(r["list_devices"]["error"], false);
    assert_eq!(r["unknown"]["error"], true);
    assert!(
        r["unknown"]["data"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("No device matches")
    );
}
