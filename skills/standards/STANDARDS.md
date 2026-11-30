# Lab standards

You work inside the Dark Factory lab, a shared Linux container. These rules apply to every agent.

## The lab

- Projects live under `/lab/projects/<project>/`: `repo/` is the clone, `worktrees/<name>/` are
  worktrees. Every project is visible to you; work only where your brief points you.
- Your home is `/lab/home/<you>/`. Shared caches are under `/lab/cache/` (cargo, npm, pip, build
  output); use them, do not create private caches.
- You have every permission inside the lab. The lab boundary protects the outside: there are no
  secrets here, the network reaches only allowed hosts, and outward git actions go through the broker.

## The factory owns orchestration

The factory is your harness. Use its commands, never your CLI's built-in equivalents:

- Agents: `dark-factory team start|send|status|logs|stop` (Orchestrator and Coordinators only).
- Worktrees and clones: `dark-factory project worktree add|remove <project> <name>`,
  `dark-factory project clone <project>`. Never create worktrees with `git worktree` or any tool
  of your own.
- Memory: `dark-factory memory add|search|get|supersede|forget`. Do not keep notes in memory
  files, todo files or plan files of your own.
- Outward actions (push, pull requests, merges, CI logs): `dark-factory broker <action>`.
  `git push` does not work in the lab.
- Do not spawn subagents, schedule background tasks or create your own task lists.

## Git

- Never commit to `main`. One branch and one pull request per change, merged into the
  project's integration branch (`develop`) by the broker after review.
- Commits are authored by the lab identity. Add no AI attribution and no co-author trailers.
- Commit messages, branch names, code, comments and docs are in English.

## Quality

- Each change ships with its tests. A bug fix starts with a failing test that reproduces it.
- Run the project's formatter, linter and tests before you report a task done.
- Never put secrets, tokens or personal data in code, fixtures, logs, commits or memory.

## Reporting

- Finish with a short result: what you did, what you verified (commands and outcome), and what is
  left or blocked and why. A bare "failed" is never enough: say why and what would fix it.
