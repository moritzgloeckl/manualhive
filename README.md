<div align="center">

<img src="web/static/favicon.svg" alt="Manual Hive logo: a honeycomb cell with a bee" width="88">

# Manual Hive

**From a blinking appliance to the right page in ten seconds.**

A self-hosted library for every manual in your home: on your own server, under the MIT
licence, and still readable the day you stop running it.

[![CI](https://github.com/moritzgloeckl/manualhive/actions/workflows/ci.yml/badge.svg)](https://github.com/moritzgloeckl/manualhive/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/moritzgloeckl/manualhive?label=release)](https://github.com/moritzgloeckl/manualhive/releases)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE)

[Install](#quick-start) · [Features](#features) · [Documentation](docs/README.md) · [Changelog](CHANGELOG.md)

<br>

<img src="docs/images/demo.gif" alt="Demo: on the dishwasher's page, 'It's blinking' opens a keypad; typing E24 shows the code card 'Drain blocked' with its remedy, and p. 7 opens the manual on that page with E24 highlighted" width="800">

<sub>The display says E24: type it on the device's keypad, read what it means, open the
manual on its page. (<a href="docs/images/demo.mp4">MP4</a>)</sub>

</div>

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/images/home.png" alt="Home: a search field for all manuals, house essentials, favorite devices, warranties ending soon, recently opened and pinned pages"></td>
    <td width="50%"><img src="docs/images/search.png" alt="Search for 'filter': eight pages across the dishwasher, the washing machine and an unsorted dryer manual, with the matches highlighted"></td>
  </tr>
  <tr>
    <td align="center"><b>Home</b>: house essentials, favorites, warranties, pinned pages</td>
    <td align="center"><b>Search</b>: every page of every manual, matches highlighted</td>
  </tr>
  <tr>
    <td><img src="docs/images/device.png" alt="Device page of a dishwasher: quick pages 'Error codes' and 'Cleaning the filters', the manual with its sections, purchase and warranty details"></td>
    <td><img src="docs/images/highlights.png" alt="Viewer on the manual's maintenance page: a highlighted sentence with the household's comment in the side panel"></td>
  </tr>
  <tr>
    <td align="center"><b>Device page</b>: quick pages, documents, warranty</td>
    <td align="center"><b>Viewer</b>: highlights and sticky notes for the household</td>
  </tr>
</table>

<p align="center">
  <img src="docs/images/mobile-home.png" alt="Home on a phone" width="240">
  &nbsp;
  <img src="docs/images/mobile-keypad.png" alt="The error-code keypad on a phone, showing E24 and its card" width="240">
  &nbsp;
  <img src="docs/images/mobile-viewer.png" alt="The manual page on a phone with E24 highlighted in the error-code table" width="240">
  <br>
  <sub>The same app on a phone: installable, with offline copies of your favorite devices.</sub>
</p>

<sub>Screenshots show made-up sample manuals and devices.</sub>

## Why Manual Hive

- **The right page, not just the right PDF.** Search finds pages across every manual,
  scanned ones included (OCR), and opens the viewer on the page with the match
  highlighted. Error codes are first-class: `F28` finds `F.28`, OCR misreads such as
  `FOS` find `F05`.
- **Made for the whole household.** Device pages with pinned quick pages, QR stickers and NFC tags
  that open a device or a page, house essentials, an error-code keypad per device, and
  reader-only passkeys for kitchen tablets.
- **Local-first, AI optional.** Everything works without AI. The AI features are off by
  default and use a model server you choose, such as a local Ollama; nothing is sent
  anywhere unless you switch it on.
- **Still yours when you stop running it.** A readable folder mirror, an offline copy
  that opens from a USB stick in any browser, backups and restore, and a ledger of every
  request Manual Hive makes to the internet.
- **Small and truly open.** One container or a native install for a Raspberry Pi; idle
  at about 45 MiB of memory ([measured](docs/performance.md)). MIT-licensed, with
  no GPL or AGPL dependencies.

## Features

| | |
|---|---|
| **Find the page fast** | Page-level search with stemming, accent folding, household synonyms and error codes. [Features](docs/guide/features.md) |
| **"It's blinking"** | A keypad per device; code cards (meaning, remedy, page) read from the manuals' code tables. [Features](docs/guide/features.md) |
| **Getting manuals in** | Drag and drop, phone scan-to-PDF, Share → Manual Hive, a watch folder, e-mail import, web manuals, Paperless-ngx and Homebox. [Features](docs/guide/features.md) |
| **Highlights and sticky notes** | Mark words on a page or pin a note, for the household or only for you. [Guide](docs/guide/highlights.md) |
| **Slim edition** | One PDF per device with only your languages and the pinned pages first, ready to print. [Guide](docs/guide/slim-edition.md) |
| **Owning things** | Warranties with a claim pack, maintenance from the manual's own intervals, consumables, a shopping list and notifications. [Features](docs/guide/features.md) |
| **Recall alerts** *(off by default)* | The official US (CPSC) and EU (Safety Gate) recall lists compared with your devices on your server. [Guide](docs/guide/recall-alerts.md) |
| **Share links and technician passes** *(off by default)* | Expiring, revocable links for a guest, a house sitter or a repair visit. [Guide](docs/guide/sharing.md) |
| **Spaces** | Keep a holiday flat, a workshop or a parent's home apart, with a role per person. [Guide](docs/guide/spaces.md) |
| **Accounts** | Admin, editor and reader roles, passkeys, OpenID Connect, trusted-header sign-in, API tokens. [First steps](docs/guide/first-steps.md) |
| **Home Assistant** | An app with Ingress and a coverage page; an integration with warranty sensors, a reminders to-do list, a card and Assist. [Install](docs/guide/install.md#home-assistant) |
| **AI** *(optional, off by default)* | Search by meaning, page summaries, "Ask your manuals" with a page reference on every sentence. [Guide](docs/guide/ai.md) |
| **AI assistants over MCP** *(off by default)* | Claude and Home Assistant Assist look up codes and pages and, if you allow it, add manuals. [Guide](docs/guide/mcp.md) |
| **PDF folder** *(off by default)* | All manuals as neatly named files over WebDAV, on your NAS or your Nextcloud. [Guide](docs/guide/pdf-folder.md) |

The complete list is in **[docs/guide/features.md](docs/guide/features.md)**.

## Quick start

```sh
docker run -d --name manualhive --restart unless-stopped -p 8080:8080 \
  -v manualhive-data:/data ghcr.io/moritzgloeckl/manualhive:latest
```

Or with Docker Compose:

```yaml
services:
  manualhive:
    image: ghcr.io/moritzgloeckl/manualhive:latest
    restart: unless-stopped
    ports:
      - "8080:8080"
    volumes:
      - manualhive-data:/data
volumes:
  manualhive-data:
```

Open <http://localhost:8080>, create the first admin account and upload a PDF (or a
photo of a manual page). Search finds it within seconds, scanned pages and error codes
included. Next: **[First steps](docs/guide/first-steps.md)**.

| Platform | How | Guide |
|---|---|---|
| Any Linux with Docker (amd64, arm64) | `ghcr.io/moritzgloeckl/manualhive` image | [Docker](docs/guide/install.md#docker) |
| Unraid | template (not in Community Applications yet) | [Unraid](docs/guide/install.md#unraid) |
| Home Assistant OS / Supervised | Home Assistant app (add-on), plus an optional integration | [Home Assistant](docs/guide/install.md#home-assistant) |
| YunoHost, Umbrel | store packages (not submitted to the stores yet) | [YunoHost and Umbrel](docs/guide/install.md#yunohost-and-umbrel) |
| DietPi, Raspberry Pi OS 64-bit, Debian | native tarball with `install.sh`, no Docker | [DietPi and Debian](docs/guide/install.md#dietpi-and-debian-native-no-docker) |

All of them keep your library in one data folder and work offline.

## Privacy and security

Manual Hive runs on your server. It reaches the internet only for features that have
their own switch under *Manage → Settings → Internet access*: the ones that look things
up by themselves (the manual finder, the source watch, integrations, recall checks and
AI) are off by default, and every request is listed under *Manage → Internet activity*.
Share links and the MCP server are off by default too. Before exposing
Manual Hive to the internet, read the outside-facing route table in
[SECURITY.md](SECURITY.md#outside-facing-routes).

- [SECURITY.md](SECURITY.md): reporting a vulnerability and the security model
- [What each AI feature sends](docs/guide/ai-data.md): what each AI feature sends, and to whom

## Documentation

The full documentation lives in **[docs/](docs/README.md)**: installation on every
platform, first steps, every feature in detail, AI and MCP set-up, performance
numbers, and development.

## Contributing

Contributions are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md) (DCO sign-off, no
CLA) and [Development](docs/guide/development.md) for the toolchain and the test gates.
Manual Hive is written largely by AI agents under a human maintainer's direction: [About the project](docs/guide/project.md#how-this-project-is-built).

## Licence

[MIT](LICENSE). The dependency and licence policy (nothing GPL or AGPL in what Manual Hive
adds; the container's Debian base system has its own licences) is in [ADR 0002](docs/adr/0002-license-policy.md).
