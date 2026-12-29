#!/usr/bin/env python3
"""Home Assistant's MCP client, replayed.

Usage: ha_mcp_client.py <url> <token> <phrase>

Does what Home Assistant's "Model Context Protocol" integration does
(homeassistant/components/mcp/coordinator.py, HA 2026.12, `mcp==2.3.0`):

- every operation opens its own session: an httpx2 client with HA's
  User-Agent, a static `Authorization: Bearer` token (the token an app
  publishes through Supervisor discovery), timeout 30 s (read 300 s),
  redirects followed and a hook that raises on error answers to POSTs;
  `streamable_http_client` + `ClientSession`, `initialize()` (the legacy
  handshake, which also sends `notifications/initialized`);
- the coordinator's update: `list_tools()`, each tool's input schema
  converted for the LLM API;
- a tool call as Assist makes it: `call_tool(name, args,
  meta={"io.home-assistant/user_id": ...})` (the user id is sent only for
  servers set up through app discovery), all within HA's 30 s timeout,
  the result dumped as HA dumps it (`model_dump(by_alias, exclude_unset,
  exclude_none)`).

Prints one JSON object: the server info, the tools, the calls' results and
timings, and every HTTP request the client sent (method, headers with the
token masked, JSON body), so the request shapes can be recorded as a
fixture. Exits 3 when the `mcp` package is not installed.
"""

import asyncio
import json
import sys
import time

try:
    import httpx2
    from mcp.client.session import ClientSession
    from mcp.client.streamable_http import streamable_http_client
except ImportError:
    print("the mcp package is not installed", file=sys.stderr)
    sys.exit(3)

TIMEOUT = 30  # homeassistant/components/mcp/coordinator.py
META_USER_ID = "io.home-assistant/user_id"
USER_AGENT = (
    f"HomeAssistant/2026.12.1 httpx2/{getattr(httpx2, '__version__', '0')} "
    f"Python/{sys.version_info[0]}.{sys.version_info[1]}"
)

REQUESTS: list = []


async def _record(request: httpx2.Request) -> None:
    headers = {}
    for k, v in request.headers.items():
        k = k.lower()
        headers[k] = "Bearer <token>" if k == "authorization" else v
    try:
        body = json.loads(request.content) if request.content else None
    except (ValueError, httpx2.RequestNotRead):
        body = None
    REQUESTS.append({"method": request.method, "headers": headers, "body": body})


async def _raise_on_post_error(response: httpx2.Response) -> None:
    if response.request.method == "POST":
        response.raise_for_status()


def _client(token: str) -> httpx2.AsyncClient:
    return httpx2.AsyncClient(
        timeout=httpx2.Timeout(TIMEOUT, read=300),
        follow_redirects=True,
        headers={"User-Agent": USER_AGENT, "Authorization": f"Bearer {token}"},
        event_hooks={"request": [_record], "response": [_raise_on_post_error]},
    )


def _dump(result) -> dict:
    return result.model_dump(by_alias=True, exclude_unset=True, exclude_none=True)


async def update(url: str, token: str) -> dict:
    """The coordinator's update: initialize, then list the tools."""
    async with asyncio.timeout(TIMEOUT):
        async with _client(token) as http, streamable_http_client(
            url=url, http_client=http
        ) as (read, write), ClientSession(read, write) as session:
            info = await session.initialize()
            tools = await session.list_tools()
    return {
        "server": info.server_info.name,
        "protocol_version": info.protocol_version,
        "tools_capability": info.capabilities.tools is not None,
        "tools": [
            {
                "name": t.name,
                "read_only": bool(t.annotations and t.annotations.read_only_hint),
                "input_schema": t.input_schema,
            }
            for t in tools.tools
        ],
    }


async def call(url: str, token: str, name: str, args: dict) -> dict:
    """One Assist tool call, as `ModelContextProtocolTool.async_call`."""
    started = time.monotonic()
    async with asyncio.timeout(TIMEOUT):
        async with _client(token) as http, streamable_http_client(
            url=url, http_client=http
        ) as (read, write), ClientSession(read, write) as session:
            await session.initialize()
            result = await session.call_tool(
                name, args, meta={META_USER_ID: "0123456789abcdef0123456789abcdef"}
            )
    return {
        "seconds": round(time.monotonic() - started, 3),
        "error": bool(result.is_error),
        "data": _dump(result),
    }


async def main(url: str, token: str, phrase: str) -> dict:
    out = {"update": await update(url, token)}
    out["lookup_code"] = await call(url, token, "lookup_code", {"code": "E24", "device": phrase})
    out["device_facts"] = await call(url, token, "device_facts", {"device": phrase})
    out["unknown"] = await call(url, token, "device_facts", {"device": "the space shuttle"})
    out["requests"] = REQUESTS
    return out


if __name__ == "__main__":
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    print(json.dumps(asyncio.run(main(sys.argv[1], sys.argv[2], sys.argv[3]))))
