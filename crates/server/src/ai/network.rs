//! Whether a provider address is outside the home network ("leaves your
//! home network" in the UI). Decided from the address alone, without a DNS
//! lookup: an IP literal by its range; a host name is local when it is
//! `localhost`, has a single label (a container or NAS name such as
//! `ollama`) or ends in a home-network suffix. Anthropic's API is always
//! a cloud service unless pointed at a local address (a proxy).

use std::net::IpAddr;

use reqwest::Url;

use crate::fetch::is_home_ip;

/// Suffixes of names that only resolve at home.
const LOCAL_SUFFIXES: &[&str] = &[
    ".localhost",
    ".local",
    ".lan",
    ".home",
    ".home.arpa",
    ".internal",
    ".localdomain",
    ".fritz.box",
];

/// Whether requests to `url` leave the home network.
pub fn leaves_home(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => is_public(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => is_public(IpAddr::V6(ip)),
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            !(d == "localhost" || !d.contains('.') || LOCAL_SUFFIXES.iter().any(|s| d.ends_with(s)))
        }
        None => true,
    }
}

/// A raw address ("" or invalid: treated as leaving).
pub fn leaves_home_str(raw: &str) -> bool {
    Url::parse(raw).map_or(true, |u| leaves_home(&u))
}

/// Whether an API key sent to `raw` would travel unencrypted (plain
/// `http://`) to a host outside the home network.
pub fn key_unencrypted(raw: &str, has_key: bool) -> bool {
    // The parsed scheme: `HTTP:/host` and other spellings the
    // URL parser accepts count as plain http too; an address that does
    // not parse is refused when the client is built anyway.
    let plain = Url::parse(raw.trim()).map_or(true, |u| u.scheme() == "http");
    has_key && plain && leaves_home_str(raw.trim())
}

/// Public: anything that is not a home-network address
/// ([`is_home_ip`], the same predicate as the connect-time check).
fn is_public(ip: IpAddr) -> bool {
    !is_home_ip(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_or_cloud() {
        for local in [
            "http://localhost:11434",
            "http://127.0.0.1:8080",
            "http://192.168.1.20:11434",
            "http://10.0.0.5",
            "http://[fd00::5]:1234",
            "http://ollama:11434",
            "http://nas.local:1234",
            "http://gpu.lan",
            "http://box.home.arpa",
        ] {
            assert!(!leaves_home_str(local), "{local}");
        }
        for cloud in [
            "https://api.anthropic.com",
            "https://api.openai.com/v1",
            "https://8.8.8.8",
            "https://llm.example.org",
            "not a url",
        ] {
            assert!(leaves_home_str(cloud), "{cloud}");
        }
    }

    #[test]
    fn keys_over_plain_http_by_the_parsed_scheme() {
        assert!(key_unencrypted("http://llm.example.org", true));
        assert!(key_unencrypted(" HTTP://llm.example.org", true));
        assert!(key_unencrypted("http:/llm.example.org", true));
        assert!(!key_unencrypted("https://llm.example.org", true));
        assert!(!key_unencrypted("http://llm.example.org", false));
        assert!(!key_unencrypted("http://192.168.1.5:8080", true));
    }

    /// IPv6 forms of public IPv4 addresses and carrier-grade NAT leave the
    /// home network, so a key over plain http:// to them is refused at
    /// save time.
    #[test]
    fn embedded_ipv4_forms_and_cgnat_leave_home() {
        for public in [
            "http://[::ffff:8.8.8.8]",
            "http://[64:ff9b::808:808]",
            "http://[64:ff9b:1::808:808]",
            "http://[2002:808:808::1]",
            "http://[::8.8.8.8]",
            "http://[2001:0:4136:e378:8000:63bf:f7f7:f7f7]",
            "http://100.64.1.1:11434",
        ] {
            assert!(leaves_home_str(public), "{public}");
            assert!(key_unencrypted(public, true), "{public}");
        }
        for home in [
            "http://[::ffff:192.168.1.5]",
            "http://192.168.1.5",
            "http://10.0.0.2",
            "http://[fd00::1]",
            "http://[fe80::1]",
            "http://[::1]",
            "http://127.0.0.1",
        ] {
            assert!(!leaves_home_str(home), "{home}");
            assert!(!key_unencrypted(home, true), "{home}");
        }
    }
}
