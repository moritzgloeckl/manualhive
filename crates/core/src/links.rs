//! Web manuals and videos kept as link documents: URL checks, the
//! video provider, timestamps ("Descaling — 03:12") and deep links that
//! start a video at a timestamp.

use url::Url;

/// Longest accepted link URL (bytes).
pub const MAX_URL_LEN: usize = 2048;
/// Longest timestamp label (characters).
pub const MAX_LABEL_CHARS: usize = 200;
/// Most timestamps per link.
pub const MAX_TIMESTAMPS: usize = 100;
/// Longest accepted timestamp (99:59:59).
pub const MAX_SECONDS: u32 = 99 * 3600 + 59 * 60 + 59;

/// Where a link points to: decides how a timestamp becomes a deep link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Youtube,
    Vimeo,
    /// Any other page (a web manual, a video file, another video site).
    Web,
}

impl Provider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Provider::Youtube => "youtube",
            Provider::Vimeo => "vimeo",
            Provider::Web => "web",
        }
    }

    /// Whether the link is a video (YouTube, Vimeo or a video file).
    pub fn is_video(self, url: &Url) -> bool {
        match self {
            Provider::Youtube | Provider::Vimeo => true,
            Provider::Web => {
                let path = url.path().to_ascii_lowercase();
                [".mp4", ".webm", ".m4v", ".mov", ".ogv"]
                    .iter()
                    .any(|ext| path.ends_with(ext))
            }
        }
    }
}

fn host_is(host: &str, domain: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.'))
}

/// The provider of a (parsed) link.
pub fn provider(url: &Url) -> Provider {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if ["youtube.com", "youtu.be", "youtube-nocookie.com"]
        .iter()
        .any(|d| host_is(&host, d))
    {
        Provider::Youtube
    } else if host_is(&host, "vimeo.com") {
        Provider::Vimeo
    } else {
        Provider::Web
    }
}

/// Parses and checks a link URL: `http`/`https` only, a host, no user name
/// or password, at most [`MAX_URL_LEN`] bytes. Saving a link makes no
/// network request, so private addresses are not checked here (the snapshot
/// fetch checks them).
pub fn parse_link_url(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("the link is empty".into());
    }
    if raw.len() > MAX_URL_LEN {
        return Err(format!("the link is longer than {MAX_URL_LEN} characters"));
    }
    let url = Url::parse(raw).map_err(|e| format!("not a valid link: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https links can be saved".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("the link has no host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("links with a user name or password cannot be saved".into());
    }
    Ok(url)
}

/// Parses a timestamp: `"3:12"`, `"03:12"`, `"1:02:03"`, or plain seconds
/// (`"192"`). Minutes and seconds after the first field must be below 60.
pub fn parse_timestamp(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.is_empty() || s.len() > 12 {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3
        || parts
            .iter()
            .any(|p| p.is_empty() || p.len() > 6 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let nums: Vec<u32> = parts
        .iter()
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let total = match nums.as_slice() {
        [s] => *s,
        [m, s] if *s < 60 => m.checked_mul(60)?.checked_add(*s)?,
        [h, m, s] if *m < 60 && *s < 60 => {
            h.checked_mul(3600)?.checked_add(m * 60)?.checked_add(*s)?
        }
        _ => return None,
    };
    (total <= MAX_SECONDS).then_some(total)
}

/// `192` → `"3:12"`, `3723` → `"1:02:03"`.
pub fn format_timestamp(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn strip_word(w: &str) -> &str {
    w.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ','))
}

/// Splits a line like `"Descaling — 03:12"`, `"03:12 Descaling"` or
/// `"Descaling 3:12"` into label and seconds. The timestamp is the first or
/// last word; dashes, colons and bullets around the label are trimmed.
pub fn parse_timestamp_line(line: &str) -> Option<(String, u32)> {
    let line = line.trim();
    let words: Vec<&str> = line.split_whitespace().collect();
    let (first, last) = (words.first()?, words.last()?);
    let trim = |s: &str| -> String {
        s.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | '•' | '·' | '|' | '*')
        })
        .to_owned()
    };
    if let Some(secs) = parse_timestamp(strip_word(last)) {
        let label = trim(&line[..line.len() - last.len()]);
        return Some((label, secs));
    }
    if let Some(secs) = parse_timestamp(strip_word(first)) {
        let label = trim(&line[first.len()..]);
        return Some((label, secs));
    }
    None
}

/// A link that starts the video at `seconds`: YouTube `?t=192`, Vimeo
/// `#t=192s`, anything else the media fragment `#t=192` (W3C Media
/// Fragments; video files play from there).
pub fn deep_link(url: &Url, seconds: u32) -> String {
    let mut u = url.clone();
    match provider(url) {
        Provider::Youtube => {
            let pairs: Vec<(String, String)> = u
                .query_pairs()
                .filter(|(k, _)| k != "t" && k != "start")
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            {
                let mut q = u.query_pairs_mut();
                q.clear();
                for (k, v) in &pairs {
                    q.append_pair(k, v);
                }
                q.append_pair("t", &seconds.to_string());
            }
            u.set_fragment(None);
        }
        Provider::Vimeo => u.set_fragment(Some(&format!("t={seconds}s"))),
        Provider::Web => u.set_fragment(Some(&format!("t={seconds}"))),
    }
    u.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("3:12"), Some(192));
        assert_eq!(parse_timestamp("03:12"), Some(192));
        assert_eq!(parse_timestamp("1:02:03"), Some(3723));
        assert_eq!(parse_timestamp("0:00"), Some(0));
        assert_eq!(parse_timestamp("192"), Some(192));
        assert_eq!(parse_timestamp(" 12:05 "), Some(725));
        for bad in [
            "",
            "3:60",
            "1:60:00",
            "a:12",
            "1:2:3:4",
            ":12",
            "3:",
            "-1",
            "3.12",
            "100:00:00",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
        assert_eq!(format_timestamp(192), "3:12");
        assert_eq!(format_timestamp(3723), "1:02:03");
        assert_eq!(format_timestamp(5), "0:05");
    }

    #[test]
    fn timestamp_lines() {
        assert_eq!(
            parse_timestamp_line("Descaling — 03:12"),
            Some(("Descaling".into(), 192))
        );
        assert_eq!(
            parse_timestamp_line("03:12 - Descaling the boiler"),
            Some(("Descaling the boiler".into(), 192))
        );
        assert_eq!(
            parse_timestamp_line("Filter (1:02:03)"),
            Some(("Filter".into(), 3723))
        );
        assert_eq!(parse_timestamp_line("4:05"), Some((String::new(), 245)));
        assert_eq!(parse_timestamp_line("no time here"), None);
        assert_eq!(parse_timestamp_line(""), None);
    }

    #[test]
    fn providers_and_deep_links() {
        let yt = url("https://www.youtube.com/watch?v=abc123&t=5");
        assert_eq!(provider(&yt), Provider::Youtube);
        assert_eq!(
            deep_link(&yt, 192),
            "https://www.youtube.com/watch?v=abc123&t=192"
        );
        assert_eq!(
            deep_link(&url("https://youtu.be/abc123"), 192),
            "https://youtu.be/abc123?t=192"
        );
        assert_eq!(
            provider(&url("https://m.youtube.com/watch?v=x")),
            Provider::Youtube
        );
        let vimeo = url("https://vimeo.com/123456");
        assert_eq!(provider(&vimeo), Provider::Vimeo);
        assert_eq!(deep_link(&vimeo, 192), "https://vimeo.com/123456#t=192s");
        let web = url("https://example.com/manual.html#section");
        assert_eq!(provider(&web), Provider::Web);
        assert_eq!(
            deep_link(&web, 192),
            "https://example.com/manual.html#t=192"
        );
        assert_eq!(provider(&url("https://notyoutube.com/x")), Provider::Web);
        assert!(Provider::Web.is_video(&url("https://example.com/clip.MP4")));
        assert!(!Provider::Web.is_video(&web));
    }

    #[test]
    fn link_urls() {
        assert!(parse_link_url("https://example.com/a").is_ok());
        assert!(parse_link_url(" http://example.com ").is_ok());
        for bad in [
            "",
            "ftp://example.com/x",
            "javascript:alert(1)",
            "https://user:pw@example.com/",
            "not a url",
        ] {
            assert!(parse_link_url(bad).is_err(), "{bad}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        assert!(parse_link_url(&long).is_err());
    }
}
