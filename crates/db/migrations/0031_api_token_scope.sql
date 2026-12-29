-- ------------------------------------------------- API token scopes ----
-- What an API token may be used for. `api`: the JSON API with its owner's
-- role (every token created before this migration, unchanged). `mcp`: the
-- MCP endpoint (`/mcp`) only, read-only and capped to the reader role; it
-- is refused on `/api`, and an `api` token is refused on `/mcp`. Checked
-- in Rust (`manualhive_db::api_tokens::Scope`), so later scopes need no
-- table rebuild.

ALTER TABLE api_tokens ADD COLUMN scope TEXT NOT NULL DEFAULT 'api';
