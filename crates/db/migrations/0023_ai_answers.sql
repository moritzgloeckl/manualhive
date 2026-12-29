-- --------------------------------------- "Ask your manuals" log ----
-- One row per question asked: the question, its scope, the pages retrieved,
-- the chat model, the verdict and the sentences kept (with their
-- citations), so can evaluate answers, plus the asker's rating.
-- `pending` while the answer is written; a stop of the server leaves it so
-- (counted as unfinished).
CREATE TABLE ai_answers (
    id             INTEGER PRIMARY KEY,
    at             INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    user_id        INTEGER REFERENCES users(id) ON DELETE SET NULL,
    question       TEXT    NOT NULL CHECK (length(question) BETWEEN 1 AND 2000),
    scope_kind     TEXT    NOT NULL CHECK (scope_kind IN ('everything', 'device', 'location')),
    scope_id       INTEGER,
    follow_up_of   INTEGER REFERENCES ai_answers(id) ON DELETE SET NULL,
    -- JSON array of {document_id, page_no} in rank order (source n = index + 1).
    pages          TEXT    NOT NULL DEFAULT '[]',
    model          TEXT,
    prompt_version INTEGER,
    verdict        TEXT    NOT NULL DEFAULT 'pending'
                   CHECK (verdict IN ('pending', 'answered', 'refused', 'pages_only', 'error',
                                      'cancelled')),
    -- Why: no_pages, low_retrieval, nothing_grounded, model_declined,
    -- no_chat_model, small_model, slow_model, or an error.
    reason         TEXT,
    -- JSON array of the sentences shown: {text, citations: [n…]}.
    sentences      TEXT    NOT NULL DEFAULT '[]',
    -- JSON array of the sentences removed by the post-check: {text, why}.
    dropped        TEXT    NOT NULL DEFAULT '[]',
    -- The asker's rating: 1 helpful, 0 not helpful.
    rating         INTEGER CHECK (rating IN (0, 1)),
    finished_at    INTEGER
);
CREATE INDEX ai_answers_at ON ai_answers(at DESC);
CREATE INDEX ai_answers_user ON ai_answers(user_id);
CREATE INDEX ai_answers_follow ON ai_answers(follow_up_of) WHERE follow_up_of IS NOT NULL;
