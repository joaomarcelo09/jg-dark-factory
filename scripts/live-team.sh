#!/usr/bin/env bash
# A Coordinator runs its team inside the container on a real harness: start a coder on a chosen
# harness and model, send it a message, read its result, stop it; team status at each step.
source "$(dirname "$0")/lib.sh"
h="$(harness_id "${1:-claude-code}")"
set_roles "$h"
df lab start --timeout 120 >/dev/null || fail "lab start"
df team start --role coordinator --project toy --brief "You lead project toy. Wait." >/dev/null
inside() { DF_AGENT=coordinator-toy DF_INIT_SOCKET="$(labdir)/root/run/init.sock" "$BIN" "$@"; }
c=$(inside team start --role coder --harness "$h" --model "$(cheap_model "$h")" --brief "Reply with exactly: first") || fail "team start"
inside team status "$c"; inside team send "$c" "Now reply with exactly: second" || fail "team send"
for _ in $(seq 1 600); do inside team logs "$c" | grep -q second && break; sleep 0.5; done
inside team logs "$c" | grep -q second || fail "no follow-up result"
inside team status "$c"; inside team stop "$c" >/dev/null; inside team status "$c" | grep -Eq 'stopped|done' || fail "stop"
grep -vE '"action":"(slot|lab_start)"' "$(labdir)/audit.jsonl" | grep -q '"actor":"coordinator-toy"' && fail "a host action other than the slot check"
df lab stop >/dev/null; pass "team commands on $h"
