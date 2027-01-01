//! Zero-shell glob file listing and regex/literal content search.

use std::path::PathBuf;

use async_trait::async_trait;
use harness_core::{Tool, ToolError, ToolOutput, ToolSpec};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::sandbox::WorkspaceSandbox;
use crate::truncate::{
    SEARCH_DEFAULT_RESULTS, SEARCH_MAX_BYTES, SEARCH_MAX_LINE_CHARS, SEARCH_MAX_RESULTS,
    truncate_line_chars, truncate_utf8_bytes,
};

const ADDITIONAL_OMITTED_MARKER: &str = "... [additional matches omitted]";

pub struct SearchFilesTool {
    sandbox: WorkspaceSandbox,
}

impl SearchFilesTool {
    pub fn new(sandbox: WorkspaceSandbox) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchFilesArgs {
    pattern: Option<String>,
    glob: Option<String>,
    path: Option<String>,
    regex: Option<bool>,
    max_results: Option<usize>,
}

fn error_output(message: impl Into<String>) -> Result<ToolOutput, ToolError> {
    Ok(ToolOutput {
        content: message.into(),
        is_error: true,
        truncated: false,
    })
}

struct Collector {
    lines: Vec<String>,
    bytes: usize,
    max_results: usize,
    truncated: bool,
    additional_omitted: bool,
}

impl Collector {
    fn new(max_results: usize) -> Self {
        Self {
            lines: Vec::new(),
            bytes: 0,
            max_results,
            truncated: false,
            additional_omitted: false,
        }
    }

    /// Returns `false` when the caller should stop searching.
    fn push(&mut self, line: String, line_truncated: bool) -> bool {
        if line_truncated {
            self.truncated = true;
        }
        if self.lines.len() >= self.max_results {
            self.truncated = true;
            self.additional_omitted = true;
            return false;
        }
        let added = if self.lines.is_empty() {
            line.len()
        } else {
            1 + line.len()
        };
        if self.bytes + added > SEARCH_MAX_BYTES {
            self.truncated = true;
            self.additional_omitted = true;
            return false;
        }
        self.bytes += added;
        self.lines.push(line);
        true
    }

    fn finish(self) -> (String, bool) {
        let mut content = self.lines.join("\n");
        if self.additional_omitted {
            let marker = if content.is_empty() {
                ADDITIONAL_OMITTED_MARKER.to_string()
            } else {
                format!("\n{ADDITIONAL_OMITTED_MARKER}")
            };
            if content.len() + marker.len() > SEARCH_MAX_BYTES {
                let budget = SEARCH_MAX_BYTES.saturating_sub(marker.len());
                let (prefix, _) = truncate_utf8_bytes(&content, budget);
                content = prefix;
            }
            content.push_str(&marker);
        }
        (content, self.truncated)
    }
}

#[async_trait]
impl Tool for SearchFilesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search_files".to_string(),
            description: "List files matching a glob or search file contents with a regex or literal string. Respects .gitignore and never invokes a shell.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Rust regex pattern (or literal text when regex is false). Omit to list files matching glob. At least one of pattern or glob is required."
                    },
                    "glob": {
                        "type": "string",
                        "description": "Optional filename glob filter (e.g. '*.rs'). Required when pattern is omitted."
                    },
                    "path": {
                        "type": "string",
                        "default": ".",
                        "description": "Subdirectory relative to workspace root."
                    },
                    "regex": {
                        "type": "boolean",
                        "default": true
                    },
                    "max_results": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": SEARCH_MAX_RESULTS,
                        "default": SEARCH_DEFAULT_RESULTS
                    }
                },
                "additionalProperties": false
            }),
            mutates_state: false,
        }
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput, ToolError> {
        let args: SearchFilesArgs = match serde_json::from_value(args) {
            Ok(args) => args,
            Err(error) => {
                return error_output(format!("invalid arguments for search_files: {error}"));
            }
        };

        let pattern = args.pattern.as_deref().filter(|value| !value.is_empty());
        let glob = args.glob.as_deref().filter(|value| !value.is_empty());
        if pattern.is_none() && glob.is_none() {
            return error_output("search_files requires at least one of pattern or glob");
        }

        let max_results = args.max_results.unwrap_or(SEARCH_DEFAULT_RESULTS);
        if !(1..=SEARCH_MAX_RESULTS).contains(&max_results) {
            return error_output(format!(
                "max_results must be between 1 and {SEARCH_MAX_RESULTS}"
            ));
        }

        let compiled = if let Some(pattern) = pattern {
            let expression = if args.regex.unwrap_or(true) {
                pattern.to_string()
            } else {
                regex::escape(pattern)
            };
            match RegexBuilder::new(&expression).build() {
                Ok(regex) => Some(regex),
                Err(error) => return error_output(format!("invalid regex pattern: {error}")),
            }
        } else {
            None
        };

        let overrides = if let Some(glob) = glob {
            let mut builder = OverrideBuilder::new(self.sandbox.root());
            if let Err(error) = builder.add(glob) {
                return error_output(format!("invalid glob pattern '{glob}': {error}"));
            }
            match builder.build() {
                Ok(overrides) => Some(overrides),
                Err(error) => {
                    return error_output(format!("invalid glob pattern '{glob}': {error}"));
                }
            }
        } else {
            None
        };

        let raw_path = args.path.as_deref().unwrap_or(".");
        let resolved_root = match self.sandbox.resolve_existing(raw_path) {
            Ok(path) => path,
            Err(ToolError::PathOutsideWorkspace(message)) => {
                return Err(ToolError::PathOutsideWorkspace(message));
            }
            Err(error) => {
                return error_output(format!("cannot search '{raw_path}': {error}"));
            }
        };

        let root_for_filter = self.sandbox.root().to_path_buf();
        let mut builder = WalkBuilder::new(&resolved_root);
        builder
            .hidden(false)
            .git_ignore(true)
            .require_git(false)
            .follow_links(false)
            .filter_entry(move |entry| {
                let relative = entry
                    .path()
                    .strip_prefix(&root_for_filter)
                    .unwrap_or_else(|_| entry.path());
                !relative
                    .components()
                    .any(|component| component.as_os_str() == ".git")
            });

        let mut files: Vec<PathBuf> = Vec::new();
        for result in builder.build() {
            let Ok(entry) = result else {
                continue;
            };
            if !entry
                .file_type()
                .is_some_and(|file_type| file_type.is_file())
            {
                continue;
            }
            let Ok(canonical) = std::fs::canonicalize(entry.path()) else {
                continue;
            };
            if !canonical.starts_with(self.sandbox.root()) || !canonical.is_file() {
                continue;
            }
            if let Some(overrides) = &overrides
                && !matches!(
                    overrides.matched(&canonical, false),
                    ignore::Match::Whitelist(_)
                )
            {
                continue;
            }
            files.push(canonical);
        }

        let mut entries: Vec<(String, PathBuf)> = files
            .into_iter()
            .map(|path| (self.sandbox.relative_display(&path), path))
            .collect();
        entries.sort_by(|left, right| left.0.cmp(&right.0));

        let mut collector = Collector::new(max_results);
        let Some(regex) = compiled else {
            for (relative, _) in entries {
                if !collector.push(relative, false) {
                    break;
                }
            }
            let (content, truncated) = collector.finish();
            return Ok(ToolOutput {
                content,
                is_error: false,
                truncated,
            });
        };

        'search: for (relative, path) in entries {
            let Ok(bytes) = tokio::fs::read(&path).await else {
                continue;
            };
            let probe_len = bytes.len().min(4 * 1024);
            if bytes[..probe_len].contains(&0) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            for (index, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    let (clipped, line_truncated) =
                        truncate_line_chars(line, SEARCH_MAX_LINE_CHARS, "");
                    let candidate = format!("{relative}:{}: {clipped}", index + 1);
                    if !collector.push(candidate, line_truncated) {
                        break 'search;
                    }
                }
            }
        }

        let (content, truncated) = collector.finish();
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

    fn setup() -> (tempfile::TempDir, SearchFilesTool) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join(".github/workflows")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".gitignore"), ".env\nignored.rs\n").unwrap();
        std::fs::write(
            dir.path().join("src/a.rs"),
            "fn main() {\n    let needle = 1;\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/b.rs"), "needle here\n").unwrap();
        std::fs::write(dir.path().join("README.md"), "# Needle doc\n").unwrap();
        std::fs::write(
            dir.path().join(".github/workflows/ci.yml"),
            "name: needle CI\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(".env"), "SECRET=needle\n").unwrap();
        std::fs::write(dir.path().join("ignored.rs"), "needle ignored\n").unwrap();
        std::fs::write(dir.path().join(".git/secret.rs"), "needle git\n").unwrap();
        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        (dir, SearchFilesTool::new(sandbox))
    }

    async fn search(tool: &SearchFilesTool, args: Value) -> ToolOutput {
        tool.execute(args).await.expect("execute succeeds")
    }

    #[tokio::test]
    async fn glob_only_lists_sorted_files_respecting_gitignore_and_skipping_git_dir() {
        let (_dir, tool) = setup();
        let out = search(&tool, json!({"glob": "*"})).await;
        assert!(!out.is_error, "content: {}", out.content);
        assert!(!out.truncated);
        let lines: Vec<&str> = out.content.lines().collect();
        assert!(lines.contains(&".github/workflows/ci.yml"));
        assert!(lines.contains(&"src/a.rs"));
        assert!(lines.contains(&"src/b.rs"));
        assert!(lines.contains(&"README.md"));
        assert!(!lines.iter().any(|line| line == &".env"));
        assert!(!lines.iter().any(|line| line == &"ignored.rs"));
        assert!(!lines.iter().any(|line| line.contains(".git/")));
        let mut sorted = lines.clone();
        sorted.sort();
        assert_eq!(lines, sorted);
    }

    #[tokio::test]
    async fn regex_content_search_reports_path_line_and_text() {
        let (_dir, tool) = setup();
        let out = search(&tool, json!({"pattern": "needle"})).await;
        assert!(!out.is_error, "content: {}", out.content);
        assert!(!out.truncated);
        assert!(out.content.contains("src/a.rs:2:     let needle = 1;"));
        assert!(out.content.contains("src/b.rs:1: needle here"));
        assert!(
            out.content
                .contains(".github/workflows/ci.yml:1: name: needle CI")
        );
        assert!(!out.content.contains("ignored.rs"));
        assert!(!out.content.contains(".env"));
        assert!(!out.content.contains(".git/"));
    }

    #[tokio::test]
    async fn literal_search_escapes_regex_metacharacters() {
        let (dir, tool) = setup();
        std::fs::write(
            dir.path().join("src/literal.txt"),
            "a.b match\naxb no match\n",
        )
        .unwrap();

        let out = search(
            &tool,
            json!({"pattern": "a.b", "regex": false, "glob": "*.txt"}),
        )
        .await;
        assert!(!out.is_error);
        assert!(out.content.contains("src/literal.txt:1: a.b match"));
        assert!(!out.content.contains("src/literal.txt:2: axb no match"));
    }

    #[tokio::test]
    async fn invalid_regex_and_missing_selectors_return_recoverable_errors() {
        let (_dir, tool) = setup();

        let invalid = search(&tool, json!({"pattern": "("})).await;
        assert!(invalid.is_error);

        let neither = search(&tool, json!({})).await;
        assert!(neither.is_error);
        let empty = search(&tool, json!({"pattern": "", "glob": ""})).await;
        assert!(empty.is_error);

        let bad_max = search(&tool, json!({"glob": "*", "max_results": 101})).await;
        assert!(bad_max.is_error);
    }

    #[tokio::test]
    async fn shell_metacharacters_never_invoke_a_shell() {
        let (dir, tool) = setup();
        let marker = dir.path().join("pwned");

        let _ = search(
            &tool,
            json!({
                "pattern": "$(touch pwned)",
                "glob": "$(touch pwned)",
                "path": "$(touch pwned)"
            }),
        )
        .await;
        assert!(!marker.exists());

        let _ = search(&tool, json!({"glob": "$(touch pwned)"})).await;
        assert!(!marker.exists());

        let out = search(&tool, json!({"pattern": "; touch pwned"})).await;
        assert!(!out.is_error);
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn enforces_max_results_line_and_byte_caps() {
        let (dir, tool) = setup();
        let mut many = String::new();
        for _ in 0..10 {
            many.push_str("needle line\n");
        }
        std::fs::write(dir.path().join("many.txt"), many).unwrap();
        let out = search(&tool, json!({"pattern": "needle line", "max_results": 3})).await;
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.contains("... [additional matches omitted]"));
        let result_lines: Vec<&str> = out
            .content
            .lines()
            .filter(|line| line.starts_with("many.txt:"))
            .collect();
        assert_eq!(result_lines.len(), 3);

        std::fs::write(
            dir.path().join("src/long.txt"),
            format!("match {}\n", "x".repeat(500)),
        )
        .unwrap();
        let long = search(&tool, json!({"pattern": "match", "glob": "*.txt"})).await;
        assert!(!long.is_error);
        assert!(long.truncated);
        assert!(!long.content.contains(&"x".repeat(201)));
        let long_line = long
            .content
            .lines()
            .find(|line| line.starts_with("src/long.txt:"))
            .expect("long match line");
        let text = long_line
            .split_once(": ")
            .map(|(_, text)| text)
            .expect("line text");
        assert_eq!(text.chars().count(), SEARCH_MAX_LINE_CHARS);

        let mut oversized = String::new();
        for _ in 0..200 {
            oversized.push_str(&format!("needle {}\n", "y".repeat(200)));
        }
        std::fs::write(dir.path().join("src/oversized.txt"), oversized).unwrap();
        let out = search(&tool, json!({"pattern": "needle", "max_results": 100})).await;
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.len() <= SEARCH_MAX_BYTES);
        assert!(out.content.contains("... [additional matches omitted]"));
    }
}
