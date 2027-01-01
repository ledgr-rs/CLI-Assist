//! Workspace-sandboxed line-numbered text file reader.

use async_trait::async_trait;
use harness_core::{Tool, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::sandbox::WorkspaceSandbox;
use crate::truncate::{
    READ_DEFAULT_LIMIT, READ_MAX_BYTES, READ_MAX_LIMIT, READ_MAX_LINE_CHARS, truncate_line_chars,
};

const FOOTER_RESERVE_BYTES: usize = 128;

pub struct ReadFileTool {
    sandbox: WorkspaceSandbox,
}

impl ReadFileTool {
    pub fn new(sandbox: WorkspaceSandbox) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

fn error_output(message: impl Into<String>) -> Result<ToolOutput, ToolError> {
    Ok(ToolOutput {
        content: message.into(),
        is_error: true,
        truncated: false,
    })
}

#[async_trait]
impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".to_string(),
            description: "Read a line-numbered slice of a UTF-8 text file inside the workspace. Rejects binary files and caps output deterministically.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path relative to workspace root."
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 1,
                        "default": 1,
                        "description": "1-based starting line."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": READ_MAX_LIMIT,
                        "default": READ_DEFAULT_LIMIT,
                        "description": "Max lines to return."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            mutates_state: false,
        }
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput, ToolError> {
        let args: ReadFileArgs = match serde_json::from_value(args) {
            Ok(args) => args,
            Err(error) => {
                return error_output(format!("invalid arguments for read_file: {error}"));
            }
        };

        let offset = args.offset.unwrap_or(1);
        let limit = args.limit.unwrap_or(READ_DEFAULT_LIMIT);
        if offset == 0 {
            return error_output("offset must be >= 1");
        }
        if !(1..=READ_MAX_LIMIT).contains(&limit) {
            return error_output(format!("limit must be between 1 and {READ_MAX_LIMIT}"));
        }

        let resolved = match self.sandbox.resolve_existing(&args.path) {
            Ok(path) => path,
            Err(ToolError::PathOutsideWorkspace(message)) => {
                return Err(ToolError::PathOutsideWorkspace(message));
            }
            Err(error) => return error_output(format!("cannot read '{}': {error}", args.path)),
        };
        let relative = self.sandbox.relative_display(&resolved);

        let metadata = match tokio::fs::metadata(&resolved).await {
            Ok(metadata) => metadata,
            Err(error) => {
                return error_output(format!("cannot inspect '{relative}': {}", error.kind()));
            }
        };
        if metadata.is_dir() {
            return error_output(format!("path is a directory: {relative}"));
        }
        if !metadata.is_file() {
            return error_output(format!("path is not a regular file: {relative}"));
        }

        let bytes = match tokio::fs::read(&resolved).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return error_output(format!("failed to read '{relative}': {}", error.kind()));
            }
        };

        let probe_len = bytes.len().min(4 * 1024);
        if bytes[..probe_len].contains(&0) {
            return error_output(format!("binary file detected (NUL byte): {relative}"));
        }
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(_) => return error_output(format!("file is not valid UTF-8: {relative}")),
        };

        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();
        let start_index = offset - 1;
        if start_index >= total_lines {
            return Ok(ToolOutput {
                content: String::new(),
                is_error: false,
                truncated: false,
            });
        }

        let max_body_bytes = READ_MAX_BYTES - FOOTER_RESERVE_BYTES;
        let requested_end = start_index.saturating_add(limit).min(total_lines);
        let mut body = String::new();
        let mut included = 0usize;
        let mut truncated = false;

        for (index, line) in lines
            .iter()
            .enumerate()
            .skip(start_index)
            .take(requested_end.saturating_sub(start_index))
        {
            let (text, line_truncated) =
                truncate_line_chars(line, READ_MAX_LINE_CHARS, "... [line truncated]");
            if line_truncated {
                truncated = true;
            }
            let rendered = format!("{}: {text}", index + 1);
            let separator_len = usize::from(!body.is_empty());
            if body.len() + separator_len + rendered.len() > max_body_bytes {
                truncated = true;
                break;
            }
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&rendered);
            included += 1;
        }

        let next_index = start_index + included;
        let mut content = body;
        if next_index < total_lines {
            let next_offset = next_index + 1;
            content.push_str(&format!(
                "\n... [total lines: {total_lines}; next offset: {next_offset}] ..."
            ));
        }

        if content.len() > READ_MAX_BYTES {
            let (capped, _) = crate::truncate::truncate_utf8_bytes(&content, READ_MAX_BYTES);
            content = capped;
            truncated = true;
        }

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
    use crate::truncate::READ_MAX_LINE_CHARS;

    fn setup() -> (tempfile::TempDir, ReadFileTool) {
        let dir = tempfile::tempdir().expect("tempdir");
        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        (dir, ReadFileTool::new(sandbox))
    }

    async fn read(tool: &ReadFileTool, args: Value) -> ToolOutput {
        tool.execute(args).await.expect("execute succeeds")
    }

    #[tokio::test]
    async fn slices_by_offset_and_limit_with_footer() {
        let (dir, tool) = setup();
        std::fs::write(dir.path().join("lines.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();

        let out = read(&tool, json!({"path": "lines.txt", "offset": 2, "limit": 2})).await;
        assert!(!out.is_error);
        assert!(!out.truncated);
        assert!(out.content.contains("2: l2"));
        assert!(out.content.contains("3: l3"));
        assert!(!out.content.contains("1: l1"));
        assert!(!out.content.contains("4: l4"));
        assert!(out.content.contains("total lines: 5"));
        assert!(out.content.contains("next offset: 4"));
    }

    #[tokio::test]
    async fn truncates_single_line_at_2000_chars() {
        let (dir, tool) = setup();
        let line = "a".repeat(2_500);
        std::fs::write(dir.path().join("long.txt"), format!("{line}\nshort\n")).unwrap();

        let out = read(&tool, json!({"path": "long.txt"})).await;
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.contains("... [line truncated]"));
        let first_line = out.content.lines().next().unwrap();
        assert!(first_line.starts_with("1: "));
        let displayed = &first_line[3..];
        assert_eq!(
            displayed.chars().count(),
            READ_MAX_LINE_CHARS + "... [line truncated]".chars().count()
        );
        assert!(out.content.contains("2: short"));
    }

    #[tokio::test]
    async fn caps_total_body_at_24_kib() {
        let (dir, tool) = setup();
        let mut file = String::new();
        for i in 1..=40 {
            file.push_str(&format!("{i:03} {}\n", "x".repeat(1_000)));
        }
        std::fs::write(dir.path().join("big.txt"), file).unwrap();

        let out = read(&tool, json!({"path": "big.txt", "limit": 500})).await;
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.len() <= READ_MAX_BYTES);
        assert!(out.content.contains("next offset:"));
        assert!(out.content.contains("total lines: 40"));
    }

    #[tokio::test]
    async fn rejects_binary_files_and_directories() {
        let (dir, tool) = setup();
        std::fs::write(dir.path().join("bin.dat"), [b'a', 0, b'b']).unwrap();
        std::fs::create_dir(dir.path().join("subdir")).unwrap();

        let binary = read(&tool, json!({"path": "bin.dat"})).await;
        assert!(binary.is_error);
        assert!(binary.content.contains("binary"));

        let directory = read(&tool, json!({"path": "subdir"})).await;
        assert!(directory.is_error);
        assert!(directory.content.contains("directory"));
    }

    #[tokio::test]
    async fn rejects_invalid_utf8_and_bad_bounds() {
        let (dir, tool) = setup();
        std::fs::write(dir.path().join("bad.txt"), [0xff, 0xfe, b'a']).unwrap();

        let invalid = read(&tool, json!({"path": "bad.txt"})).await;
        assert!(invalid.is_error);
        assert!(invalid.content.contains("UTF-8"));

        let zero_offset = read(&tool, json!({"path": "bad.txt", "offset": 0})).await;
        assert!(zero_offset.is_error);

        let too_many = read(&tool, json!({"path": "bad.txt", "limit": 501})).await;
        assert!(too_many.is_error);

        let unknown = read(&tool, json!({"path": "bad.txt", "extra": true})).await;
        assert!(unknown.is_error);
    }

    #[tokio::test]
    async fn rejects_sandbox_escape_with_tool_error() {
        let (_dir, tool) = setup();
        let err = tool
            .execute(json!({"path": "../outside.txt"}))
            .await
            .expect_err("sandbox escape must be an error");
        assert!(matches!(err, ToolError::PathOutsideWorkspace(_)));
    }
}
