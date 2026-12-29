"""Entities from the fake server, the ETag/304 path, to-do "done", and
other integrations' devices and entities left alone."""

from __future__ import annotations

from homeassistant.components.todo import (
    DOMAIN as TODO_DOMAIN,
    TodoServices,
)
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers import device_registry as dr, entity_registry as er
import pytest
from pytest_homeassistant_custom_component.common import MockConfigEntry

from custom_components.manualhive.const import DOMAIN

from .conftest import TOKEN, FakeManualHive, setup_entry

TODO = "todo.manual_hive_127_0_0_1_reminders"
DISHWASHER = "sensor.dishwasher_warranty_end"


async def test_entities_are_created(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    entry = await setup_entry(hass, entry_data)
    # One warranty sensor per device with a manual.
    state = hass.states.get(DISHWASHER)
    assert state is not None
    assert state.state == "2099-03-01"
    assert state.attributes["device_class"] == "date"
    assert state.attributes["manual"] == f"{fake.url}/device/12"
    assert state.attributes["location"] == "House › Kitchen"
    assert state.attributes["pinned_pages"] == [
        {
            "title": "Error codes",
            "page": 14,
            "path": "/view/3#page=14",
            "url": f"{fake.url}/view/3#page=14",
        }
    ]
    assert state.attributes["next_reminder"]["title"] == "Clean the filter"
    washer = hass.states.get("sensor.washing_machine_warranty_end")
    assert washer is not None
    assert washer.state == "unknown"
    assert washer.attributes["manual"] == f"{fake.url}/device/15"
    # Household sensors.
    missing = hass.states.get("sensor.manual_hive_127_0_0_1_devices_without_a_manual")
    assert missing is not None
    assert missing.state == "1"
    due = hass.states.get("sensor.manual_hive_127_0_0_1_reminders_due")
    assert due is not None
    assert due.state == "1"
    assert due.attributes["overdue"] == 1
    # The to-do list: every reminder, open.
    todo = hass.states.get(TODO)
    assert todo is not None
    assert todo.state == "2"
    items = await hass.services.async_call(
        TODO_DOMAIN,
        TodoServices.GET_ITEMS,
        {"entity_id": TODO},
        blocking=True,
        return_response=True,
    )
    listed = items[TODO]["items"]
    assert [(i["uid"], i["summary"], i["due"], i["status"]) for i in listed] == [
        ("7", "Dishwasher: Clean the filter", "2026-12-01", "needs_action"),
        ("9", "Washing machine: Descale", "2027-02-01", "needs_action"),
    ]
    assert listed[0]["description"] == f"{fake.url}/device/12"
    # The devices are this integration's own: the server and one per
    # appliance.
    devices = dr.async_get(hass)
    ours = dr.async_entries_for_config_entry(devices, entry.entry_id)
    assert sorted(d.name for d in ours) == [
        "Dishwasher",
        "Manual Hive (127.0.0.1)",
        "Washing machine",
    ]
    for d in ours:
        assert {i[0] for i in d.identifiers} == {DOMAIN}
        assert not d.connections
    # Only the token's two routes were used.
    assert {(m, p) for m, p, _, _ in fake.requests} == {("GET", "/api/ha/summary")}
    assert all(auth == f"Bearer {TOKEN}" for _, _, auth, _ in fake.requests)


async def test_an_unchanged_summary_is_a_304(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    entry = await setup_entry(hass, entry_data)
    coordinator = entry.runtime_data
    first = fake.summary_requests()
    assert len(first) == 1
    assert first[0][3] is None, "no If-None-Match on the first request"
    etag = coordinator.etag
    assert etag
    await coordinator.async_refresh()
    await hass.async_block_till_done()
    requests = fake.summary_requests()
    assert len(requests) == 2, "one request per update"
    assert requests[1][3] == etag
    assert coordinator.not_modified == 1
    assert coordinator.last_update_success
    assert hass.states.get(DISHWASHER).state == "2099-03-01"
    # A change on the server: a new body and ETag.
    fake.summary["devices"][0]["warranty_end"] = "2100-01-31"
    await coordinator.async_refresh()
    await hass.async_block_till_done()
    assert coordinator.not_modified == 1
    assert coordinator.etag != etag
    assert hass.states.get(DISHWASHER).state == "2100-01-31"
    # A device that appears gets its sensor; one that goes away becomes
    # unavailable.
    fake.summary["devices"].append(
        {
            "id": 21,
            "name": "Oven",
            "location": None,
            "warranty_end": "2028-05-05",
            "manuals": 1,
            "path": "/device/21",
            "url": "",
            "pins": [],
            "next_reminder": None,
        }
    )
    fake.summary["devices"] = [d for d in fake.summary["devices"] if d["id"] != 15]
    await coordinator.async_refresh()
    await hass.async_block_till_done()
    assert hass.states.get("sensor.oven_warranty_end").state == "2028-05-05"
    assert hass.states.get("sensor.washing_machine_warranty_end").state == "unavailable"


async def test_checking_a_reminder_off_records_it_in_manual_hive(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    await setup_entry(hass, entry_data)
    await hass.services.async_call(
        TODO_DOMAIN,
        TodoServices.UPDATE_ITEM,
        {"entity_id": TODO, "item": "7", "status": "completed"},
        blocking=True,
    )
    await hass.async_block_till_done()
    assert fake.done == [7]
    done = [r for r in fake.requests if r[0] == "POST"]
    assert done == [("POST", "/api/tasks/7/done", f"Bearer {TOKEN}", None)]
    # Refreshed: the reminder is back with its next due date.
    items = await hass.services.async_call(
        TODO_DOMAIN,
        TodoServices.GET_ITEMS,
        {"entity_id": TODO},
        blocking=True,
        return_response=True,
    )
    due = {i["uid"]: i["due"] for i in items[TODO]["items"]}
    assert due["7"] == "2027-03-15"
    assert hass.states.get("sensor.manual_hive_127_0_0_1_reminders_due").state == "0"
    # Nothing but "done" can be changed.
    with pytest.raises(HomeAssistantError):
        await hass.services.async_call(
            TODO_DOMAIN,
            TodoServices.UPDATE_ITEM,
            {"entity_id": TODO, "item": "9", "rename": "Something else"},
            blocking=True,
        )
    assert fake.done == [7]
    # Adding or removing items is not offered.
    with pytest.raises(HomeAssistantError):
        await hass.services.async_call(
            TODO_DOMAIN,
            TodoServices.ADD_ITEM,
            {"entity_id": TODO, "item": "New"},
            blocking=True,
        )
    with pytest.raises(HomeAssistantError):
        await hass.services.async_call(
            TODO_DOMAIN,
            TodoServices.REMOVE_ITEM,
            {"entity_id": TODO, "item": ["9"]},
            blocking=True,
        )
    # A server error is reported, not swallowed.
    fake.summary["reminders"] = [r for r in fake.summary["reminders"] if r["id"] != 9]
    with pytest.raises(HomeAssistantError):
        await hass.services.async_call(
            TODO_DOMAIN,
            TodoServices.UPDATE_ITEM,
            {"entity_id": TODO, "item": "9", "status": "completed"},
            blocking=True,
        )
    assert fake.done == [7]


async def test_other_integrations_devices_are_never_touched(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    # Another integration's dishwasher (same name, same area), with an
    # entity and a configuration URL of its own.
    other = MockConfigEntry(domain="other_appliances", title="Other")
    other.add_to_hass(hass)
    devices = dr.async_get(hass)
    entities = er.async_get(hass)
    theirs = devices.async_get_or_create(
        config_entry_id=other.entry_id,
        identifiers={("other_appliances", "dw-1")},
        connections={(dr.CONNECTION_NETWORK_MAC, "aa:bb:cc:dd:ee:ff")},
        manufacturer="Bosch",
        model="SMV4HCX48E",
        name="Dishwasher",
        configuration_url="http://192.168.1.77/",
    )
    their_entity = entities.async_get_or_create(
        "sensor", "other_appliances", "dw-1-state", device_id=theirs.id, config_entry=other
    )
    before_device = devices.async_get(theirs.id)
    before_entity = entities.async_get(their_entity.entity_id)

    entry = await setup_entry(hass, entry_data)
    await hass.services.async_call(
        TODO_DOMAIN,
        TodoServices.UPDATE_ITEM,
        {"entity_id": TODO, "item": "7", "status": "completed"},
        blocking=True,
    )
    await entry.runtime_data.async_refresh()
    await hass.async_block_till_done()

    # Their device and entity are exactly as before.
    assert devices.async_get(theirs.id) == before_device
    assert entities.async_get(their_entity.entity_id) == before_entity
    assert devices.async_get(theirs.id).config_entry_id == other.entry_id
    # None of our entities sits on a device that is not ours.
    ours = er.async_entries_for_config_entry(entities, entry.entry_id)
    assert ours
    for e in ours:
        device = devices.async_get(e.device_id)
        assert device is not None
        assert device.config_entry_id == entry.entry_id, e.entity_id
        assert device.id != theirs.id
    # And our devices carry none of their identifiers or connections.
    for d in dr.async_entries_for_config_entry(devices, entry.entry_id):
        assert not d.identifiers & before_device.identifiers
        assert not d.connections
    # Unloading leaves theirs alone too.
    assert await hass.config_entries.async_unload(entry.entry_id)
    await hass.async_block_till_done()
    assert devices.async_get(theirs.id) == before_device


async def test_stale_devices_can_be_removed_but_not_the_server(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    from custom_components.manualhive import async_remove_config_entry_device  # noqa: PLC0415

    entry = await setup_entry(hass, entry_data)
    devices = dr.async_get(hass)
    by_name = {d.name: d for d in dr.async_entries_for_config_entry(devices, entry.entry_id)}
    server = by_name["Manual Hive (127.0.0.1)"]
    dishwasher = by_name["Dishwasher"]
    assert not await async_remove_config_entry_device(hass, entry, server)
    assert not await async_remove_config_entry_device(hass, entry, dishwasher)
    fake.summary["devices"] = [d for d in fake.summary["devices"] if d["id"] != 12]
    await entry.runtime_data.async_refresh()
    assert await async_remove_config_entry_device(hass, entry, dishwasher)


async def test_nothing_happens_without_a_config_entry(
    hass: HomeAssistant, fake: FakeManualHive
) -> None:
    from homeassistant.setup import async_setup_component  # noqa: PLC0415

    assert await async_setup_component(hass, DOMAIN, {})
    await hass.async_block_till_done()
    assert fake.requests == []
    assert hass.states.async_all() == []


async def test_the_card_is_served_once_set_up(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict, hass_client
) -> None:
    from homeassistant.setup import async_setup_component  # noqa: PLC0415

    from custom_components.manualhive import CARD_URL  # noqa: PLC0415

    assert await async_setup_component(hass, "http", {})
    await setup_entry(hass, entry_data)
    client = await hass_client()
    resp = await client.get(CARD_URL)
    assert resp.status == 200
    body = await resp.text()
    assert "customElements.define('manualhive-card'" in body
