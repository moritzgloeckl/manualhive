#!/usr/bin/env python3
"""MCP conformance run: drives a Manual Hive server with the official
Python MCP client (the `mcp` package Home Assistant uses).

Usage: mcp_conformance.py <url> <token> <mode>

<mode> is "legacy" (the initialize handshake, as older clients do) or
"auto" (server/discover first, MCP 2026-07-28). Prints one JSON object with
what the server answered; the Rust test `tests/mcp_conformance.rs` checks it.
Exits 3 when the `mcp` package is not installed (the test then skips).
"""

import asyncio
import json
import sys

try:
    import httpx2 as httpx  # mcp >= 2.x
except ImportError:  # pragma: no cover - older mcp releases use httpx
    try:
        import httpx  # type: ignore[no-redef]
    except ImportError:
        print("the mcp package is not installed", file=sys.stderr)
        sys.exit(3)

try:
    from mcp import Client
    from mcp.client.streamable_http import streamable_http_client
except ImportError:
    print("the mcp package is not installed", file=sys.stderr)
    sys.exit(3)


def dump(result):
    """A CallToolResult as plain JSON."""
    texts = [c.text for c in result.content if getattr(c, "type", None) == "text"]
    return {
        "is_error": bool(result.is_error),
        "texts": texts,
        "structured": result.structured_content,
    }


async def main(url: str, token: str, mode: str) -> dict:
    out: dict = {"mode": mode}
    headers = {"Authorization": f"Bearer {token}"}
    async with httpx.AsyncClient(headers=headers, timeout=30) as http:
        transport = streamable_http_client(url, http_client=http, terminate_on_close=False)
        async with Client(transport, mode=mode) as client:
            session = client.session
            out["protocol_version"] = session.protocol_version
            tools = await client.list_tools()
            out["tools"] = sorted(t.name for t in tools.tools)
            out["read_only"] = all(
                t.annotations is not None and t.annotations.read_only_hint for t in tools.tools
            )
            out["search"] = dump(await client.call_tool("search_manuals", {"query": "E24"}))
            out["code"] = dump(
                await client.call_tool("lookup_code", {"code": "E24", "device": "dishwasher"})
            )
            out["devices"] = dump(await client.call_tool("list_devices", {}))
            out["facts"] = dump(await client.call_tool("device_facts", {"device": "the dishwasher"}))
            out["unknown_device"] = dump(
                await client.call_tool("device_facts", {"device": "space shuttle"})
            )
    return out


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[3] not in ("legacy", "auto"):
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    print(json.dumps(asyncio.run(main(sys.argv[1], sys.argv[2], sys.argv[3]))))
