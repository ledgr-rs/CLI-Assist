//! Workspace path canonicalization and confinement.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use harness_core::ToolError;

/// Confines all tool path resolution to a canonicalized workspace root.
#[derive(Debug, Clone)]
pub struct WorkspaceSandbox {
    root: PathBuf,
}

impl WorkspaceSandbox {
    /// Canonicalizes and validates the workspace root directory.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        let root = root.as_ref();
        let canonical = fs::canonicalize(root).map_err(|error| {
            ToolError::Io(format!(
                "cannot open workspace root '{}': {:?}",
                root.display(),
                error.kind()
            ))
        })?;
        if !canonical.is_dir() {
            return Err(ToolError::InvalidArguments(format!(
                "workspace root '{}' is not a directory",
                root.display()
            )));
        }
        Ok(Self { root: canonical })
    }

    /// Canonical workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves an existing path inside the workspace.
    ///
    /// Rejects empty paths, `..` components, and canonical targets (including
    /// symlink targets) outside the workspace root.
    pub fn resolve_existing(&self, raw_path: &str) -> Result<PathBuf, ToolError> {
        self.validate_raw_path(raw_path)?;
        let raw = Path::new(raw_path);
        let candidate = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.root.join(raw)
        };
        let resolved = fs::canonicalize(&candidate)
            .map_err(|error| map_resolve_error(raw_path, error.kind()))?;
        if !resolved.starts_with(&self.root) {
            return Err(ToolError::PathOutsideWorkspace(format!(
                "path '{raw_path}' resolves outside workspace root"
            )));
        }
        Ok(resolved)
    }

    /// Resolves a path for creation or editing inside the workspace.
    ///
    /// If the target exists (including as a symlink), this delegates to
    /// [`Self::resolve_existing`]. Otherwise it canonicalizes the nearest
    /// existing ancestor directory, verifies containment, and appends the
    /// non-existent tail.
    pub fn resolve_for_write(&self, raw_path: &str) -> Result<PathBuf, ToolError> {
        self.validate_raw_path(raw_path)?;
        let raw = Path::new(raw_path);
        let candidate = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.root.join(raw)
        };

        if fs::symlink_metadata(&candidate).is_ok() {
            return self.resolve_existing(raw_path);
        }

        let mut missing_parts = Vec::new();
        let mut ancestor = candidate;
        loop {
            if fs::symlink_metadata(&ancestor).is_ok() {
                break;
            }
            let Some(name) = ancestor.file_name().map(|name| name.to_os_string()) else {
                return Err(ToolError::Io(format!(
                    "cannot resolve an ancestor for path '{raw_path}'"
                )));
            };
            missing_parts.push(name);
            if !ancestor.pop() {
                return Err(ToolError::Io(format!(
                    "cannot resolve an ancestor for path '{raw_path}'"
                )));
            }
        }

        let canonical_ancestor = fs::canonicalize(&ancestor)
            .map_err(|error| map_resolve_error(&ancestor.to_string_lossy(), error.kind()))?;
        if !canonical_ancestor.starts_with(&self.root) {
            return Err(ToolError::PathOutsideWorkspace(format!(
                "path '{raw_path}' resolves outside workspace root"
            )));
        }
        if !canonical_ancestor.is_dir() {
            return Err(ToolError::InvalidArguments(format!(
                "parent of path '{raw_path}' is not a directory"
            )));
        }

        let mut resolved = canonical_ancestor;
        for part in missing_parts.into_iter().rev() {
            if Path::new(&part)
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
            {
                return Err(ToolError::PathOutsideWorkspace(format!(
                    "path '{raw_path}' contains an invalid path component"
                )));
            }
            resolved.push(part);
        }
        Ok(resolved)
    }

    /// Formats a canonical path as a workspace-relative slash-separated string.
    pub fn relative_display(&self, abs_path: &Path) -> String {
        let relative = abs_path.strip_prefix(&self.root).unwrap_or(abs_path);
        let display = relative.to_string_lossy().replace('\\', "/");
        if display.is_empty() {
            ".".to_string()
        } else {
            display
        }
    }

    fn validate_raw_path(&self, raw_path: &str) -> Result<(), ToolError> {
        if raw_path.trim().is_empty() {
            return Err(ToolError::InvalidArguments(
                "path must not be empty".to_string(),
            ));
        }
        if Path::new(raw_path)
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(ToolError::PathOutsideWorkspace(format!(
                "path '{raw_path}' contains '..' traversal"
            )));
        }
        Ok(())
    }
}

fn map_resolve_error(raw_path: &str, kind: ErrorKind) -> ToolError {
    if kind == ErrorKind::NotFound {
        ToolError::NotFound(format!("path '{raw_path}' does not exist"))
    } else {
        ToolError::Io(format!("cannot resolve path '{raw_path}': {kind:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> (tempfile::TempDir, WorkspaceSandbox) {
        let dir = tempfile::tempdir().expect("tempdir");
        let sandbox = WorkspaceSandbox::new(dir.path()).expect("sandbox");
        (dir, sandbox)
    }

    #[test]
    fn resolves_relative_and_nested_paths() {
        let (dir, sandbox) = workspace();
        std::fs::create_dir_all(dir.path().join("nested/deep")).unwrap();
        std::fs::write(dir.path().join("nested/deep/file.txt"), "ok").unwrap();

        let resolved = sandbox
            .resolve_existing("nested/deep/file.txt")
            .expect("existing nested path");
        assert_eq!(resolved, sandbox.root().join("nested/deep/file.txt"));
        assert_eq!(sandbox.relative_display(&resolved), "nested/deep/file.txt");
    }

    #[test]
    fn rejects_parent_traversal_and_absolute_escape() {
        let (_dir, sandbox) = workspace();

        let err = sandbox.resolve_existing("../outside.txt").unwrap_err();
        assert!(matches!(err, ToolError::PathOutsideWorkspace(_)));

        let abs_err =
            sandbox.resolve_existing(&format!("{}/../outside.txt", sandbox.root().display()));
        assert!(matches!(abs_err, Err(ToolError::PathOutsideWorkspace(_))));
    }

    #[test]
    fn rejects_absolute_path_outside_root() {
        let (dir, sandbox) = workspace();
        let outside_dir = tempfile::tempdir().expect("outside tempdir");
        let outside_file = outside_dir.path().join("secret.txt");
        std::fs::write(&outside_file, "secret").unwrap();

        let err = sandbox
            .resolve_existing(outside_file.to_str().unwrap())
            .unwrap_err();
        assert!(matches!(err, ToolError::PathOutsideWorkspace(_)));

        let write_err = sandbox
            .resolve_for_write(outside_dir.path().join("new.txt").to_str().unwrap())
            .unwrap_err();
        assert!(matches!(write_err, ToolError::PathOutsideWorkspace(_)));
        let _ = dir;
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_pointing_outside_root() {
        use std::os::unix::fs::symlink;

        let (dir, sandbox) = workspace();
        let outside_dir = tempfile::tempdir().expect("outside tempdir");
        let outside_file = outside_dir.path().join("secret.txt");
        std::fs::write(&outside_file, "secret").unwrap();

        let symlink_file = dir.path().join("link.txt");
        symlink(&outside_file, &symlink_file).unwrap();
        let err = sandbox.resolve_existing("link.txt").unwrap_err();
        assert!(matches!(err, ToolError::PathOutsideWorkspace(_)));

        let symlink_dir = dir.path().join("linked-dir");
        symlink(outside_dir.path(), &symlink_dir).unwrap();
        let write_err = sandbox.resolve_for_write("linked-dir/new.txt").unwrap_err();
        assert!(matches!(write_err, ToolError::PathOutsideWorkspace(_)));
    }

    #[test]
    fn resolves_nonexistent_nested_file_inside_root() {
        let (_dir, sandbox) = workspace();
        let resolved = sandbox
            .resolve_for_write("new-dir/nested/file.txt")
            .expect("should resolve creation path");
        assert_eq!(resolved, sandbox.root().join("new-dir/nested/file.txt"));
        assert_eq!(
            sandbox.relative_display(&resolved),
            "new-dir/nested/file.txt"
        );
    }

    #[test]
    fn rejects_nonexistent_path_with_escaping_ancestor() {
        let (dir, sandbox) = workspace();
        let outside_dir = tempfile::tempdir().expect("outside tempdir");
        // Even via a symlinked ancestor, creation must be rejected.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside_dir.path(), dir.path().join("escape")).unwrap();
            let err = sandbox.resolve_for_write("escape/new.txt").unwrap_err();
            assert!(matches!(err, ToolError::PathOutsideWorkspace(_)));
        }
        let escape_dotdot = sandbox
            .resolve_for_write("a/../../outside.txt")
            .unwrap_err();
        assert!(matches!(escape_dotdot, ToolError::PathOutsideWorkspace(_)));
    }

    #[test]
    fn rejects_empty_path_and_missing_path_cleanly() {
        let (_dir, sandbox) = workspace();
        assert!(matches!(
            sandbox.resolve_existing("").unwrap_err(),
            ToolError::InvalidArguments(_)
        ));
        assert!(matches!(
            sandbox.resolve_existing("missing.txt").unwrap_err(),
            ToolError::NotFound(_)
        ));
    }
}
