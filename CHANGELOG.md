# Changelog

All notable changes to Manual Hive. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [1.0.1] - 2027-01-01

A small security update. Updating is recommended, and nothing needs to be done by hand.

### Security

- Updated the library that cleans saved web pages (RUSTSEC-2026-0756). A page with
  deeply nested CSS could crash the separate cleaning process, so only its text was
  saved; the server itself was not affected.

## [1.0.0] - 2027-01-01

Manual Hive gets anyone in your home from a blinking appliance to the right page in
seconds, on your own server, and stays readable the day you stop running it. 1.0
brings everything together: the core library and
search, the household features, the optional AI features, Home Assistant and AI
assistants, sharing and households, and the packages for self-hosting stores.
Everything that talks to the internet, every AI feature and everything new for
people outside the household is off until an admin turns it on.

### Upgrading from 0.x

Take a backup first (*Manage → Settings → Backup and offline copy*, or
`manualhive backup`): going back to an older build needs it.

- **Database migrations run by themselves** at the first start (up to migration
  0041). Existing data is kept; nothing needs to be done by hand. An older build
  cannot open the upgraded database.
- **Error codes are re-read once.** The rules for finding error codes changed (codes
  typed with or without separators, display codes such as `dE`, fewer false codes such
  as `H.264`). The first start re-applies them to the text of every stored page (no
  OCR again) before the server answers; on a large library that start takes a little
  longer, and the log says "error codes re-extracted under new code rules". Code
  cards you confirmed or edited are kept; a code you changed by hand keeps the
  identity of the code it was found as, so no duplicate suggestion appears next to it.
- **Data folder permissions.** A new data folder is created readable by the server's
  user only. An existing folder that other users of the machine can read is left as
  it is, with a warning at every start ("Consider `chmod 700`"); the database file
  itself is made private to the server's user. Unraid and SMB shares are not touched.
- **First-run setup only on the home network.** On a fresh install the setup page
  accepts the admin account only under the server's IP address, `localhost`, a
  single-label name or a home-network name (`.local`, `.lan`, `.home`, `.home.arpa`,
  `.internal`), or through a proxy in
  `MANUALHIVE_TRUSTED_PROXIES` (403 `setup_host` otherwise; names such as
  `nas.fritz.box` or `*.ts.net`: open the setup page once by IP address). Installs
  that are already set up are not affected.
- **Spaces.** An upgraded install has one space, "Home", with everyone in it in their
  current role; it looks as before until an admin adds a second space.
- **Restoring a backup revokes every share link and technician pass in it**
  (`manualhive restore` only). Restoring a Home Assistant backup, Unraid appdata or a
  copied data folder cannot be detected: revoke links by hand after such a restore,
  and give a copy that runs next to the original a new Home Assistant server id.
- **Backups on the platforms.** The Home Assistant app is backed up *cold*: Home
  Assistant stops it for the seconds to minutes a backup takes, so the database is
  always copied consistently. The YunoHost package copies the database consistently
  while the server runs. Umbrel has no backup hook: stop the app before a backup you
  rely on, or keep a `manualhive backup` next to it.
- **API requests with credentials.** A request with an `Authorization` header is
  judged by that header alone; a session cookie sent next to it is ignored. A proxy in
  front that adds its own `Authorization` header (YunoHost's SSOwat does by default)
  must not, or signed-in users get 401; the YunoHost package switches it off.
- **Memory settings.** The Docker images, the binary and the systemd unit ask glibc for
  two malloc arenas (`GLIBC_TUNABLES`; a value you set is kept). The native systemd
  service now has `MemoryHigh=640M` and `MemoryMax=1G`; raise them in a drop-in if
  your library needs more.
- **Recall alerts** start off: the reserved switch `recall_check` of earlier builds is
  replaced by `recall`, which is off until an admin turns the weekly check on.
- **AI re-reading after a retype.** Documents that were retyped to a receipt or
  warranty paper and back with a build before migration 0030 are not read by the AI
  again by themselves: open their AI summaries and click "Re-run with current model"
  once.
- **Wrong HTTP methods** on documented API paths now answer 405 with an `Allow`
  header instead of 404.

### Added

- AI assistants over MCP can add and edit: with a token of the new kind "Read, add and
  edit" an assistant can add manuals by address or file upload, add devices, change
  their details and file manuals under them. It never deletes anything. Existing MCP
  tokens stay read-only.
- PDF folder: all manuals as neatly named files, one folder per room and device. Open
  it read-only over WebDAV (`/dav/`), or have it copied to a folder on the server or to
  a WebDAV server such as Nextcloud. Off by default; receipts and warranty papers are
  left out unless you include them.
- **Find the page fast:** page-level search across every manual with stemming and
  accent folding per language, household synonyms and a "my language only" filter;
  results open the viewer on the page with the match highlighted, on scanned pages
  too (OCR).
- **Error codes:** an "It's blinking" keypad per device, error-code cards (meaning,
  remedy, page) read from the manuals' code tables, and a code index across all
  devices; a code is found however it is typed (`F28` / `F.28`, `F5E1` / `F5 E1`,
  OCR misreads such as `FOS` for `F05`).
- **Getting manuals in:** upload and drag and drop, import from a link, phone
  scan-to-PDF, the share target and a bookmarklet, a watch folder, e-mail import,
  web manuals and videos as links, Paperless-ngx and Homebox; devices from nameplate
  photos; an Inbox with brand and model suggestions; a manual finder and the drawer
  purge (off by default).
- **Owning things:** warranties with receipts and a claim pack, maintenance reminders
  suggested from the manual's own intervals, consumables and a shopping list, device
  history, category presets.
- **Around the house:** QR stickers and NFC tags that open a device or a page, offline
  favorites on the phone, read-aloud, a read-only mode for the home network, a house
  binder, handover bundles and a continuity kit.
- **Notifications** by e-mail, ntfy, Gotify, Apprise, Home Assistant and signed
  webhooks.
- **Accounts:** admin, editor and reader roles, passwords, passkeys, OpenID Connect,
  trusted-header sign-in and API tokens with scopes (`api`, `mcp`, `home-assistant`).
- **Spaces:** several households in one installation (a holiday flat, a workshop),
  with a role per person and space; everything a person sees is limited to their
  spaces.
- **Share links and technician passes** (off by default): expiring, revocable links
  for someone outside the household with the notes, house essentials and official
  links, manual pages only when chosen, never receipts or prices; a technician pass
  adds the serial number, the nameplate photo and the fault history for one repair
  visit.
- **Highlights and sticky notes** in the viewer, for the household or private.
- **Slim edition:** one PDF per device with only your languages and the pinned pages
  first, with a cover and a page map.
- **Recall alerts** (off by default): a weekly check of the official US (CPSC) and EU
  (Safety Gate) recall lists, matched on your server; nothing about your devices is
  sent. Possible recalls are suggestions an editor confirms or dismisses.
- **Home Assistant:** the app (add-on) with Ingress and optional sign-in, a coverage
  page for your Home Assistant devices, an integration with warranty sensors, due
  reminders and a to-do list (HACS), a dashboard card, and Assist by voice.
- **AI assistants over MCP** (off by default): Claude and Home Assistant Assist can
  search the manuals, look up codes and read device facts, read-only, with a link to
  the page.
- **AI, optional and off by default:** bring your own model server; search by
  meaning, pictures and icons described, page summaries, "Ask your manuals" with a page
  reference on every sentence, suggestions for codes, maintenance and parts, cheat
  sheets; every AI text labelled and reviewable; one action deletes all AI data.
- **Your data stays yours:** a readable folder mirror, an offline copy that opens from
  a USB stick, backups and restore, and a ledger of every request Manual Hive makes to
  the internet.
- **Install anywhere:** Docker images for amd64 and arm64, native packages for DietPi
  and Debian with a sandboxed systemd service, an Unraid template, the Home Assistant
  app, and YunoHost and Umbrel packages.
- **Published measurements** on small hardware ([docs/performance.md](docs/performance.md)).
- **Edge test image:** after every successful CI run on `main`, a test image
  `ghcr.io/<owner>/manualhive:edge` (and `edge-<short sha>`, amd64 only) is
  published for a separate test container. Edge builds are untested and can break
  the database; see
  [deploy/unraid/README.md](deploy/unraid/README.md#testing-the-edge-image).

### Changed

- Documentation: shorter README with screenshots and a demo animation; the detailed
  guides moved to [docs/](docs/README.md).
- Page images for OCR, thumbnails and crops are drawn straight into their final
  format: importing uses far less memory (a scanned A4 page about 9 MB instead of
  100 MB); idle memory is about 45 MiB.
- The Docker images strip the binary's symbols (about 20 MB smaller).
- The Docker image starts as root only to hand `/data` to `PUID:PGID`, then drops
  privileges; `--user` runs it as that user directly.

### Security

- `manualhive restore` signs everyone out and names the API tokens that work again, as
  a backup can be older than a revocation.
- The log no longer holds the query part of imported web addresses.
- A mail with very many links no longer keeps the server busy, and device photos are
  decoded one at a time.
- SECURITY.md lists every address that
  answers without signing in.
- First-run setup is refused under foreign host names (DNS rebinding); the database
  and new data folders are private to the server's user; the sign-in limit counts
  IPv6 clients per /64; CSRF and role checks are tested on every route.
- Links for people outside the household carry at least 128 bits of randomness, are
  stored only as a hash, expire, are logged and can be revoked; a restore revokes them.
- Manual text is untrusted wherever it leaves the server (AI prompts, MCP, Home
  Assistant, share pages); receipts, warranty papers and prices never reach a model,
  an assistant or a guest.
- Every outbound request goes through one guard (home-network addresses only for
  servers an admin configured, cloud metadata addresses always refused) and is listed
  in the ledger.

[Unreleased]: https://github.com/moritzgloeckl/manualhive/compare/v1.0.1...HEAD
[1.0.1]: https://github.com/moritzgloeckl/manualhive/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/moritzgloeckl/manualhive/releases/tag/v1.0.0
