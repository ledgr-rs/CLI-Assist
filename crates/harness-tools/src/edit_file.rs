//! Exact search-and-replace and file creation inside the workspace sandbox.

use async_trait::async_trait;
use harness_core::{Tool, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;

use crate::sandbox::WorkspaceSandbox;
use crate::truncate::{EDIT_MAX_DIFF_BYTES, truncate_utf8_bytes};

pub struct EditFileTool {
    sandbox: WorkspaceSandbox,
}

impl EditFileTool {
    pub fn new(sandbox: WorkspaceSandbox) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EditFileArgs {
    path: String,
    old_string: String,
    new_string: String,
    replace_all: Option<bool>,
}

fn error_output(message: impl Into<String>) -> Result<ToolOutput, ToolError> {
    Ok(ToolOutput {
        content: message.into(),
        is_error: true,
        truncated: false,
    })
}

fn unified_diff(path: &str, old: &str, new: &str) -> String {
    let diff = TextDiff::from_lines(old, new);
    let mut unified = diff.unified_diff();
    unified.context_radius(3).header(path, path);
    unified.to_string()
}

fn cap_output(content: String) -> (String, bool) {
    if content.len() <= EDIT_MAX_DIFF_BYTES {
        return (content, false);
    }
    let suffix = "\n... [diff truncated]";
    let budget = EDIT_MAX_DIFF_BYTES.saturating_sub(suffix.len());
    let (mut prefix, _) = truncate_utf8_bytes(&content, budget);
    prefix.push_str(suffix);
    (prefix, true)
}

#[async_trait]
impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_file".to_string(),
            description: "Create a file when old_string is empty and the file does not exist, or replace an exact unique occurrence in an existing file. Returns a compact unified diff.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path relative to workspace root."
                    },
                    "old_string": {
                        "type": "string",
                        "description": "Exact text to replace. Empty string creates a new file."
                    },
                    "new_string": {
                        "type": "string",
                        "description": "Replacement text (or full content when creating a file)."
                    },
                    "replace_all": {
                        "type": "boolean",
                        "default": false,
                        "description": "Replace all non-overlapping occurrences instead of requiring a unique match."
                    }
                },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false
            }),
            mutates_state: true,
        }
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput, ToolError> {
        let args: EditFileArgs = match serde_json::from_value(args) {
            Ok(args) => args,
            Err(error) => {
                return error_output(format!("invalid arguments for edit_file: {error}"));
            }
        };

        let resolved = match self.sandbox.resolve_for_write(&args.path) {
            Ok(path) => path,
            Err(ToolError::PathOutsideWorkspace(message)) => {
                return Err(ToolError::PathOutsideWorkspace(message));
            }
            Err(error) => return error_output(format!("cannot edit '{}': {error}", args.path)),
        };
        let relative = self.sandbox.relative_display(&resolved);

        let metadata = match tokio::fs::metadata(&resolved).await {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(ToolError::Io(format!(
                    "cannot inspect '{relative}': {}",
                    error.kind()
                )));
            }
        };

        if let Some(metadata) = &metadata {
            if metadata.is_dir() {
                return error_output(format!("path is a directory: {relative}"));
            }
            if !metadata.is_file() {
                return error_output(format!("path is not a regular file: {relative}"));
            }
        }

        if args.old_string.is_empty() {
            if metadata.is_some() {
                return error_output(format!(
                    "file already exists: {relative}; supply a non-empty old_string to edit it"
                ));
            }
            if let Some(parent) = resolved.parent()
                && let Err(error) = tokio::fs::create_dir_all(parent).await
            {
                return Err(ToolError::Io(format!(
                    "cannot create parent directories for '{relative}': {}",
                    error.kind()
                )));
            }
            if let Err(error) = tokio::fs::write(&resolved, args.new_string.as_bytes()).await {
                return Err(ToolError::Io(format!(
                    "cannot write '{relative}': {}",
                    error.kind()
                )));
            }

            let diff = unified_diff(&relative, "", &args.new_string);
            let mut content = format!("Created {relative}");
            if !diff.is_empty() {
                content.push('\n');
                content.push_str(&diff);
            }
            let (content, truncated) = cap_output(content);
            return Ok(ToolOutput {
                content,
                is_error: false,
                truncated,
            });
        }

        let Some(_) = metadata else {
            return error_output(format!(
                "file not found: {relative}; pass an empty old_string to create it"
            ));
        };

        let bytes = match tokio::fs::read(&resolved).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return Err(ToolError::Io(format!(
                    "cannot read '{relative}': {}",
                    error.kind()
                )));
            }
        };
        let probe_len = bytes.len().min(4 * 1024);
        if bytes[..probe_len].contains(&0) {
            return error_output(format!("binary file detected (NUL byte): {relative}"));
        }
        let original = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => return error_output(format!("file is not valid UTF-8: {relative}")),
        };

        if args.old_string == args.new_string {
            return error_output(format!(
                "old_string and new_string must differ in {relative}"
            ));
        }

        let replace_all = args.replace_all.unwrap_or(false);
        let match_count = original.matches(&args.old_string).count();
        if match_count == 0 {
            return error_output(format!(
                "old_string not found in {relative} (0 matches); check the exact text, add surrounding context, or pass replace_all: true"
            ));
        }
        if !replace_all && match_count > 1 {
            return error_output(format!(
                "old_string matched {match_count} times in {relative}; add surrounding context to make it unique or pass replace_all: true"
            ));
        }

        let (updated, replaced_count) = if replace_all {
            (
                original.replace(&args.old_string, &args.new_string),
                match_count,
            )
        } else {
            (original.replacen(&args.old_string, &args.new_string, 1), 1)
        };

        if let Err(error) = tokio::fs::write(&resolved, updated.as_bytes()).await {
            return Err(ToolError::Io(format!(
                "cannot write '{relative}': {}",
                error.kind()
            )));
        }

        let diff = unified_diff(&relative, &original, &updated);
        let noun = if replaced_count == 1 {
            "occurrence"
        } else {
            "occurrences"
        };
        let content = format!("Replaced {replaced_count} {noun} in {relative}\n{diff}");
        let (content, truncated) = cap_output(content);
        Ok(ToolOutput {
            content,
            is_error: false,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, EditFileTool) {
        let dir = tempfile::tempdir().expect("tempdir");
        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        (dir, EditFileTool::new(sandbox))
    }

    async fn edit(tool: &EditFileTool, args: Value) -> ToolOutput {
        tool.execute(args).await.expect("execute succeeds")
    }

    #[tokio::test]
    async fn creates_new_file_with_missing_parent_dirs() {
        let (dir, tool) = setup();
        let out = edit(
            &tool,
            json!({
                "path": "new/nested/file.txt",
                "old_string": "",
                "new_string": "hello\nworld\n"
            }),
        )
        .await;
        assert!(!out.is_error);
        assert!(out.content.contains("Created new/nested/file.txt"));
        assert!(out.content.contains("+hello"));
        let written = std::fs::read_to_string(dir.path().join("new/nested/file.txt")).unwrap();
        assert_eq!(written, "hello\nworld\n");
    }

    #[tokio::test]
    async fn rejects_empty_old_string_when_file_exists() {
        let (dir, tool) = setup();
        std::fs::write(dir.path().join("existing.txt"), "content\n").unwrap();

        let out = edit(
            &tool,
            json!({
                "path": "existing.txt",
                "old_string": "",
                "new_string": "replacement\n"
            }),
        )
        .await;
        assert!(out.is_error);
        assert!(out.content.contains("exists"));
        assert!(out.content.contains("old_string"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("existing.txt")).unwrap(),
            "content\n"
        );
    }

    #[tokio::test]
    async fn unique_replace_emits_three_line_context_diff() {
        let (dir, tool) = setup();
        std::fs::write(
            dir.path().join("file.txt"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n",
        )
        .unwrap();

        let out = edit(
            &tool,
            json!({
                "path": "file.txt",
                "old_string": "four",
                "new_string": "FOUR"
            }),
        )
        .await;
        assert!(!out.is_error);
        assert!(!out.truncated);
        assert!(out.content.contains("Replaced 1 occurrence in file.txt"));
        assert!(out.content.contains("@@"));
        assert!(out.content.contains("-four"));
        assert!(out.content.contains("+FOUR"));
        assert!(out.content.contains(" one"));
        assert!(out.content.contains(" two"));
        assert!(out.content.contains(" three"));
        assert!(out.content.contains(" five"));
        assert!(out.content.contains(" six"));
        assert!(out.content.contains(" seven"));
        assert!(!out.content.contains(" eight"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("file.txt")).unwrap(),
            "one\ntwo\nthree\nFOUR\nfive\nsix\nseven\neight\n"
        );
    }

    #[tokio::test]
    async fn replace_all_reports_count_and_replaces_every_occurrence() {
        let (dir, tool) = setup();
        std::fs::write(dir.path().join("file.txt"), "foo foo\nfoo\n").unwrap();

        let out = edit(
            &tool,
            json!({
                "path": "file.txt",
                "old_string": "foo",
                "new_string": "bar",
                "replace_all": true
            }),
        )
        .await;
        assert!(!out.is_error);
        assert!(out.content.contains("Replaced 3 occurrences in file.txt"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("file.txt")).unwrap(),
            "bar bar\nbar\n"
        );
    }

    #[tokio::test]
    async fn rejects_identical_zero_and_ambiguous_matches() {
        let (dir, tool) = setup();
        std::fs::write(dir.path().join("file.txt"), "foo\nfoo\n").unwrap();

        let identical = edit(
            &tool,
            json!({
                "path": "file.txt",
                "old_string": "foo",
                "new_string": "foo"
            }),
        )
        .await;
        assert!(identical.is_error);
        assert!(identical.content.contains("differ"));

        let zero = edit(
            &tool,
            json!({
                "path": "file.txt",
                "old_string": "missing",
                "new_string": "x"
            }),
        )
        .await;
        assert!(zero.is_error);
        assert!(zero.content.contains("0 matches"));

        let zero_all = edit(
            &tool,
            json!({
                "path": "file.txt",
                "old_string": "missing",
                "new_string": "x",
                "replace_all": true
            }),
        )
        .await;
        assert!(zero_all.is_error);
        assert!(zero_all.content.contains("0 matches"));

        let ambiguous = edit(
            &tool,
            json!({
                "path": "file.txt",
                "old_string": "foo",
                "new_string": "bar"
            }),
        )
        .await;
        assert!(ambiguous.is_error);
        assert!(ambiguous.content.contains("2 times"));
        assert!(ambiguous.content.contains("replace_all: true"));
    }

    #[tokio::test]
    async fn rejects_directory_and_missing_edit_targets() {
        let (dir, tool) = setup();
        std::fs::create_dir(dir.path().join("subdir")).unwrap();

        let directory = edit(
            &tool,
            json!({
                "path": "subdir",
                "old_string": "a",
                "new_string": "b"
            }),
        )
        .await;
        assert!(directory.is_error);
        assert!(directory.content.contains("directory"));

        let missing = edit(
            &tool,
            json!({
                "path": "nope.txt",
                "old_string": "a",
                "new_string": "b"
            }),
        )
        .await;
        assert!(missing.is_error);
        assert!(missing.content.contains("not found"));
    }

    #[tokio::test]
    async fn caps_diff_output_at_8_kib() {
        let (dir, tool) = setup();
        let content = "x old value\n".repeat(400);
        std::fs::write(dir.path().join("big.txt"), &content).unwrap();

        let out = edit(
            &tool,
            json!({
                "path": "big.txt",
                "old_string": "old value",
                "new_string": "new value",
                "replace_all": true
            }),
        )
        .await;
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.len() <= EDIT_MAX_DIFF_BYTES);
        assert!(out.content.contains("Replaced 400 occurrences"));
        let written = std::fs::read_to_string(dir.path().join("big.txt")).unwrap();
        assert_eq!(written, "x new value\n".repeat(400));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let (dir, tool) = setup();
        let outside = tempfile::tempdir().expect("outside tempdir");
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "secret\n").unwrap();
        symlink(&outside_file, dir.path().join("link.txt")).unwrap();

        let err = tool
            .execute(json!({
                "path": "link.txt",
                "old_string": "secret",
                "new_string": "hacked"
            }))
            .await
            .expect_err("symlink escape must be rejected");
        assert!(matches!(err, ToolError::PathOutsideWorkspace(_)));
        assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "secret\n");

        symlink(outside.path(), dir.path().join("linked-dir")).unwrap();
        let err = tool
            .execute(json!({
                "path": "linked-dir/new.txt",
                "old_string": "",
                "new_string": "nope"
            }))
            .await
            .expect_err("symlinked parent escape must be rejected");
        assert!(matches!(err, ToolError::PathOutsideWorkspace(_)));
    }
}
