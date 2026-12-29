//! Extra TLS trust roots, for tests only.
//!
//! The IMAP and SMTP clients trust the system's root certificates. The
//! end-to-end TLS tests run fake mail servers with a self-signed
//! certificate generated in the test; with the `test-hooks` feature (on
//! only for this crate's own tests) they register it here. Without the
//! feature the list is always empty and nothing can be added.

#[cfg(feature = "test-hooks")]
static EXTRA: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());

/// DER certificates to trust besides the system's roots.
pub(crate) fn extra() -> Vec<Vec<u8>> {
    #[cfg(feature = "test-hooks")]
    {
        EXTRA.lock().map(|v| v.clone()).unwrap_or_default()
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        Vec::new()
    }
}

/// Trusts `der` (a DER certificate) for every later TLS connection of the
/// mail clients in this process. Tests only.
#[cfg(feature = "test-hooks")]
pub fn trust_root_for_tests(der: Vec<u8>) {
    if let Ok(mut v) = EXTRA.lock()
        && !v.contains(&der)
    {
        v.push(der);
    }
}
