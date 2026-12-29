"""Reminders (Manual Hive maintenance tasks) as a to-do list.

Checking an item off marks the reminder done in Manual Hive (today); the
recurring reminder then comes back with its next due date. Nothing else can
be changed from Home Assistant.
"""

from __future__ import annotations

from datetime import date
from typing import Any

from homeassistant.components.todo import (
    TodoItem,
    TodoItemStatus,
    TodoListEntity,
    TodoListEntityFeature,
)
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback

from .api import ManualHiveError
from .const import DOMAIN
from .coordinator import ManualHiveConfigEntry, ManualHiveCoordinator
from .entity import ManualHiveEntity, server_device


async def async_setup_entry(
    hass: HomeAssistant,
    entry: ManualHiveConfigEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """The reminders list."""
    async_add_entities([RemindersTodo(entry.runtime_data)])


def _due(value: Any) -> date | None:
    if not isinstance(value, str):
        return None
    try:
        return date.fromisoformat(value)
    except ValueError:
        return None


class RemindersTodo(ManualHiveEntity, TodoListEntity):
    """Every reminder, soonest due first."""

    _attr_translation_key = "reminders"
    _attr_supported_features = TodoListEntityFeature.UPDATE_TODO_ITEM

    def __init__(self, coordinator: ManualHiveCoordinator) -> None:
        super().__init__(coordinator)
        self._attr_unique_id = f"{coordinator.config_entry.entry_id}_reminders"
        self._attr_device_info = server_device(coordinator)

    def _reminders(self) -> list[dict[str, Any]]:
        return [
            r
            for r in (self.coordinator.data or {}).get("reminders", [])
            if isinstance(r, dict) and isinstance(r.get("id"), int)
        ]

    @property
    def todo_items(self) -> list[TodoItem]:
        """Open reminders: each is done again and again, so none stays completed."""
        items = []
        for r in self._reminders():
            device = r.get("device_name")
            title = str(r.get("title") or "")
            items.append(
                TodoItem(
                    uid=str(r["id"]),
                    summary=f"{device}: {title}" if device else title,
                    status=TodoItemStatus.NEEDS_ACTION,
                    due=_due(r.get("due")),
                    description=self.coordinator.link(r),
                )
            )
        return items

    async def async_update_todo_item(self, item: TodoItem) -> None:
        """Checking an item off marks the reminder done in Manual Hive."""
        current = next((r for r in self._reminders() if str(r["id"]) == item.uid), None)
        if current is None:
            raise HomeAssistantError(translation_domain=DOMAIN, translation_key="unknown_reminder")
        if item.status != TodoItemStatus.COMPLETED:
            raise HomeAssistantError(translation_domain=DOMAIN, translation_key="only_done")
        try:
            await self.coordinator.client.mark_done(int(current["id"]))
        except ManualHiveError as err:
            raise HomeAssistantError(
                translation_domain=DOMAIN,
                translation_key="done_failed",
                translation_placeholders={"error": str(err)},
            ) from err
        await self.coordinator.async_request_refresh()
