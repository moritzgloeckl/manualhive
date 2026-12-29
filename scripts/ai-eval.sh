#!/usr/bin/env bash
# The AI evaluation against a real, configured AI provider: the
# labelled questions of eval/ai/ (generated fixture manuals in EN, DE, FR,
# IT and NL) are asked through the real Ask pipeline and the report gives
# retrieval recall@5, citation precision, refusal accuracy, answer
# correctness, prompt-injection resistance and the negation-flip removal
# rate (markdown and JSON).
#
# This is a manual tool. It never runs in CI (CI runs the same harness
# against a local fake provider as part of `cargo test`). It sends every
# fixture page and question to the provider you name: with a cloud
# provider that costs money and the text leaves your network. Only the
# generated fixtures of eval/ai/ are sent, never your own documents.
#
# Usage:
#   scripts/ai-eval.sh --yes --kind openai|ollama|anthropic --url URL --model MODEL \
#                      [--embed-model MODEL] [--out DIR]
# The API key, if the provider needs one, comes from the environment
# variable MANUALHIVE_EVAL_KEY (never a command-line argument, which other
# users can see in the process list).
# Without --yes it explains what would be sent and stops.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KIND=""
URL=""
MODEL=""
EMBED=""
OUT="$ROOT/target/ai-eval/real"
YES=0

usage() {
  sed -n '2,21p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  exit "${1:-0}"
}

while [ $# -gt 0 ]; do
  case "$1" in
    --yes) YES=1 ;;
    --kind) KIND="${2:-}"; shift ;;
    --url) URL="${2:-}"; shift ;;
    --model) MODEL="${2:-}"; shift ;;
    --embed-model) EMBED="${2:-}"; shift ;;
    --out) OUT="${2:-}"; shift ;;
    -h|--help) usage 0 ;;
    *) echo "unknown argument: $1" >&2; usage 2 ;;
  esac
  shift
done

if [ -n "${CI:-}" ]; then
  echo "ai-eval.sh does not run in CI (it would send data to a real provider)." >&2
  exit 2
fi
if [ -z "$KIND" ] || [ -z "$URL" ] || [ -z "$MODEL" ]; then
  echo "--kind, --url and --model are required." >&2
  usage 2
fi
case "$KIND" in
  openai|ollama|anthropic) ;;
  *) echo "--kind must be openai, ollama or anthropic." >&2; exit 2 ;;
esac

QUESTIONS="$(grep -c '"id":' "$ROOT/eval/ai/questions.json" || true)"
cat >&2 <<MSG
About to run the AI evaluation against a real provider:
  provider: $KIND at $URL
  chat model: $MODEL${EMBED:+, embedding model: $EMBED}
  questions: $QUESTIONS (each one chat call; every fixture page is embedded once with --embed-model)
All fixture pages and questions of eval/ai/ are sent to that address. With a
cloud provider this is billed to your account and the text leaves your
network. Your own documents are never sent.
MSG
if [ "$YES" != 1 ]; then
  echo "Nothing was sent. Re-run with --yes to go ahead." >&2
  exit 1
fi

mkdir -p "$OUT"
export MANUALHIVE_EVAL_CONFIRM=yes
export MANUALHIVE_EVAL_KIND="$KIND"
export MANUALHIVE_EVAL_URL="$URL"
export MANUALHIVE_EVAL_MODEL="$MODEL"
export MANUALHIVE_EVAL_EMBED_MODEL="$EMBED"
export MANUALHIVE_EVAL_OUT="$OUT"
cd "$ROOT"
cargo test -p manualhive-server --test ai_eval -- --ignored --exact \
  ai_eval_with_a_real_provider --nocapture
echo "Report: $OUT/report.md and $OUT/report.json" >&2
