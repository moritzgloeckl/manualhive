//! The snapshot sanitiser in its own process.
//!
//! html5ever (behind `ammonia`) can take minutes and gigabytes on hostile
//! markup, and a thread cannot be stopped. So the server re-executes its
//! own binary as `manualhive sanitize` ([`child_main`]), writes the page to
//! the child's stdin and reads the clean copy from its stdout:
//! - the child lowers its own limits first (`setrlimit` through `rustix`,
//!   no `unsafe`): address space and data ([`Limits::memory_bytes`]), CPU
//!   time ([`Limits::cpu_seconds`], `SIGXCPU`, then `SIGKILL` a second
//!   later), no core dumps, no file writes;
//! - the parent clears the child's environment, caps what it writes
//!   ([`MAX_INPUT_BYTES`]) and reads (four times the input plus 1 MiB of
//!   stdout, [`STDERR_CAP`] of stderr), kills the child after the wall-clock
//!   budget ([`Limits::wall`], this also covers platforms where the limits
//!   cannot be set) and always reaps it;
//! - at most [`MAX_CHILDREN`] children run at once (configurable,
//!   `MANUALHIVE_SANITIZE_CHILDREN`); more requests are refused as busy.
//!   Over HTTP this does not happen: URL imports are capped at no more
//!   than the configured children first ([`crate::api::import_slots`]), so
//!   a second import is refused as `busy` before it downloads anything;
//!   the check is kept as defence in depth for other callers;
//! - the page's address and date travel in a header on stdin, never in
//!   the child's arguments (which other local users can read);
//! - on Linux the child is started through `/proc/self/exe`, so replacing
//!   the binary on disk (an in-place upgrade) does not break snapshots
//!   until the restart;
//! - [`Sanitizer::shutdown`] (server shutdown) kills running children at
//!   once and refuses new ones, so a stop is not held up by a page for up
//!   to [`WALL_TIMEOUT`].
//!
//! When the child fails (crash, memory, CPU, time or output limit), the
//! copy falls back to the page's text ([`super::text_only`], one linear
//! pass, no tree) with a notice saying why.

use std::path::PathBuf;
use std::process::{ExitCode, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::Sanitized;

/// Address space (and data segment) the child may use by default
/// (`MANUALHIVE_SANITIZE_MEMORY_MB`).
pub const MEMORY_LIMIT_BYTES: u64 = manualhive_core::config::DEFAULT_SANITIZE_MEMORY_BYTES;
/// CPU seconds the child may use.
pub const CPU_LIMIT_SECS: u64 = 10;
/// Wall-clock time after which the parent kills the child.
pub const WALL_TIMEOUT: Duration = Duration::from_secs(20);
/// Sanitiser children that may run at once by default
/// (`MANUALHIVE_SANITIZE_CHILDREN`).
pub const MAX_CHILDREN: usize = manualhive_core::config::DEFAULT_SANITIZE_CHILDREN;
/// Largest page (decoded, UTF-8) given to the child; larger pages get the
/// text-only copy straight away. Pages are fetched with at most
/// [`crate::fetch::MAX_PAGE_BYTES`], which decodes to less than this.
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
/// Most bytes of the child's stderr kept (for the log).
pub const STDERR_CAP: usize = 8 * 1024;
/// First argument after `sanitize`: marks the internal call.
pub const CHILD_MARKER: &str = "--manualhive-internal-child";
/// Environment variable the parent sets (to `1`) for the child.
pub const CHILD_ENV: &str = "MANUALHIVE_SANITIZE_CHILD";
/// First line of the child's output.
const FRAME_MAGIC: &str = "MHSAN1";
/// First line of the child's input. The header (this line, the source URL
/// and the date, one per line) comes before the page, so the page's address
/// never shows in the process list.
const INPUT_MAGIC: &str = "MHSANIN1";
/// Longest input header accepted by the child.
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// Most stdout bytes read for an input of `input` bytes.
pub fn output_cap(input: usize) -> usize {
    input.saturating_mul(4).saturating_add(1024 * 1024)
}

/// Resource limits of one sanitiser child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub memory_bytes: u64,
    pub cpu_seconds: u64,
    pub wall: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            memory_bytes: MEMORY_LIMIT_BYTES,
            cpu_seconds: CPU_LIMIT_SECS,
            wall: WALL_TIMEOUT,
        }
    }
}

/// Why the child did not produce a clean copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The page is larger than [`MAX_INPUT_BYTES`].
    InputTooLarge,
    /// The child could not be started.
    Spawn(String),
    /// Killed after [`Limits::wall`].
    Timeout,
    /// Stopped by its CPU-time limit (`SIGXCPU`).
    Cpu,
    /// Ran out of its memory limit.
    Memory,
    /// Killed outright (`SIGKILL`): the hard CPU limit or the kernel's
    /// out-of-memory killer; which one cannot be told apart.
    Limit,
    /// Wrote more than [`output_cap`].
    OutputTooLarge,
    /// Anything else (exit status or unreadable output).
    Crashed(String),
    /// Killed because the server is shutting down ([`Sanitizer::shutdown`]).
    Stopped,
}

impl Failure {
    /// The reason shown in the text-only copy.
    pub fn reason(&self) -> &'static str {
        match self {
            Failure::InputTooLarge => "the page is too large to keep its layout",
            Failure::Spawn(_) | Failure::Crashed(_) => "the page could not be cleaned up",
            Failure::Timeout => "cleaning up the page took too long",
            Failure::Cpu => "the page needed too much processing to keep its layout",
            Failure::Memory => "the page needed too much memory to keep its layout",
            Failure::Limit => "the page needed too many resources to keep its layout",
            Failure::OutputTooLarge => "the cleaned-up page would have been too large",
            Failure::Stopped => "the server was shutting down",
        }
    }
}

/// Why no copy could be made at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// [`MAX_CHILDREN`] sanitisers are already running. Defence in depth:
    /// the HTTP import paths are capped below this before they get here.
    Busy,
    /// The server is shutting down ([`Sanitizer::shutdown`]), or the
    /// fallback task stopped.
    Stopped,
}

/// Runs the sanitiser child; cheap to clone (clones share the child slots
/// and the shutdown switch).
#[derive(Debug, Clone)]
pub struct Sanitizer {
    program: PathBuf,
    limits: Limits,
    max_children: usize,
    slots: Arc<tokio::sync::Semaphore>,
    stop: tokio_util::sync::CancellationToken,
}

impl Sanitizer {
    /// A sanitiser that runs `program sanitize …` (the `manualhive` binary).
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Sanitizer {
            program: program.into(),
            limits: Limits::default(),
            max_children: MAX_CHILDREN,
            slots: Arc::new(tokio::sync::Semaphore::new(MAX_CHILDREN)),
            stop: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// A sanitiser that runs this very binary (the server): through
    /// `/proc/self/exe` on Linux, which stays valid when the file is
    /// replaced or deleted while the server runs (an in-place upgrade),
    /// elsewhere the path of the running binary. When that is unknown,
    /// every copy falls back to text.
    pub fn current_exe() -> Self {
        Self::new(self_exe())
    }

    /// The same sanitiser with at most `n` (at least 1) children at once.
    /// Call before cloning: clones made earlier keep the old slots.
    pub fn with_max_children(mut self, n: usize) -> Self {
        let n = n.max(1);
        self.max_children = n;
        self.slots = Arc::new(tokio::sync::Semaphore::new(n));
        self
    }

    /// Children that may run at once.
    pub fn max_children(&self) -> usize {
        self.max_children
    }

    /// Kills every running child (their snapshots end with
    /// [`Unavailable::Stopped`], no text fallback) and refuses new ones.
    /// For server shutdown; affects all clones.
    pub fn shutdown(&self) {
        self.stop.cancel();
    }

    /// Whether [`Self::shutdown`] was called.
    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// The program the children run.
    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    /// The same sanitiser with other limits.
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The copy of `html` fetched from `source`: sanitised by the child,
    /// or the text-only copy (with [`Sanitized::notice`] set) when the
    /// child fails. Refused while [`MAX_CHILDREN`] copies are being made.
    pub async fn snapshot(
        &self,
        html: String,
        source: &url::Url,
        saved_at: &str,
    ) -> Result<Sanitized, Unavailable> {
        if self.is_stopped() {
            return Err(Unavailable::Stopped);
        }
        let _slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Unavailable::Busy)?;
        let failure = match self.run_child(&html, source, saved_at).await {
            Ok(clean) => return Ok(clean),
            Err(Failure::Stopped) => return Err(Unavailable::Stopped),
            Err(f) => f,
        };
        tracing::warn!(
            source = %crate::fetch::ledger_url(source),
            bytes = html.len(),
            "sanitising a snapshot failed ({failure:?}); saving its text only"
        );
        let (source, saved_at) = (source.clone(), saved_at.to_owned());
        tokio::task::spawn_blocking(move || {
            super::text_only(&html, &source, &saved_at, failure.reason())
        })
        .await
        .map_err(|_| Unavailable::Stopped)
    }

    /// Sanitises `html` in a child process within [`Self::limits`]. The
    /// child is always killed (if still running) and reaped before this
    /// returns; [`Self::shutdown`] kills it at once ([`Failure::Stopped`]).
    pub async fn run_child(
        &self,
        html: &str,
        source: &url::Url,
        saved_at: &str,
    ) -> Result<Sanitized, Failure> {
        if html.len() > MAX_INPUT_BYTES {
            return Err(Failure::InputTooLarge);
        }
        if self.is_stopped() {
            return Err(Failure::Stopped);
        }
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.arg("sanitize")
            .arg(CHILD_MARKER)
            .arg(self.limits.memory_bytes.to_string())
            .arg(self.limits.cpu_seconds.to_string())
            .env_clear()
            .env(CHILD_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Windows cannot start a process without it.
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        let mut child = cmd.spawn().map_err(|e| Failure::Spawn(e.to_string()))?;
        let (stdin, stdout, stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let cap = output_cap(html.len());
        let header = input_header(source, saved_at);
        let work = async {
            let write = async {
                if let Some(mut w) = stdin {
                    // A child that stops reading (crashed, killed) makes
                    // this fail; its exit status tells why.
                    let _ = w.write_all(header.as_bytes()).await;
                    let _ = w.write_all(html.as_bytes()).await;
                    let _ = w.shutdown().await;
                }
            };
            // Reading stops at the cap, which closes the pipe: a child
            // that writes more fails on its next write.
            let out = read_capped(stdout, cap + 1);
            let err = read_capped(stderr, STDERR_CAP);
            let ((), out, err) = tokio::join!(write, out, err);
            (out, err, child.wait().await)
        };
        let finished = tokio::select! {
            r = tokio::time::timeout(self.limits.wall, work) => r.map_err(|_| Failure::Timeout),
            () = self.stop.cancelled() => Err(Failure::Stopped),
        };
        let (out, err, status) = match finished {
            Ok(done) => done,
            Err(why) => {
                // `kill` sends SIGKILL and waits for the child (reaps it).
                let _ = child.kill().await;
                return Err(why);
            }
        };
        let status = status.map_err(|e| Failure::Crashed(e.to_string()))?;
        if out.len() > cap {
            return Err(Failure::OutputTooLarge);
        }
        if !status.success() {
            let err = String::from_utf8_lossy(&err);
            tracing::debug!("sanitiser child: {status}: {err}");
            return Err(classify(status, &err));
        }
        parse_frame(&out).ok_or_else(|| Failure::Crashed("unreadable output".into()))
    }
}

/// The path to start this binary again: `/proc/self/exe` on Linux (when
/// procfs is mounted), else [`std::env::current_exe`].
fn self_exe() -> PathBuf {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let proc_exe = std::path::Path::new("/proc/self/exe");
        if proc_exe.exists() {
            return proc_exe.to_path_buf();
        }
    }
    std::env::current_exe().unwrap_or_default()
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>, cap: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(r) = pipe {
        let _ = r
            .take(u64::try_from(cap).unwrap_or(u64::MAX))
            .read_to_end(&mut buf)
            .await;
    }
    buf
}

fn classify(status: ExitStatus, stderr: &str) -> Failure {
    #[cfg(unix)]
    {
        use rustix::process::Signal;
        use std::os::unix::process::ExitStatusExt;
        // SIGXCPU: the soft CPU limit. SIGKILL: the hard CPU limit (a
        // second after SIGXCPU, only if that did not end the child) or the
        // kernel's out-of-memory killer, so not reported as CPU.
        match status.signal() {
            Some(s) if s == Signal::XCPU.as_raw() => return Failure::Cpu,
            Some(s) if s == Signal::KILL.as_raw() => return Failure::Limit,
            _ => {}
        }
    }
    if stderr.contains("memory allocation") {
        return Failure::Memory;
    }
    Failure::Crashed(status.to_string())
}

/// The child's input header: [`INPUT_MAGIC`], the source URL and the date,
/// one per line (line breaks in the date are replaced; a URL has none).
fn input_header(source: &url::Url, saved_at: &str) -> String {
    let date: String = saved_at
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    format!("{INPUT_MAGIC}\n{}\n{date}\n", source.as_str())
}

/// Splits the child's input into source URL, date and page; `None` when
/// the header is missing or malformed.
fn parse_input(input: &[u8]) -> Option<(url::Url, String, &[u8])> {
    let head = &input[..input.len().min(MAX_HEADER_BYTES)];
    let mut ends = head
        .iter()
        .enumerate()
        .filter(|&(_, &b)| b == b'\n')
        .map(|(i, _)| i);
    let (m, u, d) = (ends.next()?, ends.next()?, ends.next()?);
    if &input[..m] != INPUT_MAGIC.as_bytes() {
        return None;
    }
    let source = url::Url::parse(std::str::from_utf8(&input[m + 1..u]).ok()?).ok()?;
    let date = std::str::from_utf8(&input[u + 1..d]).ok()?.to_owned();
    Some((source, date, &input[d + 1..]))
}

/// Writes `clean` as the child's output: a magic line, the lengths of
/// title (`-` for none), text and HTML, then the three in that order.
fn write_frame(out: &mut impl std::io::Write, clean: &Sanitized) -> std::io::Result<()> {
    let title = clean
        .title
        .as_ref()
        .map_or_else(|| "-".to_owned(), |t| t.len().to_string());
    write!(
        out,
        "{FRAME_MAGIC}\n{title}\n{}\n{}\n",
        clean.text.len(),
        clean.html.len()
    )?;
    if let Some(t) = &clean.title {
        out.write_all(t.as_bytes())?;
    }
    out.write_all(clean.text.as_bytes())?;
    out.write_all(clean.html.as_bytes())?;
    out.flush()
}

fn parse_frame(out: &[u8]) -> Option<Sanitized> {
    let mut rest = out;
    let mut line = || {
        let nl = rest.iter().position(|&b| b == b'\n')?;
        let l = std::str::from_utf8(&rest[..nl]).ok()?;
        rest = &rest[nl + 1..];
        Some(l)
    };
    if line()? != FRAME_MAGIC {
        return None;
    }
    let title_len = match line()? {
        "-" => None,
        n => Some(n.parse::<usize>().ok()?),
    };
    let text_len: usize = line()?.parse().ok()?;
    let html_len: usize = line()?.parse().ok()?;
    let mut take = |n: usize| {
        let s = std::str::from_utf8(rest.get(..n)?).ok()?.to_owned();
        rest = &rest[n..];
        Some(s)
    };
    let title = match title_len {
        Some(n) => Some(take(n)?),
        None => None,
    };
    let text = take(text_len)?;
    let html = take(html_len)?;
    rest.is_empty().then_some(Sanitized {
        html,
        title,
        text,
        notice: None,
    })
}

/// Lowers this process's limits (never raises them past the current hard
/// limits). Returns what could not be set.
fn apply_limits(memory: u64, cpu: u64) -> Vec<String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        let mut failed = Vec::new();
        for (resource, name, soft, hard) in [
            (Resource::Core, "core", 0, 0),
            (Resource::Fsize, "fsize", 0, 0),
            (Resource::Cpu, "cpu", cpu, cpu.saturating_add(1)),
            (Resource::As, "as", memory, memory),
            (Resource::Data, "data", memory, memory),
        ] {
            let hard = getrlimit(resource).maximum.map_or(hard, |m| m.min(hard));
            let new = Rlimit {
                current: Some(soft.min(hard)),
                maximum: Some(hard),
            };
            if let Err(e) = setrlimit(resource, new) {
                failed.push(format!("{name}: {e}"));
            }
        }
        failed
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (memory, cpu);
        vec!["resource limits are not supported on this platform".to_owned()]
    }
}

/// `manualhive sanitize` (hidden, internal): reads a page (UTF-8) on
/// stdin after a header (see [`input_header`]), writes the sanitised copy
/// on stdout. Arguments: [`CHILD_MARKER`], memory limit (bytes), CPU limit
/// (seconds). Refuses to run without the marker, without [`CHILD_ENV`]`=1`
/// or on a terminal.
pub fn child_main(args: &[String]) -> ExitCode {
    use std::io::{IsTerminal, Read};
    const NOT_FOR_USERS: &str =
        "manualhive sanitize is used internally by the server; it is not a user command";
    let [marker, memory, cpu] = args else {
        eprintln!("{NOT_FOR_USERS}");
        return ExitCode::from(2);
    };
    if marker != CHILD_MARKER
        || std::env::var_os(CHILD_ENV).is_none_or(|v| v != "1")
        || std::io::stdin().is_terminal()
    {
        eprintln!("{NOT_FOR_USERS}");
        return ExitCode::from(2);
    }
    let (Ok(memory), Ok(cpu)) = (memory.parse::<u64>(), cpu.parse::<u64>()) else {
        eprintln!("manualhive sanitize: invalid arguments");
        return ExitCode::from(2);
    };
    for failed in apply_limits(memory, cpu) {
        // The parent's wall-clock kill still applies.
        eprintln!("manualhive sanitize: limit not set ({failed})");
    }
    let mut input = Vec::new();
    let read = std::io::stdin()
        .lock()
        .take((MAX_INPUT_BYTES + MAX_HEADER_BYTES) as u64 + 1)
        .read_to_end(&mut input);
    if read.is_err() {
        eprintln!("manualhive sanitize: input unreadable");
        return ExitCode::from(3);
    }
    let Some((source, saved_at, page)) = parse_input(&input) else {
        eprintln!("manualhive sanitize: input header missing or invalid");
        return ExitCode::from(3);
    };
    if page.len() > MAX_INPUT_BYTES {
        eprintln!("manualhive sanitize: input too large");
        return ExitCode::from(3);
    }
    let clean = super::sanitize(&String::from_utf8_lossy(page), &source, &saved_at);
    drop(input);
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    if write_frame(&mut out, &clean).is_err() {
        return ExitCode::from(4);
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        for title in [None, Some("A\nB".to_owned()), Some(String::new())] {
            let s = Sanitized {
                html: "<p>x\n</p>".into(),
                title: title.clone(),
                text: "x\u{0}é".into(),
                notice: None,
            };
            let mut out = Vec::new();
            write_frame(&mut out, &s).unwrap();
            assert_eq!(parse_frame(&out), Some(s));
            assert_eq!(parse_frame(&out[..out.len() - 1]), None);
            out.push(b'x');
            assert_eq!(parse_frame(&out), None);
        }
        assert_eq!(parse_frame(b"running 0 tests\n"), None);
    }

    #[test]
    fn input_header_round_trips() {
        let src = url::Url::parse("https://example.com/a b?x=1#f").unwrap();
        let mut input = input_header(&src, "2026-12-10\nX").into_bytes();
        input.extend_from_slice(b"<p>page\nwith lines</p>");
        let (u, d, page) = parse_input(&input).unwrap();
        assert_eq!(u, src);
        assert_eq!(d, "2026-12-10 X");
        assert_eq!(page, b"<p>page\nwith lines</p>");
        // Empty page.
        let input = input_header(&src, "d").into_bytes();
        assert_eq!(parse_input(&input).unwrap().2, b"");
        // Missing or broken headers.
        assert!(parse_input(b"").is_none());
        assert!(parse_input(b"<html>\n<p>x</p>\n\n").is_none());
        assert!(parse_input(b"MHSANIN1\nnot a url\nd\n").is_none());
        assert!(parse_input(b"MHSANIN1\nhttps://e.com/\n").is_none());
        let mut long = b"MHSANIN1\nhttps://e.com/".to_vec();
        long.extend(std::iter::repeat_n(b'a', MAX_HEADER_BYTES));
        long.extend_from_slice(b"\nd\n");
        assert!(parse_input(&long).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_kill_is_not_reported_as_cpu() {
        use std::os::unix::process::ExitStatusExt;
        let killed = ExitStatus::from_raw(9);
        assert_eq!(classify(killed, ""), Failure::Limit);
        let xcpu = ExitStatus::from_raw(rustix::process::Signal::XCPU.as_raw());
        assert_eq!(classify(xcpu, ""), Failure::Cpu);
        assert_ne!(Failure::Limit.reason(), Failure::Cpu.reason());
    }
}
