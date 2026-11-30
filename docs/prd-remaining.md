# Dark Factory: remaining work after the first build

The first build (PR #1, merged into `develop`) implements every part of `prd.md`. This spec covers
what was not finished or not yet verified on real systems.

## Goal

Close the gaps that the first build left open: build the package, verify OpenCode and agy on real
runs, check the desktop chat visually, prove the lab survives a real reboot, replace reconstructed
usage-limit fixtures with recorded ones where possible, and keep Codex correct in code without
live runs.

## Scope

1. **Packaging**: `make package` builds `dark-factory-*.pkg.tar.zst` from the committed PKGBUILD.
   It installs the binaries, `/usr/lib/dark-factory/{df-init,df-sandbox-setup,df-fake-harness}`,
   the systemd user units and the desktop entry. Disk space needed for the release build is
   checked first, with a clear error.
2. **Live runs on OpenCode and agy**: run `scripts/live-harness.sh` (basic, `--full-allow`,
   `--profile-isolation`, `--native-features-off`, `--lead`) on both, and fix whatever fails:
   - OpenCode ACP: confirm that `session/set_config_option` sets `model` and `effort`, that
     `session/load` resumes, and that no permission request ever blocks.
   - agy: confirm that the lab instructions in the first message are followed, and that
     `--conversation <id>` resumes.
   - Record sanitized fixtures from these runs and update `docs/spike.md`.
3. **Codex, logic only**: no live runs for now. Keep the adapter (`exec`, `app-server`,
   `models_cache.json`, `usageLimitExceeded`) covered by fixture tests. Add a fixture test showing
   that a `turn.failed` saying "could not be refreshed" is reported as a login problem with the
   reason, not as a generic failure.
4. **Usage-limit fixtures**: when a real limit is hit on Claude Code, OpenCode or agy, save a
   sanitized recording through the scripts and replace the reconstructed `limit*` fixture.
5. **Desktop visual check**: `scripts/ui-check.sh chat` on a desktop session, with screenshots in
   light and dark themes, and the layout fixed until both look right (Markdown, code-block Copy,
   Show more, date separators, New messages pill).
6. **Reboot proof**: `scripts/autonomy.sh reboot`, a real reboot, then
   `scripts/autonomy.sh reboot --verify`: the service is active, the Orchestrator is idle, lab
   files are kept, and the service restarts after `kill -9`.
7. **agy native tools**: agy 1.5.18 cannot remove its subagent, schedule and knowledge tools. Add
   a post-turn check in `df-init` that reports (in `supervisor.log` and status) any agy subagent,
   schedule or knowledge state created in an agent home, and re-check each new agy version for a
   way to remove those tools.
8. **Container DNS**: give the container a resolver (`/etc/hosts` entries for the allowed hosts,
   resolved on the host when the proxy starts), so tools that resolve names before using the proxy
   do not fail.
9. **Semantic memory (optional)**: run the keyword-search spike on real lab content, and turn on
   `sqlite-vec` in the same file only if keyword search misses too much.

## Out of scope

- Live Codex runs (they need a fresh `codex login`; logic only for now).
- New harnesses, API keys or API-credit models.
- Changes to the architecture of the first build.

## Acceptance criteria

- The package builds: `make package` exits 0 and produces `packaging/arch/dark-factory-*.pkg.tar.zst`.
- OpenCode passes every live mode: `scripts/live-harness.sh opencode`, `scripts/live-harness.sh --full-allow opencode`, `scripts/live-harness.sh --profile-isolation opencode`, `scripts/live-harness.sh --native-features-off opencode` and `scripts/live-harness.sh --lead opencode` all exit 0.
- agy passes every live mode: `scripts/live-harness.sh agy`, `scripts/live-harness.sh --full-allow agy`, `scripts/live-harness.sh --profile-isolation agy` and `scripts/live-harness.sh --lead agy` exit 0, and `scripts/live-harness.sh --native-features-off agy` reports any leftover agy state.
- Codex stays correct without live runs: `cargo test -p df-harness conformance` passes, including a fixture test that reports a token that cannot be refreshed as a login problem.
- A shared fact reaches a Coordinator on another harness: `scripts/live-memory.sh --shared` exits 0 with `DF_TEAM_HARNESS=opencode`.
- The chat looks right in both themes: `scripts/ui-check.sh chat` writes `target/ui-check/chat-light.png` and `target/ui-check/chat-dark.png`, reviewed by the user.
- The lab survives a real reboot: `scripts/autonomy.sh reboot --verify` exits 0 after a reboot.
- The container resolves the allowed hosts: `cargo test -p df-sandbox --test egress` covers the generated hosts file.
- Nothing regresses: `cargo test --workspace --locked` and `cargo clippy --workspace --all-targets --locked -- -D warnings` exit 0.

## Constraints

- Same as `prd.md`: unprivileged Linux, the four harness CLIs on subscription logins only, no
  secrets in the container, English in code and version control.
- Recorded fixtures are sanitized before they are committed: no paths, account details or user
  transcripts.
- One branch and one PR per item, merged into `develop`.
