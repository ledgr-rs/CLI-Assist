<div align="center">

<img src="./assets/banner.png" alt="cli-assist v2 — monochrome preview" width="100%" />

# cli-assist

**Most coding agents bloat your context. This one starves it.**

A single-binary Rust agent harness — hard token caps, bounded loops, zero framework drag.

`v2.0.0-alpha.1` · `Rust 2024` · `MIT`

</div>

- **Pre-model truncation** — clips oversized output *before* it hits the LLM.
- **4 sandboxed tools** — `read_file`, `edit_file`, `search_files`, `shell`. Zero shell injection.
- **Headless first, monochrome TUI next** — `--json` stream now, thin `ratatui` UI over `AgentEvent` next.

**Building on `v2/agent-harness`** (`harness-core` done, 15 tests passing).  
Star to catch the first binary drop. Legacy TS/Ink is frozen at [`v1-final`](https://github.com/atharva-patill/CLI-Assist/tree/v1-final).

<div align="center">

[MIT](./LICENSE) · [Atharva Patil](https://github.com/atharva-patill)

</div>
