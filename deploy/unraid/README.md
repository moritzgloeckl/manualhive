# Manual Hive — Unraid template

`manualhive.xml` is an Unraid Community Applications (CA) template for the
Manual Hive container image.

## Image and links

The template names the image `ghcr.io/moritzgloeckl/manualhive:latest` and its
links point to `github.com/moritzgloeckl/manualhive` (the release workflow,
`.github/workflows/release.yml`, pushes multi-arch images (amd64, arm64) to
`ghcr.io/<repository owner>/manualhive` when a `v*` tag is pushed). GitHub creates
that package as private: the publisher must make it public once (*Packages →
manualhive → Package settings → Change visibility*), otherwise Unraid cannot pull
it without a login. A fork that publishes its own image replaces the account name
in the template, for example:

```sh
sed -i 's#/moritzgloeckl/#/your-account/#g' manualhive.xml
```

## Using the template on your server

Until the template is listed in Community Applications:

1. Copy `manualhive.xml` to
   `/boot/config/plugins/dockerMan/templates-user/my-manualhive.xml` on the
   Unraid flash drive.
2. **Docker → Add Container**, choose *ManualHive* under *Template*, check
   the settings, **Apply**.

Or add a template repository: **Docker → Template repositories**, add the URL
of a GitHub repository containing the template (see below), **Save**, then
pick *ManualHive* under **Add Container**.

## What the template sets

| Setting | Container | Default |
| --- | --- | --- |
| Web UI port | 8080/tcp | 8080 |
| Library data | `/data` | `/mnt/user/appdata/manualhive` |
| Watch folder (optional) | `/watch` | empty (not mapped) |
| PUID / PGID | — | 99 / 100 (nobody / users) |
| UMASK | — | 022 |

**Extra Parameters** (advanced view) keep the container's rights small:
`--security-opt=no-new-privileges:true --cap-drop=ALL` plus the five capabilities
the entrypoint needs to hand `/data` over and switch to `PUID:PGID` (`CHOWN`,
`DAC_OVERRIDE`, `FOWNER`, `SETUID`, `SETGID`); the server itself runs with none.
Keep them when you add your own parameters (for example `--memory=1g`).

The container starts as root only to prepare `/data`: if `/data` does not
belong to `PUID:PGID` (the first start, or after changing the IDs), its
contents are handed to that user (symlinks are not followed, other mounts
are not entered); then the server runs as `PUID:PGID`. `PUID`/`PGID` 0 are
refused. The watch folder's ownership is never changed: the share must be
writable for `PUID:PGID` (Unraid shares are, for 99:100). After mapping it,
enter `/watch` under **Manage → Import sources → Watch folder**.

Memory: the server used about 90 MiB at its peak while importing 3,000 pages in
our measurement (OCR runs as separate tesseract processes, about 45 MiB each, two
at a time). To
cap it, add `--memory=1g` under **Extra Parameters** (advanced view); the image
already sets the recommended glibc settings (`GLIBC_TUNABLES`). Numbers and method:
`docs/performance.md` in the repository.

Back up `/mnt/user/appdata/manualhive` (for example with the Appdata Backup
plugin, with the container stopped) or use Manual Hive's own backup
(**Manage → Backup**).

After restoring the appdata folder from a backup, revoke your share links and
technician passes: only `manualhive restore` revokes them by itself. An appdata
restore looks like a normal start, so links in the backup (also ones you revoked
after the backup was made) work again until you revoke them where they were made.

## AI with a local Ollama

AI is optional and off by default. To use a model server on the same Unraid
box (for example the Ollama app from Community Applications):

- Open **Manage › AI** in Manual Hive and start the setup wizard.
- On Unraid's default bridge network, the address is the server's own LAN
  address and Ollama's published port: `http://192.168.1.10:11434` (type
  *Ollama*), or `http://192.168.1.10:11434/v1` (type *OpenAI-compatible*).
  `localhost` would be the Manual Hive container itself.
- If both containers are on the same custom Docker network, use the Ollama
  container's name instead: `http://ollama:11434`.
- Ollama has no sign-in: do not forward port 11434 from your router.
- Without an API key plain `http://` is fine inside your home network. A key
  is only ever sent over plain HTTP to a home address (192.168.x.x, 10.x.x.x,
  172.16–31.x.x and the like); everything else, including Tailscale's
  100.64.x.x addresses, needs `https://`.

A GPU passed through to the Ollama container puts the server in the "GPU or
cloud" tier; without one, Unraid boxes usually land in the N100-class tier.
With a local Ollama nothing leaves your network. With a cloud model, page
text, search words, Ask questions with their pages, page crops and whole
pictures (photos and scanned notes uploaded as documents, nameplate photos with
their serial number; re-encoded without metadata) go to it, each only while its
feature is on. Receipts, warranty papers and links are never sent to any model.
A new upload starts as type "Other" and is read like any document until someone
sets its type to receipt or warranty; receipts and warranty cards added on a
device page are device attachments, which no AI feature reads.
See the [AI guide](../../docs/guide/ai.md)
for the full list per feature, and for the limits.

## Home Assistant and AI assistants

Without the Home Assistant app, Manual Hive's Home Assistant integration and
its MCP server work the same, with three differences: you use the
container's address, you create every token yourself, and there is no
automatic offer to Assist (the Supervisor's discovery exists only inside
the app; `MANUALHIVE_MCP_NETWORKS` and `MANUALHIVE_HA_MCP_DISCOVERY` do
nothing here, leave them unset).

- **Address:** what Home Assistant or the assistant can reach, for example
  `http://192.168.1.10:8080` (the Unraid server's LAN address and the Web UI
  port), or your HTTPS address behind a reverse proxy. Set it as the public
  address under **Manage › Settings** too, so the links in answers and in the
  integration's entities open on your phone.
- **Entities, to-dos and card** (HACS custom repository, releases only):
  create a token under **Manage › Home Assistant › Tokens for Home
  Assistant**, then add the *Manual Hive* integration in Home Assistant with
  the address and that token. It can only read the summary and mark
  reminders done (when the token's owner is an editor or admin).
- **AI assistants over MCP** (Claude Code, Claude Desktop, claude.ai): turn
  the server on under **Manage › MCP server** (off by default) and create an
  MCP token there; the assistant connects to `http://192.168.1.10:8080/mcp`
  with `Authorization: Bearer <token>`. claude.ai connectors need an address
  reachable from the internet (HTTPS).
- **Assist** (Home Assistant's own *Model Context Protocol* integration):
  add it with the `/mcp` address. It sends no fixed token, so allow
  **assistants on the home network without a token** under **Manage › MCP
  server** and make sure Home Assistant's address is inside the home network
  ranges under **Manage › Settings**; Assist then reads as the home-network
  guest (no Ask, no receipts, prices hidden). Leave this off if you do not
  trust every device on your network.

See the [MCP guide](../../docs/guide/mcp.md)
and [SECURITY.md](../../SECURITY.md#api-token-scopes) for what each token
may do.

## Share links behind a reverse proxy

Share links and technician passes (off by default, **Manage › Settings ›
Share links**) are for people outside your network, so they usually go
through a reverse proxy (SWAG, Nginx Proxy Manager, Traefik). Then add the
variable `MANUALHIVE_TRUSTED_PROXIES` to the container with the proxy's
address (for example `172.18.0.0/16` for a custom Docker network shared with
SWAG, or the proxy container's fixed IP) and set the public HTTPS address
under **Manage › Settings**. Without it every guest looks like the proxy:
30 wrong `/s/...` addresses from anyone lock out all guests for 10 minutes,
and the app cannot build the link's full address. List only your proxy.
SECURITY.md ("Outside-facing routes") lists everything that answers without
a sign-in.

## Testing the edge image

Besides the release images, `.github/workflows/edge.yml` builds a test image
after every successful CI run on a push to `main`:
`ghcr.io/<owner>/manualhive:edge` (also tagged `edge-<short sha>`; amd64
only). Use it for a separate test container, never for your real library.

> **Edge builds are untested.** They can contain unfinished migrations and
> can break the test database. Back up the test appdata folder before
> each update, and keep your real library on a release image.

1. **Separate data.** Give the test container its own appdata path, for
   example `/mnt/user/appdata/manualhive-test` for *Library data*, its own
   name (e.g. `manualhive-test`) and a free web UI port (e.g. 8081).
2. **Pull access.** The GHCR package is private, so the server has to log
   in once. Create a *classic* personal access token with only the
   `read:packages` scope, then on the Unraid console:

   ```sh
   docker login ghcr.io -u <github user>
   ```

   and paste the token as the password.
3. **Image.** Set *Repository* to `ghcr.io/<owner>/manualhive:edge`.
4. **Auto-update (optional).** Run Watchtower limited to labelled
   containers, so it never touches your other containers:

   ```sh
   docker run -d --name watchtower --restart=unless-stopped \
     -v /var/run/docker.sock:/var/run/docker.sock \
     -v /root/.docker/config.json:/config.json:ro \
     containrrr/watchtower --label-enable --cleanup
   ```

   and add `--label com.centurylinklabs.watchtower.enable=true` to the
   test container's *Extra Parameters*. The mounted `config.json` holds the
   `docker login` from step 2, so Watchtower can pull the private image.

To pin a known build instead of following `main`, use an `edge-<short sha>`
tag.

## A template repository

Community Applications reads templates from a GitHub repository that it
indexes. Two options:

- **This repository**: CA can index `deploy/unraid/manualhive.xml` here
  (`TemplateURL` in the template points to it).
- **A separate repository** (recommended for a CA submission, keeps the
  templates' history apart from the code), for example
  `moritzgloeckl/unraid-templates`:

  ```text
  unraid-templates/
  ├── README.md
  └── manualhive.xml      # this file, TemplateURL updated
  ```

  Then submit the repository through the Community Applications support
  thread / form, as described in the CA documentation.

The template is checked by `crates/server/tests/distribution.rs` (well-formed
XML, required CA fields, hardening), `scripts/package-lint.sh unraid` and
`scripts/package-smoke.sh unraid` (a container started from the template's
settings).
