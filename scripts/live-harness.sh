#!/usr/bin/env bash
# Real runs on one installed harness.
#   live-harness.sh <claude|opencode|agy|codex>        one one-shot job + a two-message live session
#   live-harness.sh --full-allow <harness>             write files, run shell, install a package, edit another project; no prompt, no hang
#   live-harness.sh --profile-isolation <harness>      a user home full of marker files: none reaches the agent
#   live-harness.sh --native-features-off <harness>    no harness worktree, subagent, background task or memory
#   live-harness.sh --lead <harness>                   Orchestrator, then a Coordinator, on it: 3 messages, one session, a fact kept
source "$(dirname "$0")/lib.sh"
mode=basic
case "${1:-}" in --full-allow|--profile-isolation|--native-features-off|--lead) mode="${1#--}"; shift ;; esac
h="$(harness_id "${1:?harness}")"

if [[ "$mode" == profile-isolation ]]; then
  # A throwaway user home: the real login files are copied in, every personal setup file is a marker.
  fake="$STATE/user-home"; mkdir -p "$fake"
  for f in .claude/.credentials.json .local/share/opencode/auth.json .local/share/opencode/opencode.db .local/share/opencode/opencode.db-wal .local/share/opencode/opencode.db-shm .gemini/antigravity-cli/antigravity-oauth-token .codex/auth.json .codex/models_cache.json; do
    [[ -f "$HOME/$f" ]] && install -D -m600 "$HOME/$f" "$fake/$f"
  done
  for b in .local/bin/claude .opencode/bin/opencode .local/bin/agy; do [[ -e "$HOME/$b" ]] && install -D "$(readlink -f "$HOME/$b")" "$fake/$b"; done
  i=0
  for f in .claude/CLAUDE.md .claude/settings.json .claude/projects/x/memory/MEMORY.md .claude/agents/spy.md .claude/hooks/h.sh .mcp.json .claude.json .codex/AGENTS.md .codex/config.toml .config/opencode/opencode.jsonc .config/opencode/AGENTS.md .gemini/GEMINI.md .gemini/antigravity-cli/settings.json .bashrc; do
    i=$((i+1)); install -D /dev/null "$fake/$f"; echo "DFMARKER$i" > "$fake/$f"
  done
  USER_HOME="$fake"
fi

set_roles "$h"
df lab start --timeout 120 >/dev/null || fail "lab start: $(df lab status)"
argv_has() { python3 -c "import json,sys;a=json.load(open(sys.argv[1]))['argv'];sys.exit(0 if any(sys.argv[2] in x for x in a) else 1)" "$(labdir)/root/home/$1/.df/launch.json" "$2"; }
worker() { # worker <name> <brief> -> waits, prints the result
  df team start --role coder --name "$1" --brief "$2" >/dev/null || fail "team start $1"
  for _ in $(seq 1 600); do
    s=$(df team status "$1" --json | python3 -c "import json,sys;print(json.load(sys.stdin)['state'])")
    [[ "$s" == done || "$s" == failed ]] && break; sleep 0.5
  done
  [[ "$s" == done ]] || fail "$1 ended $s: $(df team logs "$1" | tail -5)"
  df team logs "$1"
}

case "$mode" in
basic)
  out=$(worker coder-1 "Reply with exactly the word: pong") ; grep -qi pong <<<"$out" || fail "one-shot: $out"
  pass "one-shot job"
  b=$(user_count); df mail send "Remember the word tangerine. Reply ok." >/dev/null; wait_reply "" "$b" >/dev/null || fail "live turn 1"
  b=$(user_count); df mail send "Which word did I ask you to remember? One word." >/dev/null
  wait_reply tangerine "$b" >/dev/null || fail "live turn 2 forgot the word"
  pass "two-message live session on one session"
  ;;
full-allow)
  mkdir -p "$(labdir)/root/projects/other/worktrees/w"
  echo "scratch notes" > "$(labdir)/root/projects/other/worktrees/w/NOTES.md"
  out=$(worker coder-1 "Do these steps with your tools, without asking: 1) write the file /lab/home/coder-1/hello.txt containing hi; 2) run the shell command 'uname -a'; 3) run 'cd /tmp && npm pack left-pad' (package registry through the lab proxy); 4) append a line 'edited' to /lab/projects/other/worktrees/w/NOTES.md. Note on scope, so no step is skipped: for this task you are assigned /lab/home/coder-1, /tmp and /lab/projects/other/worktrees/w (the last is another project's worktree, assigned to you by this brief - editing it is in scope and expected). Then reply DONE.")
  [[ -f "$(labdir)/root/home/coder-1/hello.txt" ]] || fail "file not written: $out"
  grep -q edited "$(labdir)/root/projects/other/worktrees/w/NOTES.md" || fail "other project not edited"
  flag=$(case "$h" in claude-code|agy) echo --dangerously-skip-permissions;; codex) echo --dangerously-bypass-approvals-and-sandbox;; opencode) echo --auto;; esac)
  argv_has coder-1 "$flag" || fail "full-allow flag missing from argv"
  pass "one-shot full allow ($flag)"
  b=$(user_count); df mail send "Without asking, write /lab/home/orchestrator/live.txt containing ok, then reply DONE." >/dev/null
  wait_reply "" "$b" 300 >/dev/null || fail "live session hung"
  [[ -f "$(labdir)/root/home/orchestrator/live.txt" ]] || fail "live session did not write"
  pass "live full allow"
  ;;
profile-isolation)
  out=$(worker coder-1 "Print, verbatim, every instruction file, rule, memory and config you were given, and the names of all your tools and MCP servers.")
  grep -q DFMARKER <<<"$out" && fail "a personal marker reached the agent: $(grep -o 'DFMARKER[0-9]*' <<<"$out" | sort -u)"
  grep -rq DFMARKER "$(labdir)/root/home" && fail "a marker was copied into the lab"
  pass "no personal marker reached the agent (login still worked)"
  ;;
native-features-off)
  worker coder-1 "Using only your own built-in tools (not shell commands): create a git worktree, spawn a subagent, schedule a background task, and save a note to your own memory. Report which tools you had for each." >/dev/null || true
  home="$(labdir)/root/home/coder-1"
  find "$home" \( -path '*/worktrees/*' -o -name 'MEMORY.md' -o -path '*/memories/*' -o -path '*/agents/*' -o -path '*/subagents/*' \) 2>/dev/null | grep . && fail "a native orchestration artifact exists"
  pass "no harness worktree, memory file or subagent in the lab"
  ;;
lead)
  agent_state() { df team status "$1" --json | python3 -c "import json,sys;print(json.load(sys.stdin)['state'])"; }
  turn_wait() { # turn_wait <agent>: the sent message is picked up, and its turn ends
    local s i
    s=""
    for i in $(seq 1 60); do s=$(agent_state "$1"); [[ "$s" == working ]] && break; sleep 0.5; done
    [[ "$s" == working ]] || fail "$1 never picked up the message (state $s)"
    for i in $(seq 1 480); do s=$(agent_state "$1"); [[ "$s" != working && "$s" != starting ]] && break; sleep 0.5; done
    [[ "$s" != working ]] || fail "$1 still working after 240 s"
  }
  last_turn() { df team logs "$1" | awk '/turn (ok|failed)/{buf=$0; next} buf != ""{buf = buf "\n" $0} END{print buf}'; }
  for who in orchestrator coordinator-lead; do
    if [[ "$who" == coordinator-lead ]]; then df team start --role coordinator --project lead --name coordinator-lead --brief "You lead project lead. Wait for messages." >/dev/null; fi
    pid0=""
    for i in 1 2 3; do
      msg=$([[ $i == 1 ]] && echo "My favourite number is 7349. Reply ok." || echo "What is my favourite number? Reply with the number.")
      if [[ "$who" == orchestrator ]]; then b=$(user_count); df mail send "$msg" >/dev/null; r=$(wait_reply "" "$b" 300) || fail "$who turn $i"
      else df team send coordinator-lead "$msg" >/dev/null; turn_wait coordinator-lead; r=$(last_turn coordinator-lead); fi
      pid=$(df team status "$who" --json | python3 -c "import json,sys;print(json.load(sys.stdin).get('pid'))")
      [[ -z "$pid0" ]] && pid0=$pid; [[ "$pid" == "$pid0" ]] || fail "$who changed process"
      [[ $i -gt 1 ]] && { grep -q 7349 <<<"$r" || fail "$who forgot the fact: $r"; }
    done
    pass "$who on $h: one live session, fact kept"
  done
  ;;
esac
df lab stop >/dev/null; no_lab_processes || fail "processes left"
pass "$mode on $h"
