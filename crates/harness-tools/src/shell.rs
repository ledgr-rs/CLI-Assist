//! Timeout-bounded shell execution with process-group cleanup and bounded
//! head+tail output capture.

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use harness_core::{Tool, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

use crate::sandbox::WorkspaceSandbox;
use crate::truncate::{
    SHELL_DEFAULT_TIMEOUT_SECS, SHELL_HEAD_BYTES, SHELL_MAX_BYTES, SHELL_MAX_TIMEOUT_SECS,
    SHELL_TAIL_BYTES, strip_ansi, truncate_head_tail,
};

const CAPTURE_DRAIN_GRACE: Duration = Duration::from_secs(2);

pub struct ShellTool {
    sandbox: WorkspaceSandbox,
}

impl ShellTool {
    pub fn new(sandbox: WorkspaceSandbox) -> Self {
        Self { sandbox }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellArgs {
    command: String,
    timeout_secs: Option<u64>,
}

fn error_output(message: impl Into<String>) -> Result<ToolOutput, ToolError> {
    Ok(ToolOutput {
        content: message.into(),
        is_error: true,
        truncated: false,
    })
}

struct BoundedCapture {
    head_limit: usize,
    tail_limit: usize,
    head: Vec<u8>,
    tail: Vec<u8>,
    omitted_bytes: usize,
    omitted_newlines: usize,
    last_omitted_byte: Option<u8>,
}

impl BoundedCapture {
    fn new(head_limit: usize, tail_limit: usize) -> Self {
        Self {
            head_limit,
            tail_limit,
            head: Vec::with_capacity(head_limit),
            tail: Vec::with_capacity(tail_limit),
            omitted_bytes: 0,
            omitted_newlines: 0,
            last_omitted_byte: None,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let mut data = chunk;
        if self.head.len() < self.head_limit {
            let take = (self.head_limit - self.head.len()).min(data.len());
            self.head.extend_from_slice(&data[..take]);
            data = &data[take..];
        }
        if data.is_empty() {
            return;
        }
        self.tail.extend_from_slice(data);
        if self.tail.len() > self.tail_limit {
            let excess = self.tail.len() - self.tail_limit;
            let dropped: Vec<u8> = self.tail.drain(..excess).collect();
            self.omitted_bytes += dropped.len();
            self.omitted_newlines += dropped.iter().filter(|&&byte| byte == b'\n').count();
            self.last_omitted_byte = dropped.last().copied();
        }
    }

    fn was_truncated(&self) -> bool {
        self.omitted_bytes > 0
    }

    fn render(&self) -> String {
        if self.omitted_bytes == 0 {
            let mut all = Vec::with_capacity(self.head.len() + self.tail.len());
            all.extend_from_slice(&self.head);
            all.extend_from_slice(&self.tail);
            return String::from_utf8_lossy(&all).into_owned();
        }
        let head = String::from_utf8_lossy(&self.head);
        let tail = String::from_utf8_lossy(&self.tail);
        let omitted_lines = self.omitted_newlines
            + usize::from(self.omitted_bytes > 0 && self.last_omitted_byte != Some(b'\n'));
        format!(
            "{head}\n... [{omitted_lines} lines / {} bytes omitted] ...\n{tail}",
            self.omitted_bytes
        )
    }
}

async fn drain_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    head_limit: usize,
    tail_limit: usize,
) -> BoundedCapture {
    let mut capture = BoundedCapture::new(head_limit, tail_limit);
    let mut buffer = [0u8; 8 * 1024];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => capture.push(&buffer[..read]),
            Err(_) => break,
        }
    }
    capture
}

#[cfg(unix)]
#[allow(unsafe_code)]
async fn kill_process_group(pid: Option<u32>, child: &mut Child) {
    if let Some(pid) = pid {
        // SAFETY: `pid` is the direct child we just spawned with
        // `process_group(0)`, so its process group ID equals its PID.
        let result = unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        if result != 0 {
            let _ = child.start_kill();
        }
    } else {
        let _ = child.start_kill();
    }
    let _ = child.wait().await;
}

#[cfg(not(unix))]
async fn kill_process_group(_pid: Option<u32>, child: &mut Child) {
    let _ = child.kill().await;
}

async fn finish_capture(
    out_handle: &mut tokio::task::JoinHandle<BoundedCapture>,
    err_handle: &mut tokio::task::JoinHandle<BoundedCapture>,
) -> (Option<BoundedCapture>, Option<BoundedCapture>) {
    let result = tokio::time::timeout(CAPTURE_DRAIN_GRACE, async {
        let out = (&mut *out_handle).await;
        let err = (&mut *err_handle).await;
        (out, err)
    })
    .await;

    match result {
        Ok((out, err)) => {
            if out.is_err() {
                out_handle.abort();
            }
            if err.is_err() {
                err_handle.abort();
            }
            (out.ok(), err.ok())
        }
        Err(_) => {
            out_handle.abort();
            err_handle.abort();
            (None, None)
        }
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "shell".to_string(),
            description: "Run a shell command inside the workspace root with a timeout, process-group cleanup, ANSI stripping, and bounded head+tail output.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command to execute inside workspace root."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": SHELL_MAX_TIMEOUT_SECS,
                        "default": SHELL_DEFAULT_TIMEOUT_SECS
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            mutates_state: true,
        }
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput, ToolError> {
        let args: ShellArgs = match serde_json::from_value(args) {
            Ok(args) => args,
            Err(error) => return error_output(format!("invalid arguments for shell: {error}")),
        };
        if args.command.trim().is_empty() {
            return error_output("command must not be empty");
        }
        let timeout_secs = args.timeout_secs.unwrap_or(SHELL_DEFAULT_TIMEOUT_SECS);
        if !(1..=SHELL_MAX_TIMEOUT_SECS).contains(&timeout_secs) {
            return error_output(format!(
                "timeout_secs must be between 1 and {SHELL_MAX_TIMEOUT_SECS}"
            ));
        }

        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(&args.command)
            .current_dir(self.sandbox.root())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command.spawn().map_err(|error| {
            ToolError::Execution(format!("failed to spawn shell: {}", error.kind()))
        })?;
        let pid = child.id();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ToolError::Execution("failed to capture shell stdout".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| ToolError::Execution("failed to capture shell stderr".to_string()))?;

        let mut out_handle = tokio::spawn(drain_stream(stdout, SHELL_HEAD_BYTES, SHELL_TAIL_BYTES));
        let mut err_handle = tokio::spawn(drain_stream(stderr, SHELL_HEAD_BYTES, SHELL_TAIL_BYTES));

        let timed_out;
        let status =
            match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await {
                Ok(result) => {
                    timed_out = false;
                    result.ok()
                }
                Err(_) => {
                    timed_out = true;
                    kill_process_group(pid, &mut child).await;
                    None
                }
            };

        let (out_capture, err_capture) = finish_capture(&mut out_handle, &mut err_handle).await;
        let out_capture =
            out_capture.unwrap_or_else(|| BoundedCapture::new(SHELL_HEAD_BYTES, SHELL_TAIL_BYTES));
        let err_capture =
            err_capture.unwrap_or_else(|| BoundedCapture::new(SHELL_HEAD_BYTES, SHELL_TAIL_BYTES));

        let capture_truncated = out_capture.was_truncated() || err_capture.was_truncated();
        let combined = format!("{}{}", out_capture.render(), err_capture.render());
        let stripped = strip_ansi(&combined);

        let (header, is_error) = if timed_out {
            ("[exit: timeout]".to_string(), true)
        } else {
            let code = match &status {
                Some(status) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        status
                            .code()
                            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
                    }
                    #[cfg(not(unix))]
                    {
                        status.code().unwrap_or(1)
                    }
                }
                None => 1,
            };
            let is_error = status
                .as_ref()
                .map(|status| !status.success())
                .unwrap_or(true);
            (format!("[exit: {code}]"), is_error)
        };

        let full = format!("{header}\n{stripped}");
        let (content, final_truncated) =
            truncate_head_tail(&full, SHELL_HEAD_BYTES, SHELL_TAIL_BYTES, SHELL_MAX_BYTES);

        Ok(ToolOutput {
            content,
            is_error,
            truncated: capture_truncated || final_truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, ShellTool) {
        let dir = tempfile::tempdir().expect("tempdir");
        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        (dir, ShellTool::new(sandbox))
    }

    async fn run(tool: &ShellTool, args: Value) -> ToolOutput {
        tool.execute(args).await.expect("execute succeeds")
    }

    #[tokio::test]
    async fn reports_success_and_nonzero_exit_codes() {
        let (_dir, tool) = setup();

        let ok = run(&tool, json!({"command": "printf hello"})).await;
        assert!(!ok.is_error);
        assert!(ok.content.starts_with("[exit: 0]\n"));
        assert!(ok.content.contains("hello"));

        let failed = run(&tool, json!({"command": "printf oops; exit 7"})).await;
        assert!(failed.is_error);
        assert!(failed.content.starts_with("[exit: 7]\n"));
        assert!(failed.content.contains("oops"));
    }

    #[tokio::test]
    async fn strips_ansi_escape_sequences() {
        let (_dir, tool) = setup();
        let out = run(
            &tool,
            json!({"command": r"printf '\033[31mred\033[0m plain'"}),
        )
        .await;
        assert!(!out.is_error);
        assert!(out.content.contains("red plain"));
        assert!(!out.content.contains('\u{1b}'));
    }

    #[tokio::test]
    async fn validates_empty_command_and_timeout_bounds() {
        let (_dir, tool) = setup();
        assert!(run(&tool, json!({"command": "   "})).await.is_error);
        assert!(
            run(&tool, json!({"command": "true", "timeout_secs": 0}))
                .await
                .is_error
        );
        assert!(
            run(&tool, json!({"command": "true", "timeout_secs": 301}))
                .await
                .is_error
        );
        assert!(
            run(&tool, json!({"command": "true", "unknown": true}))
                .await
                .is_error
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_child_and_grandchild_process_group() {
        let (dir, tool) = setup();
        let start = std::time::Instant::now();
        let out = run(
            &tool,
            json!({
                "command": "sleep 30 & echo $! > grandchild.pid; wait",
                "timeout_secs": 1
            }),
        )
        .await;
        let elapsed = start.elapsed();

        assert!(out.is_error);
        assert!(out.content.contains("[exit: timeout]"));
        assert!(elapsed < Duration::from_secs(5));

        let pid = std::fs::read_to_string(dir.path().join("grandchild.pid"))
            .expect("pid file written")
            .trim()
            .to_string();
        assert!(!pid.is_empty());

        let mut alive = true;
        for _ in 0..20 {
            let status = std::process::Command::new("kill")
                .arg("-0")
                .arg(&pid)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("run kill -0");
            if !status.success() {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!alive, "grandchild process {pid} survived timeout");
    }

    #[tokio::test]
    async fn keeps_head_and_failure_tail_under_16_kib() {
        let (_dir, tool) = setup();
        let out = run(
            &tool,
            json!({
                "command": "i=0; while [ $i -lt 4000 ]; do echo \"line-$i\"; i=$((i+1)); done; echo FINAL_FAILURE_TAIL"
            }),
        )
        .await;
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.len() <= SHELL_MAX_BYTES);
        assert!(out.content.starts_with("[exit: 0]\n"));
        assert!(out.content.contains("line-0"));
        assert!(out.content.contains("FINAL_FAILURE_TAIL"));
        assert!(out.content.contains("bytes omitted"));
    }

    #[tokio::test]
    async fn runs_with_workspace_root_as_cwd() {
        let (_dir, tool) = setup();
        let out = run(&tool, json!({"command": "pwd"})).await;
        assert!(!out.is_error);
        let body = out.content.strip_prefix("[exit: 0]\n").unwrap();
        assert_eq!(body.trim(), tool.sandbox.root().to_string_lossy());
    }
}
