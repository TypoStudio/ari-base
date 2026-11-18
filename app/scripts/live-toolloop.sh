#!/usr/bin/env bash
# One prompt through the real tool loop against a real model (plan P4 §9), for a person who has one.
#
#   app/scripts/live-toolloop.sh --runner ollama   --model <a model whose /api/show lists "tools">
#   app/scripts/live-toolloop.sh --runner lmstudio --model <a model trained for tool use>
#   printf '%s\n' "$KEY" | app/scripts/live-toolloop.sh --runner anthropic --model <model>
#   app/scripts/live-toolloop.sh --runner openai-compat --model <m> --base-url <url> [--key-on-stdin]
#
# --base-url points it anywhere, a fake server included. The key, when one is needed, is read from
# stdin and never put in argv. Nothing is downloaded: pulling a model is the person's choice.
#
# What it checks: the model answers with a native tool call that the loop reads, the gate holds it
# for approval (answered `allow` by a scripted page), the call reaches this repository's server/
# started under node (its `add_note` writes a note), the result goes back in the vendor's form, and
# the turn completes. Needs node 22.13+ on PATH and server/node_modules (`npm ci --ignore-scripts`).
# Prints the turn's events and PASS or FAIL; exits non-zero on FAIL.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/src-tauri"
exec cargo run --quiet --example live_toolloop -- "$@"
