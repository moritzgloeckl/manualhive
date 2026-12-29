# Manual Hive for Home Assistant

A custom integration and a dashboard card that show a Manual Hive library in
Home Assistant. It reads one summary from Manual Hive (`GET /api/ha/summary`)
with a token that can do nothing else but mark reminders done.

What you get, per Manual Hive server:

- one Home Assistant device per Manual Hive device that has a manual, with a
  **warranty end** date sensor. Its attributes carry `manual` (the link to the
  device in Manual Hive), `location`, `pinned_pages` and `next_reminder`;
- household sensors **Devices without a manual** and **Reminders due**;
- a **Reminders** to-do list. Checking an item off records the reminder as
  done in Manual Hive; it comes back with its next due date. Items cannot be
  added, renamed or deleted from Home Assistant;
- the card `custom:manualhive-card`.

The integration creates only its own devices (identifiers in the
`manualhive` domain) and never changes devices or entities of other
integrations. Receipts, prices, sellers, warranty documents and links are not
part of the summary and never reach Home Assistant.

Requires Home Assistant 2026.10 or later.

## Install

**HACS:** *HACS › ⋮ › Custom repositories*, add the Manual Hive repository,
type *Integration*, then install *Manual Hive* and restart Home Assistant.
HACS installs the `manualhive.zip` attached to each Manual Hive release (the
integration, the card and the LICENSE). **Releases only:** the stub
`custom_components/manualhive/` at the repository root only lets HACS find it;
installing a branch instead of a release gets that stub, which logs an error
("not the Manual Hive integration … pick a release version") and does not set
up. In HACS, *Redownload* and pick a release.

**By hand:** unpack `manualhive.zip` from a release into
`<config>/custom_components/manualhive/` (or copy
`custom_components/manualhive/` from this directory and put
`card/manualhive-card.js` next to its `__init__.py`), restart Home Assistant.

## Set up

1. In Manual Hive, as an admin: *Manage › Home Assistant › Tokens for Home
   Assistant › Create token*. Copy the token (shown once). Reminders can be
   checked off only when the token's owner is an editor or admin.
2. In Home Assistant: *Settings › Devices & services › Add integration ›
   Manual Hive*. Enter Manual Hive's address and the token. For the Manual
   Hive app (add-on) on the same Home Assistant, the address is
   `http://<app hostname>:8099` (the hostname is on the app's *Info* page,
   for example `http://local-manualhive:8099`). For Manual Hive in Docker,
   on Unraid or DietPi, use the address Home Assistant can reach, e.g.
   `http://192.168.1.10:8080`. Each server is added once: the integration
   tells servers apart by the `instance_id` in the summary, so the same server
   by IP address and by host name is "already configured". A backup restored onto
   a second server keeps the id; give that server its own under *Manage › Home
   Assistant › Server id* before adding it.
3. *Configure* sets the update interval (default 15 minutes). An unchanged
   summary is answered with "304 Not Modified".

If the token is revoked, Home Assistant asks to re-authenticate. Checking a
reminder off twice on the same day (a retry or a double tap) records it once.

## Card

The integration serves the card at `/manualhive/manualhive-card.js`. Add it
once under *Settings › Dashboards › ⋮ › Resources* as a *JavaScript module*,
then:

```yaml
type: custom:manualhive-card
entity: sensor.dishwasher_warranty_end
```

It lists the device's pinned pages and next reminder. Tapping one opens
Manual Hive at that page: through Ingress when the Manual Hive app runs on
this Home Assistant and the user may open it, otherwise at the address
Manual Hive gave (its public address, if set).

## Development

```sh
python3.14 -m venv .venv && . .venv/bin/activate
pip install -r requirements-test.txt
ruff check . && ruff format --check .
pytest -q
python scripts/check_licenses.py
```

The tests run Home Assistant itself (via
`pytest-homeassistant-custom-component`) against a real HTTP server that
speaks Manual Hive's summary API. The card has a Playwright test in
`web/e2e/ha-card.spec.ts`.

## Licenses

The integration and the card are MIT, like Manual Hive. Home Assistant is
Apache-2.0. The integration has no runtime requirements of its own. The test
tools are checked by `scripts/check_licenses.py` (Apache, MIT, BSD, ISC,
PSF); the few packages Home Assistant's test
harness pulls in under other terms are listed there with the reason. None of
them ships with the integration.
