# Manual Hive for YunoHost

YunoHost package (packaging v2) of [Manual Hive](https://github.com/moritzgloeckl/manualhive):
your appliance manuals, searchable to the page, offline and private.

This folder is the content of a `manualhive_ynh` repository. It lives in
Manual Hive's main repository (`deploy/yunohost/`) until it is submitted to
the YunoHost apps catalog.

- Installs the release tarball (amd64, arm64) as a systemd service behind
  NGINX on its own domain, with tesseract for OCR.
- Creates the Manual Hive admin account at install (YunoHost user and
  password), so no setup page is ever open to the first visitor.
- Behind the YunoHost login by default; Manual Hive keeps its own accounts.
  SSOwat's `Authorization` header is off for the app (`auth_header = false`):
  Manual Hive would take it for credentials and refuse every signed-in user.
- Backup and restore include the library (with a consistent database copy,
  made as the app's user into the backup's own folder, so nothing is left in
  the data folder); restore rebuilds the search index.

See [doc/DESCRIPTION.md](doc/DESCRIPTION.md) and [doc/ADMIN.md](doc/ADMIN.md).
