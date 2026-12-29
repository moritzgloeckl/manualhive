//! Distribution files: the DietPi/Debian installer and uninstaller
//! (run with `--dry-run --root` against a fake system tree, with stubbed
//! system commands that must never be called), the generated systemd unit
//! (`systemd-analyze verify` when available), the Unraid template, the
//! image entrypoint (run against a fake tree with stubbed `id`, `chown`,
//! `setpriv` and `su-exec`) and the Home Assistant App repository script.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn write_exec(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o7777
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The Debian architecture name of this machine (what the installer
/// expects in the tarball's ARCH file).
fn debian_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => panic!("unsupported test architecture {other}"),
    }
}

// --- the native installer -------------------------------------------------------

/// A test bed: an unpacked fake release tarball, a fake system root and
/// stubs for every system-changing command (they record calls to `calls`).
struct Bed {
    _tmp: tempfile::TempDir,
    tar: PathBuf,
    root: PathBuf,
    stubs: PathBuf,
    calls: PathBuf,
}

impl Bed {
    fn new() -> Bed {
        let tmp = tempfile::tempdir().unwrap();
        let tar = tmp.path().join("manualhive-0.9.0-linux");
        let dietpi = repo().join("deploy/dietpi");
        for f in ["install.sh", "uninstall.sh"] {
            write_exec(&tar.join(f), &read(&dietpi.join(f)));
        }
        std::fs::write(
            tar.join("manualhive.service.in"),
            read(&dietpi.join("manualhive.service.in")),
        )
        .unwrap();
        write_exec(&tar.join("bin/manualhive"), "#!/bin/sh\necho fake v1\n");
        std::fs::create_dir_all(tar.join("lib")).unwrap();
        std::fs::write(tar.join("lib/libpdfium.so"), "pdfium").unwrap();
        std::fs::write(tar.join("ARCH"), format!("{}\n", debian_arch())).unwrap();
        std::fs::write(tar.join("VERSION"), "0.9.0\n").unwrap();
        std::fs::write(tar.join("LICENSE"), "MIT").unwrap();
        std::fs::write(tar.join("NOTICE"), "third parties").unwrap();
        std::fs::create_dir_all(tar.join("licenses/pdfium")).unwrap();
        std::fs::write(tar.join("licenses/pdfium/LICENSE"), "BSD").unwrap();

        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("etc")).unwrap();
        std::fs::create_dir_all(root.join("proc")).unwrap();
        let stubs = tmp.path().join("stubs");
        let calls = tmp.path().join("calls");
        for name in [
            "apt-get",
            "useradd",
            "userdel",
            "systemctl",
            "chown",
            "getent",
        ] {
            write_exec(
                &stubs.join(name),
                &format!("#!/bin/sh\necho \"{name} $*\" >> \"$CALLS\"\n"),
            );
        }
        Bed {
            tar,
            root,
            stubs,
            calls,
            _tmp: tmp,
        }
    }

    fn os(&self, id: &str, codename: &str) -> &Self {
        std::fs::write(
            self.root.join("etc/os-release"),
            format!("PRETTY_NAME=\"x\"\nID={id}\nVERSION_CODENAME={codename}\n"),
        )
        .unwrap();
        self
    }

    fn mem_kib(&self, kib: u64) -> &Self {
        std::fs::write(
            self.root.join("proc/meminfo"),
            format!("MemTotal:       {kib} kB\nMemFree:        1000 kB\n"),
        )
        .unwrap();
        self
    }

    fn dietpi(&self) -> &Self {
        std::fs::create_dir_all(self.root.join("mnt/dietpi_userdata")).unwrap();
        self
    }

    fn run(&self, script: &Path, args: &[&str]) -> Output {
        self.run_env(script, args, &[])
    }

    fn run_env(&self, script: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let path = format!(
            "{}:{}",
            self.stubs.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new("bash")
            .arg(script)
            .args(args)
            .env("PATH", path)
            .env("CALLS", &self.calls)
            .env("LANG", "C.UTF-8")
            .envs(env.iter().map(|(k, v)| (*k, *v)))
            .output()
            .expect("bash runs")
    }

    /// install.sh --dry-run --root <root> <args>.
    fn install(&self, args: &[&str]) -> Output {
        let root = self.root.display().to_string();
        let mut all = vec!["--dry-run", "--root", &root];
        all.extend_from_slice(args);
        self.run(&self.tar.join("install.sh"), &all)
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel.trim_start_matches('/'))
    }

    /// No stubbed system command ran (a dry run only prints them).
    fn assert_no_calls(&self) {
        let calls = std::fs::read_to_string(&self.calls).unwrap_or_default();
        assert!(calls.is_empty(), "system commands ran: {calls}");
    }
}

fn env_lines(bed: &Bed) -> Vec<String> {
    read(&bed.at("/etc/manualhive/manualhive.env"))
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// The hardening every generated unit must carry.
fn assert_hardened_unit(unit: &str, data: &str, rw: &str, protect_home: &str) {
    for line in [
        "User=manualhive",
        "Group=manualhive",
        "Environment=GLIBC_TUNABLES=glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2",
        "MemoryHigh=640M",
        "MemoryMax=1G",
        "EnvironmentFile=/etc/manualhive/manualhive.env",
        "ExecStart=/opt/manualhive/bin/manualhive serve",
        &format!("WorkingDirectory={data}"),
        "ProtectSystem=strict",
        &format!("ProtectHome={protect_home}"),
        &format!("ReadWritePaths={rw}"),
        "PrivateTmp=yes",
        "PrivateDevices=yes",
        "NoNewPrivileges=yes",
        "CapabilityBoundingSet=",
        "AmbientCapabilities=",
        "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6",
        "RestrictNamespaces=yes",
        "RestrictSUIDSGID=yes",
        "LockPersonality=yes",
        "MemoryDenyWriteExecute=yes",
        "SystemCallArchitectures=native",
        "SystemCallFilter=@system-service",
        "SystemCallFilter=~@privileged",
        "ProtectProc=invisible",
        "UMask=0077",
        "KillMode=mixed",
        "WantedBy=multi-user.target",
    ] {
        assert!(
            unit.lines().any(|l| l == line),
            "unit lacks {line:?}:\n{unit}"
        );
    }
    for placeholder in [
        "@DATA_DIR@",
        "@READ_WRITE_PATHS@",
        "@PROTECT_HOME@",
        "@REQUIRES_MOUNTS@",
    ] {
        assert!(
            !unit.contains(placeholder),
            "{placeholder} left in the unit"
        );
    }
}

/// `systemd-analyze verify` on the generated unit (its ExecStart pointed at
/// the binary laid out under the fake root, which verify requires to
/// exist). Skipped with a note when systemd-analyze is missing.
fn systemd_verify(bed: &Bed) {
    if Command::new("systemd-analyze")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("SKIPPED systemd-analyze verify: systemd-analyze not installed");
        return;
    }
    let unit = read(&bed.at("/etc/systemd/system/manualhive.service"));
    let exec = bed.at("/opt/manualhive/bin/manualhive");
    let copy = bed.root.parent().unwrap().join("manualhive.service");
    std::fs::write(
        &copy,
        unit.replace(
            "ExecStart=/opt/manualhive/bin/manualhive",
            &format!("ExecStart={}", exec.display()),
        ),
    )
    .unwrap();
    let out = Command::new("systemd-analyze")
        .arg("verify")
        .arg(&copy)
        .output()
        .unwrap();
    let (o, e) = text(&out);
    assert!(out.status.success(), "systemd-analyze verify: {o}{e}");
    assert!(
        !e.contains("Unknown key") && !e.contains("Unknown section"),
        "{e}"
    );
}

#[test]
fn install_dry_run_on_dietpi_with_little_memory() {
    let bed = Bed::new();
    bed.os("debian", "bookworm").mem_kib(948_000).dietpi();
    std::fs::create_dir_all(bed.at("/etc/default")).unwrap();
    std::fs::write(bed.at("/etc/default/locale"), "LANG=de_DE.UTF-8\n").unwrap();
    let out = bed.install(&[]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    bed.assert_no_calls();

    let r = bed.root.display();
    let data = "/mnt/dietpi_userdata/manualhive";
    for printed in [
        "+ apt-get update".to_owned(),
        "+ env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
         ca-certificates tesseract-ocr tesseract-ocr-eng tesseract-ocr-deu"
            .to_owned(),
        format!(
            "+ useradd --system --user-group --home-dir {data} --no-create-home \
             --shell /usr/sbin/nologin --comment Manual\\ Hive manualhive"
        ),
        format!("+ chown -h manualhive:manualhive {r}{data}"),
        "+ systemctl daemon-reload".to_owned(),
        "+ systemctl enable manualhive.service".to_owned(),
        "+ systemctl restart manualhive.service".to_owned(),
    ] {
        assert!(
            o.lines().any(|l| l == printed),
            "missing {printed:?} in:\n{o}"
        );
    }
    assert!(o.contains("low-memory settings"), "{o}");

    // Program files.
    let bin = bed.at("/opt/manualhive/bin/manualhive");
    assert_eq!(read(&bin), "#!/bin/sh\necho fake v1\n");
    assert_eq!(mode(&bin), 0o755);
    assert_eq!(read(&bed.at("/opt/manualhive/lib/libpdfium.so")), "pdfium");
    assert_eq!(mode(&bed.at("/opt/manualhive/uninstall.sh")), 0o755);
    assert_eq!(
        read(&bed.at("/opt/manualhive/licenses/pdfium/LICENSE")),
        "BSD"
    );
    assert_eq!(
        read(&bed.at("/opt/manualhive/licenses/NOTICE")),
        "third parties"
    );
    // Data folder.
    assert!(bed.at(data).is_dir());
    assert_eq!(mode(&bed.at(data)), 0o700);
    // Settings with the low-memory knobs.
    let env = env_lines(&bed);
    for line in [
        format!("MANUALHIVE_DATA={data}"),
        "MANUALHIVE_PORT=8080".into(),
        "MANUALHIVE_PDFIUM=/opt/manualhive/lib/libpdfium.so".into(),
        "MANUALHIVE_BIND=0.0.0.0".into(),
        "MANUALHIVE_INGEST_WORKERS=1".into(),
        "MANUALHIVE_SANITIZE_CHILDREN=1".into(),
        "MANUALHIVE_SANITIZE_MEMORY_MB=256".into(),
        "MANUALHIVE_RENDER_CONCURRENCY=1".into(),
    ] {
        assert!(env.contains(&line), "env lacks {line}: {env:?}");
    }
    assert!(!env.iter().any(|l| l.starts_with("MANUALHIVE_WATCH_DIR=")));
    assert_eq!(mode(&bed.at("/etc/manualhive/manualhive.env")), 0o640);
    // Every setting in the env file is one the server knows.
    let usage = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .arg("--help")
        .output()
        .unwrap();
    let usage = String::from_utf8_lossy(&usage.stdout);
    for line in &env {
        let key = line.split('=').next().unwrap();
        assert!(usage.contains(key), "{key} is not in manualhive --help");
    }
    // No temporary files left behind.
    for dir in ["/etc/manualhive", "/etc/systemd/system"] {
        for entry in std::fs::read_dir(bed.at(dir)).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(!name.starts_with('.'), "left over: {dir}/{name}");
        }
    }
    // The unit.
    let unit = read(&bed.at("/etc/systemd/system/manualhive.service"));
    assert_hardened_unit(&unit, data, data, "yes");
    assert!(
        unit.lines()
            .any(|l| l == "RequiresMountsFor=/mnt/dietpi_userdata/manualhive"),
        "DietPi's userdata may be on a USB drive:\n{unit}"
    );
    assert_eq!(
        mode(&bed.at("/etc/systemd/system/manualhive.service")),
        0o644
    );
    systemd_verify(&bed);
}

#[test]
fn install_dry_run_on_plain_debian_with_a_watch_folder() {
    let bed = Bed::new();
    bed.os("debian", "trixie").mem_kib(8_000_000);
    let out = bed.install(&["--watch-dir", "/srv/scans/", "--port", "9090"]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    bed.assert_no_calls();
    let data = "/var/lib/manualhive";
    assert!(o.contains(
        "apt-get install -y --no-install-recommends ca-certificates tesseract-ocr tesseract-ocr-eng\n"
    ), "C locale: English only\n{o}");
    assert!(!o.contains("low-memory"), "{o}");
    assert!(bed.at(data).is_dir());
    assert!(!bed.at("/mnt/dietpi_userdata").exists());
    assert!(bed.at("/srv/scans").is_dir(), "the watch folder is created");
    let r = bed.root.display();
    assert!(
        o.contains(&format!("+ chown -h manualhive:manualhive {r}/srv/scans\n")),
        "{o}"
    );
    let env = env_lines(&bed);
    for line in [
        "MANUALHIVE_DATA=/var/lib/manualhive",
        "MANUALHIVE_PORT=9090",
        "MANUALHIVE_WATCH_DIR=/srv/scans",
    ] {
        assert!(env.contains(&line.to_owned()), "{env:?}");
    }
    assert!(
        !env.iter()
            .any(|l| l.starts_with("MANUALHIVE_INGEST_WORKERS")),
        "{env:?}"
    );
    let unit = read(&bed.at("/etc/systemd/system/manualhive.service"));
    assert_hardened_unit(&unit, data, "/var/lib/manualhive /srv/scans", "yes");
    systemd_verify(&bed);

    // An existing watch folder (under /home) is not re-owned; the home
    // folders become read-only instead of hidden so it stays reachable.
    let bed = Bed::new();
    bed.os("debian", "bookworm").mem_kib(4_000_000);
    std::fs::create_dir_all(bed.at("/home/pi/scans")).unwrap();
    let out = bed.install(&[
        "--watch-dir",
        "/home/pi/scans",
        "--langs",
        "eng fra chi-sim",
    ]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    assert!(
        !o.contains(&format!("chown -h manualhive:manualhive {r}/home")),
        "{o}"
    );
    assert!(
        o.contains("make sure user manualhive can read and write it"),
        "{o}"
    );
    assert!(
        o.contains("tesseract-ocr-eng tesseract-ocr-fra tesseract-ocr-chi-sim\n"),
        "{o}"
    );
    let unit = read(&bed.at("/etc/systemd/system/manualhive.service"));
    assert_hardened_unit(
        &unit,
        data,
        "/var/lib/manualhive /home/pi/scans",
        "read-only",
    );
}

#[test]
fn reinstalling_upgrades_in_place_and_keeps_data_and_settings() {
    let bed = Bed::new();
    bed.os("debian", "bookworm").mem_kib(948_000);
    let out = bed.install(&[]);
    assert!(out.status.success(), "{:?}", text(&out));
    let data = bed.at("/var/lib/manualhive");
    std::fs::write(data.join("manualhive.db"), "library").unwrap();
    // The user's own setting.
    let env_path = bed.at("/etc/manualhive/manualhive.env");
    let mut env = read(&env_path);
    env.push_str("MANUALHIVE_EXPORT_HOURS=0\n");
    std::fs::write(&env_path, env).unwrap();
    // A newer release; the board now has more memory and a DietPi
    // userdata folder appeared: the previous data folder and settings win.
    write_exec(&bed.tar.join("bin/manualhive"), "#!/bin/sh\necho fake v2\n");
    bed.mem_kib(8_000_000).dietpi();
    let out = bed.install(&[]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    bed.assert_no_calls();
    assert_eq!(
        read(&bed.at("/opt/manualhive/bin/manualhive")),
        "#!/bin/sh\necho fake v2\n"
    );
    assert_eq!(read(&data.join("manualhive.db")), "library");
    let lines = env_lines(&bed);
    let count = |l: &str| lines.iter().filter(|x| x.as_str() == l).count();
    assert_eq!(count("MANUALHIVE_EXPORT_HOURS=0"), 1, "{lines:?}");
    assert_eq!(count("MANUALHIVE_DATA=/var/lib/manualhive"), 1);
    assert!(!bed.at("/mnt/dietpi_userdata/manualhive").exists());
    assert_eq!(count("MANUALHIVE_INGEST_WORKERS=1"), 1, "kept: {lines:?}");
    assert_eq!(count("MANUALHIVE_PORT=8080"), 1);
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.starts_with("MANUALHIVE_DATA="))
            .count(),
        1
    );
    // Changing the port on a re-run rewrites the managed line only.
    let out = bed.install(&["--port", "8099", "--no-start"]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    assert!(!o.contains("systemctl restart"), "{o}");
    let lines = env_lines(&bed);
    assert!(
        lines.contains(&"MANUALHIVE_PORT=8099".to_owned()),
        "{lines:?}"
    );
    assert!(!lines.contains(&"MANUALHIVE_PORT=8080".to_owned()));
    assert!(lines.contains(&"MANUALHIVE_EXPORT_HOURS=0".to_owned()));
}

#[test]
fn the_installer_refuses_unsupported_systems_and_unsafe_values() {
    let bed = Bed::new();
    bed.mem_kib(4_000_000);
    let refuse = |bed: &Bed, args: &[&str], needle: &str| {
        let out = bed.install(args);
        let (o, e) = text(&out);
        assert!(!out.status.success(), "{args:?} accepted:\n{o}");
        assert!(e.contains(needle), "{args:?}: {e}");
        assert!(
            !bed.at("/opt/manualhive").exists(),
            "{args:?} laid out files"
        );
        bed.assert_no_calls();
    };
    bed.os("ubuntu", "noble");
    refuse(&bed, &[], "Debian bookworm or trixie");
    bed.os("debian", "bullseye");
    refuse(&bed, &[], "Debian bookworm or trixie");
    bed.os("debian", "bookworm");
    for (args, needle) in [
        (&["--langs", "eng;rm"][..], "not a tesseract language"),
        (&["--langs", "eng ../x"][..], "not a tesseract language"),
        (&["--data-dir", "/etc"][..], "folder of its own"),
        (&["--data-dir", "/"][..], "absolute path"),
        (&["--data-dir", "/var/lib/my data"][..], "absolute path"),
        (&["--data-dir", "relative/dir"][..], "absolute path"),
        (&["--data-dir", "/srv/../etc"][..], ". or .."),
        (
            &["--data-dir", "/opt/manualhive/data"][..],
            "folder of its own",
        ),
        (
            &["--watch-dir", "/var/lib/manualhive/inbox"][..],
            "inside the data folder",
        ),
        (&["--watch-dir", "/var/lib"][..], "folder of its own"),
        (&["--port", "70000"][..], "--port"),
        (&["--port", "80a"][..], "--port"),
        (&["--port", "80"][..], "reverse proxy"),
        (&["--port", "1023"][..], "reverse proxy"),
        (&["--bogus"][..], "unknown option"),
    ] {
        refuse(&bed, args, needle);
    }
    // --root needs --dry-run (a real install always goes to /).
    let root = bed.root.display().to_string();
    let out = bed.run(&bed.tar.join("install.sh"), &["--root", &root]);
    assert!(!out.status.success());
    assert!(text(&out).1.contains("only for --dry-run"));
    // A tarball for the other architecture.
    let other = if debian_arch() == "amd64" {
        "arm64"
    } else {
        "amd64"
    };
    std::fs::write(bed.tar.join("ARCH"), other).unwrap();
    refuse(&bed, &[], &format!("this tarball is for {other}"));
    std::fs::write(bed.tar.join("ARCH"), debian_arch()).unwrap();
    // Untested derivatives only on request.
    bed.os("ubuntu", "noble");
    let out = bed.install(&["--skip-os-check"]);
    assert!(out.status.success(), "{:?}", text(&out));
    assert!(text(&out).0.contains("untested"));
}

#[test]
fn uninstall_keeps_the_data_unless_purged() {
    let bed = Bed::new();
    bed.os("debian", "bookworm").mem_kib(4_000_000).dietpi();
    assert!(bed.install(&["--watch-dir", "/srv/inbox"]).status.success());
    let data = bed.at("/mnt/dietpi_userdata/manualhive");
    std::fs::write(data.join("manualhive.db"), "library").unwrap();
    std::fs::write(bed.at("/srv/inbox/scan.pdf"), "%PDF").unwrap();
    let root = bed.root.display().to_string();
    let uninstall = bed.at("/opt/manualhive/uninstall.sh");

    let out = bed.run(&uninstall, &["--dry-run", "--root", &root]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    bed.assert_no_calls();
    assert!(
        o.contains("+ systemctl disable --now manualhive.service\n"),
        "{o}"
    );
    assert!(o.contains("+ systemctl daemon-reload\n"), "{o}");
    assert!(!o.contains("userdel"), "{o}");
    assert!(!bed.at("/opt/manualhive").exists());
    assert!(!bed.at("/etc/systemd/system/manualhive.service").exists());
    assert_eq!(read(&data.join("manualhive.db")), "library", "data kept");
    assert!(
        bed.at("/etc/manualhive/manualhive.env").is_file(),
        "settings kept"
    );

    // Installing again finds the data and settings; --purge removes them,
    // but never the watch folder.
    assert!(bed.install(&[]).status.success());
    assert!(env_lines(&bed).contains(&"MANUALHIVE_WATCH_DIR=/srv/inbox".to_owned()));
    let out = bed.run(&uninstall, &["--purge", "--dry-run", "--root", &root]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    bed.assert_no_calls();
    assert!(o.contains("+ userdel manualhive\n"), "{o}");
    assert!(
        o.contains("would remove Manual Hive, its data (/mnt/dietpi_userdata/manualhive)"),
        "{o}"
    );
    assert!(!data.exists(), "data purged");
    assert!(!bed.at("/etc/manualhive").exists());
    assert!(!bed.at("/opt/manualhive").exists());
    assert_eq!(
        read(&bed.at("/srv/inbox/scan.pdf")),
        "%PDF",
        "watch folder kept"
    );

    // A data folder that is not clearly Manual Hive's is never purged.
    assert!(
        bed.install(&["--data-dir", "/srv/library"])
            .status
            .success()
    );
    std::fs::write(bed.at("/srv/library/keep"), "x").unwrap();
    let out = bed.run(&uninstall, &["--purge", "--dry-run", "--root", &root]);
    assert!(out.status.success());
    let (o, _) = text(&out);
    assert!(o.contains("not deleting the data folder"), "{o}");
    assert!(
        o.contains(
            "would remove Manual Hive and its settings; the data in /srv/library would be kept"
        ),
        "{o}"
    );
    assert!(!o.contains("its data ("), "{o}");
    assert!(bed.at("/srv/library/keep").is_file());
}

// --- Unraid ---------------------------------------------------------------------

#[test]
fn unraid_template_is_well_formed_with_the_required_fields() {
    let xml = read(&repo().join("deploy/unraid/manualhive.xml"));
    let doc = roxmltree::Document::parse(&xml).expect("well-formed XML");
    let c = doc.root_element();
    assert_eq!(c.tag_name().name(), "Container");
    assert_eq!(c.attribute("version"), Some("2"));
    let field = |name: &str| -> String {
        let nodes: Vec<_> = c
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == name)
            .collect();
        assert_eq!(nodes.len(), 1, "exactly one <{name}>");
        nodes[0].text().unwrap_or("").trim().to_owned()
    };
    assert_eq!(field("Name"), "ManualHive");
    assert_eq!(
        field("Repository"),
        "ghcr.io/moritzgloeckl/manualhive:latest"
    );
    assert_eq!(field("Network"), "bridge");
    assert_eq!(field("WebUI"), "http://[IP]:[PORT:8080]/");
    assert_eq!(field("Privileged"), "false");
    // The entrypoint keeps only the capabilities it needs to hand
    // /data over and drop to PUID:PGID, and nothing can gain privileges.
    let extra: Vec<String> = field("ExtraParams")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    for arg in [
        "--security-opt=no-new-privileges:true",
        "--cap-drop=ALL",
        "--cap-add=CHOWN",
        "--cap-add=DAC_OVERRIDE",
        "--cap-add=FOWNER",
        "--cap-add=SETUID",
        "--cap-add=SETGID",
    ] {
        assert!(extra.iter().any(|a| a == arg), "ExtraParams lacks {arg}");
    }
    assert_eq!(
        extra.iter().filter(|a| a.starts_with("--cap-add")).count(),
        5
    );
    for bad in ["--privileged", "--network=host", "--net=host", "--pid=host"] {
        assert!(!extra.iter().any(|a| a == bad), "{bad}");
    }
    assert!(field("Changes").contains("###"), "a changelog for CA");
    assert!(field("Overview").len() > 100);
    assert!(field("Category").starts_with("Productivity:"));
    for url in ["Icon", "Support", "Project", "TemplateURL", "Registry"] {
        let v = field(url);
        assert!(v.starts_with("https://"), "{url}: {v}");
        assert!(
            v.contains("/moritzgloeckl/"),
            "{url} names the publishing account: {v}"
        );
    }
    let icon = field("Icon");
    let icon_file = icon
        .split("/main/")
        .nth(1)
        .expect("the icon is a file of this repository");
    assert!(repo().join(icon_file).is_file(), "{icon_file}");
    let template = field("TemplateURL");
    assert!(template.ends_with("/main/deploy/unraid/manualhive.xml"));

    let configs: Vec<_> = c
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "Config")
        .collect();
    for cfg in &configs {
        for attr in [
            "Name",
            "Target",
            "Default",
            "Mode",
            "Description",
            "Type",
            "Display",
            "Required",
            "Mask",
        ] {
            assert!(cfg.attribute(attr).is_some(), "Config lacks {attr}");
        }
        assert!(
            ["Port", "Path", "Variable"].contains(&cfg.attribute("Type").unwrap()),
            "{:?}",
            cfg.attribute("Type")
        );
    }
    let find = |ty: &str, target: &str| {
        configs
            .iter()
            .find(|n| n.attribute("Type") == Some(ty) && n.attribute("Target") == Some(target))
            .unwrap_or_else(|| panic!("no {ty} Config for {target}"))
    };
    let value = |n: &roxmltree::Node| n.text().unwrap_or("").trim().to_owned();
    let port = find("Port", "8080");
    assert_eq!(port.attribute("Default"), Some("8080"));
    assert_eq!(port.attribute("Mode"), Some("tcp"));
    assert_eq!(value(port), "8080");
    let data = find("Path", "/data");
    assert_eq!(
        data.attribute("Default"),
        Some("/mnt/user/appdata/manualhive")
    );
    assert_eq!(data.attribute("Mode"), Some("rw"));
    assert_eq!(data.attribute("Required"), Some("true"));
    let watch = find("Path", "/watch");
    assert_eq!(watch.attribute("Required"), Some("false"));
    assert_eq!(watch.attribute("Default"), Some(""));
    for (var, default) in [("PUID", "99"), ("PGID", "100"), ("UMASK", "022")] {
        let v = find("Variable", var);
        assert_eq!(v.attribute("Default"), Some(default), "{var}");
        assert_eq!(value(v), default, "{var}");
    }
    let readme = read(&repo().join("deploy/unraid/README.md"));
    assert!(
        readme.contains("ghcr.io/moritzgloeckl/manualhive")
            && readme.contains("ghcr.io/<repository owner>/manualhive")
    );
}

// --- the image entrypoint ----------------------------------------------------------

struct Entry {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    stubs: PathBuf,
    calls: PathBuf,
}

impl Entry {
    /// A fake container tree with /data and the binary, and stubs for `id`
    /// (FAKE_UID/FAKE_GID), `chown`, `setpriv` and `su-exec` (they log).
    /// With `setpriv = false`, PATH holds only the stubs and the real
    /// tools the script needs, so `setpriv` is missing.
    fn new(setpriv: bool) -> Entry {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("data")).unwrap();
        write_exec(
            &root.join("usr/local/bin/manualhive"),
            "#!/bin/sh\necho \"manualhive $* umask=$(umask)\" >> \"$CALLS\"\n",
        );
        let stubs = tmp.path().join("stubs");
        write_exec(
            &stubs.join("id"),
            "#!/bin/sh\ncase \"$1\" in -u) echo \"$FAKE_UID\" ;; -g) echo \"$FAKE_GID\" ;; *) echo x ;; esac\n",
        );
        let mut tools = vec!["chown", "su-exec"];
        if setpriv {
            tools.push("setpriv");
        }
        for name in tools {
            write_exec(
                &stubs.join(name),
                &format!(
                    "#!/bin/sh\necho \"{name} $* umask=$(umask)\" >> \"$CALLS\"\n\
                     echo \"$HOME\" > \"$CALLS.home\"\n"
                ),
            );
        }
        if !setpriv {
            for tool in ["find", "stat", "mkdir", "chmod", "wc"] {
                let real = which(tool);
                std::os::unix::fs::symlink(real, stubs.join(tool)).unwrap();
            }
        }
        Entry {
            calls: tmp.path().join("calls"),
            root,
            stubs,
            _tmp: tmp,
        }
    }

    fn run(&self, uid: u32, env: &[(&str, &str)], args: &[&str]) -> (bool, Vec<String>, String) {
        let _ = std::fs::remove_file(&self.calls);
        let only_stubs = !self.stubs.join("setpriv").exists();
        let path = if only_stubs {
            self.stubs.display().to_string()
        } else {
            format!(
                "{}:{}",
                self.stubs.display(),
                std::env::var("PATH").unwrap_or_default()
            )
        };
        let mut cmd = Command::new(which("bash"));
        cmd.arg(repo().join("deploy/docker/entrypoint.sh"))
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("CALLS", &self.calls)
            .env("MANUALHIVE_ENTRYPOINT_ROOT", &self.root)
            .env("FAKE_UID", uid.to_string())
            .env("FAKE_GID", uid.to_string());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        let calls = std::fs::read_to_string(&self.calls).unwrap_or_default();
        (
            out.status.success(),
            calls.lines().map(str::to_owned).collect(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn bin(&self) -> String {
        self.root
            .join("usr/local/bin/manualhive")
            .display()
            .to_string()
    }
}

fn which(tool: &str) -> PathBuf {
    for dir in std::env::var("PATH").unwrap_or_default().split(':') {
        let p = Path::new(dir).join(tool);
        if p.is_file() {
            return p;
        }
    }
    panic!("{tool} not found on PATH");
}

/// The owner of `path` as (uid, gid).
fn owner(path: &Path) -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).unwrap();
    (m.uid(), m.gid())
}

#[test]
fn entrypoint_drops_root_to_puid_and_fixes_data_only_when_needed() {
    let e = Entry::new(true);
    // /data already belongs to the IDs: nothing is re-owned. (As root the
    // test first gives it to an unprivileged ID: PUID 0 is refused.)
    let (mut uid, mut gid) = owner(&e.data());
    if uid == 0 || gid == 0 {
        std::os::unix::fs::chown(e.data(), Some(4242), Some(4242)).unwrap();
        (uid, gid) = (4242, 4242);
    }
    let (ok, calls, err) = e.run(
        0,
        &[("PUID", &uid.to_string()), ("PGID", &gid.to_string())],
        &[],
    );
    assert!(ok, "{err}");
    assert_eq!(
        calls,
        [format!(
            "setpriv --reuid={uid} --regid={gid} --clear-groups --no-new-privs -- {} serve umask=0022",
            e.bin()
        )],
        "no chown when /data already belongs to PUID:PGID"
    );

    // Other IDs (Unraid's 99:100) and UMASK: /data and everything in it is
    // handed over, symlinks themselves (never their targets), from inside
    // each entry's directory.
    let outside = e.root.parent().unwrap().join("outside-secret");
    std::fs::write(&outside, "x").unwrap();
    std::fs::create_dir_all(e.data().join("store/ab")).unwrap();
    std::fs::write(e.data().join("manualhive.db"), "db").unwrap();
    std::fs::write(e.data().join("store/ab/file.pdf"), "pdf").unwrap();
    std::os::unix::fs::symlink(&outside, e.data().join("link")).unwrap();
    // A hard link to a file outside /data: never
    // re-owned.
    let outside_hard = e.root.parent().unwrap().join("outside-hard");
    std::fs::write(&outside_hard, "y").unwrap();
    std::fs::hard_link(&outside_hard, e.data().join("hardlink")).unwrap();
    let (ok, calls, err) = e.run(
        0,
        &[("PUID", "99"), ("PGID", "0100"), ("UMASK", "002")],
        &["backup", "--out", "/data/b.zip"],
    );
    assert!(ok, "{err}");
    let (chowns, rest): (Vec<_>, Vec<_>) = calls.iter().partition(|c| c.starts_with("chown "));
    assert_eq!(
        rest,
        [&format!(
            "setpriv --reuid=99 --regid=100 --clear-groups --no-new-privs -- {} backup --out /data/b.zip umask=0002",
            e.bin()
        )]
    );
    let mut names = BTreeSet::new();
    for c in &chowns {
        let args = c
            .strip_prefix("chown -h -- 99:100 ")
            .unwrap_or_else(|| panic!("{c}"))
            .trim_end_matches(" umask=0002");
        for a in args.split(' ') {
            assert!(a.starts_with("./"), "relative to its own directory: {c}");
            names.insert(a.to_owned());
        }
    }
    let expected: BTreeSet<String> = [
        "./data",
        "./manualhive.db",
        "./store",
        "./ab",
        "./file.pdf",
        "./link",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(names, expected, "no ./hardlink");
    assert!(!calls.iter().any(|c| c.contains("outside-secret")));
    assert!(err.contains("left 1 hard-linked file(s)"), "{err}");
    // The server's HOME is its data folder, not root's.
    assert_eq!(
        std::fs::read_to_string(e.calls.with_extension("home"))
            .unwrap()
            .trim(),
        "/data"
    );
}

#[test]
fn entrypoint_rejects_hostile_ids_and_values() {
    let e = Entry::new(true);
    for (env, needle) in [
        (vec![("PUID", "abc")], "PUID must be a number"),
        (vec![("PUID", "0")], "PUID 0 (root) is not allowed"),
        (vec![("PUID", "000")], "PUID 0 (root) is not allowed"),
        (vec![("PGID", "0")], "PGID 0 (root) is not allowed"),
        (vec![("PUID", "-1")], "PUID must be a number"),
        (vec![("PUID", "99;id")], "PUID must be a number"),
        (vec![("PUID", "99 -R")], "PUID must be a number"),
        (vec![("PUID", "$(id)")], "PUID must be a number"),
        (vec![("PUID", "4294967295")], "out of range"),
        (vec![("PUID", "99999999999")], "PUID must be a number"),
        (vec![("PGID", "1e3")], "PGID must be a number"),
        (vec![("UMASK", "0999")], "UMASK must be octal"),
        (vec![("UMASK", "22; id")], "UMASK must be octal"),
    ] {
        let (ok, calls, err) = e.run(0, &env, &[]);
        assert!(!ok, "{env:?} accepted: {calls:?}");
        assert!(err.contains(needle), "{env:?}: {err}");
        assert!(calls.is_empty(), "{env:?}: {calls:?}");
    }
    // Defaults: the image's manualhive user.
    let (ok, calls, err) = e.run(0, &[], &[]);
    assert!(ok, "{err}");
    assert!(
        calls
            .last()
            .unwrap()
            .starts_with("setpriv --reuid=1000 --regid=1000 "),
        "{calls:?}"
    );
    // A symlinked /data is refused, not followed.
    std::fs::remove_dir_all(e.data()).unwrap();
    let elsewhere = e.root.parent().unwrap().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, e.data()).unwrap();
    let (ok, calls, err) = e.run(0, &[("PUID", "99"), ("PGID", "100")], &[]);
    assert!(!ok && calls.is_empty(), "{calls:?}");
    assert!(err.contains("not a symlink"), "{err}");
}

#[test]
fn entrypoint_runs_directly_as_a_non_root_user() {
    let e = Entry::new(true);
    let (ok, calls, err) = e.run(
        1234,
        &[("PUID", "99"), ("PGID", "100"), ("UMASK", "0027")],
        &[],
    );
    assert!(ok, "{err}");
    assert_eq!(calls, ["manualhive serve umask=0027"]);
    assert!(err.contains("PUID/PGID only apply"), "{err}");
    // Arguments pass through; nothing is re-owned.
    let (ok, calls, _) = e.run(1234, &[], &["migrate", "--data", "/data"]);
    assert!(ok);
    assert_eq!(calls, ["manualhive migrate --data /data umask=0022"]);
}

#[test]
fn entrypoint_falls_back_to_su_exec() {
    let e = Entry::new(false);
    let (ok, calls, err) = e.run(0, &[("PUID", "99"), ("PGID", "100")], &[]);
    assert!(ok, "{err}");
    let last = calls.last().unwrap();
    assert_eq!(
        last,
        &format!("su-exec 99:100 {} serve umask=0022", e.bin())
    );
}

#[test]
fn image_files_use_the_entrypoint() {
    let dockerfile = read(&repo().join("Dockerfile"));
    assert!(dockerfile.contains(
        "COPY --chmod=0755 deploy/docker/entrypoint.sh /usr/local/bin/manualhive-entrypoint"
    ));
    assert!(dockerfile.contains("ENTRYPOINT [\"/usr/local/bin/manualhive-entrypoint\"]"));
    // The server user switch happens in the entrypoint, not with USER.
    assert!(!dockerfile.lines().any(|l| l.starts_with("USER ")));
    // Full licence texts of the Rust crates ship in the image (r1 #8).
    assert!(dockerfile.contains("scripts/third-party-licenses.sh --out"));
    assert!(dockerfile.contains("/licenses/rust-crates/THIRD_PARTY_LICENSES"));
    // And those of the npm packages in the web UI.
    assert!(dockerfile.contains("/licenses/web/THIRD_PARTY_LICENSES.txt"));
    let script = read(&repo().join("deploy/docker/entrypoint.sh"));
    assert!(!script.contains("chown -R"), "no blind recursive chown");
    assert!(script.contains("-execdir chown -h"));
}

// --- Home Assistant App repository ---------------------------------------------------

#[test]
fn ha_addon_repo_script_puts_repository_yaml_at_the_root_and_names_the_image() {
    use saphyr::{LoadableYamlNode, Yaml};
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("repo");
    let script = repo().join("scripts/ha-addon-repo.sh");
    let run = |args: &[&str]| {
        Command::new("bash")
            .arg(&script)
            .args(args)
            .output()
            .unwrap()
    };
    let o = run(&["Acme-Labs", out.to_str().unwrap(), "1.2.3"]);
    assert!(o.status.success(), "{:?}", text(&o));
    let load = |p: &Path| {
        let s: &'static str = Box::leak(read(p).into_boxed_str());
        Yaml::load_from_str(s).unwrap().remove(0)
    };
    let r = load(&out.join("repository.yaml"));
    assert_eq!(
        r.as_mapping_get("url").and_then(Yaml::as_str),
        Some("https://github.com/Acme-Labs/manualhive-ha")
    );
    let c = load(&out.join("manualhive/config.yaml"));
    assert_eq!(
        c.as_mapping_get("image").and_then(Yaml::as_str),
        Some("ghcr.io/acme-labs/{arch}-manualhive-ha")
    );
    assert_eq!(
        c.as_mapping_get("url").and_then(Yaml::as_str),
        Some("https://github.com/Acme-Labs/manualhive")
    );
    assert_eq!(
        c.as_mapping_get("version").and_then(Yaml::as_str),
        Some("1.2.3")
    );
    assert_eq!(
        c.as_mapping_get("slug").and_then(Yaml::as_str),
        Some("manualhive")
    );
    for f in [
        "run.sh",
        "DOCS.md",
        "icon.png",
        "logo.png",
        "translations/en.yaml",
    ] {
        assert!(out.join("manualhive").join(f).is_file(), "{f}");
    }
    assert!(read(&out.join("README.md")).contains("ghcr.io/acme-labs/{arch}-manualhive-ha:1.2.3"));
    // The source folder keeps building locally (no image key there).
    assert!(
        !read(&repo().join("deploy/home-assistant/manualhive/config.yaml")).contains("\nimage:")
    );
    // Refusals: a non-empty folder, a bad owner or version.
    assert!(!run(&["Acme", out.to_str().unwrap()]).status.success());
    let fresh = tmp.path().join("fresh");
    assert!(
        !run(&["bad/owner", fresh.to_str().unwrap()])
            .status
            .success()
    );
    assert!(
        !run(&["Acme", fresh.to_str().unwrap(), "1.2"])
            .status
            .success()
    );
    assert!(!fresh.exists());
}

// --- shellcheck --------------------------------------------------------------------------

#[test]
fn shell_scripts_pass_shellcheck() {
    if Command::new("shellcheck")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("SKIPPED shellcheck: not installed (the CI shellcheck job runs it)");
        return;
    }
    let r = repo();
    let scripts = [
        "deploy/dietpi/install.sh",
        "deploy/dietpi/uninstall.sh",
        "deploy/docker/entrypoint.sh",
        "deploy/home-assistant/manualhive/run.sh",
        "scripts/release-tarball.sh",
        "scripts/ha-addon-repo.sh",
        "scripts/third-party-licenses.sh",
        "scripts/dev-setup.sh",
        "scripts/smoke.sh",
        "scripts/measure.sh",
        "scripts/package-lint.sh",
        "scripts/package-smoke.sh",
        // deploy/yunohost/.shellcheckrc: the YunoHost helpers and settings.
        "deploy/yunohost/scripts/_common.sh",
        "deploy/yunohost/scripts/install",
        "deploy/yunohost/scripts/remove",
        "deploy/yunohost/scripts/upgrade",
        "deploy/yunohost/scripts/backup",
        "deploy/yunohost/scripts/restore",
        "deploy/yunohost/scripts/change_url",
    ];
    let out = Command::new("shellcheck")
        .args(scripts.iter().map(|s| r.join(s)))
        .output()
        .unwrap();
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
}

/// A dry run without --root changes nothing on the
/// system: every real location (here sandboxed through the test-only
/// overrides, each holding a sentinel) stays untouched, and the files are
/// laid out in a fresh temporary folder that the output names.
#[test]
fn dry_runs_without_root_change_nothing() {
    let bed = Bed::new();
    let sys = bed.root.parent().unwrap().join("sys");
    let prefix = sys.join("opt/manualhive");
    let etc = sys.join("etc/manualhive");
    let units = sys.join("etc/systemd/system");
    let data = sys.join("data/manualhive");
    let scratch = sys.join("tmp");
    for d in [&prefix, &etc, &units, &data, &scratch] {
        std::fs::create_dir_all(d).unwrap();
    }
    let sentinels = [
        (prefix.join("bin-sentinel"), "program"),
        (prefix.join("uninstall.sh"), "#!/bin/sh\nexit 0\n"),
        (units.join("manualhive.service"), "[Unit]\n"),
        (data.join("manualhive.db"), "library"),
    ];
    for (f, body) in &sentinels {
        std::fs::write(f, body).unwrap();
    }
    let env_file = etc.join("manualhive.env");
    let env_body = format!("MANUALHIVE_DATA={}\nMANUALHIVE_PORT=8080\n", data.display());
    std::fs::write(&env_file, &env_body).unwrap();
    let snapshot = |dir: &Path| -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let e = e.unwrap();
                let meta = std::fs::symlink_metadata(e.path()).unwrap();
                out.insert(format!(
                    "{} {:o} {}",
                    e.path().display(),
                    meta.permissions().mode(),
                    meta.len()
                ));
                if meta.is_dir() {
                    stack.push(e.path());
                }
            }
        }
        out
    };
    let before = snapshot(&sys);
    let env: Vec<(&str, &Path)> = vec![
        ("MANUALHIVE_TEST_PREFIX", &prefix),
        ("MANUALHIVE_TEST_ETC_DIR", &etc),
        ("MANUALHIVE_TEST_UNIT_DIR", &units),
        ("TMPDIR", &scratch),
    ];

    // install --dry-run (no --root): the real system's os-release decides,
    // so allow any OS here.
    let out = bed.run_env(
        &bed.tar.join("install.sh"),
        &["--dry-run", "--skip-os-check"],
        &env,
    );
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    bed.assert_no_calls();
    assert!(o.contains("would install and start Manual Hive"), "{o}");
    assert!(!o.contains("installed; start it"), "{o}");
    let laid_out = o
        .lines()
        .find_map(|l| {
            l.strip_prefix("manualhive install: dry run: nothing is installed; files go below ")
        })
        .expect("the dry-run folder is named")
        .to_owned();
    assert!(
        laid_out.starts_with(&scratch.display().to_string()),
        "{laid_out}"
    );
    let laid_out = PathBuf::from(laid_out);
    // The previous settings were read from the real (sandboxed) location
    // and the new files went below the dry-run folder only.
    assert!(
        laid_out
            .join(prefix.strip_prefix("/").unwrap())
            .join("bin/manualhive")
            .is_file()
    );
    let new_env = read(&laid_out.join(env_file.strip_prefix("/").unwrap()));
    assert!(
        new_env.contains(&format!("MANUALHIVE_DATA={}", data.display())),
        "{new_env}"
    );
    std::fs::remove_dir_all(&laid_out).unwrap();
    assert_eq!(
        snapshot(&sys),
        before,
        "install --dry-run changed the system"
    );
    for (f, body) in &sentinels {
        assert_eq!(&read(f), body);
    }
    assert_eq!(read(&env_file), env_body);

    // uninstall --dry-run --purge (no --root): prints, deletes nothing.
    let uninstall = bed.tar.join("uninstall.sh");
    let out = bed.run_env(&uninstall, &["--dry-run", "--purge"], &env);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    bed.assert_no_calls();
    assert!(o.contains(&format!("+ rm -rf {}\n", data.display())), "{o}");
    assert!(
        o.contains(&format!("+ rm -rf {}\n", prefix.display())),
        "{o}"
    );
    assert!(o.contains("+ userdel manualhive\n"), "{o}");
    assert!(o.contains("would remove Manual Hive"), "{o}");
    assert_eq!(
        snapshot(&sys),
        before,
        "uninstall --dry-run --purge changed the system"
    );
    for (f, body) in &sentinels {
        assert_eq!(&read(f), body);
    }
    assert_eq!(read(&env_file), env_body);
    // --root / is not a dry run.
    let out = bed.run_env(&uninstall, &["--dry-run", "--purge", "--root", "/"], &env);
    assert!(!out.status.success());
    let out = bed.run_env(
        &bed.tar.join("install.sh"),
        &["--dry-run", "--root", "/"],
        &env,
    );
    assert!(!out.status.success());
    assert_eq!(snapshot(&sys), before);
}

/// A symlinked data folder is refused; an existing,
/// non-empty folder of someone else is only taken over with
/// --adopt-data-dir (contents too, but never hard-linked files).
#[test]
fn foreign_or_symlinked_data_folders_are_not_taken_over() {
    let bed = Bed::new();
    bed.os("debian", "bookworm").mem_kib(4_000_000);
    // A symlink to /etc-like content.
    std::fs::create_dir_all(bed.at("/etc/important")).unwrap();
    std::fs::create_dir_all(bed.at("/srv")).unwrap();
    std::os::unix::fs::symlink(bed.at("/etc/important"), bed.at("/srv/manualhive")).unwrap();
    let out = bed.install(&["--data-dir", "/srv/manualhive"]);
    assert!(!out.status.success());
    assert!(text(&out).1.contains("symlink"), "{:?}", text(&out));
    assert!(!bed.at("/opt/manualhive").exists());
    assert_eq!(mode(&bed.at("/etc/important")) & 0o777, 0o755);
    // A symlinked watch folder is refused before anything is laid out.
    std::os::unix::fs::symlink(bed.at("/etc/important"), bed.at("/srv/inbox")).unwrap();
    let out = bed.install(&["--data-dir", "/srv/data", "--watch-dir", "/srv/inbox"]);
    let (o, e) = text(&out);
    assert!(!out.status.success(), "{o}");
    assert!(e.contains("watch folder /srv/inbox is a symlink"), "{e}");
    assert!(!bed.at("/opt/manualhive").exists(), "{o}");
    assert!(!bed.at("/srv/data").exists(), "{o}");
    // Someone else's non-empty folder.
    std::fs::create_dir_all(bed.at("/srv/photos")).unwrap();
    std::fs::write(bed.at("/srv/photos/holiday.jpg"), "jpg").unwrap();
    let out = bed.install(&["--data-dir", "/srv/photos"]);
    let (o, e) = text(&out);
    assert!(!out.status.success(), "{o}");
    assert!(e.contains("--adopt-data-dir"), "{e}");
    assert!(!bed.at("/opt/manualhive").exists());
    let out = bed.install(&["--data-dir", "/srv/photos", "--adopt-data-dir"]);
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    let r = bed.root.display();
    assert!(
        o.contains(&format!(
            "+ find {r}/srv/photos -xdev -mindepth 1 \\( -type d -o -links 1 \\) -execdir chown -h manualhive:manualhive \\{{\\}} +\n"
        )),
        "{o}"
    );
    bed.assert_no_calls();
    // An empty existing folder needs no flag, nor does the previous one.
    std::fs::create_dir_all(bed.at("/srv/empty")).unwrap();
    assert!(bed.install(&["--data-dir", "/srv/empty"]).status.success());
    std::fs::write(bed.at("/srv/empty/manualhive.db"), "db").unwrap();
    let out = bed.install(&[]);
    assert!(out.status.success(), "{:?}", text(&out));
    assert!(!text(&out).0.contains("+ find"));
    // On an upgrade, a symlinked watch folder leaves the installed binary
    // and settings as they were (no half-done install).
    let bin = bed.at("/opt/manualhive/bin/manualhive");
    let env = bed.at("/etc/manualhive/manualhive.env");
    std::fs::write(&bin, "old binary").unwrap();
    let env_before = read(&env);
    let out = bed.install(&["--watch-dir", "/srv/inbox"]);
    assert!(!out.status.success(), "{:?}", text(&out));
    assert_eq!(read(&bin), "old binary");
    assert_eq!(read(&env), env_before);
}

/// The tarball and the image carry the full licence
/// texts of the crates in the binary, generated from the cargo registry.
#[test]
fn third_party_licenses_hold_the_crate_licence_texts() {
    let out_dir = tempfile::tempdir().unwrap();
    let out_file = out_dir.path().join("THIRD_PARTY_LICENSES");
    let out = Command::new(repo().join("scripts/third-party-licenses.sh"))
        .arg("--out")
        .arg(&out_file)
        .current_dir(repo())
        .output()
        .unwrap();
    let (o, e) = text(&out);
    assert!(out.status.success(), "{o}{e}");
    let licenses = read(&out_file);
    // Every crate gets a section; well-known ones with their real texts.
    assert!(licenses.contains("\ntantivy 0."), "tantivy section");
    assert!(licenses.contains("\naxum 0."), "axum section");
    assert!(licenses.contains("Apache License"), "Apache-2.0 text");
    assert!(
        licenses.contains("Permission is hereby granted, free of charge"),
        "MIT text"
    );
    assert!(
        !licenses.contains("\nmanualhive-"),
        "own crates are not listed"
    );
    // MIT crates without a licence file get a copyright notice:
    // the authors from Cargo.toml plus the licence
    // text of a crate from the same repository or the standard MIT text.
    let section = |name: &str| -> String {
        let start = licenses
            .find(&format!("\n{name} "))
            .unwrap_or_else(|| panic!("{name} section"));
        let rest = &licenses[start + 1..];
        // Header line, separator, body up to the next separator.
        rest.split("\n=====").nth(1).unwrap_or(rest).to_owned()
    };
    let common = section("tantivy-common");
    assert!(common.contains("Copyright: Paul Masurel"), "{common}");
    assert!(
        common.contains("Copyright (c) 2018 by the project authors"),
        "{common}"
    );
    let whatlang = section("whatlang");
    assert!(whatlang.contains("Copyright: Serhii Potapov"), "{whatlang}");
    assert!(
        whatlang.contains("Permission is hereby granted, free of charge"),
        "{whatlang}"
    );
    let tarball = read(&repo().join("scripts/release-tarball.sh"));
    assert!(tarball.contains("licenses/THIRD_PARTY_LICENSES"));
    assert!(tarball.contains("licenses/web/THIRD_PARTY_LICENSES.txt"));
}

/// The image HEALTHCHECK drops to nobody only when it
/// runs as root; under `--user` or rootless Podman (where setpriv cannot
/// change ids) it runs `manualhive health` directly.
#[test]
fn healthcheck_drops_privileges_only_as_root() {
    let dockerfile = read(&repo().join("Dockerfile"));
    let line = dockerfile
        .lines()
        .skip_while(|l| !l.starts_with("HEALTHCHECK"))
        .nth(1)
        .expect("HEALTHCHECK CMD line")
        .trim();
    let cmd: Vec<String> = serde_json::from_str(line.strip_prefix("CMD ").unwrap()).unwrap();
    assert_eq!(&cmd[..2], ["/bin/sh", "-c"]);
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.path().join("calls");
    let stub = |name: &str, body: &str| {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    };
    stub("id", "echo \"$FAKE_UID\"");
    stub(
        "setpriv",
        &format!("echo \"setpriv $*\" >>{}", log.display()),
    );
    stub(
        "manualhive",
        &format!("echo \"manualhive $*\" >>{}", log.display()),
    );
    let script = cmd[2].replace(
        "/usr/local/bin/manualhive",
        &bin.join("manualhive").display().to_string(),
    );
    for (uid, expected) in [
        ("0", "setpriv --reuid=65534 --regid=65534 --clear-groups --"),
        ("1234", "manualhive health"),
    ] {
        let _ = std::fs::remove_file(&log);
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("FAKE_UID", uid)
            .output()
            .unwrap();
        let (o, e) = text(&out);
        assert!(out.status.success(), "{o}{e}");
        let calls = read(&log);
        assert!(calls.starts_with(expected), "uid {uid}: {calls}");
        assert_eq!(calls.lines().count(), 1, "uid {uid}: {calls}");
    }
}

/// Every setting the configuration reads is described in `manualhive
/// --help` (the recall addresses were missing).
#[test]
fn help_lists_every_setting() {
    let usage = Command::new(env!("CARGO_BIN_EXE_manualhive"))
        .arg("--help")
        .output()
        .unwrap();
    let usage = String::from_utf8_lossy(&usage.stdout);
    let source = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/src/config.rs"),
    )
    .unwrap();
    let mut n = 0;
    for line in source.lines() {
        let Some(rest) = line.strip_prefix("pub const ENV_") else {
            continue;
        };
        let name = rest.split('"').nth(1).unwrap();
        assert!(usage.contains(name), "{name} is not in manualhive --help");
        n += 1;
    }
    assert!(n >= 18, "only {n} settings found");
    assert!(usage.contains("MANUALHIVE_RECALL_CPSC_URL"));
}
