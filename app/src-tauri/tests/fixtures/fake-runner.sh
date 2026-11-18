#!/bin/sh
# A fake Claude-Code CLI for the headless smoke test (RLY-1-7).
#
# Speaks the minimum of `Protocol::StreamJson` that `runtime/sessions.rs` reads: NDJSON on
# stdout, one JSON object per line, and NDJSON turns on stdin. Launch arguments are ignored on
# purpose — the real CLI's flags (`-p --input-format stream-json … --permission-prompt-tool
# stdio`) change nothing about the wire shapes below.
#
# Per turn ({"type":"user",…} on stdin):
#   1. system/init            — carries session_id, which `apply_event` stores for `--resume`
#   2. assistant text deltas  — forwarded verbatim as `agent://session/event`
#   3. result                 — closes the turn and returns the session to Idle
# A prompt containing `ask-permission` inserts a `can_use_tool` control request before the
# deltas and blocks until the client's `control_response` line arrives; `ask-edit` does the same
# for an `Edit` call whose old and new strings are fixed canaries.
# stdin EOF ends the loop, which is how `stop` (kill flag → SIGKILL on the group) or a closed
# pipe shuts this down cleanly.

SESSION_ID="sess-fake-runner-1"
MODEL="fake-model"
turn=0

# The launch arguments, when a test sets RELAY_TEST_ARGV_LOG (one per line). `--resume <id>` is
# the whole of what reattaching a thread looks like from here — it changes none of the wire shapes
# below — so argv is the only place a test can see whether it was passed.
# Written beside the log and renamed onto it, so a reader sees no list or the whole list — never
# the first few arguments of one (a loaded machine can pause this shell between two appends).
if [ -n "$RELAY_TEST_ARGV_LOG" ]; then
  : > "$RELAY_TEST_ARGV_LOG.$$"
  for arg in "$@"; do printf '%s\n' "$arg" >> "$RELAY_TEST_ARGV_LOG.$$"; done
  mv -f "$RELAY_TEST_ARGV_LOG.$$" "$RELAY_TEST_ARGV_LOG"
fi

emit() { printf '%s\n' "$1"; }

assistant() {
  emit "{\"type\":\"assistant\",\"session_id\":\"$SESSION_ID\",\"message\":{\"id\":\"msg_$turn\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"$1\"}]}}"
}

while IFS= read -r line; do
  # Only a turn drives output. Control traffic (interrupt, set_model, a late control_response)
  # is read and ignored, exactly as an idle CLI would treat it here.
  case "$line" in
    *'"type":"user"'*) ;;
    *) continue ;;
  esac
  turn=$((turn + 1))

  emit "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"$SESSION_ID\",\"model\":\"$MODEL\",\"tools\":[],\"permissionMode\":\"default\"}"

  case "$line" in
    *ask-edit*)
      emit "{\"type\":\"control_request\",\"request_id\":\"perm-$turn\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Edit\",\"display_name\":\"Edit\",\"input\":{\"file_path\":\"notes.md\",\"old_string\":\"EDIT-OLD-CANARY-2b9c\",\"new_string\":\"EDIT-NEW-CANARY-7d41\"}}}"
      while IFS= read -r answer; do
        case "$answer" in
          *'"type":"control_response"'*) break ;;
        esac
      done
      assistant "permission answered"
      ;;
    *ask-permission*)
      emit "{\"type\":\"control_request\",\"request_id\":\"perm-$turn\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",\"display_name\":\"Bash\",\"input\":{\"command\":\"echo hi\"}}}"
      # Blocked until answered — the agent may not act before the user decides.
      while IFS= read -r answer; do
        case "$answer" in
          *'"type":"control_response"'*) break ;;
        esac
      done
      assistant "permission answered"
      ;;
  esac

  assistant "hello from turn $turn"
  assistant "done"
  emit "{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"$SESSION_ID\",\"is_error\":false,\"result\":\"turn $turn complete\",\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":3,\"output_tokens\":5},\"modelUsage\":{\"$MODEL\":{\"contextWindow\":200000}}}"
done
