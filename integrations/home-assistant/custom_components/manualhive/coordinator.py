"""Polls the Manual Hive summary once per interval, with ``If-None-Match``."""

from __future__ import annotations

from datetime import timedelta
import logging
from typing import Any

from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import ConfigEntryAuthFailed
from homeassistant.helpers.update_coordinator import DataUpdateCoordinator, UpdateFailed

from .api import ManualHiveAuthError, ManualHiveClient, ManualHiveError, ManualHiveScopeError
from .const import CONF_SCAN_INTERVAL, DEFAULT_SCAN_MINUTES, DOMAIN

_LOGGER = logging.getLogger(__name__)

type ManualHiveConfigEntry = ConfigEntry[ManualHiveCoordinator]


class ManualHiveCoordinator(DataUpdateCoordinator[dict[str, Any]]):
    """One request per interval; a 304 keeps the last summary."""

    config_entry: ManualHiveConfigEntry

    def __init__(
        self, hass: HomeAssistant, entry: ManualHiveConfigEntry, client: ManualHiveClient
    ) -> None:
        minutes = int(entry.options.get(CONF_SCAN_INTERVAL, DEFAULT_SCAN_MINUTES))
        super().__init__(
            hass,
            _LOGGER,
            config_entry=entry,
            name=DOMAIN,
            update_interval=timedelta(minutes=minutes),
        )
        self.client = client
        self.etag: str | None = None
        #: How many polls answered 304 (diagnostics, tests).
        self.not_modified = 0

    async def _async_update_data(self) -> dict[str, Any]:
        try:
            fetched = await self.client.summary(self.etag if self.data else None)
        except (ManualHiveAuthError, ManualHiveScopeError) as err:
            raise ConfigEntryAuthFailed(str(err)) from err
        except ManualHiveError as err:
            raise UpdateFailed(str(err)) from err
        if fetched.data is None:
            self.not_modified += 1
            return self.data
        self.etag = fetched.etag
        return fetched.data

    def device(self, device_id: int) -> dict[str, Any] | None:
        """The summary's device ``device_id``, if it still has a manual."""
        for d in (self.data or {}).get("devices", []):
            if d.get("id") == device_id:
                return d
        return None

    def link(self, item: dict[str, Any]) -> str | None:
        """The absolute app link of a summary item."""
        url = item.get("url")
        if isinstance(url, str) and url.startswith(("http://", "https://")):
            return url
        path = item.get("path")
        if isinstance(path, str) and path.startswith("/"):
            return f"{self.client.url}{path}"
        return None
