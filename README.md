# Dark Factory

A local lab where AI coding agents turn your project specs into reviewed, tested and merged code
without supervision. The full specification is [`prd.md`](prd.md); harness findings are in
[`docs/spike.md`](docs/spike.md).

- An **Orchestrator** talks to you and runs the lab. It is one live session, with the whole lab
  memory.
- One **Coordinator** per project runs that project's team inside the lab container.
- **Workers** (coder, tester, reviewer, git-coder, wake-up) each do one bounded job. They start
  fresh from a brief.
- Every role runs on **Claude Code, OpenCode, Antigravity (`agy`) or Codex**, billed only to your
  own subscription logins. No API keys are used.

## Architecture

```
host                                           lab container (unprivileged: user/mount/pid/net/ipc/uts ns + cgroup)
────────────────────────────────────────────   ─────────────────────────────────────────────────────────────
dark-factory lab run  (dark-factory.service)   df-init (pid 1)
 ├─ hub socket: mail, slots, usage, pauses,     ├─ live sessions: orchestrator, coordinator-<project>
 │  audit, CI fingerprints, kill switch         ├─ one-shot workers (children of df-init, never of a Coordinator)
 ├─ broker: git push / PRs / merges via a       ├─ /lab/run/init.sock: team, project, memory, mail, broker, exec
 │  host-owned mirror, tokens stay here         ├─ 127.0.0.1:3128 → host egress proxy (CONNECT allowlist only)
 ├─ egress proxy: harness hosts + registries    └─ /lab: projects/, home/<agent>/, cache/, memory/memory.db
 ├─ monitors: watchdog, disk guard, summary
 └─ container: df-sandbox-setup → df-init
desktop (iced): lab, board, chat, memory, Settings
```

| Crate | What it is |
|---|---|
| `df-core` | Spec lint and freeze, roles and `roles.toml`, lab settings, status, audit log, redaction |
| `df-harness` | One adapter per CLI: detection, login, model list, live and one-shot modes, result parsing, usage limits, profile rendering |
| `df-sandbox` | The persistent container: namespaces and mounts, cgroup, recovery, streaming exec, egress proxy, agent homes |
| `df-memory` | The lab memory: one SQLite file, FTS5/BM25, scoped by role |
| `df-hub` | Host services: usage meter, CI fingerprints, mail, broker, pauses and slots, watchdog, daily summary |
| `df-init` | The container's init and supervisor |
| `df-cli` | `dark-factory`, the host service, `df-init`, the setup helper, and the fake harness used by tests |
| `df-desktop` | `dark-factory-desktop` (iced 0.14, native) |

## Run it

```sh
cargo build --workspace --locked
cargo test --workspace --locked      # real containers; needs unprivileged user namespaces
dark-factory doctor
dark-factory e2e --dry-run           # spec → team → coder → CI cycle → review → merge into develop → kill switch
make package && sudo pacman -U packaging/arch/dark-factory-*.pkg.tar.zst
systemctl --user enable --now dark-factory.service dark-factory-watchdog.timer
```

Queue a project:

```sh
dark-factory spec lint my-spec.md
dark-factory project add widgets --repo acme/widgets --spec my-spec.md
dark-factory mail send "Please start on widgets."
```

## Settings

- `~/.local/state/dark-factory/roles.toml`: harness, model and effort per role. It is read at
  every agent start.
- `~/.local/state/dark-factory/lab.toml`: limits, session supervision, CI limits, broker,
  egress registries, watchdog and usage windows. Defaults live in `df-core::settings`.
  The agent slot is a FIFO queue per kind: one worker and one coordinator run at a time,
  extra starts wait in line (shown as `queued #N`), and the orchestrator never waits;
  `limits.max_agents` is deprecated and ignored.
- `~/.local/state/dark-factory/profile/`: an edited copy of the lab profile (`profile/` and
  `skills/` in this repository). It is used instead of the built-in one.

## Tests and scripts

`cargo test --workspace` runs every acceptance test that can run unattended. Each lifecycle test
uses a real container, a real `df-init` and the real service. Models are replaced by
`df-fake-harness`, which speaks Claude Code's exact protocols and keeps real session files. The
`scripts/` drive real harnesses on your subscriptions:

| Script | Checks |
|---|---|
| `scripts/live-turn.sh` | A real Orchestrator turn, launched with the desktop `PATH` |
| `scripts/live-harness.sh [--full-allow|--profile-isolation|--native-features-off|--lead] <harness>` | Each harness for real |
| `scripts/live-team.sh`, `scripts/live-memory.sh [--shared]` | Team commands and memory, on real harnesses |
| `scripts/autonomy.sh unattended-day|orchestrator-down|usage-limit|reboot` | Autonomy scenarios |
| `scripts/ui-check.sh chat` | Chat screenshots in light and dark themes |

## Known limits

These are from the spike; details are in [`docs/spike.md`](docs/spike.md).

- agy 1.5.18 cannot remove its built-in subagent, schedule and knowledge tools by config. They
  are denied, forbidden by the lab standards, and checked for after each run.
- The usage-limit fixtures are reconstructed from documented formats. No limit was hit during
  the spike.
- Codex's `login status` can report "logged in" when its token can no longer be refreshed. Only a
  real turn shows it.
- The container has no DNS. Every connection goes through the host proxy, which resolves names.
