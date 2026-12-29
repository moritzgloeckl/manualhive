//! A small robots.txt reader (RFC 9309) for the link-rot watch.
//!
//! Groups start with one or more `user-agent` lines; their `allow` and
//! `disallow` rules apply to the crawler whose product token matches
//! (case-insensitively), else to the `*` groups. Several groups for the
//! same agent are merged. The longest matching rule wins, `allow` on a
//! tie; `*` matches any run of characters and a trailing `$` anchors the
//! end. `/robots.txt` itself is always allowed. Other lines (`sitemap`,
//! `crawl-delay`, comments, garbage) are ignored.

/// The parsed rules of one robots.txt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Robots {
    groups: Vec<Group>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Group {
    /// Lower-case product tokens (`*` included).
    agents: Vec<String>,
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    allow: bool,
    pattern: String,
}

/// Longest rule kept (longer ones are dropped).
pub const MAX_RULE_BYTES: usize = 2048;

/// Most rules kept from one robots.txt (later ones are dropped). With
/// [`MAX_PATH_BYTES`] this bounds the cost of one [`Robots::allowed`] call
/// (each rule is matched in time linear in rule and path length).
pub const MAX_RULES: usize = 5000;

/// Longest path [`Robots::allowed`] evaluates; a longer one is treated as
/// disallowed (no real manual address is that long, and matching it
/// against every rule would cost too much).
pub const MAX_PATH_BYTES: usize = 8 * 1024;

/// Bytes of a robots.txt that are parsed (RFC 9309 asks for at least
/// 500 KiB).
pub const MAX_BYTES: usize = 512 * 1024;

impl Robots {
    /// Parses robots.txt text (invalid lines are skipped).
    pub fn parse(text: &str) -> Robots {
        let text = if text.len() > MAX_BYTES {
            let mut end = MAX_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            &text[..end]
        } else {
            text
        };
        let mut groups: Vec<Group> = Vec::new();
        let mut rules = 0usize;
        // Whether the current group still collects user-agent lines.
        let mut in_agents = false;
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "user-agent" => {
                    let token = value
                        .split(|c: char| c == '/' || c.is_whitespace())
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if !in_agents {
                        groups.push(Group::default());
                        in_agents = true;
                    }
                    if !token.is_empty()
                        && let Some(g) = groups.last_mut()
                    {
                        g.agents.push(token);
                    }
                }
                "allow" | "disallow" => {
                    in_agents = false;
                    let Some(g) = groups.last_mut() else {
                        continue; // rules before any user-agent
                    };
                    if value.is_empty() {
                        continue; // "Disallow:" allows everything
                    }
                    if value.len() > MAX_RULE_BYTES {
                        continue; // no real path is that long: dropped
                    }
                    if rules >= MAX_RULES {
                        continue;
                    }
                    rules += 1;
                    g.rules.push(Rule {
                        allow: key == "allow",
                        pattern: value.to_owned(),
                    });
                }
                _ => {}
            }
        }
        Robots { groups }
    }

    /// Whether the crawler with product token `agent` may fetch `path`
    /// (path and query of the URL, starting with `/`). Paths longer than
    /// [`MAX_PATH_BYTES`] are never allowed.
    pub fn allowed(&self, agent: &str, path: &str) -> bool {
        if path == "/robots.txt" {
            return true;
        }
        if path.len() > MAX_PATH_BYTES {
            return false;
        }
        let agent = agent.to_ascii_lowercase();
        let mine: Vec<&Group> = self
            .groups
            .iter()
            .filter(|g| g.agents.contains(&agent))
            .collect();
        let groups = if mine.is_empty() {
            self.groups
                .iter()
                .filter(|g| g.agents.iter().any(|a| a == "*"))
                .collect()
        } else {
            mine
        };
        let mut best: Option<(usize, bool)> = None;
        for rule in groups.iter().flat_map(|g| &g.rules) {
            if matches(&rule.pattern, path) {
                let len = rule.pattern.len();
                best = match best {
                    Some((l, a)) if l > len || (l == len && a) => Some((l, a)),
                    _ => Some((len, rule.allow)),
                };
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }
}

/// Whether `pattern` (with `*` and a trailing `$`) matches the start of
/// `path`. Linear: the literal pieces between `*`s are found left to right
/// (leftmost match is always right for `*`-only globs), so a hostile rule
/// costs no more than reading it.
fn matches(pattern: &str, path: &str) -> bool {
    let (pattern, anchored) = match pattern.strip_suffix('$') {
        Some(p) => (p, true),
        None => (pattern, false),
    };
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.filter(|p| !p.is_empty()).collect();
    let starred = pattern.contains('*');
    if !starred {
        return if anchored {
            path == first
        } else {
            path.starts_with(first)
        };
    }
    if !path.starts_with(first) {
        return false;
    }
    let mut pos = first.len();
    let ends_with_star = pattern.ends_with('*');
    // With `$` and no trailing `*`, the last piece must end the path.
    let (middle, last) = match rest.split_last() {
        Some((last, middle)) if anchored && !ends_with_star => (middle, Some(*last)),
        _ => (&rest[..], None),
    };
    for piece in middle {
        match path[pos..].find(piece) {
            Some(i) => pos += i + piece.len(),
            None => return false,
        }
    }
    match last {
        Some(last) => path.len() - pos >= last.len() && path.ends_with(last),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = "ManualHive-linkcheck";

    #[test]
    fn groups_and_precedence() {
        let r = Robots::parse(
            "# comment\n\
             User-agent: *\n\
             Disallow: /private\n\
             Allow: /private/manuals/\n\
             \n\
             User-agent: Googlebot\n\
             Disallow: /\n\
             Sitemap: https://example.com/sitemap.xml\n",
        );
        assert!(r.allowed(AGENT, "/manuals/a.pdf"));
        assert!(!r.allowed(AGENT, "/private/x.pdf"));
        assert!(r.allowed(AGENT, "/private/manuals/x.pdf"));
        assert!(!r.allowed("googlebot", "/manuals/a.pdf"));
        assert!(r.allowed(AGENT, "/robots.txt"));

        // Our own group replaces `*`; several of ours are merged.
        let r = Robots::parse(
            "User-agent: *\nDisallow: /\n\n\
             User-agent: manualhive-linkcheck\nUser-agent: other\nDisallow: /downloads/\n\n\
             User-agent: ManualHive-linkcheck/2.0\nDisallow: /tmp\n",
        );
        assert!(r.allowed(AGENT, "/manuals/a.pdf"));
        assert!(!r.allowed(AGENT, "/downloads/a.pdf"));
        assert!(!r.allowed(AGENT, "/tmp/a.pdf"));
        assert!(!r.allowed("SomeBot", "/manuals/a.pdf"));

        // Empty Disallow, no matching group, an empty file: allowed.
        assert!(Robots::parse("User-agent: *\nDisallow:\n").allowed(AGENT, "/a"));
        assert!(Robots::parse("User-agent: x\nDisallow: /\n").allowed(AGENT, "/a"));
        assert!(Robots::parse("").allowed(AGENT, "/a"));
        assert!(Robots::parse("Disallow: /\n").allowed(AGENT, "/a"));
    }

    #[test]
    fn wildcards_and_ties() {
        let r = Robots::parse(
            "User-agent: *\nDisallow: /*.pdf$\nAllow: /keep/*.pdf$\nDisallow: /a\nAllow: /a\n",
        );
        assert!(!r.allowed(AGENT, "/files/x.pdf"));
        assert!(r.allowed(AGENT, "/files/x.pdf?download=1"));
        assert!(r.allowed(AGENT, "/keep/x.pdf"));
        // Same length: allow wins.
        assert!(r.allowed(AGENT, "/abc"));
        assert!(matches("/*/b*c$", "/x/bzzc"));
        assert!(!matches("/*/b*c$", "/x/bzzcd"));
        assert!(matches("*", "/"));
        assert!(!matches("/b", "/a"));
        assert!(matches("/a**b", "/axxb/c"));
        assert!(matches("/a*$", "/a/anything"));
        assert!(matches("/a*b$", "/abab"));
        assert!(!matches("/a*b$", "/abac"));
        assert!(matches("/*.pdf$", "/x.pdf.pdf"));
        assert!(matches("/$", "/"));
        assert!(!matches("/$", "/a"));
    }

    /// A hostile robots.txt (huge rules, thousands of stars) is read and
    /// matched quickly.
    #[test]
    fn hostile_rules_are_cheap() {
        let started = std::time::Instant::now();
        let huge = format!("User-agent: *\nDisallow: /{}\n", "*".repeat(500 * 1024));
        let r = Robots::parse(&huge);
        assert!(r.allowed(AGENT, "/a"), "an over-long rule is dropped");
        let mut text = String::from("User-agent: *\n");
        for _ in 0..250 {
            text.push_str(&format!("Disallow: /{}z$\n", "a*".repeat(1000)));
        }
        let r = Robots::parse(&text);
        let path = format!("/{}", "a".repeat(2000));
        for _ in 0..10 {
            assert!(r.allowed(AGENT, &path));
        }
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }

    /// The rule count and the path length are capped, so one
    /// `allowed` call stays cheap even for a robots.txt full of short
    /// rules and a huge address.
    #[test]
    fn rule_count_and_path_length_are_capped() {
        let mut text = String::from("User-agent: *\n");
        for i in 0..40_000 {
            text.push_str(&format!("Disallow: /x{i}*y\n"));
        }
        let r = Robots::parse(&text);
        let kept: usize = r.groups.iter().map(|g| g.rules.len()).sum();
        assert_eq!(kept, MAX_RULES);
        let started = std::time::Instant::now();
        let long = format!("/{}", "x".repeat(300 * 1024));
        assert!(!r.allowed(AGENT, &long), "over-long paths are refused");
        let edge = format!("/{}", "a".repeat(MAX_PATH_BYTES - 1));
        for _ in 0..5 {
            assert!(r.allowed(AGENT, &edge));
        }
        assert!(
            started.elapsed() < std::time::Duration::from_millis(1500),
            "{:?}",
            started.elapsed()
        );
        assert!(!Robots::default().allowed(AGENT, &long));
        assert!(Robots::default().allowed(AGENT, "/robots.txt"));
    }
}
