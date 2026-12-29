//! The app-store packages (`deploy/umbrel`, `deploy/yunohost`):
//! the rules each store states for a package and this project's own
//! (secure by default: never root, no privileges, a private data folder, the
//! release version everywhere). The stores' own linters and the runtime
//! smoke tests are `scripts/package-lint.sh` and `scripts/package-smoke.sh`.

use std::path::{Path, PathBuf};
use std::process::Command;

use saphyr::{LoadableYamlNode, Yaml};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn yaml(rel: &str) -> Yaml<'static> {
    let text: &'static str = Box::leak(read(rel).into_boxed_str());
    let mut docs = Yaml::load_from_str(text).unwrap_or_else(|e| panic!("{rel}: {e}"));
    assert_eq!(docs.len(), 1, "{rel}: one YAML document");
    docs.remove(0)
}

fn get<'a>(y: &'a Yaml<'static>, key: &str) -> &'a Yaml<'static> {
    y.as_mapping_get(key)
        .unwrap_or_else(|| panic!("missing key {key}"))
}

fn string(y: &Yaml<'_>, key: &str) -> String {
    match y.as_mapping_get(key) {
        Some(v) if v.as_str().is_some() => v.as_str().unwrap().to_owned(),
        Some(v) if v.as_integer().is_some() => v.as_integer().unwrap().to_string(),
        other => panic!("{key} must be a string, got {other:?}"),
    }
}

/// The workspace version (`version = "x.y.z"` in Cargo.toml).
fn release() -> String {
    read("Cargo.toml")
        .lines()
        .find_map(|l| l.strip_prefix("version = \""))
        .and_then(|l| l.strip_suffix('"'))
        .expect("workspace version")
        .to_owned()
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o111 != 0
}

// --- Umbrel ---------------------------------------------------------------------

#[test]
fn umbrel_manifest_has_the_store_fields() {
    let m = yaml("deploy/umbrel/manualhive/umbrel-app.yml");
    for key in [
        "manifestVersion",
        "id",
        "category",
        "name",
        "version",
        "tagline",
        "description",
        "developer",
        "website",
        "dependencies",
        "repo",
        "support",
        "port",
        "gallery",
        "path",
        "submitter",
        "submission",
    ] {
        assert!(
            m.as_mapping_get(key).is_some(),
            "umbrel-app.yml lacks {key}"
        );
    }
    // The id is the package folder's name.
    assert_eq!(string(&m, "id"), "manualhive");
    assert_eq!(string(get(&m, "storage"), "dataRoot"), "data");
    assert!(
        [
            "ai",
            "automation",
            "bitcoin",
            "crypto",
            "developer",
            "files",
            "finance",
            "media",
            "networking",
            "social"
        ]
        .contains(&string(&m, "category").as_str())
    );
    assert_eq!(string(&m, "version"), release());
    let port = get(&m, "port").as_integer().expect("port is a number");
    // Not a umbrelOS port (80, 443, 2000), not the VM range, not the HA app's.
    assert!((1024..40000).contains(&port) && port != 2000 && port != 8099);
    assert_eq!(string(&m, "path"), "");
    // No default credentials: the first account is made on the setup page,
    // which the Umbrel login protects.
    assert_eq!(string(&m, "defaultUsername"), "");
    assert_eq!(string(&m, "defaultPassword"), "");
    assert!(
        get(&m, "gallery")
            .as_sequence()
            .is_some_and(|g| g.is_empty())
    );
    for key in ["website", "repo", "support"] {
        assert!(string(&m, key).starts_with("https://github.com/moritzgloeckl/manualhive"));
    }
    assert!(m.as_mapping_get("permissions").is_none(), "no permissions");
    assert!(
        string(&m, "description").starts_with("First start:"),
        "first-run note at the top"
    );
}

#[test]
fn umbrel_compose_is_secure_by_default() {
    let c = yaml("deploy/umbrel/manualhive/docker-compose.yml");
    let services = get(&c, "services");
    let proxy = get(get(services, "app_proxy"), "environment");
    assert_eq!(string(proxy, "APP_HOST"), "manualhive_web_1");
    // Umbrel's login stays on (the default; never switched off here).
    assert!(proxy.as_mapping_get("PROXY_AUTH_ADD").is_none());
    assert!(proxy.as_mapping_get("PROXY_AUTH_WHITELIST").is_none());
    let names: Vec<&str> = services
        .as_mapping()
        .unwrap()
        .keys()
        .map(|k| k.as_str().unwrap())
        .collect();
    assert_eq!(names, ["app_proxy", "web"]);

    let web = get(services, "web");
    let image = string(web, "image");
    let (name, digest) = image.split_once('@').expect("pinned by digest");
    assert_eq!(
        name,
        format!("ghcr.io/moritzgloeckl/manualhive:{}", release())
    );
    let hex = digest.strip_prefix("sha256:").expect("sha256 digest");
    assert!(hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(string(web, "user"), "1000:1000", "never root");
    assert_eq!(string(web, "restart"), "on-failure");
    for forbidden in [
        "privileged",
        "network_mode",
        "ports",
        "devices",
        "cap_add",
        "pid",
        "ipc",
        "build",
        "container_name",
    ] {
        assert!(
            web.as_mapping_get(forbidden).is_none(),
            "web must not set {forbidden}"
        );
    }
    let caps: Vec<&str> = get(web, "cap_drop")
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(caps, ["ALL"]);
    let sec: Vec<&str> = get(web, "security_opt")
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(sec, ["no-new-privileges:true"]);
    let env = get(web, "environment");
    assert_eq!(string(proxy, "APP_PORT"), string(env, "MANUALHIVE_PORT"));
    // The server creates its library folder itself (0700) inside the
    // mounted folder.
    let data = string(env, "MANUALHIVE_DATA");
    assert!(data.starts_with("/data/") && data.len() > "/data/".len());
    let volumes = get(web, "volumes").as_sequence().unwrap();
    assert_eq!(volumes.len(), 1);
    let volume = volumes[0].as_str().unwrap();
    let (host, target) = volume.split_once(':').unwrap();
    assert_eq!(target, "/data");
    let rel = host
        .strip_prefix("${APP_DATA_DIR}/data/")
        .expect("a bind mount below ${APP_DATA_DIR}/data");
    // umbrelOS needs the mounted folder in the package (an empty folder is
    // kept with .gitkeep).
    assert!(
        repo()
            .join("deploy/umbrel/manualhive/data")
            .join(rel)
            .join(".gitkeep")
            .is_file(),
        "{rel}/.gitkeep"
    );
    assert!(c.as_mapping_get("networks").is_none());
    assert!(c.as_mapping_get("volumes").is_none(), "no named volumes");
}

// --- every package ---------------------------------------------------------------

/// The packages and their docs name the publishing account
/// (`ghcr.io/moritzgloeckl/manualhive`, `github.com/moritzgloeckl/manualhive`);
/// no `OWNER` placeholder is left.
#[test]
fn packages_name_the_publishing_account() {
    let files = [
        "README.md",
        "deploy/home-assistant/repository.yaml",
        "deploy/home-assistant/manualhive/config.yaml",
        "deploy/home-assistant/manualhive/DOCS.md",
        "deploy/home-assistant/manualhive/Dockerfile",
        "deploy/unraid/manualhive.xml",
        "deploy/unraid/README.md",
        "deploy/umbrel/README.md",
        "deploy/umbrel/manualhive/umbrel-app.yml",
        "deploy/umbrel/manualhive/docker-compose.yml",
        "deploy/yunohost/README.md",
        "deploy/yunohost/manifest.toml",
        "scripts/package-lint.sh",
    ];
    for f in files {
        let text = read(f);
        let placeholder = text
            .match_indices("OWNER")
            .any(|(i, _)| !text[..i].ends_with('F') && !text[i..].starts_with("OWNER_LC"));
        assert!(!placeholder, "{f} still has the OWNER placeholder");
    }
    for (f, needle) in [
        (
            "deploy/unraid/manualhive.xml",
            "ghcr.io/moritzgloeckl/manualhive:latest",
        ),
        (
            "deploy/umbrel/manualhive/docker-compose.yml",
            "ghcr.io/moritzgloeckl/manualhive:",
        ),
        (
            "deploy/home-assistant/manualhive/config.yaml",
            "url: https://github.com/moritzgloeckl/manualhive\n",
        ),
        (
            "deploy/home-assistant/repository.yaml",
            "https://github.com/moritzgloeckl/manualhive",
        ),
        (
            "deploy/yunohost/manifest.toml",
            "https://github.com/moritzgloeckl/manualhive/releases/",
        ),
    ] {
        assert!(read(f).contains(needle), "{f} lacks {needle}");
    }
}

/// The version strings outside the store manifests agree with Cargo.toml:
/// `web/package.json`, the newest entry of the Unraid
/// template's `<Changes>` and the newest entry of the Home Assistant app's
/// CHANGELOG.md. The app's `config.yaml` version and Dockerfile
/// `BUILD_VERSION` are set by the release workflow, so they are not compared.
#[test]
fn other_version_strings_match_the_workspace() {
    let release = release();

    let package: serde_json::Value =
        serde_json::from_str(&read("web/package.json")).expect("web/package.json");
    assert_eq!(package["version"].as_str(), Some(release.as_str()));

    let xml = read("deploy/unraid/manualhive.xml");
    let doc = roxmltree::Document::parse(&xml).expect("Unraid template");
    let changes = doc
        .descendants()
        .find(|n| n.has_tag_name("Changes"))
        .and_then(|n| n.text())
        .expect("Unraid <Changes>");
    let newest = changes
        .lines()
        .find_map(|l| l.trim().strip_prefix("### "))
        .expect("a ### entry in <Changes>");
    assert_eq!(newest.trim(), release, "newest Unraid <Changes> entry");

    let ha = read("deploy/home-assistant/manualhive/CHANGELOG.md");
    let newest = ha
        .lines()
        .find_map(|l| l.strip_prefix("## "))
        .expect("a ## entry in the app's CHANGELOG.md");
    assert_eq!(
        newest.trim(),
        release,
        "newest Home Assistant app CHANGELOG entry"
    );
}

// --- YunoHost -------------------------------------------------------------------

/// `key = "value"` of a TOML file (first match, any table).
fn toml_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.trim().split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_owned())
    })
}

#[test]
fn yunohost_manifest_is_packaging_v2_with_safe_defaults() {
    let m = read("deploy/yunohost/manifest.toml");
    assert_eq!(toml_value(&m, "packaging_format").as_deref(), Some("2"));
    assert_eq!(toml_value(&m, "id").as_deref(), Some("manualhive"));
    assert_eq!(
        toml_value(&m, "version"),
        Some(format!("{}~ynh1", release()))
    );
    assert_eq!(toml_value(&m, "license").as_deref(), Some("MIT"));
    assert_eq!(toml_value(&m, "helpers_version").as_deref(), Some("2.1"));
    assert_eq!(
        toml_value(&m, "architectures").as_deref(),
        Some(r#"["amd64", "arm64"]"#)
    );
    // The app sits behind the YunoHost login until the admin opens it.
    let permission = m
        .split("[install.init_main_permission]")
        .nth(1)
        .expect("init_main_permission");
    assert_eq!(
        toml_value(permission, "default").as_deref(),
        Some("all_users")
    );
    // SSOwat must not add `Authorization: Basic <user>:-`: Manual Hive takes
    // an Authorization header as the request's credentials and would refuse
    // every signed-in YunoHost user (scripts/package-smoke.sh
    // checks it behind a stand-in for SSOwat).
    let permissions = m
        .split("[resources.permissions]")
        .nth(1)
        .expect("resources.permissions")
        .split("\n    [")
        .next()
        .unwrap();
    assert_eq!(
        toml_value(permissions, "main.auth_header").as_deref(),
        Some("false")
    );
    // The catalog entry (category is the catalog's, not the manifest's).
    let entry = read("deploy/yunohost-catalog-entry.toml");
    assert_eq!(
        toml_value(&entry, "category").as_deref(),
        Some("productivity_and_management")
    );
    assert_eq!(
        toml_value(&entry, "url").as_deref(),
        Some("https://github.com/moritzgloeckl/manualhive_ynh")
    );
    // Served at the root of its own domain: no path question.
    assert!(!m.contains("[install.path]"));
    // The release tarballs of this version, one per architecture.
    for arch in ["amd64", "arm64"] {
        let url = toml_value(&m, &format!("{arch}.url")).expect("url");
        assert_eq!(
            url,
            format!(
                "https://github.com/moritzgloeckl/manualhive/releases/download/v{v}/manualhive-{v}-linux-{arch}.tar.gz",
                v = release()
            )
        );
        let sha = toml_value(&m, &format!("{arch}.sha256")).expect("sha256");
        assert!(sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()));
    }
    for resource in [
        "[resources.system_user]",
        "[resources.install_dir]",
        "[resources.data_dir]",
        "[resources.permissions]",
        "[resources.ports]",
        "[resources.apt]",
    ] {
        assert!(m.contains(resource), "{resource}");
    }
    assert!(m.contains("tesseract-ocr"));
}

#[test]
fn yunohost_scripts_and_configuration() {
    let root = repo().join("deploy/yunohost");
    for script in [
        "install",
        "remove",
        "upgrade",
        "backup",
        "restore",
        "change_url",
    ] {
        let path = root.join("scripts").join(script);
        let text = read(&format!("deploy/yunohost/scripts/{script}"));
        assert!(text.starts_with("#!/bin/bash\n"), "{script}");
        #[cfg(unix)]
        assert!(executable(&path), "{script} is executable");
        let common = if ["backup", "restore"].contains(&script) {
            "source ../settings/scripts/_common.sh"
        } else {
            "source _common.sh"
        };
        assert!(text.contains(common), "{script} sources _common.sh");
        assert!(text.contains("source /usr/share/yunohost/helpers"));
        assert!(
            !text.contains("echo \"$password"),
            "{script} prints the password"
        );
    }
    let install = read("deploy/yunohost/scripts/install");
    assert!(install.contains("manualhive_create_admin \"$port\" \"$admin\" \"$password\""));
    // The password never appears on a command line (only in the environment
    // of the one process that writes the request body to curl's stdin).
    let common = read("deploy/yunohost/scripts/_common.sh");
    assert!(common.contains("MH_SETUP_PASSWORD=\"$password\" python3"));
    assert!(common.contains("--data-binary @-"));
    let restore = read("deploy/yunohost/scripts/restore");
    assert!(restore.contains("manualhive_use_snapshot \"$data_dir\" \"./manualhive-db.sqlite\""));
    assert!(restore.contains("reindex"));
    // The consistent copy goes into the backup's working folder (removed by
    // YunoHost after the archive is made), made as the app's user so the
    // database's -wal/-shm files never belong to root.
    let backup = read("deploy/yunohost/scripts/backup");
    assert!(
        backup.contains("manualhive_snapshot_db \"$data_dir\" \"$app\" \"./manualhive-db.sqlite\"")
    );
    assert!(common.contains("setpriv --reuid=\"$user\""));
    assert!(!backup.contains("ynh-backup"));
    assert!(read("deploy/yunohost/scripts/upgrade").contains("manualhive_clean_leftovers"));
    // The log folder is the core's to remove (package_linter warns against
    // removing it in the script: a failed upgrade would lose its log).
    let remove = read("deploy/yunohost/scripts/remove");
    assert!(!remove.contains("ynh_safe_rm \"/var/log"));
    assert!(remove.contains("the core removes it"));

    // NGINX: a reverse proxy to the loopback port, uploads streamed.
    let nginx = read("deploy/yunohost/conf/nginx.conf");
    assert!(nginx.contains("proxy_pass http://127.0.0.1:__PORT__;"));
    assert!(nginx.contains("proxy_set_header X-Forwarded-Proto $scheme;"));
    assert!(nginx.contains("proxy_request_buffering off;"));

    // systemd: loopback only, NGINX the one trusted proxy, sandboxed.
    let unit = read("deploy/yunohost/conf/systemd.service");
    for line in [
        "User=__APP__",
        "Environment=MANUALHIVE_BIND=127.0.0.1",
        "Environment=MANUALHIVE_PORT=__PORT__",
        "Environment=MANUALHIVE_DATA=__DATA_DIR__",
        "Environment=MANUALHIVE_TRUSTED_PROXIES=127.0.0.1,::1",
        "ExecStart=__INSTALL_DIR__/bin/manualhive serve",
        "UMask=0077",
        "ProtectSystem=strict",
        "ReadWritePaths=__DATA_DIR__",
        "NoNewPrivileges=yes",
        "CapabilityBoundingSet=",
        "MemoryDenyWriteExecute=yes",
        "SystemCallFilter=~@privileged",
    ] {
        assert!(unit.lines().any(|l| l == line), "unit lacks {line}");
    }
    systemd_verify(&unit);
}

/// `systemd-analyze verify` on the unit as YunoHost renders it. Skipped with
/// a note when systemd-analyze is missing.
fn systemd_verify(unit: &str) {
    if Command::new("systemd-analyze")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("SKIPPED systemd-analyze verify: systemd-analyze not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("install");
    std::fs::create_dir_all(install.join("bin")).unwrap();
    let exec = install.join("bin/manualhive");
    std::fs::write(&exec, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let rendered = unit
        .replace("__APP__", "manualhive")
        .replace("__INSTALL_DIR__", &install.display().to_string())
        .replace(
            "__DATA_DIR__",
            &dir.path().join("data").display().to_string(),
        )
        .replace("__PORT__", "8095");
    assert!(!rendered.contains("__"), "placeholders left: {rendered}");
    let path = dir.path().join("manualhive.service");
    std::fs::write(&path, rendered).unwrap();
    let out = Command::new("systemd-analyze")
        .arg("verify")
        .arg(&path)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "systemd-analyze verify: {err}");
    assert!(
        !err.contains("Unknown key") && !err.contains("Unknown section"),
        "{err}"
    );
}
