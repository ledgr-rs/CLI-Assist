# AGENTS.md — cli-assist (v2 Rust Agent Harness)

## Mission
`cli-assist` v2 is a lean, single-binary, token-efficient coding agent harness written in Rust.
Prioritize a deterministic headless loop, hard pre-model token caps, and strict crate boundaries over framework breadth.

The original v1 implementation was a TypeScript/Ink OpenRouter coding-agent prototype (frozen at git tag `v1-final`). Do not reintroduce Node/npm packaging or v1 files into `v2/agent-harness`. A monochrome terminal UI (`harness-tui`) returns in Phase 2 as a thin renderer over `AgentEvent` once Milestone 1 headless evals pass.

## Workspace Layout & Dependency Rules

| Crate | Purpose | Allowed Internal Deps | Forbidden Deps |
| --- | --- | --- | --- |
| `harness-core` | Pure domain types, errors, traits (`LlmProvider`, `Tool`, `SessionStore`). | none | `tokio`, `reqwest`, `ignore`, `ratatui`, `crossterm`, `clap`, filesystem/process IO |
| `harness-providers` | Inference adapters (OpenAI-compatible SSE streaming with OpenRouter-first defaults). | `harness-core` | `harness-tools`, `harness-engine`, `harness-cli`, `harness-tui` |
| `harness-tools` | Sandboxed local tools (`read_file`, `edit_file`, `search_files`, `shell`) + truncation. | `harness-core` | `harness-providers`, `harness-engine`, `harness-cli`, `harness-tui` |
| `harness-engine` | Agent loop, permissions, budgets, event stream, JSONL session persistence. | `harness-core` | `harness-cli`, `harness-tui`, concrete provider/tool crates |
| `harness-cli` | Binary entrypoint (`cli-assist`), `clap` parsing, config wiring, headless & JSON stdout. | all runtime crates | `ratatui`, `crossterm` |
| `harness-tui` *(Phase 2)* | Pure monochrome/editorial renderer consuming `AgentEvent`. Zero loop/provider logic. | `harness-core` | `harness-providers`, `harness-tools`, `harness-engine` |

## Coding & Architecture Rules
- **Verify first:** Inspect the repo and `spec/v2-architecture.md` before writing code. Do not invent crate APIs or pin crate versions from memory; resolve current versions via `cargo add`.
- **Single-responsibility engine:** All LLM calls, retries, turn/token limits, approval checks, and tool dispatches flow through `harness-engine`. UI/CLI layers only send prompts/approvals and render `AgentEvent`.
- **Token discipline:**
  - Every tool output MUST pass through deterministic byte/line truncation before entering model context (unlike v1, which truncated only in UI display).
  - Keep system prompts static and terse; do not dump directory trees or repo contents on turn 1.
  - Favor targeted patches (`edit_file`) over full-file rewrites.
- **Safety invariants:**
  - Canonicalize all file paths inside `workspace_root`; reject escapes, `..` traversal, and symlinks pointing outside the root.
  - Never interpolate tool inputs into shell commands (use `ignore` + `regex` in `search_files`).
  - Never auto-execute `edit_file` or `shell` unless permission mode is explicitly `auto` or the user approves.
  - Never log API keys or full `Authorization` headers in `tracing` spans, errors, or JSONL transcripts.
- **Errors & CLI consistency:**
  - Use `thiserror` in library crates and `anyhow` only in `harness-cli`.
  - Derive CLI version solely from `Cargo.toml` via `clap` `#[command(version)]`.
  - Preserve `-m, --model <id>` (no stale hardcoded model defaults).
  - Return clear, command-specific error messages (avoid dumping raw OS error chains at top level).
  - Every `--json` flag MUST use the exact help text `"Print machine-readable JSON"`.
  - Emit NDJSON events on `stdout` when `--json` is set; route logs/diagnostics exclusively to `stderr`.

## Working Style & Git Discipline
- Keep diffs minimal and scoped to the active milestone. Do not add MCP, sub-agents, vector DBs, or `harness-tui` during Milestone 1.
- Never silently swallow provider errors, malformed tool arguments, truncation events, or approval denials — emit typed `AgentEvent` variants or recoverable `ToolResult { is_error: true }`.
- Work on dedicated feature branches off `v2/agent-harness`. Make atomic commits and keep releases clean (version bump, single commit, annotated tag).
- Do not modify or commit anything inside gitignored `spec/`.

## Verification Commands
Run before completing any Rust task:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
Whenever changing `harness-core`, verify no banned crates entered its graph:
```bash
cargo tree -p harness-core
```
