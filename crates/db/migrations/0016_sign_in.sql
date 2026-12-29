-- ----------------------------------------- OIDC, passkeys, trusted header ----

-- An optional e-mail address per user: OIDC sign-ins may be linked to an
-- account by a *verified* e-mail address when an admin allows it.
ALTER TABLE users ADD COLUMN email TEXT;
CREATE UNIQUE INDEX users_email ON users (email COLLATE NOCASE) WHERE email IS NOT NULL;

-- The random user handle passkeys carry (a UUID), created on first use; it
-- says nothing about the user.
ALTER TABLE users ADD COLUMN webauthn_id TEXT;
CREATE UNIQUE INDEX users_webauthn_id ON users (webauthn_id) WHERE webauthn_id IS NOT NULL;

-- How a session was started, and for reader-device sessions (a passkey
-- marked "reader device") the role cap and the longer sliding lifetime.
ALTER TABLE sessions ADD COLUMN method TEXT NOT NULL DEFAULT 'password'
    CHECK (method IN ('password', 'oidc', 'passkey', 'reader_device'));
ALTER TABLE sessions ADD COLUMN role_cap TEXT
    CHECK (role_cap IS NULL OR role_cap IN ('admin', 'editor', 'reader'));
ALTER TABLE sessions ADD COLUMN ttl_ms INTEGER CHECK (ttl_ms IS NULL OR ttl_ms > 0);

-- OIDC accounts linked to users, by (issuer, subject).
CREATE TABLE oidc_identities (
    id             INTEGER PRIMARY KEY,
    user_id        INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    issuer         TEXT    NOT NULL,
    subject        TEXT    NOT NULL,
    email          TEXT,
    created_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    last_used_at   INTEGER,
    UNIQUE (issuer, subject)
);
CREATE INDEX oidc_identities_user ON oidc_identities (user_id);

-- Registered passkeys. `credential` is the relying-party record (public key,
-- signature counter, flags) as JSON; `credential_id` its id (base64url);
-- `rp_id` the relying party (the public address's host) it was registered
-- for: after the address moves to another host it can no longer sign in.
CREATE TABLE passkeys (
    id             INTEGER PRIMARY KEY,
    user_id        INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    credential_id  TEXT    NOT NULL UNIQUE,
    name           TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    credential     TEXT    NOT NULL,
    reader_device  INTEGER NOT NULL DEFAULT 0 CHECK (reader_device IN (0, 1)),
    rp_id          TEXT    NOT NULL DEFAULT '',
    created_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    last_used_at   INTEGER
);
CREATE INDEX passkeys_user ON passkeys (user_id);
