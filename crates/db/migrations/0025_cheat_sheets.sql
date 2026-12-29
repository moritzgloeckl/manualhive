-- ------------------------------------------------ cheat sheets ----
-- A device's cheat sheet is built on demand from its sources (code cards,
-- maintenance tasks, consumables, approved figure legends and the AI's key
-- functions below), so it follows every change of them. Only what people
-- did to its lines is stored here, keyed by the line's stable key
-- (`code:<normalized code key>`, `task:<task id>`, `part:<consumable id>`,
-- `fig:<figure id>:<folded legend symbol>`, `fn:<folded function name>`):
--   user_text  an editor's own wording of the line (kept across rebuilds);
--   hidden     the line is left off the sheet;
--   approved   an editor approved the AI-written text `base_text`
--              (AI text reaches readers only once approved, and only the
--              text the editor saw);
--   base_text  the generated text when the edit or approval was made: when
--              the source text differs now, the line is marked stale (and
--              an approval no longer counts).
CREATE TABLE cheat_sheet_edits (
    id          INTEGER PRIMARY KEY,
    device_id   INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    line_key    TEXT    NOT NULL CHECK (length(line_key) BETWEEN 1 AND 300),
    user_text   TEXT    CHECK (user_text IS NULL OR length(user_text) BETWEEN 1 AND 2000),
    hidden      INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
    approved    INTEGER NOT NULL DEFAULT 0 CHECK (approved IN (0, 1)),
    base_text   TEXT    NOT NULL DEFAULT '' CHECK (length(base_text) <= 4000),
    edited_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    edited_at   INTEGER NOT NULL,
    UNIQUE (device_id, line_key)
);

-- Key functions of a device written by the chat model (feature
-- `cheat_sheets`, on demand), each resting on a verbatim quote of one page
-- of the device's manuals. A new run replaces the device's rows; the
-- editors' approvals and edits live in `cheat_sheet_edits`. Readers never
-- see a description until an editor approved or rewrote it.
CREATE TABLE ai_cheat_functions (
    id              INTEGER PRIMARY KEY,
    device_id       INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no         INTEGER NOT NULL CHECK (page_no >= 1),
    ord             INTEGER NOT NULL,
    name            TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    description     TEXT    NOT NULL CHECK (length(description) BETWEEN 1 AND 600),
    quote           TEXT    NOT NULL CHECK (length(quote) BETWEEN 1 AND 1000),
    model_id        TEXT    NOT NULL,
    prompt_version  INTEGER NOT NULL,
    generated_at    INTEGER NOT NULL
);
CREATE INDEX ai_cheat_functions_device ON ai_cheat_functions(device_id, ord);
