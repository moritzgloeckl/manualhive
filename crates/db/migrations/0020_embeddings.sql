-- ------------------------------------- Embeddings for hybrid search ----
-- Pages are cut into chunks (a page, or overlapping windows of a long
-- page); each chunk gets one vector from the configured embedding model.
-- Both are derived data: a page whose text changes loses its chunks (and
-- so its vectors) and is chunked and embedded again in the background.

-- The chunks of a page's text. `id` is never reused (AUTOINCREMENT): a
-- re-chunked page always gets new ids, which the embedding jobs' dedupe
-- keys rely on. `text` is last so scans that do not read it never touch
-- its overflow pages.
CREATE TABLE ai_chunks (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    page_id      INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
    document_id  INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no      INTEGER NOT NULL CHECK (page_no >= 1),
    -- Position of the chunk on its page (0, 1, …).
    seq          INTEGER NOT NULL CHECK (seq >= 0),
    -- Where the chunk came from (`page`: the page's text; add AI
    -- text and figure descriptions).
    kind         TEXT    NOT NULL DEFAULT 'page' CHECK (kind IN ('page')),
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    text         TEXT    NOT NULL CHECK (length(text) BETWEEN 1 AND 8000),
    UNIQUE (page_id, kind, seq)
);
CREATE INDEX ai_chunks_document ON ai_chunks(document_id);

-- One vector per chunk, from the model named in `model`
-- (`<provider id>/<model name>`): unit length, int8-quantized
-- (`vec[i] * scale` is the component), `dims` bytes. A chunk embedded by
-- another model than the current one counts as not embedded (search falls
-- back to BM25 for its page) until the background re-embedding replaces it.
CREATE TABLE ai_vectors (
    chunk_id     INTEGER PRIMARY KEY REFERENCES ai_chunks(id) ON DELETE CASCADE,
    model        TEXT    NOT NULL CHECK (length(model) BETWEEN 1 AND 300),
    dims         INTEGER NOT NULL CHECK (dims BETWEEN 1 AND 8192),
    scale        REAL    NOT NULL CHECK (scale >= 0),
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    vec          BLOB    NOT NULL CHECK (length(vec) = dims)
);
CREATE INDEX ai_vectors_model ON ai_vectors(model);

-- A page whose text changes is chunked again (its vectors go with the
-- chunks).
CREATE TRIGGER ai_chunks_page_text AFTER UPDATE OF text ON pages
WHEN old.text IS NOT new.text
BEGIN
    DELETE FROM ai_chunks WHERE page_id = new.id;
END;
