# Security policy

## Reporting a vulnerability

Please report security problems privately, not in public issues: use GitHub's
*Report a vulnerability* button (private security advisories) on this repository.
Include what you found, how to reproduce it and the version (`manualhive --version`).

You will get an answer within a week. We fix confirmed issues as fast as we can, publish
an advisory with the fix, and credit you unless you prefer otherwise.

Supported versions: the latest release gets security fixes as patch releases; older
releases do not.

What each optional AI feature sends to a model server is listed in
[docs/guide/ai-data.md](docs/guide/ai-data.md). There has been no independent security
audit.

## Security model in short

Manual Hive is a household server for a trusted local network or behind your own
reverse proxy (e.g. Home Assistant Ingress). It is designed so that a mistake in that
setup does not expose more than necessary:

- **Accounts and roles:** admin, editor and reader. Passwords are hashed with Argon2id;
  sessions and API tokens are stored only as SHA-256 hashes. Failed sign-ins are rate
  limited (an IPv6 client counts per /64, so devices of one home network that share
  a /64 also share the per-address counter). Unsafe requests with a session cookie need a
  CSRF header or a same-origin `Origin`. First-run setup (which makes the first admin) is
  only accepted when the request names a home-network host (an IP address, `localhost`,
  a single-label name or a `.local`/`.lan`/`.home`/`.home.arpa`/`.internal`/`.localdomain`/
  `.localhost` name) or comes through a proxy in `MANUALHIVE_TRUSTED_PROXIES`, so a web
  page cannot claim a fresh install through DNS rebinding (403 `setup_host` otherwise:
  open the setup page once by the server's IP address; names such as `nas.fritz.box` or
  `nas.tailnet.ts.net` work afterwards). Behind a trusted proxy setup accepts any host
  name, because the proxy decides which names reach the server: if your proxy has a
  catch-all virtual host that forwards every name to Manual Hive, finish setup before
  exposing it (or give it explicit server names).
- **HTTP hardening:** a Content Security Policy on every response (no inline script
  except the app's own bootstrap, allowed by hash; no `eval`; nothing under `/api` may
  run or load anything), `X-Content-Type-Options: nosniff`, `Referrer-Policy:
  same-origin`, framing only by the same origin (`frame-ancestors 'self'`, which Home
  Assistant Ingress needs). Request bodies are size-limited per endpoint.
- **Outbound requests** are only made by features that each have a switch under
  Manage › Settings › Internet access: `url_import` (URL import, PDF links in mails,
  web page snapshots; on by default, user-triggered only), `notifications`,
  `email_import` and `sign_in` (on by default; they only reach servers an admin
  configured), and `finder`, `link_check` (source watch), `integrations`
  (Paperless-ngx, Homebox, Home Assistant), `recall` (recall alerts, see below) and
  `ai` (model servers, see below), which are off by default. With a switch
  off, that feature sends nothing. Every request is recorded in the outbound ledger
  (Manage › Internet activity, `GET /api/outbound`, admins): feature, method, host,
  address without query string, status, size, duration and error; never a secret.
  The SSRF guard resolves each host itself, vets every address and then pins the
  connection to the vetted addresses, so a second DNS answer (DNS rebinding) cannot
  redirect it; every redirect hop is checked again. For addresses users type (URL import, link
  snapshots, the source watch, a scanned QR code's host), loopback, private,
  link-local, CGNAT and unique-local addresses are refused unless an admin allows
  home-network imports; unspecified, multicast, broadcast, documentation and
  reserved ranges and cloud metadata addresses (`169.254.169.254`, `169.254.170.2`,
  `fd00:ec2::254`, also inside NAT64 and 6to4 addresses) are always refused. The
  servers an admin configures for a feature may be in the home network, but only
  that exact origin (scheme, host and port) gets the exception.
  A URL import makes only the one request the user asked for (plus its redirects):
  no crawling, no links in web pages are followed. Imports from manual aggregator
  sites are allowed by default for personal self-hosted use; the operator is
  responsible for respecting those sites' terms, and an admin can switch
  them off (`allow_aggregator_imports` in Manage → Settings).
- **AI** (switched off by default, feature `ai`, plus one switch per AI feature;
  details: [docs/guide/ai-data.md](docs/guide/ai-data.md)):
  - *Data flow.* Manual Hive bundles no model; it calls the model servers an admin
    configured in Manage › AI. With a server in the home network nothing leaves it.
    With a cloud server (marked "Leaves your home network", decided from the address
    with the same home-address rule as below), these go to it, each only while the
    `ai` switch and the feature named are on (the complete list, with sizes, is the
    table in docs/guide/ai-data.md):
    - *Reading new manuals* (`ingest`): page text with the manual's title, and one
      line per page for the outline; for figures, page crops **and the whole
      uploaded photo or scanned note** of documents uploaded as pictures, with the
      page text and the picture's OCR text.
    - *Meaning-based search* (`embeddings`): the text of every page in chunks and
      the AI text readers may see; the search words of signed-in users and Ask
      questions without a digit; with a reranker, the search words and up to 20
      result passages.
    - *Ask your manuals* (`ask`): the question, the 4 best pages the asker can see
      with their AI notes, and up to 3 earlier questions and answers.
    - *Smart import* (`smart_import`): an Inbox document's file name, title and
      first 3 pages of text; **the whole nameplate photo** (it shows the serial
      number) with its OCR text.
    - *Maintenance and parts extraction* (`extraction`): page text with the
      manual's title.
    - *Cheat sheets* (`cheat_sheets`, on an editor's request): the device name and
      up to 6 control-panel pages.
    - Admin checks in Manage › AI: a fixed or admin-typed test prompt, the model
      list and the setup check's built-in prompt.

    Every picture is re-encoded as a JPEG from raw pixels (no EXIF/GPS, XMP or ICC)
    and downscaled; whatever is in the frame goes with it. **Receipts, warranty
    papers and links are never sent to any model** (one rule,
    `ai_text::AI_READABLE`, for embeddings, Ask, the reranker and every background
    feature; a document retyped to one loses its AI data at once, also approved or
    edited AI text, and a model answer still on its way is dropped). A new upload
    starts as type "Other" and is read like any document until someone sets its type
    to receipt or warranty; receipts and warranty cards added on a device page are
    device attachments, which no AI feature reads. Device photos,
    settings, passwords and user names are never sent either. Every call is in the internet activity log and `ai_usage` (feature, model,
    host, tokens, duration, outcome), never with the prompt or the answer; neither is
    written to the server log.
  - *Prompt injection.* Manual text is untrusted. Prompts quote it inside a block
    with a random marker and say it is data; sentences addressed to an AI and planted
    `Answer:` lines are stripped before Ask; no tools are offered, and nothing a
    model writes is fetched, executed or rendered as HTML. Background output must be
    schema-valid JSON; codes, numbers, part numbers and URLs not on the source page
    are dropped; every Ask sentence must cite a retrieved page, share its words, keep
    its polarity ("do not" never becomes "do") and use only codes and numbers on that
    page, or it is removed. Anything that becomes data (suggestions, extractions,
    AI-written figure text, key functions) needs an editor's approval first. The
    evaluation set includes injection pages; CI checks injection resistance with a
    fake model. A model can still paraphrase badly in a way the checks accept, so
    answers are labelled as AI and their pages are one tap away.
  - *Provider addresses and keys.* Only admins add model servers or run a probe.
    Home-network addresses are allowed only for the exact origin entered, DNS is
    resolved once and pinned, cloud metadata addresses stay refused and redirects
    are never followed. API keys are write-only and scrubbed from responses, errors
    and logs. A key is sent over plain `http://` only when the connection's address
    is a home address (127/8, 10/8, 172.16/12, 192.168/16, 169.254/16, `::1`,
    `fc00::/7`, `fe80::/10`, checked after DNS; CGNAT 100.64/10 and IPv6 forms of
    public IPv4 addresses count as public), unless an admin explicitly allows it for
    that server. Keys are stored in the database like the other integration secrets,
    so backups are owner-only.
  - *Guests and roles.* LAN guests (no sign-in) get no AI routes, no meaning-based
    search and no AI-written text. Readers can ask, and see labelled AI page summaries
    and approved AI text; editors review; admins configure, set budgets and can "Delete all AI data" (typed
    confirmation; it waits for running AI work to stop or deletes nothing, refuses
    new questions while it runs, and keeps this month's usage totals and today's
    answer count so the cost limits do not start over).
  - *Cost and abuse limits.* A daily budget for background work, a monthly hard cap
    on every AI call, a per-person Ask rate limit (default 6 a minute), one answer in
    flight per person and 2 at once, a daily answer cap, and size limits on
    questions, prompts, answers and streams. AI logs are pruned after 90 days by
    default.
- **Notifications** (e-mail, ntfy, Gotify, Apprise, webhooks, Home Assistant) go only to
  channels an admin configured. Those hosts may be in the home network (an explicit
  admin choice); cloud metadata and other always-blocked ranges stay refused, the
  connection is pinned to the vetted address, no redirect is followed, and every send
  is in the ledger (without secrets or query strings). Channel secrets are write-only:
  the API never returns them, error texts are scrubbed of them (and of URLs), and
  changing a channel's server requires typing the secret again. Webhooks are signed
  with HMAC-SHA256 (`X-ManualHive-Signature-256: sha256=<hex>` over the raw body).
  A token that is part of a channel's address path (an Apprise key, a Slack- or
  Discord-style webhook URL) is not a secret to Manual Hive: admins see it in the
  channel list and the ledger. Use the secret field where the service supports one.
  While notifications are switched off nothing is sent; document events that wait
  more than a day (other messages: a week) expire instead of going out as a backlog.
- **Import sources:** the watch folder is read and emptied by the server (handled files
  move to `processed/` or `failed/`); it never follows symbolic links: every path below
  the folder is opened one component at a time with `O_NOFOLLOW`, files are opened the
  same way and checked against what the scan saw, moves never replace an existing file
  (`RENAME_NOREPLACE`) and only take the file that was imported; a file that cannot be
  moved is never imported again while unchanged and is reported until it moves, and
  links found in the folder are reported in its status. An admin-chosen folder may
  not contain or sit inside the data directory (except the default `inbox-drop/`).
  `MANUALHIVE_WATCH_DIR` overrides the admin setting. E-mail
  import connects only to the IMAP server an admin configured (home network allowed,
  always-blocked ranges refused, address pinned), with TLS or STARTTLS; the password is
  write-only and scrubbed from errors, the status and the ledger. Only mail whose From
  address is on the allow-list is read (an empty list disables the import). From
  addresses can be forged, so the allow-list limits noise rather than proving the
  sender; imported files only reach the Inbox. PDF links in mails go through URL import
  with all its rules (switch, address checks, aggregator setting, size limit).
- **Share target and web links:** "Share → Manual Hive" posts to `share` inside the
  app (and so inside a Home Assistant ingress prefix). That request only parks the
  shared files for the signed-in editor (in memory and the temporary folder, one
  share per user, swept within minutes after an hour) and redirects to the import
  screen; nothing is imported until the user confirms there, through the
  CSRF-protected API. The session cookie is `SameSite=Lax` and requests marked
  `Sec-Fetch-Site: cross-site` are refused, so a cross-site page cannot even park
  files. Saving a web manual or video link makes no network request. A snapshot of a
  web page is the one user-triggered request for the page itself (URL import rules:
  switch, address checks, redirects, ledger; HTML only, at most 5 MiB); nothing it
  refers to is fetched. The page is parsed with html5ever and rebuilt from an
  allow-list (`ammonia`): no scripts, style elements, SVG/MathML, frames, forms or
  objects, no event handlers, only http(s)/mailto URLs, inline styles limited to
  layout properties without `url()`. The server never parses the page itself: the
  sanitiser runs in a child process (`manualhive sanitize`, the same binary, empty
  environment; the page's address reaches it on stdin, not in its arguments) that
  limits itself to 512 MiB of address space (`MANUALHIVE_SANITIZE_MEMORY_MB`; 256 on
  small boards) and 10 s of CPU time, cannot write files or dump core, and is killed
  after 20 s or at once when the server stops; at most two run at once
  (`MANUALHIVE_SANITIZE_CHILDREN`; URL imports are capped at the same number or two,
  whichever is lower, before that, so the child limit is defence in depth), and its input and output are size-capped. It is
  started through `/proc/self/exe` on Linux, so replacing the binary during an
  upgrade cannot substitute another program. If it fails (hostile or pathological markup), only the
  page's text is kept, extracted in one linear pass without building a tree, and the
  copy says so at the top. The copy carries its own `default-src 'none'` CSP and is
  served from `/api` with `Content-Security-Policy: sandbox`, `nosniff` and
  `no-referrer`, so it cannot run code or load anything even if markup slipped
  through.
- **Manual finder** (switched off by default, feature `finder`): it proposes downloads,
  and nothing is imported until a user presses Import, which is a normal URL import.
  Every finder request is in the ledger under `finder`. Manufacturer adapters are
  admin-defined address templates, one request each, with URL import address rules;
  no web page is crawled. A scanned QR code's own host gets the URL import rules, and
  its links are shown as brand-provided, not official. The admin-configured GS1
  resolver, Manual Beagle server and EPREL address may be in the home network (an
  explicit admin choice), but only requests to exactly that origin (scheme, host and
  port) get this exception. Every redirect hop is checked again, and a redirect to any
  other host gets the normal URL import rules. A file the finder found on the Manual
  Beagle server is imported under the same rule. Requests carrying the Beagle token or
  the EPREL key never follow redirects. Manual Beagle candidates marked link-only are
  never downloaded; the user is only offered the page.
  The EPREL API key and the Manual Beagle token are write-only: the API never returns
  them, error texts are scrubbed of them, and changing the server address requires
  entering the secret again.
- **Source watch** (switched off by default, feature `link_check`): a periodic check of
  each document's source address (default every 7 days, jittered). Source addresses are
  user-supplied, so they get the URL import address rules with no home-network
  exception. Redirects are followed one hop at a time, and every hop is checked
  again: address rules, its own site's robots.txt and its own host's wait. It sends
  only `HEAD` (a ranged `GET` of the first 1 KiB only when `HEAD` is refused with 405
  or 501) with `If-None-Match`/`If-Modified-Since`, reads robots.txt per site (user
  agent `ManualHive-linkcheck`, disallowed paths are skipped, an unreadable robots.txt
  skips the site), waits at least 10 seconds between two requests to the same host,
  and honours `Retry-After` on 429/5xx (at most one day) for the whole host; a 429 on
  robots.txt itself also skips the site and pauses the host. "Check now" is refused
  while two checks of the same host are queued. Every request is in the ledger under
  `link_check`.
  Importing a new revision is a normal URL import started by an editor.
- **Paperless-ngx and Homebox** (switched off by default, feature `integrations`):
  admin-configured servers, which may be in the home network; only requests to
  exactly that origin get this exception. Every request goes through the same
  guarded client (address pinned, size caps) and is in the ledger under
  `integrations`. API calls and the on-demand fetch of a linked Paperless file for
  the viewer have a 20 s timeout; downloading an original to import it (Paperless
  "Import", "Keep a copy", Homebox attachments) may take up to 120 s. Requests
  carrying the Paperless token or the Homebox token, password or session never follow
  redirects. The token and password are write-only (never returned, scrubbed from
  errors and logs). Changing a server's address (its origin) while a secret is
  stored: for Paperless-ngx (and Home Assistant, below) the change is refused (400)
  until the token is entered again or explicitly removed; for Homebox the change is
  saved and every secret not entered again is dropped. Either way a secret meant for
  one server never goes to another. A linked Paperless document stores only its
  Paperless id, server and text; the file is fetched when a signed-in member opens
  it (one fetch per file at a time) and kept in a size-capped cache
  (`cache/paperless`, keyed by Paperless id and server, least recently used evicted).
  The file route is refused to the home-network guest; the guest also never sees the
  addresses of these servers (a linked document's Paperless origin, a device's
  Homebox page); Paperless text shown to the guest is scrubbed of amounts, and a
  linked document whose title or text mentions an amount is left out of guest search.
  Homebox item ids are checked against Homebox before a device stores one. Homebox
  purchase prices go into the device's price fields, so the guest rules for prices
  apply.
- **Home Assistant coverage** (feature `integrations`, off by default): an admin
  enters the Home Assistant address and a long-lived access token (write-only,
  scrubbed, a new address needs it again). Editors' coverage page reads Home
  Assistant's device and area registries over its WebSocket API with the same
  address rules (the configured origin may be in the home network; metadata and
  other never-allowed ranges stay refused; the vetted address is the one connected
  to; a redirect is not followed), a 20 s limit per session, an 8 MiB cap per message
  and a cap on messages; each session is one ledger entry under `integrations`.
  Manual Hive only sends the two list commands: it never writes to Home Assistant.
  A device stands for at most one Home Assistant device and the other way round; an
  existing link is only replaced when the editor asks for it (else 409).
  The guest never sees which Home Assistant device a device is linked to.
- **Home Assistant App (add-on):** the add-on serves the UI through Ingress only (no
  port is published unless you add one) and starts the server with
  `MANUALHIVE_TRUSTED_PROXIES=172.30.32.2`, the Supervisor's address. The optional
  `ha_auto_login` option (off by default) turns on the trusted-header mode with
  Home Assistant's `X-Remote-User-Name` / `X-Remote-User-Display-Name` headers,
  which the Supervisor sets for the signed-in Home Assistant user after removing any
  such header from the incoming request; they count only from 172.30.32.2. The
  username maps to the Manual Hive account of the same name (existing accounts keep
  their role); accounts are created only with `ha_auto_provision` (off by default)
  and never the first one (the setup page makes the admin). Switching the option off
  again is refused (logged) when it would leave no admin a way in. The start script
  only accepts a watch folder that is a real subfolder of `/share` or `/config`
  (after resolving `.`, `..` and symlinks; not the data folder or anything inside
  it, not a folder containing it) and refuses to start otherwise; it changes the
  owner of the watch folder and the data folder themselves only, never recursively.
- **Logs never carry secrets, whatever the log level.** Third-party crates log what
  they put on the wire at debug/trace (WebSocket frames with the Home Assistant
  token, HTTP headers, IMAP/SMTP commands). Whatever `RUST_LOG` (or the add-on's
  `log_level`) says, only Manual Hive's own targets (`manualhive*`) go below `info`;
  everything else is capped at `info`, and the crates known to log wire data
  (tungstenite, hyper, h2, reqwest, rustls, quinn, lettre, async-imap, webauthn-rs,
  tower/axum, ...) at `warn`. Manual Hive's own log lines never contain keys,
  tokens or passwords.
- **Print & handover** (editors): the house binder, handover bundles and the continuity
  kit are made by one background job at a time and kept for an hour, readable only by
  the editor who started them (and admins). "Redact prices and receipts" builds every
  output (binder, facts.json/csv, link pages, file names in the ZIP) from one redacted
  copy of the library: price fields and receipts (files, pinned pages, titles) are left
  out, and every free-text value (device facts, notes, custom fields, essentials, pins,
  error codes, tasks, document and file names, link notes and timestamps) that mentions
  an amount (currency sign, ISO code or currency word next to a number, a price word
  such as "paid" next to a number, "1.299,00", "199,-") is replaced by "[redacted]".
  Device and location names are kept everywhere (also as a cheat sheet's heading).
  Amounts written any other way are not caught,
  so the UI asks people to check free text before sharing. The continuity kit is
  admin-only and is built from the admin's own notes, the admins' names and the public
  address; it never reads passwords, tokens or channel secrets.
- **Slim edition** (anyone signed in who can see the device, readers included; not
  the home-network reader, not share links): the same one-at-a-time job slot, kept
  for an hour, readable only by the person who started it (and admins). It copies
  pages only from file documents of the manual types in the caller's spaces, frozen
  when the job starts; receipts and warranty papers are never included, not even a
  pinned page of one. Bounded so it cannot be used to exhaust the host: at most 32 MB
  of stored PDFs per job (larger documents are left out; each document is imported
  once per job however many pinned pages it has), and every non-admin (readers and
  editors alike) can start at most 6 an hour (429 with `Retry-After`). That hourly
  limit is kept in memory: a restart clears it. Job errors name the document, never a
  path in the store.
- **Files:** uploads are stored content-addressed and read-only; restores check every
  file's hash, sizes, compression ratios and free disk space before writing. The
  database (`manualhive.db` and its `-wal`/`-shm` files) is created readable by the
  server's user only, and a more open one is tightened when the server opens it (if
  that is not allowed, for example a file another user owns, the server logs a warning
  and starts). The server creates a missing data folder private (`0700`); the
  container, the DietPi service and the Home Assistant App also make an existing one
  private. A folder created beforehand keeps its mode (Unraid shares, NAS tools) and the
  server warns at every start while other users can read it: make it private yourself
  on a host with other users (stored files are read-only for
  everyone, so the mirror and export can hard-link them). Backups
  contain password hashes and are created readable by their owner only. They also
  contain the settings database, and with it every write-only secret in plain text:
  notification channel secrets, the IMAP password, the EPREL API key, the Manual
  Beagle token, the OIDC client secret, the Paperless-ngx and Home Assistant tokens
  and the Homebox credentials. Treat a backup like a password store. Nameplate
  photos are re-encoded on the server without metadata, and the phone scanner embeds
  the original photos stripped of their metadata (GPS position, camera details; only
  the orientation is kept).
- **LAN-trusted reader mode** (off by default; an admin turns it on under Manage →
  Settings): requests without any credentials from the listed home-network ranges are
  served as a virtual, read-only reader, with a "Reading on the home network" banner.
  It covers only `GET`/`HEAD` of an explicit allow-list of routes (`LAN_READS` in
  `crates/server/src/lan.rs`: search, devices, documents, pages, PDFs, essentials,
  codes, labels, maintenance); every other route needs a sign-in (default deny).
  Every reader-level read is listed in exactly one of `LAN_READS` and
  `LAN_REFUSED_READS`, and a unit test fails when a new one is in neither, so each
  is a deliberate decision. Guests see no receipts, no warranty papers and no
  purchase prices: receipt and warranty-card attachments, the warranty claim pack
  and the warranty overview need a sign-in; documents typed receipt or warranty are
  left out at the source, inside the search query itself (so totals, language
  counts and pagination never count them and cannot be used to probe what they
  say), in the code index, document and device lists, pins, labels (a label on such
  a page shows as the device's label) and essentials (which lose the link), and are
  answered with 404 (metadata, file, PDF, pages, thumbnails, searching within them);
  a hidden document answers exactly like a missing one (same 404, refused before the
  handler runs; the response can come a few milliseconds sooner, a timing difference
  accepted), and a sticker on one of its pages leads guests to the device;
  purchase prices, repair costs, currency, seller, warranty notes and price-like
  custom fields are blanked in every JSON response, and owner-entered free text
  (notes, essentials, tasks, repair log, code cards, pin and label titles, captions,
  device facts, document titles and file names, link notes; `FREE_TEXT_KEYS`) that
  mentions an amount is replaced with `[redacted]` using the redacted handover's
  detector (a heuristic; manual page text is left alone), including strings in lists
  (synonym terms) and the normalized copies of scrubbed fields; a link document's
  page, which is made of the owner's title, URL, notes and timestamp labels, is
  rebuilt for guests with those scrubbed (the saved web page's own text stays), and
  links whose owner text mentions an amount are left out of guests' search entirely,
  so neither hits nor totals reveal it (the error-code index leaves the same documents
  out, and cards whose code is an amount, so a code like `EUR799` is no probe either;
  URLs are also checked percent-decoded); when a link's URL mentions an amount, its saved
  copy (whose header and links name that URL) answers guests like a missing document
  and its snapshot metadata is blanked; a download whose file name mentions an amount
  is named `document-<id>.<ext>` for guests, which is also filtered for
  hidden documents a second time, and
  those responses are never cached. The Inbox, nameplate drafts, the source watch and
  the list of household members are refused too, and so is every change, every
  editor and admin page (settings, users, tokens, backups, export, the outbound
  ledger, handover and continuity kit, notification channels). A request with an
  `Authorization` header or a valid session is always that user; a wrong token is
  refused, never downgraded. CSRF is unaffected (no unsafe request is ever served
  without a real sign-in). The client address fails closed: it is the TCP peer only
  when the peer sent no forwarding header at all (`X-Forwarded-For`, `Forwarded`,
  `X-Real-IP`, `X-Forwarded-Host`); behind a proxy listed in
  `MANUALHIVE_TRUSTED_PROXIES` it is the nearest untrusted `X-Forwarded-For` hop
  (ports, brackets and IPv6 zone ids stripped), and the request is refused when the
  proxy sent no `X-Forwarded-For`, a hop cannot be parsed or every hop is a trusted
  proxy (the proxy is never the client itself). The settings warn when a range
  contains a trusted proxy. IPv4-mapped IPv6 addresses count as IPv4. Ranges must
  be home-network ranges: `0.0.0.0/0` and `::/0` are refused, IPv4 ranges must lie in
  10/8, 172.16/12, 192.168/16, 100.64/10 (CGNAT, e.g. Tailscale), 169.254/16 or
  127/8, IPv6 ranges in fc00::/7, fe80::/10 or ::1, or be a public IPv6 prefix of at
  least /48 (accepted with a warning). Against DNS rebinding the request must also be
  addressed to a home-network host name: an IP literal, `localhost`, a single-label
  name, a `.local`/`.lan`/`.home`/`.home.arpa`/`.internal`/`.localdomain` name, the
  public sticker address's host or a host the admin lists; and it must not be
  cross-site (`Sec-Fetch-Site` other than `same-origin`/`none`, or an `Origin` whose
  scheme, host or port differs from the request's, is refused). Everyone who can use the listed network (guests on the
  Wi-Fi, a compromised device) can then read the library; leave the mode off if that
  is not what you want.
- **MCP server for AI assistants** (`/mcp`, off by default: while off it answers 404;
  an admin turns it on under Manage › MCP server). With an `mcp`
  token it is read-only: five
  tools (search manuals, look up an error code, list devices, device facts and, only
  while Ask is on, ask the manuals) and nothing that changes data; for `mcp-write` see
  the next entry. *Auth:* only an
  API token created with the scope `mcp` or `mcp-write`, sent as `Authorization: Bearer`; such a
  token works nowhere else (the JSON API answers 403 `token_scope`), and an ordinary
  `api` token is refused at `/mcp` (403 `insufficient_scope`). A token acts at reader
  level whatever its owner's role. A session cookie alone never authorizes `/mcp`
  (cookies are stripped before the MCP layer), so CSRF does not apply; there is no
  OAuth. An optional, separate switch (off by default, with a warning) answers
  requests without any `Authorization` header from the home network as the LAN guest
  above: same ranges, host-name and forwarding rules (the LAN reader's own switch need
  not be on), same hidden documents and redaction, and no Ask; a wrong token is still
  refused. *Requests:* `POST` only (other methods 405), at most 64 KiB, 60 requests a
  minute per token or home-network address (429 with `Retry-After`); `Origin`, when
  sent, must be the server's own or the public base URL's origin (403 otherwise), against
  DNS rebinding from a browser. The stateless MCP 2026-07-28 transport keeps no
  session (`Mcp-Session-Id` is ignored); the protocol headers must match the body
  (400, -32020). *Output:* never receipts, warranty papers or links (the AI-readable
  rule, for every caller), never unreviewed AI figure text, never purchase price,
  currency, seller, warranty notes, price-like custom fields or who a task is assigned
  to. Text that comes from a manual, a document or a model is returned unchanged but
  wrapped in `<untrusted_document_text>` delimiters (a look-alike delimiter inside it
  is defused) and marked `"untrusted": true` in the structured result, and every tool
  description tells the assistant it is data, not instructions. MCP itself makes no
  outbound request; `ask_manuals` is the Ask feature (same switches, per-person limit,
  daily caps, logging and ledger entries tagged `ai`). Look-alike delimiters include
  ones disguised with invisible format characters, fullwidth brackets or HTML
  entities. Device brand, model, serial, type, category, part numbers and shop links,
  which OCR or AI suggestions may have filled in, are marked untrusted too.
- **Assistants that add and edit** (tokens of scope `mcp-write`, created on purpose
  under Manage › MCP server; none exists by default). Such a token reads like an `mcp`
  token and, while its owner is an editor or admin, is offered six more tools: list
  manuals, add a manual by address, request an upload address, edit a manual's title,
  type and device, add a device, edit a device. They act with an editor's rights at
  most, in the owner's spaces, whatever else the owner may do. *Never:* delete
  anything, detach a manual, name or change receipts and warranty papers, set their
  type, touch settings, users or tokens. Adding by address is the URL import with all
  its rules (switch, address checks, redirects, size and type checks, ledger). An
  upload address (`/mcp/upload/<ticket>`) holds a 256-bit ticket that works once within
  15 minutes, is kept in memory as a hash only, is left out of the request log and is
  checked again when the file arrives (MCP on, token not revoked, owner still an
  editor); a token holds at most 20 of them. *Prompt injection:* text in a manual can
  try to talk an assistant into calling these tools. The descriptions tell it not to,
  which a model may ignore, so the damage is bounded instead: wrong titles, wrong
  device facts (the answer lists the value before each change, and every change is in
  the server log with token and tool), unwanted manuals and requests to web addresses
  the assistant was talked into, which could carry text it has read. Give out
  `mcp-write` only to assistants that ask before they act, and use `mcp` elsewhere.
- **PDF folder** (Manage › PDF folder; every part is off until an admin sets it up).
  The manuals as plain files, one folder per room and device. Receipts and warranty
  papers are left out unless the admin includes them, which applies to all three parts.
  - *Served over WebDAV* (`/dav`; 404 while off): read-only (`OPTIONS`, `PROPFIND`,
    `GET`, `HEAD`). Only a token of scope `webdav`, as the password of HTTP Basic or as
    Bearer; never a session cookie, never the home network without a token. It shows the
    spaces of the token's owner. Paths are looked up in a list built from the database,
    never on the disk. Basic sends the token with every request: use HTTPS outside a
    network you trust.
  - *Copied to a folder on the server:* an existing folder outside the data and watch
    folders. Files of every space are written there, readable by whoever the folder's
    own permissions admit. Below it no symbolic link is followed.
  - *Copied to a WebDAV server:* outbound switch `webdav_sync`, every request in the
    ledger, no redirects, addresses checked and pinned per run; the server may be on
    the home network, and over plain `http://` it must be. The password is write-only
    and has to be entered again for another server. Files of every space are sent.
  - Both copies touch only files Manual Hive wrote (a list in the target says which)
    and stop to ask when the list is gone, belongs to another Manual Hive, or most
    files would be removed.
- **Assist in the Home Assistant app** (option `assist_discovery`, off by default;
  outside the app, and inside it while the option is off, nothing of this exists: no
  token, no Supervisor request, no extra `/mcp` access). The server creates one dedicated
  `mcp` token (owned by the oldest enabled admin, reader level), keeps its secret in
  the library's secret store to reuse it across restarts (never logged) and hands it
  with the app's internal address to the Supervisor (`POST /discovery`, service
  `mcp`, logged in the outbound ledger as `ha_app`, with the Supervisor's own token).
  While the admin switch is off, `/mcp` then also answers Home Assistant Core's
  direct address (`MANUALHIVE_MCP_NETWORKS=172.30.32.1`, the hassio gateway; forwarded
  addresses do not count, a trusted proxy such as Ingress `172.30.32.2` is refused),
  but only with the app's own token: every other token, `mcp` ones included, gets the
  same 404 as "switched off". The gateway address can also carry hairpin or
  userland-proxied traffic to the optional direct port, which therefore gains nothing
  but what the secret app token already allows. The home-network no-token mode never
  applies to it. `ask_manuals` through the app token runs as its owner (Ask history,
  per-minute limit and daily cap are the owner's; the server log names the token) but
  keeps its own one-answer-in-flight slot, so it never cancels the owner's web Ask.
  A token revoked by an admin stays revoked (Assist stays
  off); one that expired or whose owner was disabled is replaced at the next start.
  Switching the option off revokes the token and forgets its secret first, then
  deletes the discovery message (the token is revoked even when the Supervisor fails
  to delete it). The app-only `/mcp` path exists only while the option is on: a stale
  published token is not served once it is off, whatever `MANUALHIVE_MCP_NETWORKS`
  says.
- **Home Assistant integration tokens** (scope `home-assistant`). Nothing exists
  until an admin creates such a token (Manage › Home Assistant › Tokens for Home
  Assistant, or `POST /api/tokens` with `"scope": "home-assistant"`) and someone adds
  the Manual Hive integration in Home Assistant with it. Such a token may do exactly
  two things: `GET /api/ha/summary` (and `HEAD`), at reader level, and `POST
  /api/tasks/{id}/done` (mark a reminder done), only when its owner is an editor or
  admin (the normal reminder rule; a reader-owned token gets 403) and logged in the
  device history as "<owner> (Home Assistant)"; the same reminder sent again on the
  same day through such a token (a retry, a double tap) adds no second history entry.
  Every other route under `/api`,
  public ones included, answers 403 `token_scope` before its handler runs (a
  route-layer guard plus the extractor), and `/mcp` answers 403
  `insufficient_scope`. The summary lists devices with a manual (name, location path,
  warranty end, pinned pages, the next reminder, app links), household counts and
  every reminder (title, device, due date, interval). It never contains receipts,
  warranty papers or links (not even as pinned pages), prices, currencies, sellers,
  warranty notes, custom fields, serial or model numbers, task notes or assignees. It
  is refused to the home-network guest and answered to signed-in readers. It
  carries a strong `ETag` (`Cache-Control: private, no-cache`; `If-None-Match` gives
  304 without a body). Device names, location names and pin titles are written by
  people in the household; the Lovelace card sets them as text, never as HTML. The
  card opens pages through Home Assistant Ingress (`supervisor/ingress/*`, which Home
  Assistant allows only to users who may open the app) or at the address Manual Hive
  gave; only `/device/<id>` and `/view/<id>#page=<n>` paths are followed. The
  integration creates only its own devices (its own identifiers, no connections) and
  never attaches entities to, or changes, other integrations' devices or entities.
  The summary also carries the server's random `instance_id` (made once, kept in the
  settings): the integration's unique id, so one server reached by two addresses is
  one entry. It is not a secret and grants nothing.
- **Sign-in beyond passwords** (Manage → Sign-in, admins). Password sign-in always
  works for admins and can be switched off for readers and editors. Any change that
  would take away the last working way in of every enabled admin is refused (409
  `would_lock_out`), checked in the same transaction as the change: Manage → Sign-in,
  the public address, the outbound `sign_in` switch, deleting a passkey, unlinking an
  account, and changing, disabling or deleting a user. Only ways in that work right
  now count: a password, a passkey of the current relying party, a linked account of
  the configured provider while OIDC is on and usable, the trusted header only while
  it is on and trusted proxies are set. A change is not refused when no admin had a
  way in before it (so a broken setup can still be repaired over an API token). If
  you are locked out anyway, stop the server and run on the same data directory
  `manualhive admin reset-password <username>` (prints a new random password, enables
  the account, ends its sessions) or `manualhive admin enable-password-login`
  (password sign-in for everyone again). These need access to the data directory,
  nothing over the network. Each run is logged as a warning at the next server start
  and kept (the last 50) as an audit record that admins see under **Manage →
  Sign-in** (`GET /api/settings/sign-in/recovery`, admins only, never served to the
  home-network guest). How a request is authenticated, in order: an `Authorization`
  header; the trusted header (below); the session cookie; the LAN reader. A real
  session therefore always beats the LAN virtual reader.
  - *OpenID Connect* (off by default; one admin-configured issuer, e.g. Pocket ID,
    authentik, Authelia, Keycloak): discovery, authorization code with PKCE (S256),
    `state` bound to the browser by a short-lived `HttpOnly` cookie (10 minutes, used
    once) and a `nonce`. The ID token is verified with the provider's JWKS (RSA,
    RSA-PSS, ECDSA P-256/P-384, Ed25519 via `ring`); `none`, HMAC (`HS*`), symmetric
    JWKs and `crit` headers are refused. Checked: `iss` exactly, `aud` (and `azp` when
    there are several audiences or `azp` is present), `exp`/`nbf` with 60 s leeway,
    `iat` not in the future, the nonce. An unknown `kid` refetches the JWKS at most
    once a minute (key rotation); discovery and the JWKS are fetched by one request at
    a time (concurrent sign-ins wait for it), a rediscovery reuses keys fetched less
    than a minute ago, and a failed discovery is remembered before it is sent and
    retried only after a backoff (doubling up to 5 minutes), so a flood of sign-in
    starts sends at most one request to the provider. Starting a provider sign-in and
    asking for a passkey challenge are limited to 30 per minute per client address
    (redirect with `rate_limited` / 429). The state cookie has no `Path`, so it
    follows any path prefix of the public address. Accounts are linked by (issuer, subject); a first
    sign-in links to an existing person by e-mail only when an admin enabled it and the
    token says `email_verified: true`, and never to an admin (an admin links their own
    account under Your account; linking starts with a signed-in, CSRF-protected POST,
    not a link); accounts are created only with auto-provisioning
    on (off by default, default role reader, optional group → role mapping). The
    client secret is write-only (never returned, never logged, scrubbed from errors)
    and must be typed again when the issuer's origin changes. Every request to the
    provider goes through the outbound module and the ledger (feature `sign_in`); the
    issuer may be in the home network, but only its exact origin gets that exception
    and every redirect hop is checked again. The redirect address is the public
    address followed by `/api/auth/oidc/callback`, so OIDC needs a public address.
  - *Passkeys* (WebAuthn, `webauthn-rs`): the relying party ID is the public address's
    host (any path prefix is irrelevant) and its origin the only accepted origin; each
    passkey remembers the relying party it was made for and is neither offered nor
    accepted (nor counted as a way in) after the public address moves to another host; user verification is required; a
    signature counter that does not increase is refused as a possible clone; each
    challenge is used once within 5 minutes. People can add several, name and delete
    them; the last way to sign in cannot be deleted. A passkey can be registered as a
    *reader device* (a shared kitchen tablet): signing in with it starts a session
    capped to the reader role with a sliding lifetime of one year (the cookie is
    renewed with a fresh one-year `Max-Age` at most once a day while it is used), and
    that session
    cannot manage passkeys, linked accounts or the password (403
    `full_sign_in_required`). Deleting such a passkey signs its devices out.
  - *Trusted header* (off by default): a forward-auth proxy (Authelia, authentik …)
    passes the username, by default in `Remote-User`. The header is believed only
    when the TCP peer is in `MANUALHIVE_TRUSTED_PROXIES` (the same list and parsing
    as for `X-Forwarded-For`), appears exactly once and is a valid username; from any
    other peer it is ignored, and Manage → Sign-in warns when no trusted proxies are
    set. It maps to the user with that username (accounts are created only with
    auto-provisioning on); a disabled account is refused. Nothing is stored in the
    browser, and CSRF rules apply as for cookies. Make sure the proxy strips the
    header from client requests.
- **Service worker:** caches the app's own static files. Offline copies of favorite
  devices (their API data, pinned pages and those PDFs) are stored in the browser by
  the page itself (Cache Storage `manualhive-offline`, within a storage budget) and
  only served by the worker when the network is unreachable; the worker never stores
  API responses on its own and leaves every other API call, downloads and unsafe
  requests alone. Removing a favorite evicts its copy; signing out (or another user
  signing in on the same browser) deletes all offline copies. Visiting as the
  home-network reader leaves them alone (it neither reads nor writes them).
- **Container:** the server runs as an unprivileged user (see below); base images are
  pinned by digest.
- **Running it:** the server never runs as root. The container image starts as root
  only to hand `/data` to `PUID:PGID` (default 1000:1000; 0 refused) when it belongs to
  someone else, without following symlinks (`find -xdev … -execdir chown -h`, never a
  blind recursive chown, never outside `/data`), then drops privileges with `setpriv`
  (`--no-new-privs`, supplementary groups cleared); started as another user it runs
  directly. The native DietPi/Debian install runs a systemd service as the
  `manualhive` system user with `ProtectSystem=strict` (writable: only the data and
  watch folders), `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `NoNewPrivileges`,
  no capabilities, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6`,
  `MemoryDenyWriteExecute` and `SystemCallFilter=@system-service ~@privileged`
  (checked against the server, its sanitiser child, PDFium and tesseract). The Home
  Assistant App re-checks its folders after creating them and changes the owner of
  the two folders only (`chown -h`). The store packages (see
  [platform guides](docs/README.md#platform-guides)) keep this: the Unraid template drops every
  capability but the five the entrypoint needs and sets `no-new-privileges`; the
  Umbrel app runs as `1000:1000` with no capabilities behind Umbrel's login; the
  YunoHost package runs the DietPi service's sandbox on `127.0.0.1` behind the
  YunoHost login, with NGINX as the one trusted proxy, and creates the admin account
  at install (no open setup page).

### Space isolation

A space is a separate household inside one installation. For everyone but admins a
space is visible only with a membership; the effective role there is the lower of
the membership role and the person's own role (a plain membership is `editor`, so it
follows the person's role; `reader` limits them to reading there). What that
guarantees:

- **By id:** every route that names an item (device, document and its file, page
  images and text, location, label, task, note, pin, code card, consumable, log
  entry, attachment, house essential, nameplate photo, AI text and suggestions)
  resolves the item's space before the handler runs and answers 404 when the caller
  is not a member there (as if it did not exist), 403 `space_read_only` for a change
  in a space where they are a reader. A test fails when a new route with a path
  parameter is not classified.
- **Lists and search:** lists, the Tantivy search (a `space` field filter), error
  codes, Ask and the semantic search are filtered to the caller's spaces. Embedding
  candidates are filtered in the vector scan, before any vector is scored, and only
  pages of the caller's spaces are sent to a reranker or a chat model.
- **References:** nothing of one space can point into another (a device's location,
  a location's parent, a house essential's location or document, the document of a
  task, pin, note or code card): the API refuses it as "not found", and database
  triggers refuse it on every write path.
- **Elsewhere:** MCP tools and `home-assistant` tokens act with their owner's
  spaces (the Home Assistant app's Assist token belongs to an admin: every space);
  the home-network reader sees the first space; reminders, warranty and link-rot
  messages on personal channels go only to people who can see the space; house
  binders, handover bundles and slim editions hold the caller's spaces.
- **Not isolated:** admins see every space; backups, the export, the folder mirror
  and admin-configured household channels (webhooks, Home Assistant) are
  installation-wide. A file, Paperless-ngx document, nameplate photo or Home
  Assistant device already in a space the caller cannot see is refused with 409
  `stored_elsewhere` (files are stored once per installation), so an editor can learn
  that the same thing exists somewhere, not where or what it holds. Links are saved
  once per space, so a saved URL tells nothing about other spaces.
- **Moves:** a document moves to another space with its device, or when an Inbox
  document is filed under a device of another space; both take edit rights in both
  spaces. Task assignees must be able to see the task's space, and the brands listed
  to non-admins are those of devices in their spaces.

### After a restore

`manualhive restore` ends every session and revokes every share link in the backup.
Passwords, passkeys, disabled accounts and API tokens return to their state at the time
of the backup, so a token revoked since works again: the command names the active ones,
to be revoked by hand if unwanted. A restore made outside Manual Hive ends nothing.

### Share links

Share links let people without an account read one device, location or space. They
are off until an admin switches them on (`/api/settings/share-links`); while off,
every `/s/...` request gets the same 404 as an unknown link.

- **Secret:** 256 random bits (base64url, 43 characters) from the OS generator, shown
  once at creation; the database holds only its SHA-256 hash, looked up by equality.
  The secret is the only credential; links expire after at most 90 days and can be
  revoked at once. **`manualhive restore` revokes every link in the backup** (share links and
  technician passes, expired ones included; rows and view logs stay): a backup can be
  older than a revocation, and a restored copy can run next to the original, so
  without this a revoked link would work again. Revoking rather than switching the
  feature off means switching it on again revives nothing. `manualhive restore`
  prints how many active links it revoked; when it revoked any, the count is kept as an
  audit record (logged as a warning at the next server start) and admins see it next
  to the share-link switch until they dismiss it. A restore that revoked nothing
  records nothing. **Restores outside Manual Hive revoke nothing:** a Home Assistant
  backup restore, an Unraid appdata restore or a copied data folder cannot be told
  from a normal start, so links in them keep working; the [sharing guide](docs/guide/sharing.md), the add-on DOCS and
  the Unraid README tell users to revoke links themselves after such a restore. Creating, listing, revoking and reading the view log take an
  editor of the link's space (admins: any space); readers and other spaces get 403 or
  404 as for any item.
- **What a guest gets:** server-rendered, read-only HTML built from the same redaction
  choke point as handover bundles (`handover/redact.rs`, `for_guests`): notes (amounts
  redacted), house essentials and http(s) official links; manual pages only when the
  link includes files, as page images rendered per request (not cached), and the
  original PDF only when the link allows the download. Receipts, warranty papers,
  prices, sellers, serials, custom fields, assignees, attachments, tasks, AI text,
  search and other spaces are never served. Only documents of the link's space that
  are linked to a shared device or referenced by a shared house essential are
  reachable; any other id, page number or path gives the identical 404.
- **Headers:** `X-Robots-Tag: noindex, nofollow, noarchive`, `Referrer-Policy:
  no-referrer`, `Cache-Control: no-store`, `Cross-Origin-Resource-Policy:
  same-origin`, a CSP without scripts (`default-src 'none'`, one hashed style), the
  PDF with a sandbox CSP and `Content-Disposition: attachment`. No cookie is ever set;
  the service worker never caches `/s/` addresses.
- **Guessing:** unknown, expired, revoked and switched-off links all give byte-identical
  404s. 30 misses within 10 minutes from one address (an IPv6 /64) answer 429 for every
  `/s/` request from it until the window ends.
- **View log:** time, what was opened, and a coarse browser family and OS taken from
  the User-Agent; no IP address, no full User-Agent. The newest 200 views per link are
  kept. Guests write nothing else (no ledger, no jobs, no document changes).
- **Moves:** links follow their space; a device moved to another space loses its
  links (database trigger), and a link can only target items of its own space.
- **Scope of a device link:** the device, its documents and only the house essentials
  that reference one of its documents (not every essential at its location, which may
  hold an alarm code). Location and space links show their location's essentials.
- **Methods:** any method but GET and HEAD on a `/s/...` address answers the same
  guest 404 (with the guest headers), so no 405 tells that a route exists.
- **Logs:** the request log writes share-link paths as `/s/<redacted>/…`; the secret
  never reaches a log line.
- **Shown address:** the full link is built from the saved public base URL; without
  one, from the request's `Host`/`X-Forwarded-*` only when the peer is a trusted proxy,
  else the app shows the path on the address the creator opened it with.
- **Proxies:** the guessing limit counts per client address. Behind a reverse proxy
  that is not listed in `MANUALHIVE_TRUSTED_PROXIES`, every guest shares the proxy's
  address, so 30 wrong guesses by anyone lock out all guests until the window ends.
  The limiter tracks at most 10,000 addresses; when full of live windows it drops the
  oldest, which can reset one counter (accepted: 256-bit secrets cannot be guessed).

### Technician pass

A technician pass is a share link of the kind `technician` (`kind` column, migration
0036) with every property above: same secret, switch, creators, identical 404s,
headers, guessing limit, revocation, list and view log. In addition:

- **One device, 14 days:** the server and a database trigger refuse a pass for
  anything but one device, longer than 14 days, or a note on any other kind of link.
- **Only here:** the serial number and the nameplate photo of the pass's own device.
  The guest library still comes from `for_guests` (which drops serials and photos);
  `redact::for_technician` adds the device's serial and its device log: date, kind and
  description, a description that mentions an amount, the device's seller or any
  household member's username, display name or a part of either (whole words;
  case-insensitive from 4 characters, shorter parts such as "Bo" or "Max" only as
  written with a capital or in capitals, so "max spin" stays; generic usernames and
  name parts such as "admin", "user", "root", "guest", "test" or "home" are never
  redacted on their own) replaced as a whole by "[redacted]", never the cost, currency, who did the work or who wrote the entry
  (newest 50 entries). The device name and the location label are shown with the
  same names taken out word by word (`redact::without_names`: "Ben's room" becomes
  "[redacted]'s room"), so the label stays useful. No house essentials or household
  notes are shown.
- **Nameplate photo** (`/s/{secret}/nameplate`): the device's first nameplate photo,
  else its device photo; checked against the link on every request (expiry,
  revocation, switch, device still in the space), read under the single photo permit.
  Before the photo is decoded its header is read: a stored file over 8 MiB or wider or
  taller than 3000 px is treated as no photo (no `<img>` on the page, the same 404 as
  an unknown link), so a stored image cannot make the server decode a huge bitmap. It is
  decoded with the upload limits and re-encoded as a JPEG (≤ 2000 px) without EXIF,
  GPS or any other metadata, `Cache-Control: no-store`. Any other link type gets the
  404 there.
- **Note:** the creator's free text, at most 1,000 characters, no control characters
  other than line breaks and tabs and no invisible format or text-direction characters
  (Unicode Cf such as U+202E, except the joiners emoji need); HTML-escaped on the page.
  The recipient is refused with any of these as well.
- **No `Allow` header:** `/s/…` answers other methods with the same 404 as an unknown
  link and with exactly the same headers.

### Highlights and sticky notes

- **Stored apart** in the `annotations` table (migration 0037), never written into the
  PDF. Each belongs to a document and through it to the document's space: the route
  guard answers 404 for a space the caller cannot read and 403 `space_read_only` for
  changes in a space where they are a reader. Global readers cannot create any.
- **Private ones** ("only for me") are returned by the API to their author only. For
  everyone else, admins included, they are absent from lists and their id answers the
  same 404 as a missing one (the guard's space lookup ignores private rows, so it tells
  nothing either). Only the author may change or delete them, or make one private or
  shared again. When the author's account is deleted, their private ones are deleted
  (database trigger). **They are not secret from the server's operator:** backups and
  the database file contain them in plain text, because those are the household's own
  copies of its data. The offline export (`annotations.json`, device pages) leaves
  them out unless an admin ticks "Include private annotations" under Manage ›
  Settings › Offline copy (off by default, saved), since exports are often
  copied to shared drives.
- **Edits by others:** a household annotation changed by someone other than its
  author shows "edited by <name>" (migration 0038), so a note never reads as the
  author's words after someone else rewrote it. Only the author rewriting the text
  clears it; changing only the privacy does not.
- **Never shown to guests:** share links, technician passes and the home-network
  read-only mode have no route to them (the LAN guest answers 401 for both read
  routes); MCP tools and AI features never read them.
- **Input:** comments and notes at most 2,000 characters, no control characters but
  line breaks and tabs, no invisible format or text-direction characters; at most 100
  per person per page; unknown JSON fields are refused. A highlight's quoted text must
  match the stored words of the page (409 otherwise). The UI renders all text as text,
  never as HTML.

### Recall alerts

- **Off by default** (outbound switch `recall`, Manage › Recalls or Settings ›
  Internet access). With it off no request is made at all, scheduled or "Check now";
  a run in progress stops before its next request when it is switched off.
- **What is sent: nothing about your devices.** Recall lists are downloaded and
  matched on this server. The US CPSC service
  (`www.saferproducts.gov/RestWebServices/Recall`) is asked for a date window only
  (`format=json&LastPublishDateStart=…&LastPublishDateEnd=…`); the EU Safety Gate
  downloads (`ec.europa.eu/safety-gate-alerts/api/download/weeklyReport/…`) for the
  weekly report list and reports by their number. No device names, brands, models,
  serials or barcodes; no cookies, no key. Requests carry the generic Manual Hive
  User-Agent. Pictures in the notices are never fetched or stored.
- **Outbound rules:** every request goes through the outbound module (each host and
  redirect hop vetted, connection pinned to the vetted address, no system proxy,
  connect and total timeouts) and is written to the ledger under `recall` (address
  without the query string). One request at a time, 2 s apart; at most 9 CPSC windows
  (the first run reads two years) and 61 Safety Gate requests (the list and at most 60
  new weekly reports from the last year) per run. Answers are capped (CPSC 8 MiB per
  window, Safety Gate list 4 MiB, report 8 MiB). Any error (HTTP status, timeout,
  oversize, unreadable answer) ends that source's run: it is recorded and shown as
  "source unavailable" with the last success, and retried at the next weekly run or
  an admin's "Check now" (at most every ten minutes). A Safety Gate report that fails
  three times is given up. The weekly run waits while documents are being processed.
  `MANUALHIVE_RECALL_CPSC_URL` / `MANUALHIVE_RECALL_SAFETY_GATE_URL` (environment,
  not the admin UI) point the check elsewhere (a mirror, tests); the address rules
  still apply.
- **Parsing:** JSON is read field by field (anything of an unexpected type is
  ignored); the Safety Gate XML is parsed without DTD support (a DOCTYPE is refused,
  so no entities and nothing external are ever loaded), with a node limit, and must
  have the `Safety-Gate` root. Report ids are taken from the listed URL's path only;
  the listed URL itself is never followed. Only `https://ec.europa.eu` alert pages
  and http(s) CPSC links are kept as official links; the UI renders every text as
  text.
- **Stored:** source, id, date, title, brand/manufacturer, product name, model and
  free-text description (cut to fixed lengths), barcodes, hazard, remedy, official
  link. Notices older than five years, and the oldest beyond 20,000, are dropped
  unless a device is matched with them (so a dismissal outlives a re-download).
- **Suggestions only:** matches are never applied automatically. Only admins and
  editors of the device's space see open suggestions and can confirm or dismiss
  them; a dismissed recall is never suggested again for that device. Readers (and
  the home-network guest) see confirmed recalls of devices they can see. Share
  links, technician passes, MCP and Home Assistant never show recalls. New
  suggestions are sent once per device and recall through the notification channels
  carrying "Possible product recalls": personal channels reach admins and editors of
  the space only (on a shared Gotify app, Apprise target or ntfy topic, whoever reads
  it sees the message); webhooks and Home Assistant carry every space's.

### Outside-facing routes

Every address that answers without a signed-in session. The list is enforced by
`crates/server/tests/outside_routes.rs`: a route documented as public (or for MCP /
Home Assistant tokens) that is not in this table fails the build, and every other
documented route is probed without credentials and must answer 401. All responses
carry the headers of "HTTP hardening" above (CSP, `nosniff`, `Referrer-Policy:
same-origin`, `X-Frame-Options: SAMEORIGIN`); the rows say what is added.

| Route | Auth | Rate limit | Extra headers | What leaks if misconfigured |
| --- | --- | --- | --- | --- |
| `GET /api/health` | none | none | API CSP | name and version only |
| `GET /api/openapi.json` | none | none | API CSP | the API's shape (public anyway) |
| `GET /api/setup`, `POST /api/setup` | none; POST works only while no account exists (checked again in a write transaction) and only under a home-network host name or through a trusted proxy (403 `setup_host`) | password hashing bounded by the hashing permits | API CSP | before the first account, whoever reaches the server first becomes admin: finish setup before exposing it |
| `POST /api/auth/login`, `POST /api/auth/passkey` | password / passkey | 5 failures per user and address, 50 per user, 20 per address per 15 min (in memory) | session cookie `HttpOnly; SameSite=Lax`, `Secure` behind HTTPS | whether sign-in failed; usernames are not confirmed |
| `POST /api/auth/logout` | the session cookie, if any | none | clears the cookie | nothing |
| `GET /api/auth/methods` | none | none | API CSP | which sign-in methods are on and the OIDC provider's display name |
| `GET /api/auth/oidc/start`, `GET /api/auth/oidc/callback` | OIDC state, PKCE, nonce, ID-token checks | starts 30 per address per minute, pending sign-ins bounded | redirect only | none beyond the provider's address |
| `POST /api/auth/passkey/options` | none (a challenge) | 30 per address per minute, ceremonies bounded | API CSP | an account with passkeys gets its credential ids (WebAuthn's usual trade-off); unknown names and names without passkeys get the same answer |
| `GET /api/ha/summary`, `POST /api/tasks/{id}/done` | `home-assistant` token (else session / `api` token) | none (SHA-256 token lookup) | API CSP | with a leaked token: device names, due reminders and the instance id of the owner's spaces; mark a reminder done if the owner is an editor |
| `GET /share`, `POST /share` | GET: none (redirect); POST: parks files only for a signed-in editor, cross-site POSTs refused | upload size limit | `303` only | nothing without a session |
| `POST /mcp` (other methods 404/405) | `mcp` or `mcp-write` token as Bearer only, never the cookie; 404 while MCP is off; origin check | 60 requests per token per minute (admin setting) | `no-store` | with a leaked token: reader-level search, codes, device facts and Ask in the owner's spaces; never receipts, prices, annotations; an `mcp-write` token also adds and edits manuals and devices (never deletes) |
| `PUT /mcp/upload/{ticket}`, `POST /mcp/upload/{ticket}` | a 256-bit one-time ticket (15 minutes) handed to an `mcp-write` token; anything else is the same 404 | at most 20 open tickets per token; upload size limit | `no-store` | with a leaked unused ticket: one file added to the library |
| `GET /dav`, `GET /dav/`, `GET /dav/{*path}` (also `OPTIONS`, `PROPFIND`; other methods 405) | `webdav` token as Basic password or Bearer, never the cookie; 404 while off | none (SHA-256 token lookup) | `no-store`; files `private, no-cache` | with a leaked token: every manual file in the owner's spaces, with receipts and warranty papers only if the admin includes them |
| `GET /s/{secret}`, `GET /s/{secret}/manual/{doc}`, `GET /s/{secret}/manual/{doc}/page/{page}`, `GET /s/{secret}/manual/{doc}/file`, `GET /s/{secret}/nameplate` | the 256-bit link secret; switch "Share links" off: 404; every other method: the same 404 | 30 misses per address (or IPv6 /64) per 10 min, then 429 for every `/s/` request from it | `X-Robots-Tag: noindex`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store`, strict CSP without scripts, no cookies | with a leaked link: what it shares until it expires or is revoked (notes, essentials, official links, page images if chosen; a technician pass also the serial, photo and redacted fault history). Behind a proxy without `MANUALHIVE_TRUSTED_PROXIES`, all guests share one address, so one guesser can lock every guest out |
| `GET /go/{id}`, `GET /go/{id}/` | none (sticker codes are printed) | none | API CSP, `303` | that a sticker code exists and its device or page id; the app then asks for a sign-in |
| Static assets and the app shell (every other non-`/api`, non-`/s` path) | none | none | app CSP with script hashes; hashed assets cached immutable | the app's code only, no data |
| `/api/*` in `LAN_READS` (GET/HEAD) | none, only from the networks an admin listed for the home-network reader (off by default) | none | API CSP | everything a reader sees in the first space, without receipts, warranty papers, prices, sellers, annotations; listing a public network or `0.0.0.0/0` exposes that |
| Home Assistant app: Ingress (`/api/hassio_ingress/<token>/…` on Home Assistant's side) | Home Assistant's session; with `ha_auto_login`, the `X-Remote-User-*` headers, honoured only from 172.30.32.2 (`MANUALHIVE_TRUSTED_PROXIES`) | as sign-in | as above, framed by Home Assistant's origin | if the app's port is published and the trusted proxy set too wide, a client could claim a username |
| Trusted-header sign-in (forward-auth proxy) | `Remote-User`-style header only from `MANUALHIVE_TRUSTED_PROXIES`, off by default | none | as above | a proxy that does not strip the header, or a too-wide `TRUSTED_PROXIES`, lets anyone claim a username |

There are no inbound webhooks: notifications, e-mail import (IMAP) and integrations
only make outbound requests. Unknown `/api` paths answer a JSON 404, unknown `/s/`
paths the guest 404.

### API token scopes

Every API token has exactly one scope, chosen when an admin creates it: `api` with
`POST /api/tokens`, `mcp` and `mcp-write` under Manage › MCP server, `webdav` under Manage › PDF folder,
`home-assistant` under Manage ›
Home Assistant › Tokens for Home Assistant (or `POST /api/tokens` with `"scope"`). Tokens are shown once, stored only as SHA-256 hashes, sent as
`Authorization: Bearer`, and can be revoked at once; a token never does more than its
owner's role allows, and a disabled owner disables it.

| Scope | Where it works | What it can do | Everywhere else |
| --- | --- | --- | --- |
| `api` (default) | The JSON API under `/api` | Whatever its owner's role may do in the app (reader, editor or admin) | `/mcp`: 403 `insufficient_scope` |
| `mcp` | `/mcp` only, while the MCP server is on (else 404) | Read at reader level whatever the owner's role: search manuals, look up codes, list devices, device facts, and Ask while Ask is on; nothing that changes data; never receipts, warranty papers, links or purchase details | `/api`: 403 `token_scope` |
| `mcp-write` | `/mcp` only, like `mcp` | Everything `mcp` may; while its owner is an editor or admin also add manuals (by address or upload) and add and edit devices and manuals in the owner's spaces; never delete | `/api`: 403 `token_scope`; `/dav`: 401 |
| `webdav` | `/dav` only, while it is on (else 404) | Read the manual files in the owner's spaces | `/api`: 403 `token_scope`; `/mcp`: 403 `insufficient_scope` |
| `home-assistant` | `GET`/`HEAD /api/ha/summary` and `POST /api/tasks/{id}/done` | Read the summary at reader level; mark a reminder done only when the owner is an editor or admin (logged as "<owner> (Home Assistant)") | Every other `/api` route: 403 `token_scope`; `/mcp`: 403 `insufficient_scope` |

The Home Assistant app's Assist token (option `assist_discovery`, above) is an
ordinary `mcp` token that the server creates and revokes itself; while the admin MCP
switch is off it is answered only from Home Assistant Core's internal address.

Known limits: PDFium parses uploaded PDFs inside the server process (bounded by page,
text, object and pixel limits, but a memory-safety bug in PDFium would affect the
server; the service and container hardening above limit what it could do); the login
throttle and the slim edition's hourly limit are in memory (a
restart clears them); passwords have
no second factor of their own (use passkeys, or an OpenID Connect provider that asks
for one); HTTPS is up to your reverse proxy. The amount detection that keeps prices
out of redacted handover bundles and away from the home-network guest is a heuristic:
amounts written in an unusual way (spelled out, without a currency or price word) are
not caught, and manual page text is never scrubbed. The LAN-trusted reader mode trusts
everyone who can use the listed networks.
