//! Log set-up: the `RUST_LOG` filter ([`crate::http::log_filter`]) plus a
//! fixed cap that `RUST_LOG` cannot lift.
//!
//! Third-party crates log at `debug`/`trace` what they put on the wire:
//! tungstenite logs every WebSocket frame (the Home Assistant `auth`
//! message with its access token), hyper and h2 log headers, rustls logs
//! handshake details, the IMAP and SMTP clients log commands (`LOGIN`).
//! Those records reach `tracing` through the `log` bridge, so a household
//! that sets `RUST_LOG=trace` (or the add-on option `log_level: trace`)
//! would write secrets into its logs. [`cap`] keeps every target but Manual
//! Hive's own (`manualhive*`) at `info` at most, and the crates known to
//! log wire data at `warn`, whatever `RUST_LOG` says.

use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::{SubscriberInitExt, TryInitError};
use tracing_subscriber::{EnvFilter, Layer};

/// Log targets (crate names as `log`/`tracing` targets) that log wire data
/// (frames, headers, protocol commands) below `warn`. Matched as prefixes:
/// `hyper` covers `hyper_util` and `hyper_rustls`, `rustls` covers
/// `rustls_native_certs`.
pub const WIRE_CRATES: &[&str] = &[
    "tungstenite",
    "tokio_tungstenite",
    "hyper",
    "h2",
    "h3",
    "reqwest",
    "rustls",
    "tokio_rustls",
    "quinn",
    "lettre",
    "async_imap",
    "imap_proto",
    "mail_parser",
    "webauthn_rs",
    "webauthn_attestation_ca",
    "crypto_glue",
    "tower",
    "tower_http",
    "axum",
];

/// The only targets allowed below `info`.
pub const OWN_PREFIX: &str = "manualhive";

/// The cap applied on top of `RUST_LOG`: Manual Hive's own targets
/// unrestricted, [`WIRE_CRATES`] at `warn`, everything else at `info`.
pub fn cap() -> Targets {
    let mut t = Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target(OWN_PREFIX, LevelFilter::TRACE);
    for c in WIRE_CRATES {
        t = t.with_target(*c, LevelFilter::WARN);
    }
    t
}

/// How log lines are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

/// Installs the global subscriber (and the `log` bridge) writing to
/// `writer`: the `RUST_LOG` filter (`rust_log`; an invalid one falls back
/// to `info`, returned as a warning) and [`cap`]. The production path
/// (`main`) and the log-secrets test both go through here.
pub fn init<W>(
    rust_log: Option<&str>,
    format: Format,
    writer: W,
) -> Result<Option<String>, TryInitError>
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    let directives = crate::http::log_filter(rust_log);
    let (filter, warning) = match EnvFilter::try_new(&directives) {
        Ok(f) => (f, None),
        Err(e) => (
            EnvFilter::new(crate::http::log_filter(None)),
            Some(format!("RUST_LOG is not a valid filter ({e}); using info")),
        ),
    };
    let registry = tracing_subscriber::registry();
    match format {
        Format::Text => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(writer)
                    .with_filter(filter)
                    .with_filter(cap()),
            )
            .try_init()?,
        Format::Json => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_current_span(true)
                    .with_span_list(false)
                    .with_writer(writer)
                    .with_filter(filter)
                    .with_filter(cap()),
            )
            .try_init()?,
    }
    Ok(warning)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Level;

    #[test]
    fn cap_keeps_wire_crates_quiet() {
        let c = cap();
        let on = |target: &str, level: Level| c.would_enable(target, &level);
        assert!(on("manualhive_server::integrations", Level::TRACE));
        assert!(on("manualhive", Level::TRACE));
        for t in [
            "tungstenite::protocol",
            "tokio_tungstenite",
            "hyper_util::client",
            "rustls::client",
            "async_imap",
            "reqwest::connect",
        ] {
            assert!(!on(t, Level::DEBUG), "{t}");
            assert!(!on(t, Level::INFO), "{t}");
            assert!(on(t, Level::WARN), "{t}");
        }
        assert!(on("tantivy", Level::INFO));
        assert!(!on("tantivy", Level::DEBUG));
    }
}
