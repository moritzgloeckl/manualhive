//! Passkeys (WebAuthn) with `webauthn-rs`.
//!
//! - The relying party is the configured public URL: its host is the RP
//!   ID and its origin the only accepted origin. Without a public URL there
//!   are no passkeys (400 `no_public_url`). Browsers allow WebAuthn only on
//!   https origins and `http://localhost`.
//! - Registration requires user verification and asks for a discoverable
//!   credential (`residentKey: preferred`), so the login page can offer
//!   "Sign in with a passkey" without a username. With a username the
//!   user's own passkeys are allowed instead.
//! - The ceremony state stays in memory for [`CEREMONY_TTL`] and is used
//!   once.
//! - A signature counter that does not increase (when either side is
//!   non-zero) is refused as a possible cloned authenticator
//!   (`webauthn-rs`'s check); the stored counter is updated after each
//!   sign-in.
//! - Reader devices: a passkey registered as a *reader device* signs in
//!   with a session capped to the reader role whose sliding lifetime is
//!   [`READER_DEVICE_TTL`] (a kitchen tablet that stays signed in to read
//!   manuals, whoever registered it). Such sessions cannot manage
//!   passkeys, linked sign-ins or the password.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential, RequestChallengeResponse, Url, Uuid,
    Webauthn, WebauthnBuilder,
};

use crate::api::ApiError;

/// A ceremony must finish within this time.
pub const CEREMONY_TTL: Duration = Duration::from_secs(300);
/// Most ceremonies in progress at once (oldest dropped).
pub const MAX_CEREMONIES: usize = 512;
/// Sliding lifetime of a reader-device session.
pub const READER_DEVICE_TTL: Duration = Duration::from_secs(365 * 24 * 3600);

/// The base64url form of a credential id (as stored).
pub fn credential_id(raw: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(raw)
}

/// The relying party ID for a public URL: its host.
pub fn rp_id(public_url: &str) -> Option<String> {
    Url::parse(public_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
}

/// A WebAuthn relying party for the public URL.
pub fn relying_party(public_url: Option<&str>) -> Result<Webauthn, ApiError> {
    let Some(base) = public_url else {
        return Err(ApiError::bad_request_code(
            "no_public_url",
            "Passkeys need the household's public address (Manage › Settings › Address on \
             stickers).",
        ));
    };
    let url =
        Url::parse(base).map_err(|_| ApiError::bad_request("the public address is invalid"))?;
    let host = url
        .host_str()
        .ok_or_else(|| ApiError::bad_request("the public address has no host"))?
        .to_owned();
    let origin = Url::parse(&url.origin().ascii_serialization())
        .map_err(|_| ApiError::bad_request("the public address is invalid"))?;
    WebauthnBuilder::new(&host, &origin)
        .and_then(|b| b.rp_name("Manual Hive").build())
        .map_err(|e| {
            ApiError::bad_request_code(
                "passkeys_unavailable",
                format!("Passkeys cannot be used with the public address {base}: {e}"),
            )
        })
}

/// A ceremony in progress.
enum State {
    Register {
        state: PasskeyRegistration,
        user_id: i64,
        name: String,
        reader_device: bool,
    },
    Login {
        state: PasskeyAuthentication,
    },
    Discoverable {
        state: DiscoverableAuthentication,
    },
}

struct Ceremony {
    state: State,
    created: Instant,
}

/// Passkey ceremonies in progress (memory only).
#[derive(Clone, Default)]
pub struct Passkeys {
    ceremonies: Arc<Mutex<HashMap<String, Ceremony>>>,
}

impl std::fmt::Debug for Passkeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Passkeys").finish_non_exhaustive()
    }
}

/// A registration that passed the ceremony, ready to store.
#[derive(Debug)]
pub struct Registered {
    pub user_id: i64,
    pub name: String,
    pub reader_device: bool,
    pub credential_id: String,
    pub credential: String,
}

/// How a sign-in ceremony was started.
pub enum LoginState {
    /// With a username: one of the user's passkeys.
    Login(PasskeyAuthentication),
    /// Without: any discoverable credential.
    Discoverable(DiscoverableAuthentication),
}

impl Passkeys {
    fn put(&self, state: State) -> String {
        let id = crate::auth::random_hex(16);
        let mut map = self.ceremonies.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, c| c.created.elapsed() < CEREMONY_TTL);
        while map.len() >= MAX_CEREMONIES {
            let oldest = map
                .iter()
                .min_by_key(|(_, c)| c.created)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => map.remove(&k),
                None => break,
            };
        }
        map.insert(
            id.clone(),
            Ceremony {
                state,
                created: Instant::now(),
            },
        );
        id
    }

    fn take(&self, id: &str) -> Option<State> {
        let mut map = self.ceremonies.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(id)
            .filter(|c| c.created.elapsed() < CEREMONY_TTL)
            .map(|c| c.state)
    }

    /// Starts registering a passkey for a user. `existing` are the user's
    /// credential ids (excluded, so the same authenticator is not added
    /// twice).
    #[allow(clippy::too_many_arguments)]
    pub fn start_registration(
        &self,
        rp: &Webauthn,
        user_id: i64,
        handle: &str,
        username: &str,
        display_name: &str,
        existing: Vec<Vec<u8>>,
        name: String,
        reader_device: bool,
    ) -> Result<(String, serde_json::Value), ApiError> {
        let uuid = Uuid::parse_str(handle).map_err(ApiError::internal)?;
        let exclude = (!existing.is_empty()).then_some(existing);
        let (ccr, state) = rp
            .start_passkey_registration(uuid, username, display_name, exclude)
            .map_err(|e| ApiError::internal(format!("cannot start passkey registration: {e}")))?;
        let mut ccr = serde_json::to_value(&ccr).map_err(ApiError::internal)?;
        // A discoverable credential lets the login page skip the username.
        if let Some(sel) = ccr
            .pointer_mut("/publicKey/authenticatorSelection")
            .and_then(serde_json::Value::as_object_mut)
        {
            sel.insert("residentKey".into(), "preferred".into());
        }
        let id = self.put(State::Register {
            state,
            user_id,
            name,
            reader_device,
        });
        Ok((id, ccr))
    }

    /// Verifies a registration response.
    pub fn finish_registration(
        &self,
        rp: &Webauthn,
        ceremony: &str,
        user_id: i64,
        response: &RegisterPublicKeyCredential,
    ) -> Result<Registered, ApiError> {
        let Some(State::Register {
            state,
            user_id: owner,
            name,
            reader_device,
        }) = self.take(ceremony)
        else {
            return Err(expired());
        };
        if owner != user_id {
            return Err(expired());
        }
        let passkey = rp
            .finish_passkey_registration(response, &state)
            .map_err(|e| {
                tracing::info!("passkey registration refused: {e}");
                ApiError::bad_request_code(
                    "passkey_rejected",
                    format!("The passkey could not be registered: {e}"),
                )
            })?;
        let credential = serde_json::to_string(&passkey).map_err(ApiError::internal)?;
        Ok(Registered {
            user_id,
            name,
            reader_device,
            credential_id: credential_id(passkey.cred_id()),
            credential,
        })
    }

    /// Starts a sign-in: with the user's passkeys, or (`None`) for any
    /// discoverable passkey.
    pub fn start_login(
        &self,
        rp: &Webauthn,
        passkeys: Option<&[Passkey]>,
    ) -> Result<(String, RequestChallengeResponse), ApiError> {
        match passkeys.filter(|p| !p.is_empty()) {
            Some(keys) => {
                let (rcr, state) = rp.start_passkey_authentication(keys).map_err(|e| {
                    ApiError::internal(format!("cannot start passkey sign-in: {e}"))
                })?;
                Ok((self.put(State::Login { state }), rcr))
            }
            None => {
                let (mut rcr, state) = rp.start_discoverable_authentication().map_err(|e| {
                    ApiError::internal(format!("cannot start passkey sign-in: {e}"))
                })?;
                // A button press, not autofill (conditional mediation).
                rcr.mediation = None;
                Ok((self.put(State::Discoverable { state }), rcr))
            }
        }
    }

    /// Takes a sign-in ceremony (once).
    pub fn take_login(&self, ceremony: &str) -> Result<LoginState, ApiError> {
        match self.take(ceremony) {
            Some(State::Login { state }) => Ok(LoginState::Login(state)),
            Some(State::Discoverable { state }) => Ok(LoginState::Discoverable(state)),
            _ => Err(expired()),
        }
    }

    /// Number of ceremonies in progress.
    pub fn len(&self) -> usize {
        self.ceremonies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn expired() -> ApiError {
    ApiError::bad_request_code(
        "ceremony_expired",
        "This passkey request has expired; please try again.",
    )
}

/// The user handle a discoverable assertion names, as stored (UUID text).
pub fn user_handle(rp: &Webauthn, response: &PublicKeyCredential) -> Option<(String, String)> {
    rp.identify_discoverable_authentication(response)
        .ok()
        .map(|(uuid, cred)| (uuid.hyphenated().to_string(), credential_id(cred)))
}

/// A new random user handle.
pub fn new_handle() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
    // Version 4 (random), RFC 4122 variant.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).hyphenated().to_string()
}
