use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

const DRIVER_NAME: &str = "vgit semantic merge driver";
const DRIVER_COMMAND: &str = "vgit git-merge-driver %O %A %B";
const GITATTRIBUTES_LINES: &[&str] = &["*.svg merge=vgit", "*.tokens.json merge=vgit"];

#[derive(Clone, Debug)]
pub(crate) struct GitRepo {
    pub(crate) root: PathBuf,
    pub(crate) git_dir: PathBuf,
}

impl GitRepo {
    pub(crate) fn relative_path(&self, path: &Path) -> Result<PathBuf> {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        let canonical = fs::canonicalize(&absolute)
            .with_context(|| format!("could not resolve {}", absolute.display()))?;
        canonical
            .strip_prefix(&self.root)
            .map(Path::to_path_buf)
            .map_err(|_| anyhow!("{} is outside the Git work tree", path.display()))
    }

    pub(crate) fn working_path(&self, relative: &Path) -> Result<PathBuf> {
        if relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            bail!("invalid Git conflict path {}", relative.display());
        }
        let path = self.root.join(relative);
        if path.exists() {
            let canonical = fs::canonicalize(&path)?;
            if !canonical.starts_with(&self.root) {
                bail!("Git conflict path escapes the work tree");
            }
            Ok(canonical)
        } else {
            Ok(path)
        }
    }
}

pub(crate) fn discover_repo() -> Result<Option<GitRepo>> {
    let root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output();
    let Ok(root) = root else {
        return Ok(None);
    };
    if !root.status.success() {
        return Ok(None);
    }
    let git_dir = Command::new("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .context("could not run git rev-parse --absolute-git-dir")?;
    if !git_dir.status.success() {
        bail!(
            "could not resolve the Git directory: {}",
            String::from_utf8_lossy(&git_dir.stderr).trim()
        );
    }
    let root = PathBuf::from(
        String::from_utf8(root.stdout)
            .context("git returned a non-UTF-8 repository path")?
            .trim(),
    );
    let git_dir = PathBuf::from(
        String::from_utf8(git_dir.stdout)
            .context("git returned a non-UTF-8 Git directory path")?
            .trim(),
    );
    Ok(Some(GitRepo {
        root: fs::canonicalize(root).context("could not resolve Git work tree")?,
        git_dir: fs::canonicalize(git_dir).context("could not resolve Git directory")?,
    }))
}

pub(crate) fn repo_root() -> Result<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("could not run git; is Git installed?")?;
    if !output.status.success() {
        bail!(
            "not inside a Git work tree: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let path = String::from_utf8(output.stdout)
        .context("git returned a non-UTF-8 repository path")?
        .trim()
        .to_owned();
    if path.is_empty() {
        bail!("git returned an empty repository root");
    }
    Ok(PathBuf::from(path))
}

pub(crate) fn read_blob(rev: &str, path: &Path) -> Result<Vec<u8>> {
    if rev.is_empty() || rev.starts_with('-') {
        bail!("invalid Git revision {rev:?}");
    }
    let root = repo_root()?;
    let repo_path = repo_relative_path(&root, path)?;
    let spec = format!("{rev}:{repo_path}");
    let output = Command::new("git")
        .args(["cat-file", "blob", &spec])
        .output()
        .context("could not run git cat-file")?;
    if !output.status.success() {
        bail!(
            "could not read {spec}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

fn canonicalize_or_lexical(path: &Path) -> PathBuf {
    let normalized = lexical_normalize(path);
    if let Ok(canonical) = fs::canonicalize(&normalized) {
        return canonical;
    }
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = normalized.as_path();
    while !cursor.exists() {
        let Some(name) = cursor.file_name() else {
            return normalized;
        };
        missing.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return normalized;
        };
        cursor = parent;
    }
    let mut resolved = fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for part in missing.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

pub(crate) fn repo_relative_path(root: &Path, path: &Path) -> Result<String> {
    let cwd = std::env::current_dir().context("could not read current directory")?;
    let absolute = if path.is_absolute() {
        canonicalize_or_lexical(path)
    } else {
        canonicalize_or_lexical(&cwd.join(path))
    };
    let root = canonicalize_or_lexical(root);
    let relative = absolute.strip_prefix(&root).map_err(|_| {
        anyhow!(
            "{} is outside the Git repository {}",
            path.display(),
            root.display()
        )
    })?;
    let parts: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().replace('\\', "/")),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        bail!("expected a file path, not the repository root");
    }
    Ok(parts.join("/"))
}

pub(crate) fn install_driver() -> Result<PathBuf> {
    install_driver_at(&repo_root()?)
}

pub(crate) fn install_driver_at(repo: &Path) -> Result<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("could not run git; is Git installed?")?;
    if !output.status.success() {
        bail!(
            "{} is not inside a Git work tree: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let root = PathBuf::from(
        String::from_utf8(output.stdout)
            .context("git returned a non-UTF-8 repository path")?
            .trim(),
    );

    run_git_config(&root, "merge.vgit.name", DRIVER_NAME)?;
    run_git_config(&root, "merge.vgit.driver", DRIVER_COMMAND)?;
    append_gitattributes(&root)?;
    Ok(root)
}

pub(crate) fn clone_repo(url: &str, directory: Option<&Path>) -> Result<PathBuf> {
    if url.is_empty() || url.starts_with('-') {
        bail!("invalid Git URL {url:?}");
    }
    let target = match directory {
        Some(directory) => directory.to_path_buf(),
        None => {
            let name = clone_directory_name(url)?;
            PathBuf::from(name)
        }
    };
    if target.exists() {
        let empty_directory = target.is_dir()
            && fs::read_dir(&target)
                .with_context(|| format!("could not inspect {}", target.display()))?
                .next()
                .is_none();
        if !empty_directory {
            bail!(
                "destination {} already exists and is not empty",
                target.display()
            );
        }
    }

    let output = Command::new("git")
        .args(["clone", "--", url])
        .arg(&target)
        .output()
        .context("could not run git clone")?;
    if !output.status.success() {
        bail!(
            "git clone failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    install_driver_at(&target).with_context(|| {
        format!(
            "cloned into {}, but could not configure the semantic merge driver",
            target.display()
        )
    })?;
    Ok(target)
}

pub(crate) fn clone_directory_name(url: &str) -> Result<String> {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .ok_or_else(|| anyhow!("cannot derive a destination from {url:?}; pass a directory"))?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    if name.is_empty() || name == "." || name == ".." {
        bail!("cannot derive a destination from {url:?}; pass a directory");
    }
    Ok(name.to_owned())
}

fn run_git_config(repo: &Path, key: &str, value: &str) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["config", "--local", key, value])
        .output()
        .context("could not run git config")?;
    if !output.status.success() {
        bail!(
            "could not set {key}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn append_gitattributes(repo: &Path) -> Result<()> {
    let path = repo.join(".gitattributes");
    let mut contents = if path.is_file() {
        fs::read_to_string(&path).with_context(|| format!("could not read {}", path.display()))?
    } else {
        String::new()
    };

    let mut changed = false;
    for line in GITATTRIBUTES_LINES {
        if !contents.lines().any(|existing| existing.trim() == *line) {
            if !contents.is_empty() && !contents.ends_with('\n') {
                contents.push('\n');
            }
            contents.push_str(line);
            contents.push('\n');
            changed = true;
        }
    }

    if changed || !path.exists() {
        fs::write(&path, contents)
            .with_context(|| format!("could not write {}", path.display()))?;
    }
    Ok(())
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
    fn derives_clone_directory_from_common_urls() {
        assert_eq!(
            clone_directory_name("https://example.com/team/scenes.git").unwrap(),
            "scenes"
        );
        assert_eq!(
            clone_directory_name("git@example.com:team/scenes.git").unwrap(),
            "scenes"
        );
        assert_eq!(
            clone_directory_name("/tmp/local-repo/").unwrap(),
            "local-repo"
        );
    }
}
