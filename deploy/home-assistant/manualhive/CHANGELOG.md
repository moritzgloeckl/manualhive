# Changelog

## 1.0.1

- Security update of the library that cleans saved web pages.

## 1.0.0

Manual Hive 1.0 (see the project's CHANGELOG.md for everything in it).

- The configuration passes the current app linter: options that were set to their
  default (`init`, `startup`, `boot`, `ingress_port`) are left out; nothing changes
  for a running app.

- Backups are cold: Home Assistant stops the app while it backs it up, so the
  library's database is always copied in a consistent state.

- Spaces, share links, technician passes, highlights and sticky
  notes. Share links are off by default and need the app's
  host port and a public address (see DOCS.md, "Network and security").

- Assist / voice: the app offers Manual Hive's read-only MCP server to Home
  Assistant 2026.10 or newer. Off by default: turning it on is one option,
  `assist_discovery`. See DOCS.md, "Assist / voice".
- Entities, to-dos and a dashboard card through the separate Manual Hive
  integration (HACS, releases only) with a `home-assistant` token. See
  DOCS.md, "Entities, to-dos and a dashboard card".
- Fixed: a boolean option set to `false` was read as its default.

## 0.1.0 (development builds)

- First version of the Home Assistant App: Ingress panel, data in the app's
  config folder, watch folder in `/share`, optional sign-in with the Home
  Assistant user.
