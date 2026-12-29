//! OpenID Connect sign-in (authorization code flow with PKCE).
//!
//! - Discovery: `<issuer>/.well-known/openid-configuration`; the document's
//!   `issuer` must equal the configured issuer exactly, its endpoints must
//!   be http(s) (https when the issuer is), and they are cached for
//!   [`METADATA_TTL`] together with the JWKS.
//! - Only the admin-configured issuer is ever contacted. It may be on the
//!   home network: requests go through [`crate::fetch::read`] with the
//!   issuer's origin as the trusted origin, so only hops on exactly that
//!   origin may reach private addresses and every redirect hop is checked
//!   again. Every request is written to the outbound ledger (feature
//!   `sign_in`).
//! - Start: a random `state`, `nonce` and PKCE verifier (S256) are kept in
//!   memory for [`FLOW_TTL`]; the state is also bound to the browser by a
//!   short-lived cookie ([`BINDING_COOKIE`]), so a callback URL from
//!   someone else's sign-in is useless.
//! - Callback: the state is taken (once), the code is exchanged at the
//!   token endpoint (client secret by HTTP Basic or in the body, as the
//!   provider supports; public clients send only the verifier), and the ID
//!   token is verified ([`super::jwt`]): signature by a JWKS key (refetched
//!   once on an unknown `kid`, at most every [`Oidc::min_jwks_refresh`]),
//!   iss, aud/azp, exp/iat/nbf with leeway, nonce.
//! - Accounts are found by (issuer, subject); see [`resolve_user`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use manualhive_core::domain::Role;
use manualhive_db::rusqlite::Connection;
use manualhive_db::users::User;
use manualhive_db::{Database, identities, outbound, users};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

use super::jwt::{self, Expect, Jwks, TokenError};
use super::{OidcSettings, Secret, mapped_role, scrub};
use crate::api::ApiError;
use crate::fetch::{self, FetchError, Ledger, Policy, Request};

/// Discovery document and JWKS are reused for this long.
pub const METADATA_TTL: Duration = Duration::from_secs(3600);
/// A started sign-in must come back within this time.
pub const FLOW_TTL: Duration = Duration::from_secs(600);
/// Most sign-ins waiting for their callback at once (oldest dropped).
pub const MAX_PENDING: usize = 512;
/// Default minimum gap between JWKS refetches triggered by unknown keys.
pub const MIN_JWKS_REFRESH: Duration = Duration::from_secs(60);
/// After a failed discovery, new attempts wait this long (doubling with
/// each further failure, up to [`MAX_DISCOVERY_BACKOFF`]).
pub const DISCOVERY_RETRY: Duration = Duration::from_secs(10);
/// Longest wait between discovery attempts while the provider is down.
pub const MAX_DISCOVERY_BACKOFF: Duration = Duration::from_secs(300);
/// Largest discovery document, JWKS or token answer read.
pub const MAX_BODY: u64 = 256 * 1024;
/// Time for one request to the provider.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Cookie binding a started sign-in to the browser.
pub const BINDING_COOKIE: &str = "mh_oidc";
/// Path of the callback (below the public base URL).
pub const CALLBACK_PATH: &str = "/api/auth/oidc/callback";

/// Why a sign-in failed: a stable code (shown on the login page as a
/// message) and details for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowError {
    pub code: &'static str,
    pub message: String,
}

impl FlowError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        FlowError {
            code,
            message: message.into(),
        }
    }
}

impl From<TokenError> for FlowError {
    fn from(e: TokenError) -> Self {
        FlowError {
            code: e.code,
            message: e.message,
        }
    }
}

impl From<ApiError> for FlowError {
    fn from(e: ApiError) -> Self {
        FlowError::new("internal", e.message)
    }
}

/// The provider's endpoints (from discovery) and keys.
#[derive(Debug, Clone)]
pub struct Provider {
    pub issuer: String,
    pub authorization_endpoint: Url,
    pub token_endpoint: Url,
    pub jwks_uri: Url,
    pub token_auth_methods: Vec<String>,
    pub jwks: Jwks,
    fetched: Instant,
}

/// A sign-in waiting for its callback.
#[derive(Debug, Clone)]
struct Pending {
    binding: String,
    nonce: String,
    verifier: String,
    next: String,
    link_user: Option<i64>,
    issuer: String,
    client_id: String,
    created: Instant,
}

/// Failed discovery attempts for an issuer.
#[derive(Debug, Clone)]
struct Failure {
    issuer: String,
    at: Instant,
    count: u32,
}

/// The last JWKS request (attempted at `at`) and what it returned.
#[derive(Debug, Clone)]
struct KeysFetch {
    uri: Url,
    at: Instant,
    keys: Option<Jwks>,
}

#[derive(Debug, Default)]
struct Inner {
    provider: Option<Provider>,
    failure: Option<Failure>,
    keys: Option<KeysFetch>,
    pending: HashMap<String, Pending>,
}

/// OIDC state shared by the handlers: the provider cache and the pending
/// sign-ins (memory only; a restart forgets both).
///
/// Requests to the provider are single-flight: one discovery or JWKS
/// request at a time ([`Oidc::flight`]), and callers that waited reuse
/// what it brought. A failed discovery is remembered before the request
/// goes out and backs off ([`DISCOVERY_RETRY`] doubling up to
/// [`MAX_DISCOVERY_BACKOFF`]); the JWKS is requested at most every
/// [`MIN_JWKS_REFRESH`] whatever triggers it (discovery, unknown `kid`,
/// the admin's connection test).
#[derive(Debug, Clone)]
pub struct Oidc {
    inner: Arc<Mutex<Inner>>,
    flight: Arc<tokio::sync::Mutex<()>>,
    min_jwks_refresh: Arc<Mutex<Duration>>,
}

impl Default for Oidc {
    fn default() -> Self {
        Oidc {
            inner: Arc::default(),
            flight: Arc::default(),
            min_jwks_refresh: Arc::new(Mutex::new(MIN_JWKS_REFRESH)),
        }
    }
}

/// How long to wait after `count` failed discoveries.
fn backoff(count: u32) -> Duration {
    let factor = 1u32 << count.saturating_sub(1).min(16);
    DISCOVERY_RETRY
        .saturating_mul(factor)
        .min(MAX_DISCOVERY_BACKOFF)
}

/// Everything a request to the provider needs.
pub struct Ctx<'a> {
    pub db: &'a Database,
    pub settings: &'a OidcSettings,
    pub secret: Option<&'a Secret>,
    /// The URL-import rule for private addresses (applies to hops off the
    /// issuer's origin).
    pub allow_private: bool,
    pub user_id: Option<i64>,
}

/// What a successful callback produced.
#[derive(Debug, Clone)]
pub struct Completed {
    pub identity: jwt::Identity,
    pub issuer: String,
    pub next: String,
    pub link_user: Option<i64>,
}

fn lock(m: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn random_b64(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("OS random number generator unavailable");
    URL_SAFE_NO_PAD.encode(buf)
}

/// The PKCE S256 challenge of a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Checks an issuer URL: http(s), a host, no credentials, query or
/// fragment. Returned as entered (trimmed): the provider's `iss` must match
/// it exactly.
pub fn check_issuer(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    let url = Url::parse(raw).map_err(|_| "the issuer must be a full URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err("the issuer must be an http:// or https:// URL".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the issuer must not contain a user name or password".into());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("the issuer must not have a query or fragment".into());
    }
    Ok(url)
}

/// The discovery document's URL for an issuer.
pub fn discovery_url(issuer: &str) -> Result<Url, String> {
    check_issuer(issuer)?;
    Url::parse(&format!(
        "{}/.well-known/openid-configuration",
        issuer.trim().trim_end_matches('/')
    ))
    .map_err(|e| format!("invalid discovery URL: {e}"))
}

/// An endpoint from the discovery document: http(s), and https whenever
/// the issuer is.
fn endpoint(doc: &Value, name: &str, issuer: &Url) -> Result<Url, String> {
    let raw = doc
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the discovery document has no {name}"))?;
    let url = Url::parse(raw).map_err(|_| format!("{name} is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(format!("{name} must be an http(s) URL"));
    }
    if issuer.scheme() == "https" && url.scheme() != "https" {
        return Err(format!("{name} must use https like the issuer"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{name} must not contain credentials"));
    }
    Ok(url)
}

/// Parses a discovery document for `issuer` (without the JWKS).
pub fn parse_discovery(
    body: &[u8],
    issuer: &str,
) -> Result<(String, Url, Url, Url, Vec<String>), String> {
    let doc: Value = serde_json::from_slice(body)
        .map_err(|_| "the discovery document is not JSON".to_owned())?;
    let reported = doc.get("issuer").and_then(Value::as_str).unwrap_or("");
    let issuer = issuer.trim();
    if reported != issuer {
        return Err(format!(
            "the provider reports the issuer {reported:?}, but {issuer:?} is configured; \
             enter the issuer exactly as reported"
        ));
    }
    let issuer_url = check_issuer(issuer)?;
    let methods = doc
        .get("token_endpoint_auth_methods_supported")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Ok((
        reported.to_owned(),
        endpoint(&doc, "authorization_endpoint", &issuer_url)?,
        endpoint(&doc, "token_endpoint", &issuer_url)?,
        endpoint(&doc, "jwks_uri", &issuer_url)?,
        methods,
    ))
}

/// Whether `next` is a safe app path to return to after signing in.
pub fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n)
            if n.starts_with('/')
                && !n.starts_with("//")
                && !n.starts_with("/\\")
                && n.len() <= 1024
                && !n.chars().any(|c| c.is_control() || c == '\\') =>
        {
            n.to_owned()
        }
        _ => "/".to_owned(),
    }
}

fn fetch_error(e: &FetchError, secret: Option<&Secret>) -> String {
    scrub(&e.to_string(), secret)
}

impl Oidc {
    /// Sets the minimum gap between JWKS refetches on unknown keys (tests).
    pub fn set_min_jwks_refresh(&self, d: Duration) {
        *self
            .min_jwks_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = d;
    }

    fn min_refresh(&self) -> Duration {
        *self
            .min_jwks_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Forgets the cached provider (settings changed).
    pub fn forget_provider(&self) {
        let mut g = lock(&self.inner);
        g.provider = None;
        g.failure = None;
    }

    /// Number of sign-ins waiting for their callback.
    pub fn pending_len(&self) -> usize {
        lock(&self.inner).pending.len()
    }

    async fn get_json(&self, ctx: &Ctx<'_>, url: Url, req: Request) -> Result<Value, String> {
        let ledger = Ledger {
            db: ctx.db.clone(),
            feature: outbound::SIGN_IN,
            user_id: ctx.user_id,
        };
        let policy = Policy {
            allow_private: ctx.allow_private,
            allow_aggregators: true,
            max_bytes: MAX_BODY,
            total_timeout: REQUEST_TIMEOUT,
        };
        let read = fetch::read(&ledger, &policy, url, &req)
            .await
            .map_err(|e| fetch_error(&e, ctx.secret))?;
        serde_json::from_slice(&read.body).map_err(|_| "the answer is not JSON".to_owned())
    }

    fn request(&self, issuer: &Url) -> Request {
        Request {
            trusted: Some(issuer.origin()),
            ..Request::new("application/json", MAX_BODY, true)
        }
    }

    /// The JWKS at `uri`, fetched at most every [`Oidc::min_refresh`]:
    /// within that time the last answer is reused (an error when the last
    /// request failed). Call with [`Oidc::flight`] held.
    async fn keys_limited(&self, ctx: &Ctx<'_>, issuer: &Url, uri: &Url) -> Result<Jwks, String> {
        {
            let mut g = lock(&self.inner);
            if let Some(k) = g.keys.as_ref().filter(|k| &k.uri == uri)
                && k.at.elapsed() < self.min_refresh()
            {
                return k.keys.clone().ok_or_else(|| {
                    "cannot load the provider's keys (failed a moment ago)".to_owned()
                });
            }
            // Recorded before the request: a failure (or a dropped
            // request) still counts against the limit.
            let keys = g.keys.take().filter(|k| &k.uri == uri).and_then(|k| k.keys);
            g.keys = Some(KeysFetch {
                uri: uri.clone(),
                at: Instant::now(),
                keys,
            });
        }
        let doc = self
            .get_json(ctx, uri.clone(), self.request(issuer))
            .await
            .map_err(|e| format!("cannot load the provider's keys: {e}"))?;
        let jwks = Jwks::from_value(&doc)?;
        let mut g = lock(&self.inner);
        if let Some(k) = g.keys.as_mut().filter(|k| &k.uri == uri) {
            k.keys = Some(jwks.clone());
        }
        if let Some(p) = g.provider.as_mut().filter(|p| &p.jwks_uri == uri) {
            p.jwks = jwks.clone();
        }
        Ok(jwks)
    }

    /// Discovery and keys for the configured issuer. Call with
    /// [`Oidc::flight`] held.
    async fn discover_locked(&self, ctx: &Ctx<'_>) -> Result<Provider, String> {
        let issuer = ctx.settings.issuer.trim();
        let issuer_url = check_issuer(issuer)?;
        let url = discovery_url(issuer)?;
        let doc = self
            .get_json(ctx, url, self.request(&issuer_url))
            .await
            .map_err(|e| format!("cannot load the discovery document: {e}"))?;
        let (issuer, authorization_endpoint, token_endpoint, jwks_uri, token_auth_methods) =
            parse_discovery(doc.to_string().as_bytes(), issuer)?;
        let jwks = self.keys_limited(ctx, &issuer_url, &jwks_uri).await?;
        Ok(Provider {
            issuer,
            authorization_endpoint,
            token_endpoint,
            jwks_uri,
            token_auth_methods,
            jwks,
            fetched: Instant::now(),
        })
    }

    /// Fetches discovery and keys for `ctx.settings.issuer` without using
    /// or filling the provider cache (the admin's connection test); the
    /// JWKS limit still applies.
    pub async fn discover(&self, ctx: &Ctx<'_>) -> Result<Provider, String> {
        let _flight = self.flight.lock().await;
        self.discover_locked(ctx).await
    }

    /// The cached provider for `issuer` when fresh, or the backoff error
    /// while the last discovery failure is recent.
    fn cached(&self, issuer: &str, with_failures: bool) -> Option<Result<Provider, FlowError>> {
        let g = lock(&self.inner);
        if let Some(p) = &g.provider
            && p.issuer == issuer
            && p.fetched.elapsed() < METADATA_TTL
        {
            return Some(Ok(p.clone()));
        }
        if with_failures
            && let Some(f) = &g.failure
            && f.issuer == issuer
            && f.at.elapsed() < backoff(f.count)
        {
            return Some(Err(FlowError::new(
                "provider_unreachable",
                "the identity provider could not be reached a moment ago",
            )));
        }
        None
    }

    /// The provider for the configured issuer, from the cache when fresh.
    /// One discovery at a time: concurrent callers wait for it and use its
    /// result (or its failure, during the backoff).
    pub async fn provider(&self, ctx: &Ctx<'_>) -> Result<Provider, FlowError> {
        let issuer = ctx.settings.issuer.trim().to_owned();
        if let Some(Ok(p)) = self.cached(&issuer, false) {
            return Ok(p);
        }
        let _flight = self.flight.lock().await;
        if let Some(r) = self.cached(&issuer, true) {
            return r;
        }
        // Counted as failed until it succeeds (also if this request is
        // dropped half-way).
        {
            let mut g = lock(&self.inner);
            let count = g
                .failure
                .as_ref()
                .filter(|f| f.issuer == issuer)
                .map_or(0, |f| f.count);
            g.failure = Some(Failure {
                issuer: issuer.clone(),
                at: Instant::now(),
                count: count.saturating_add(1),
            });
        }
        match self.discover_locked(ctx).await {
            Ok(p) => {
                let mut g = lock(&self.inner);
                g.provider = Some(p.clone());
                g.failure = None;
                Ok(p)
            }
            Err(e) => {
                if let Some(f) = lock(&self.inner).failure.as_mut() {
                    f.at = Instant::now();
                }
                Err(FlowError::new("provider_unreachable", e))
            }
        }
    }

    /// Starts a sign-in: returns the URL to send the browser to and the
    /// binding cookie value.
    pub async fn start(
        &self,
        ctx: &Ctx<'_>,
        redirect_uri: &str,
        next: String,
        link_user: Option<i64>,
    ) -> Result<(Url, String), FlowError> {
        let provider = self.provider(ctx).await?;
        let state = random_b64(32);
        let nonce = random_b64(32);
        let verifier = random_b64(48);
        let binding = random_b64(32);
        let mut url = provider.authorization_endpoint.clone();
        let mut scopes = vec!["openid".to_owned()];
        for s in &ctx.settings.scopes {
            if !scopes.contains(s) {
                scopes.push(s.clone());
            }
        }
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", ctx.settings.client_id.trim())
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", &scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &pkce_challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
        let mut g = lock(&self.inner);
        g.pending.retain(|_, p| p.created.elapsed() < FLOW_TTL);
        while g.pending.len() >= MAX_PENDING {
            let oldest = g
                .pending
                .iter()
                .min_by_key(|(_, p)| p.created)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => g.pending.remove(&k),
                None => break,
            };
        }
        g.pending.insert(
            state,
            Pending {
                binding: hash(&binding),
                nonce,
                verifier,
                next,
                link_user,
                issuer: provider.issuer.clone(),
                client_id: ctx.settings.client_id.trim().to_owned(),
                created: Instant::now(),
            },
        );
        Ok((url, binding))
    }

    /// Drops the pending sign-in for `state` (the provider returned an
    /// error).
    pub fn discard(&self, state: &str) {
        lock(&self.inner).pending.remove(state);
    }

    /// Takes the pending sign-in for `state` if the browser's binding
    /// cookie matches (one try: a wrong binding also discards it).
    fn take(&self, state: &str, binding: Option<&str>) -> Result<Pending, FlowError> {
        let mismatch = || {
            FlowError::new(
                "state_mismatch",
                "this sign-in was not started in this browser or has expired",
            )
        };
        let mut g = lock(&self.inner);
        let p = g.pending.remove(state).ok_or_else(mismatch)?;
        if p.created.elapsed() >= FLOW_TTL {
            return Err(mismatch());
        }
        let ok = binding.is_some_and(|b| ct_eq(hash(b).as_bytes(), p.binding.as_bytes()));
        if !ok {
            return Err(mismatch());
        }
        Ok(p)
    }

    /// Finishes a sign-in: checks the state, redeems the code and verifies
    /// the ID token.
    pub async fn complete(
        &self,
        ctx: &Ctx<'_>,
        redirect_uri: &str,
        state: &str,
        code: &str,
        binding: Option<&str>,
        now_secs: i64,
    ) -> Result<Completed, FlowError> {
        let pending = self.take(state, binding)?;
        if pending.issuer != ctx.settings.issuer.trim()
            || pending.client_id != ctx.settings.client_id.trim()
        {
            return Err(FlowError::new(
                "state_mismatch",
                "the sign-in settings changed during this sign-in",
            ));
        }
        if code.is_empty() || code.len() > 4096 {
            return Err(FlowError::new("token_failed", "no authorization code"));
        }
        let provider = self.provider(ctx).await?;
        let id_token = self
            .redeem(ctx, &provider, redirect_uri, code, &pending.verifier)
            .await?;
        let parsed = jwt::parse(&id_token)?;
        let mut keys: Vec<jwt::Jwk> = provider
            .jwks
            .candidates(parsed.alg, parsed.kid.as_deref())
            .into_iter()
            .cloned()
            .collect();
        if keys.is_empty() {
            keys = self.refreshed_keys(ctx, &provider, &parsed).await?;
        }
        if !keys.iter().any(|k| jwt::verify_with(&parsed, k)) {
            return Err(FlowError::new(
                "bad_signature",
                "the ID token's signature does not verify",
            ));
        }
        let identity = jwt::check_claims(
            &parsed.claims,
            &Expect {
                issuer: &provider.issuer,
                client_id: ctx.settings.client_id.trim(),
                nonce: &pending.nonce,
                now: now_secs,
            },
            ctx.settings.groups_claim.trim(),
        )?;
        Ok(Completed {
            identity,
            issuer: provider.issuer,
            next: pending.next,
            link_user: pending.link_user,
        })
    }

    /// Refetches the JWKS for a token whose key is unknown (key rotation),
    /// at most every [`Oidc::set_min_jwks_refresh`].
    async fn refreshed_keys(
        &self,
        ctx: &Ctx<'_>,
        provider: &Provider,
        parsed: &jwt::Parsed,
    ) -> Result<Vec<jwt::Jwk>, FlowError> {
        let unknown = || {
            FlowError::new(
                "unknown_kid",
                format!(
                    "the ID token is signed with an unknown key ({})",
                    parsed.kid.as_deref().unwrap_or("no kid")
                ),
            )
        };
        let issuer_url =
            check_issuer(&provider.issuer).map_err(|e| FlowError::new("internal", e))?;
        // One refresh at a time; within the limit the last keys are
        // reused (someone else may just have fetched the new key).
        let _flight = self.flight.lock().await;
        let jwks = match self
            .keys_limited(ctx, &issuer_url, &provider.jwks_uri)
            .await
        {
            Ok(j) => j,
            Err(e) => {
                tracing::info!("OIDC key refresh: {e}");
                return Err(unknown());
            }
        };
        let keys: Vec<jwt::Jwk> = jwks
            .candidates(parsed.alg, parsed.kid.as_deref())
            .into_iter()
            .cloned()
            .collect();
        if keys.is_empty() {
            return Err(unknown());
        }
        tracing::info!(issuer = %provider.issuer, "OIDC signing keys refreshed (key rotation)");
        Ok(keys)
    }

    /// Exchanges the code at the token endpoint; returns the ID token.
    async fn redeem(
        &self,
        ctx: &Ctx<'_>,
        provider: &Provider,
        redirect_uri: &str,
        code: &str,
        verifier: &str,
    ) -> Result<String, FlowError> {
        let client_id = ctx.settings.client_id.trim();
        let methods = &provider.token_auth_methods;
        let supports = |m: &str| methods.iter().any(|x| x == m);
        let mut headers = Vec::new();
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("grant_type", "authorization_code")
                .append_pair("code", code)
                .append_pair("redirect_uri", redirect_uri)
                .append_pair("code_verifier", verifier);
            match ctx.secret {
                Some(Secret(secret))
                    if methods.is_empty()
                        || supports("client_secret_basic")
                        || !supports("client_secret_post") =>
                {
                    // RFC 6749 2.3.1: both parts form-encoded, then Basic.
                    let enc = |s: &str| {
                        url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>()
                    };
                    let basic = STANDARD.encode(format!("{}:{}", enc(client_id), enc(secret)));
                    headers.push(("Authorization", format!("Basic {basic}")));
                }
                Some(Secret(secret)) => {
                    form.append_pair("client_id", client_id)
                        .append_pair("client_secret", secret);
                }
                None => {
                    form.append_pair("client_id", client_id);
                }
            }
            form.finish()
        };
        let issuer_url =
            check_issuer(&provider.issuer).map_err(|e| FlowError::new("internal", e))?;
        let req = Request {
            headers,
            body: Some(("application/x-www-form-urlencoded", body.into_bytes())),
            ..self.request(&issuer_url)
        };
        let doc = self
            .get_json(ctx, provider.token_endpoint.clone(), req)
            .await
            .map_err(|e| {
                FlowError::new(
                    "token_failed",
                    scrub(
                        &format!("the token endpoint refused the code: {e}"),
                        ctx.secret,
                    ),
                )
            })?;
        doc.get("id_token")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| FlowError::new("token_failed", "the token answer has no id_token"))
    }
}

fn hash(s: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(s.as_bytes()))
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Finds (or links, or creates) the account for a verified identity:
/// 1. an account linked to (issuer, subject);
/// 2. with `link_by_email`, the account whose e-mail address equals the
///    token's, only when `email_verified` is `true`;
/// 3. with `auto_provision`, a new account (role from the group mapping,
///    else the default role; no password);
/// 4. else `not_linked`.
///
/// A group mapping that matches also updates the role of an existing
/// account, unless that would leave no admin able to sign in (the
/// lock-out check of every other role change; the sign-in then goes on
/// with the old role and a warning is logged). Disabled accounts are
/// refused. `proxies_configured`: `MANUALHIVE_TRUSTED_PROXIES` is set (for
/// the lock-out check).
pub fn resolve_user(
    conn: &Connection,
    s: &OidcSettings,
    issuer: &str,
    id: &jwt::Identity,
    proxies_configured: bool,
) -> Result<User, FlowError> {
    let verified_email = id.email.as_deref().filter(|_| id.email_verified);
    let user = if let Some(link) = identities::find(conn, issuer, &id.subject)? {
        identities::touch(conn, link.id, id.email.as_deref())?;
        users::get(conn, link.user_id)?
    } else if let Some(user) = verified_email
        .filter(|_| s.link_by_email)
        .map(|e| users::by_email(conn, e))
        .transpose()?
        .flatten()
    {
        // Admin accounts are never taken over by an e-mail match: an
        // admin links the provider account while signed in.
        if user.role == Role::Admin {
            tracing::warn!(
                user = %user.username,
                "OIDC sign-in matches an admin's e-mail address; not linked (admins link from Your account)"
            );
            return Err(FlowError::new(
                "not_linked",
                "admin accounts are linked only from Your account",
            ));
        }
        identities::link(conn, user.id, issuer, &id.subject, id.email.as_deref())?;
        tracing::info!(user = %user.username, "OIDC account linked by verified e-mail address");
        user
    } else if s.auto_provision {
        let wanted = id
            .preferred_username
            .clone()
            .or_else(|| verified_email.and_then(|e| e.split('@').next().map(str::to_owned)))
            .unwrap_or_else(|| "user".to_owned());
        let username = super::free_username(conn, &wanted)?;
        let role = mapped_role(&s.group_roles, &id.groups).unwrap_or(s.default_role);
        let user = users::create_external(conn, &username, id.name.as_deref(), role)?;
        if let Some(e) = verified_email
            && users::by_email(conn, e)?.is_none()
            && users::validate_email(e).is_ok()
        {
            users::set_email(conn, user.id, Some(e))?;
        }
        identities::link(conn, user.id, issuer, &id.subject, id.email.as_deref())?;
        tracing::info!(user = %user.username, role = %role, "account created on first OIDC sign-in");
        users::get(conn, user.id)?
    } else {
        return Err(FlowError::new(
            "not_linked",
            "no Manual Hive account is linked to this sign-in",
        ));
    };
    if user.disabled {
        return Err(FlowError::new(
            "account_disabled",
            "this account is disabled",
        ));
    }
    if let Some(role) = mapped_role(&s.group_roles, &id.groups)
        && role != user.role
    {
        let update = users::UserUpdate {
            role: Some(role),
            ..Default::default()
        };
        let admins_before = super::admin_access(conn, proxies_configured)?;
        conn.execute_batch("SAVEPOINT oidc_role")
            .map_err(manualhive_db::DbError::from)?;
        let applied = users::update(conn, user.id, &update)
            .map_err(|e| e.to_string())
            .and_then(|u| {
                super::check_admin_access(conn, proxies_configured, admins_before)
                    .map(|()| u)
                    .map_err(|_| "no admin could sign in any more (lock-out)".to_owned())
            });
        match applied {
            Ok(u) => {
                conn.execute_batch("RELEASE oidc_role")
                    .map_err(manualhive_db::DbError::from)?;
                tracing::info!(user = %u.username, role = %role, "role updated from OIDC groups");
                return Ok(u);
            }
            Err(e) => {
                conn.execute_batch("ROLLBACK TO oidc_role; RELEASE oidc_role")
                    .map_err(manualhive_db::DbError::from)?;
                tracing::warn!(
                    user = %user.username,
                    role = %role,
                    "role from OIDC groups not applied: {e}"
                );
            }
        }
    }
    Ok(user)
}

/// Links an identity to a signed-in user (Account › Link).
pub fn link_to(
    conn: &Connection,
    user_id: i64,
    issuer: &str,
    id: &jwt::Identity,
) -> Result<(), FlowError> {
    match identities::find(conn, issuer, &id.subject)? {
        Some(i) if i.user_id == user_id => Ok(()),
        Some(_) => Err(FlowError::new(
            "already_linked",
            "this sign-in is already linked to another account",
        )),
        None => {
            identities::link(conn, user_id, issuer, &id.subject, id.email.as_deref())?;
            Ok(())
        }
    }
}

impl From<manualhive_db::DbError> for FlowError {
    fn from(e: manualhive_db::DbError) -> Self {
        FlowError::new("internal", e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_paths() {
        assert_eq!(safe_next(Some("/device/3?x=1#p4")), "/device/3?x=1#p4");
        for bad in [
            "//evil.example",
            "/\\evil",
            "https://evil",
            "",
            "x",
            "/a\nb",
            "/a\\b",
        ] {
            assert_eq!(safe_next(Some(bad)), "/", "{bad:?}");
        }
        assert_eq!(safe_next(None), "/");
    }

    #[test]
    fn pkce_s256() {
        // RFC 7636 appendix B.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn discovery_checks() {
        let doc = |iss: &str, ep: &str| {
            serde_json::json!({
                "issuer": iss,
                "authorization_endpoint": format!("{ep}/authorize"),
                "token_endpoint": format!("{ep}/token"),
                "jwks_uri": format!("{ep}/jwks"),
            })
            .to_string()
        };
        let ok = parse_discovery(
            doc("https://id.example", "https://id.example").as_bytes(),
            "https://id.example",
        );
        assert!(ok.is_ok());
        let wrong = parse_discovery(
            doc("https://evil.example", "https://id.example").as_bytes(),
            "https://id.example",
        );
        assert!(wrong.unwrap_err().contains("reports the issuer"));
        let downgrade = parse_discovery(
            doc("https://id.example", "http://id.example").as_bytes(),
            "https://id.example",
        );
        assert!(downgrade.unwrap_err().contains("https"));
        assert!(check_issuer("https://u:p@id.example").is_err());
        assert!(check_issuer("ftp://id.example").is_err());
        assert!(check_issuer("https://id.example/?x").is_err());
        assert_eq!(
            discovery_url("https://id.example/realms/home/")
                .unwrap()
                .as_str(),
            "https://id.example/realms/home/.well-known/openid-configuration"
        );
    }
}
