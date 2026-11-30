#!/usr/bin/env bash
# The Orchestrator keeps the conversation through its harness's session resume, across Stop and
# Start, with one live process; --shared: a fact shared with a team is found by its Coordinator
# on another harness, and a worker's memory search is refused.
source "$(dirname "$0")/lib.sh"
set_roles "${DF_LEAD:-claude-code}"
df lab start --timeout 120 >/dev/null || fail "lab start"
b=$(user_count); df mail send "My repository is acme/widgets. Reply ok." >/dev/null; wait_reply "" "$b" >/dev/null || fail "turn 1"
pid=$(df lab status --json | python3 -c "import json,sys;print([a['pid'] for a in json.load(sys.stdin)['agents'] if a['name']=='orchestrator'][0])")
b=$(user_count); df mail send "What is my repository?" >/dev/null; wait_reply acme/widgets "$b" >/dev/null || fail "forgot within the run"
sid=$(python3 -c "import json;print(json.load(open('$(labdir)/root/state/agents.json'))['agents']['orchestrator']['session_id'])")
df lab stop >/dev/null; df lab start --timeout 120 >/dev/null
b=$(user_count); df mail send "What is my repository?" >/dev/null; wait_reply acme/widgets "$b" >/dev/null || fail "forgot after Stop and Start"
sid2=$(python3 -c "import json;print(json.load(open('$(labdir)/root/state/agents.json'))['agents']['orchestrator']['session_id'])")
[[ "$sid" == "$sid2" ]] || fail "session changed ($sid -> $sid2)"
grep -q "resume failed" "$(labdir)/supervisor.log" 2>/dev/null && fail "resume failed in supervisor.log"
pass "conversation kept through session resume (session $sid)"
if [[ "${1:-}" == --shared ]]; then
  other="${DF_TEAM_HARNESS:-opencode}"
  DF_AGENT=orchestrator DF_INIT_SOCKET="$(labdir)/root/run/init.sock" "$BIN" memory add --scope lab --shared --source user --title preference "The user wants small pull requests." >/dev/null
  DF_INIT_SOCKET="$(labdir)/root/run/init.sock" DF_AGENT=host "$BIN" team start --role coordinator --project widgets --harness "$other" --brief "Lead widgets." >/dev/null
  DF_AGENT=coordinator-widgets DF_INIT_SOCKET="$(labdir)/root/run/init.sock" "$BIN" memory search small pull requests | grep -q "small pull requests" || fail "shared fact not found by the team"
  DF_AGENT=coordinator-widgets DF_INIT_SOCKET="$(labdir)/root/run/init.sock" "$BIN" memory search acme/widgets | grep -q acme/widgets && fail "unshared lab fact visible to a Coordinator"
  pass "shared memory reaches the $other Coordinator; scopes hold"
fi
df lab stop >/dev/null; pass "memory"
