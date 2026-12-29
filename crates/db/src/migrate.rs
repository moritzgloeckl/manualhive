//! Embedded, versioned schema migrations.
//!
//! Migrations are SQL files compiled into the binary, applied in order, each in
//! its own `BEGIN IMMEDIATE` transaction together with its row in
//! `schema_migrations`. Applied migrations must never be edited; schema changes
//! always add a new file. Re-running is a no-op. A database written by a newer
//! build (higher version than known here) is refused rather than touched.

use rusqlite::{Connection, TransactionBehavior};

use crate::{DbError, NOW_MS, Result};

/// One schema migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
    /// Code run after `sql`, in the same transaction.
    pub post: Option<fn(&Connection) -> Result<()>>,
}

/// All migrations, in version order (versions are 1..=n without gaps).
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial",
        sql: include_str!("../migrations/0001_initial.sql"),
        post: None,
    },
    Migration {
        version: 2,
        name: "search_queue",
        sql: include_str!("../migrations/0002_search_queue.sql"),
        post: None,
    },
    Migration {
        version: 3,
        name: "label_pin_fallback",
        sql: include_str!("../migrations/0003_label_pin_fallback.sql"),
        post: None,
    },
    Migration {
        version: 4,
        name: "clean_page_text",
        sql: include_str!("../migrations/0004_clean_page_text.sql"),
        post: None,
    },
    Migration {
        version: 5,
        name: "device_icon",
        sql: include_str!("../migrations/0005_device_icon.sql"),
        post: None,
    },
    Migration {
        version: 6,
        name: "code_cards",
        sql: include_str!("../migrations/0006_code_cards.sql"),
        post: None,
    },
    Migration {
        version: 7,
        name: "synonyms_language",
        sql: include_str!("../migrations/0007_synonyms_language.sql"),
        post: None,
    },
    Migration {
        version: 8,
        name: "warranty_consumables",
        sql: include_str!("../migrations/0008_warranty_consumables.sql"),
        post: None,
    },
    Migration {
        version: 9,
        name: "maintenance",
        sql: include_str!("../migrations/0009_maintenance.sql"),
        post: None,
    },
    Migration {
        version: 10,
        name: "notifications",
        sql: include_str!("../migrations/0010_notifications.sql"),
        post: None,
    },
    Migration {
        version: 11,
        name: "import_sources",
        sql: include_str!("../migrations/0011_import_sources.sql"),
        post: None,
    },
    Migration {
        version: 12,
        name: "link_documents",
        sql: include_str!("../migrations/0012_link_documents.sql"),
        post: None,
    },
    Migration {
        version: 13,
        name: "nameplates",
        sql: include_str!("../migrations/0013_nameplates.sql"),
        post: None,
    },
    Migration {
        version: 14,
        name: "finder",
        sql: include_str!("../migrations/0014_finder.sql"),
        post: None,
    },
    Migration {
        version: 15,
        name: "source_watch",
        sql: include_str!("../migrations/0015_source_watch.sql"),
        post: None,
    },
    Migration {
        version: 16,
        name: "sign_in",
        sql: include_str!("../migrations/0016_sign_in.sql"),
        post: None,
    },
    Migration {
        version: 17,
        name: "integrations",
        sql: include_str!("../migrations/0017_integrations.sql"),
        post: Some(widen_document_checks),
    },
    Migration {
        version: 18,
        name: "home_assistant",
        sql: include_str!("../migrations/0018_home_assistant.sql"),
        post: None,
    },
    Migration {
        version: 19,
        name: "ai",
        sql: include_str!("../migrations/0019_ai.sql"),
        post: None,
    },
    Migration {
        version: 20,
        name: "embeddings",
        sql: include_str!("../migrations/0020_embeddings.sql"),
        post: Some(widen_ai_usage_operations),
    },
    Migration {
        version: 21,
        name: "ai_text",
        sql: include_str!("../migrations/0021_ai_text.sql"),
        post: Some(widen_ai_chunk_kinds),
    },
    Migration {
        version: 22,
        name: "ai_figures",
        sql: include_str!("../migrations/0022_ai_figures.sql"),
        post: None,
    },
    Migration {
        version: 23,
        name: "ai_answers",
        sql: include_str!("../migrations/0023_ai_answers.sql"),
        post: None,
    },
    Migration {
        version: 24,
        name: "ai_suggestions",
        sql: include_str!("../migrations/0024_ai_suggestions.sql"),
        post: None,
    },
    Migration {
        version: 25,
        name: "cheat_sheets",
        sql: include_str!("../migrations/0025_cheat_sheets.sql"),
        post: None,
    },
    Migration {
        version: 26,
        name: "ai_usage_carry",
        sql: include_str!("../migrations/0026_ai_usage_carry.sql"),
        post: None,
    },
    Migration {
        version: 27,
        name: "ai_answers_carry",
        sql: include_str!("../migrations/0027_ai_answers_carry.sql"),
        post: None,
    },
    Migration {
        version: 28,
        name: "ai_never_read",
        sql: include_str!("../migrations/0028_ai_never_read.sql"),
        post: None,
    },
    Migration {
        version: 29,
        name: "ai_never_read_guard",
        sql: include_str!("../migrations/0029_ai_never_read_guard.sql"),
        post: None,
    },
    Migration {
        version: 30,
        name: "ai_retype",
        sql: include_str!("../migrations/0030_ai_retype.sql"),
        post: None,
    },
    Migration {
        version: 31,
        name: "api_token_scope",
        sql: include_str!("../migrations/0031_api_token_scope.sql"),
        post: None,
    },
    Migration {
        version: 32,
        name: "space_members",
        sql: include_str!("../migrations/0032_space_members.sql"),
        post: None,
    },
    Migration {
        version: 33,
        name: "space_member_roles",
        sql: include_str!("../migrations/0033_space_member_roles.sql"),
        post: None,
    },
    Migration {
        version: 34,
        name: "link_url_per_space",
        sql: include_str!("../migrations/0034_link_url_per_space.sql"),
        post: None,
    },
    Migration {
        version: 35,
        name: "share_links",
        sql: include_str!("../migrations/0035_share_links.sql"),
        post: None,
    },
    Migration {
        version: 36,
        name: "technician_pass",
        sql: include_str!("../migrations/0036_technician_pass.sql"),
        post: None,
    },
    Migration {
        version: 37,
        name: "annotations",
        sql: include_str!("../migrations/0037_annotations.sql"),
        post: None,
    },
    Migration {
        version: 38,
        name: "annotation_editor",
        sql: include_str!("../migrations/0038_annotation_editor.sql"),
        post: None,
    },
    Migration {
        version: 39,
        name: "never_reused_ids",
        sql: include_str!("../migrations/0039_never_reused_ids.sql"),
        post: None,
    },
    Migration {
        version: 40,
        name: "recalls",
        sql: include_str!("../migrations/0040_recalls.sql"),
        post: None,
    },
    Migration {
        version: 41,
        name: "code_card_source_code",
        sql: include_str!("../migrations/0041_code_card_source_code.sql"),
        post: None,
    },
];

/// Replaces `from` with `to` in the stored `CREATE TABLE` statement of
/// `table`, which must contain it exactly once.
///
/// This is SQLite's documented procedure for schema changes that do not
/// touch the stored data (<https://www.sqlite.org/lang_altertable.html>,
/// "making other kinds of table schema changes"): only used to *widen* a
/// CHECK constraint (every existing row still passes), on a table that is
/// referenced by too many others to be rebuilt. The schema cookie is bumped
/// so every connection reloads the schema.
fn rewrite_table_sql(conn: &Connection, table: &str, edits: &[(&str, &str)]) -> Result<()> {
    let mut sql: String = conn.query_row(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get(0),
    )?;
    for (from, to) in edits {
        if sql.matches(from).count() != 1 {
            return Err(DbError::Invalid(format!(
                "cannot widen a constraint of {table}: {from:?} not found exactly once"
            )));
        }
        sql = sql.replacen(from, to, 1);
    }
    let version: i64 = conn.query_row("PRAGMA schema_version", [], |r| r.get(0))?;
    conn.execute_batch("PRAGMA writable_schema = ON")?;
    let res = conn
        .execute(
            "UPDATE sqlite_schema SET sql = ?2 WHERE type = 'table' AND name = ?1",
            (table, &sql),
        )
        .and_then(|_| conn.pragma_update(None, "schema_version", version + 1));
    conn.execute_batch("PRAGMA writable_schema = OFF")?;
    res?;
    Ok(())
}

/// Migration 17: documents may be Paperless links (`kind = 'paperless'`)
/// and come from the Paperless and Homebox imports (`import_source`).
fn widen_document_checks(conn: &Connection) -> Result<()> {
    rewrite_table_sql(
        conn,
        "documents",
        &[
            (
                "CHECK (kind IN ('file', 'link'))",
                "CHECK (kind IN ('file', 'link', 'paperless'))",
            ),
            (
                "CHECK (import_source IS NULL OR import_source IN ('watch', 'email'))",
                "CHECK (import_source IS NULL OR import_source IN ('watch', 'email', 'paperless', 'homebox'))",
            ),
        ],
    )?;
    // The rewritten schema must parse and hold.
    let ok: String = conn.query_row("PRAGMA quick_check(documents)", [], |r| r.get(0))?;
    if ok != "ok" {
        return Err(DbError::Invalid(format!("schema check failed: {ok}")));
    }
    Ok(())
}

/// Migration 20: the AI usage ledger also records reranker calls
/// (`operation = 'rerank'`).
fn widen_ai_usage_operations(conn: &Connection) -> Result<()> {
    rewrite_table_sql(
        conn,
        "ai_usage",
        &[(
            "CHECK (operation IN ('chat', 'vision', 'embed', 'models'))",
            "CHECK (operation IN ('chat', 'vision', 'embed', 'models', 'rerank'))",
        )],
    )?;
    let ok: String = conn.query_row("PRAGMA quick_check(ai_usage)", [], |r| r.get(0))?;
    if ok != "ok" {
        return Err(DbError::Invalid(format!("schema check failed: {ok}")));
    }
    Ok(())
}

/// Migration 21: meaning-search chunks are also made from AI text
/// (`kind = 'ai'`).
fn widen_ai_chunk_kinds(conn: &Connection) -> Result<()> {
    rewrite_table_sql(
        conn,
        "ai_chunks",
        &[("CHECK (kind IN ('page'))", "CHECK (kind IN ('page', 'ai'))")],
    )?;
    let ok: String = conn.query_row("PRAGMA quick_check(ai_chunks)", [], |r| r.get(0))?;
    if ok != "ok" {
        return Err(DbError::Invalid(format!("schema check failed: {ok}")));
    }
    Ok(())
}

/// The schema version this build produces.
pub fn latest_version() -> i64 {
    MIGRATIONS.last().map_or(0, |m| m.version)
}

/// The schema version of the database (0 for a fresh database).
pub fn current_version(conn: &Connection) -> Result<i64> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(0);
    }
    Ok(conn.query_row(
        "SELECT ifnull(max(version), 0) FROM schema_migrations",
        [],
        |r| r.get(0),
    )?)
}

/// Applies all pending migrations; returns the versions applied (empty when the
/// database was already current).
pub fn run(conn: &mut Connection) -> Result<Vec<i64>> {
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version     INTEGER PRIMARY KEY,
             name        TEXT    NOT NULL,
             applied_at  INTEGER NOT NULL DEFAULT ({NOW_MS})
         );"
    ))?;
    let current = current_version(conn)?;
    if current > latest_version() {
        return Err(DbError::SchemaTooNew {
            found: current,
            supported: latest_version(),
        });
    }
    let mut applied = Vec::new();
    for m in MIGRATIONS {
        // Re-check inside the write lock so concurrent openers cannot apply a
        // migration twice.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if m.version <= current_version(&tx)? {
            continue;
        }
        tx.execute_batch(m.sql)?;
        if let Some(post) = m.post {
            post(&tx)?;
        }
        tx.execute(
            "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
            (m.version, m.name),
        )?;
        tx.pragma_update(None, "user_version", m.version)?;
        tx.commit()?;
        applied.push(m.version);
    }
    // Not a schema change: stored page text cleaned with older rules is
    // cleaned again (once per rules version).
    crate::pages::clean_stored(conn)?;
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_contiguous() {
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(m.version, i as i64 + 1, "migration {} out of order", m.name);
        }
    }

    #[test]
    fn widened_checks_hold_and_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
            run(&mut conn).unwrap();
            conn.execute(
                "INSERT INTO documents (space_id, sha256, size, mime, original_filename, kind,
                     import_source)
                 VALUES (1, ?1, 0, 'application/pdf', 'x.pdf', 'paperless', 'homebox')",
                [&"a".repeat(64)],
            )
            .unwrap();
            assert!(
                conn.execute(
                    "INSERT INTO documents (space_id, sha256, size, mime, original_filename, kind)
                     VALUES (1, ?1, 0, 'application/pdf', 'x.pdf', 'other')",
                    [&"b".repeat(64)],
                )
                .is_err(),
                "the constraint still refuses unknown kinds"
            );
            assert!(
                conn.execute(
                    "INSERT INTO documents (space_id, sha256, size, mime, original_filename,
                         import_source)
                     VALUES (1, ?1, 0, 'application/pdf', 'x.pdf', 'share')",
                    [&"c".repeat(64)],
                )
                .is_err()
            );
        }
        let mut conn = Connection::open(&path).unwrap();
        assert!(run(&mut conn).unwrap().is_empty());
        let ok: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM documents WHERE kind = 'paperless'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }
}
