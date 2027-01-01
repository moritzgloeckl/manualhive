//! The snapshot sanitiser child as the server runs it: the built
//! `manualhive` binary started as `manualhive sanitize`, with its real
//! memory, CPU and wall-clock limits, on real hostile pages.

use std::time::{Duration, Instant};

use manualhive_server::snapshot::isolate::{
    CHILD_ENV, CHILD_MARKER, Failure, Limits, Sanitizer, Unavailable,
};
use manualhive_server::snapshot::{self, Sanitized};

const BIN: &str = env!("CARGO_BIN_EXE_manualhive");

/// One test at a time: they check that this process has no children left.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn source() -> url::Url {
    url::Url::parse("https://example.com/manual/page.html").unwrap()
}

/// Child processes of this test process (running or not yet reaped).
fn children() -> Vec<String> {
    let mut out = Vec::new();
    for task in std::fs::read_dir("/proc/self/task").unwrap() {
        let path = task.unwrap().path().join("children");
        if let Ok(list) = std::fs::read_to_string(path) {
            out.extend(list.split_whitespace().map(str::to_owned));
        }
    }
    out
}

/// Peak resident memory of this process (KiB).
fn peak_rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .unwrap()
}

/// An executable shell script standing in for the sanitiser binary.
fn script(dir: &tempfile::TempDir, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.path().join("fake-sanitizer");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn body(s: &Sanitized) -> String {
    let at = s.html.find("-->\n").unwrap() + 4;
    s.html[at..].to_ascii_lowercase()
}

#[tokio::test]
async fn normal_pages_are_sanitized_by_the_child_exactly_as_in_process() {
    let _serial = SERIAL.lock().await;
    let page = "<html><head><title>Boiler  manual</title><script>alert(1)</script>\
                <base href=\"https://evil.example/\"></head><body onload=\"x()\">\
                <h1 onclick='y()'>Descaling</h1><p style=\"color: red; position: fixed\">\
                Fill &amp; rinse</p><a href=\"/relative\">c</a> é ü ✓\0 1 < 2\
                <table><tr><td>cell</td></tr></table><!-- c --></body></html>";
    let s = Sanitizer::new(BIN);
    let child = s.run_child(page, &source(), "2026-12-10").await.unwrap();
    assert_eq!(child, snapshot::sanitize(page, &source(), "2026-12-10"));
    assert!(!child.html.contains("alert"), "{}", child.html);
    assert!(
        child
            .html
            .contains("<a href=\"https://example.com/relative\" rel=\"noopener noreferrer\">c</a>"),
        "{}",
        child.html
    );
    assert_eq!(child.title.as_deref(), Some("Boiler manual"));
    assert_eq!(child.notice, None);
    // The fallback is not used for it either.
    let via = s.snapshot(page.to_owned(), &source(), "2026-12-10").await;
    assert_eq!(via.unwrap(), child);
    assert!(children().is_empty(), "{:?}", children());
}

/// Deeply nested CSS in a `style` attribute made ammonia before 4.2.9 panic
/// (RUSTSEC-2026-0756), which cost the page its formatting.
#[tokio::test]
async fn deeply_nested_css_does_not_crash_the_child() {
    let _serial = SERIAL.lock().await;
    let css = format!("width: {}1px{}", "calc(".repeat(200), ")".repeat(200));
    let page = format!("<p style=\"{css}\">Nested</p><p><b>Drain the pump</b></p>");
    let child = Sanitizer::new(BIN)
        .run_child(&page, &source(), "2026-12-10")
        .await
        .expect("the child survives");
    assert!(child.html.contains("<b>Drain the pump</b>"));
}

#[tokio::test]
async fn xss_payloads_are_removed_through_the_child() {
    let _serial = SERIAL.lock().await;
    let s = Sanitizer::new(BIN);
    for payload in [
        // <style> inside SVG is markup in browsers.
        "<svg><style><img src=x onerror=alert(document.domain)></style></svg>",
        "<svg><a><set attributeName=\"href\" to=\"javascript:alert(1)\"/><text>x</text></a></svg>",
        "<svg><a><animate attributeName=href values=\"javascript:alert(1)\"/></a></svg>",
        "<svg onload=alert(1)>",
        "<svg/onload=alert(1)>",
        "<math><mtext><table><mglyph><style><img src=x onerror=alert(1)>",
        "<math><mi xlink:href=\"javascript:alert(1)\">x</mi></math>",
        "<form><math><mtext></form><form><mglyph><style></math><img src onerror=alert(1)>",
        "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\"></noscript>",
        "<style><img src=x onerror=alert(1)></style>",
        "<template><img src=x onerror=alert(1)></template>",
        "<iframe srcdoc=\"<script>alert(1)</script>\"></iframe>",
        "<table><style><img src=x onerror=alert(1)></style></table>",
        "<div><p>unclosed <b>nested <i>tags <img src=x onerror=alert(1) <p>",
        "<<img src=x onerror=alert(1)//>",
        "<img src=x onerror=alert(1)",
        "<a href=\"javascript:alert(1)\">x</a>",
        "<a href=\"JaVaScRiPt:alert(1)\">x</a>",
        "<a href=\" \t\njavascript:alert(1)\">x</a>",
        "<a href=\"java\tscript:alert(1)\">x</a>",
        "<a href=\"jav&#x09;ascript:alert(1)\">x</a>",
        "<a href=\"&#106;&#97;&#118;&#97;&#115;&#99;&#114;&#105;&#112;&#116;&#58;alert(1)\">x</a>",
        "<a href=\"&#x6A;avascript&colon;alert(1)\">x</a>",
        "<a href=\"vbscript:msgbox(1)\">x</a>",
        "<a href=\"data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==\">x</a>",
        "<img src=\"javascript:alert(1)\">",
        "<img src=\"data:image/svg+xml,<svg onload=alert(1)>\">",
        "<img srcset=\"javascript:alert(1) 1x, https://x/y.png 2x\">",
        "<form action=\"javascript:alert(1)\"><input type=submit></form>",
        "<button formaction=\"javascript:alert(1)\">x</button>",
        "<meta http-equiv=\"refresh\" content=\"0;url=javascript:alert(1)\">",
        "<base href=\"javascript:alert(1)//\">",
        "<link rel=stylesheet href=\"https://evil.example/x.css\">",
        "<p style=\"background:url(javascript:alert(1))\">x</p>",
        "<p style=\"color: red; background-image: url('https://evil.example/t.png')\">x</p>",
        "<p style=\"width: expression(alert(1))\">x</p>",
        "<p style=\"background-color: image-set('https://evil.example/a.png' 1x)\">x</p>",
        "<p style=\"color: -WEBKIT-IMAGE-SET('https://evil.example/a.png' 1x)\">x</p>",
        "<p style=\"color: Cross-Fade(red, blue 50%)\">x</p>",
        "<p style=\"color:\\72 ed; x: u\\72l(https://evil.example)\">x</p>",
        "<object data=\"javascript:alert(1)\"></object><embed src=\"javascript:alert(1)\">",
    ] {
        let clean = s.run_child(payload, &source(), "2026-12-10").await.unwrap();
        let b = body(&clean);
        for bad in [
            "image-set",
            "cross-fade",
            "evil.example",
            "<script",
            "<style",
            "<svg",
            "<math",
            "<img src=\"x",
            "onerror",
            "onload",
            "onclick",
            "onmouseover",
            "javascript",
            "vbscript",
            "data:",
            "<set",
            "<animate",
            "<iframe",
            "<object",
            "<embed",
            "<form",
            "formaction",
            "action=",
            "<base",
            "<meta",
            "<link",
            "http-equiv",
            "srcset",
            "url(",
            "expression",
            "alert",
            "<mglyph",
            "<template",
        ] {
            assert!(!b.contains(bad), "{bad:?} left in {b}\n(from {payload})");
        }
    }
    assert!(children().is_empty(), "{:?}", children());
}

/// The three resource-exhaustion pages (and the
/// round-1 depth bomb): each ends within the wall-clock budget with a
/// clean copy or the text-only copy; this process stays small and no
/// child is left behind.
#[tokio::test]
async fn pathological_pages_end_in_time_with_bounded_memory() {
    let _serial = SERIAL.lock().await;
    let s = Sanitizer::new(BIN);
    let pages = [
        // 5 MiB of comments (quadratic comment scan of the old pre-pass).
        ("comments", "<!---->x<!-- a -- b -->".repeat(230_000)),
        // ~391 KiB: re-opened formatting elements (~50M cloned nodes and
        // ~10 GB in-process).
        (
            "formatting",
            format!(
                "<div>{}</div>{}deep end",
                (0..505).map(|k| format!("<b id={k}>")).collect::<String>(),
                "<p>x".repeat(99_000)
            ),
        ),
        // One tag with 200,000 attributes (quadratic duplicate check).
        (
            "attributes",
            format!(
                "<p {}>attr end</p>",
                (0..200_000).map(|i| format!("a{i}=1 ")).collect::<String>()
            ),
        ),
        ("depth", format!("{}deep end", "<div>".repeat(200_000))),
    ];
    let rss_before = peak_rss_kib();
    for (what, page) in pages {
        let started = Instant::now();
        let r = s.snapshot(page, &source(), "2026-12-10").await.unwrap();
        let took = started.elapsed();
        println!("{what}: {took:?}, notice {:?}", r.notice);
        assert!(
            took < s.limits().wall + Duration::from_secs(5),
            "{what}: {took:?}"
        );
        match &r.notice {
            Some(n) => {
                assert!(
                    n.starts_with("Only the text of this page was saved: "),
                    "{n}"
                );
                assert!(r.html.contains(n.as_str()), "{what}");
                assert!(r.html.contains("Content-Security-Policy"));
            }
            None => assert!(r.html.contains("Content-Security-Policy")),
        }
        if what != "comments" {
            assert!(
                r.text.ends_with("end"),
                "{what}: {:?}",
                &r.text[r.text.len().saturating_sub(100)..]
            );
        }
        assert!(children().is_empty(), "{what}: {:?}", children());
    }
    // The formatting page exceeds the child's memory limit; it is never
    // built in this process.
    let grown = peak_rss_kib().saturating_sub(rss_before);
    println!("peak RSS of this process grew by {grown} KiB");
    assert!(grown < 256 * 1024, "this process grew by {grown} KiB");
}

#[tokio::test]
async fn the_formatting_bomb_hits_the_memory_limit() {
    let _serial = SERIAL.lock().await;
    let page = format!(
        "<div>{}</div>{}",
        (0..505).map(|k| format!("<b id={k}>")).collect::<String>(),
        "<p>x".repeat(99_000)
    );
    let r = Sanitizer::new(BIN)
        .run_child(&page, &source(), "2026-12-10")
        .await;
    assert_eq!(r.unwrap_err(), Failure::Memory);
    assert!(children().is_empty(), "{:?}", children());
}

#[tokio::test]
async fn a_child_that_overruns_the_wall_clock_is_killed_and_reaped() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        wall: Duration::from_secs(1),
        ..Limits::default()
    };
    let s = Sanitizer::new(script(&dir, "exec /bin/sleep 60")).with_limits(limits);
    let started = Instant::now();
    let r = s.run_child("<p>x</p>", &source(), "2026-12-10").await;
    assert_eq!(r.unwrap_err(), Failure::Timeout);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(children().is_empty(), "{:?}", children());
    // Through `snapshot`, the page's text is saved with the reason.
    let r = s
        .snapshot(
            "<p>Descale <b>monthly</b></p>".into(),
            &source(),
            "2026-12-10",
        )
        .await
        .unwrap();
    assert_eq!(
        r.notice.as_deref(),
        Some("Only the text of this page was saved: cleaning up the page took too long.")
    );
    assert_eq!(r.text, "Descale monthly");
    assert!(children().is_empty(), "{:?}", children());
}

#[tokio::test]
async fn oversized_output_crashes_and_missing_binaries_fall_back() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    // Endless output: reading stops at the cap and the child is gone.
    let s = Sanitizer::new(script(&dir, "exec /bin/cat /dev/zero"));
    let started = Instant::now();
    let r = s.run_child("<p>x</p>", &source(), "2026-12-10").await;
    assert_eq!(r.unwrap_err(), Failure::OutputTooLarge);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(children().is_empty(), "{:?}", children());
    let s = Sanitizer::new(script(&dir, "/bin/cat >/dev/null; echo MHSAN1; exit 0"));
    assert!(matches!(
        s.run_child("<p>x</p>", &source(), "2026-12-10").await,
        Err(Failure::Crashed(_))
    ));
    let s = Sanitizer::new(script(&dir, "exit 3"));
    assert!(matches!(
        s.run_child("<p>x</p>", &source(), "2026-12-10").await,
        Err(Failure::Crashed(_))
    ));
    let s = Sanitizer::new(dir.path().join("missing"));
    assert!(matches!(
        s.run_child("<p>x</p>", &source(), "2026-12-10").await,
        Err(Failure::Spawn(_))
    ));
    let r = s
        .snapshot("<p>x</p>".into(), &source(), "2026-12-10")
        .await
        .unwrap();
    assert_eq!(
        r.notice.as_deref(),
        Some("Only the text of this page was saved: the page could not be cleaned up.")
    );
    assert!(children().is_empty(), "{:?}", children());
}

#[tokio::test]
async fn at_most_two_children_run_at_once() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        wall: Duration::from_secs(2),
        ..Limits::default()
    };
    let s = Sanitizer::new(script(&dir, "exec /bin/sleep 60")).with_limits(limits);
    let src = source();
    let (a, b, c) = tokio::join!(
        s.snapshot("<p>a</p>".into(), &src, "d"),
        s.snapshot("<p>b</p>".into(), &src, "d"),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            s.snapshot("<p>c</p>".into(), &src, "d").await
        },
    );
    assert!(a.unwrap().notice.is_some());
    assert!(b.unwrap().notice.is_some());
    assert_eq!(c.unwrap_err(), Unavailable::Busy);
    // Free again afterwards.
    let s = Sanitizer::new(BIN);
    assert!(
        s.snapshot("<p>x</p>".into(), &source(), "d")
            .await
            .unwrap()
            .notice
            .is_none()
    );
    assert!(children().is_empty(), "{:?}", children());
}

#[tokio::test]
async fn the_subcommand_is_not_for_users() {
    let _serial = SERIAL.lock().await;
    let run = |args: &[&str], env: bool, input: &[u8]| {
        use std::io::Write;
        let mut cmd = std::process::Command::new(BIN);
        cmd.arg("sanitize").args(args).env_remove(CHILD_ENV);
        if env {
            cmd.env(CHILD_ENV, "1");
        }
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(input);
        drop(stdin);
        child.wait_with_output().unwrap()
    };
    let full = [CHILD_MARKER, "536870912", "10"];
    let header = b"MHSANIN1\nhttps://example.com/\nd\n";
    for (args, env) in [
        (&[][..], true),
        (&full[..], false),
        (&["--other", "536870912", "10"][..], true),
        (&full[..2], true),
        // The old form with the URL in the arguments is refused.
        (
            &[CHILD_MARKER, "536870912", "10", "https://example.com/", "d"][..],
            true,
        ),
    ] {
        let out = run(args, env, header);
        assert_eq!(out.status.code(), Some(2), "{args:?} {env}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("used internally by the server"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty());
    }
    // The help does not mention it.
    let help = std::process::Command::new(BIN)
        .arg("--help")
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&help.stdout).contains("sanitize"));
    // Without the input header it refuses the page.
    let out = run(&full, true, b"<p>x</p>");
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stdout.is_empty());
    // With marker, variable and header it works (empty page).
    let out = run(&full, true, header);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.starts_with(b"MHSAN1\n"));
    assert!(children().is_empty(), "{:?}", children());
}

/// The page's address goes to the child on stdin, never in its
/// arguments (which any local user can read in the process list).
#[tokio::test]
async fn the_page_address_is_not_in_the_child_arguments() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let args = dir.path().join("args");
    let input = dir.path().join("input");
    let s = Sanitizer::new(script(
        &dir,
        &format!(
            "echo \"$@\" > '{}'; /bin/cat > '{}'; exit 3",
            args.display(),
            input.display()
        ),
    ));
    let src = url::Url::parse("https://example.com/private/manual?token=abc123").unwrap();
    let r = s.run_child("<p>x</p>", &src, "2026-12-10").await;
    assert!(matches!(r, Err(Failure::Crashed(_))));
    let args = std::fs::read_to_string(&args).unwrap();
    assert!(!args.contains("example.com"), "{args}");
    assert!(!args.contains("abc123"), "{args}");
    assert!(!args.contains("2026-12-10"), "{args}");
    let input = std::fs::read_to_string(&input).unwrap();
    assert_eq!(
        input,
        format!("MHSANIN1\n{src}\n2026-12-10\n<p>x</p>"),
        "header, then the page"
    );
    assert!(children().is_empty(), "{:?}", children());
}

/// Shutdown kills running children at once (no waiting for the
/// wall-clock budget, which is longer than Docker's 10 s stop grace) and
/// refuses new ones; no text fallback is made for a stopping server.
#[tokio::test]
async fn shutdown_kills_running_children_at_once() {
    let _serial = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        wall: Duration::from_secs(60),
        ..Limits::default()
    };
    let s = Sanitizer::new(script(&dir, "exec /bin/sleep 60")).with_limits(limits);
    let (a, b) = (s.clone(), s.clone());
    let src = source();
    let first = tokio::spawn({
        let src = src.clone();
        async move { a.snapshot("<p>a</p>".into(), &src, "d").await }
    });
    let second = tokio::spawn({
        let src = src.clone();
        async move { b.snapshot("<p>b</p>".into(), &src, "d").await }
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while children().len() < 2 {
        assert!(Instant::now() < deadline, "children did not start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let started = Instant::now();
    s.shutdown();
    assert_eq!(first.await.unwrap().unwrap_err(), Unavailable::Stopped);
    assert_eq!(second.await.unwrap().unwrap_err(), Unavailable::Stopped);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert!(children().is_empty(), "{:?}", children());
    assert!(s.is_stopped());
    // Nothing new is started afterwards.
    assert_eq!(
        s.snapshot("<p>c</p>".into(), &src, "d").await.unwrap_err(),
        Unavailable::Stopped
    );
    assert_eq!(
        s.run_child("<p>c</p>", &src, "d").await.unwrap_err(),
        Failure::Stopped
    );
    assert!(children().is_empty(), "{:?}", children());
}

/// Low-memory settings: one child at a time and a 256 MiB
/// limit still sanitise normal pages with the real binary.
#[tokio::test]
async fn low_memory_settings_still_sanitise_normal_pages() {
    let _serial = SERIAL.lock().await;
    let limits = Limits {
        memory_bytes: 256 * 1024 * 1024,
        ..Limits::default()
    };
    let s = Sanitizer::new(BIN).with_max_children(1).with_limits(limits);
    assert_eq!(s.max_children(), 1);
    let page = format!(
        "<html><head><title>Dryer</title></head><body>{}</body></html>",
        "<p>Clean the <b>lint</b> filter after every load.</p>".repeat(20_000)
    );
    let clean = s.snapshot(page, &source(), "2026-12-11").await.unwrap();
    assert_eq!(clean.notice, None, "{:?}", clean.notice);
    assert_eq!(clean.title.as_deref(), Some("Dryer"));
    // The single slot: a second copy while one runs is refused as busy.
    let dir = tempfile::tempdir().unwrap();
    let slow = Sanitizer::new(script(&dir, "exec /bin/sleep 60"))
        .with_max_children(1)
        .with_limits(Limits {
            wall: Duration::from_secs(2),
            ..limits
        });
    let src = source();
    let (a, b) = tokio::join!(slow.snapshot("<p>a</p>".into(), &src, "d"), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        slow.snapshot("<p>b</p>".into(), &src, "d").await
    });
    assert!(a.unwrap().notice.is_some());
    assert_eq!(b.unwrap_err(), Unavailable::Busy);
    assert!(children().is_empty(), "{:?}", children());
}

/// The server starts its children through /proc/self/exe on
/// Linux, which keeps working after the binary file is replaced (the
/// in-place upgrade case is exercised end to end in tests/binary.rs).
#[cfg(target_os = "linux")]
#[test]
fn the_server_starts_children_through_proc_self_exe() {
    let s = Sanitizer::current_exe();
    assert_eq!(s.program(), std::path::Path::new("/proc/self/exe"));
    assert_eq!(s.max_children(), 2);
}
