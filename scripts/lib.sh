#!/usr/bin/env bash
# Shared helpers for the live scripts. They drive the real binaries against a temporary state
# directory, with the desktop launcher's PATH, and never touch the user's own harness files.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${DF_BIN:-}"
if [[ -z "$BIN" ]]; then
  for c in "$REPO/target/release/dark-factory" "$REPO/target/debug/dark-factory" "$(command -v dark-factory || true)"; do
    [[ -n "$c" && -x "$c" ]] && BIN="$c" && break
  done
fi
[[ -x "${BIN:-}" ]] || { echo "dark-factory binary not found; run cargo build first" >&2; exit 2; }

DESKTOP_PATH="/usr/local/sbin:/usr/local/bin:/usr/bin"
STATE="${DF_SCRIPT_STATE:-$(mktemp -d -t df-live-XXXXXX)}"
LAB="${DF_SCRIPT_LAB:-live}"
USER_HOME="${DF_USER_HOME:-$HOME}"

df() {
  env -i HOME="$USER_HOME" PATH="$DESKTOP_PATH" XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-}" \
    DF_NO_SYSTEMD=1 DF_NO_DESKTOP_NOTIFY=1 ${DF_EXTRA_ENV:-} \
    "$BIN" --state-dir "$STATE" --lab "$LAB" "$@"
}

labdir() { echo "$STATE/labs/$LAB"; }

pass() { echo "PASS: $*"; }
fail() { echo "FAIL: $*" >&2; df lab stop >/dev/null 2>&1 || true; exit 1; }

# The cheapest model each harness offers on the user's plan.
cheap_model() { # DF_LIVE_MODEL overrides the cheap default, e.g. a model newer than the harness's built-in catalog
  [[ -n "${DF_LIVE_MODEL:-}" ]] && { echo "$DF_LIVE_MODEL"; return; }
  case "$1" in
    claude-code|claude) echo haiku ;;
    opencode) echo opencode-go/deepseek-v4.1-flash ;;
    agy) echo gemini-3.8-flash-low ;;
    codex) echo gpt-5.4-mini ;;
    *) echo "unknown harness $1" >&2; exit 2 ;;
  esac
}

harness_id() { [[ "$1" == claude ]] && echo claude-code || echo "$1"; }

set_roles() { # set_roles <harness> [roles...]
  local h; h="$(harness_id "$1")"; shift
  local m; m="$(cheap_model "$h")"
  : > "$STATE/roles.toml"
  for r in "${@:-orchestrator coordinator coder tester reviewer git-coder wake-up}"; do
    for role in $r; do printf '[%s]\nharness = "%s"\nmodel = "%s"\n\n' "$role" "$h" "$m" >> "$STATE/roles.toml"; done
  done
}

# Waits for a message to the user containing $1 (default: any new one). Prints it.
wait_reply() {
  local want="${1:-}" before="${2:-0}" secs="${3:-240}"
  for _ in $(seq 1 $((secs * 2))); do
    local n; n=$(grep -c . "$(labdir)/mail/user.jsonl" 2>/dev/null || echo 0)
    if (( n > before )); then
      local last; last=$(tail -n +"$((before + 1))" "$(labdir)/mail/user.jsonl")
      if [[ -z "$want" ]] || grep -qi -- "$want" <<<"$last"; then echo "$last"; return 0; fi
    fi
    sleep 0.5
  done
  return 1
}

user_count() { grep -c . "$(labdir)/mail/user.jsonl" 2>/dev/null || echo 0; }

no_lab_processes() {
  # The daemon and the setup helper exit just after the stop returns: give them a moment
  # instead of a single 0.5 s sample that races them.
  for _ in $(seq 1 40); do
    if ! pgrep -f -- "--lab $LAB" >/dev/null && ! pgrep -f "$STATE" >/dev/null; then
      return 0
    fi
    sleep 0.5
  done
  return 1
}
