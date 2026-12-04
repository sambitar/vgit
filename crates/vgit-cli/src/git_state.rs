use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use vgit_core::{Conflict, MergeResult, ResolutionChoice, merge};
use vgit_mcp::repo::{Format, StoredResolution};

use crate::git::{self, GitRepo};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GitMergeState {
    #[serde(default = "state_version")]
    version: u32,
    #[serde(default)]
    files: BTreeMap<PathBuf, GitFileState>,
}

fn state_version() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GitFileState {
    format: Format,
    base_document: String,
    ours_document: String,
    theirs_document: String,
    #[serde(default)]
    resolutions: Vec<StoredResolution>,
}

impl GitMergeState {
    fn path(repo: &GitRepo) -> PathBuf {
        repo.git_dir.join("vgit").join("merge-state.json")
    }

    fn empty() -> Self {
        Self {
            version: state_version(),
            files: BTreeMap::new(),
        }
    }
}

pub(crate) struct GitResolveOutcome {
    pub(crate) path: PathBuf,
    pub(crate) remaining: usize,
}

struct GitStateLock {
    file: File,
}

impl Drop for GitStateLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

fn lock(repo: &GitRepo) -> Result<GitStateLock> {
    let dir = repo.git_dir.join("vgit");
    fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
    let path = dir.join("lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("could not open {}", path.display()))?;
    file.lock_exclusive()
        .with_context(|| format!("could not lock {}", path.display()))?;
    Ok(GitStateLock { file })
}

pub(crate) fn has_pending() -> Result<bool> {
    let Some(repo) = git::discover_repo()? else {
        return Ok(false);
    };
    let path = GitMergeState::path(&repo);
    if !path.is_file() {
        return Ok(false);
    }
    Ok(!load(&repo)?.files.is_empty())
}

pub(crate) fn print_status() -> Result<()> {
    let Some(repo) = git::discover_repo()? else {
        println!("No structured Git merge conflicts recorded.");
        return Ok(());
    };
    let state = load(&repo)?;
    let views = conflict_views(&state)?;
    if views.is_empty() {
        println!("No structured Git merge conflicts recorded.");
        return Ok(());
    }
    println!(
        "Git merge conflicts: {} file{}, {} conflict{}",
        state.files.len(),
        if state.files.len() == 1 { "" } else { "s" },
        views.len(),
        if views.len() == 1 { "" } else { "s" }
    );
    for (index, view) in views.iter().enumerate() {
        println!(
            "  [{index}] {} — node \"{}\" field \"{}\"",
            view.path.display(),
            view.conflict.node_id,
            view.conflict.field
        );
        println!("      base:   {}", prop_text(view.conflict.base.as_ref()));
        println!("      ours:   {}", prop_text(view.conflict.ours.as_ref()));
        println!("      theirs: {}", prop_text(view.conflict.theirs.as_ref()));
    }
    println!("Resolve with `vgit resolve <index> --ours|--theirs`, then stage with Git.");
    Ok(())
}

pub(crate) fn print_pending_conflicts() -> Result<()> {
    let Some(repo) = git::discover_repo()? else {
        return Ok(());
    };
    let state = load(&repo)?;
    for (index, view) in conflict_views(&state)?.iter().enumerate() {
        println!(
            "  [{index}] {} — node \"{}\" field \"{}\"",
            view.path.display(),
            view.conflict.node_id,
            view.conflict.field
        );
    }
    Ok(())
}

pub(crate) fn record_conflict(
    ours: &Path,
    format: Format,
    base_document: &str,
    ours_document: &str,
    theirs_document: &str,
) -> Result<Vec<usize>> {
    let Some(repo) = git::discover_repo()? else {
        // The driver also works when invoked manually outside a Git work tree.
        return Ok(Vec::new());
    };
    let relative = repo.relative_path(ours)?;
    let _lock = lock(&repo)?;
    let mut state = load(&repo)?;
    state.files.insert(
        relative.clone(),
        GitFileState {
            format,
            base_document: base_document.to_owned(),
            ours_document: ours_document.to_owned(),
            theirs_document: theirs_document.to_owned(),
            resolutions: Vec::new(),
        },
    );
    save(&repo, &state)?;
    let indexes = conflict_views(&state)?
        .iter()
        .enumerate()
        .filter_map(|(index, view)| (view.path == relative).then_some(index))
        .collect();
    Ok(indexes)
}

pub(crate) fn clear_conflict(ours: &Path) -> Result<()> {
    let Some(repo) = git::discover_repo()? else {
        return Ok(());
    };
    let relative = repo.relative_path(ours)?;
    let _lock = lock(&repo)?;
    let mut state = load(&repo)?;
    if state.files.remove(&relative).is_some() {
        save(&repo, &state)?;
    }
    Ok(())
}

pub(crate) fn resolve(index: usize, ours: bool) -> Result<GitResolveOutcome> {
    let repo = git::discover_repo()?
        .ok_or_else(|| anyhow!("vgit resolve is not running inside a Git work tree"))?;
    let _lock = lock(&repo)?;
    let mut state = load(&repo)?;
    let views = conflict_views(&state)?;
    let Some(view) = views.get(index).cloned() else {
        bail!(
            "conflict index {index} is out of range ({} unresolved)",
            views.len()
        );
    };

    let file_state = state
        .files
        .get_mut(&view.path)
        .ok_or_else(|| anyhow!("conflict file disappeared from Git merge state"))?;
    file_state.resolutions.push(StoredResolution {
        path: None,
        node_id: Some(view.conflict.node_id.clone()),
        field: view.conflict.field.clone(),
        choice: if ours {
            ResolutionChoice::Ours
        } else {
            ResolutionChoice::Theirs
        },
    });

    let result = merge_file_state(file_state, &view.path)?;
    let merged = file_state.format.serialize(&result.graph)?;
    let working_path = repo.working_path(&view.path)?;
    write_atomic(&working_path, &merged)?;

    if result.conflicts.is_empty() {
        state.files.remove(&view.path);
    }
    save(&repo, &state)?;
    let remaining = conflict_views(&state)?.len();
    Ok(GitResolveOutcome {
        path: view.path,
        remaining,
    })
}

#[derive(Clone)]
struct ConflictView {
    path: PathBuf,
    conflict: Conflict,
}

fn conflict_views(state: &GitMergeState) -> Result<Vec<ConflictView>> {
    let mut views = Vec::new();
    for (path, file_state) in &state.files {
        let result = merge_file_state(file_state, path)?;
        for conflict in result.conflicts {
            views.push(ConflictView {
                path: path.clone(),
                conflict,
            });
        }
    }
    Ok(views)
}

fn merge_file_state(file_state: &GitFileState, path: &Path) -> Result<MergeResult> {
    let base = file_state
        .format
        .parse(file_state.base_document.as_bytes(), path)?;
    let ours = file_state
        .format
        .parse(file_state.ours_document.as_bytes(), path)?;
    let theirs = file_state
        .format
        .parse(file_state.theirs_document.as_bytes(), path)?;
    let mut result = merge(&base, &ours, &theirs)?;
    for resolution in &file_state.resolutions {
        let Some(node_id) = resolution.node_id.as_ref() else {
            continue;
        };
        let Some(index) = result.conflicts.iter().position(|conflict| {
            &conflict.node_id == node_id && conflict.field == resolution.field
        }) else {
            continue;
        };
        result.resolve_conflict(index, resolution.choice.clone())?;
    }
    Ok(result)
}

fn load(repo: &GitRepo) -> Result<GitMergeState> {
    let path = GitMergeState::path(repo);
    if !path.is_file() {
        return Ok(GitMergeState::empty());
    }
    let bytes = fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
    let state: GitMergeState = serde_json::from_slice(&bytes)
        .with_context(|| format!("could not parse {}", path.display()))?;
    for path in state.files.keys() {
        if path.as_os_str().is_empty()
            || path.is_absolute()
            || path.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir
                        | Component::RootDir
                        | Component::Prefix(_)
                        | Component::CurDir
                )
            })
        {
            bail!("invalid path in Git merge state");
        }
    }
    Ok(state)
}

fn save(repo: &GitRepo, state: &GitMergeState) -> Result<()> {
    let path = GitMergeState::path(repo);
    if state.files.is_empty() {
        match fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("could not remove Git merge state"),
        }
    }
    let bytes = serde_json::to_vec_pretty(state)?;
    write_atomic(&path, &bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".tmp-{}-{counter}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .with_context(|| format!("could not create {}", temp.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("could not write {}", temp.display()))?;
    file.sync_all().ok();
    drop(file);
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error).with_context(|| format!("could not replace {}", path.display()));
    }
    Ok(())
}

fn prop_text(value: Option<&vgit_core::PropValue>) -> String {
    match value {
        None => "<absent>".to_owned(),
        Some(vgit_core::PropValue::Null) => "null".to_owned(),
        Some(vgit_core::PropValue::Bool(value)) => value.to_string(),
        Some(vgit_core::PropValue::Number(value)) => {
            if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
                format!("{}", *value as i64)
            } else {
                format!("{value}")
            }
        }
        Some(vgit_core::PropValue::String(value)) | Some(vgit_core::PropValue::Color(value)) => {
            format!("\"{value}\"")
        }
        Some(vgit_core::PropValue::List(values)) => format!("{} items", values.len()),
        Some(vgit_core::PropValue::Map(values)) => format!("{} keys", values.len()),
    }
}
