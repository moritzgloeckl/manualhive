//! The Paperless-ngx REST API (token authentication,
//! `Authorization: Token <token>`):
//!
//! - `GET /api/documents/?query=…&page=…&page_size=…`: full-text search
//!   (`{count, next, previous, results: [document]}`; each document has
//!   `id`, `title`, `content`, `document_type` and `tags` as ids, `created`,
//!   `original_file_name`, `mime_type`, `page_count` and, for a query, a
//!   `__search_hit__` with `highlights`); without a query the newest added
//!   documents are listed (`ordering=-added`);
//! - `GET /api/documents/{id}/`: one document;
//! - `GET /api/document_types/` and `GET /api/tags/`: id → name, to map
//!   Paperless's types and tags to Manual Hive's document types;
//! - `GET /api/documents/{id}/download/` (`?original=true` for the file as
//!   it was added): the file.

use manualhive_core::DocType;
use serde::Serialize;
use serde_json::Value;

use super::{Ctx, Error, Server, json, text};
use crate::fetch::Fetched;

/// Documents per search page.
pub const PAGE_SIZE: u32 = 25;
/// Most document types / tags read for the name mapping.
const MAX_NAMES: u32 = 1000;
/// Characters of content shown with a search result.
const SNIPPET_CHARS: usize = 240;

fn auth(srv: &Server) -> Vec<(&'static str, String)> {
    vec![("Authorization", format!("Token {}", srv.secret))]
}

/// A Paperless document as listed.
#[derive(Debug, Clone, Serialize)]
pub struct PaperlessDocument {
    pub id: i64,
    pub title: String,
    /// `YYYY-MM-DD`
    pub created: Option<String>,
    pub document_type: Option<String>,
    pub tags: Vec<String>,
    pub original_file_name: Option<String>,
    pub mime_type: Option<String>,
    pub page_count: Option<i64>,
    /// The search hit's highlights, or the content's beginning.
    pub snippet: String,
    /// The Manual Hive document type it maps to ([`map_doc_type`]).
    pub doc_type: DocType,
    /// A Manual Hive document already made from it (link or import).
    pub in_library: Option<i64>,
    /// Whether that document is a link (else an import).
    pub linked: bool,
    #[serde(skip)]
    pub content: String,
}

/// One page of search results.
#[derive(Debug, Clone, Serialize)]
pub struct SearchPage {
    pub count: u64,
    pub page: u32,
    pub has_more: bool,
    pub results: Vec<PaperlessDocument>,
}

/// Words that map a Paperless type or tag name to a document type
/// (compared in lower case, as whole words or word starts).
const RULES: &[(DocType, &[&str])] = &[
    (
        DocType::Receipt,
        &[
            "receipt",
            "invoice",
            "bill",
            "rechnung",
            "quittung",
            "kassenbon",
            "kaufbeleg",
            "beleg",
            "facture",
            "ticket de caisse",
            "reçu",
            "factuur",
        ],
    ),
    (
        DocType::Warranty,
        &["warranty", "guarantee", "garantie", "gewährleistung"],
    ),
    (
        DocType::ServiceManual,
        &["service manual", "servicehandbuch", "repair manual"],
    ),
    (
        DocType::QuickGuide,
        &["quick start", "quick guide", "kurzanleitung", "quickstart"],
    ),
    (
        DocType::Manual,
        &[
            "manual",
            "anleitung",
            "bedienungsanleitung",
            "gebrauchsanweisung",
            "handbuch",
            "user guide",
            "instructions",
            "mode d'emploi",
            "notice",
            "handleiding",
        ],
    ),
    (
        DocType::SpecSheet,
        &[
            "datasheet",
            "data sheet",
            "spec sheet",
            "datenblatt",
            "specification",
        ],
    ),
    (
        DocType::Installation,
        &["installation", "montage", "installationsanleitung"],
    ),
    (DocType::Safety, &["safety", "sicherheit"]),
    (
        DocType::PartsDiagram,
        &["parts", "ersatzteil", "explosionszeichnung"],
    ),
];

/// Whether `word` is a whole word of `name` (a plural ending allowed:
/// "Rechnungen", "invoices").
fn rule_match(name: &str, word: &str) -> bool {
    let name = name.to_lowercase();
    name.match_indices(word).any(|(i, w)| {
        let starts = name[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let rest: String = name[i + w.len()..]
            .chars()
            .take_while(|c| c.is_alphanumeric())
            .collect();
        starts && matches!(rest.as_str(), "" | "s" | "e" | "n" | "en" | "es")
    })
}

fn map_one(name: &str) -> Option<DocType> {
    RULES
        .iter()
        .find(|(_, words)| words.iter().any(|w| rule_match(name, w)))
        .map(|(t, _)| *t)
}

/// The document type for a Paperless document type and its tags. A receipt
/// or invoice (by type *or* any tag) is always a receipt, and a warranty
/// paper a warranty, so the home network never sees them; otherwise
/// the type decides, then the first tag that maps; else `other`.
pub fn map_doc_type(document_type: Option<&str>, tags: &[String]) -> DocType {
    let names: Vec<&str> = document_type
        .into_iter()
        .chain(tags.iter().map(String::as_str))
        .collect();
    let mapped: Vec<DocType> = names.iter().filter_map(|n| map_one(n)).collect();
    for hidden in [DocType::Receipt, DocType::Warranty] {
        if mapped.contains(&hidden) {
            return hidden;
        }
    }
    document_type
        .and_then(map_one)
        .or_else(|| mapped.first().copied())
        .unwrap_or(DocType::Other)
}

/// Names by id from a paginated Paperless list (`results: [{id, name}]`).
async fn names(
    ctx: &Ctx,
    srv: &Server,
    path: &str,
) -> Result<std::collections::HashMap<i64, String>, Error> {
    let url = srv.url(path, &[("page_size", MAX_NAMES.to_string())])?;
    let v = json(ctx, srv, url, auth(srv), None).await?;
    let list = v
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Upstream(format!("unexpected answer from {path}")))?;
    Ok(list
        .iter()
        .filter_map(|i| Some((i.get("id")?.as_i64()?, text(i, "name")?)))
        .collect())
}

/// Text without HTML tags (search highlights mark hits with `<span>`).
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_document(
    v: &Value,
    types: &std::collections::HashMap<i64, String>,
    tags: &std::collections::HashMap<i64, String>,
) -> Option<PaperlessDocument> {
    let id = v.get("id")?.as_i64().filter(|i| *i > 0)?;
    let content = v
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let document_type = v
        .get("document_type")
        .and_then(Value::as_i64)
        .and_then(|t| types.get(&t).cloned());
    let tag_names: Vec<String> = v
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_i64)
                .filter_map(|t| tags.get(&t).cloned())
                .collect()
        })
        .unwrap_or_default();
    let highlights = v
        .get("__search_hit__")
        .and_then(|h| text(h, "highlights"))
        .map(|h| strip_tags(&h));
    let snippet = highlights
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| content.split_whitespace().collect::<Vec<_>>().join(" "));
    let snippet: String = snippet.chars().take(SNIPPET_CHARS).collect();
    let doc_type = map_doc_type(document_type.as_deref(), &tag_names);
    Some(PaperlessDocument {
        id,
        title: text(v, "title").unwrap_or_else(|| format!("Paperless document {id}")),
        created: super::date(v, "created_date").or_else(|| super::date(v, "created")),
        document_type,
        tags: tag_names,
        original_file_name: text(v, "original_file_name"),
        mime_type: text(v, "mime_type"),
        page_count: v.get("page_count").and_then(Value::as_i64),
        snippet,
        doc_type,
        in_library: None,
        linked: false,
        content,
    })
}

/// Searches Paperless (newest added documents for an empty query).
pub async fn search(ctx: &Ctx, srv: &Server, query: &str, page: u32) -> Result<SearchPage, Error> {
    let page = page.max(1);
    let mut q = vec![
        ("page", page.to_string()),
        ("page_size", PAGE_SIZE.to_string()),
    ];
    let query = query.trim();
    if query.is_empty() {
        q.push(("ordering", "-added".into()));
    } else {
        q.push(("query", query.to_owned()));
    }
    let url = srv.url("/api/documents/", &q)?;
    let v = json(ctx, srv, url, auth(srv), None).await?;
    let list = v
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Upstream("unexpected answer from Paperless-ngx".into()))?;
    let (types, tags) = if list.is_empty() {
        Default::default()
    } else {
        (
            names(ctx, srv, "/api/document_types/").await?,
            names(ctx, srv, "/api/tags/").await?,
        )
    };
    let results = list
        .iter()
        .filter_map(|d| parse_document(d, &types, &tags))
        .collect();
    Ok(SearchPage {
        count: v.get("count").and_then(Value::as_u64).unwrap_or(0),
        page,
        has_more: v.get("next").is_some_and(|n| !n.is_null()),
        results,
    })
}

/// One Paperless document with its content.
pub async fn document(ctx: &Ctx, srv: &Server, id: i64) -> Result<PaperlessDocument, Error> {
    let url = srv.url(&format!("/api/documents/{id}/"), &[])?;
    let v = json(ctx, srv, url, auth(srv), None).await?;
    let types = names(ctx, srv, "/api/document_types/").await?;
    let tags = names(ctx, srv, "/api/tags/").await?;
    parse_document(&v, &types, &tags)
        .filter(|d| d.id == id)
        .ok_or_else(|| Error::Upstream("unexpected answer from Paperless-ngx".into()))
}

/// Downloads a document's file: the original as added (`original`, for an
/// import) or Paperless's archived PDF when it has one (for viewing).
pub async fn download(ctx: &Ctx, srv: &Server, id: i64, original: bool) -> Result<Fetched, Error> {
    let q = if original {
        vec![("original", "true".to_owned())]
    } else {
        Vec::new()
    };
    let url = srv.url(&format!("/api/documents/{id}/download/"), &q)?;
    // The original is copied for an import (the user waits for a copy);
    // the archived file is fetched for the viewer, someone waiting, the
    // fill lock of that file held: the short request timeout.
    let timeout = if original {
        super::IMPORT_TIMEOUT
    } else {
        super::REQUEST_TIMEOUT
    };
    super::download(ctx, srv, url, &auth(srv), timeout).await
}

/// The document's page in the Paperless web app.
pub fn web_url(srv: &Server, id: i64) -> String {
    format!(
        "{}/documents/{id}/details",
        srv.base.as_str().trim_end_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_and_invoices_are_receipts() {
        let tags = |t: &[&str]| t.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(map_doc_type(Some("Invoice"), &[]), DocType::Receipt);
        assert_eq!(map_doc_type(Some("Rechnung"), &[]), DocType::Receipt);
        assert_eq!(
            map_doc_type(Some("Manual"), &tags(&["Kassenbon"])),
            DocType::Receipt,
            "a receipt tag wins over the type"
        );
        assert_eq!(map_doc_type(None, &tags(&["Garantie"])), DocType::Warranty);
        assert_eq!(
            map_doc_type(Some("Bedienungsanleitung"), &[]),
            DocType::Manual
        );
        assert_eq!(
            map_doc_type(Some("Service manual"), &[]),
            DocType::ServiceManual
        );
        assert_eq!(
            map_doc_type(Some("Letter"), &tags(&["Datenblatt"])),
            DocType::SpecSheet
        );
        assert_eq!(
            map_doc_type(Some("Letter"), &tags(&["Bonn"])),
            DocType::Other
        );
        assert_eq!(map_doc_type(Some("Rechnungen"), &[]), DocType::Receipt);
        assert_eq!(map_doc_type(Some("Invoices"), &[]), DocType::Receipt);
        assert_eq!(map_doc_type(None, &[]), DocType::Other);
        // Word starts only: "rebuild" holds "bill" but is no bill.
        assert_eq!(map_doc_type(Some("Rebuild notes"), &[]), DocType::Other);
    }

    #[test]
    fn highlights_lose_their_markup() {
        assert_eq!(
            strip_tags("Descale <span class=\"match\">every</span>\n month"),
            "Descale every month"
        );
    }
}
