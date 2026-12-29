-- ------------------------- AI never reads receipts, warranty papers or links ----
-- The standing AI rule: no AI feature reads a receipt, a warranty paper or
-- a link (`manualhive_db::ai_text::ELIGIBLE`). Embeddings used to chunk
-- every finished document, so receipt and warranty text could reach the
-- embedding model and, through Ask and the reranker, the chat model.
--
-- 1. Every piece of AI data of such a document is deleted now: chunks (and
--    with them their vectors), AI page text, outlines, skips, figures,
--    figure scans, smart import and extraction suggestions and cheat sheet
--    key functions; Ask log answers that cited one of its pages lose their
--    sentences (the question, its pages and verdict stay, so the daily
--    answer cap still counts them). The delete triggers of the AI text
--    tables queue the pages for the search index.
-- 2. The same happens the moment a document becomes one (retyped to a
--    receipt or warranty paper, or turned into a link), by the trigger
--    below, whatever write path changed it.
--
-- The condition is the negation of `ELIGIBLE` without its `status` part:
-- a document being reprocessed keeps its AI data. A test checks both
-- against each other for every document type.

DELETE FROM ai_chunks WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_page_texts WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_document_texts WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_page_skips WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_figures WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_figure_scans WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_import_suggestions WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_extractions WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
DELETE FROM ai_cheat_functions WHERE document_id IN
    (SELECT id FROM documents WHERE doc_type IN ('receipt', 'warranty') OR kind <> 'file');
UPDATE ai_answers SET sentences = '[]', dropped = '[]'
WHERE (sentences <> '[]' OR dropped <> '[]')
  AND EXISTS (SELECT 1 FROM json_each(ai_answers.pages) j
              JOIN documents d ON d.id = json_extract(j.value, '$.document_id')
              WHERE d.doc_type IN ('receipt', 'warranty') OR d.kind <> 'file');

CREATE TRIGGER ai_never_read_document AFTER UPDATE OF doc_type, kind ON documents
WHEN NEW.doc_type IN ('receipt', 'warranty') OR NEW.kind <> 'file'
BEGIN
    DELETE FROM ai_chunks WHERE document_id = NEW.id;
    DELETE FROM ai_page_texts WHERE document_id = NEW.id;
    DELETE FROM ai_document_texts WHERE document_id = NEW.id;
    DELETE FROM ai_page_skips WHERE document_id = NEW.id;
    DELETE FROM ai_figures WHERE document_id = NEW.id;
    DELETE FROM ai_figure_scans WHERE document_id = NEW.id;
    DELETE FROM ai_import_suggestions WHERE document_id = NEW.id;
    DELETE FROM ai_extractions WHERE document_id = NEW.id;
    DELETE FROM ai_cheat_functions WHERE document_id = NEW.id;
    UPDATE ai_answers SET sentences = '[]', dropped = '[]'
    WHERE (sentences <> '[]' OR dropped <> '[]')
      AND EXISTS (SELECT 1 FROM json_each(ai_answers.pages) j
                  WHERE json_extract(j.value, '$.document_id') = NEW.id);
END;
