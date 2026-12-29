-- ------------------------------------------- AI providers and queue ----
-- AI is off by default (outbound switch `ai`). Roles, per-feature switches,
-- budgets and the queue's pause flag are JSON in `settings` under `ai`.

-- The AI providers an admin configured: OpenAI-compatible servers, native
-- Ollama and Anthropic. `api_key` is write-only: the API only says whether
-- one is set, and it is scrubbed from every message.
CREATE TABLE ai_providers (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    kind        TEXT    NOT NULL CHECK (kind IN ('openai', 'ollama', 'anthropic')),
    base_url    TEXT    NOT NULL CHECK (length(base_url) BETWEEN 1 AND 2000),
    api_key     TEXT,
    -- JSON object (`effort` for Anthropic, `structured_output`).
    options     TEXT    NOT NULL DEFAULT '{}',
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

-- The persistent AI job queue. One row per (kind, dedupe_key) for good: a
-- finished job is never queued again by the same key, so work is never
-- repeated after a restart. `running` jobs found at start-up were
-- interrupted and go back to the queue (their attempt stays counted).
CREATE TABLE ai_jobs (
    id            INTEGER PRIMARY KEY,
    kind          TEXT    NOT NULL CHECK (length(kind) BETWEEN 1 AND 50),
    feature       TEXT    NOT NULL CHECK (length(feature) BETWEEN 1 AND 50),
    dedupe_key    TEXT    NOT NULL CHECK (length(dedupe_key) BETWEEN 1 AND 500),
    payload       TEXT    NOT NULL DEFAULT '{}',
    priority      INTEGER NOT NULL DEFAULT 0,
    state         TEXT    NOT NULL DEFAULT 'queued'
                  CHECK (state IN ('queued', 'running', 'done', 'failed', 'cancelled')),
    attempts      INTEGER NOT NULL DEFAULT 0,
    max_attempts  INTEGER NOT NULL DEFAULT 3 CHECK (max_attempts BETWEEN 1 AND 20),
    run_after     INTEGER NOT NULL DEFAULT 0,
    error         TEXT,
    result        TEXT,
    created_at    INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    started_at    INTEGER,
    finished_at   INTEGER
);
CREATE UNIQUE INDEX ai_jobs_key ON ai_jobs(kind, dedupe_key);
CREATE INDEX ai_jobs_next ON ai_jobs(state, priority DESC, id);
CREATE INDEX ai_jobs_feature ON ai_jobs(feature, state);

-- One row per AI call (the AI ledger): what it was for, which model, the
-- tokens in and out, how long it took and how it ended. The HTTP requests
-- themselves are in `outbound_requests` under the feature `ai`.
CREATE TABLE ai_usage (
    id            INTEGER PRIMARY KEY,
    at            INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    feature       TEXT    NOT NULL,
    operation     TEXT    NOT NULL CHECK (operation IN ('chat', 'vision', 'embed', 'models')),
    provider_id   INTEGER REFERENCES ai_providers(id) ON DELETE SET NULL,
    provider_kind TEXT    NOT NULL,
    host          TEXT    NOT NULL,
    model         TEXT    NOT NULL,
    tokens_in     INTEGER NOT NULL DEFAULT 0,
    tokens_out    INTEGER NOT NULL DEFAULT 0,
    duration_ms   INTEGER NOT NULL DEFAULT 0,
    outcome       TEXT    NOT NULL
                  CHECK (outcome IN ('ok', 'error', 'refused', 'truncated', 'invalid_output',
                                     'cancelled')),
    error         TEXT,
    job_id        INTEGER REFERENCES ai_jobs(id) ON DELETE SET NULL,
    user_id       INTEGER REFERENCES users(id) ON DELETE SET NULL
);
CREATE INDEX ai_usage_at ON ai_usage(at DESC);
CREATE INDEX ai_usage_job ON ai_usage(job_id) WHERE job_id IS NOT NULL;
