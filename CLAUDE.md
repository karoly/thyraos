# ThyraOS

Project-level notes for agents working in this repo. Global rules live in `~/.claude/CLAUDE.md`.

## Agent skills

### Issue tracker

Issues are tracked in GitHub Issues for `karoly/thyraos`, driven through the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The default five-label triage vocabulary (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `CONTEXT.md` at the repo root (the glossary) plus `docs/adr/` for decisions, created lazily when the first one is needed. See `docs/agents/domain.md`.
