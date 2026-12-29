//! ID-token (JWS compact serialization) verification for OIDC sign-in.
//!
//! Signatures are checked with `ring` against the provider's JWKS. Only
//! asymmetric algorithms are accepted (RS256/384/512, PS256/384/512,
//! ES256, ES384, EdDSA): `none` and the HMAC algorithms (`HS*`) are
//! refused outright, so a JWKS key can never be misused as an HMAC
//! secret. A key must match the token's algorithm by type (and curve), by
//! its own `alg` when it names one, and must not be an encryption key
//! (`use` other than `sig`). Claims are checked by [`check_claims`].

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde::Deserialize;
use serde_json::{Map, Value};

/// Longest accepted ID token (bytes).
pub const MAX_TOKEN_LEN: usize = 16 * 1024;
/// Clock skew allowed for `exp`, `iat` and `nbf` (seconds).
pub const LEEWAY_SECS: i64 = 60;
/// Oldest accepted `iat` (seconds before now): the token was issued for
/// this sign-in a moment ago.
pub const MAX_AGE_SECS: i64 = 10 * 60;

/// Why a token was refused. The `code` is stable (tests, the login page);
/// the message is for logs and the admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenError {
    pub code: &'static str,
    pub message: String,
}

fn err(code: &'static str, message: impl Into<String>) -> TokenError {
    TokenError {
        code,
        message: message.into(),
    }
}

/// The accepted signature algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alg {
    Rs256,
    Rs384,
    Rs512,
    Ps256,
    Ps384,
    Ps512,
    Es256,
    Es384,
    EdDsa,
}

impl Alg {
    /// The algorithm named in a JOSE header; `None` for anything else,
    /// `none` and `HS*` included.
    pub fn parse(s: &str) -> Option<Alg> {
        Some(match s {
            "RS256" => Alg::Rs256,
            "RS384" => Alg::Rs384,
            "RS512" => Alg::Rs512,
            "PS256" => Alg::Ps256,
            "PS384" => Alg::Ps384,
            "PS512" => Alg::Ps512,
            "ES256" => Alg::Es256,
            "ES384" => Alg::Es384,
            "EdDSA" => Alg::EdDsa,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Alg::Rs256 => "RS256",
            Alg::Rs384 => "RS384",
            Alg::Rs512 => "RS512",
            Alg::Ps256 => "PS256",
            Alg::Ps384 => "PS384",
            Alg::Ps512 => "PS512",
            Alg::Es256 => "ES256",
            Alg::Es384 => "ES384",
            Alg::EdDsa => "EdDSA",
        }
    }
}

/// One key of a JWKS (the members used here).
#[derive(Debug, Clone, Deserialize)]
pub struct Jwk {
    pub kty: String,
    #[serde(default)]
    pub kid: Option<String>,
    #[serde(default, rename = "use")]
    pub use_: Option<String>,
    #[serde(default)]
    pub alg: Option<String>,
    #[serde(default)]
    pub n: Option<String>,
    #[serde(default)]
    pub e: Option<String>,
    #[serde(default)]
    pub crv: Option<String>,
    #[serde(default)]
    pub x: Option<String>,
    #[serde(default)]
    pub y: Option<String>,
}

/// A JWK Set. Members that fail to parse as a key are skipped.
#[derive(Debug, Clone, Default)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

impl Jwks {
    /// Parses `{"keys": [...]}`; keys that are not objects of the expected
    /// shape are dropped (a provider may publish key types we do not use).
    pub fn parse(body: &[u8]) -> Result<Jwks, String> {
        let v: Value =
            serde_json::from_slice(body).map_err(|e| format!("the JWKS is not JSON: {e}"))?;
        Self::from_value(&v)
    }

    /// [`Jwks::parse`] of an already decoded document.
    pub fn from_value(v: &Value) -> Result<Jwks, String> {
        let keys = v
            .get("keys")
            .and_then(Value::as_array)
            .ok_or("the JWKS has no \"keys\" array")?;
        Ok(Jwks {
            keys: keys
                .iter()
                .filter_map(|k| serde_json::from_value::<Jwk>(k.clone()).ok())
                .collect(),
        })
    }

    /// How many keys could verify some token we accept (asymmetric
    /// signature keys of a supported type).
    pub fn usable(&self) -> usize {
        const ALL: [Alg; 9] = [
            Alg::Rs256,
            Alg::Rs384,
            Alg::Rs512,
            Alg::Ps256,
            Alg::Ps384,
            Alg::Ps512,
            Alg::Es256,
            Alg::Es384,
            Alg::EdDsa,
        ];
        self.keys
            .iter()
            .filter(|k| k.use_.as_deref().is_none_or(|u| u == "sig"))
            .filter(|k| ALL.iter().any(|a| key_fits(k, *a)))
            .count()
    }

    /// Keys that can verify `alg` (and carry `kid`, when the token names
    /// one). Symmetric (`oct`) keys never qualify.
    pub fn candidates(&self, alg: Alg, kid: Option<&str>) -> Vec<&Jwk> {
        self.keys
            .iter()
            .filter(|k| kid.is_none_or(|kid| k.kid.as_deref() == Some(kid)))
            .filter(|k| k.use_.as_deref().is_none_or(|u| u == "sig"))
            .filter(|k| k.alg.as_deref().is_none_or(|a| a == alg.name()))
            .filter(|k| key_fits(k, alg))
            .collect()
    }
}

fn key_fits(k: &Jwk, alg: Alg) -> bool {
    match alg {
        Alg::Rs256 | Alg::Rs384 | Alg::Rs512 | Alg::Ps256 | Alg::Ps384 | Alg::Ps512 => {
            k.kty == "RSA"
        }
        Alg::Es256 => k.kty == "EC" && k.crv.as_deref() == Some("P-256"),
        Alg::Es384 => k.kty == "EC" && k.crv.as_deref() == Some("P-384"),
        Alg::EdDsa => k.kty == "OKP" && k.crv.as_deref() == Some("Ed25519"),
    }
}

fn b64(s: &str) -> Result<Vec<u8>, TokenError> {
    URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .map_err(|_| err("malformed", "the token is not valid base64url"))
}

/// A token split and decoded, not yet verified.
#[derive(Debug, Clone)]
pub struct Parsed {
    pub alg: Alg,
    pub kid: Option<String>,
    pub claims: Map<String, Value>,
    signing_input: String,
    signature: Vec<u8>,
}

/// Splits and decodes a compact JWS. Refuses unsupported algorithms
/// (`alg_not_allowed`), critical extensions and malformed input.
pub fn parse(token: &str) -> Result<Parsed, TokenError> {
    if token.len() > MAX_TOKEN_LEN {
        return Err(err("malformed", "the ID token is too large"));
    }
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(err("malformed", "the ID token is not a signed JWT"));
    };
    let header: Map<String, Value> = serde_json::from_slice(&b64(h)?)
        .map_err(|_| err("malformed", "the token header is not a JSON object"))?;
    let alg_name = header.get("alg").and_then(Value::as_str).unwrap_or("");
    let Some(alg) = Alg::parse(alg_name) else {
        return Err(err(
            "alg_not_allowed",
            format!("the token is signed with {alg_name:?}, which is not accepted"),
        ));
    };
    if header.contains_key("crit") {
        return Err(err(
            "malformed",
            "the token uses critical header extensions",
        ));
    }
    let kid = match header.get("kid") {
        None => None,
        Some(Value::String(k)) => Some(k.clone()),
        Some(_) => return Err(err("malformed", "the token's key id is not a string")),
    };
    let claims: Map<String, Value> = serde_json::from_slice(&b64(p)?)
        .map_err(|_| err("malformed", "the token claims are not a JSON object"))?;
    let signature = b64(s)?;
    Ok(Parsed {
        alg,
        kid,
        claims,
        signing_input: format!("{h}.{p}"),
        signature,
    })
}

/// Verifies the signature with `key` (which must fit the algorithm).
pub fn verify_with(parsed: &Parsed, key: &Jwk) -> bool {
    if !key_fits(key, parsed.alg) {
        return false;
    }
    let msg = parsed.signing_input.as_bytes();
    let sig = parsed.signature.as_slice();
    let field = |v: &Option<String>| v.as_deref().and_then(|s| b64(s).ok());
    match parsed.alg {
        Alg::Rs256 | Alg::Rs384 | Alg::Rs512 | Alg::Ps256 | Alg::Ps384 | Alg::Ps512 => {
            let (Some(n), Some(e)) = (field(&key.n), field(&key.e)) else {
                return false;
            };
            let params: &signature::RsaParameters = match parsed.alg {
                Alg::Rs256 => &signature::RSA_PKCS1_2048_8192_SHA256,
                Alg::Rs384 => &signature::RSA_PKCS1_2048_8192_SHA384,
                Alg::Rs512 => &signature::RSA_PKCS1_2048_8192_SHA512,
                Alg::Ps256 => &signature::RSA_PSS_2048_8192_SHA256,
                Alg::Ps384 => &signature::RSA_PSS_2048_8192_SHA384,
                _ => &signature::RSA_PSS_2048_8192_SHA512,
            };
            RsaPublicKeyComponents { n: &n, e: &e }
                .verify(params, msg, sig)
                .is_ok()
        }
        Alg::Es256 | Alg::Es384 => {
            let (Some(x), Some(y)) = (field(&key.x), field(&key.y)) else {
                return false;
            };
            let (len, algo): (usize, &signature::EcdsaVerificationAlgorithm) =
                if parsed.alg == Alg::Es256 {
                    (32, &signature::ECDSA_P256_SHA256_FIXED)
                } else {
                    (48, &signature::ECDSA_P384_SHA384_FIXED)
                };
            if x.len() != len || y.len() != len {
                return false;
            }
            let mut point = Vec::with_capacity(1 + 2 * len);
            point.push(0x04);
            point.extend_from_slice(&x);
            point.extend_from_slice(&y);
            UnparsedPublicKey::new(algo, point).verify(msg, sig).is_ok()
        }
        Alg::EdDsa => {
            let Some(x) = field(&key.x) else {
                return false;
            };
            UnparsedPublicKey::new(&signature::ED25519, x)
                .verify(msg, sig)
                .is_ok()
        }
    }
}

/// What the claims must say.
#[derive(Debug, Clone)]
pub struct Expect<'a> {
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub nonce: &'a str,
    /// Seconds since the epoch.
    pub now: i64,
}

/// The claims of a verified token that sign-in uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub subject: String,
    pub email: Option<String>,
    /// `email_verified` is exactly `true` (a boolean).
    pub email_verified: bool,
    pub name: Option<String>,
    pub preferred_username: Option<String>,
    /// Group names from the configured claim.
    pub groups: Vec<String>,
}

fn num(claims: &Map<String, Value>, name: &str) -> Result<Option<i64>, TokenError> {
    match claims.get(name) {
        None => Ok(None),
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_f64().map(|f| f as i64))
            .map(Some)
            .ok_or_else(|| err("malformed", format!("the {name} claim is not a number"))),
    }
}

fn text(claims: &Map<String, Value>, name: &str) -> Option<String> {
    claims
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Checks iss, aud (and azp), exp, iat, nbf, nonce and sub (OpenID Connect
/// Core 3.1.3.7) and extracts the identity.
pub fn check_claims(
    claims: &Map<String, Value>,
    want: &Expect<'_>,
    groups_claim: &str,
) -> Result<Identity, TokenError> {
    let iss = claims.get("iss").and_then(Value::as_str).unwrap_or("");
    if iss != want.issuer {
        return Err(err(
            "wrong_issuer",
            format!("the token was issued by {iss:?}, not {:?}", want.issuer),
        ));
    }
    let audiences: Vec<&str> = match claims.get("aud") {
        Some(Value::String(a)) => vec![a.as_str()],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !audiences.contains(&want.client_id) {
        return Err(err(
            "wrong_audience",
            "the token is not meant for this client",
        ));
    }
    let azp = claims.get("azp").and_then(Value::as_str);
    if audiences.len() > 1 && azp.is_none() {
        return Err(err(
            "wrong_audience",
            "the token has several audiences but no authorized party (azp)",
        ));
    }
    if azp.is_some_and(|a| a != want.client_id) {
        return Err(err(
            "wrong_audience",
            "the token was issued to another client (azp)",
        ));
    }
    let exp = num(claims, "exp")?.ok_or_else(|| err("malformed", "the token has no exp"))?;
    if exp.saturating_add(LEEWAY_SECS) <= want.now {
        return Err(err("expired", "the token has expired"));
    }
    let iat = num(claims, "iat")?.ok_or_else(|| err("malformed", "the token has no iat"))?;
    if iat > want.now.saturating_add(LEEWAY_SECS) {
        return Err(err("not_yet_valid", "the token was issued in the future"));
    }
    if iat.saturating_add(MAX_AGE_SECS + LEEWAY_SECS) < want.now {
        return Err(err("expired", "the token was issued too long ago"));
    }
    if let Some(nbf) = num(claims, "nbf")?
        && nbf > want.now.saturating_add(LEEWAY_SECS)
    {
        return Err(err("not_yet_valid", "the token is not valid yet"));
    }
    let nonce = claims.get("nonce").and_then(Value::as_str).unwrap_or("");
    if nonce.is_empty() || !ring_eq(nonce.as_bytes(), want.nonce.as_bytes()) {
        return Err(err(
            "wrong_nonce",
            "the token's nonce does not match this sign-in",
        ));
    }
    let subject = claims
        .get("sub")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 255)
        .ok_or_else(|| err("malformed", "the token has no usable subject"))?
        .to_owned();
    let groups = match claims.get(groups_claim) {
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(g)) => vec![g.clone()],
        _ => Vec::new(),
    };
    Ok(Identity {
        subject,
        email: text(claims, "email"),
        email_verified: claims.get("email_verified") == Some(&Value::Bool(true)),
        name: text(claims, "name"),
        preferred_username: text(claims, "preferred_username"),
        groups,
    })
}

/// Constant-time comparison.
fn ring_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::json;

    fn enc(v: &Value) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap())
    }

    fn es256() -> (EcdsaKeyPair, Jwk) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let pubkey = kp.public_key().as_ref();
        let jwk = Jwk {
            kty: "EC".into(),
            kid: Some("k1".into()),
            use_: Some("sig".into()),
            alg: None,
            n: None,
            e: None,
            crv: Some("P-256".into()),
            x: Some(URL_SAFE_NO_PAD.encode(&pubkey[1..33])),
            y: Some(URL_SAFE_NO_PAD.encode(&pubkey[33..65])),
        };
        (kp, jwk)
    }

    fn sign(kp: &EcdsaKeyPair, header: &Value, claims: &Value) -> String {
        let input = format!("{}.{}", enc(header), enc(claims));
        let sig = kp.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    fn claims(now: i64) -> Value {
        json!({"iss": "https://id.example", "aud": "mh", "sub": "u1", "exp": now + 300,
               "iat": now, "nonce": "n0", "email": "a@example.com", "email_verified": true,
               "groups": ["family"]})
    }

    fn want(now: i64) -> Expect<'static> {
        Expect {
            issuer: "https://id.example",
            client_id: "mh",
            nonce: "n0",
            now,
        }
    }

    #[test]
    fn es256_round_trip_and_tampering() {
        let (kp, jwk) = es256();
        let now = 1_800_000_000;
        let token = sign(&kp, &json!({"alg": "ES256", "kid": "k1"}), &claims(now));
        let p = parse(&token).unwrap();
        assert!(verify_with(&p, &jwk));
        let id = check_claims(&p.claims, &want(now), "groups").unwrap();
        assert_eq!(id.subject, "u1");
        assert!(id.email_verified);
        assert_eq!(id.groups, vec!["family".to_owned()]);
        // A changed claim breaks the signature.
        let mut parts: Vec<&str> = token.split('.').collect();
        let forged = enc(&json!({"sub": "admin"}));
        parts[1] = &forged;
        let p = parse(&parts.join(".")).unwrap();
        assert!(!verify_with(&p, &jwk));
    }

    #[test]
    fn none_and_hmac_are_refused() {
        let now = 1_800_000_000;
        for alg in ["none", "HS256", "HS512", "", "RS1"] {
            let token = format!("{}.{}.", enc(&json!({"alg": alg})), enc(&claims(now)));
            assert_eq!(parse(&token).unwrap_err().code, "alg_not_allowed", "{alg}");
        }
        // An oct key never becomes a candidate.
        let jwks = Jwks::parse(br#"{"keys":[{"kty":"oct","k":"c2VjcmV0","kid":"k1"}]}"#).unwrap();
        assert!(jwks.candidates(Alg::Rs256, Some("k1")).is_empty());
    }

    #[test]
    fn key_selection() {
        let (_, mut jwk) = es256();
        jwk.kid = Some("a".into());
        let jwks = Jwks {
            keys: vec![jwk.clone()],
        };
        assert_eq!(jwks.candidates(Alg::Es256, Some("a")).len(), 1);
        assert!(jwks.candidates(Alg::Es256, Some("b")).is_empty());
        assert!(jwks.candidates(Alg::Es384, Some("a")).is_empty());
        assert!(jwks.candidates(Alg::Rs256, None).is_empty());
        jwk.use_ = Some("enc".into());
        assert!(
            Jwks {
                keys: vec![jwk.clone()]
            }
            .candidates(Alg::Es256, None)
            .is_empty()
        );
        jwk.use_ = None;
        jwk.alg = Some("ES384".into());
        assert!(
            Jwks { keys: vec![jwk] }
                .candidates(Alg::Es256, None)
                .is_empty()
        );
    }

    #[test]
    fn claim_checks() {
        let now = 1_800_000_000;
        let check = |c: Value| check_claims(c.as_object().unwrap(), &want(now), "groups");
        let code = |c: Value| check(c).unwrap_err().code;
        let mut c = claims(now);
        c["iss"] = json!("https://evil.example");
        assert_eq!(code(c), "wrong_issuer");
        let mut c = claims(now);
        c["aud"] = json!("other");
        assert_eq!(code(c), "wrong_audience");
        let mut c = claims(now);
        c["aud"] = json!(["mh", "other"]);
        assert_eq!(
            code(c.clone()),
            "wrong_audience",
            "several audiences need azp"
        );
        c["azp"] = json!("mh");
        assert!(check(c.clone()).is_ok());
        c["azp"] = json!("other");
        assert_eq!(code(c), "wrong_audience");
        let mut c = claims(now);
        c["exp"] = json!(now - LEEWAY_SECS - 1);
        assert_eq!(code(c), "expired");
        let mut c = claims(now);
        c["exp"] = json!(now - 10);
        assert!(check(c).is_ok(), "within the leeway");
        // Extreme values do not overflow.
        let mut c = claims(now);
        c["exp"] = json!(i64::MAX);
        c["iat"] = json!(i64::MAX);
        assert_eq!(code(c), "not_yet_valid");
        let mut c = claims(now);
        c["nbf"] = json!(i64::MIN);
        c["iat"] = json!(i64::MIN);
        assert_eq!(code(c), "expired");
        let mut c = claims(now);
        c["iat"] = json!(now + 600);
        assert_eq!(code(c), "not_yet_valid");
        let mut c = claims(now);
        c["iat"] = json!(now - 3600);
        assert_eq!(code(c), "expired");
        let mut c = claims(now);
        c["nbf"] = json!(now + 600);
        assert_eq!(code(c), "not_yet_valid");
        let mut c = claims(now);
        c["nonce"] = json!("other");
        assert_eq!(code(c), "wrong_nonce");
        let mut c = claims(now);
        c.as_object_mut().unwrap().remove("nonce");
        assert_eq!(code(c), "wrong_nonce");
        let mut c = claims(now);
        c["sub"] = json!("");
        assert_eq!(code(c), "malformed");
        let mut c = claims(now);
        c["email_verified"] = json!("true");
        assert!(!check(c).unwrap().email_verified, "only a JSON true counts");
    }
}
