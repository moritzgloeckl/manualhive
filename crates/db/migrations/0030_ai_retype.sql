-- ----------------------------- AI after a retype back ----
-- Migration 0028 deletes a document's AI data the moment it becomes a
-- receipt, a warranty paper or a link. Two things were left over:
--
-- 1. `documents.ai_retypes` counts how often that happened to a
--    document. The AI planners put it into their jobs' dedupe keys (only
--    when it is not 0, so the keys of every other document stay as they
--    were): a document retyped back to a manual gets its AI work queued
--    again, whether its job was stopped mid-way by the retype or had
--    finished before it (`manualhive_db::ai_text::retype_suffix`).
-- 2. `cheat_sheet_edits.source_document_id`: the document an AI-derived
--    cheat sheet line (figure legend `fig:`, key function `fn:`) came from
--    when the edit or approval stored its `base_text`. When that document
--    may no longer be read by AI, the AI text kept in `base_text` is
--    cleared and the approval (which was of that text) withdrawn; an edit
--    that held nothing else goes. Rows written before this migration get
--    their source at the next server start (the server folds function
--    names as the sheet does), or are cleared when it is gone.

ALTER TABLE documents ADD COLUMN ai_retypes INTEGER NOT NULL DEFAULT 0;

ALTER TABLE cheat_sheet_edits ADD COLUMN source_document_id INTEGER
    REFERENCES documents(id) ON DELETE SET NULL;
CREATE INDEX cheat_sheet_edits_source ON cheat_sheet_edits(source_document_id)
    WHERE source_document_id IS NOT NULL;

-- The same condition as `ai_never_read_document` (0028).
CREATE TRIGGER ai_never_read_retype AFTER UPDATE OF doc_type, kind ON documents
WHEN NEW.doc_type IN ('receipt', 'warranty') OR NEW.kind <> 'file'
BEGIN
    UPDATE documents SET ai_retypes = ai_retypes + 1
    WHERE id = NEW.id
      AND OLD.kind = 'file' AND OLD.doc_type NOT IN ('receipt', 'warranty');
    DELETE FROM cheat_sheet_edits
    WHERE source_document_id = NEW.id AND user_text IS NULL AND hidden = 0;
    UPDATE cheat_sheet_edits SET base_text = '', approved = 0
    WHERE source_document_id = NEW.id AND (base_text <> '' OR approved = 1);
END;
