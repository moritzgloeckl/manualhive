//! Import sources: the watch folder and e-mail import over IMAP.
//!
//! Each source is one lightweight Tokio task that wakes up on its interval
//! (or when its settings change or an admin asks for a poll), does its
//! work and sleeps again. The watch folder is polled (no inotify: polling
//! works on NAS and SMB mounts); e-mail is fetched over IMAP with TLS.
//! Both store files through the normal upload path
//! ([`crate::api::documents::store_document_from`]): content dedupe,
//! processing queue and the "document imported" notification all apply.

pub mod email;
pub(crate) mod safe_fs;
pub mod watch;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::AppState;
use crate::fetch::{self, AddrCheck};

/// The import sources' runtime state. Cheap to clone.
#[derive(Clone)]
pub struct Sources {
    inner: Arc<Inner>,
}

struct Inner {
    started: AtomicBool,
    wake_watch: tokio::sync::Notify,
    wake_email: tokio::sync::Notify,
    /// One watch-folder poll at a time; holds what earlier polls saw.
    watch: tokio::sync::Mutex<watch::Tracker>,
    /// One e-mail poll at a time.
    email: tokio::sync::Mutex<()>,
    /// Plain (unencrypted) IMAP: only the test suite turns this on.
    plain_imap: AtomicBool,
    check: AddrCheck,
    timeout: std::sync::Mutex<Duration>,
}

impl std::fmt::Debug for Sources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sources").finish_non_exhaustive()
    }
}

impl Default for Sources {
    fn default() -> Self {
        Self::new()
    }
}

impl Sources {
    pub fn new() -> Self {
        Sources {
            inner: Arc::new(Inner {
                started: AtomicBool::new(false),
                wake_watch: tokio::sync::Notify::new(),
                wake_email: tokio::sync::Notify::new(),
                watch: tokio::sync::Mutex::new(watch::Tracker::default()),
                email: tokio::sync::Mutex::new(()),
                plain_imap: AtomicBool::new(false),
                check: fetch::check_ip,
                timeout: std::sync::Mutex::new(email::IMAP_TIMEOUT),
            }),
        }
    }

    /// Starts both pollers (once). Needs a Tokio runtime.
    pub fn start(&self, state: AppState) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let s = state.clone();
        tokio::spawn(async move {
            loop {
                let wait = match watch::poll(&s).await {
                    Ok(r) => r.next_poll,
                    Err(e) => {
                        tracing::warn!("watch folder poll failed: {}", e.message);
                        watch::DEFAULT_INTERVAL
                    }
                };
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = s.sources.inner.wake_watch.notified() => {}
                }
            }
        });
        tokio::spawn(async move {
            loop {
                let wait = match email::poll(&state).await {
                    Ok(r) => r.next_poll,
                    Err(e) => {
                        tracing::warn!("e-mail import poll failed: {}", e.message);
                        email::DEFAULT_INTERVAL
                    }
                };
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = state.sources.inner.wake_email.notified() => {}
                }
            }
        });
    }

    /// Polls the watch folder soon.
    pub fn wake_watch(&self) {
        self.inner.wake_watch.notify_one();
    }

    /// Polls the mailbox soon.
    pub fn wake_email(&self) {
        self.inner.wake_email.notify_one();
    }

    /// Allows IMAP without TLS (`"tls": "none"`). Test suites only: the
    /// fake IMAP servers in the tests speak plain text on localhost. Never
    /// reachable from the API or the environment.
    pub fn allow_plain_imap_for_tests(&self) {
        self.inner.plain_imap.store(true, Ordering::SeqCst);
    }

    pub(crate) fn plain_imap_allowed(&self) -> bool {
        self.inner.plain_imap.load(Ordering::SeqCst)
    }

    /// Network timeout of IMAP steps (tests use a short one).
    pub fn set_imap_timeout(&self, timeout: Duration) {
        *self.inner.timeout.lock().expect("timeout lock") = timeout;
    }

    pub(crate) fn imap_timeout(&self) -> Duration {
        *self.inner.timeout.lock().expect("timeout lock")
    }
}
