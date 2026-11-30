#!/usr/bin/env bash
# Autonomy scenarios on the real service and container (fake harness: deterministic, no usage).
#   autonomy.sh unattended-day      usage limit, kills mid-turn, service restart: still delivered
#   autonomy.sh orchestrator-down   the Orchestrator killed and left down; the watchdog brings it back
#   autonomy.sh usage-limit         paused_until with the reset time, no retry before it, resumed after
#   autonomy.sh reboot [--verify]   enable the systemd service; after a reboot, --verify checks it
source "$(dirname "$0")/lib.sh"
case "${1:?scenario}" in
unattended-day)
  out=$("$BIN" --state-dir "$STATE/e2e" e2e --dry-run --chaos) || fail "$out"
  grep -q "outcome: delivered" <<<"$out" || fail "$out"; pass "unattended day delivered"
  ;;
orchestrator-down)
  cargo test --manifest-path "$REPO/Cargo.toml" -p df-cli --test autonomy watchdog_recovers -- --nocapture | tail -3
  ;;
usage-limit)
  cargo test --manifest-path "$REPO/Cargo.toml" -p df-cli --test autonomy usage_limit_pause -- --nocapture | tail -3
  ;;
reboot)
  if [[ "${2:-}" == --verify ]]; then
    [[ "$(systemctl --user is-active dark-factory.service)" == active ]] || fail "dark-factory.service is not active after the reboot"
    # The timer unit can take a moment to appear in list-timers right after login: retry briefly
    # instead of failing a healthy boot.
    ok=""
    for _ in $(seq 1 30); do
      if systemctl --user list-timers dark-factory-watchdog.timer | grep -q dark-factory-watchdog; then ok=1; break; fi
      sleep 1
    done
    [[ -n "$ok" ]] || fail "watchdog timer missing"
    st=$(dark-factory lab status --json); python3 -c "import json,sys;d=json.loads(sys.argv[1]);o=[a for a in d['agents'] if a['name']=='orchestrator'][0];sys.exit(0 if o['state']=='idle' else 1)" "$st" || fail "Orchestrator not idle: $st"
    sum=$(cat "${XDG_STATE_HOME:-$HOME/.local/state}/dark-factory/reboot-check.txt")
    [[ -e "$sum" ]] || fail "lab file $sum lost"
    pid=$(systemctl --user show -p MainPID --value dark-factory.service); kill -9 "$pid"
    for _ in $(seq 1 60); do sleep 0.5; [[ "$(systemctl --user is-active dark-factory.service)" == active && "$(systemctl --user show -p MainPID --value dark-factory.service)" != "$pid" ]] && break; done
    [[ "$(systemctl --user show -p MainPID --value dark-factory.service)" != "$pid" ]] || fail "service not restarted within 30 s"
    pass "after reboot: service active, Orchestrator idle, lab files kept, restarted after kill -9"
  else
    systemctl --user enable --now dark-factory.service dark-factory-watchdog.timer
    marker="${XDG_STATE_HOME:-$HOME/.local/state}/dark-factory/labs/main/root/projects/reboot-check/KEEP"
    mkdir -p "$(dirname "$marker")"; date > "$marker"; echo "$marker" > "${XDG_STATE_HOME:-$HOME/.local/state}/dark-factory/reboot-check.txt"
    echo "Service enabled. Reboot, log in, then run: scripts/autonomy.sh reboot --verify"
  fi
  ;;
*) echo "unknown scenario $1" >&2; exit 2 ;;
esac
