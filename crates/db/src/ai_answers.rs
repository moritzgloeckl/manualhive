//! The "Ask your manuals" log (migration 0023): one row per question
//! asked, with its scope, the pages retrieved (in rank order: source `n`
//! is the page at index `n - 1`), the chat model, the verdict, the
//! sentences shown with their citations and those the post-check removed,
//! and the asker's helpful/not rating. evaluates answers from it.
//!
//! A follow-up names the answer it follows ([`NewAnswer::follow_up_of`])
//! and keeps that conversation's scope. Only the asker sees and rates
//! their own answers; admins read the whole log ([`recent`]).

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::{DbError, Json, NOW_MS, Result, affected, found};

/// Most rows kept: older ones are deleted as new ones come in.
pub const MAX_ROWS: i64 = 20_000;

/// Where an answer may look: everything, one device's documents or the
/// documents of the devices in a location (and the locations inside it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum AskScope {
    Everything,
    Device(i64),
    Location(i64),
}

impl AskScope {
    fn kind(self) -> &'static str {
        match self {
            AskScope::Everything => "everything",
            AskScope::Device(_) => "device",
            AskScope::Location(_) => "location",
        }
    }

    fn id(self) -> Option<i64> {
        match self {
            AskScope::Everything => None,
            AskScope::Device(id) | AskScope::Location(id) => Some(id),
        }
    }

    fn from_row(kind: &str, id: Option<i64>) -> AskScope {
        match (kind, id) {
            ("device", Some(id)) => AskScope::Device(id),
            ("location", Some(id)) => AskScope::Location(id),
            _ => AskScope::Everything,
        }
    }
}

/// How an answer ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Being written.
    Pending,
    /// At least one cited sentence passed the post-check.
    Answered,
    /// "Your manuals don't cover this" (with the best pages, if any).
    Refused,
    /// The best pages without a generated answer (no or too small or too
    /// slow a chat model).
    PagesOnly,
    Error,
    /// The asker stopped it (the provider call was stopped).
    Cancelled,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Pending => "pending",
            Verdict::Answered => "answered",
            Verdict::Refused => "refused",
            Verdict::PagesOnly => "pages_only",
            Verdict::Error => "error",
            Verdict::Cancelled => "cancelled",
        }
    }

    fn parse(s: &str) -> Verdict {
        match s {
            "answered" => Verdict::Answered,
            "refused" => Verdict::Refused,
            "pages_only" => Verdict::PagesOnly,
            "error" => Verdict::Error,
            "cancelled" => Verdict::Cancelled,
            _ => Verdict::Pending,
        }
    }
}

/// A page retrieved for an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerPage {
    pub document_id: i64,
    pub page_no: i64,
}

/// A sentence shown, with the sources it cites (1-based, into the pages).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerSentence {
    pub text: String,
    pub citations: Vec<usize>,
}

/// A sentence the post-check removed, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedSentence {
    pub text: String,
    pub why: String,
}

/// A logged answer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Answer {
    pub id: i64,
    pub at: i64,
    pub user_id: Option<i64>,
    pub question: String,
    pub scope: AskScope,
    pub follow_up_of: Option<i64>,
    pub pages: Vec<AnswerPage>,
    pub model: Option<String>,
    pub prompt_version: Option<i64>,
    pub verdict: Verdict,
    pub reason: Option<String>,
    pub sentences: Vec<AnswerSentence>,
    pub dropped: Vec<DroppedSentence>,
    /// `Some(true)`: helpful.
    pub helpful: Option<bool>,
    pub finished_at: Option<i64>,
}

const COLS: &str = "id, at, user_id, question, scope_kind, scope_id, follow_up_of, pages, model,
     prompt_version, verdict, reason, sentences, dropped, rating, finished_at";

fn row(r: &Row<'_>) -> rusqlite::Result<Answer> {
    let kind: String = r.get(4)?;
    let verdict: String = r.get(10)?;
    Ok(Answer {
        id: r.get(0)?,
        at: r.get(1)?,
        user_id: r.get(2)?,
        question: r.get(3)?,
        scope: AskScope::from_row(&kind, r.get(5)?),
        follow_up_of: r.get(6)?,
        pages: r.get::<_, Json<Vec<AnswerPage>>>(7)?.0,
        model: r.get(8)?,
        prompt_version: r.get(9)?,
        verdict: Verdict::parse(&verdict),
        reason: r.get(11)?,
        sentences: r.get::<_, Json<Vec<AnswerSentence>>>(12)?.0,
        dropped: r.get::<_, Json<Vec<DroppedSentence>>>(13)?.0,
        helpful: r.get::<_, Option<i64>>(14)?.map(|v| v == 1),
        finished_at: r.get(15)?,
    })
}

/// A question about to be answered.
#[derive(Debug, Clone)]
pub struct NewAnswer {
    pub user_id: Option<i64>,
    pub question: String,
    pub scope: AskScope,
    pub follow_up_of: Option<i64>,
    pub pages: Vec<AnswerPage>,
}

/// Logs a question (verdict `pending`); returns its id. Keeps at most
/// [`MAX_ROWS`] rows.
pub fn start(conn: &Connection, a: &NewAnswer) -> Result<i64> {
    conn.execute(
        "INSERT INTO ai_answers (user_id, question, scope_kind, scope_id, follow_up_of, pages)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            a.user_id,
            a.question,
            a.scope.kind(),
            a.scope.id(),
            a.follow_up_of,
            serde_json::to_string(&a.pages)?
        ],
    )?;
    let id = conn.last_insert_rowid();
    conn.execute("DELETE FROM ai_answers WHERE id <= ?1", [id - MAX_ROWS])?;
    Ok(id)
}

/// How an answer ended.
#[derive(Debug, Clone)]
pub struct Finished {
    pub verdict: Verdict,
    pub reason: Option<String>,
    pub model: Option<String>,
    pub prompt_version: Option<i64>,
    pub sentences: Vec<AnswerSentence>,
    pub dropped: Vec<DroppedSentence>,
}

/// Records how an answer ended (once: a finished answer stays as it is).
pub fn finish(conn: &Connection, id: i64, f: &Finished) -> Result<()> {
    if f.verdict == Verdict::Pending {
        return Err(DbError::Invalid(
            "an answer cannot finish as pending".into(),
        ));
    }
    let n = conn.execute(
        &format!(
            "UPDATE ai_answers SET verdict = ?2, reason = ?3, model = ?4, prompt_version = ?5,
                 sentences = ?6, dropped = ?7, finished_at = {NOW_MS}
             WHERE id = ?1 AND verdict = 'pending'"
        ),
        params![
            id,
            f.verdict.as_str(),
            f.reason,
            f.model,
            f.prompt_version,
            serde_json::to_string(&f.sentences)?,
            serde_json::to_string(&f.dropped)?
        ],
    )?;
    affected(n, "answer")
}

pub fn get(conn: &Connection, id: i64) -> Result<Answer> {
    found(
        conn.query_row(
            &format!("SELECT {COLS} FROM ai_answers WHERE id = ?1"),
            [id],
            row,
        ),
        "answer",
    )
}

/// The user's own answer `id` (another user's is not found).
pub fn own(conn: &Connection, id: i64, user_id: i64) -> Result<Answer> {
    let a = get(conn, id)?;
    if a.user_id != Some(user_id) {
        return Err(DbError::NotFound("answer"));
    }
    Ok(a)
}

/// The conversation `id` belongs to, oldest first, at most `limit` turns
/// ending with `id` itself.
pub fn conversation(conn: &Connection, id: i64, limit: usize) -> Result<Vec<Answer>> {
    let mut out = Vec::new();
    let mut next = Some(id);
    while let Some(at) = next {
        if out.len() >= limit {
            break;
        }
        let a = get(conn, at)?;
        next = a.follow_up_of;
        out.push(a);
    }
    out.reverse();
    Ok(out)
}

/// SQL: whether the answer `a` (an `ai_answers` row) was given from a page
/// of a document AI may no longer read ([`crate::ai_text::AI_READABLE`]):
/// a source was retyped to a receipt or warranty paper, or turned into a
/// link. Deleted documents do not count.
macro_rules! cites_unreadable_sql {
    ($a:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM json_each(",
            $a,
            ".pages) j JOIN documents d ON d.id = json_extract(j.value, '$.document_id')
                     WHERE NOT (d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty')))"
        )
    };
}

/// Whether answer `id` cites a page of a document AI may no longer read:
/// such an answer is not stored ([`crate::ai_text::AI_READABLE`]).
pub fn cites_unreadable(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.query_row(
        concat!(
            "SELECT ",
            cites_unreadable_sql!("a"),
            " FROM ai_answers a WHERE a.id = ?1"
        ),
        [id],
        |r| r.get(0),
    )?)
}

/// The earlier turns a follow-up of answer `id` may show the model as
/// history: the last `limit` turns of its conversation (oldest first, `id`
/// included) that come before the first turn given from a page AI may no
/// longer read. A turn after such a turn may repeat what it said, so
/// it goes too: a receipt's text never reaches the model by way of an
/// earlier answer.
pub fn readable_history(conn: &Connection, id: i64, limit: usize) -> Result<Vec<Answer>> {
    let tainted: i64 = conn.query_row(
        concat!(
            "WITH RECURSIVE chain(id, depth, parent) AS (
                 SELECT id, 0, follow_up_of FROM ai_answers WHERE id = ?1
                 UNION ALL
                 SELECT a.id, c.depth + 1, a.follow_up_of FROM ai_answers a
                 JOIN chain c ON a.id = c.parent WHERE c.depth < 1000000
             )
             SELECT ifnull(max(c.depth), -1) FROM chain c JOIN ai_answers a ON a.id = c.id
             WHERE ",
            cites_unreadable_sql!("a")
        ),
        [id],
        |r| r.get(0),
    )?;
    // Depth 0 is `id`, 1 the answer it follows, …: keep those older than
    // the newest tainted turn.
    let mut out = Vec::new();
    let mut next = Some(id);
    let mut depth = 0i64;
    while let Some(at) = next {
        let a = get(conn, at)?;
        next = a.follow_up_of;
        if depth > tainted {
            if out.len() >= limit {
                break;
            }
            out.push(a);
        }
        depth += 1;
    }
    out.reverse();
    Ok(out)
}

/// Rates the user's own finished answer (helpful or not); rating again
/// replaces it.
pub fn rate(conn: &Connection, id: i64, user_id: i64, helpful: bool) -> Result<()> {
    let a = own(conn, id, user_id)?;
    if a.verdict == Verdict::Pending {
        return Err(DbError::Conflict(
            "this answer is still being written".into(),
        ));
    }
    let n = conn.execute(
        "UPDATE ai_answers SET rating = ?2 WHERE id = ?1",
        params![id, i64::from(helpful)],
    )?;
    affected(n, "answer")
}

/// The answers a model was asked to write: the pending ones and those
/// finished with a model (not the pages-only and early refusals).
pub(crate) const WRITTEN_SQL: &str = "verdict = 'pending' OR model IS NOT NULL";

/// How many answers a model was asked to write since `since` (ms, a UTC
/// midnight): logged ones ([`WRITTEN_SQL`]) plus those "Delete all AI
/// data" kept as per-day counts (`ai_usage_carry.answers`). The daily
/// answer cap counts these.
pub fn written_since(conn: &Connection, since: i64) -> Result<u64> {
    let n: i64 = conn.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM ai_answers WHERE at >= ?1 AND ({WRITTEN_SQL}))
                  + (SELECT coalesce(sum(answers), 0) FROM ai_usage_carry WHERE day >= ?1)"
        ),
        [since],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// Removes a user's logged questions and answers (when the user is
/// deleted); returns how many.
pub fn delete_for_user(conn: &Connection, user_id: i64) -> Result<usize> {
    Ok(conn.execute("DELETE FROM ai_answers WHERE user_id = ?1", [user_id])?)
}

/// The newest answers (all users), for the evaluation.
pub fn recent(conn: &Connection, limit: usize) -> Result<Vec<Answer>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM ai_answers ORDER BY id DESC LIMIT ?1"
    ))?;
    let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The devices of a location and of the locations inside it.
pub fn location_devices(conn: &Connection, location_id: i64) -> Result<Vec<i64>> {
    crate::locations::get(conn, location_id)?;
    let mut stmt = conn.prepare(
        "WITH RECURSIVE inside(id) AS (
             SELECT ?1
             UNION
             SELECT l.id FROM locations l JOIN inside ON l.parent_id = inside.id
         )
         SELECT d.id FROM devices d WHERE d.location_id IN (SELECT id FROM inside)
         ORDER BY d.id",
    )?;
    let rows = stmt.query_map([location_id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(conn: &Connection, name: &str) -> i64 {
        crate::users::create(conn, name, None, "x", manualhive_core::Role::Reader)
            .unwrap()
            .id
    }

    #[test]
    fn answers_are_logged_finished_once_rated_by_their_asker_and_chained() {
        let conn = crate::open_in_memory().unwrap();
        let kim = user(&conn, "kim");
        let lee = user(&conn, "lee");
        let pages = vec![AnswerPage {
            document_id: 1,
            page_no: 3,
        }];
        let id = start(
            &conn,
            &NewAnswer {
                user_id: Some(kim),
                question: "How do I descale it?".into(),
                scope: AskScope::Device(7),
                follow_up_of: None,
                pages: pages.clone(),
            },
        )
        .unwrap();
        let a = get(&conn, id).unwrap();
        assert_eq!(a.verdict, Verdict::Pending);
        assert_eq!(a.scope, AskScope::Device(7));
        assert_eq!(a.pages, pages);
        // Not rated while pending.
        assert!(matches!(
            rate(&conn, id, kim, true),
            Err(DbError::Conflict(_))
        ));
        let done = Finished {
            verdict: Verdict::Answered,
            reason: None,
            model: Some("1/chat".into()),
            prompt_version: Some(1),
            sentences: vec![AnswerSentence {
                text: "Use descaler.".into(),
                citations: vec![1],
            }],
            dropped: vec![DroppedSentence {
                text: "Call 0800.".into(),
                why: "ungrounded".into(),
            }],
        };
        finish(&conn, id, &done).unwrap();
        // Once only.
        assert!(finish(&conn, id, &done).is_err());
        // Only the asker rates (others: not found).
        assert!(matches!(
            rate(&conn, id, lee, true),
            Err(DbError::NotFound(_))
        ));
        rate(&conn, id, kim, false).unwrap();
        rate(&conn, id, kim, true).unwrap();
        let a = get(&conn, id).unwrap();
        assert_eq!(a.helpful, Some(true));
        assert_eq!(a.sentences[0].citations, [1]);
        assert_eq!(a.dropped[0].why, "ungrounded");
        // A follow-up keeps the chain.
        let next = start(
            &conn,
            &NewAnswer {
                user_id: Some(kim),
                question: "And how often?".into(),
                scope: AskScope::Device(7),
                follow_up_of: Some(id),
                pages: Vec::new(),
            },
        )
        .unwrap();
        let chain = conversation(&conn, next, 5).unwrap();
        assert_eq!(chain.iter().map(|a| a.id).collect::<Vec<_>>(), [id, next]);
        assert_eq!(conversation(&conn, next, 1).unwrap()[0].id, next);
        assert!(own(&conn, next, lee).is_err());
        assert_eq!(recent(&conn, 10).unwrap()[0].id, next);
    }

    #[test]
    fn a_location_covers_the_devices_of_its_sub_locations() {
        let conn = crate::open_in_memory().unwrap();
        let space = crate::spaces::DEFAULT_SPACE_ID;
        let house = crate::locations::create(&conn, space, None, "House").unwrap();
        let kitchen = crate::locations::create(&conn, space, Some(house.id), "Kitchen").unwrap();
        let garage = crate::locations::create(&conn, space, None, "Garage").unwrap();
        let dev = |name: &str, loc: i64| {
            crate::devices::create(
                &conn,
                space,
                &crate::devices::DeviceInput {
                    name: name.into(),
                    location_id: Some(loc),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
        };
        let a = dev("Oven", kitchen.id);
        let b = dev("Boiler", house.id);
        dev("Car", garage.id);
        assert_eq!(location_devices(&conn, house.id).unwrap(), [a, b]);
        assert_eq!(location_devices(&conn, kitchen.id).unwrap(), [a]);
        assert!(location_devices(&conn, 999).is_err());
    }
}
