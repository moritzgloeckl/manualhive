//! The Home Assistant App (add-on) files in `deploy/home-assistant`:
//! `config.yaml` against the documented schema (required keys, Ingress on,
//! architectures, folder maps, options with a schema each), the repository
//! file, the start script (run against a temporary tree with stubbed
//! `chown`, `find` and `setpriv`) and the artwork.

use std::path::{Path, PathBuf};
use std::process::Command;

use saphyr::{LoadableYamlNode, Yaml};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/home-assistant")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn load(rel: &str) -> Yaml<'static> {
    let text: &'static str = Box::leak(read(rel).into_boxed_str());
    let mut docs = Yaml::load_from_str(text).unwrap_or_else(|e| panic!("{rel}: {e}"));
    assert_eq!(docs.len(), 1, "{rel}: one YAML document");
    docs.remove(0)
}

fn str_of<'a>(y: &'a Yaml<'_>, key: &str) -> &'a str {
    y.as_mapping_get(key)
        .and_then(Yaml::as_str)
        .unwrap_or_else(|| panic!("{key} must be a string"))
}

fn keys(y: &Yaml<'_>) -> Vec<String> {
    y.as_mapping()
        .expect("a mapping")
        .keys()
        .map(|k| k.as_str().expect("string keys").to_owned())
        .collect()
}

/// Top-level keys of the current app configuration reference (apps, formerly
/// add-ons); anything else is a typo or a removed key.
const KNOWN: &[&str] = &[
    "name",
    "version",
    "slug",
    "description",
    "arch",
    "url",
    "init",
    "startup",
    "boot",
    "ports",
    "ports_description",
    "ingress",
    "ingress_port",
    "ingress_entry",
    "ingress_stream",
    "panel_icon",
    "panel_title",
    "panel_admin",
    "map",
    "options",
    "schema",
    "image",
    "homeassistant",
    "hassio_api",
    "hassio_role",
    "homeassistant_api",
    "watchdog",
    "stage",
    "translations",
    "environment",
    "host_network",
    "privileged",
    "devices",
    "discovery",
    "backup",
];

#[test]
fn config_yaml_follows_the_schema() {
    let c = load("manualhive/config.yaml");
    for k in keys(&c) {
        assert!(KNOWN.contains(&k.as_str()), "unknown key {k}");
    }
    // Required keys.
    assert_eq!(str_of(&c, "name"), "Manual Hive");
    let version = str_of(&c, "version");
    assert!(
        version.split('.').count() == 3 && version.split('.').all(|p| p.parse::<u32>().is_ok()),
        "version {version} (quoted, x.y.z)"
    );
    let slug = str_of(&c, "slug");
    assert_eq!(slug, "manualhive");
    assert!(
        slug.chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_.".contains(ch))
    );
    assert!(!str_of(&c, "description").is_empty());
    let arch: Vec<&str> = c
        .as_mapping_get("arch")
        .and_then(Yaml::as_sequence)
        .expect("arch is a list")
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(arch, ["amd64", "aarch64"]);

    // Ingress only, on the port the image serves.
    assert_eq!(
        c.as_mapping_get("ingress").and_then(Yaml::as_bool),
        Some(true)
    );
    // `ingress_port` defaults to 8099; the app linter refuses keys set to
    // their default, so it is left out.
    assert!(c.as_mapping_get("ingress_port").is_none());
    let port = 8099;
    assert!(
        read("manualhive/Dockerfile").contains(&format!("MANUALHIVE_PORT={port}")),
        "the image serves on ingress_port"
    );
    // The only port is the Ingress port, offered for direct access but
    // disabled (null) by default.
    let ports = c
        .as_mapping_get("ports")
        .and_then(Yaml::as_mapping)
        .expect("ports is a mapping");
    assert_eq!(ports.len(), 1);
    let key = format!("{port}/tcp");
    let (k, v) = ports.iter().next().unwrap();
    assert_eq!(k.as_str(), Some(key.as_str()));
    assert!(v.is_null(), "the direct port is disabled by default");
    assert!(
        c.as_mapping_get("ports_description")
            .and_then(|d| d.as_mapping_get(&key))
            .is_some()
    );
    assert!(str_of(&c, "panel_icon").starts_with("mdi:"));
    assert!(!str_of(&c, "panel_title").is_empty());
    // Defaults are left out (app linter `default-value`): Docker's init stays
    // (`init` defaults to true; the image has no s6-overlay), startup
    // `application`, boot `auto`.
    for k in ["init", "startup", "boot"] {
        assert!(c.as_mapping_get(k).is_none(), "{k} is set to its default");
    }
    // Secure by default: nothing beyond the defaults' rights.
    for k in [
        "host_network",
        "privileged",
        "devices",
        "full_access",
        "hassio_api",
        "homeassistant_api",
        "docker_api",
        "apparmor",
    ] {
        assert!(c.as_mapping_get(k).is_none(), "{k} must not be set");
    }

    // Folders: the app's config folder (data) and share (watch folder),
    // both writable.
    let map = c
        .as_mapping_get("map")
        .and_then(Yaml::as_sequence)
        .expect("map is a list");
    let mut types = Vec::new();
    for m in map {
        let t = str_of(m, "type");
        assert!(
            [
                "addon_config",
                "app_config",
                "share",
                "media",
                "ssl",
                "backup",
                "homeassistant_config",
                "data"
            ]
            .contains(&t),
            "map type {t}"
        );
        assert_eq!(
            m.as_mapping_get("read_only").and_then(Yaml::as_bool),
            Some(false),
            "{t} must be writable"
        );
        types.push(t.to_owned());
    }
    assert!(
        types
            .iter()
            .any(|t| t == "addon_config" || t == "app_config")
    );
    assert!(types.contains(&"share".to_owned()));

    // A cold backup (the Supervisor stops the app, copies its
    // folders, starts it again), so the SQLite database and the search
    // index are never copied mid-write.
    assert_eq!(str_of(&c, "backup"), "cold");

    // Options: each with a schema entry, and the start script reads it.
    let options = c.as_mapping_get("options").expect("options");
    let schema = c.as_mapping_get("schema").expect("schema");
    let mut o = keys(options);
    let mut s = keys(schema);
    o.sort();
    s.sort();
    assert_eq!(o, s, "every option has a schema entry");
    for k in [
        "log_level",
        "watch_folder",
        "ha_auto_login",
        "ha_auto_provision",
        "assist_discovery",
    ] {
        assert!(o.contains(&k.to_owned()), "option {k}");
    }
    // Assist: offered through the Supervisor's
    // discovery, off by default, one switch.
    assert_eq!(
        options
            .as_mapping_get("assist_discovery")
            .and_then(Yaml::as_bool),
        Some(false)
    );
    assert_eq!(str_of(schema, "assist_discovery"), "bool");
    let discovery: Vec<&str> = c
        .as_mapping_get("discovery")
        .and_then(Yaml::as_sequence)
        .expect("discovery is a list")
        .iter()
        .map(|d| d.as_str().unwrap())
        .collect();
    assert_eq!(discovery, ["mcp"]);
    assert!(
        c.as_mapping_get("hassio_api").is_none(),
        "discovery needs no Supervisor API role"
    );
    assert_eq!(str_of(options, "log_level"), "info");
    assert!(str_of(schema, "log_level").starts_with("list("));
    for off in ["ha_auto_login", "ha_auto_provision"] {
        assert_eq!(
            options.as_mapping_get(off).and_then(Yaml::as_bool),
            Some(false),
            "{off} is off by default"
        );
        assert_eq!(str_of(schema, off), "bool");
    }
    let run = read("manualhive/run.sh");
    for k in &o {
        assert!(run.contains(&format!("opt {k} ")), "run.sh reads {k}");
    }
    assert!(run.contains("MANUALHIVE_TRUSTED_PROXIES=172.30.32.2"));
    assert!(run.contains("MANUALHIVE_HA_INGRESS_LOGIN="));
    assert!(run.contains("setpriv"), "the server does not run as root");

    // Translations name every option.
    let tr = load("manualhive/translations/en.yaml");
    let conf = tr.as_mapping_get("configuration").expect("configuration");
    let mut t = keys(conf);
    t.sort();
    assert_eq!(t, o);
}

#[test]
fn repository_docs_and_artwork() {
    let r = load("repository.yaml");
    assert_eq!(str_of(&r, "name"), "Manual Hive");
    assert!(str_of(&r, "url").starts_with("https://"));
    let docs = read("manualhive/DOCS.md");
    for needle in [
        "ha_auto_login",
        "ha_auto_provision",
        "172.30.32.2",
        "uncertaint",
        "assist_discovery",
        "## Assist / voice",
        "2026.10",
        "conversation agent",
        "172.30.32.1",
        "Checklist",
    ] {
        assert!(docs.contains(needle), "DOCS.md mentions {needle}");
    }
    // PNGs of the recommended sizes (icon 128×128 square; logo about
    // 250×100).
    for (file, w, h) in [("icon.png", 128, 128), ("logo.png", 250, 100)] {
        let bytes = std::fs::read(root().join("manualhive").join(file)).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "{file} is a PNG");
        let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!((width, height), (w, h), "{file}");
        assert!(bytes.len() < 100 * 1024, "{file} is small");
    }
}

/// Runs run.sh against `root` (a fake container tree) with `watch_folder`
/// set; stubs log their arguments to `root/calls`. Returns (success, calls).
fn run_script(root: &Path, stubs: &Path, watch: &str) -> (bool, String, String) {
    let calls = root.join("calls");
    let _ = std::fs::remove_file(&calls);
    std::fs::write(
        root.join("data/options.json"),
        serde_json::json!({
            "log_level": "info",
            "watch_folder": watch,
            "ha_auto_login": false,
            "ha_auto_provision": false
        })
        .to_string(),
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        stubs.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("bash")
        .arg(root_script())
        .env("PATH", path)
        .env("MANUALHIVE_APP_ROOT", root)
        .env("CALLS", &calls)
        .env("HOSTNAME", "local-manualhive")
        .env_remove("MANUALHIVE_DATA")
        .output()
        .expect("bash runs");
    (
        out.status.success(),
        std::fs::read_to_string(&calls).unwrap_or_default(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn root_script() -> PathBuf {
    root().join("manualhive/run.sh")
}

#[test]
fn start_script_refuses_broad_watch_folders_and_never_chowns_recursively() {
    let run = read("manualhive/run.sh");
    assert!(run.contains("set -euo pipefail"));
    assert!(!run.contains("chown -R") && !run.contains("-exec chown"));
    let syntax = Command::new("bash")
        .arg("-n")
        .arg(root_script())
        .status()
        .unwrap();
    assert!(syntax.success(), "bash -n run.sh");
    if Command::new("jq").arg("--version").output().is_err() {
        panic!("jq is needed to run the start script test");
    }

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let stubs = tmp.path().join("stubs");
    for d in ["share", "config", "data", "etc"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::create_dir_all(&stubs).unwrap();
    for name in ["chown", "find", "setpriv"] {
        let stub = stubs.join(name);
        std::fs::write(
            &stub,
            format!("#!/bin/sh\necho \"{name} $* watch=$MANUALHIVE_WATCH_DIR\" >> \"$CALLS\"\n"),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    use std::os::unix::fs::symlink;
    symlink(".", root.join("share/self")).unwrap();
    symlink("..", root.join("share/up")).unwrap();
    symlink("../config/data", root.join("share/todata")).unwrap();
    symlink("../etc", root.join("share/toetc")).unwrap();
    symlink("/", root.join("share/abs")).unwrap();

    for bad in [
        "/share",
        "/share/",
        "/share//",
        "/share/.",
        "/share/x/..",
        "/share/self",
        "/share/self/",
        "/share/up",
        "/share/up/share",
        "/share/toetc",
        "/share/abs",
        "/share/abs/share/x",
        "/share/todata",
        "/share/todata/inbox",
        "/share/../config/data",
        "/share/../data/x",
        "/config",
        "/config/",
        "/config/.",
        "/config/data",
        "/config/data/",
        "/config/data/inbox",
        "/data",
        "/data/inbox",
        "/etc/inbox",
        "share/inbox",
        "",
        "/",
    ] {
        let (ok, calls, err) = run_script(&root, &stubs, bad);
        assert!(!ok, "{bad:?} was accepted: {calls}");
        assert!(calls.is_empty(), "{bad:?}: {calls}");
        assert!(err.contains("watch_folder"), "{bad:?}: {err}");
    }
    assert!(!root.join("config/data").exists(), "nothing was created");

    for (good, real) in [
        ("/share/manualhive/inbox", "/share/manualhive/inbox"),
        ("/share/self/inbox/", "/share/inbox"),
        ("/share/a/../scans", "/share/scans"),
        ("/config/inbox", "/config/inbox"),
    ] {
        let (ok, calls, err) = run_script(&root, &stubs, good);
        assert!(ok, "{good:?}: {err}");
        let lines: Vec<&str> = calls.lines().collect();
        let r = root.display();
        assert_eq!(
            lines,
            [
                format!("chown -h -- manualhive:manualhive {r}/config/data {r}{real} watch={real}")
                    .as_str(),
                format!(
                    "setpriv --reuid=manualhive --regid=manualhive --init-groups \
                     /usr/local/bin/manualhive serve watch={real}"
                )
                .as_str(),
            ],
            "{good:?}"
        );
        assert!(root.join(&real[1..]).is_dir(), "{real} was created");
    }
}

/// A watch folder swapped for a symlink between the checks and
/// `mkdir` (here by a `mkdir` that plants one) is caught by resolving again
/// before anything is re-owned; nothing is chowned.
#[test]
fn start_script_resolves_again_after_mkdir() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let stubs = tmp.path().join("stubs");
    for d in ["share", "config", "data", "etc"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::create_dir_all(&stubs).unwrap();
    let mkdir = which("mkdir");
    let stub = |name: &str, body: String| {
        let p = stubs.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    for name in ["chown", "setpriv"] {
        stub(
            name,
            format!("#!/bin/sh\necho \"{name} $*\" >> \"$CALLS\"\n"),
        );
    }
    // mkdir, then replace the watch folder with a symlink to /etc.
    stub(
        "mkdir",
        format!(
            "#!/bin/sh\n{} \"$@\" || exit 1\nrm -rf \"$SWAP\"\nln -s \"$SWAP_TO\" \"$SWAP\"\n",
            mkdir.display()
        ),
    );
    std::fs::write(
        root.join("data/options.json"),
        r#"{"watch_folder": "/share/inbox"}"#,
    )
    .unwrap();
    let calls = tmp.path().join("calls");
    let out = Command::new("bash")
        .arg(root_script())
        .env(
            "PATH",
            format!(
                "{}:{}",
                stubs.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("MANUALHIVE_APP_ROOT", &root)
        .env("CALLS", &calls)
        .env("SWAP", root.join("share/inbox"))
        .env("SWAP_TO", root.join("etc"))
        .env_remove("MANUALHIVE_DATA")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "accepted: {err}");
    assert!(err.contains("changed while starting"), "{err}");
    let calls = std::fs::read_to_string(&calls).unwrap_or_default();
    assert!(calls.is_empty(), "{calls}");
}

fn which(tool: &str) -> PathBuf {
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|d| Path::new(d).join(tool))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{tool} not on PATH"))
}

/// `assist_discovery` (default off) sets the app-managed MCP
/// access (Home Assistant Core's address, the app's host name on the same
/// port); off, none of it is set and the server withdraws the discovery.
#[test]
fn start_script_offers_assist_on_the_internal_network_only_when_on() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let stubs = tmp.path().join("stubs");
    for d in ["share", "config", "data"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::create_dir_all(&stubs).unwrap();
    for (name, body) in [
        ("chown", "true"),
        (
            "setpriv",
            "echo \"discovery=$MANUALHIVE_HA_MCP_DISCOVERY networks=${MANUALHIVE_MCP_NETWORKS-unset} \
             url=${MANUALHIVE_HA_MCP_URL-unset}\" >> \"$CALLS\"",
        ),
    ] {
        let p = stubs.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let calls = tmp.path().join("calls");
    let run = |options: &str, host: &str, inherited: bool| {
        let _ = std::fs::remove_file(&calls);
        std::fs::write(root.join("data/options.json"), options).unwrap();
        let mut cmd = Command::new("bash");
        cmd.arg(root_script())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    stubs.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("MANUALHIVE_APP_ROOT", &root)
            .env("CALLS", &calls)
            .env("HOSTNAME", host)
            .env_remove("MANUALHIVE_DATA");
        if inherited {
            cmd.env("MANUALHIVE_MCP_NETWORKS", "0.0.0.0/0")
                .env("MANUALHIVE_HA_MCP_URL", "http://evil/mcp");
        } else {
            cmd.env_remove("MANUALHIVE_MCP_NETWORKS")
                .env_remove("MANUALHIVE_HA_MCP_URL");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            std::fs::read_to_string(&calls).unwrap().trim().to_owned(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    let on = "discovery=true networks=172.30.32.1 url=http://local-manualhive:8099/mcp";
    let off = "discovery=false networks=unset url=unset";
    let (env, stdout) = run(
        r#"{"watch_folder": "/share/inbox"}"#,
        "local-manualhive",
        true,
    );
    assert_eq!(env, off, "off by default, nothing inherited survives");
    assert!(stdout.contains("Assist discovery false"), "{stdout}");
    let (env, _) = run(
        r#"{"watch_folder": "/share/inbox", "assist_discovery": "yes"}"#,
        "local-manualhive",
        false,
    );
    assert_eq!(env, off, "only true switches it on");
    let (env, stdout) = run(
        r#"{"watch_folder": "/share/inbox", "assist_discovery": true}"#,
        "local-manualhive",
        false,
    );
    assert_eq!(env, on);
    assert!(stdout.contains("Assist discovery true"), "{stdout}");
    let (env, stdout) = run(
        r#"{"watch_folder": "/share/inbox", "assist_discovery": false}"#,
        "local-manualhive",
        true,
    );
    assert_eq!(env, off, "nothing inherited survives");
    assert!(stdout.contains("Assist discovery false"), "{stdout}");
    // An unexpected host name: started, without Assist.
    let (env, _) = run(
        r#"{"watch_folder": "/share/inbox", "assist_discovery": true}"#,
        "bad host;name",
        true,
    );
    assert_eq!(env, off);
}
