# Dark Factory: build an autonomous software factory from scratch

Build the Dark Factory from scratch in its own repository: a local lab where AI coding agents turn
the user's project specs into reviewed, tested and merged code without supervision. The pitfalls a
system like this falls into are listed under **Known pitfalls**, and every one of them has an
acceptance criterion.

## Goal

A user writes a project spec, hands it to the factory, and gets back reviewed, tested code
merged into the project's integration branch, without supervising each step. The agents live and
work together inside one persistent lab container, the way a team works on a shared machine: an
**Orchestrator** talks to the user and runs the lab, and one **Coordinator** per team runs that
team's agents directly inside the container. The host only guards the boundary. Every role can run
on any of four coding-agent CLIs (Claude Code, OpenCode, Antigravity `agy` and Codex) on any model
that CLI offers, billed only to the user's own subscription logins. The lab recovers from crashes,
kills and reboots without manual cleanup, and every failure tells the user why it happened.

## Scope

The repository `jg-dark-factory` is a Rust workspace with these parts:

1. **Core model** (`df-core`): labs, projects, teams, specs, roles, role settings, audit log.
   - **Roles**:
     - **Orchestrator**: one per lab, and the only agent that talks to the user. It takes in
       specs, queues projects, forms a team per project, starts that team's Coordinator, follows
       progress, escalates to the user and reports. **It alone has a long-lived session and the
       whole lab memory.**
     - **Coordinator**: one per team (one team per project). It plans the project's tasks, starts
       and directs its own workers, points each one at the right project, repository and worktree,
       runs the CI fix cycles, and reports milestones, failures and questions to the Orchestrator.
       **Its context is scoped to its team**: a live session that lasts as long as its project,
       and the memory of its own project only.
     - **Workers**: coder, tester, reviewer and git-coder, each doing one bounded job for its
       Coordinator; and the wake-up worker, which the host watchdog starts to check on the lab.
       **Workers have no long session and no memory**: each starts fresh, gets everything it needs
       in its brief from its Coordinator, and returns a result.
   - Spec intake: parse a markdown spec, lint it (required sections: Goal, Scope, Out of scope,
     Acceptance criteria, Constraints; every acceptance criterion names a runnable command in
     backticks), then freeze it read-only with a SHA-256 hash.
   - Role settings in `<state-dir>/roles.toml`: harness, model, effort per role. Defaults:
     every role on `claude-code`; `sonnet` for orchestrator, coordinator, coder and tester;
     `opus` for reviewer; `haiku` for git-coder and wake-up. A Coordinator may pick a different
     harness or model for one worker when the task calls for it, within the user's plans.
   - Hash-chained append-only audit log per lab (`audit.jsonl`), with a `verify` command.
2. **Lab container** (`df-sandbox`): one persistent, unprivileged container per lab (user, mount,
   pid, net, ipc and uts namespaces plus a cgroup). It is the team's world:
   - **Persistent**: created once and kept across tasks, projects, Stop, crashes and reboots. Only
     `dark-factory lab destroy`, after the user confirms, deletes it.
   - **Shared, like a developer machine**: every agent can see every project under
     `/lab/projects/<project>/` (repository clones and worktrees). There is no isolation between
     projects inside the lab; the Coordinators direct each agent to the right place (its working
     directory, its brief, its worktree). The isolation boundary is the container itself.
   - **Durable agent homes**: each agent has its own home under `/lab/home/<agent>/`, holding its
     harness session store and the config rendered from the lab profile, with the harness login
     files linked read-only. Homes survive turns, Stop and crashes, so every session can be
     resumed.
   - **The lab profile, not the user's settings**: nothing from the user's own harness setup
     enters the container: no global instruction files (`CLAUDE.md`, `AGENTS.md` and the like), no
     memories, plugins, skills, hooks, MCP servers, custom settings or shell profile. The only
     files taken from the user's home are the login files. Every agent instead gets **one lab
     profile**, defined once in the repository (`profile/lab-profile.toml` plus the role skills and
     lab standards) and the same for all four harnesses:
     - instructions: the role skill and the lab standards, nothing else;
     - MCP servers: none, unless the profile lists one;
     - tools and permissions: full allow (see below);
     - **the harness's own orchestration features: off.** The Dark Factory is the harness, so
       each CLI runs only as a model with tools. Its built-in memory (for example Claude Code's
       memory files), worktree creation, subagents and agent teams, background and scheduled
       tasks, and its own todo or plan files are removed from the agent, not just denied. Team
       management, worktrees, memory and context handover belong to the factory (`team`,
       `project worktree`, `memory`, `df-init`). The harness's own context compaction stays on
       only as a safety net, below the factory's handover limit;
     - auto-update, telemetry and feedback prompts: off;
     - commit and PR attribution: none, matching the lab's git rules;
     - language: English for everything the agents write into code and version control.
     Each harness adapter renders the profile into that harness's native config in the agent's
     home, and points the harness at that home instead of the user's (for Claude Code,
     `CLAUDE_CONFIG_DIR` plus `--strict-mcp-config` with an empty MCP config; the spike confirms
     the equivalent for OpenCode, agy and Codex). Features that come with the user's account
     rather than local files (account-level connectors, profile details such as the user's
     e-mail) are turned off wherever the harness allows, and the spike lists what cannot be.
     The user edits the lab profile in the desktop's Settings, separately from their personal
     harness settings.
   - **Shared caches** under `/lab/cache/` (toolchains, package caches, build output) so teams do
     not rebuild the same things.
   - **An init inside the container** (`df-init`, pid 1 of the container): starts, owns, reaps and
     restarts every agent process; delivers messages into live sessions; and serves the
     in-container team commands (item 4). Agents keep running when the Coordinator that started
     them restarts, and the restarted Coordinator finds them again.
   - **No direct network**: a host egress proxy allows only the hosts of the harnesses the lab's
     roles use (each harness adapter declares them, for example `api.anthropic.com:443` for
     Claude Code) and the package registries the user allows.
   - **No secrets inside**: no git credentials, tokens or keys enter the container. Outward
     actions go through the host broker (item 3).
   - **Hard limits from the host**: CPU, memory and process count through the cgroup, a disk
     quota, and the maximum number of agents running at once.
   - **Full allow inside**: the container is the Orchestrator's playground. Every agent, the
     Orchestrator included, runs with all permissions granted and never stops at a permission
     prompt: no approval questions, no allow or deny lists, no per-tool rules, and the harness's
     own sandbox turned off. The user never manages agent permissions. Safety comes only from the
     container boundary (no secrets, egress allowlist, broker for outward actions, hard limits).
3. **Host services** (`df-hub`): everything that guards the boundary, reached from the container
   through Unix sockets:
   - user mail: messages between the user (desktop) and the Orchestrator;
   - the GitHub broker, the only path to git push, pull requests, merges and CI logs, with a
     per-day push cap; tokens stay on the host;
   - the agent slot limit and the usage meter: `df-init` asks the host before starting an agent,
     and the host refuses while the lab is paused or at its limit;
   - the egress proxy, the watchdog, the audit log and the kill switch.
4. **CLI** (`dark-factory`):
   - On the host: `lab create|start|stop|status|destroy`, `mail`, `models <harness>`, `usage`,
     `watchdog check`, `spec lint`, `audit verify`, `e2e` and `doctor` (see Acceptance criteria).
   - Inside the container, for the Orchestrator and the Coordinators (served by `df-init`, no host
     round trip):
     - `dark-factory team start --role <role> --project <p> [--worktree <w>] [--harness <h>]
       [--model <m>] [--effort <e>] --brief <text|@file>` starts an agent;
     - `team send <agent> <message>`, `team status [<agent>]`, `team logs <agent>`,
       `team stop <agent>`;
     - `project worktree add|remove <project> <name>` and `project clone <project>` manage
       worktrees and clones;
     - `mail` reaches the user (Orchestrator only) and other agents;
     - `broker <action>` forwards an outward action to the host broker.
5. **Live sessions for the Orchestrator and the Coordinators**: each is **one live session on
   whatever harness the role is set to**, not a new process per message. The Orchestrator's
   session is long-lived: it lasts as long as the lab, carried over handovers. A Coordinator's
   session lasts as long as its project and ends when the project is delivered or cancelled.
   - Why any harness can lead: `df-init` delivers every message itself, so a leading agent needs no
     listening loop and no MCP tools to receive messages. A design where an agent polls for
     messages through a tool, and sleeps after some idle time, ties the role to the one harness
     that has that tool setup.
   - Start: the host service starts the container and `df-init`; `df-init` starts the Orchestrator
     in the harness adapter's live mode (item 11), with the role's model, effort, skill and
     standards, resuming its saved session when one exists. For Claude Code that is
     `claude -p --input-format stream-json --output-format stream-json --verbose --session-id <id>`
     (or `--resume <id>`). The Orchestrator starts each team's Coordinator with `team start
     --role coordinator`, and `df-init` runs it the same way.
   - Messages: each new message is sent to the live session through the adapter (for Claude Code
     and agy, a stream-json user message on stdin). `df-init` reads the session's events through
     the adapter, and acknowledges a message once the turn that handled it has ended.
   - Health: `df-init` records each live session's process id, last event time and turn in
     progress. A turn with no event for a set time is "hung", is reported in status, and the
     session is restarted. A session that exits on its own is restarted with its resume id, with
     backoff (5 s doubling to a cap), and the exit reason goes to the lab's `supervisor.log`.
   - Long conversations: after every turn `df-init` reads the context size the adapter reports.
     Past a configurable limit, it asks the agent to write a handover summary, then starts a fresh
     session whose first message is that summary. The harness's own compaction still runs inside
     a session.
   - Stop: `dark-factory lab stop`, or the desktop's Stop, asks every live session to finish its
     current turn (up to a timeout), stops every agent (closed stdin, then SIGTERM, then SIGKILL),
     stops `df-init` and the namespaces, and **keeps every file of the lab**: projects, worktrees,
     agent homes and session stores. The next Start resumes the Orchestrator and every Coordinator
     that was running.
   - Status: `status.json` and `team status` show every agent with its role, team, harness, model,
     pid and state: `starting`, `idle` (alive and waiting), `working` (with the turn's start time),
     `hung`, `restarting`, `backoff`, `done` or `stopped`.
6. **Workers**: coder, tester, reviewer, git-coder and wake-up do one bounded job each, in the
   adapter's one-shot mode, started by their Coordinator through `team start` (the wake-up worker
   by the host watchdog). For Claude Code that is
   `claude -p --output-format json --model <model> --effort <effort> --max-turns <n> --append-system-prompt <skill + standards> <prompt>`.
   Role skills live in `skills/<role>/SKILL.md`; the shared lab standards live in
   `skills/standards/STANDARDS.md`.
7. **Desktop app** (`df-desktop`): lab view (teams and their agents, with each agent's state),
   board, chat with the Orchestrator, role Settings, Start/Stop, and the last error with its full
   reason. In Settings, each role picks a harness (only installed and logged-in harnesses are
   selectable), then a model from that harness's live model list, then an effort level that model
   supports. Built with **iced 0.14** (native, no web view), talking to the host service's API.
   **The chat must feel like a modern chat app**, within iced:
   - **Markdown rendered, never raw**: headings, lists, tables, links, inline code and code blocks
     with syntax highlighting (`iced::widget::markdown` with the `highlighter` feature). Each
     message is parsed once and its parsed items are cached, so scrolling never re-parses.
   - **Copy everything**: a Copy button on every message (copies the original Markdown), and a
     Copy button on every code block (a custom `markdown::Viewer` whose `code_block` adds it).
   - **Select text**: a "Select" action on a message opens it in a read-only `text_editor` that
     applies only non-edit actions (`action.is_edit()` is false), so the user can select any part
     with the mouse or keyboard and press Ctrl+C.
   - **A real composer**: a multi-line `text_editor` that grows up to a limit; Enter sends,
     Shift+Enter adds a new line; the draft survives switching tabs; pasting keeps newlines.
   - **Readable layout**: no repeated subject line (the first line is never shown twice), one
     speaker label per run of messages from the same side, a time on each message and a date
     separator between days, comfortable width and spacing, and a light/dark theme that matches
     the rest of the app.
   - **Long content**: long messages show in full, with a "Show more" fold above a height limit
     instead of cutting the text; older history loads on demand ("Load older messages"); the view
     stays at the bottom when new messages arrive, unless the user has scrolled up, in which case
     a "New messages" pill appears.
   - **Live status in the chat**: while the Orchestrator works, the chat shows that it is working
     (and since when); a failed turn shows its reason inline, with Retry.
   - **Links and paths**: links open in the browser; file paths and commit or PR references are
     clickable and open in the right place.
8. **Packaging**: a committed `packaging/arch/PKGBUILD` that builds from the repository checkout,
   plus a `make package` target.
9. **E2E toy project**: an end-to-end run on a small fixture project (spec intake, team formed,
   coder, CI fix cycle, review, merge into `develop`, kill switch), with a dry-run mode that has no
   network.
10. **Full autonomy**: once a spec is queued, the lab runs unattended until it is delivered or truly
    needs the user. Every part below must actually run in the product, not only exist as tested
    decision logic.
    1. **Always on**: a systemd user service (`dark-factory.service`) starts the lab at login and
       restarts it if it dies, so the lab survives a crash or a reboot without anyone pressing
       Start. The desktop's Start and Stop drive the same service.
    2. **Watchdog that runs**: a systemd user timer runs `dark-factory watchdog check` every
       2 hours, and the host triggers a check at once when the Orchestrator heartbeat is older than
       15 minutes. On "wake", it starts the wake-up worker in the container: at most 3 attempts in
       a row, 10 minutes apart, then it escalates to the user. A usage-limit pause is not a fall.
    3. **Plan usage limits**: detect each harness's usage-limit error in a turn or worker result
       and read the reset time when it is given. Then pause new work (no failure, no retry storm),
       park the interrupted work, and resume it about 2 minutes after the reset. The desktop shows
       "Paused until HH:MM". The exact format of each harness's limit message is confirmed in a
       first spike and covered by a fixture test.
    4. **Usage tracking**: record tokens, turns and duration per role, team, project and day from
       every result into the usage meter, per harness. Above 80% of the estimated window, run fewer
       workers and prefer cheaper models; above 95%, start no new work until the reset.
    5. **Escalation rules**: a written policy of what the Orchestrator and the Coordinators decide
       alone and what the Orchestrator must ask the user. It asks for: an ambiguous or
       contradictory spec, a CI problem that the same-problem limit below gives up on, a budget or
       usage breach, and any action outside the spec. Questions reach the user as a desktop
       notification and a chat message. While it waits, the lab keeps working on everything the
       question does not block.
    6. **CI failures count per problem, not per run**: each red CI run gets a failure fingerprint
       (failing workflow and job, failing step or test names, and a normalized error signature
       with paths, line numbers, hashes and timestamps removed). A fix attempt that leaves **the
       same fingerprint** counts toward the limit (default 3 attempts on the same problem). A run
       that fails with **a different fingerprint** is progress: the earlier problem was fixed, so
       the counter starts over for the new problem. Only when one problem survives the limit does
       the Coordinator escalate to the Orchestrator, which asks the user, with the fingerprint, the
       attempts and the logs. A separate, higher backstop (default 10 fix cycles per PR,
       configurable, `0` = off) stops a run that keeps trading one error for another, so it cannot
       burn the plan forever.
    7. **Progress reports**: a daily summary in the chat (what was delivered, what is in progress,
       what is blocked and why, usage spent per harness), and a report on every milestone, so the
       user can leave the lab alone and check in later.
    8. **Self-protection**: pause the lab below 5 GiB free on the state disk. Remove worktrees and
       build output once their PR is merged. Cap restarts and fix cycles so nothing loops forever.

11. **Harnesses** (`df-harness`): one adapter per CLI, all four supported for every role:
    Claude Code (`claude`), OpenCode (`opencode`), Antigravity (`agy`) and Codex (`codex`).
    Each adapter provides:
    - **Detection and login**: finds the native install (never a wrapper script), and checks that
      the user is logged in with a subscription. A harness that is missing or logged out is shown as
      unavailable, with the reason.
    - **Model list**: the models the user can actually use, read from the CLI and cached with a
      refresh button, never a hard-coded list where the CLI can report one. Known starting
      points: `opencode models`, agy's model list, Claude Code's aliases (`opus`, `sonnet`,
      `haiku`, `fable`) because it has no list command, and Codex's list (found in the spike).
      Each model also lists the effort levels it supports.
    - **Live mode** for the Orchestrator and the Coordinators: one long-running session that takes
      messages and reports events, plus resume of a saved session. Candidates:
      `claude -p --input-format stream-json`, `agy -p --input-format stream-json` (resume with
      `--conversation <id>`), OpenCode's `opencode acp` or `opencode serve` server
      (`run --session <id>` to resume), and Codex's `codex app-server` or `codex mcp-server`
      (`codex exec resume <id>`). A first spike confirms each one and records its protocol in a
      fixture test.
    - **One-shot mode** for workers, with the model, effort, turn limit and system prompt.
    - **Full-allow mode**, always on, in live and one-shot runs alike: Claude Code
      `--dangerously-skip-permissions`; agy `--dangerously-skip-permissions`; Codex
      `--dangerously-bypass-approvals-and-sandbox` (which also turns off Codex's own sandbox);
      OpenCode `--auto`, plus an adapter-written config that denies nothing, because `--auto`
      only approves what is not explicitly denied. The spike confirms that no prompt can appear
      on any harness.
    - **Result parsing**: success or failure, the final text, the session id, tokens and duration
      for the usage meter, and the context size of the last turn.
    - **Usage-limit detection**: recognizes that harness's "plan limit reached" error and its reset
      time (part 10.3), from recorded fixtures.
    - **Profile rendering**: turns the lab profile into the harness's own config files in the
      agent home, and the environment and flags that make the harness read only those files and
      ignore the user's.
    - **Container needs**: the login files to link read-only into each agent home, and the egress
      hosts and ports the proxy must allow.

    **Plans the user has** (no API credits anywhere):
    - Claude Code: Claude Pro.
    - OpenCode: the **OpenCode Go** plan, provider `opencode-go`. On the user's machine
      `opencode models` lists 31 `opencode-go/...` models, including `deepseek-v4.1-flash`,
      `deepseek-v4-pro`, `glm-5.3`, `kimi-k3` and `claude-haiku-5-5`. The adapter offers the
      `opencode-go` models. Models from other OpenCode providers (the 11 under `opencode/`
      included) are offered only if the spike confirms the Go plan covers them.
    - Antigravity and Codex: the spike confirms which subscription login each uses and lists
      the models it covers.

    A model that needs API credits is not offered. Model ids in `roles.toml` are stored the way
    the harness takes them (for OpenCode, `opencode-go/deepseek-v4.1-flash`, not a bare name),
    and each plan's own usage limits feed the usage meter per harness.

12. **Lab memory** (`df-memory`): a local memory with retrieval (RAG) on **one SQLite database**
    inside the container, `/lab/memory/memory.db`. No separate vector database, no server and
    nothing fetched from outside.
    - **What it is for**: what must outlive a session or a handover: the user's facts and
      preferences, decisions and their reasons, spec summaries, handover summaries, task results,
      CI failure fingerprints and how they were fixed, and lessons learned. It complements the
      live sessions: resume carries the conversation, the lab memory carries what is needed later.
      It does not replace session resume.
    - **Who uses it**:
      - the Orchestrator reads and writes the whole lab memory;
      - a Coordinator reads and writes only its own project's scope, plus the lab-level entries the
        Orchestrator shares with teams (for example the user's general preferences);
      - workers have no memory access. Their Coordinator searches the memory and puts what they
        need into their brief, and the worker's result is stored by the Coordinator.
      `df-init` gives each agent an identity, and the memory command enforces these scopes.
    - **Search**: SQLite full-text search (FTS5, BM25 ranking) over every entry, which finds exact
      names, ids, paths and error messages. Semantic search is optional and lives in the **same
      SQLite file** (for example the `sqlite-vec` extension, with a small embedding model running
      on the CPU inside the container, no embedding API). It is turned on only if a spike on real
      lab content shows that keyword search misses too much, and then both rankings are merged.
    - **Scopes and metadata**: every entry has a scope (lab or project), its source (user message,
      handover, spec, task result, CI, decision), the author agent, a timestamp, and links to the
      files or messages it came from.
    - **Interface**: `dark-factory memory add|search|get|supersede|forget` inside the container,
      run through the shell, the same on every harness. No MCP server is needed.
    - **Automatic writes**: the Orchestrator's facts and decisions from the user, every handover
      summary, every frozen spec, task results and CI fixes are written without the agent having
      to remember to.
    - **Retrieval**: the Orchestrator and the Coordinators search on demand. When they start, or a
      session is handed over, they get a short brief of the top entries for their scope, within a
      fixed token budget, never a dump.
    - **Hygiene**: secrets are redacted before anything is stored; newer entries can supersede
      older ones; duplicates are merged; entries have a size limit; and the index can be rebuilt
      from its sources.
    - **The user can see it**: the desktop shows the lab memory, and the user can search it, edit
      an entry or delete it.

## Out of scope

- Harnesses other than Claude Code, OpenCode, Antigravity and Codex, and direct calls to any model
  API. The factory only drives these four CLIs.
- Any use of API keys or API credits (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, ...).
- Isolation between projects inside the lab. The container is the boundary.
- Agent permission management: no approval prompts, allow or deny lists, or per-tool rules,
  in the product or in Settings. Every agent runs with full allow inside the container.
- Non-Linux hosts, root-only sandboxes, Docker or VM-based isolation.
- Merging into `main` of any project repository. The factory only merges into the integration branch.
- Multi-user or networked deployment. The factory is local to one user's machine.

## Acceptance criteria

- The workspace builds, passes every test and has no clippy warnings: `cargo test --workspace --locked` and `cargo clippy --workspace --all-targets --locked -- -D warnings` both exit 0.
- Formatting is checked with a committed `rustfmt.toml`, and `cargo fmt --all --check` exits 0 on a clean checkout without changing any file.
- Spec intake rejects a spec that has a missing required section or an acceptance criterion without a command, and accepts this PRD: `dark-factory spec lint prd.md` exits 0, and `cargo test -p df-core spec::` covers the rejected cases.
- The lab container persists: after a project is delivered, then Stop, Start and a reboot, its projects, worktrees, agent homes and session stores are all still there, and only `dark-factory lab destroy` (after confirmation) removes them: `cargo test -p df-sandbox --test persistence` and `scripts/autonomy.sh reboot`.
- A killed lab leaves no blocker: after `kill -9` of the host service, `df-init` and every agent, the next `dark-factory lab start` starts normally. `cargo test -p df-sandbox --test recovery` covers leftover runtime state (init state, cgroup, sockets) whose owner is dead, which is reclaimed. A live init, a socket with a listener, a non-socket file and an unreadable state file are all refused, and no lab file is ever deleted by start.
- Stop stops every agent and keeps the lab: `dark-factory lab stop` ends with status `stopped` and no error; afterwards no agent or `df-init` process is left (`pgrep -f df-init` finds nothing), and the next `lab start` resumes the Orchestrator and every Coordinator that was running, on their saved sessions: `cargo test -p df-cli stop_keeps_the_lab`.
- Coordinators run their team inside the container: a Coordinator starts a coder on a chosen harness and model with `dark-factory team start`, sends it a message, reads its result and stops it, with no host action other than the slot check; `team status` shows it at each step: `cargo test -p df-cli team_commands` and `scripts/live-team.sh`.
- The host still holds the limits: `team start` is refused while the lab is paused for a usage limit, beyond the agent slot limit, or after the kill switch, with the reason: `cargo test -p df-cli team_start_limits`.
- Agents outlive their Coordinator: killing a Coordinator leaves its workers running, and the restarted Coordinator (same session) sees them in `team status` and receives their results: `cargo test -p df-cli workers_survive_coordinator_restart`.
- Every agent can see every project, and starts where its Coordinator points it: a worker started with `--project p --worktree w` runs with its working directory in that worktree and can read other projects under `/lab/projects`: `cargo test -p df-sandbox --test shared_lab`.
- Each agent has its own durable home: `/lab/home/<agent>` holds its session store and links its harness login read-only, and it survives Stop and a crash: `cargo test -p df-sandbox --test agent_home`.
- Every agent runs with full allow and never waits on a permission prompt: on each harness, a live session and a one-shot job that write files, run shell commands, install a package from an allowed registry and edit another project's worktree all finish with no prompt and no hang, and the recorded argv carries the harness's full-allow flag: `cargo test -p df-harness full_allow` and `scripts/live-harness.sh --full-allow <harness>`.
- Agents never see the user's personal harness setup: with a test user home whose global instruction files, memories, settings, plugins, hooks and MCP config each carry a unique marker, an agent on each harness that dumps its instructions, config and tool list shows none of the markers, only the lab profile; the login still works: `cargo test -p df-harness profile_isolation` and `scripts/live-harness.sh --profile-isolation <harness>`.
- One lab profile drives every harness: the profile renders into each harness's native config, a change to the profile (for example adding an MCP server) reaches all four harnesses at the next agent start, and the rendered files are checked against golden fixtures: `cargo test -p df-harness profile_render`.
- Memory follows the roles: a fact the user tells the Orchestrator is in the lab memory and survives a handover, a Stop and a reboot; when the Orchestrator shares it with a team, that team's Coordinator, on another harness, finds it with `dark-factory memory search`; a Coordinator cannot read another project's scope; and a worker's `memory search` is refused: `cargo test -p df-memory role_scopes` and `scripts/live-memory.sh --shared`.
- Memory is one local SQLite file: exact names such as `acme/widgets-blue`, an id and an error message are each in the top 3 full-text results, a search over 10,000 entries returns in under 200 ms, and no network access is needed; when semantic search is turned on, it lives in the same file and a paraphrase of a stored decision is also in the top 3: `cargo test -p df-memory search` and `cargo test -p df-memory offline`.
- Workers start fresh: a worker has no resumed session and no memory, and everything it needs is in its brief: `cargo test -p df-cli workers_start_fresh`.
- The harness's own orchestration features are off: on each harness, an agent asked to create a worktree, spawn a subagent, schedule a background task or save something to its own memory with the harness's built-in tools finds no such tool, and afterwards no harness worktree, memory file or subagent exists in the lab; only `team`, `project worktree` and `memory` do these things: `cargo test -p df-harness native_features_off` and `scripts/live-harness.sh --native-features-off <harness>`.
- Memory never stores secrets and stays tidy: a token-like string is redacted before it is stored, a superseded entry is no longer returned by default, and the index rebuilds from its sources to the same results: `cargo test -p df-memory hygiene`.
- Outward actions only go through the broker: no token, key or git credential exists in the container, `git push` from inside fails, and `dark-factory broker push` from inside reaches the host broker: `cargo test -p df-cli outward_actions_use_the_broker`.
- A failed turn says why: `status.json` holds `<agent> turn failed (exit <code>)` and never agent output. `<state-dir>/labs/<lab>/supervisor.log` (mode 0600, restarted after 1 MiB) holds the sanitized reason: `cargo test -p df-cli turn_failure` and `cargo test -p df-desktop supervisor_log`.
- A Stop or start-up error never overwrites the last turn error. `status.json` keeps `last_turn_error` separate from `last_error`: `cargo test -p df-cli status_keeps_turn_error`.
- Each harness binary is found the same way from a shell and from a desktop launcher: with `PATH=/usr/local/sbin:/usr/local/bin:/usr/bin`, the native install is preferred (for Claude Code, `~/.local/bin/claude`), and a `#!` wrapper script is refused with a clear error: `cargo test -p df-harness resolve_binary`.
- Role settings reach the command line: a `roles.toml` with `model = "sonnet"` and `effort = "medium"` for the orchestrator produces `--model sonnet --effort medium` in the recorded argv, and changing the file applies to the next start without restarting the lab: `cargo test -p df-cli role_settings`.
- The Orchestrator keeps the conversation through the harness's own session resume, not a home-made copy of the history: after the user says "my repository is acme/widgets" in one turn, a later turn answers "what is my repository?" both within one run and after Stop and Start, with the same session id and no `resume failed` in `supervisor.log`. Only a session that is truly gone (for example a corrupt file) starts fresh, and that is logged as a warning: `cargo test -p df-cli orchestrator_memory` and `scripts/live-memory.sh`.
- The Orchestrator is one live process: after 5 user messages, its pid in `status.json` is unchanged and there is one session transcript. Each message is picked up by the live session within 2 seconds of arriving, with no new agent process: `cargo test -p df-cli live_orchestrator` and `scripts/live-memory.sh`.
- The container's streaming exec writes to and reads from a running process, signals it, and reports its exit; stopping the container kills the process: `cargo test -p df-sandbox --test streaming_exec`.
- Live sessions are supervised. A killed Orchestrator or Coordinator is restarted with the resume id of the same session and still knows the conversation. A turn with no output for longer than the hang limit is reported as `hung` and restarted. Stop ends every live session cleanly (closed stdin, then SIGTERM, then SIGKILL) and leaves no agent process: `cargo test -p df-cli live_session_supervision`.
- A long conversation is handed over: past the configured context limit, the agent writes a handover summary and a fresh session starts from it, and the user's earlier facts are still known: `cargo test -p df-cli session_handover`.
- The lab starts by itself: after `systemctl --user enable --now dark-factory.service` and a reboot, `systemctl --user is-active dark-factory.service` prints `active` and the Orchestrator is `idle` with nobody pressing Start; killing the host service gets it restarted within 30 seconds.
- The watchdog runs on its own: `systemctl --user list-timers dark-factory-watchdog.timer` shows the 2-hour timer, and after the Orchestrator is killed and left down, the heartbeat check starts the wake-up worker and the Orchestrator is back without user action: `cargo test -p df-cli watchdog_recovers` and `scripts/autonomy.sh orchestrator-down`.
- A plan usage limit pauses and resumes the lab: when a result carries a harness's usage-limit error, on any of the four harnesses, the lab state becomes `paused_until` with the reset time, no turn is retried before it, and the parked work resumes after it: `cargo test -p df-cli usage_limit_pause` (with a recorded limit message as a fixture) and `scripts/autonomy.sh usage-limit`.
- Usage is tracked from real results: after a turn, `dark-factory usage` shows its tokens and duration under its harness, role, team and project, and the 80% and 95% thresholds change how many workers run: `cargo test -p df-hub usage_throttle`.
- CI failures count per problem: three red runs with three different fingerprints never ask the user; three red runs with the same fingerprint do, with the fingerprint and logs; the per-PR backstop stops the run when configured: `cargo test -p df-hub ci_fingerprint` and `cargo test -p df-hub ci_same_problem_limit`.
- Escalations reach the user and do not stop unrelated work: a question from the Orchestrator shows a desktop notification and a chat message, and other teams keep working: `cargo test -p df-cli escalation`.
- A daily summary is posted to the chat with delivered, in-progress and blocked work and usage spent per harness: `cargo test -p df-cli daily_summary`.
- Self-protection works: below 5 GiB free the lab pauses with a clear reason, and merged worktrees and their build output are removed: `cargo test -p df-cli disk_guard` and `cargo test -p df-cli worktree_cleanup`.
- An unattended day passes: `scripts/autonomy.sh unattended-day` queues a spec, simulates a usage limit, kills a Coordinator and then the Orchestrator mid-turn, and restarts the service, and the run still ends `delivered` with no manual step.
- Every harness passes the same conformance suite (detection, login check, model list, live mode with resume, one-shot mode, result parsing and usage-limit fixtures): `cargo test -p df-harness conformance`, and `scripts/live-harness.sh <claude|opencode|agy|codex>` runs one real one-shot job and a two-message live session on each installed harness.
- Model lists come from the harness: Settings offers, for each harness, the models its CLI reports (Claude Code: its aliases; OpenCode: the `opencode-go/...` models of the Go plan), and `dark-factory models <harness>` prints the same list. A model outside the user's plans is not offered: `cargo test -p df-harness model_list`.
- Any harness can lead: with the Orchestrator, and then a Coordinator, set to each of the four harnesses in turn, it keeps one live session across 3 messages and remembers a fact from the first message: `scripts/live-harness.sh --lead <harness>`.
- A role set to a harness that is not installed or not logged in is refused before launch with `<role> is set to <harness>, which is <not installed|not logged in>; install or log in, or pick another harness in Settings`, and Settings does not offer it: `cargo test -p df-cli unavailable_harness`.
- The chat is usable: a message with headings, a list, a table and a fenced code block renders as Markdown (no raw `**` or backticks); the message's Copy button puts its original Markdown on the clipboard and the code block's Copy button puts only the code; the Select view allows selecting part of a message and Ctrl+C copies it; Shift+Enter makes a new line and Enter sends; a 20,000-character message is shown in full behind "Show more"; a user message never shows its first line twice; and scrolling a 1,000-message chat never re-parses Markdown: `cargo test -p df-desktop chat` (view and model tests, including a clipboard fake) and `scripts/ui-check.sh chat` (screenshots in light and dark themes).
- Every setting the desktop can save is read by some launch or service. A test enumerates the `roles.toml` and appearance fields and fails if one is never read: `cargo test -p df-desktop settings_are_applied`.
- No API keys or direct model API calls: `grep -rnE "ANTHROPIC_API_KEY|OPENAI_API_KEY|GEMINI_API_KEY|/v1/messages|reqwest|ureq" crates/` finds nothing outside the secret-redaction tests, and the egress test `cargo test -p df-sandbox --test egress` allows only the hosts of the harnesses the roles use and the allowed registries.
- `dark-factory doctor` exits 0 on a healthy host and names each failed check: each harness used by a role found (native install, not a wrapper) and logged in, user namespaces enabled, at least 5 GiB free on the state disk, no orphan `df-init` for this lab, and `roles.toml` valid with available harnesses. `cargo test -p df-cli doctor` covers each failing check.
- The end-to-end dry run passes with no network: `dark-factory e2e --dry-run` exits 0 and `dark-factory e2e verify --state-dir <dir>` reports one terminal outcome and a valid hash chain.
- The package builds from the committed PKGBUILD: `make package` exits 0 and produces `dark-factory-*.pkg.tar.zst`.
- A real Orchestrator turn works from the desktop environment: `scripts/live-turn.sh` starts the lab with the desktop `PATH`, sends one message, waits for the reply in the user's mailbox, stops the lab, and checks that no agent process is left and the lab files are kept.

## Constraints

- The desktop app is native iced, with no embedded web view, for performance.
- Rust (edition 2024), Linux only, unprivileged. The container must not need root or setuid helpers.
- Only the four harness CLIs, each billed to the user's own subscription login. No API keys, no
  SDK calls, and no model that needs API credits. The egress allowlist holds only the hosts of the
  harnesses the lab's roles use and the package registries the user allows.
- No secrets in the container. Tokens and git credentials stay on the host, behind the broker.
- The lab memory is local: one SQLite file in the container, searched with full-text search, plus optional embeddings computed in the container. Nothing goes to an outside service.
- Full allow inside the container for every agent, with no permission prompts. Because of that,
  the container boundary must hold on its own: anything an agent should never do (leak a secret,
  reach an unknown host, push without the broker, exhaust the host) is made impossible by the
  boundary, never by asking the agent.
- Each module ships with its tests. A bug fix starts with a failing test that reproduces it.
- Everything in code and version control is in English: identifiers, messages, comments, commits,
  PRs, docs.
- Git: never commit to `main` directly; one branch and one PR per change. Commits carry no AI
  attribution trailers. The factory's own commits are authored as `Dark Factory` with the
  operator as co-author.
- The repository is public: no secrets, tokens, personal data or real user transcripts are ever
  committed, including in test fixtures (recorded harness output is sanitized first).
- Secrets never reach `status.json`, the audit log or any world-readable file. Logs that can hold
  agent output are mode 0600 and are passed through the redaction helper.

## Repositories

- `jg-dark-factory` (public, `git@github.com:joaomarcelo09/jg-dark-factory.git`), with `main` and `develop`. The factory
  merges into `develop`; the operator merges `develop` into `main`.

## How to run it

```sh
cargo build --workspace --locked
cargo test --workspace --locked
dark-factory doctor
dark-factory e2e --dry-run
make package && sudo pacman -U packaging/arch/dark-factory-*.pkg.tar.zst
```

## Known pitfalls

Each pitfall below is a real way a factory like this one breaks. Design so that none of them can
happen; each has an acceptance criterion above.

| # | Pitfall | What causes it | Rule |
|---|---|---|---|
| 1 | After a crash, every start fails with "address already in use" | A killed run leaves its socket and init state behind, and start refuses any existing state | Start reclaims runtime state whose owner is provably dead (init pid gone, socket has no listener). Anything live or unreadable is refused. Start never deletes lab files. |
| 2 | Every agent start fails with `EINVAL` when it mounts a directory into its namespace | Binding a directory through a descriptor opened in another mount namespace, after the agent's process unshared its own; the kernel refuses cross-namespace binds | Bind by path inside the new namespace and pin identity with an `O_PATH` fd plus a dev/inode check. Test every mount the container makes. |
| 3 | Stop reports "already changing state" and leaves the init running, which then causes pitfall 1 | The teardown passes a guarded destroy function as its own callback, so it re-enters its own "destroying" guard | Keep the guarded entry point and the teardown body as separate functions. Test that a stopped or killed lab really leaves no init. |
| 4 | "Turn failed" and nothing else | The service's stderr goes to `/dev/null`, and the agent's output is never reported | Every failure carries its reason: exit code in status, sanitized detail in an owner-only log. Never drop a child's stderr. |
| 5 | Agents fail with exit 127 when started from the desktop, but work from a shell | A desktop launcher's `PATH` differs from the shell's, so the agent CLI resolves to a wrapper script whose target is not in the container | Resolve each harness's native install explicitly, refuse wrapper scripts, and test with the desktop's environment. |
| 6 | Settings say one model, but the agent runs another | The setting is saved but no launch reads it, so the CLI's default model is used | Every saved setting has a reader and a test that proves it changes behaviour. Options the backend cannot run are never shown, or are marked unavailable. |
| 7 | Pressing Stop hides why the last turn failed | Stop's own error overwrites the last error in status | Keep the last turn error separate from lifecycle errors. |
| 8 | Orphan container processes survive after the host service dies | The init is reparented to pid 1 and nothing reaps it | The host service holds the init with a parent-death signal; `doctor` and start detect and report orphans. |
| 9 | Builds fail with a full disk | Worktrees and their build output are never cleaned after their PR merges | Share one build cache, remove merged worktrees, and pause the lab when disk space runs low. |
| 10 | A formatter run rewrites dozens of unrelated files | No committed formatter config, and code not kept formatted | Commit `rustfmt.toml` and check `cargo fmt --check` in CI from day one. |
| 11 | Real runs fail on small input problems: a token with a trailing newline, no DNS in the container, a token missing a scope, a daily push cap set too low | Inputs are not validated at the edge, and limits are too tight for real runs | Trim and validate secrets on read, give the container a working resolver, check token scopes in `doctor`, and make limits configurable with sane defaults. |
| 12 | The Orchestrator forgets what the user just said, such as a repository name | The agent's session store is wiped with throwaway state, so resume fails and each new session sees only the newest messages | Agent homes, with their session stores, are durable and survive turns, Stop and crashes; the harness's own resume carries the context. Don't rebuild the conversation by pasting history into prompts: it duplicates what the harness does, is lossy and costs tokens. A recurring "resume failed" is a bug. |
| 13 | Slow replies and a fresh agent process for every message | The leading agents run as a one-shot job per message, because the container can only run a process to completion | The Orchestrator and the Coordinators are one live session each, fed by `df-init`. The container has a streaming exec. One-shot runs are for workers, whose jobs are bounded. |
| 14 | The lab is not autonomous: no wake-up, no pause on plan limits, no start after a reboot | Watchdog, usage meter and resume queue exist as tested decision logic, but nothing calls them: no timer, no service, nothing writing the meter | A feature counts as done only when it runs in the product. Each autonomy part has an end-to-end test that drives the real service, timer and processes. |
| 15 | CI fixes give up on a pull request that is making progress | The fix limit counts every red run, even when the previous error was fixed and a new one appeared | Count attempts per failure fingerprint. A new error is progress and starts a new count; only the same problem surviving the limit escalates. A higher per-PR backstop stops endless churn. |
| 16 | Only one harness can take a role, or only one can lead | Launch code and message delivery are written for one CLI | Every harness implements one adapter (live mode, one-shot mode, model list, usage limits, container needs) and passes one conformance suite, so any harness can take any role. |
| 17 | The coordinating agents cannot run their team: every worker start, worktree and build is a request to the host, and the lab stalls on the host's plumbing | The container is treated as a cell for one process instead of the team's workplace, so all team management lives outside | The container is the team's world: the Orchestrator and the Coordinators start, direct and stop agents, worktrees and builds inside it through `df-init`. The host keeps only the boundary: lifecycle, broker and secrets, network, hard limits, usage, audit and the kill switch. |
| 18 | Projects, worktrees and sessions disappear after a run, and every task starts cold | The lab world is destroyed when a run ends or on Stop | The lab container is persistent and is deleted only on the user's explicit request. Stop stops processes, never files. |
| 19 | An agent stops forever on a permission prompt that nobody is there to answer | A harness runs in its default mode, a tool falls outside an allow list, or a harness's own sandbox blocks a command inside the container | Every harness always runs in its full-allow mode with its own sandbox off, and a test proves no prompt appears. The container boundary is the only safety layer. A turn waiting on input counts as `hung`. |
| 20 | Agents in the lab follow the user's personal instructions, memories, plugins or MCP servers, or see the user's account details | The harness reads its default config dir (the user's), and account-level features follow the login | Point every harness at a config rendered from the lab profile in the agent's home, take only the login files from the user, turn off account-level extras where possible, and test with marker files that nothing personal leaks in. |
| 21 | Knowledge is lost at every handover, is spread across agents, or is fetched from an outside service | Memory is left to each harness's own memory feature, which differs per CLI, is private to one agent and is lost when its session is replaced | One local SQLite memory owned by the factory: the Orchestrator holds the whole lab memory, Coordinators their project's scope, workers none (they get briefs). Written automatically at handovers, decisions and results. |
| 22 | The harness and the factory fight over the same job: an agent creates its own worktree inside a worktree, keeps its own memory files, or spawns its own subagents | Each CLI ships its own orchestration features, and they run alongside the factory's | The Dark Factory is the harness. The lab profile removes the CLIs' memory, worktree, subagent and background-task features, so each CLI runs only as a model with tools, and a test proves those tools are gone. |
| 23 | The chat shows raw Markdown, nothing can be copied, and a message's first line appears twice | Messages are drawn as plain `text` widgets, which neither render Markdown nor allow selection, and the subject is shown above a body that starts with the same line | Render with the `markdown` widget and cache the parse, add Copy on every message and code block, a read-only `text_editor` for selection, and test the chat as a product feature with screenshots. |

## Better practices

- **Failing test first.** A bug fix starts with a test that fails with the real error message.
  This matters most for container and lifecycle code.
- **Test the real environment.** Unit tests with fake executors miss pitfalls 2, 3 and 5. Every
  lifecycle path (start, turn, stop, kill, restart after crash, reboot) needs at least one test
  with a real container, and the live-turn script must use the desktop's `PATH`.
- **Fail closed, but say why.** Refuse anything unsafe or unknown, and always tell the user the
  specific reason and what to do next. A bare "failed" is a bug.
- **Idempotent, crash-safe lifecycle.** Start, stop and destroy must be safe to call repeatedly and
  after a `kill -9` at any point. Write state atomically, and recover state on start, not by manual
  cleanup.
- **One source of truth per setting.** A setting is defined once in `df-core`, saved by the
  desktop, and read at the moment it is used, so changes apply without a restart.
- **Separate durable state from scratch.** Decide for every directory whether it is throwaway or
  durable (projects, worktrees, agent homes, sessions, settings), and test that durable state
  survives a turn, a Stop, a crash and a reboot. Conversations with the user are durable.
- **Use the harness, don't rebuild it.** The harnesses already do sessions, resume, context
  compaction and memory. When one of those seems broken, find what the factory does to break it
  (for example, deleting the session store) before writing a replacement.
- **The lab has its own setup.** Agents get the lab profile, never the user's personal harness
  setup. Anything an agent should know or use is put in the profile on purpose.
- **The factory is the harness.** Team management, worktrees, memory and context belong to the
  factory. Each CLI is used only as a model with tools, and any built-in feature that overlaps
  with the factory's job is switched off.
- **Context by role.** Only the Orchestrator carries long context and the whole memory.
  Coordinators carry their team's context; workers carry only their brief. Small, focused
  context is cheaper and makes fewer mistakes.
- **Give the team its workplace, guard only the boundary.** Inside the container, the agents work
  freely like developers on a shared machine. Spend the safety effort on what crosses the
  boundary: secrets, network, outward git actions and resource limits.
- **Supervise live processes explicitly.** A live session is harder to supervise than a one-shot
  run, so make every state visible (pid, last event, turn in progress), give every wait a timeout,
  and test each failure path with a real process: it exits, it hangs, it is killed, Stop arrives
  mid-turn, and the machine reboots.
- **Small PRs.** One defect or feature per branch and PR, each with its tests, merged into
  `develop` after review.
- **Keep the host clean.** One shared build cache, worktrees removed after merge, and `doctor` run
  before long sessions.
- **Plan billing, not API.** Run the harness CLIs with the user's own logins only. Choose models per
  role (cheap models for cheap roles, the strongest only for review), spread roles across the
  user's plans to use each plan's limits, and stop long turns with `--max-turns`. A busy lab can
  hit plan usage limits, so back off on rate-limit errors instead of retrying fast.
