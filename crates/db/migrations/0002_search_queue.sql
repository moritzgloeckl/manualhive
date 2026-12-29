-- ---------------------------------------------------------- search queue ----
-- The Tantivy page index (crates/search) is derived from `pages`, `codes`,
-- `documents` and `device_documents`. Every change to what a page's index
-- entry contains queues it here, in the same transaction as the change (by
-- the triggers below, so no write path can forget it). The indexer applies
-- queued entries, commits the index, and only then deletes the rows it
-- applied: a crash in between simply re-applies them (idempotent).
--
-- `page_no` 0 means "the whole document" (deleted, re-linked, moved). A
-- re-queued key gets a new `id` (delete, then insert; AUTOINCREMENT never
-- reuses an id), so the indexer deletes
-- only the rows it actually read and never loses a change that arrived while
-- it was working.
CREATE TABLE search_queue (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id  INTEGER NOT NULL,
    page_no      INTEGER NOT NULL,
    UNIQUE (document_id, page_no)
);

CREATE TRIGGER search_queue_page_insert AFTER INSERT ON pages BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = NEW.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, NEW.page_no);
END;

CREATE TRIGGER search_queue_page_update
AFTER UPDATE OF document_id, page_no, text, lang ON pages BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = NEW.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, NEW.page_no);
    DELETE FROM search_queue WHERE document_id = OLD.document_id AND page_no = OLD.page_no
        AND (OLD.document_id <> NEW.document_id OR OLD.page_no <> NEW.page_no);
    INSERT INTO search_queue (document_id, page_no)
    SELECT OLD.document_id, OLD.page_no
    WHERE OLD.document_id <> NEW.document_id OR OLD.page_no <> NEW.page_no;
END;

CREATE TRIGGER search_queue_page_delete AFTER DELETE ON pages BEGIN
    DELETE FROM search_queue WHERE document_id = OLD.document_id AND page_no = OLD.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (OLD.document_id, OLD.page_no);
END;

CREATE TRIGGER search_queue_code_insert AFTER INSERT ON codes BEGIN
    DELETE FROM search_queue WHERE (document_id, page_no) IN
        (SELECT document_id, page_no FROM pages WHERE id = NEW.page_id);
    INSERT INTO search_queue (document_id, page_no)
    SELECT document_id, page_no FROM pages WHERE id = NEW.page_id;
END;

CREATE TRIGGER search_queue_code_delete AFTER DELETE ON codes BEGIN
    DELETE FROM search_queue WHERE (document_id, page_no) IN
        (SELECT document_id, page_no FROM pages WHERE id = OLD.page_id);
    INSERT INTO search_queue (document_id, page_no)
    SELECT document_id, page_no FROM pages WHERE id = OLD.page_id;
END;

CREATE TRIGGER search_queue_link_insert AFTER INSERT ON device_documents BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = 0;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, 0);
END;

CREATE TRIGGER search_queue_link_delete AFTER DELETE ON device_documents BEGIN
    DELETE FROM search_queue WHERE document_id = OLD.document_id AND page_no = 0;
    INSERT INTO search_queue (document_id, page_no) VALUES (OLD.document_id, 0);
END;

CREATE TRIGGER search_queue_document_space
AFTER UPDATE OF space_id ON documents BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.id AND page_no = 0;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.id, 0);
END;

CREATE TRIGGER search_queue_document_delete AFTER DELETE ON documents BEGIN
    DELETE FROM search_queue WHERE document_id = OLD.id AND page_no = 0;
    INSERT INTO search_queue (document_id, page_no) VALUES (OLD.id, 0);
END;
