#!/usr/bin/env python3
"""Adds Manual Hive to a real Home Assistant the way the app's discovery does.

Starts Home Assistant Core (the `homeassistant` package of the Python that
runs this script, 2026.10 or newer) in a temporary configuration folder with
a small custom integration that, once Home Assistant has started:

1. sends the Supervisor's discovery message ({"url", "token"}, service
   `mcp`) to the Model Context Protocol integration's `hassio` step and
   confirms it, as clicking "Add" does;
2. sends the same message again (a restart of the app): no second entry;
3. lists the tools of the resulting LLM API and calls `lookup_code`,
   `device_facts` and `list_devices` through Home Assistant's own tool
   wrapper (as a conversation agent does), with a user in the context, and
   a device that does not exist.

Prints one JSON object. No Supervisor, no conversation agent (LLM) and no
voice pipeline are involved: those stay on the manual checklist
(deploy/home-assistant/manualhive/DOCS.md, "Assist / voice").

Usage: ha_real_check.py <mcp url> <token> <device phrase>
Exit code 3: Home Assistant is not installed for this Python.
"""

import json
import os
import subprocess
import sys
import tempfile
import textwrap

COMPONENT = textwrap.dedent(
    '''
    import json
    import time
    import traceback

    from homeassistant.const import EVENT_HOMEASSISTANT_STARTED
    from homeassistant.core import Context
    from homeassistant.helpers import llm
    from homeassistant.helpers.service_info.hassio import HassioServiceInfo

    DOMAIN = "mhcheck"
    UUID = "0f1e2d3c4b5a69788796a5b4c3d2e1f0"


    async def async_setup(hass, config):
        conf = config[DOMAIN]

        def discovery():
            return HassioServiceInfo(
                config={"url": conf["url"], "token": conf["token"]},
                name="Manual Hive",
                slug="local_manualhive",
                uuid=UUID,
            )

        async def run(_event):
            out = {}
            try:
                flow = hass.config_entries.flow
                r = await flow.async_init(
                    "mcp", context={"source": "hassio"}, data=discovery()
                )
                out["discovered"] = {"type": str(r["type"]), "step_id": r.get("step_id")}
                r = await flow.async_configure(r["flow_id"], {})
                out["added"] = {
                    "type": str(r["type"]),
                    "title": r.get("title"),
                    "reason": r.get("reason"),
                }
                await hass.async_block_till_done()
                r = await flow.async_init(
                    "mcp", context={"source": "hassio"}, data=discovery()
                )
                out["again"] = {"type": str(r["type"]), "reason": r.get("reason")}
                entries = hass.config_entries.async_entries("mcp")
                out["entries"] = len(entries)
                out["state"] = str(entries[0].state) if entries else None
                user = await hass.auth.async_create_user("Kitchen tablet")
                ctx = llm.LLMContext(
                    platform="conversation",
                    context=Context(user_id=user.id),
                    language="de",
                    assistant="conversation",
                    device_id=None,
                )
                api = await llm.async_get_api(hass, "mcp-local_manualhive", ctx)
                names = {t.name.split("__")[-1]: t.name for t in api.tools}
                out["tools"] = sorted(names)
                for key, tool, args in [
                    ("lookup_code", "lookup_code", {"code": "E24", "device": conf["phrase"]}),
                    ("device_facts", "device_facts", {"device": conf["phrase"]}),
                    ("list_devices", "list_devices", {}),
                    ("unknown", "device_facts", {"device": "the space shuttle"}),
                ]:
                    t0 = time.monotonic()
                    res = await api.async_call_tool(
                        llm.ToolInput(tool_name=names[tool], tool_args=args)
                    )
                    out[key] = {
                        "seconds": round(time.monotonic() - t0, 3),
                        "error": res.error,
                        "data": res.data,
                    }
            except Exception:  # noqa: BLE001 - reported to the caller
                out["exception"] = traceback.format_exc()
            with open(conf["out"], "w", encoding="utf-8") as f:
                json.dump(out, f)
            hass.async_create_task(hass.async_stop())

        hass.bus.async_listen_once(EVENT_HOMEASSISTANT_STARTED, run)
        return True
    '''
)


def free_port() -> int:
    import socket  # noqa: PLC0415

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    url, token, phrase = sys.argv[1:]
    try:
        import homeassistant.const as const  # noqa: PLC0415
    except ImportError:
        print("homeassistant is not installed", file=sys.stderr)
        return 3
    with tempfile.TemporaryDirectory() as cfg:
        comp = os.path.join(cfg, "custom_components", "mhcheck")
        os.makedirs(comp)
        with open(os.path.join(comp, "__init__.py"), "w", encoding="utf-8") as f:
            f.write(COMPONENT)
        with open(os.path.join(comp, "manifest.json"), "w", encoding="utf-8") as f:
            json.dump(
                {
                    "domain": "mhcheck",
                    "name": "Manual Hive check",
                    "version": "0.0.1",
                    "dependencies": ["mcp"],
                    "documentation": "https://example.invalid",
                    "codeowners": [],
                },
                f,
            )
        out = os.path.join(cfg, "result.json")
        with open(os.path.join(cfg, "configuration.yaml"), "w", encoding="utf-8") as f:
            # JSON is YAML; it quotes the token and the phrase safely.
            f.write(
                json.dumps(
                    {
                        "homeassistant": {"name": "Check", "time_zone": "UTC"},
                        "http": {"server_host": "127.0.0.1", "server_port": free_port()},
                        "logger": {"default": "warning"},
                        "mhcheck": {"url": url, "token": token, "phrase": phrase, "out": out},
                    }
                )
            )
        proc = subprocess.run(
            # Without --skip-pip: Home Assistant installs what its default
            # integrations need into this Python on the first run.
            [sys.executable, "-m", "homeassistant", "-c", cfg],
            capture_output=True,
            text=True,
            timeout=600,
            check=False,
        )
        if not os.path.exists(out):
            print(proc.stdout[-4000:], proc.stderr[-4000:], file=sys.stderr)
            return 1
        with open(out, encoding="utf-8") as f:
            result = json.load(f)
        result["home_assistant"] = const.__version__
        log = os.path.join(cfg, "home-assistant.log")
        if os.path.exists(log):
            with open(log, encoding="utf-8") as f:
                result["log_errors"] = [
                    line.strip()[:300]
                    for line in f
                    if " ERROR " in line and "mhcheck" not in line
                ][:20]
        print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
