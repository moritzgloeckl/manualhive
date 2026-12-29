[← Documentation index](../README.md)

# Features

Everything Manual Hive does, in one list. Most of it works without any AI; the AI
features are optional and off by default.

<table>
  <tr>
    <td width="50%"><img src="../images/keypad.png" alt="The error-code keypad of a dishwasher: E24 typed, its card says 'Drain blocked' with the remedy and a link to page 7"></td>
    <td width="50%"><img src="../images/viewer.png" alt="The viewer on page 7 of the dishwasher manual: E24 highlighted in the error-code table, with the household's sticky note in the side panel"></td>
  </tr>
  <tr>
    <td align="center"><b>"It's blinking"</b>: type the code, get the card</td>
    <td align="center">The card's page opens with the code highlighted</td>
  </tr>
  <tr>
    <td colspan="2" align="center"><img src="../images/inbox.png" alt="The Inbox: a new dryer manual that belongs to no device yet, with the suggestion 'Device type: Tumble dryer' and buttons to create a device, edit, add to another device or delete" width="70%"><br><b>Inbox</b>: new documents with a suggestion, one click to a device</td>
  </tr>
</table>
<sub>Screenshots show made-up sample manuals and devices.</sub>

- **Find the page fast:** page-level search across every manual, error codes included
  (`E24`, OCR misreads like `FOS` for `F05`), stemming and accent folding per language,
  household synonyms ("descale" also finds "entkalken" and "détartrer"; add your own)
  and an optional "My language only" filter. Results open the viewer on the page with the
  match highlighted, on scanned pages too.
- **Highlights and sticky notes:** select words in the viewer to highlight them (with an
  optional comment) or pin a sticky note anywhere on a page. The household sees them
  unless you mark one "only for me"; they follow their text when a manual is processed
  again, and the device page lists them all. See
  [Highlights and sticky notes](highlights.md).
- **Slim edition:** one PDF per device with only your household's languages and the
  pinned pages first, optionally without the pages of safety boilerplate, with a cover
  and a page map back to the originals. Great for printing. See
  [Slim edition](slim-edition.md).
- **"It's blinking":** a keypad per device for the code on the display; error-code
  cards (meaning, remedy, page) are read from the manuals' code tables, can be confirmed,
  edited or added, and are searchable across all devices from Home. A code is found
  however it is typed: `F28` finds `F.28`, `F5E1` finds `F5 E1` (and the reverse), and
  display codes such as `dE`, `UE` or `4C` from a code table are codes too.
- **Getting manuals in:** drag and drop or the file picker (PDFs and photos), import from
  a link, phone **scan-to-PDF** with page detection, **Share → Manual Hive** on phones and
  a bookmarklet, a **watch folder**, **e-mail import** (IMAP, sender allow-list), web
  manuals and videos (with timestamps) saved as link documents with an optional
  sanitised snapshot, and **Paperless-ngx** / **Homebox** link or import.
- **Devices from photos:** photograph nameplates (one or a whole gallery); brand, model,
  serial and production date are read by OCR into device drafts you accept, merge or
  discard.
- **Manual finder** (off by default): GS1 Digital Link codes on the box, admin-defined
  manufacturer adapters, a Manual Beagle server and EPREL suggest official PDFs; nothing
  is imported until you press Import. The **drawer purge** reads a paper manual's cover
  and tells you whether an official PDF exists or the paper should be scanned.
- **Owning things:** warranty dates with receipts and a claim pack, maintenance tasks
  suggested from the manual's own intervals (with the page they came from), category
  presets, consumables and a shopping list.
- **Notifications:** e-mail, ntfy, Gotify, Apprise, Home Assistant and signed webhooks
  for due tasks, ending warranties, changed manual sources, possible recalls and
  imports.
- **Recall alerts** (off by default): once a week the official US (CPSC) and EU
  (Safety Gate) recall lists are downloaded and compared with your devices on your
  server; nothing about your devices is sent. Possible recalls are suggestions an
  editor confirms or dismisses. See [Recall alerts](recall-alerts.md).
- **Around the house:** QR stickers and NFC tags that open a device or a page, offline
  copies of favorite devices on your phone, read-aloud, and an optional read-only mode
  for the home network without signing in.
- **For later and for others:** a printable house binder, handover bundles per room or
  device (prices and receipts can be redacted) and a continuity kit for when the admin
  isn't around; a polite source watch notices when a manual's download disappears or
  changes.
- **Share links and technician passes** (off by default): an expiring, revocable
  link for a device, a room or the whole house for someone without an account (a
  house sitter, a guest) with your notes, house essentials and the official links,
  and manual pages only if you choose; never receipts or prices. A technician pass
  adds the serial number, the nameplate photo and the fault history for one repair
  visit. See [Share links](sharing.md#share-links).
- **Accounts:** admin, editor and reader roles, passwords, passkeys (including
  reader-only kitchen tablets), OpenID Connect and trusted-header sign-in, API tokens.
- **Spaces** (optional): keep a holiday flat, a workshop or a parent's home apart from
  your own. People see only the spaces they are members of, with a role per space;
  a switcher appears only for people with more than one space. See
  [Spaces](spaces.md).
- **Home Assistant:** runs as an App with Ingress and optional auto sign-in; a coverage
  page shows which of your HA devices have no manual yet and creates or links devices
  for them. An optional integration adds warranty sensors, "Reminders due" and a
  to-do list of reminders (check one off in Home Assistant), and a dashboard card;
  Assist can look up codes and pages by voice. All off until you set it up.
- **AI assistants over MCP** (off by default): Claude Code, Claude Desktop, claude.ai
  and Home Assistant Assist can search your manuals, look up error codes and get
  device facts, with a link to the page. If you allow it, an assistant can also add
  manuals and devices and edit their details, never delete. See
  [AI assistants over MCP](mcp.md).
- **AI, optional and off by default:** bring your own model server (a local Ollama,
  llama.cpp, LM Studio, vLLM, or a cloud API). Search by meaning, pictures and icons
  described so "what does the snowflake mean" finds the legend, page summaries in your
  household's languages, "Ask your manuals" with a page reference on every sentence
  (and a plain "your manuals don't cover this"), suggestions for codes, maintenance and
  parts, and a printable cheat sheet per device. See [AI (optional)](ai.md).
- **PDF folder** (off by default): all manuals as neatly named files, one folder per
  room and device, over read-only WebDAV, in a folder on your NAS or on your
  Nextcloud, always up to date. See [PDF folder](pdf-folder.md).
- **Your data stays yours:** a readable folder mirror, an offline copy that opens from a
  USB stick, backups and restore, and a ledger of every request Manual Hive makes to
  the internet.
