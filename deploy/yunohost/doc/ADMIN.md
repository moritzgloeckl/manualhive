### Accounts

Manual Hive keeps its own accounts (it does not use the YunoHost user
directory). The install creates one admin account with the YunoHost username
and the password you chose; add more people under **Manage › Users**.

### Access

The app is behind the YunoHost login by default (permission `__APP__.main`
for all YunoHost users), in front of Manual Hive's own sign-in. QR stickers
scanned with a phone, the Home Assistant integration and assistants over MCP
need to reach Manual Hive without the YunoHost login; to allow that:

    yunohost user permission add __APP__.main visitors

Manual Hive's own sign-in (with its rate limits) then protects the library.

Keep the permission's `auth_header` off (the package's setting): with it on,
SSOwat adds an `Authorization` header to every request, which Manual Hive
reads as (wrong) credentials, and every signed-in user gets "unauthorized".

### Files

- Program: `__INSTALL_DIR__` (owned by root)
- Library (database, stored manuals, search index): `__DATA_DIR__`
  (readable by the service user `__APP__` only)
- Log: `/var/log/__APP__/__APP__.log`

The service only listens on `127.0.0.1:__PORT__`; NGINX is its one trusted
proxy. YunoHost backups contain the whole library, including password hashes
and every write-only secret entered in Manual Hive (notification channels,
IMAP, API keys): treat them like a password store.
