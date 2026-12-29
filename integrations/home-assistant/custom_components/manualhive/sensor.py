"""Sensors: a warranty end per device with a manual, household counts."""

from __future__ import annotations

from datetime import date
from typing import Any

from homeassistant.components.sensor import (
    SensorDeviceClass,
    SensorEntity,
    SensorStateClass,
)
from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from .coordinator import ManualHiveConfigEntry, ManualHiveCoordinator
from .entity import ManualHiveEntity, appliance_device, server_device


async def async_setup_entry(
    hass: HomeAssistant,
    entry: ManualHiveConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Household sensors now; a warranty sensor per device with a manual,
    added as devices appear in the summary."""
    coordinator = entry.runtime_data
    async_add_entities(
        [
            HouseholdSensor(coordinator, "devices_without_manual"),
            HouseholdSensor(coordinator, "reminders_due"),
        ]
    )
    known: set[int] = set()

    @callback
    def add_new() -> None:
        new = [
            d["id"]
            for d in (coordinator.data or {}).get("devices", [])
            if isinstance(d.get("id"), int) and d["id"] not in known
        ]
        if new:
            known.update(new)
            async_add_entities(WarrantySensor(coordinator, i) for i in new)

    add_new()
    entry.async_on_unload(coordinator.async_add_listener(add_new))


def _date(value: Any) -> date | None:
    if not isinstance(value, str):
        return None
    try:
        return date.fromisoformat(value)
    except ValueError:
        return None


class WarrantySensor(ManualHiveEntity, SensorEntity):
    """When an appliance's warranty ends, with a link to its manual."""

    _attr_device_class = SensorDeviceClass.DATE
    _attr_translation_key = "warranty_end"

    def __init__(self, coordinator: ManualHiveCoordinator, device_id: int) -> None:
        super().__init__(coordinator)
        self._device_id = device_id
        entry = coordinator.config_entry
        self._attr_unique_id = f"{entry.entry_id}_device_{device_id}_warranty_end"
        device = coordinator.device(device_id) or {"id": device_id}
        self._attr_device_info = appliance_device(coordinator, device)

    @property
    def _device(self) -> dict[str, Any] | None:
        return self.coordinator.device(self._device_id)

    @property
    def available(self) -> bool:
        """Unavailable once Manual Hive no longer lists the device."""
        return super().available and self._device is not None

    @property
    def native_value(self) -> date | None:
        """The warranty's last day."""
        d = self._device
        return _date(d.get("warranty_end")) if d else None

    @property
    def extra_state_attributes(self) -> dict[str, Any]:
        """The manual link, location, pinned pages and next reminder."""
        d = self._device
        if not d:
            return {}
        pins = [
            {
                "title": p.get("title"),
                "page": p.get("page"),
                "path": p.get("path"),
                "url": self.coordinator.link(p),
            }
            for p in d.get("pins", [])
            if isinstance(p, dict)
        ]
        attrs: dict[str, Any] = {
            "manual": self.coordinator.link(d),
            "device_name": d.get("name"),
            "manualhive_id": d.get("id"),
            "manualhive_path": d.get("path"),
            "location": d.get("location"),
            "pinned_pages": pins,
            "next_reminder": d.get("next_reminder"),
        }
        return attrs


class HouseholdSensor(ManualHiveEntity, SensorEntity):
    """A household count from the summary."""

    _attr_state_class = SensorStateClass.MEASUREMENT

    def __init__(self, coordinator: ManualHiveCoordinator, key: str) -> None:
        super().__init__(coordinator)
        self._key = key
        self._attr_translation_key = key
        self._attr_unique_id = f"{coordinator.config_entry.entry_id}_{key}"
        self._attr_device_info = server_device(coordinator)

    @property
    def native_value(self) -> int | None:
        """The count."""
        value = (self.coordinator.data or {}).get("counts", {}).get(self._key)
        return value if isinstance(value, int) else None

    @property
    def extra_state_attributes(self) -> dict[str, Any]:
        """Related counts."""
        counts = (self.coordinator.data or {}).get("counts", {})
        if self._key == "reminders_due":
            return {"overdue": counts.get("reminders_overdue")}
        return {
            "devices": counts.get("devices"),
            "devices_with_manual": counts.get("devices_with_manual"),
        }
