# Harness spike (2026-11-30)

Versions probed: Claude Code 2.1.332, OpenCode 2.3.0, Antigravity `agy` 1.5.18, Codex CLI 0.129.0.
Recorded output lives, sanitized, in `crates/df-harness/tests/fixtures/<harness>/`.

## Native installs

| Harness | Native binary | Notes |
|---|---|---|
| Claude Code | `~/.local/bin/claude` → `~/.local/share/claude/versions/<v>` (ELF) | |
| OpenCode | `~/.opencode/bin/opencode` (ELF) | |
| agy | `~/.local/bin/agy` (ELF) | |
| Codex | `<npm root>/@openai/codex/node_modules/@openai/codex-linux-x64/vendor/<triple>/codex/codex` (static musl ELF) | `/usr/bin/codex` is a `#!/usr/bin/env node` wrapper and is refused; the resolver follows it to the vendored native binary. |

## Live mode

Recorded live on 2026-11-30 from the subscription logins; sanitized fixtures in
`crates/df-harness/tests/fixtures/`.

| Harness | Command | Protocol |
|---|---|---|
| Claude Code | `claude -p --input-format stream-json --output-format stream-json --verbose --session-id <uuid>` / `--resume <uuid>` | in: `{"type":"user","message":{"role":"user","content":"..."}}`; out: `system/init`, `assistant`, `rate_limit_event`, `result` (one per turn) |
| agy | `agy --input-format stream-json --output-format stream-json --print=` (`--conversation <id>` to resume) | in: `{"event":"user","message":{"content":"..."}}`; out: `init` (with `conversation_id` and the full tool list), `step_update`, `result` per turn. `-p` must come last as `--print=` or it swallows the next flag. |
| OpenCode | `opencode acp` | ACP (JSON-RPC 2.0): `initialize`, `session/new` or `session/load`, `session/set_config_option` (`model`, `effort`), `session/prompt`; `session/update` notifications (`available_commands_update`, `config_option_update`, `tool_call*`, `agent_message_chunk`, `usage_update`); `session/request_permission` answered by the adapter with the allow_always option. `session/set_config_option` confirmed live: it sets `model` and `effort`, and the session's replies carry the chosen model. |
| Codex | `codex app-server` | JSON-RPC: `initialize`, `thread/start` or `thread/resume`, `turn/start`; notifications `item/agentMessage/delta`, `thread/tokenUsage/updated`, `turn/completed` (with `error.codexErrorInfo = "usageLimitExceeded"` on plan limits), `account/rateLimits/updated`. |

## One-shot mode

- Claude Code: `claude -p --output-format json ... -- <prompt>`. `--tools` is variadic and swallows a
  following positional prompt, so the prompt always goes after `--`.
- OpenCode: `opencode run --format json --auto -m <provider/model>` → `step_start`, `text`, `step_finish` (tokens).
- agy: `agy --output-format json --print=<prompt>`.
- Codex: `codex exec --json --skip-git-repo-check --dangerously-bypass-approvals-and-sandbox` →
  `thread.started`, `turn.started`, `item.completed`, `turn.completed` (usage) or `turn.failed`.

## Model lists

- Claude Code: no list command; aliases `opus`, `sonnet`, `haiku`, `fable`, efforts `low..max`.
- OpenCode: `opencode models` printed 31 `opencode-go/...` and 11 `opencode/...` models. Only
  `opencode-go/` models are offered (the Go plan); the `opencode/` free models are not confirmed as part
  of the plan and are not offered. Efforts (from ACP `effort` option): `minimal, low, medium, high, xhigh, max`.
- OpenCode 2.3.0 keeps the Go-plan login in `~/.local/share/opencode/opencode.db` (tables
  `account`, `credential`), not in `auth.json`: a stale `auth.json` API key (expired) made every
  lab run fail with "This API key has expired". The host now stages a credentials-only snapshot
  of the db (consistent backup, all non-login tables dropped, vacuumed) and each agent home gets
  its own copy to write sessions to. The user's transcripts never enter the lab. A user with
  only a legacy `auth.json` still logs in.
- agy: `agy models` prints `<id>\t<name>`; the effort is part of the id (`gemini-4-hydrogen-high`).
  Login: Google account (Antigravity subscription), file `~/.gemini/antigravity-cli/antigravity-oauth-token`.
- Codex: `$CODEX_HOME/models_cache.json` (`models[].slug`, `visibility == "list"`,
  `supported_reasoning_levels`). Login: ChatGPT (`codex login status` → "Logged in using ChatGPT").

## Usage limits

- Claude Code: `rate_limit_event` on every turn with `status` (`allowed`/`rejected`), `resetsAt`
  (unix seconds) and `utilization` per window; a limited turn's `result` has `is_error: true` and a
  "limit reached ... resets <time>" message.
- Codex: `codexErrorInfo: "usageLimitExceeded"`; reset from `account/rateLimits/updated`.
- OpenCode and agy: provider errors mentioning a usage/rate limit; reset time parsed when present.

## Profile isolation

All harnesses run with `HOME` set to the agent home, so no user file is visible. Only login files
are bind-mounted read-only. Specifics:

- Claude Code: `CLAUDE_CONFIG_DIR=<home>/.claude`, `--strict-mcp-config --mcp-config <file>`,
  `--setting-sources ""` plus `--settings <rendered>`, `--disable-slash-commands` (account skills),
  `--tools <list>` (removes Agent/Task, worktree, cron, todo tools), `autoMemoryEnabled: false`.
- OpenCode: `OPENCODE_CONFIG=<rendered>`, `tools` map removes `task`, `todowrite`, `todoread`.
- Codex: `CODEX_HOME=<home>/.codex`, features `multi_agent`, `memories`, `apps`, `plugins`, `hooks`,
  `browser_use`, `computer_use`, `image_generation` disabled.
- agy: `--settings` accepts only `agentMode, customModelsConfig, enableTerminalSandbox, model,
  modelProvider, permissions, sandboxProxy, showFeedbackSurvey, toolPermission`.

## What cannot be turned off

- agy 1.5.18 cannot remove built-in tools by config: `invoke_subagent`, `define_subagent`,
  `manage_subagents`, `schedule`, `manage_task`, `delete_knowledge`, `send_message` stay listed even
  with a `permissions` deny. The lab standards forbid them, and `native_features_off` checks
  afterwards that no agy subagent, schedule or knowledge state exists in the agent home. Since the
  spike, `df-init` also scans every agy turn: those tools, when used, create state under
  `~/.gemini/antigravity-cli/brain/<conversation-id>/` (knowledge `*.md` entries,
  `.system_generated/tasks/*` scheduled tasks) — a clean run never creates that directory at all.
  Findings go to `supervisor.log` and the agent's status warnings. Re-check each new agy version
  for a way to remove the tools; until one exists, this check is the safety net.
- Account-level features that follow the login (Claude account skills `anthropic-skills:*`) are
  hidden by `--disable-slash-commands`; Codex `apps` (connectors) are disabled by feature flag.
- Codex: `codex login status` reports "Logged in" even when the stored token can no longer be
  refreshed (seen on the spike machine). Only a real turn detects it; `doctor --probe` runs one.
  A `turn.failed` saying "could not be refreshed" is reported as a login problem with the reason
  (`df-harness::codex::login_problem`), never as a generic failure.

## Live-run confirmations (2026-11-30)

Every live mode passed on the subscription logins: `scripts/live-harness.sh` basic,
`--full-allow`, `--profile-isolation`, `--native-features-off` and `--lead` on **OpenCode** and
on **agy**; `scripts/live-memory.sh` and `--shared` (with `DF_TEAM_HARNESS=opencode`).
Specifically confirmed:

- OpenCode `session/set_config_option` sets `model` and `effort` (the session's replies carry
  the chosen model); `session/load` resumes across Stop and Start with the same session id and
  no `resume failed`; with the lab's rendered config no permission request ever appears, and the
  one recorded (bash set to ask) is answered with allow_always.
- agy follows the lab instructions in the first message of a session and resumes with
  `--conversation <id>`; its unremovable tools are denied at execution time (a clean lab run
  creates no `brain/` state; the host probe shows what using them would create, and `df-init`
  now reports it).
- The lab container's `/etc/hosts` holds every allowed host resolved on the host, and `npm pack`
  through the egress proxy works on both harnesses.

## Keyword-search spike on real lab content (2026-11-30)

The memory's primary retrieval jobs were run against the entries the live runs actually wrote
(user facts, preferences, task results — twelve entries across the labs). SQLite FTS5 with BM25
and the any-word fallback:

| Query kind | Example | Result |
|---|---|---|
| exact name/id | `acme/widgets` | top hit |
| keyword present | `repository` | top hit |
| exact phrase | `small pull requests` | top hit |
| partial keyword | `pull request` | hit via any-word fallback |
| mixed paraphrase | `how does the user want code delivered` | hit via any-word fallback |
| vocabulary-disjoint paraphrase | `compact PRs`, `preferred size of changes` | miss |

Keyword search covers everything the prd asks of it (exact names, ids, paths, error messages)
on real content. The misses are paraphrases that share no word with the stored entry — a real
but, at today's content volume, small gap, and the important user facts also reach Coordinators
through start-up briefs and handovers. **`sqlite-vec` stays off**; re-run this spike once the lab
holds weeks of accumulated content, and turn it on (same file, merged rankings, embeddings on
the CPU inside the container) only if the paraphrase misses grow with it.
