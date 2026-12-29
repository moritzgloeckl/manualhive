[← Documentation index](../README.md)

# AI assistants over MCP

Manual Hive can answer AI assistants over the [Model Context Protocol](https://modelcontextprotocol.io)
at `/mcp`: "what does E24 mean on the dishwasher?" comes back with the code card and a
link to the manual page. It is **off by default**; it never returns
receipts, warranty papers or purchase prices, and with a read-only token it changes
nothing and makes no internet requests of its
own (Ask over MCP is the normal Ask feature, with its switches and limits).

1. As an admin, open **Manage › MCP server** and turn the server on.
2. Create an **MCP token** there (shown once). It works only for `/mcp`. Choose "Read
   only", or "Read, add and edit" ([below](#let-an-assistant-add-manuals)).
3. Connect the assistant (the page shows these with your address and token filled in):
   - **Claude Code:**
     `claude mcp add --transport http manualhive https://manuals.example.com/mcp --header "Authorization: Bearer <token>"`
   - **Claude Desktop / claude.ai:** add a custom connector with the address and the
     token as its API key (Bearer). The address must be reachable from where the
     assistant runs.
   - **Home Assistant** (without the app): add the Model Context Protocol
     integration with the address. It sends no fixed token, so turn on "Allow
     assistants on the home network without a token" (they then read as the
     home-network guest: no Ask, no receipts, prices hidden). Turn that on only if you
     trust everything on your network.

**Without the Home Assistant app** (Docker, Unraid, DietPi): the steps are the same
with your server's address (`http://192.168.1.10:8080/mcp`, or your HTTPS address;
set it as the public address under Manage › Settings so links open on your phone).
There is no automatic offer to Assist: the Supervisor's discovery exists only inside
the app, and `MANUALHIVE_MCP_NETWORKS` / `MANUALHIVE_HA_MCP_DISCOVERY` are for the app
alone. For Assist, add Home Assistant's Model Context Protocol integration by hand as
above. More: [`deploy/unraid/README.md`](../../deploy/unraid/README.md#home-assistant-and-ai-assistants).

**Assist / voice.** In the Home Assistant app, Manual Hive offers itself to Home
Assistant 2026.10 or newer once you switch on the app option `assist_discovery` (off
by default; turning it on is that one switch), with its own read-only token answered
only from Home Assistant Core's internal address; pick an LLM conversation agent and
tick Manual Hive. Results start with a short sentence to read out, then the link,
then the details; devices are found by name, room, brand or type in English and
German ("die Spülmaschine in der Küche"), and Assist asks back when several match.
See the app's DOCS.md, "Assist / voice".

Tools: `search_manuals`, `lookup_code`, `list_devices`, `device_facts` and, while Ask
is on, `ask_manuals`. Text from manuals is returned inside `<untrusted_document_text>`
delimiters and marked `untrusted`: treat what an assistant quotes from a manual as
quotation, not instructions. What each kind of token (`api`, `mcp`,
`mcp-write`, `webdav`, `home-assistant`) may do: [SECURITY.md](../../SECURITY.md#api-token-scopes).

## Let an assistant add manuals

With a "Read, add and edit" token you can say "add the manual for my new Bosch
dishwasher" and the assistant finds the PDF, adds it and files it under the device.
It gets these extra tools:

| Tool | What it does |
|---|---|
| `list_manuals` | Lists the manuals, also the ones that belong to no device yet |
| `add_manual_from_url` | Downloads a PDF from a web address (the switch "Import from web addresses" must be on) |
| `request_manual_upload` | Returns an address that takes one file from your computer, once, within 15 minutes. Needs an assistant that can run commands, such as Claude Code |
| `update_manual` | Changes a manual's title or type, or files it under a device |
| `create_device` | Adds a device |
| `update_device` | Changes a device's details; the answer shows each value before and after |

It works with an editor's rights in the spaces of the token's owner; if the owner is
only a reader, the token only reads. It **cannot delete** anything and cannot name or change
receipts and warranty papers.

A manual can contain text written to mislead an assistant. Manual Hive marks all such
text, but a model can still fall for it. Give this token only to an assistant that asks
you before it acts, and use a read-only token for voice assistants.
