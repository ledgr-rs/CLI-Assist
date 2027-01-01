//! Sandboxed local tools for cli-assist v2.
//!
//! # Error convention
//!
//! Recoverable, model-facing failures return
//! `Ok(ToolOutput { is_error: true, .. })` so the agent loop can feed them back
//! to the model without aborting the turn. This covers invalid JSON arguments,
//! unknown fields, out-of-range bounds, missing or ambiguous edit matches,
//! binary or non-UTF-8 files, directories where files are expected, invalid
//! regex/glob patterns, non-zero shell exits, and shell timeouts.
//!
//! `Err(ToolError)` is reserved for true sandbox violations
//! (`ToolError::PathOutsideWorkspace`) and unrecoverable infrastructure
//! failures (for example, failing to spawn the shell or write a validated
//! file).

pub mod edit_file;
pub mod read_file;
pub mod sandbox;
pub mod search_files;
pub mod shell;
pub mod truncate;

pub use edit_file::EditFileTool;
pub use read_file::ReadFileTool;
pub use sandbox::WorkspaceSandbox;
pub use search_files::SearchFilesTool;
pub use shell::ShellTool;
pub use truncate::{
    EDIT_MAX_DIFF_BYTES, READ_DEFAULT_LIMIT, READ_MAX_BYTES, READ_MAX_LIMIT, READ_MAX_LINE_CHARS,
    SEARCH_DEFAULT_RESULTS, SEARCH_MAX_BYTES, SEARCH_MAX_LINE_CHARS, SEARCH_MAX_RESULTS,
    SHELL_DEFAULT_TIMEOUT_SECS, SHELL_HEAD_BYTES, SHELL_MAX_BYTES, SHELL_MAX_TIMEOUT_SECS,
    SHELL_TAIL_BYTES, strip_ansi, truncate_head_tail, truncate_line_chars, truncate_utf8_bytes,
};

use harness_core::Tool;

/// Builds the four Milestone 1 tools bound to `sandbox`.
pub fn default_tools(sandbox: WorkspaceSandbox) -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(ReadFileTool::new(sandbox.clone())),
        Box::new(EditFileTool::new(sandbox.clone())),
        Box::new(SearchFilesTool::new(sandbox.clone())),
        Box::new(ShellTool::new(sandbox)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tools_expose_expected_names_and_mutation_flags() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        let tools = default_tools(sandbox);

        let specs: Vec<(String, bool)> = tools
            .iter()
            .map(|tool| {
                let spec = tool.spec();
                (spec.name, spec.mutates_state)
            })
            .collect();
        assert_eq!(
            specs,
            vec![
                ("read_file".to_string(), false),
                ("edit_file".to_string(), true),
                ("search_files".to_string(), false),
                ("shell".to_string(), true),
            ]
        );
    }
}
