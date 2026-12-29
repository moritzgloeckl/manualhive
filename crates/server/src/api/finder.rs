//! The manual finder: `POST /api/finder/search` runs the finder
//! chain ([`crate::finder`]), `POST /api/finder/cover` reads brand and model
//! from a photo of a paper manual's cover (smart drawer purge) and
//! `GET/PUT /api/settings/finder` hold its settings (admins; the EPREL key
//! and the Manual Beagle token are write-only). Downloads go through
//! `POST /api/import/url` with `found_by`.

use axum::Json;
use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::StatusCode;
use manualhive_db::finder::{self, Adapter, BEAGLE_TOKEN, EPREL_KEY, FinderSettings};
use manualhive_db::{brands, outbound};
use serde::{Deserialize, Serialize};

use super::nameplates::{multipart_error, read_field};
use super::{ApiError, ApiJson, db};
use crate::AppState;
use crate::auth::{AdminUser, EditorUser};
use crate::finder::{self as chain, Found, Query};

/// Longest text accepted for a scanned code, brand or model.
const MAX_FIELD: usize = 2000;
/// OCR text returned with a cover reading (characters).
const MAX_COVER_TEXT: usize = 2000;
/// Time for one tesseract run on a cover.
const COVER_OCR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub brand: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

fn field(v: Option<String>, name: &str) -> Result<Option<String>, ApiError> {
    let v = v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if v.as_ref().is_some_and(|s| s.len() > MAX_FIELD) {
        return Err(ApiError::bad_request(format!(
            "{name} is longer than {MAX_FIELD} characters"
        )));
    }
    Ok(v)
}

/// Loads what a search needs; 403 `feature_disabled` when the `finder`
/// switch is off.
pub(crate) async fn context(state: &AppState, user_id: i64) -> Result<chain::Context, ApiError> {
    let database = state.db.clone();
    db(state, move |conn| {
        if !outbound::feature_enabled(conn, outbound::FINDER)? {
            return Err(ApiError::forbidden_code(
                "feature_disabled",
                "The manual finder is switched off (outbound feature finder)",
            ));
        }
        Ok(chain::Context {
            db: database,
            user_id: Some(user_id),
            settings: finder::get(conn)?,
            allow_private: outbound::allow_private(conn)?,
            languages: manualhive_db::settings::get::<Vec<String>>(
                conn,
                manualhive_db::settings::LANGUAGES,
            )?
            .unwrap_or_else(|| vec!["en".into()]),
            allow_aggregators: outbound::allow_aggregators(conn)?,
            eprel_key: finder::secret(conn, EPREL_KEY)?,
            beagle_token: finder::secret(conn, BEAGLE_TOKEN)?,
            check: crate::fetch::check_ip,
            timeout: chain::REQUEST_TIMEOUT,
        })
    })
    .await
}

/// `POST /api/finder/search` `{code?, brand?, model?}` (editors): asks every
/// configured finder backend. 403 `feature_disabled` when the `finder`
/// switch is off; 400 without a code and a model; 503 `busy` while the
/// import slots are taken.
pub async fn search(
    user: EditorUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<SearchInput>,
) -> Result<Json<Found>, ApiError> {
    let q = Query {
        code: field(input.code, "code")?,
        brand: field(input.brand, "brand")?,
        model: field(input.model, "model")?,
    };
    if q.code.is_none() && q.model.is_none() {
        return Err(ApiError::bad_request(
            "scan a code or enter a model number to search",
        ));
    }
    let ctx = context(&state, user.user.id).await?;
    let _permit = state
        .import_permits
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "other downloads are running; try again shortly",
            )
            .with_retry_after(std::time::Duration::from_secs(5))
        })?;
    let found = chain::search(&ctx, &q).await;
    tracing::info!(
        by = %user.user.username,
        candidates = found.candidates.len(),
        "manual finder searched"
    );
    Ok(Json(found))
}

/// What a cover photo said.
#[derive(Debug, Serialize)]
pub struct CoverReading {
    pub brand: Option<String>,
    pub model: Option<String>,
    pub device_type: Option<String>,
    /// The OCR text (shortened).
    pub text: String,
    /// Whether tesseract is installed (without it brand and model are
    /// typed in).
    pub ocr_available: bool,
}

/// `POST /api/finder/cover` (multipart, one photo field; editors): OCR of a
/// paper manual's cover → brand, model and device type. Nothing is stored.
pub async fn cover(
    _user: EditorUser,
    State(state): State<AppState>,
    req: Request,
) -> Result<Json<CoverReading>, ApiError> {
    let mut form = Multipart::from_request(req, &state)
        .await
        .map_err(|e| ApiError::new(e.status(), "invalid", e.body_text()))?;
    let mut raw = None;
    while let Some(mut f) = form.next_field().await.map_err(multipart_error)? {
        if f.file_name().is_none() {
            continue;
        }
        let Some(bytes) = read_field(&mut f).await? else {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "a cover photo can be at most 25 MiB",
            ));
        };
        raw = Some(bytes);
        break;
    }
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return Err(ApiError::bad_request(
            "no photo in the request (send one multipart file field)",
        ));
    };
    let Some(tess) = manualhive_ingest::ocr::tesseract() else {
        return Ok(Json(CoverReading {
            brand: None,
            model: None,
            device_type: None,
            text: String::new(),
            ocr_available: false,
        }));
    };
    let (langs, brand_names) = db(&state, |conn| {
        let mut wanted = manualhive_ingest::lang::Languages::load(conn)
            .map_err(ApiError::internal)?
            .tesseract_codes();
        if !wanted.contains(&"eng") {
            wanted.push("eng");
        }
        let names: Vec<String> = brands::list(conn)?.into_iter().map(|b| b.name).collect();
        Ok((wanted, names))
    })
    .await?;
    let Some(langs) = tess.lang_arg(&langs) else {
        return Ok(Json(CoverReading {
            brand: None,
            model: None,
            device_type: None,
            text: String::new(),
            ocr_available: false,
        }));
    };
    // One photo is decoded at a time (memory bound), and the
    // permit is held through OCR so covers never run tesseract in parallel.
    let permit = state
        .photo_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(ApiError::internal)?;
    let reading = tokio::task::spawn_blocking(move || {
        let photo = manualhive_ingest::nameplate::normalize_photo(&raw)?;
        drop(raw);
        let extra: Vec<&str> = brand_names.iter().map(String::as_str).collect();
        let r = manualhive_ingest::nameplate::read_cover(
            tess,
            &photo.jpeg,
            &langs,
            &extra,
            COVER_OCR_TIMEOUT,
            &|| false,
        );
        drop(permit);
        r
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(|e| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unprocessable",
            e.to_string(),
        )
    })?;
    Ok(Json(CoverReading {
        brand: reading.fields.brand,
        model: reading.fields.model,
        device_type: reading.fields.device_type,
        text: reading.text.chars().take(MAX_COVER_TEXT).collect(),
        ocr_available: true,
    }))
}

// ---------------------------------------------------------- settings --

#[derive(Debug, Serialize)]
pub struct SettingsView {
    #[serde(flatten)]
    pub settings: FinderSettings,
    /// Whether an EPREL API key is stored (the key itself is never shown).
    pub eprel_key_set: bool,
    /// Whether a Manual Beagle token is stored.
    pub manual_beagle_token_set: bool,
}

fn view(conn: &manualhive_db::rusqlite::Connection) -> Result<SettingsView, ApiError> {
    Ok(SettingsView {
        settings: finder::get(conn)?,
        eprel_key_set: finder::secret(conn, EPREL_KEY)?.is_some(),
        manual_beagle_token_set: finder::secret(conn, BEAGLE_TOKEN)?.is_some(),
    })
}

/// `GET /api/settings/finder` (admins).
pub async fn get_settings(
    _: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<SettingsView>, ApiError> {
    Ok(Json(db(&state, |conn| view(conn)).await?))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsInput {
    pub gs1_resolver: Option<String>,
    pub adapters: Option<Vec<Adapter>>,
    /// `""` removes the server.
    pub manual_beagle_url: Option<String>,
    pub eprel_url: Option<String>,
    /// Write-only: absent keeps, `""` removes, a value replaces.
    pub eprel_key: Option<String>,
    pub manual_beagle_token: Option<String>,
}

/// An admin-entered base URL: http(s), a host, no credentials, no query.
pub(crate) fn base_url(raw: &str, what: &str) -> Result<String, ApiError> {
    let bad = || ApiError::bad_request(format!("{what} must be an http:// or https:// address"));
    let url = url::Url::parse(raw.trim()).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(bad());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn origin(raw: &str) -> Option<String> {
    url::Url::parse(raw)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

/// `PUT /api/settings/finder` (admins). Changing the Manual Beagle or EPREL
/// address while a token/key is stored needs it re-entered (400), so a
/// stored secret never goes to a new host unnoticed.
pub async fn put_settings(
    user: AdminUser,
    State(state): State<AppState>,
    ApiJson(input): ApiJson<SettingsInput>,
) -> Result<Json<SettingsView>, ApiError> {
    let mut changes = input;
    if let Some(r) = changes.gs1_resolver.take() {
        changes.gs1_resolver = Some(base_url(&r, "The GS1 resolver")?);
    }
    if let Some(r) = changes.eprel_url.take() {
        changes.eprel_url = Some(base_url(&r, "The EPREL address")?);
    }
    if let Some(r) = changes.manual_beagle_url.take() {
        changes.manual_beagle_url = Some(if r.trim().is_empty() {
            String::new()
        } else {
            base_url(&r, "The Manual Beagle address")?
        });
    }
    if let Some(list) = &changes.adapters {
        if list.len() > finder::MAX_ADAPTERS {
            return Err(ApiError::bad_request(format!(
                "at most {} brand adapters",
                finder::MAX_ADAPTERS
            )));
        }
        for a in list {
            chain::validate_adapter(a).map_err(ApiError::bad_request)?;
        }
    }
    for (name, v) in [
        ("eprel_key", &changes.eprel_key),
        ("manual_beagle_token", &changes.manual_beagle_token),
    ] {
        if v.as_ref()
            .is_some_and(|s| s.len() > 500 || s.chars().any(char::is_control))
        {
            return Err(ApiError::bad_request(format!("{name} is not a valid key")));
        }
    }
    let by = user.user.username.clone();
    let out = db(&state, move |conn| {
        let tx = conn.transaction()?;
        let mut s = finder::get(&tx)?;
        if let Some(r) = changes.gs1_resolver {
            s.gs1_resolver = r;
        }
        if let Some(a) = changes.adapters {
            s.adapters = a;
        }
        if let Some(b) = changes.manual_beagle_url {
            let new = (!b.is_empty()).then_some(b);
            let moved =
                new.as_deref().and_then(origin) != s.manual_beagle_url.as_deref().and_then(origin);
            if moved
                && finder::secret(&tx, BEAGLE_TOKEN)?.is_some()
                && changes.manual_beagle_token.is_none()
            {
                return Err(ApiError::bad_request(
                    "enter the Manual Beagle token again when changing its address \
                     (or send an empty token to remove it)",
                ));
            }
            s.manual_beagle_url = new;
        }
        if let Some(e) = changes.eprel_url {
            if origin(&e) != origin(&s.eprel_url)
                && finder::secret(&tx, EPREL_KEY)?.is_some()
                && changes.eprel_key.is_none()
            {
                return Err(ApiError::bad_request(
                    "enter the EPREL API key again when changing the EPREL address \
                     (or send an empty key to remove it)",
                ));
            }
            s.eprel_url = e;
        }
        finder::set(&tx, &s)?;
        if let Some(k) = changes.eprel_key.as_deref() {
            finder::set_secret(&tx, EPREL_KEY, Some(k))?;
        }
        if let Some(t) = changes.manual_beagle_token.as_deref() {
            finder::set_secret(&tx, BEAGLE_TOKEN, Some(t))?;
        }
        let v = view(&tx)?;
        tx.commit()?;
        Ok(v)
    })
    .await?;
    tracing::info!(by = %by, "finder settings changed");
    Ok(Json(out))
}
