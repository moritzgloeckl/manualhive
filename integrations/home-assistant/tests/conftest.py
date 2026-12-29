"""A fake Manual Hive server (a real HTTP server on 127.0.0.1) and fixtures.

The fake speaks the two routes the integration uses with the shapes of
`GET /api/ha/summary` (schema 1) and `POST /api/tasks/{id}/done`, checks the
Bearer token like the server (401 unknown, 403 wrong scope) and answers 304
for a matching `If-None-Match`. It records every request.
"""

from __future__ import annotations

from collections.abc import AsyncGenerator
import copy
from dataclasses import dataclass, field
import hashlib
import json
from typing import Any

from aiohttp import web
from homeassistant.const import CONF_TOKEN, CONF_URL
from homeassistant.core import HomeAssistant
import pytest

pytest_plugins = "pytest_homeassistant_custom_component"

TOKEN = "mht_ha_test_token_4f1e"
MCP_TOKEN = "mht_mcp_scope_token_77"

INSTANCE_ID = "5f0c3d0a9b8e4c1d2e3f405162738495"

SUMMARY: dict[str, Any] = {
    "schema": 1,
    "instance_id": INSTANCE_ID,
    "version": "1.0.0",
    "today": "2026-12-15",
    "base_url": "",
    "counts": {
        "devices": 3,
        "devices_with_manual": 2,
        "devices_without_manual": 1,
        "reminders": 2,
        "reminders_due": 1,
        "reminders_overdue": 1,
    },
    "devices": [
        {
            "id": 12,
            "name": "Dishwasher",
            "location": "House › Kitchen",
            "warranty_end": "2099-03-01",
            "manuals": 1,
            "path": "/device/12",
            "url": "",
            "pins": [
                {
                    "title": "Error codes",
                    "document_id": 3,
                    "page": 14,
                    "path": "/view/3#page=14",
                    "url": "",
                }
            ],
            "next_reminder": {
                "id": 7,
                "title": "Clean the filter",
                "due": "2026-12-01",
                "days_left": -14,
            },
        },
        {
            "id": 15,
            "name": "Washing machine",
            "location": None,
            "warranty_end": None,
            "manuals": 2,
            "path": "/device/15",
            "url": "",
            "pins": [],
            "next_reminder": None,
        },
    ],
    "reminders": [
        {
            "id": 7,
            "title": "Clean the filter",
            "device_id": 12,
            "device_name": "Dishwasher",
            "due": "2026-12-01",
            "days_left": -14,
            "status": "overdue",
            "last_done": None,
            "every": 3,
            "unit": "month",
            "path": "/device/12",
            "url": "",
        },
        {
            "id": 9,
            "title": "Descale",
            "device_id": 15,
            "device_name": "Washing machine",
            "due": "2027-02-01",
            "days_left": 48,
            "status": "upcoming",
            "last_done": None,
            "every": 6,
            "unit": "month",
            "path": "/device/15",
            "url": "",
        },
    ],
}


@dataclass
class FakeManualHive:
    """State and request log of the fake server."""

    url: str = ""
    summary: dict[str, Any] = field(default_factory=lambda: copy.deepcopy(SUMMARY))
    #: (method, path, Authorization, If-None-Match)
    requests: list[tuple[str, str, str | None, str | None]] = field(default_factory=list)
    done: list[int] = field(default_factory=list)
    #: Answer this status to every request when set.
    fail: int | None = None

    def body(self) -> bytes:
        s = copy.deepcopy(self.summary)
        s["base_url"] = self.url
        for d in s["devices"]:
            d["url"] = self.url + d["path"]
            for p in d["pins"]:
                p["url"] = self.url + p["path"]
        for r in s["reminders"]:
            r["url"] = self.url + r["path"]
        return json.dumps(s).encode()

    def summary_requests(self) -> list[tuple[str, str, str | None, str | None]]:
        return [r for r in self.requests if r[1] == "/api/ha/summary"]


def _auth(request: web.Request) -> web.Response | None:
    header = request.headers.get("Authorization")
    if header == f"Bearer {MCP_TOKEN}":
        return web.json_response(
            {"error": "token_scope", "message": "this API token may only be used for MCP"},
            status=403,
        )
    if header != f"Bearer {TOKEN}":
        return web.json_response(
            {"error": "unauthorized", "message": "invalid, expired or revoked API token"},
            status=401,
        )
    return None


@pytest.fixture
async def fake(socket_enabled: None) -> AsyncGenerator[FakeManualHive]:
    """A running fake Manual Hive (on 127.0.0.1; `socket_enabled` lets it
    listen, Home Assistant's test plugin still only allows connections to
    127.0.0.1)."""
    state = FakeManualHive()

    async def summary(request: web.Request) -> web.Response:
        state.requests.append(
            (
                request.method,
                request.path,
                request.headers.get("Authorization"),
                request.headers.get("If-None-Match"),
            )
        )
        if state.fail:
            return web.json_response({"error": "x", "message": "boom"}, status=state.fail)
        if (refused := _auth(request)) is not None:
            return refused
        body = state.body()
        etag = '"' + hashlib.sha256(body).hexdigest()[:32] + '"'
        if request.headers.get("If-None-Match") == etag:
            return web.Response(status=304, headers={"ETag": etag})
        return web.Response(
            body=body,
            content_type="application/json",
            headers={"ETag": etag, "Cache-Control": "private, no-cache"},
        )

    async def done(request: web.Request) -> web.Response:
        state.requests.append(
            (request.method, request.path, request.headers.get("Authorization"), None)
        )
        if (refused := _auth(request)) is not None:
            return refused
        task_id = int(request.match_info["id"])
        reminder = next((r for r in state.summary["reminders"] if r["id"] == task_id), None)
        if reminder is None:
            return web.json_response(
                {"error": "not_found", "message": "task not found"}, status=404
            )
        state.done.append(task_id)
        # The server schedules the next due date.
        reminder["due"] = "2027-03-15"
        reminder["days_left"] = 90
        reminder["status"] = "upcoming"
        reminder["last_done"] = "2026-12-15"
        state.summary["counts"]["reminders_due"] = 0
        state.summary["counts"]["reminders_overdue"] = 0
        return web.json_response({"task": {"id": task_id}, "log": {}})

    async def anything_else(request: web.Request) -> web.Response:
        state.requests.append(
            (request.method, request.path, request.headers.get("Authorization"), None)
        )
        return web.json_response({"error": "token_scope", "message": "no"}, status=403)

    app = web.Application()
    app.router.add_get("/api/ha/summary", summary)
    app.router.add_post("/api/tasks/{id}/done", done)
    app.router.add_route("*", "/{tail:.*}", anything_else)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]
    state.url = f"http://127.0.0.1:{port}"
    yield state
    await runner.cleanup()


@pytest.fixture(autouse=True)
def auto_enable_custom_integrations(enable_custom_integrations: None) -> None:
    """Loads custom_components/manualhive."""


@pytest.fixture
def entry_data(fake: FakeManualHive) -> dict[str, Any]:
    """Config entry data for the fake server."""
    return {CONF_URL: fake.url, CONF_TOKEN: TOKEN, "verify_ssl": True}


async def setup_entry(hass: HomeAssistant, data: dict[str, Any], options: dict | None = None):
    """Adds and sets up a config entry."""
    from pytest_homeassistant_custom_component.common import MockConfigEntry  # noqa: PLC0415

    entry = MockConfigEntry(
        domain="manualhive",
        title="Manual Hive (127.0.0.1)",
        data=data,
        options=options or {},
        unique_id=INSTANCE_ID,
    )
    entry.add_to_hass(hass)
    assert await hass.config_entries.async_setup(entry.entry_id)
    await hass.async_block_till_done()
    return entry
