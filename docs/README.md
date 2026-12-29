# Manual Hive documentation

[← Back to the project README](../README.md)

Everything that does not fit on the front page: how to install and run Manual Hive,
what each feature does in detail, and how the project is built and measured.

| | Contents |
|---|---|
| **Getting started** | [Install](guide/install.md) · [First steps](guide/first-steps.md) · [All features](guide/features.md) |
| **Using it** | [Spaces](guide/spaces.md) · [Highlights and sticky notes](guide/highlights.md) · [Slim edition](guide/slim-edition.md) · [Recall alerts](guide/recall-alerts.md) · [Share links and technician passes](guide/sharing.md) · [PDF folder and WebDAV](guide/pdf-folder.md) |
| **AI and assistants** | [AI (optional)](guide/ai.md) · [A local Ollama](guide/ai.md#a-local-ollama) · [AI assistants over MCP](guide/mcp.md) |
| **Security** | [SECURITY.md](../SECURITY.md) · [What each AI feature sends](guide/ai-data.md) |
| **Measurements** | [Performance](performance.md) · [About the project](guide/project.md) |
| **Contributing** | [Development](guide/development.md) · [CONTRIBUTING.md](../CONTRIBUTING.md) · [Licence policy](adr/0002-license-policy.md) |

## Getting started

- **[Install](guide/install.md)**: Docker, Unraid, YunoHost and Umbrel, DietPi and
  Debian without Docker, and the Home Assistant app and integration.
- **[First steps](guide/first-steps.md)**: the first admin account, where your data
  lives, backups and restore, OCR languages, reverse proxies, single sign-on and
  passkeys, a locked-out admin, logs and the API.
- **[All features](guide/features.md)**: the complete feature list, with links to the
  pages below.

## Using Manual Hive

- **[Spaces](guide/spaces.md)**: keep a holiday flat, a workshop or a parent's home
  apart from your own, with a role per person and space.
- **[Highlights and sticky notes](guide/highlights.md)**: mark words on a page or pin a
  note to it, for the household or only for you.
- **[Slim edition](guide/slim-edition.md)**: one printable PDF per device with only your
  languages and your pinned pages first.
- **[Recall alerts](guide/recall-alerts.md)**: the official US and EU recall lists
  compared with your devices, on your server.
- **[Share links and technician passes](guide/sharing.md)**: expiring, revocable links
  for guests, house sitters and repair visits.
- **[PDF folder and WebDAV](guide/pdf-folder.md)**: all manuals as neatly named files,
  over WebDAV, on a NAS share or on your Nextcloud.

## AI and assistants (optional)

- **[AI (optional)](guide/ai.md)**: bring your own model server; providers, features,
  hardware tiers, what leaves your network, limits, and
  [a local Ollama](guide/ai.md#a-local-ollama).
- **[AI assistants over MCP](guide/mcp.md)**: Claude, Home Assistant Assist and other
  assistants look up codes and pages and, if you allow it, add manuals and devices.

## Platform guides

- [Unraid template](../deploy/unraid/README.md) ·
  [Home Assistant app](../deploy/home-assistant/manualhive/DOCS.md) ·
  [Home Assistant integration and card](../integrations/home-assistant/README.md) ·
  [YunoHost package](../deploy/yunohost/README.md) ·
  [Umbrel package](../deploy/umbrel/README.md)

## Security, measurements and the project

- [SECURITY.md](../SECURITY.md): reporting vulnerabilities and the security model,
  including the outside-facing routes and API token scopes.
- [What each AI feature sends](guide/ai-data.md), and to whom.
- [docs/performance.md](performance.md): memory and lookup times on small hardware.
- [About the project](guide/project.md): performance in short and how the project
  is built.
- [CHANGELOG.md](../CHANGELOG.md): changes by version, with upgrade notes.
