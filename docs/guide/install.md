[← Documentation index](../README.md)

# Install

Four ways to run it, plus packages for YunoHost and Umbrel (below); all keep your
library in one data folder and work offline. In the
image names below, `moritzgloeckl` is the GitHub account that publishes Manual Hive: the release
workflow pushes multi-arch images (amd64, arm64) to `ghcr.io/<repository owner>/manualhive`
and attaches the native tarballs to each GitHub release. GitHub creates new container
packages as **private**: the publisher has to make `manualhive` (and the Home Assistant
images `amd64-manualhive-ha`, `aarch64-manualhive-ha`) public once, under the account's
*Packages → Package settings → Change visibility*, or pulls without a login fail with
`unauthorized`/`denied`.

| Platform | How | Section |
|---|---|---|
| Any Linux with Docker (amd64, arm64) | `ghcr.io/moritzgloeckl/manualhive` image | [Docker](#docker) |
| Unraid | template (not in Community Applications yet) | [Unraid](#unraid) |
| YunoHost, Umbrel | store packages (not submitted to the stores yet) | [YunoHost and Umbrel](#yunohost-and-umbrel) |
| DietPi, Raspberry Pi OS 64-bit, Debian | native tarball with `install.sh` | [DietPi and Debian](#dietpi-and-debian-native-no-docker) |
| Home Assistant OS / Supervised | Home Assistant app (add-on) | [Home Assistant](#home-assistant) |

## Docker

```sh
docker run -d --name manualhive --restart unless-stopped -p 8080:8080 \
  -v manualhive-data:/data ghcr.io/moritzgloeckl/manualhive:latest
# or build it yourself: docker build -t manualhive .
```

The container starts as root only to prepare `/data`, then runs the server as
`PUID:PGID` (default 1000:1000). `/data` is handed to that user when it belongs to
someone else (first start, changed IDs): its contents are re-owned without following
symlinks or entering other mounts; on later starts nothing is touched. `-e PUID=…
-e PGID=… -e UMASK=022` choose the IDs and file mask (0 is refused: the server never
runs as root). With `--user 1234:1234` (or Kubernetes/rootless Podman) it runs as that
user directly; the mounted `/data` and everything in it must then belong to that
user (`chown -R 1234:1234` on the host folder when the IDs change: the database file
is readable only by its owner). Update with
`docker pull` and re-creating the container; the data volume stays. A memory limit
of 1 GB (`--memory 1g`) leaves room for OCR; see [Performance](../performance.md).

## Unraid

Use the template [`deploy/unraid/manualhive.xml`](../../deploy/unraid/README.md):
port 8080, `/data` → `/mnt/user/appdata/manualhive`, an optional watch-folder share
mounted at `/watch`, and `PUID`/`PGID`/`UMASK` 99/100/022. Until it is listed in
Community Applications, copy it to `/boot/config/plugins/dockerMan/templates-user/`
(see the template's README).

## YunoHost and Umbrel

Packages for both are in [`deploy/yunohost/`](../../deploy/yunohost/README.md) and
[`deploy/umbrel/`](../../deploy/umbrel/README.md); they are not in the stores yet.

## DietPi and Debian (native, no Docker)

For DietPi, Raspberry Pi OS (64-bit) and Debian bookworm/trixie on amd64 or arm64:

```sh
tar xzf manualhive-<version>-linux-arm64.tar.gz   # or -amd64, from the release page
cd manualhive-<version>-linux-arm64
sudo ./install.sh                  # --help: OCR languages, data/watch folder, port
```

`install.sh` installs `tesseract-ocr` (English plus your system language; `--langs "eng
deu"` to choose) and `ca-certificates` with apt, creates the `manualhive` system user,
puts the program in `/opt/manualhive`, the data in `/mnt/dietpi_userdata/manualhive`
(DietPi) or `/var/lib/manualhive`, the settings in `/etc/manualhive/manualhive.env`,
and starts a sandboxed systemd service (`systemctl status manualhive`, logs:
`journalctl -u manualhive`). The service can write only to the data folder (and a
watch folder given with `--watch-dir`), has no capabilities, no access to home folders
or devices, and a system-call allow-list. On boards with less than 2 GiB of RAM the
settings file starts with low-memory values: one OCR run, one web-page sanitiser
limited to 256 MiB and one page render at a time (`MANUALHIVE_INGEST_WORKERS`,
`MANUALHIVE_SANITIZE_CHILDREN`, `MANUALHIVE_SANITIZE_MEMORY_MB`,
`MANUALHIVE_RENDER_CONCURRENCY`).

- **Update:** download the new tarball, unpack it and run its `sudo ./install.sh`
  again. The program and service are replaced and restarted; the data, the settings
  file and your changes in it are kept.
- **Uninstall:** `sudo /opt/manualhive/uninstall.sh` keeps the data and settings;
  `--purge` deletes them and the system user too (a watch folder is never deleted).
- **Home Assistant and MCP:** the Home Assistant integration and the MCP server work
  as on Docker, at `http://<board address>:8080` (`MANUALHIVE_PORT` in the settings
  file); there is no Supervisor, so no automatic Assist offer. See
  [AI assistants over MCP](mcp.md).
- **Share links behind a reverse proxy:** add `MANUALHIVE_TRUSTED_PROXIES=<proxy
  address>` to `/etc/manualhive/manualhive.env` and `sudo systemctl restart
  manualhive` (the Docker `-e` flag does the same there); see
  [Share links](sharing.md#share-links).
- **Docker on DietPi** works as well: install Docker with `dietpi-software` (ID 162),
  then run the Docker command above with `-v /mnt/dietpi_userdata/manualhive:/data`
  (on 1–2 GB boards add `-e MANUALHIVE_INGEST_WORKERS=1 -e
  MANUALHIVE_SANITIZE_CHILDREN=1 -e MANUALHIVE_SANITIZE_MEMORY_MB=256 -e
  MANUALHIVE_RENDER_CONCURRENCY=1`). The native install uses less memory and disk.

To build a tarball yourself: `scripts/release-tarball.sh` (needs the Rust and Node.js
toolchains; the binary needs the build machine's glibc or newer, so build on bookworm
for bookworm).

## Home Assistant

Manual Hive runs as a Home Assistant App (add-on) with Ingress, an optional sign-in
with your Home Assistant user and a coverage page for your HA devices. See
[`deploy/home-assistant/manualhive/DOCS.md`](../../deploy/home-assistant/manualhive/DOCS.md):
add the app repository made by `scripts/ha-addon-repo.sh` (it uses the published
images), or copy the app folder into `/addons` and build it locally.

**Manual Hive in Home Assistant** (entities, to-do list and card). The Manual Hive
integration for Home Assistant shows your household in Home Assistant through its own
entities: a warranty-end sensor per device with a manual (with a `manual` link, pinned
pages and the next reminder as attributes), the number of devices without a manual,
the reminders that are due, and a to-do list of reminders; checking one off there
records it in Manual Hive. A dashboard card shows a device's pinned pages and next
reminder and opens them in Manual Hive (through Ingress when the app runs on the same
Home Assistant). It never touches other integrations' devices.

1. In Manual Hive, as an admin: **Manage › Home Assistant › Tokens for Home
   Assistant** → create a token (it can only read that summary and mark reminders
   done).
2. In HACS: **⋮ › Custom repositories** → this repository's URL, type
   **Integration**; install **Manual Hive** and restart Home Assistant (HACS installs
   the `manualhive.zip` of the latest release).
3. **Settings › Devices & services › Add integration › Manual Hive**: Manual Hive's
   address and the token. The poll interval (default 15 minutes, one request; an
   unchanged summary answers 304) is under the integration's options.

HACS installs it from releases only (a branch download gets a placeholder that says
so in the log). The same server added twice, say by IP address and by host name, is
refused as already configured. Checking a reminder off twice on one day (a retry or a
double tap) records it once. Without the Home Assistant app (Docker, Unraid, DietPi)
use the address Home Assistant can reach, e.g. `http://192.168.1.10:8080`.

Details, the card and a manual install:
[`integrations/home-assistant/README.md`](../../integrations/home-assistant/README.md).
