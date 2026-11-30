#!/usr/bin/env bash
# Screenshots of the chat in light and dark themes, on a fixture lab (Markdown, code blocks,
# tables, a long folded message). Needs a running desktop session and grim (Wayland) or
# import (X11). Screenshots go to target/ui-check/.
source "$(dirname "$0")/lib.sh"
[[ "${1:-chat}" == chat ]] || { echo "usage: ui-check.sh chat" >&2; exit 2; }
desk="$(dirname "$BIN")/dark-factory-desktop"; [[ -x "$desk" ]] || fail "dark-factory-desktop not built"
out="$REPO/target/ui-check"; mkdir -p "$out" "$(labdir)/mail"
python3 - "$(labdir)/mail" <<'PY'
import json, sys, uuid, datetime
d = sys.argv[1]; now = datetime.datetime.now(datetime.timezone.utc)
def m(frm, to, body, mins, kind="chat"):
    return {"id": str(uuid.uuid4()), "ts": (now - datetime.timedelta(minutes=mins)).isoformat(), "from": frm, "to": to, "body": body, "kind": kind}
rich = "# Plan\n\nWe ship **two** things:\n\n- the `parser`\n- the lexer\n\n| step | owner |\n|---|---|\n| build | coder |\n\n```rust\nfn main() { println!(\"hi\"); }\n```\n\nSee [the docs](https://example.com) and acme/widgets#42."
long = "".join(f"Line {i} of a long report.\n" for i in range(200))
with open(f"{d}/orchestrator.jsonl", "w") as f: f.write(json.dumps(m("user", "orchestrator", "What is the plan?", 30)) + "\n")
with open(f"{d}/user.jsonl", "w") as f:
    for x in [m("orchestrator", "user", rich, 29), m("orchestrator", "user", long, 10), m("orchestrator", "user", "The turn failed: orchestrator turn failed (exit 1)", 5, "turn_error")]:
        f.write(json.dumps(x) + "\n")
PY
shot() { if command -v grim >/dev/null; then grim "$1"; elif command -v import >/dev/null; then import -window root "$1"; else fail "no screenshot tool (grim or import)"; fi; }
for theme in light dark; do
  printf 'theme = "%s"\n' "$theme" > "$STATE/desktop.toml"
  DF_STATE_DIR="$STATE" DF_LAB="$LAB" "$desk" & pid=$!
  sleep 4; shot "$out/chat-$theme.png"; kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true
  [[ -s "$out/chat-$theme.png" ]] || fail "no $theme screenshot"
  pass "chat screenshot ($theme): $out/chat-$theme.png"
done
