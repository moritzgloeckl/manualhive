//! Household synonym groups: words that mean the same for this
//! household (`descale` ↔ `entkalken` ↔ `détartrer`). Search expands a query
//! word with the other terms of its groups (see the search crate). A small
//! built-in set is seeded by migration 0007; users edit or delete those like
//! their own. See `migrations/0007_synonyms_language.sql`.

use rusqlite::{Connection, Row};
use serde::{Deserialize, Serialize};

use crate::{DbError, NOW_MS, Result, affected, found};

/// Most groups per household.
pub const MAX_GROUPS: i64 = 500;
/// Fewest and most terms per group.
pub const MIN_TERMS: usize = 2;
pub const MAX_TERMS: usize = 20;
/// Longest term in characters.
pub const MAX_TERM_CHARS: usize = 64;

/// A synonym group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SynonymGroup {
    pub id: i64,
    /// As entered (trimmed, inner whitespace collapsed), in order.
    pub terms: Vec<String>,
    /// Seeded with the built-in set.
    pub builtin: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A new or changed group.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SynonymInput {
    pub terms: Vec<String>,
}

const COLS: &str = "id, terms, builtin, created_at, updated_at";

fn from_row(r: &Row<'_>) -> rusqlite::Result<SynonymGroup> {
    let terms: String = r.get(1)?;
    Ok(SynonymGroup {
        id: r.get(0)?,
        // Written by this module only; a damaged value reads as no terms.
        terms: serde_json::from_str(&terms).unwrap_or_default(),
        builtin: r.get(2)?,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
    })
}

/// Validates one term: trimmed, inner whitespace collapsed, 1–64
/// characters, at least one letter, no control characters, and not shaped
/// like an error code or model number (codes are never expanded: `E24` must
/// not find `E25`).
pub fn validate_term(term: &str) -> Result<String> {
    let t = term.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        return Err(DbError::Invalid("a synonym must not be empty".into()));
    }
    if t.chars().count() > MAX_TERM_CHARS {
        return Err(DbError::Invalid(format!(
            "the synonym {t:?} is too long (at most {MAX_TERM_CHARS} characters)"
        )));
    }
    if t.chars().any(char::is_control) {
        return Err(DbError::Invalid(
            "a synonym must not contain control characters".into(),
        ));
    }
    if !t.chars().any(char::is_alphabetic) {
        return Err(DbError::Invalid(format!(
            "the synonym {t:?} must contain a letter"
        )));
    }
    let words: Vec<&str> = t.split(' ').collect();
    let code = |s: &str| manualhive_core::query_code_key(s).is_some();
    if code(&t)
        || words.iter().any(|w| code(w))
        || words
            .windows(2)
            .any(|p| code(&format!("{} {}", p[0], p[1])))
    {
        return Err(DbError::Invalid(format!(
            "{t:?} looks like an error code or model number; codes cannot have synonyms"
        )));
    }
    Ok(t)
}

/// Validates a group: 2–20 terms, duplicates (ignoring case) dropped.
pub fn validate_terms(terms: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in terms {
        let t = validate_term(t)?;
        if !out.iter().any(|o| o.to_lowercase() == t.to_lowercase()) {
            out.push(t);
        }
    }
    if out.len() < MIN_TERMS {
        return Err(DbError::Invalid(format!(
            "a synonym group needs at least {MIN_TERMS} different words"
        )));
    }
    if out.len() > MAX_TERMS {
        return Err(DbError::Invalid(format!(
            "a synonym group has at most {MAX_TERMS} words"
        )));
    }
    Ok(out)
}

pub fn list(conn: &Connection) -> Result<Vec<SynonymGroup>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLS} FROM synonym_groups ORDER BY id"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The terms of every group (what search needs), in id order.
pub fn all_terms(conn: &Connection) -> Result<Vec<Vec<String>>> {
    Ok(list(conn)?.into_iter().map(|g| g.terms).collect())
}

pub fn get(conn: &Connection, id: i64) -> Result<SynonymGroup> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM synonym_groups WHERE id = ?1"),
            [id],
            from_row,
        ),
        "synonym group",
    )
}

pub fn create(conn: &Connection, input: &SynonymInput) -> Result<SynonymGroup> {
    let terms = validate_terms(&input.terms)?;
    let count: i64 = conn.query_row("SELECT count(*) FROM synonym_groups", [], |r| r.get(0))?;
    if count >= MAX_GROUPS {
        return Err(DbError::Invalid(format!(
            "at most {MAX_GROUPS} synonym groups"
        )));
    }
    conn.execute(
        "INSERT INTO synonym_groups (terms) VALUES (?1)",
        [serde_json::to_string(&terms)?],
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn update(conn: &Connection, id: i64, input: &SynonymInput) -> Result<SynonymGroup> {
    get(conn, id)?;
    let terms = validate_terms(&input.terms)?;
    conn.execute(
        &format!("UPDATE synonym_groups SET terms = ?2, updated_at = {NOW_MS} WHERE id = ?1"),
        (id, serde_json::to_string(&terms)?),
    )?;
    get(conn, id)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    affected(
        conn.execute("DELETE FROM synonym_groups WHERE id = ?1", [id])?,
        "synonym group",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(terms: &[&str]) -> SynonymInput {
        SynonymInput {
            terms: terms.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    #[test]
    fn seeded_and_editable() {
        let conn = crate::open_in_memory().unwrap();
        let seeded = list(&conn).unwrap();
        assert!(seeded.len() >= 5);
        assert!(seeded.iter().all(|g| g.builtin && g.terms.len() >= 2));
        assert!(seeded[0].terms.contains(&"entkalken".to_owned()));

        let g = create(
            &conn,
            &input(&["  drain   pump ", "Laugenpumpe", "DRAIN PUMP"]),
        )
        .unwrap();
        assert_eq!(g.terms, ["drain pump", "Laugenpumpe"]);
        assert!(!g.builtin);
        let g = update(&conn, g.id, &input(&["drain pump", "Ablaufpumpe"])).unwrap();
        assert_eq!(g.terms[1], "Ablaufpumpe");
        delete(&conn, seeded[0].id).unwrap();
        assert!(matches!(
            delete(&conn, seeded[0].id),
            Err(DbError::NotFound(_))
        ));
        assert_eq!(all_terms(&conn).unwrap().len(), seeded.len());
    }

    #[test]
    fn validation() {
        let conn = crate::open_in_memory().unwrap();
        for bad in [
            &["descale"][..],
            &["descale", "Descale"],
            &["descale", "E24"],
            &["descale", "F-05"],
            &["descale", "Err 5"],
            &["descale", "1234"],
            &["descale", "a\u{7}b"],
            &["descale", ""],
        ] {
            assert!(
                matches!(create(&conn, &input(bad)), Err(DbError::Invalid(_))),
                "{bad:?}"
            );
        }
        let long = "x".repeat(MAX_TERM_CHARS + 1);
        assert!(create(&conn, &input(&["descale", &long])).is_err());
        let many: Vec<String> = (0..=MAX_TERMS)
            .map(|i| format!("word{}", "a".repeat(i)))
            .collect();
        assert!(create(&conn, &SynonymInput { terms: many }).is_err());
        assert!(matches!(
            update(&conn, 999, &input(&["a", "b"])),
            Err(DbError::NotFound(_))
        ));
    }
}
