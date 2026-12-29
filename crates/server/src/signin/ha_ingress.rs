//! Home Assistant Ingress sign-in: the Home Assistant App (add-on)
//! can let the Home Assistant user who opens the panel in through the
//! trusted-header mode ([`super::header`]).
//!
//! Home Assistant's Supervisor proxies Ingress requests from `172.30.32.2`
//! and adds `X-Remote-User-Id`, `X-Remote-User-Name` and
//! `X-Remote-User-Display-Name` for the signed-in Home Assistant user (it
//! removes such headers from incoming requests first). With the add-on
//! option `ha_auto_login` on, the add-on starts the server with
//! [`ENV_LOGIN`]`=true` and `MANUALHIVE_TRUSTED_PROXIES=172.30.32.2`, and
//! [`apply`] turns on the trusted-header mode with those header names at
//! startup. The rest is the mode unchanged: the header counts only
//! from the trusted proxy, maps to the account with the same username,
//! existing accounts keep their role, unknown names are ignored unless
//! auto-provisioning is on ([`ENV_AUTO_PROVISION`], add-on option, off by
//! default; new accounts get the default role of Manage › Sign-in), and the
//! lock-out guard applies when the add-on turns the mode off again.
//!
//! Turning the option off only undoes what the add-on did (tracked under
//! [`MANAGED_KEY`]): a trusted-header setup an admin made by hand is left
//! alone. When switching it off would leave no admin a way in, it stays on
//! and a warning is logged.

use manualhive_core::config::IpNet;
use manualhive_db::rusqlite::{Connection, TransactionBehavior};
use manualhive_db::settings;

use super::{HeaderSettings, admin_access, check_admin_access, load, save};

/// `true`: the add-on asks for Ingress sign-in; `false`: it does not
/// (undo what it did before); unset: leave the sign-in settings alone.
pub const ENV_LOGIN: &str = "MANUALHIVE_HA_INGRESS_LOGIN";
/// `true`: create accounts for Home Assistant users without one.
pub const ENV_AUTO_PROVISION: &str = "MANUALHIVE_HA_AUTO_PROVISION";
/// The Supervisor's address on the add-on network.
pub const SUPERVISOR_PROXY: &str = "172.30.32.2";
/// The header with the Home Assistant username.
pub const USER_HEADER: &str = "x-remote-user-name";
/// The header with the Home Assistant display name.
pub const NAME_HEADER: &str = "x-remote-user-display-name";
/// Settings key: the trusted-header mode was turned on by the add-on.
pub const MANAGED_KEY: &str = "sign_in_ha_ingress";

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing asked or nothing to do.
    Unchanged,
    /// Ingress sign-in is on (`auto_provision` as asked).
    Enabled { auto_provision: bool },
    /// The add-on's Ingress sign-in was turned off.
    Disabled,
    /// Asked to turn it off, but no admin could sign in afterwards.
    KeptOn,
    /// Asked to turn it on, but the Supervisor is not a trusted proxy.
    NoTrustedProxy,
}

/// Parses a boolean environment value (`true`/`false`, `1`/`0`, `yes`/`no`,
/// `on`/`off`); anything else is `None`.
pub fn parse_flag(v: Option<&str>) -> Option<bool> {
    match v?.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Applies the add-on's choice (`want`: [`ENV_LOGIN`]) to the sign-in
/// settings, see the module docs. `proxies` is
/// `MANUALHIVE_TRUSTED_PROXIES`.
pub fn apply(
    conn: &mut Connection,
    want: Option<bool>,
    auto_provision: bool,
    proxies: &[IpNet],
) -> Result<Outcome, String> {
    let Some(want) = want else {
        return Ok(Outcome::Unchanged);
    };
    let supervisor: std::net::IpAddr = SUPERVISOR_PROXY.parse().map_err(|_| "bad address")?;
    let trusted = proxies.iter().any(|n| n.contains(supervisor));
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let managed = settings::get::<bool>(&tx, MANAGED_KEY)
        .map_err(|e| e.to_string())?
        .unwrap_or(false);
    let before = admin_access(&tx, !proxies.is_empty()).map_err(|e| e.message)?;
    let mut s = load(&tx).map_err(|e| e.message)?;
    let outcome = if want {
        if !trusted {
            return Ok(Outcome::NoTrustedProxy);
        }
        let wanted = HeaderSettings {
            enabled: true,
            user_header: USER_HEADER.into(),
            name_header: NAME_HEADER.into(),
            auto_provision,
            default_role: s.trusted_header.default_role,
        };
        if s.trusted_header == wanted && managed {
            return Ok(Outcome::Unchanged);
        }
        s.trusted_header = wanted;
        save(&tx, &s).map_err(|e| e.message)?;
        settings::set(&tx, MANAGED_KEY, &true).map_err(|e| e.to_string())?;
        Outcome::Enabled { auto_provision }
    } else {
        if !managed {
            return Ok(Outcome::Unchanged);
        }
        s.trusted_header.enabled = false;
        s.trusted_header.auto_provision = false;
        save(&tx, &s).map_err(|e| e.message)?;
        settings::delete(&tx, MANAGED_KEY).map_err(|e| e.to_string())?;
        if check_admin_access(&tx, !proxies.is_empty(), before).is_err() {
            // Rolled back by dropping the transaction.
            return Ok(Outcome::KeptOn);
        }
        Outcome::Disabled
    };
    check_admin_access(&tx, !proxies.is_empty(), before).map_err(|e| e.message)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags() {
        assert_eq!(parse_flag(Some("true")), Some(true));
        assert_eq!(parse_flag(Some(" OFF ")), Some(false));
        assert_eq!(parse_flag(Some("maybe")), None);
        assert_eq!(parse_flag(None), None);
    }
}
