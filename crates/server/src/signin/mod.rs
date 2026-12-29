//! Sign-in beyond passwords: OIDC ([`oidc`]), passkeys
//! ([`passkey`]) and trusted-header authentication ([`header`]), plus the
//! admin settings that control them and the password-login policy.
//!
//! Settings live under [`SETTINGS_KEY`] (JSON); the OIDC client secret is
//! stored apart under [`CLIENT_SECRET_KEY`] and is write-only: it is never
//! returned by the API, never logged and scrubbed from error messages
//! ([`scrub`]).
//!
//! Lockout rule: password sign-in can be switched off for non-admins only,
//! and a configuration is refused when no enabled admin would have a way in
//! ([`check_admin_access`]).

pub mod ha_ingress;
pub mod header;
pub mod jwt;
pub mod oidc;
pub mod passkey;
pub mod recovery;

use manualhive_core::domain::Role;
use manualhive_db::rusqlite::Connection;
use manualhive_db::{identities, outbound, passkeys, settings, users};
use serde::{Deserialize, Serialize};

use crate::api::ApiError;

/// Anonymous sign-in starts (OIDC redirects, passkey challenges) one
/// client address may make per [`START_WINDOW`].
pub const STARTS_PER_WINDOW: u32 = 30;
/// See [`STARTS_PER_WINDOW`].
pub const START_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
/// Most client addresses tracked at once; beyond that new addresses are
/// refused until windows expire (the pending sign-in stores stay usable
/// for the addresses already seen).
const MAX_TRACKED: usize = 10_000;

/// A fixed-window counter per client address that keeps anonymous floods
/// from evicting other people's pending sign-ins (the stores hold at most
/// [`oidc::MAX_PENDING`] / [`passkey::MAX_CEREMONIES`] entries).
#[derive(Debug, Clone, Default)]
pub struct StartLimiter {
    windows: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, u32)>>,
    >,
}

impl StartLimiter {
    /// Counts a start from `client`; `Err(retry_after)` when over the limit.
    pub fn allow(&self, client: &str) -> Result<(), std::time::Duration> {
        let key = limiter_key(client);
        let client = key.as_str();
        let now = std::time::Instant::now();
        let mut map = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_TRACKED {
            map.retain(|_, (start, _)| now.duration_since(*start) < START_WINDOW);
        }
        if map.len() >= MAX_TRACKED && !map.contains_key(client) {
            return Err(START_WINDOW);
        }
        let entry = map.entry(client.to_owned()).or_insert((now, 0));
        if now.duration_since(entry.0) >= START_WINDOW {
            *entry = (now, 0);
        }
        if entry.1 >= STARTS_PER_WINDOW {
            return Err(START_WINDOW.saturating_sub(now.duration_since(entry.0)));
        }
        entry.1 += 1;
        Ok(())
    }
}

/// The counter key of a client address: IPv6 addresses share one counter
/// per /64 (one host usually holds a whole /64, so per-address counters
/// would be trivial to dodge); IPv4 and anything unparsable stay as given.
pub(crate) fn limiter_key(client: &str) -> String {
    match client.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                let prefix = std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0);
                format!("{prefix}/64")
            }
        },
        _ => client.to_owned(),
    }
}

/// Settings key of [`SignInSettings`].
pub const SETTINGS_KEY: &str = "sign_in";
/// Settings key of the OIDC client secret (write-only).
pub const CLIENT_SECRET_KEY: &str = "sign_in_oidc_client_secret";
/// Most group → role mappings.
pub const MAX_GROUP_ROLES: usize = 50;
/// Most extra scopes.
pub const MAX_SCOPES: usize = 20;

/// Who may sign in with a password.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PasswordSettings {
    /// `false`: only admins may sign in with a password (admins always can,
    /// so nobody locks the household out).
    pub non_admins: bool,
}

impl Default for PasswordSettings {
    fn default() -> Self {
        PasswordSettings { non_admins: true }
    }
}

/// A group name from the provider and the role it grants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GroupRole {
    pub group: String,
    pub role: Role,
}

/// The OIDC provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct OidcSettings {
    pub enabled: bool,
    /// Shown on the login page: "Sign in with <name>".
    pub name: String,
    /// The issuer URL exactly as the provider reports it (discovery is
    /// `<issuer>/.well-known/openid-configuration`).
    pub issuer: String,
    pub client_id: String,
    /// Scopes besides `openid` (default `profile`, `email`).
    pub scopes: Vec<String>,
    /// Link a first sign-in to the user with the same e-mail address, but
    /// only when the provider says the address is verified.
    pub link_by_email: bool,
    /// Create an account on the first sign-in of an unknown person.
    pub auto_provision: bool,
    /// The role of auto-provisioned accounts (unless a group maps one).
    pub default_role: Role,
    /// The claim holding group names.
    pub groups_claim: String,
    /// Group → role; the highest matching role wins. Applied when an
    /// account is created and on every sign-in where a group matches.
    pub group_roles: Vec<GroupRole>,
}

impl Default for OidcSettings {
    fn default() -> Self {
        OidcSettings {
            enabled: false,
            name: String::new(),
            issuer: String::new(),
            client_id: String::new(),
            scopes: vec!["profile".into(), "email".into()],
            link_by_email: false,
            auto_provision: false,
            default_role: Role::Reader,
            groups_claim: "groups".into(),
            group_roles: Vec::new(),
        }
    }
}

/// Trusted-header authentication (a forward-auth proxy such as Authelia
/// or authentik sets the signed-in user's name in a header).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct HeaderSettings {
    pub enabled: bool,
    /// The header with the username (lowercase), e.g. `remote-user`.
    pub user_header: String,
    /// Optional header with a display name for created accounts.
    pub name_header: String,
    /// Create an account for an unknown username.
    pub auto_provision: bool,
    pub default_role: Role,
}

impl Default for HeaderSettings {
    fn default() -> Self {
        HeaderSettings {
            enabled: false,
            user_header: "remote-user".into(),
            name_header: "remote-name".into(),
            auto_provision: false,
            default_role: Role::Reader,
        }
    }
}

/// Everything under Manage › Sign-in.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SignInSettings {
    pub password: PasswordSettings,
    pub oidc: OidcSettings,
    pub trusted_header: HeaderSettings,
}

/// The stored settings (defaults when unset).
pub fn load(conn: &Connection) -> Result<SignInSettings, ApiError> {
    Ok(settings::get::<SignInSettings>(conn, SETTINGS_KEY)?.unwrap_or_default())
}

pub fn save(conn: &Connection, s: &SignInSettings) -> Result<(), ApiError> {
    settings::set(conn, SETTINGS_KEY, s)?;
    Ok(())
}

/// The OIDC client secret, if one is stored.
pub fn client_secret(conn: &Connection) -> Result<Option<Secret>, ApiError> {
    Ok(settings::get::<String>(conn, CLIENT_SECRET_KEY)?
        .filter(|s| !s.is_empty())
        .map(Secret))
}

pub fn set_client_secret(conn: &Connection, secret: Option<&str>) -> Result<(), ApiError> {
    match secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => settings::set(conn, CLIENT_SECRET_KEY, s)?,
        None => {
            settings::delete(conn, CLIENT_SECRET_KEY)?;
        }
    }
    Ok(())
}

/// A secret value whose `Debug` output does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Removes `secret` (and its URL-encoded form) from a message.
pub fn scrub(message: &str, secret: Option<&Secret>) -> String {
    let Some(Secret(s)) = secret else {
        return message.to_owned();
    };
    if s.is_empty() {
        return message.to_owned();
    }
    let encoded: String = url::form_urlencoded::byte_serialize(s.as_bytes()).collect();
    message
        .replace(s.as_str(), "[secret]")
        .replace(&encoded, "[secret]")
}

/// The lower of two roles.
pub fn min_role(a: Role, b: Role) -> Role {
    if a.allows(b) { b } else { a }
}

/// The highest role any of `groups` maps to.
pub fn mapped_role(mappings: &[GroupRole], groups: &[String]) -> Option<Role> {
    mappings
        .iter()
        .filter(|m| groups.iter().any(|g| g == &m.group))
        .map(|m| m.role)
        .reduce(|a, b| if a.allows(b) { a } else { b })
}

/// Everything that decides whether a sign-in method works right now, read
/// from the database (inside the transaction that changes it).
#[derive(Debug, Clone)]
pub struct Access {
    pub settings: SignInSettings,
    /// The passkey relying party: the public address's host.
    pub rp_id: Option<String>,
    /// OIDC sign-in can start: on, complete, a public address for the
    /// redirect URI and the outbound switch on.
    pub oidc_usable: bool,
    /// `MANUALHIVE_TRUSTED_PROXIES` is set.
    pub proxies_configured: bool,
}

impl Access {
    pub fn load(conn: &Connection, proxies_configured: bool) -> Result<Access, ApiError> {
        let settings = load(conn)?;
        let public = settings::get::<String>(conn, crate::api::labels::PUBLIC_BASE_URL)?;
        let rp_id = public
            .as_deref()
            .and_then(|p| url::Url::parse(p).ok())
            .and_then(|u| u.host_str().map(str::to_owned));
        let o = &settings.oidc;
        let oidc_usable = o.enabled
            && !o.issuer.trim().is_empty()
            && !o.client_id.trim().is_empty()
            && public.is_some()
            && outbound::feature_enabled(conn, outbound::SIGN_IN)?;
        Ok(Access {
            settings,
            rp_id,
            oidc_usable,
            proxies_configured,
        })
    }

    /// Whether `user` could sign in now: an enabled account with a password
    /// it may use, a passkey for the current relying party, an OIDC account
    /// linked for the configured issuer (OIDC usable), or the trusted
    /// header (on, trusted proxies configured, the username a valid header
    /// value).
    pub fn has_way_in(&self, conn: &Connection, user: &users::User) -> Result<bool, ApiError> {
        if user.disabled {
            return Ok(false);
        }
        let s = &self.settings;
        Ok(
            (password_allowed(s, user.role) && users::has_password(conn, user.id)?)
                || match &self.rp_id {
                    Some(rp) => passkeys::count_for_rp(conn, user.id, rp)? > 0,
                    None => false,
                }
                || (self.oidc_usable
                    && identities::count_for(conn, user.id, s.oidc.issuer.trim())? > 0)
                || (s.trusted_header.enabled
                    && self.proxies_configured
                    && users::validate_username(&user.username).is_ok()),
        )
    }
}

fn locked_out() -> ApiError {
    ApiError::new(
        axum::http::StatusCode::CONFLICT,
        "would_lock_out",
        "After this change no admin could sign in any more. Give an admin a password or a \
         passkey, or link their account to the identity provider first.",
    )
}

/// Whether some enabled admin could sign in now ([`Access::has_way_in`]).
pub fn admin_access(conn: &Connection, proxies_configured: bool) -> Result<bool, ApiError> {
    let access = Access::load(conn, proxies_configured)?;
    for u in users::list(conn)? {
        if u.role == Role::Admin && access.has_way_in(conn, &u)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Refuses (409 `would_lock_out`) a change after which no enabled admin
/// could sign in, when one could before (`before`, from [`admin_access`]
/// taken before the change). Call it inside the transaction of every change
/// that can take a way in away (sign-in settings, passkeys, linked
/// accounts, users' roles, passwords, enabled state and deletion, the
/// public address, the outbound switch), after the change: an error rolls
/// it back.
pub fn check_admin_access(
    conn: &Connection,
    proxies_configured: bool,
    before: bool,
) -> Result<(), ApiError> {
    if before && !admin_access(conn, proxies_configured)? {
        return Err(locked_out());
    }
    Ok(())
}

/// Runs `change`, which may take a way in away from `user_id`, and refuses
/// it (409) when the user could sign in before but not after
/// (`last_sign_in_method`) or when no admin could sign in afterwards
/// (`would_lock_out`). Run inside a transaction: an error rolls back.
pub fn keep_access<T>(
    tx: &Connection,
    proxies_configured: bool,
    user_id: i64,
    change: impl FnOnce(&Connection) -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let before = Access::load(tx, proxies_configured)?.has_way_in(tx, &users::get(tx, user_id)?)?;
    let admins_before = admin_access(tx, proxies_configured)?;
    let out = change(tx)?;
    let after = Access::load(tx, proxies_configured)?.has_way_in(tx, &users::get(tx, user_id)?)?;
    if before && !after {
        return Err(ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "last_sign_in_method",
            "This is your only way to sign in. Add a password, another passkey or a linked \
             sign-in first.",
        ));
    }
    check_admin_access(tx, proxies_configured, admins_before)?;
    Ok(out)
}

/// Whether `user` may sign in with a password under `s`.
pub fn password_allowed(s: &SignInSettings, role: Role) -> bool {
    role == Role::Admin || s.password.non_admins
}

/// A username for a new account from what the provider or proxy said:
/// trimmed and checked; when taken, `-2`, `-3`, … is appended.
pub fn free_username(conn: &Connection, wanted: &str) -> Result<String, ApiError> {
    let base: String = wanted
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(users::MAX_USERNAME_LEN - 4)
        .collect();
    let base = if base.trim().is_empty() {
        "user".to_owned()
    } else {
        base.trim().to_owned()
    };
    for n in 1..1000 {
        let candidate = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        if users::by_username(conn, &candidate)?.is_none() {
            return Ok(users::validate_username(&candidate)?);
        }
    }
    Err(ApiError::conflict("no free username for the new account"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        assert_eq!(min_role(Role::Admin, Role::Reader), Role::Reader);
        assert_eq!(min_role(Role::Reader, Role::Admin), Role::Reader);
        assert_eq!(min_role(Role::Editor, Role::Editor), Role::Editor);
        let m = vec![
            GroupRole {
                group: "family".into(),
                role: Role::Editor,
            },
            GroupRole {
                group: "admins".into(),
                role: Role::Admin,
            },
        ];
        assert_eq!(mapped_role(&m, &["family".into()]), Some(Role::Editor));
        assert_eq!(
            mapped_role(&m, &["family".into(), "admins".into()]),
            Some(Role::Admin)
        );
        assert_eq!(mapped_role(&m, &["guests".into()]), None);
    }

    #[test]
    fn scrubbing() {
        let s = Secret("p@ss w/rd".into());
        assert_eq!(scrub("x p@ss w/rd y", Some(&s)), "x [secret] y");
        assert_eq!(scrub("x p%40ss+w%2Frd y", Some(&s)), "x [secret] y");
        assert_eq!(format!("{s:?}"), "Secret(***)");
    }

    #[test]
    fn start_limiter() {
        let l = StartLimiter::default();
        for _ in 0..STARTS_PER_WINDOW {
            l.allow("10.0.0.1").unwrap();
        }
        assert!(l.allow("10.0.0.1").is_err());
        l.allow("10.0.0.2").unwrap();
    }

    #[test]
    fn start_limiter_keys_ipv6_by_64() {
        let l = StartLimiter::default();
        for i in 0..STARTS_PER_WINDOW {
            l.allow(&format!("2001:db8:1:2::{:x}", i + 1)).unwrap();
        }
        // Another address in the same /64 shares the window.
        assert!(l.allow("2001:db8:1:2:ffff::9").is_err());
        // The neighbouring /64 does not.
        l.allow("2001:db8:1:3::1").unwrap();
        assert_eq!(limiter_key("::ffff:10.0.0.1"), "10.0.0.1");
        assert_eq!(limiter_key("10.0.0.1"), "10.0.0.1");
        assert_eq!(limiter_key("2001:db8::1"), "2001:db8::/64");
        assert_eq!(limiter_key("unknown"), "unknown");
    }

    #[test]
    fn defaults() {
        let s = SignInSettings::default();
        assert!(s.password.non_admins);
        assert!(!s.oidc.enabled && !s.oidc.auto_provision && !s.oidc.link_by_email);
        assert!(!s.trusted_header.enabled && !s.trusted_header.auto_provision);
        assert_eq!(s.oidc.default_role, Role::Reader);
    }
}
