# Harness fixtures

Recorded during the spike (2026-11-30) and sanitized: paths replaced with lab paths, account
details, skills, plugins and signatures removed. Only protocol fields are kept.

Files named `limit*` are **reconstructed**, not recorded: no plan limit was hit during the spike.
They follow each harness's documented limit shapes (Claude Code's `rate_limit_event` with
`status: "rejected"` and its "limit reached ∙ resets" result text, Codex's
`codexErrorInfo: "usageLimitExceeded"`, provider 429 messages for OpenCode and agy). Replace them
with sanitized recordings when a real limit is hit (`scripts/live-harness.sh` saves them).
