"""Manual Hive for Home Assistant.

Shows a Manual Hive server's household in Home Assistant through this
integration's **own** devices and entities: per device with a manual a
warranty-end sensor (with a ``manual`` link), household sensors (devices
without a manual, reminders due) and a to-do list of reminders; marking a
reminder done records it in Manual Hive. It never attaches entities to, or
changes, other integrations' devices or entities.

Nothing happens until someone adds the integration with a Manual Hive
token of the ``home-assistant`` scope. Then it also serves the Lovelace
card at :data:`CARD_URL` (add it as a dashboard resource to use it).
"""

from __future__ import annotations

from pathlib import Path

from homeassistant.components.http import StaticPathConfig
from homeassistant.const import CONF_TOKEN, CONF_URL, Platform
from homeassistant.core import HomeAssistant
from homeassistant.helpers import config_validation as cv, device_registry as dr
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers.typing import ConfigType

from .api import ManualHiveClient
from .const import CONF_VERIFY_SSL, DOMAIN
from .coordinator import ManualHiveConfigEntry, ManualHiveCoordinator

PLATFORMS: list[Platform] = [Platform.SENSOR, Platform.TODO]

CONFIG_SCHEMA = cv.config_entry_only_config_schema(DOMAIN)

#: Where the Lovelace card is served (a dashboard resource of type module).
CARD_URL = "/manualhive/manualhive-card.js"
_CARD_FILE = "manualhive-card.js"


def card_path() -> Path | None:
    """The card file: next to this module in a release (HACS zip), or in the
    repository's ``integrations/home-assistant/card/`` folder."""
    here = Path(__file__).resolve().parent
    for candidate in (here / _CARD_FILE, here.parent.parent / "card" / _CARD_FILE):
        if candidate.is_file():
            return candidate
    return None


async def async_setup(hass: HomeAssistant, config: ConfigType) -> bool:
    """Serves the card file once (only when the integration is set up)."""
    card = await hass.async_add_executor_job(card_path)
    if card is not None and getattr(hass, "http", None) is not None:
        await hass.http.async_register_static_paths(
            [StaticPathConfig(CARD_URL, str(card), cache_headers=False)]
        )
    return True


async def async_setup_entry(hass: HomeAssistant, entry: ManualHiveConfigEntry) -> bool:
    """Set up Manual Hive from a config entry."""
    session = async_get_clientsession(hass, verify_ssl=entry.data.get(CONF_VERIFY_SSL, True))
    client = ManualHiveClient(session, entry.data[CONF_URL], entry.data[CONF_TOKEN])
    coordinator = ManualHiveCoordinator(hass, entry, client)
    await coordinator.async_config_entry_first_refresh()
    entry.runtime_data = coordinator
    await hass.config_entries.async_forward_entry_setups(entry, PLATFORMS)
    entry.async_on_unload(entry.add_update_listener(_options_updated))
    return True


async def _options_updated(hass: HomeAssistant, entry: ManualHiveConfigEntry) -> None:
    await hass.config_entries.async_reload(entry.entry_id)


async def async_unload_entry(hass: HomeAssistant, entry: ManualHiveConfigEntry) -> bool:
    """Unload a config entry."""
    return await hass.config_entries.async_unload_platforms(entry, PLATFORMS)


async def async_remove_config_entry_device(
    hass: HomeAssistant, entry: ManualHiveConfigEntry, device: dr.DeviceEntry
) -> bool:
    """Lets people delete a device of this integration that Manual Hive no
    longer lists (deleted there, or its last manual removed)."""
    coordinator = entry.runtime_data
    for domain, ident in device.identifiers:
        if domain != DOMAIN:
            continue
        if ident == entry.entry_id:
            return False  # the server itself
        prefix = f"{entry.entry_id}_device_"
        if ident.startswith(prefix):
            try:
                device_id = int(ident.removeprefix(prefix))
            except ValueError:
                return True
            return coordinator.device(device_id) is None
    return True
