"""Config flow (address and token, checked against the summary) and options."""

from __future__ import annotations

from homeassistant import config_entries
from homeassistant.const import CONF_TOKEN, CONF_URL
from homeassistant.core import HomeAssistant
from homeassistant.data_entry_flow import FlowResultType

from custom_components.manualhive.const import CONF_SCAN_INTERVAL, DOMAIN

from .conftest import INSTANCE_ID, MCP_TOKEN, TOKEN, FakeManualHive, setup_entry


async def _start(hass: HomeAssistant):
    result = await hass.config_entries.flow.async_init(
        DOMAIN, context={"source": config_entries.SOURCE_USER}
    )
    assert result["type"] is FlowResultType.FORM
    assert result["step_id"] == "user"
    return result


async def test_user_flow_creates_an_entry(hass: HomeAssistant, fake: FakeManualHive) -> None:
    result = await _start(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"],
        {CONF_URL: f"{fake.url}/", CONF_TOKEN: f" {TOKEN} ", "verify_ssl": True},
    )
    await hass.async_block_till_done()
    assert result["type"] is FlowResultType.CREATE_ENTRY, result
    assert result["title"] == "Manual Hive (127.0.0.1)"
    assert result["data"] == {CONF_URL: fake.url, CONF_TOKEN: TOKEN, "verify_ssl": True}
    # The token was checked against the summary, with the Bearer header.
    first = fake.summary_requests()[0]
    assert first[0] == "GET"
    assert first[2] == f"Bearer {TOKEN}"
    # Set up right away: the entities exist.
    assert hass.states.get("todo.manual_hive_127_0_0_1_reminders") is not None


async def test_user_flow_errors(hass: HomeAssistant, fake: FakeManualHive) -> None:
    result = await _start(hass)
    for url, token, error in [
        ("ftp://example.com", TOKEN, {CONF_URL: "invalid_url"}),
        ("not a url", TOKEN, {CONF_URL: "invalid_url"}),
        (fake.url, "mht_wrong", {"base": "invalid_auth"}),
        (fake.url, MCP_TOKEN, {"base": "wrong_scope"}),
        ("http://127.0.0.1:9", TOKEN, {"base": "cannot_connect"}),
    ]:
        result = await hass.config_entries.flow.async_configure(
            result["flow_id"], {CONF_URL: url, CONF_TOKEN: token, "verify_ssl": True}
        )
        assert result["type"] is FlowResultType.FORM, url
        assert result["errors"] == error, (url, token)
    # Not a Manual Hive server (no summary).
    fake.fail = 404
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_URL: fake.url, CONF_TOKEN: TOKEN, "verify_ssl": True}
    )
    assert result["errors"] == {"base": "cannot_connect"}
    fake.fail = None
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_URL: fake.url, CONF_TOKEN: TOKEN, "verify_ssl": True}
    )
    assert result["type"] is FlowResultType.CREATE_ENTRY


async def test_the_same_server_is_added_once(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    await setup_entry(hass, entry_data)
    result = await _start(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_URL: fake.url.upper(), CONF_TOKEN: TOKEN, "verify_ssl": True}
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "already_configured"


async def test_options_set_the_poll_interval(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    entry = await setup_entry(hass, entry_data)
    assert entry.runtime_data.update_interval.total_seconds() == 15 * 60
    result = await hass.config_entries.options.async_init(entry.entry_id)
    assert result["type"] is FlowResultType.FORM
    result = await hass.config_entries.options.async_configure(
        result["flow_id"], {CONF_SCAN_INTERVAL: 5}
    )
    await hass.async_block_till_done()
    assert result["type"] is FlowResultType.CREATE_ENTRY
    assert entry.options == {CONF_SCAN_INTERVAL: 5}
    # Reloaded with the new interval.
    assert entry.runtime_data.update_interval.total_seconds() == 5 * 60


async def test_a_refused_token_asks_for_a_new_one(
    hass: HomeAssistant, fake: FakeManualHive, entry_data: dict
) -> None:
    entry = await setup_entry(hass, entry_data)
    fake.fail = 401
    await entry.runtime_data.async_refresh()
    await hass.async_block_till_done()
    flows = hass.config_entries.flow.async_progress_by_handler(DOMAIN)
    assert [f["context"]["source"] for f in flows] == ["reauth"]
    fake.fail = None
    result = await hass.config_entries.flow.async_configure(
        flows[0]["flow_id"], {CONF_TOKEN: "mht_wrong"}
    )
    assert result["errors"] == {"base": "invalid_auth"}
    result = await hass.config_entries.flow.async_configure(
        flows[0]["flow_id"], {CONF_TOKEN: TOKEN}
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "reauth_successful"


async def test_one_server_by_two_addresses_is_added_once(
    hass: HomeAssistant, fake: FakeManualHive
) -> None:
    """The unique id is the server's instance id, so the same
    server added by host name and then by IP address is one entry."""
    from pytest_homeassistant_custom_component.common import MockConfigEntry  # noqa: PLC0415

    port = fake.url.rsplit(":", 1)[1]
    MockConfigEntry(
        domain=DOMAIN,
        data={CONF_URL: f"http://manualhive.local:{port}", CONF_TOKEN: TOKEN},
        unique_id=INSTANCE_ID,
    ).add_to_hass(hass)
    result = await _start(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_URL: fake.url, CONF_TOKEN: TOKEN, "verify_ssl": True}
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "already_configured"
    # It was asked: the summary told the instance id.
    assert len(fake.summary_requests()) == 1


async def test_without_an_instance_id_the_address_is_normalised(
    hass: HomeAssistant, fake: FakeManualHive
) -> None:
    """An older server sends no instance id: the unique id is the address
    with scheme and host in lower case and the port given."""
    del fake.summary["instance_id"]
    result = await _start(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"], {CONF_URL: fake.url, CONF_TOKEN: TOKEN, "verify_ssl": True}
    )
    assert result["type"] is FlowResultType.CREATE_ENTRY
    port = fake.url.rsplit(":", 1)[1]
    assert result["result"].unique_id == f"http://127.0.0.1:{port}"
    result = await _start(hass)
    result = await hass.config_entries.flow.async_configure(
        result["flow_id"],
        {CONF_URL: fake.url.upper() + "/", CONF_TOKEN: TOKEN, "verify_ssl": True},
    )
    assert result["type"] is FlowResultType.ABORT
    assert result["reason"] == "already_configured"


async def test_a_malformed_schema_is_cannot_connect(
    hass: HomeAssistant, fake: FakeManualHive
) -> None:
    """A summary whose schema is not a number is not a Manual
    Hive server we understand: "cannot connect", not "unknown error"."""
    result = await _start(hass)
    for bad in ["one", None, [1], {"v": 1}, True]:
        fake.summary["schema"] = bad
        result = await hass.config_entries.flow.async_configure(
            result["flow_id"], {CONF_URL: fake.url, CONF_TOKEN: TOKEN, "verify_ssl": True}
        )
        assert result["type"] is FlowResultType.FORM, bad
        assert result["errors"] == {"base": "cannot_connect"}, bad
