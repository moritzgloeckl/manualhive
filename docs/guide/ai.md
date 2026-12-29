[← Documentation index](../README.md)

# AI (optional)

Everything in Manual Hive works without AI, and AI is **off by default**. Manual Hive bundles no
model: you point it at a model server you run (or a cloud API you choose) under
**Manage › AI**, and switch each feature on separately.

- **Providers:** OpenAI-compatible servers (Ollama's `/v1`, llama.cpp server, LM
  Studio, vLLM, cloud services that speak that API), native Ollama, and Anthropic's
  Messages API. Text (chat), image and embedding models are chosen separately and may
  use different servers. Anthropic offers no embeddings, so meaning-based search needs
  an OpenAI-compatible or Ollama embedding model.
- **Features (each with its own switch):** *Reading new manuals* (page summaries,
  keywords and questions in your household's languages, document outlines, figure,
  icon and photo descriptions), *Meaning-based search*, *Ask your manuals*, *Smart
  import* (brand, model and document type for the Inbox and nameplate photos),
  *Maintenance and parts extraction* (codes, intervals and part numbers as suggestions)
  and *Cheat sheets* (AI key functions, on request).
- **Setup wizard and hardware tiers:** the wizard detects the machine, suggests a tier
  and the features that fit, checks the model server and measures its speed:

  | Tier | Detected as | Suggested |
  |---|---|---|
  | Raspberry Pi 5 class | no usable GPU, and under 7 GiB RAM, under 4 cores, an ARM board with 8 cores or fewer, or memory that could not be read | meaning-based search and background reading; Ask shows the best pages without writing an answer |
  | N100-class mini PC | no usable GPU and none of the Pi rules (7 GiB RAM or more, 4 cores or more, not an ARM board with 8 cores or fewer) | everything, with 2–4B models |
  | GPU or cloud | an NVIDIA card, or an AMD card with 6 GiB or more of its own memory (checked first) | everything, 7B and larger models |

  The rules are applied in that order: a usable GPU wins; memory is the smaller of the
  machine's and the container's limit. You can always pick another tier.
  Chat models under 3B parameters get a warning, and a model too slow for interactive
  answers sets Ask to "pages only". The suggested model names are suggestions only.
- **Grounded and reviewable:** codes, numbers and part numbers in AI text must appear on
  the page they came from, or they are dropped. Every Ask sentence cites a page and is
  checked against it; unsupported sentences are removed, and questions the manuals
  don't cover are refused with the best pages. AI text is labelled as AI, stored next to
  the original (never replacing it) with the model, prompt version and date, and
  editors can edit, approve or hide it. AI-written figure descriptions, AI key
  functions and every AI suggestion reach readers only after an editor approves them.
- **Privacy:** with a model server in your home network, nothing leaves it. With a
  cloud provider, Manage › AI marks it "Leaves your home network", and what goes there,
  each only while its switch is on, is:
  - *Reading new manuals:* page text with the manual's title, and for pictures the page
    crops **and the whole photo or scanned note** of documents uploaded as pictures,
    with the page text and the text read in the picture.
  - *Meaning-based search:* the text of every page and the AI text readers may see;
    the search words of signed-in users and Ask questions (not those with a digit, such as codes); with a reranker, the
    search words and up to 20 result passages.
  - *Ask your manuals:* the question, the 4 best pages you can see with their AI notes,
    and up to 3 earlier questions and answers.
  - *Smart import:* an Inbox document's file name, title and first 3 pages; **the
    whole nameplate photo** (with its serial number) and its OCR text.
  - *Maintenance and parts extraction:* page text with the manual's title.
  - *Cheat sheets* (when an editor asks): the device name and up to 6 of its pages.

  Pictures are re-encoded as JPEG without metadata (no camera data or GPS position)
  and downscaled, but whatever is in the frame goes with them. Every AI call is in the
  internet activity log with its token counts, never with the prompt or answer. API
  keys are write-only. **Receipts, warranty papers and links are never sent to any
  model** (Ask leaves them out entirely; the plain search still finds them), nor are
  device photos, settings and passwords. A new upload starts as type “Other” and is
  read like any document until someone sets its type to receipt or warranty;
  receipts and warranty cards added on a device page (“Add receipt”) are device
  attachments, which no AI feature reads. Setting a document's type to receipt or
  warranty deletes its AI text and figure text for good, approved and edited text
  included (the edit dialog and the Inbox warn first); set back to a manual, it is
  read again by itself. Guests on the home network (no sign-in) get
  no AI at all. The full list with sizes is in [What each AI feature sends](ai-data.md).
- **Limits:** one background queue with a daily budget, a monthly hard cap on every AI
  call, pause and resume; Ask has a per-person rate limit and a daily answer cap. AI
  logs (usage, activity, asked questions) are kept 90 days by default.
- **Delete all AI data** (Manage › AI, admins) removes AI text, figures (including
  figure text an editor approved or edited), suggestions, AI key functions, cheat
  sheet edits and approvals of AI-derived lines (figure legends and key functions),
  vectors, the queue, the Ask log and AI usage rows. Documents, settings and the error
  codes, tasks and parts a person accepted stay, even when AI suggested them (this
  month's usage totals are kept so the cost limits don't start over).
- **Evaluate a model:** `scripts/ai-eval.sh --yes --kind ollama --url
  http://127.0.0.1:11434 --model <model>` asks the generated evaluation manuals
  (`eval/ai/`, five languages) through the real Ask pipeline and reports retrieval
  recall@5, citation precision, refusal accuracy and prompt-injection resistance. It
  sends only those fixtures, never your documents, and never runs in CI.

The security details are in [SECURITY.md](../../SECURITY.md) and
[What each AI feature sends](ai-data.md).

## A local Ollama

Install Ollama on the same machine or another one in your home network, pull a model,
then in **Manage › AI** start the wizard and enter the server's address. Choose type
*Ollama* (address `http://HOST:11434`) or *OpenAI-compatible* (`http://HOST:11434/v1`).
Ollama listens on `127.0.0.1` only by default; to reach it from a container or another
machine, start it with `OLLAMA_HOST=0.0.0.0:11434` and keep port 11434 closed to the
internet (Ollama has no sign-in).

- **Native install (DietPi, Debian):** Ollama on the same machine is
  `http://127.0.0.1:11434`. On a Raspberry Pi 5 use it for meaning-based search and
  background reading; Ask then shows pages only.
- **Docker:** inside the container `localhost` is the container itself. Use
  `http://host.docker.internal:11434` (add `--add-host=host.docker.internal:host-gateway`
  on Linux), the bridge address of the host (`http://172.17.0.1:11434` on Docker's
  default bridge), or put both containers on one user-defined network
  (`docker network create ai`, `--network ai` for both) and use
  `http://ollama:11434`.
- **Unraid:** with Ollama from Community Applications, use
  `http://<your server's IP>:11434`, or the container name when both are on the same
  custom Docker network. See [`deploy/unraid/README.md`](../../deploy/unraid/README.md#ai-with-a-local-ollama).
- **Home Assistant App:** use the LAN address of the machine that runs Ollama (for
  example `http://192.168.1.50:11434`). Manual Hive calls it from the server side, so
  nothing changes for Ingress, and Ask answers stream through the Ingress panel. See
  [the app's docs](../../deploy/home-assistant/manualhive/DOCS.md#ai-with-a-local-ollama).

**Plain HTTP and keys.** A model server without an API key may use plain `http://`
anywhere in your home network. A key is sent over plain HTTP only to a home address
(127.0.0.0/8, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, `::1`,
`fc00::/7`, `fe80::/10`), checked again after each DNS lookup; anything else needs
`https://`, unless an admin explicitly allows it for that server. Carrier-grade NAT
addresses (100.64.0.0/10, used by Tailscale) count as public: use HTTPS there, or a
server without a key. Redirects are never followed.
