# HACS metadata only

This folder holds only a copy of the integration's `manifest.json`, so that
HACS recognizes this repository as an integration (HACS looks for
`custom_components/<domain>/manifest.json` at the repository root), and a
stub `__init__.py` that logs an error and refuses to set up: installing a
branch instead of a release gets this folder, not the integration. HACS
installs Manual Hive from **releases only**.

The integration itself lives in
[`integrations/home-assistant/custom_components/manualhive/`](../../integrations/home-assistant/custom_components/manualhive/).
HACS installs it from the `manualhive.zip` asset of each release
(`hacs.json`: `zip_release`). Do not copy this folder by hand: copy the one
under `integrations/home-assistant/` (see its README).

A test (`integrations/home-assistant/tests/test_packaging.py`) keeps this
copy identical to the real manifest.
