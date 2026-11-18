#!/bin/sh
# fake-runner.sh that first writes its working directory to RELAY_TEST_CWD_LOG, when set — the one
# fact about a launch its argv does not carry.
if [ -n "$RELAY_TEST_CWD_LOG" ]; then pwd -P > "$RELAY_TEST_CWD_LOG"; fi
exec "$(dirname "$0")/fake-runner.sh" "$@"
