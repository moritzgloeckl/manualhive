# Manual Hive for Home Assistant

Manual Hive keeps your appliance manuals, receipts and warranty papers in
one searchable library. This app runs it on your Home Assistant machine and
shows it in the sidebar ("Manuals") through Ingress.

## Installing

Home Assistant reads an app repository from the root of a Git repository
(`repository.yaml` at the top). Manual Hive keeps its app files in
`deploy/home-assistant/` of its main repository, so use one of these:

- **App repository with published images (recommended):** the release
  workflow publishes the app image for each architecture
  (`ghcr.io/moritzgloeckl/amd64-manualhive-ha`,
  `ghcr.io/moritzgloeckl/aarch64-manualhive-ha`) and
  `scripts/ha-addon-repo.sh moritzgloeckl <folder>` lays out a separate app
  repository whose `config.yaml` names that image (`image:` key), so the
  Supervisor pulls instead of building. GitHub creates these packages as
  private; the publisher must make both public once (*Packages → Package
  settings → Change visibility*), or the Supervisor's pull fails. Push that folder as the root of its
  own repository (for example `moritzgloeckl/manualhive-ha`) or of an orphan branch,
  then add its URL under **Settings → Apps → App store → ⋮ → Repositories**
  and install *Manual Hive*.
- **Local app (build on the machine):** copy the folder
  `deploy/home-assistant/manualhive` into the `addons` folder of your Home
  Assistant machine (for example with the Samba or SSH app), then open
  **Settings → Apps → App store**, choose **Check for updates** in the menu,
  and install *Manual Hive* from *Local apps*.

Without the `image:` key (the local app), the app's `Dockerfile` builds on
the main Manual Hive image (`BUILD_FROM`, default `manualhive:latest`): build
that first on the machine (`docker build -t manualhive:latest .` in the
repository root) or set `BUILD_FROM` to a published image such as
`ghcr.io/moritzgloeckl/manualhive:<version>`. Supported: `amd64` and `aarch64`
(Raspberry Pi 4/5 with a 64-bit system).

## First start

1. Start the app and open **Manuals** in the sidebar (or **Open web UI**).
2. Create the first account on the setup page: it is the Manual Hive admin.
   With "Sign in with Home Assistant" on, choose the same username as your
   Home Assistant user.
3. Add manuals: upload PDFs, drop them in the watch folder, import them from
   a URL, Paperless-ngx or Homebox.

## Options

```yaml
log_level: info
watch_folder: /share/manualhive/inbox
ha_auto_login: false
ha_auto_provision: false
assist_discovery: false
```

- **`log_level`** (`trace`, `debug`, `info`, `warn`, `error`; default
  `info`): how much the server writes to the app's log.
- **`watch_folder`** (default `/share/manualhive/inbox`): PDFs and photos
  put here are imported automatically. It must be a subfolder of `/share`
  or `/config` (not `/share` or `/config` itself, not the data folder
  `/config/data` or anything inside it; symlinks, `.` and `..` are resolved
  first). It is created if it is missing. The app refuses to start with any
  other value; the log says why. Only the folder itself is handed to the
  server's user, never its contents or parent folders. With the Samba app,
  `/share` is the `share` folder.
- **`ha_auto_login`** (default `false`): sign in with Home Assistant. When
  you open the panel, Home Assistant's Supervisor tells the app who you are
  (`X-Remote-User-Name`, `X-Remote-User-Display-Name`); Manual Hive signs you
  in as the account with the same username. Accounts keep their role
  (reader, editor, admin). Without a matching account you see the normal
  sign-in page. This uses Manual Hive's trusted-header sign-in, limited to
  requests from the Supervisor (`172.30.32.2`); the Supervisor removes these
  headers from what your browser sends and sets them itself. You can see the
  result under **Manage → Sign-in**; changes you make there to the trusted
  header are replaced at the next start while this option is on.
- **`ha_auto_provision`** (default `false`, only with `ha_auto_login`): Home
  Assistant users without a Manual Hive account get one, with the default
  role set under **Manage → Sign-in** (reader unless you change it). The
  very first account is never made this way: it is the admin you create on
  the setup page. Leave it off if not everyone in Home Assistant should see
  your receipts and warranty papers.
- **`assist_discovery`** (default `false`): offer Manual Hive to Home
  Assistant's Assist (see [Assist / voice](#assist--voice)). Turning it on
  is the only step on the Manual Hive side. While it is off nothing of this
  happens: no token, no request to the Supervisor, nothing extra answers on
  the internal network. Switching it off again withdraws the offer at the
  next start and revokes the app's Assist token; the Model Context Protocol
  entry in Home Assistant then stops working and can be deleted.

Turning `ha_auto_login` off again switches trusted-header sign-in off at the
next start (and with it account creation through it). It does not bring back
trusted-header settings you had before you turned the option on: the header
names stay those of Home Assistant, and you can change them under **Manage →
Sign-in**. If switching it off would leave no admin a way to sign in (for example the only
admin has no password), it stays on and the log says so: give an admin a
password first (**Your account**), or run
`manualhive admin reset-password <name>` in the app's container.

## Where your data is

- The library (database, files, search index, backups) is in the app's
  config folder: `/config/data` inside the app, `addon_configs/…_manualhive/data`
  on the host. Home Assistant backups of the app include it. The app is
  backed up cold: Home Assistant stops Manual Hive for the backup and starts
  it again afterwards, so the copy of the database is consistent; the library
  is not reachable for that time.
- **After restoring a Home Assistant backup, revoke your share links and
  technician passes.** Only `manualhive restore` revokes them by itself; a Home
  Assistant restore looks like a normal start, so links in the backup (also ones
  you revoked after the backup was made) work again until you revoke them on the
  card where they were made.
- The watch folder is in `/share` (see the option).
- Memory: the app used about 90 MiB at its peak while importing 3,000 pages in
  our measurement (about 45 MiB when idle); OCR runs as separate tesseract
  processes (about 45 MiB each, two at a time). It fits a 2 GB Raspberry Pi next
  to Home Assistant; no setting is needed. Numbers and method:
  `docs/performance.md` in the Manual Hive repository.

## Home Assistant coverage

**Manage → Home Assistant** shows how many of your Home Assistant devices
have no manual in Manual Hive, and lets you create a device from one (name,
manufacturer, model, area → location) or link it to an existing device.

1. In Home Assistant, open your profile → **Security** → **Long-lived access
   tokens** → **Create token**.
2. In Manual Hive, **Manage → Home Assistant**: enter Home Assistant's
   address and the token. Inside this app the address
   `http://homeassistant:8123` usually works (the Supervisor's internal
   name); otherwise use the address you open Home Assistant with.
3. Switch on **Integrations** under **Manage → Settings → Outbound
   requests** (off by default).

The token is write-only: it is never shown again and never written to logs.
Changing the address needs the token again. Manual Hive only reads Home
Assistant's device and area registries over the WebSocket API; it never
changes anything in Home Assistant.

## Network and security

- Only Ingress is used; by default no port is opened. To reach Manual Hive
  directly (for example for QR stickers on appliances, which need an address
  that works without a Home Assistant login), enter a host port for
  `8099/tcp` under the app's **Network** settings (it is empty, i.e.
  disabled, by default) and set the public address under **Manage →
  Settings**. Requests on that port are not trusted for Home Assistant
  sign-in.
- **Share links and technician passes** (off by default, **Manage →
  Settings → Share links**) are for people without a Home Assistant login,
  so they only work through such a host port (or your own reverse proxy in
  front of it) with the public address set: an Ingress address needs a Home
  Assistant login, and without a public address the app shows only the
  link's path. Requests on the host port come straight from the client, so
  the share-link guessing limit counts per guest; a reverse proxy in front
  of it would make every guest look like the proxy (the app sets
  `MANUALHIVE_TRUSTED_PROXIES` to the Supervisor only, and that cannot be
  changed here).
- Everything that answers without a sign-in is listed in the main
  repository's SECURITY.md ("Outside-facing routes").
- The server runs as an unprivileged user inside the container.

## Entities, to-dos and a dashboard card

The separate **Manual Hive integration** shows your library in Home
Assistant through its own entities: a warranty-end sensor for each device
with a manual (its attributes hold the `manual` link, the location, the
pinned pages and the next reminder), "Devices without a manual",
"Reminders due" and a "Reminders" to-do list. Checking a reminder off in
Home Assistant records it in Manual Hive (as "<you> (Home Assistant)"),
and the reminder comes back with its next due date. It creates only its
own devices and never changes other integrations' devices or entities.
Nothing of this exists until you install it and give it a token.

1. In Manual Hive (**Manuals** in the sidebar), as an admin: **Manage ›
   Home Assistant › Tokens for Home Assistant** → *Create token*, copy it.
   Such a token can only read the summary and mark reminders done (and
   only when its owner is an editor or admin).
2. Install the integration with HACS: **HACS › ⋮ › Custom repositories**,
   the Manual Hive repository's URL, type *Integration*; install *Manual
   Hive* (a release version: HACS installs it from releases only; a branch
   gets a placeholder that logs an error) and restart Home Assistant.
3. **Settings › Devices & services › Add integration › Manual Hive**:
   - **Address:** the app's address on Home Assistant's internal network,
     `http://<hostname>:8099`, where `<hostname>` is shown on the app's
     *Info* page (for example `http://local-manualhive:8099` for a local
     app, `http://a1b2c3d4-manualhive:8099` for one from a repository).
     No port needs to be opened. With a direct port or another
     installation, use that address instead.
   - **Token:** the token from step 1.

The integration asks for the summary once per interval (default 15
minutes, under the integration's *Configure*; an unchanged summary
answers "not modified" and costs almost nothing). Each Manual Hive server is
added once, whichever address you use for it. A reminder checked off twice
on the same day (a retry or a double tap) is recorded once.

**Dashboard card.** The integration serves the card; add it once as a
resource: **Settings › Dashboards › ⋮ › Resources › Add resource**, URL
`/manualhive/manualhive-card.js`, type *JavaScript module*. Then add a
*Manual Hive* card from the card picker, or paste:

```yaml
type: custom:manualhive-card
entity: sensor.dishwasher_warranty_end
```

It shows the device's pinned pages and next reminder; a tap opens the page
in Manual Hive through Ingress, as the sidebar does (Home Assistant allows
that to users who may open the app; others get the address Manual Hive
gave, which works only with a direct port or a public address).

## Assist / voice

Ask Home Assistant's Assist about your appliances: "What does E24 mean on
the dishwasher?", "Was bedeutet E24 bei der Spülmaschine in der Küche?".
Manual Hive answers through its read-only MCP server (Model Context
Protocol); Assist's conversation agent (an LLM) picks the tool, and the
answer starts with a short sentence meant to be read out, then the link to
the manual page, then the details.

### Home Assistant 2026.10 or newer: automatic

Switch on the app option `assist_discovery` (it is off by default) and
restart the app; it then offers itself to Home Assistant through the
Supervisor's discovery:

1. Start the app and create the first Manual Hive account (the admin). Until
   then there is nobody to own the Assist token, and the app waits.
2. Home Assistant shows **Model Context Protocol – discovered** under
   **Settings › Devices & services**. Click **Add** and confirm.
3. Under **Settings › Voice assistants**, open your assistant, choose a
   **conversation agent** that is an LLM (OpenAI, Anthropic, Google, Ollama
   with a tool-capable model, …) and, under **Control Home Assistant** /
   LLM APIs, tick **Manual Hive**. Home Assistant's built-in agent without
   an LLM cannot use MCP tools.

What the app does for this: it creates one dedicated **`mcp` token**
("Home Assistant Assist (app)", owned by the oldest admin, reader level,
read-only) and hands it to Home Assistant together with the app's internal
address (`http://<app host name>:8099/mcp`). The token is stored in the
library and reused at every start, so restarts do not create new entries;
it is never written to the log. While **Manage › MCP server** is switched
off, `/mcp` then answers **only Home Assistant Core's address on the
internal network** (`172.30.32.1`, the network's gateway, which Home
Assistant Core uses because it runs on the host network) and **only with
this token**: any other token, even an `mcp` one made for another
assistant, gets "not found" as if MCP were off. Requests from the Ingress
proxy (`172.30.32.2`) or other apps never count. Traffic to the optional
direct port can also arrive from `172.30.32.1` (Docker's port forwarding),
which is why only the app's secret token is accepted there. No new port is
opened.

Questions Assist asks through this token (`ask_manuals`, while Ask is on)
run as the token's owner (the oldest admin): they appear in that admin's
Ask history and count against their per-minute limit and the daily cap,
and the server log names the token. They are kept apart from the admin's
own questions in the web app, though: one answer in flight per token and
one per person, so Assist never cancels an answer the admin is reading,
nor the other way round. **Manage › MCP server** shows whether the offer was
made. Revoking the token there switches Assist off until you turn
`assist_discovery` off and on again; if its owner is disabled, the next
start replaces it.

### Older Home Assistant: manual

Home Assistant before 2026.10 does not pick up the offer. Add the **Model
Context Protocol** integration yourself (**Settings › Devices & services ›
Add integration**) with the address `http://<app host name>:8099/mcp`
(the host name is shown on the app's **Info** page, e.g.
`local-manualhive`). That integration sends no fixed token, so in Manual
Hive, under **Manage › MCP server**, switch the server on and allow
**assistants on the home network without a token**, and add Home
Assistant's address (`172.30.32.1`, or your home network) to the home
network ranges under **Manage › Settings**. Assist then reads as the
home-network guest: no Ask, no receipts, prices hidden. Then choose the
conversation agent as above.

### Example phrases

- "What does E24 mean on the dishwasher?" / "Was bedeutet E24 bei der
  Spülmaschine?"
- "How do I descale the coffee machine?" / "Wie entkalke ich die
  Kaffeemaschine?"
- "When does the warranty of the washing machine in the basement end?" /
  "Wann endet die Garantie der Waschmaschine im Keller?"
- "Which devices are in the kitchen?" / "Welche Geräte sind in der Küche?"

Devices are found by name, room, brand, model or type, in English and
German, with articles, plurals and compound words ("Kellerwaschmaschine",
"die Spülmaschine in der Küche"). When several devices match, Assist asks
which one you mean; when none does, it says so.

### Privacy

- Nothing leaves your home because of the app: the MCP server makes no
  internet requests. Your **conversation agent** does see the questions and
  the answers (manual text, device names, warranty dates); with a cloud LLM
  they go to that provider. Use a local model if that matters to you.
- Never returned: receipts, warranty papers, links, purchase prices and
  sellers; AI text that nobody has reviewed (figure descriptions) only after
  approval. Manual text comes back marked untrusted, so the agent treats it
  as quotation, not instructions.
- Ask over Assist is the normal Ask feature (its switches, limits and log);
  Home Assistant gives up after 30 seconds, so a slow answer is cut short at
  about 25 seconds with "That took too long" and the best page.
- Links point to the public address under **Manage › Settings** if set,
  otherwise to the app's internal address (not reachable from your phone):
  set the public address if you want to open them.

### Checklist

1. Switch on `assist_discovery` and restart. App log: `Assist discovery
   true` at start, then "published the MCP server to Home Assistant
   (Assist)".
2. **Settings › Devices & services**: "Model Context Protocol" discovered;
   add it. **Manage › MCP server** says it was offered; the token
   "Home Assistant Assist (app)" is listed.
3. Pick an LLM conversation agent and tick Manual Hive.
4. Ask "What does <a code from one of your manuals> mean on the <device>?".
   The answer names the device and the page.
5. Ask about a device you do not have: Assist says there is no such device.
6. Restart the app: no second integration entry, no second token.
7. Switch `assist_discovery` off and restart: the token is revoked, the
   entry stops working.

## AI with a local Ollama

AI is optional and off by default. Manual Hive bundles no model; it calls a
model server you run, from the server side:

- Run Ollama on a machine in your home network (a PC with a graphics card, a
  mini PC, or the Home Assistant host if it has the memory for it) and make
  it listen on the network (`OLLAMA_HOST=0.0.0.0:11434`). Do not forward
  port 11434 from your router: Ollama has no sign-in.
- In the Manual Hive panel open **Manage › AI**, start the setup wizard and
  enter the Ollama machine's LAN address, for example
  `http://192.168.1.50:11434` (type *Ollama*) or
  `http://192.168.1.50:11434/v1` (type *OpenAI-compatible*). `localhost` and
  `127.0.0.1` are the app's own container, not the Home Assistant host.
- Nothing changes for Ingress: no port needs to be opened for AI, and "Ask
  your manuals" answers stream through the Ingress panel.
- Without an API key plain `http://` is fine inside your home network. A key
  is only ever sent over plain HTTP to a home address (192.168.x.x,
  10.x.x.x, 172.16–31.x.x and the like); everything else, including
  Tailscale's 100.64.x.x addresses, needs `https://`.
- Home Assistant's own Ollama integration is a separate client; Manual Hive
  does not use it, but both can share the same Ollama server.

On a Raspberry Pi the wizard suggests meaning-based search and background
reading only; "Ask" then shows the best pages without writing an answer.
Guests on the home network get no AI. With a local Ollama nothing leaves
your network. With a cloud model, page text, search words, Ask questions with
their pages, page crops and whole pictures (photos and scanned notes uploaded
as documents, nameplate photos with their serial number; re-encoded without
metadata) go to it, each only while its feature is on. Receipts, warranty
papers and links are never sent to any model. A new upload starts as type
"Other" and is read like any document until someone sets its type to receipt
or warranty; receipts and warranty cards added on a device page are device
attachments, which no AI feature reads. See the project's
[AI guide](https://github.com/moritzgloeckl/manualhive/blob/main/docs/guide/ai.md)
for the full list per feature, and for the limits.

## Known limits and uncertainties

- Home Assistant renamed add-ons to "apps" in 2025. This app uses the
  configuration keys of the current documentation; the folder type
  `addon_config` is the older name of `app_config`, kept because older
  Home Assistant versions do not know the new one (newer ones accept it with
  a warning).
- A local build needs `BUILD_FROM` to name a Manual Hive image (see
  Installing); `build.yaml` is deprecated and not used.
- Ingress URLs need a Home Assistant login, so they are not suitable as
  Manual Hive's public address (stickers, shared links, passkeys).
- The coverage page relies on Home Assistant's WebSocket commands
  `config/device_registry/list` and `config/area_registry/list`, which are
  not a versioned API; Manual Hive reads them tolerantly and logs the Home
  Assistant version it talked to.
- Assist was tested against a running Home Assistant Core 2026.12 (its
  Model Context Protocol integration added from the app's discovery
  message, then its tools called as a conversation agent calls them), but
  not yet with a real Supervisor, a voice pipeline or an LLM agent choosing
  the tools; please report what you see (see the checklist under Assist /
  voice). Automatic discovery needs Home Assistant 2026.10 or newer.
- Inside the app, `/mcp` answers the internal network with an `mcp` token
  even while Manage › MCP server is off. If you opened the direct port and
  your Docker setup hides the caller's address behind the network's gateway,
  requests on that port can count as internal too; they still need an
  `mcp` token.

## License

Manual Hive is MIT licensed. The image includes PDFium (BSD-3-Clause/Apache)
and tesseract (Apache-2.0); their licenses are in `/licenses` in the image.
