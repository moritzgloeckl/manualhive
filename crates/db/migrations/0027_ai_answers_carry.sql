-- ------------------------------ Ask answers kept by delete-all ----
-- "Delete all AI data" empties the Ask log `ai_answers`, but today's Ask
-- answer cap counts its rows and must not start over.
-- Before the log is emptied, the answers a model was asked to
-- write this month are folded into `ai_usage_carry` (the row of non-queued
-- calls for their UTC day): a number only, no question, user or page.
ALTER TABLE ai_usage_carry
    ADD COLUMN answers INTEGER NOT NULL DEFAULT 0 CHECK (answers >= 0);
