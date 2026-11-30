#!/usr/bin/env bash
# A real Orchestrator turn from the desktop's environment: start the lab with the desktop PATH,
# send one message, wait for the reply in the user's mailbox, stop, and check that no agent
# process is left and the lab files are kept.
source "$(dirname "$0")/lib.sh"
set_roles "${1:-claude-code}" orchestrator
df lab start --timeout 90 >/dev/null || fail "lab start: $(df lab status)"
before=$(user_count)
df mail send "Reply with exactly the word: pong" >/dev/null
reply=$(wait_reply pong "$before" 240) || fail "no reply in the user's mailbox ($(df lab status))"
pass "reply received: $(cut -c1-120 <<<"$reply")"
df lab stop | grep -q Stopped || fail "lab stop"
no_lab_processes || fail "agent processes left: $(pgrep -af -- "--lab $LAB")"
ls "$(labdir)/root/home/orchestrator/.claude/projects/"*.jsonl >/dev/null 2>&1 || ls "$(labdir)/root/home/orchestrator" >/dev/null || fail "agent home lost"
[[ -f "$(labdir)/root/state/agents.json" ]] || fail "lab state lost"
pass "lab stopped, no process left, lab files kept ($STATE)"
