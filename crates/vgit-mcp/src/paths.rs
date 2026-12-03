use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Canonical repository root used to enforce that every MCP file operation is
/// contained inside the target repository.
#[derive(Clone, Debug)]
pub(crate) struct SafeRoot {
    root: PathBuf,
}

impl SafeRoot {
    pub(crate) fn new(path: impl AsRef<Path>) -> Result<Self> {
        let root = fs::canonicalize(path.as_ref()).with_context(|| {
            format!(
                "could not resolve repository path {}",
                path.as_ref().display()
            )
        })?;
        if !root.is_dir() {
            bail!("repository path {} is not a directory", root.display());
        }
        Ok(Self { root })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn resolve_user_path(&self, raw: &str, must_exist: bool) -> Result<PathBuf> {
        if raw.trim().is_empty() {
            bail!("file path must not be empty");
        }
        self.resolve(Path::new(raw), must_exist)
    }

    pub(crate) fn resolve(&self, path: &Path, must_exist: bool) -> Result<PathBuf> {
        if path.as_os_str().is_empty() {
            bail!("file path must not be empty");
        }
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            bail!("path traversal rejected: parent-directory segments are not allowed");
        }

        let joined = if path.is_absolute() {
            lexical_normalize(path)
        } else {
            lexical_normalize(&self.root.join(path))
        };
        if !joined.starts_with(&self.root) {
            bail!("path {} is outside the repository sandbox", path.display());
        }

        let resolved = canonicalize_allow_missing(&joined)?;
        if !resolved.starts_with(&self.root) {
            bail!(
                "path {} escapes the repository sandbox through a symbolic link",
                path.display()
            );
        }
        if resolved == self.root {
            bail!("expected a file path, not the repository root");
        }
        if must_exist {
            if !resolved.exists() {
                bail!("file {} does not exist", resolved.display());
            }
            if !resolved.is_file() {
                bail!("path {} is not a regular file", resolved.display());
            }
        } else if resolved.exists() && !resolved.is_file() {
            bail!("path {} is not a regular file", resolved.display());
        }
        Ok(resolved)
    }

    pub(crate) fn relative_display(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    pub(crate) fn ensure_parent(&self, path: &Path) -> Result<()> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create directory {}", parent.display()))?;
        let canonical = fs::canonicalize(parent)
            .with_context(|| format!("could not resolve directory {}", parent.display()))?;
        if !canonical.starts_with(&self.root) {
            bail!(
                "output path {} escapes the repository sandbox",
                path.display()
            );
        }
        Ok(())
    }
}

fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf> {
    let mut missing: Vec<OsString> = Vec::new();
    let mut current = path;
    while !current.exists() {
        let name = current
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("path {} has no existing ancestor", path.display()))?;
        missing.push(name.to_os_string());
        current = current
            .parent()
            .ok_or_else(|| anyhow::anyhow!("path {} has no existing ancestor", path.display()))?;
    }

    let mut resolved = fs::canonicalize(current)
        .with_context(|| format!("could not resolve {}", current.display()))?;
    for name in missing.iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !output.pop() {
                    output.push(component);
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                output.push(component);
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_parent_segments_and_outside_absolute_paths() {
        let directory = tempfile::tempdir().unwrap();
        let root = SafeRoot::new(directory.path()).unwrap();
        assert!(root.resolve_user_path("../escape.svg", false).is_err());
        assert!(
            root.resolve_user_path("nested/../../escape.svg", false)
                .is_err()
        );
        assert!(root.resolve_user_path("/tmp/outside.svg", false).is_err());
        assert!(root.resolve_user_path("inside.svg", false).is_ok());
    }
}
