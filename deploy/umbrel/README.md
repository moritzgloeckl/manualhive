# Manual Hive — Umbrel app

`manualhive/` is an [umbrel-apps](https://github.com/getumbrel/umbrel-apps) package
(the folder name is the app id): `umbrel-app.yml` (store entry) and
`docker-compose.yml` (Umbrel's `app_proxy` plus the Manual Hive container).

- The app opens at `http://umbrel.local:8417`. Umbrel's login stays in front of it;
  create the Manual Hive admin on the setup page at the first start.
- The container runs as `1000:1000` with no capabilities and no new privileges; the
  library is in `${APP_DATA_DIR}/data/manualhive/library` (created `0700` by the server)
  and is part of Umbrel's backups. Umbrel backs apps up while they run and
  offers no hook to pause one, so the database can be copied mid-write: stop
  the app before a backup you rely on, or keep a `manualhive backup` next to it.
- The image (`ghcr.io/moritzgloeckl/manualhive`) is pinned by tag and
  digest. The all-zero digest is a placeholder until the release image is public.

Checked by `scripts/package-lint.sh umbrel`, `scripts/package-smoke.sh umbrel` and
`crates/server/tests/packages.rs`.
