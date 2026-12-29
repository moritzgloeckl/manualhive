-- ------------------------------------- AI usage kept by delete-all ----
-- "Delete all AI data" empties the usage ledger `ai_usage`, but the monthly
-- hard cap and today's budget must not start over. Before the ledger
-- is emptied, this month's calls are folded into one row per UTC day and
-- kind of caller (queued work or not): numbers only, no feature, model,
-- host, user or error. The budget totals add these rows; retention prunes
-- them like the ledger.
CREATE TABLE ai_usage_carry (
    day         INTEGER NOT NULL,  -- midnight UTC of the day (ms)
    queued      INTEGER NOT NULL CHECK (queued IN (0, 1)),
    requests    INTEGER NOT NULL DEFAULT 0 CHECK (requests >= 0),
    tokens_in   INTEGER NOT NULL DEFAULT 0 CHECK (tokens_in >= 0),
    tokens_out  INTEGER NOT NULL DEFAULT 0 CHECK (tokens_out >= 0),
    PRIMARY KEY (day, queued)
) WITHOUT ROWID;
