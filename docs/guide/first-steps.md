[← Documentation index](../README.md)

# First steps

Open <http://localhost:8080> (or your server's address), create the first admin account,
and upload a PDF (or a photo of a manual page). Search finds it within seconds,
including scanned pages (OCR) and error codes like `E24`.

- **Your data** lives in the `/data` volume: the SQLite database, the original files
  (`store/`), a readable mirror (`library/`, one folder per location and device) and an
  offline copy that opens in any browser (`export/index.html`).
- **Backups:** *Manage → Settings → Backup and offline copy* creates a ZIP to download
  (admins), or run `docker exec -u "$PUID:$PGID" manualhive manualhive backup --out
  /data/backup.zip` (`-u 1000:1000` by default, `99:100` on Unraid; natively `sudo -u
  manualhive /opt/manualhive/bin/manualhive backup …`). `docker exec` skips the
  entrypoint and runs as root, and maintenance commands refuse to run as root on a data
  folder that belongs to another user (the files they write would be unusable for the
  server). `docker run --rm -v <data>:/data <image> <command>` goes through the
  entrypoint and needs no `-u`. Restore into an empty data directory with
  `manualhive restore <file.zip> --data <dir>`; `manualhive restore` revokes every
  share link and technician pass in the backup (see [Share links](sharing.md#share-links)).
  Restores made outside Manual Hive (a Home Assistant backup, an Unraid appdata
  backup, a copied data folder) cannot be detected and revoke nothing: revoke the
  links yourself after such a restore. A restored copy
  that runs next to the original (a test server, a second home) should get its own
  server id for Home Assistant: *Manage → Home Assistant → Server id → Give this
  server a new id*.
- **OCR languages:** the image includes English, German, French, Italian, Spanish and
  Dutch; build with `--build-arg TESSERACT_LANGS="eng deu pol"` for others. Natively,
  `install.sh --langs "eng deu pol"`.
- **Behind a reverse proxy** (e.g. Home Assistant Ingress), set
  `MANUALHIVE_TRUSTED_PROXIES` to the proxy's IP or CIDR range (comma-separated) so
  failed-login limits and the share-link guessing limit apply per client rather than
  to the proxy's address (without it, one guest guessing share links locks every guest
  out for 10 minutes); by default `X-Forwarded-For` is ignored. First-run setup is
  accepted only through a listed proxy or under the server's address or a local name
  (`http://192.168.1.10:8080`, `http://nas:8080`, `http://manualhive.local`), so a
  web page cannot claim a fresh install by DNS rebinding. Only list your own
  proxy: a listed address may claim any client address, and with trusted-header
  sign-in any username. The app works under any path prefix. Before exposing it to the
  internet, read the outside-facing route table in SECURITY.md: only `/s/...` (share
  links, off by default), sign-in, `/go/...` stickers, `/mcp` (off by default) and the
  Home Assistant token routes answer without a session.
- **Single sign-on, passkeys and sign-in proxies:** Manage → Sign-in connects an
  OpenID Connect provider (Pocket ID, authentik, Authelia, Keycloak) or trusts the
  `Remote-User` header of a forward-auth proxy listed in `MANUALHIVE_TRUSTED_PROXIES`;
  people add passkeys under Your account. Both need the public address (Manage →
  Settings). See SECURITY.md for the details, including reader-device passkeys.
- **Locked out?** Stop the server and run `manualhive admin reset-password <username>`
  on the same data directory (`docker run --rm -v <data>:/data manualhive admin
  reset-password <username>`); it prints a new password. `manualhive admin
  enable-password-login` switches password sign-in back on for everyone.
- **Installable:** on HTTPS (or localhost) browsers offer to install Manual Hive as an
  app; the service worker caches the app itself. Documents and API data are kept in the
  browser only for devices you mark as favorites (offline copies, deleted when you
  remove the favorite or sign out).
- **Logs** go to stderr; `MANUALHIVE_LOG_FORMAT=json` writes one JSON object per line
  (each request with method, path, status and duration). `RUST_LOG=debug` for more.
- **API:** every endpoint is described at `/api/openapi.json` (OpenAPI 3.1). Scripts can
  use API tokens (an admin creates them with `POST /api/tokens`) sent as
  `Authorization: Bearer <token>`.

See `manualhive --help` (or `docker run --rm manualhive --help`) for all settings.

Failed sign-ins are throttled in memory: 5 per account and address, 20 per address and
50 per account overall within 15 minutes. A guessing attack from many addresses can
therefore lock the real admin out for up to 15 minutes; restarting the server (or the
Home Assistant add-on) clears all counters immediately.
