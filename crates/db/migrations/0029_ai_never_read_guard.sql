-- ------------------------ AI never reads receipts: no late writes ----
-- Migration 0028 deletes a document's AI data the moment it becomes a
-- receipt, a warranty paper or a link. A model answer that was already on
-- its way (AI ingest, figures, extraction, smart import, cheat sheets,
-- embeddings) must not bring any of it back. The jobs check before each
-- call and the store functions check on the connection that writes; these
-- guards make that hold for every write path: a row of AI data for a
-- document AI may not read (`manualhive_db::ai_text::AI_READABLE`) is
-- silently not inserted.

CREATE TRIGGER ai_never_read_chunks BEFORE INSERT ON ai_chunks
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_page_texts BEFORE INSERT ON ai_page_texts
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_document_texts BEFORE INSERT ON ai_document_texts
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_page_skips BEFORE INSERT ON ai_page_skips
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_figures BEFORE INSERT ON ai_figures
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_figure_scans BEFORE INSERT ON ai_figure_scans
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_import_suggestions BEFORE INSERT ON ai_import_suggestions
WHEN NEW.document_id IS NOT NULL
 AND NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_extractions BEFORE INSERT ON ai_extractions
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;

CREATE TRIGGER ai_never_read_cheat_functions BEFORE INSERT ON ai_cheat_functions
WHEN NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = NEW.document_id
                 AND d.kind = 'file' AND d.doc_type NOT IN ('receipt', 'warranty'))
BEGIN SELECT RAISE(IGNORE); END;
