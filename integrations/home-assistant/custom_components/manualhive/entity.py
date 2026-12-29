"""Shared entity bits: this integration's own devices only."""

from __future__ import annotations

from typing import Any

from homeassistant.helpers.device_registry import DeviceInfo
from homeassistant.helpers.update_coordinator import CoordinatorEntity

from .const import DOMAIN
from .coordinator import ManualHiveCoordinator


def server_device(coordinator: ManualHiveCoordinator) -> DeviceInfo:
    """The device standing for the Manual Hive server (household entities)."""
    entry = coordinator.config_entry
    version = (coordinator.data or {}).get("version")
    return DeviceInfo(
        identifiers={(DOMAIN, entry.entry_id)},
        name=entry.title,
        manufacturer="Manual Hive",
        model="Manual Hive server",
        sw_version=str(version) if version else None,
        configuration_url=coordinator.client.url,
    )


def appliance_device(coordinator: ManualHiveCoordinator, device: dict[str, Any]) -> DeviceInfo:
    """A device of this integration for an appliance in Manual Hive.

    Identified only by this integration's own identifier (never another
    integration's identifiers or connections), so Home Assistant never
    merges it into, or changes, a device of another integration.
    """
    entry = coordinator.config_entry
    return DeviceInfo(
        identifiers={(DOMAIN, f"{entry.entry_id}_device_{device['id']}")},
        name=str(device.get("name") or f"Device {device['id']}"),
        manufacturer="Manual Hive",
        model="Appliance",
        configuration_url=coordinator.link(device),
    )


class ManualHiveEntity(CoordinatorEntity[ManualHiveCoordinator]):
    """Base entity."""

    _attr_has_entity_name = True
