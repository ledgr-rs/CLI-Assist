# cli-assist (v2 — Rust Agent Harness)

`cli-assist` v2 is a clean-slate Rust rewrite pivoting from the v1 TypeScript/Ink prototype into a lean, single-binary, token-efficient coding agent harness.

> **Legacy v1:** The original TypeScript/Ink OpenRouter CLI is frozen at git tag [`v1-final`](https://github.com/Atharvapatil2005/cli-assist/tree/v1-final).

## Status

In active development on `v2/agent-harness`.

### Milestone 1 Scope
- Single Rust binary with a deterministic headless read → edit → test loop
- OpenAI-compatible SSE streaming backend (OpenRouter-first defaults)
- Four workspace-sandboxed tools (`read_file`, `edit_file`, `search_files`, `shell`) with hard pre-model output truncation
- Permission gating (`read-only`, `ask`, `auto`) and turn/token budgets
- Append-only JSONL sessions with `--resume` and `--json` NDJSON event output

### Phase 2
- Monochrome terminal UI (`harness-tui` via `ratatui` + `crossterm`) layered purely over `AgentEvent`

## License

MIT — see [LICENSE](./LICENSE).
