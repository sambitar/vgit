//! Shared repository, format, and merge-state layer used by the CLI and MCP server.
//!
//! Keeping this in one place guarantees that both surfaces read and write the
//! same `.vgit/config.json`, manifests, merge state, and semantic snapshots.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use vgit_adapters::{JsonTokensAdapter, SvgAdapter};
use vgit_core::{
    Author, BlobHash, Conflict, Manifest, NodeId, PropValue, RepoLock, ResolutionChoice,
    SceneAdapter, SceneGraph, SnapshotHash, Store, diff, merge,
};

pub const CONFIG_FILE: &str = "config.json";
pub const MERGE_STATE_FILE: &str = "merge-state.json";
pub const SWITCH_TXN_FILE: &str = "switch-txn.json";
pub const DEFAULT_BRANCH: &str = "main";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    Svg,
    Tokens,
}

impl Format {
    pub fn id(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Tokens => "json-tokens",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".svg") {
            Some(Self::Svg)
        } else if name.ends_with(".json") || name.ends_with(".tokens") {
            Some(Self::Tokens)
        } else {
            None
        }
    }

    pub fn for_graph(graph: &SceneGraph) -> Self {
        if graph.root_node().kind == "svg" {
            Self::Svg
        } else {
            Self::Tokens
        }
    }

    pub fn detect(path: &Path, bytes: &[u8]) -> Result<Self> {
        if let Some(format) = Self::from_path(path) {
            return Ok(format);
        }
        let text = std::str::from_utf8(bytes)
            .context("document is not valid UTF-8 and has no recognized extension")?;
        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        if trimmed.starts_with('<') {
            return Ok(Self::Svg);
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            return Ok(Self::Tokens);
        }
        bail!(
            "cannot detect format for {}; use an .svg, .json, or .tokens extension",
            path.display()
        )
    }

    pub fn parse(self, bytes: &[u8], path: &Path) -> Result<SceneGraph> {
        match self {
            Self::Svg => SvgAdapter::new()
                .parse(bytes)
                .with_context(|| format!("could not parse SVG {}", path.display())),
            Self::Tokens => JsonTokensAdapter::new()
                .parse(bytes)
                .with_context(|| format!("could not parse JSON tokens {}", path.display())),
        }
    }

    pub fn serialize(self, graph: &SceneGraph) -> Result<Vec<u8>> {
        match self {
            Self::Svg => SvgAdapter::new()
                .serialize(graph)
                .context("could not serialize SVG"),
            Self::Tokens => JsonTokensAdapter::new()
                .serialize(graph)
                .context("could not serialize JSON tokens"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_branch")]
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_format: Option<Format>,
    #[serde(default)]
    pub tracked_files: BTreeMap<PathBuf, Format>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            head: default_branch(),
            tracked_file: None,
            tracked_format: None,
            tracked_files: BTreeMap::new(),
        }
    }
}

impl Config {
    fn normalize(&mut self) {
        if self.tracked_files.is_empty() {
            if let Some(path) = self.tracked_file.clone() {
                let format = self
                    .tracked_format
                    .or_else(|| Format::from_path(&path))
                    .unwrap_or(Format::Tokens);
                self.tracked_files.insert(path, format);
            }
        }
        self.sync_legacy();
    }

    fn sync_legacy(&mut self) {
        if let Some((path, format)) = self.tracked_files.iter().next() {
            self.tracked_file = Some(path.clone());
            self.tracked_format = Some(*format);
        } else {
            self.tracked_file = None;
            self.tracked_format = None;
        }
    }
}

fn default_branch() -> String {
    DEFAULT_BRANCH.to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredResolution {
    /// File path for multi-file merge state. Legacy single-file states omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Node-level resolution. `None` denotes a whole-file conflict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    pub field: String,
    pub choice: ResolutionChoice,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MergeState {
    pub branch: String,
    pub target_branch: String,
    pub base_commit: BlobHash,
    pub ours_commit: BlobHash,
    pub theirs_commit: BlobHash,
    /// Legacy single-file state. New multi-file states omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_file: Option<PathBuf>,
    pub message: String,
    pub author: Author,
    #[serde(default)]
    pub resolutions: Vec<StoredResolution>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileConflict {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    pub field: String,
    pub base: Option<PropValue>,
    pub ours: Option<PropValue>,
    pub theirs: Option<PropValue>,
}

impl FileConflict {
    pub fn from_node(path: PathBuf, conflict: Conflict) -> Self {
        Self {
            path,
            node_id: Some(conflict.node_id),
            field: conflict.field,
            base: conflict.base,
            ours: conflict.ours,
            theirs: conflict.theirs,
        }
    }

    pub fn file(
        path: PathBuf,
        base: Option<SnapshotHash>,
        ours: Option<SnapshotHash>,
        theirs: Option<SnapshotHash>,
    ) -> Self {
        Self {
            path,
            node_id: None,
            field: "file:content".to_owned(),
            base: snapshot_value(base),
            ours: snapshot_value(ours),
            theirs: snapshot_value(theirs),
        }
    }
}

fn snapshot_value(hash: Option<SnapshotHash>) -> Option<PropValue> {
    hash.map(|hash| PropValue::String(hash.to_hex()))
}

#[derive(Clone, Debug)]
pub struct MergeComputation {
    /// Valid merged graphs for every file that will be present after the merge.
    pub files: BTreeMap<PathBuf, SceneGraph>,
    /// Unresolved node and file-level conflicts, deterministically ordered.
    pub conflicts: Vec<FileConflict>,
}

#[derive(Clone, Debug)]
pub struct SwitchOutcome {
    pub commit: BlobHash,
    pub restored: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SwitchTxn {
    version: u32,
    target_branch: String,
    target_commit: BlobHash,
    files: BTreeMap<PathBuf, SnapshotHash>,
    files_to_delete: Vec<PathBuf>,
}

impl SwitchTxn {
    const VERSION: u32 = 1;

    fn new(
        target_branch: String,
        target_commit: BlobHash,
        files: BTreeMap<PathBuf, SnapshotHash>,
        files_to_delete: Vec<PathBuf>,
    ) -> Self {
        Self {
            version: Self::VERSION,
            target_branch,
            target_commit,
            files,
            files_to_delete,
        }
    }
}

pub struct Repo {
    pub root: PathBuf,
    pub store: Store,
    pub config: Config,
}

impl Repo {
    pub fn init() -> Result<Self> {
        let root = std::env::current_dir().context("could not read current directory")?;
        Self::init_at(root)
    }

    pub fn init_at(root: PathBuf) -> Result<Self> {
        let root = canonicalize_root(root)?;
        let store = Store::init(&root)
            .with_context(|| format!("could not initialize {}", root.join(".vgit").display()))?;
        let config_path = root.join(".vgit").join(CONFIG_FILE);
        let mut config: Config = if config_path.is_file() {
            read_json(&config_path)?
        } else {
            Config::default()
        };
        config.normalize();
        let mut repo = Self {
            root,
            store,
            config,
        };
        repo.normalize_config_paths()?;
        repo.save_config()?;
        Ok(repo)
    }

    pub fn open() -> Result<Self> {
        let root = std::env::current_dir().context("could not read current directory")?;
        Self::open_at(root)
    }

    pub fn open_at(root: PathBuf) -> Result<Self> {
        let root = canonicalize_root(root)?;
        let store = Store::open(&root).with_context(|| {
            format!(
                "no vgit repository at {} (run `vgit init`)",
                root.join(".vgit").display()
            )
        })?;
        let config_path = root.join(".vgit").join(CONFIG_FILE);
        let mut config: Config = if config_path.is_file() {
            read_json(&config_path)?
        } else {
            Config::default()
        };
        config.normalize();
        let mut repo = Self {
            root,
            store,
            config,
        };
        repo.normalize_config_paths()?;
        repo.recover_switch_transaction()?;
        repo.align_config_with_head()?;
        Ok(repo)
    }

    fn normalize_config_paths(&mut self) -> Result<()> {
        let legacy = self.config.tracked_file.clone();
        let tracked = std::mem::take(&mut self.config.tracked_files);
        let mut normalized = BTreeMap::new();
        for (path, format) in tracked {
            let path = self.normalize_manifest_path(&path)?;
            normalized.insert(path, format);
        }
        if normalized.is_empty() {
            if let Some(path) = legacy {
                let path = self.normalize_manifest_path(&path)?;
                let format = self
                    .config
                    .tracked_format
                    .or_else(|| Format::from_path(&path))
                    .unwrap_or(Format::Tokens);
                normalized.insert(path, format);
            }
        }
        self.config.tracked_files = normalized;
        self.config.sync_legacy();
        Ok(())
    }

    pub fn lock(&self) -> Result<RepoLock> {
        Ok(self.store.lock()?)
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join(".vgit").join(CONFIG_FILE)
    }

    pub fn merge_state_path(&self) -> PathBuf {
        self.root.join(".vgit").join(MERGE_STATE_FILE)
    }

    pub fn reload_config(&mut self) -> Result<()> {
        let path = self.config_path();
        let mut config: Config = if path.is_file() {
            read_json(&path)?
        } else {
            Config::default()
        };
        config.normalize();
        self.config = config;
        self.normalize_config_paths()?;
        self.align_config_with_head()
    }

    fn align_config_with_head(&mut self) -> Result<()> {
        let Some(commit) = self.store.branch_commit(&self.config.head)? else {
            return Ok(());
        };
        let manifest = self.manifest_at_commit(commit, None)?;
        let formats = self.formats_for_manifest(&manifest)?;
        if self.config.tracked_files != formats {
            self.set_tracked_files(formats);
        }
        Ok(())
    }

    pub fn save_config(&self) -> Result<()> {
        let mut config = self.config.clone();
        config.sync_legacy();
        let bytes = serde_json::to_vec_pretty(&config)?;
        self.store
            .write_control_file(CONFIG_FILE, Some(&bytes))
            .map_err(Into::into)
    }

    pub fn tracked_files(&self) -> &BTreeMap<PathBuf, Format> {
        &self.config.tracked_files
    }

    pub fn primary_tracked_path(&self) -> Option<PathBuf> {
        self.config.tracked_files.keys().next().cloned()
    }

    pub fn tracked_path(&self) -> Option<PathBuf> {
        self.primary_tracked_path().map(|path| {
            if path.is_absolute() {
                path
            } else {
                self.root.join(path)
            }
        })
    }

    pub fn set_tracked_files(&mut self, files: BTreeMap<PathBuf, Format>) {
        self.config.tracked_files = files;
        self.config.sync_legacy();
    }

    pub fn format_for_path(&self, path: &Path) -> Option<Format> {
        self.config
            .tracked_files
            .get(path)
            .copied()
            .or_else(|| Format::from_path(path))
    }

    pub fn format_for_tracked(&self) -> Result<Format> {
        let path = self
            .primary_tracked_path()
            .ok_or_else(|| anyhow!("no tracked files; run `vgit checkpoint <file>` first"))?;
        if let Some(format) = self.config.tracked_files.get(&path).copied() {
            return Ok(format);
        }
        if let Some(format) = Format::from_path(&path) {
            return Ok(format);
        }
        let absolute = self.resolve_repo_path(&path, false)?;
        if absolute.is_file() {
            let bytes = fs::read(&absolute)
                .with_context(|| format!("could not read {}", absolute.display()))?;
            return Format::detect(&path, &bytes);
        }
        bail!(
            "cannot determine format for tracked file {}",
            path.display()
        )
    }

    /// Switches branches and makes the working directory match the target
    /// manifest exactly. Refuses to discard unsaved changes unless `force`.
    pub fn switch_branch(&mut self, branch: &str, force: bool) -> Result<SwitchOutcome> {
        let _lock = self.lock()?;
        self.reload_config()?;
        self.ensure_no_pending_merge()?;
        let target_commit = self
            .store
            .branch_commit(branch)?
            .ok_or_else(|| anyhow!("branch '{branch}' does not exist or has no commits"))?;
        let target_manifest = self.manifest_at_commit(target_commit, None)?;
        let target_graphs = self.graphs_at_commit(target_commit, None)?;
        let current_commit = self.store.branch_commit(&self.config.head)?;
        let current_manifest = match current_commit {
            Some(commit) => self.manifest_at_commit(commit, None)?,
            None => Manifest::new(BTreeMap::new()),
        };

        let dirty = self.dirty_working_files(&current_manifest.files, true)?;
        let mut collisions = Vec::new();
        for (path, graph) in &target_graphs {
            if current_manifest.files.contains_key(path) {
                continue;
            }
            let absolute = self.resolve_repo_path(path, false)?;
            if !absolute.exists() {
                continue;
            }
            let collision = match self.read_working_graph(path) {
                Ok((_, working)) => !diff(&working, graph).is_empty(),
                Err(_) => true,
            };
            if collision {
                collisions.push(path.clone());
            }
        }
        if !force && (!dirty.is_empty() || !collisions.is_empty()) {
            let mut message = String::from("refusing to switch with unsaved working changes");
            if !dirty.is_empty() {
                message.push_str("\n  modified/missing tracked files: ");
                message.push_str(&display_repo_paths(&dirty));
            }
            if !collisions.is_empty() {
                message.push_str("\n  untracked files would be overwritten: ");
                message.push_str(&display_repo_paths(&collisions));
            }
            message.push_str("\ncheckpoint the changes or force the switch");
            bail!(message);
        }

        let target_paths: BTreeSet<PathBuf> = target_manifest.files.keys().cloned().collect();
        let files_to_delete: Vec<PathBuf> = current_manifest
            .files
            .keys()
            .filter(|path| !target_paths.contains(*path))
            .cloned()
            .collect();
        let transaction = SwitchTxn::new(
            branch.to_owned(),
            target_commit,
            target_manifest.files.clone(),
            files_to_delete.clone(),
        );
        let bytes = serde_json::to_vec_pretty(&transaction)?;
        self.store
            .write_control_file(SWITCH_TXN_FILE, Some(&bytes))?;
        vgit_core::failpoint("switch:txn-written");

        self.apply_switch_transaction(&transaction)?;
        Ok(SwitchOutcome {
            commit: target_commit,
            restored: target_manifest.files.keys().cloned().collect(),
            removed: files_to_delete,
        })
    }

    /// Completes an interrupted working-tree switch recorded in
    /// `.vgit/switch-txn.json`.
    pub fn recover_switch_transaction(&mut self) -> Result<bool> {
        if !self.store.vgit_path().join(SWITCH_TXN_FILE).is_file() {
            return Ok(false);
        }
        let _lock = self.lock()?;
        let path = self.store.vgit_path().join(SWITCH_TXN_FILE);
        if !path.is_file() {
            return Ok(false);
        }
        let bytes =
            fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
        let transaction: SwitchTxn = serde_json::from_slice(&bytes)
            .with_context(|| format!("could not parse {}", path.display()))?;
        if transaction.version != SwitchTxn::VERSION {
            bail!(
                "unsupported switch transaction version {}",
                transaction.version
            );
        }
        self.apply_switch_transaction(&transaction)?;
        Ok(true)
    }

    fn apply_switch_transaction(&mut self, transaction: &SwitchTxn) -> Result<()> {
        for (path, snapshot) in &transaction.files {
            let graph = self.store.read_snapshot(*snapshot)?;
            let format = self
                .format_for_path(path)
                .unwrap_or_else(|| Format::for_graph(&graph));
            self.write_graph_file(path, format, &graph)?;
        }
        for path in &transaction.files_to_delete {
            self.remove_working_file(path)?;
        }
        vgit_core::failpoint("switch:files-written");

        let manifest = Manifest::new(transaction.files.clone());
        let formats = self.formats_for_manifest(&manifest)?;
        self.set_tracked_files(formats);
        self.config.head = transaction.target_branch.clone();
        self.save_config()?;
        vgit_core::failpoint("switch:config-saved");
        self.store.write_control_file(SWITCH_TXN_FILE, None)?;
        Ok(())
    }

    fn dirty_working_files(
        &self,
        manifest: &BTreeMap<PathBuf, SnapshotHash>,
        missing_is_dirty: bool,
    ) -> Result<Vec<PathBuf>> {
        let mut dirty = Vec::new();
        for (path, snapshot) in manifest {
            let absolute = self.resolve_repo_path(path, false)?;
            if !absolute.is_file() {
                if missing_is_dirty {
                    dirty.push(path.clone());
                }
                continue;
            }
            match self.read_working_graph(path) {
                Ok((_, working)) => {
                    let committed = self.store.read_snapshot(*snapshot)?;
                    if !diff(&committed, &working).is_empty() {
                        dirty.push(path.clone());
                    }
                }
                Err(_) => dirty.push(path.clone()),
            }
        }
        Ok(dirty)
    }

    fn remove_working_file(&self, path: &Path) -> Result<bool> {
        let absolute = self.resolve_repo_path(path, false)?;
        match fs::remove_file(&absolute) {
            Ok(()) => {
                prune_empty_parents(&self.root, &absolute);
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => {
                Err(error).with_context(|| format!("could not remove {}", absolute.display()))
            }
        }
    }

    pub fn load_merge_state(&self) -> Result<Option<MergeState>> {
        let path = self.merge_state_path();
        if !path.is_file() {
            return Ok(None);
        }
        read_json(&path).map(Some)
    }

    pub fn save_merge_state(&self, state: &MergeState) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        self.store
            .write_control_file(MERGE_STATE_FILE, Some(&bytes))
            .map_err(Into::into)
    }

    pub fn clear_merge_state(&self) -> Result<()> {
        self.store
            .write_control_file(MERGE_STATE_FILE, None)
            .map_err(Into::into)
    }

    pub fn ensure_no_pending_merge(&self) -> Result<()> {
        if self.load_merge_state()?.is_some() {
            bail!(
                "a merge is in progress; resolve remaining conflicts with `vgit resolve <index> --ours|--theirs`"
            );
        }
        Ok(())
    }

    /// Resolves a path relative to the repository and rejects traversal,
    /// out-of-repository paths, and symlink escapes.
    pub fn resolve_repo_path(&self, path: &Path, must_exist: bool) -> Result<PathBuf> {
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
            bail!("path {} is outside the repository", path.display());
        }
        let resolved = canonicalize_allow_missing(&joined)?;
        if !resolved.starts_with(&self.root) {
            bail!(
                "path {} escapes the repository through a symbolic link",
                path.display()
            );
        }
        if must_exist {
            if !resolved.is_file() {
                bail!(
                    "file {} does not exist or is not a regular file",
                    resolved.display()
                );
            }
        } else if resolved.exists() && !resolved.is_file() {
            bail!("path {} is not a regular file", resolved.display());
        }
        Ok(resolved)
    }

    pub fn normalize_manifest_path(&self, path: &Path) -> Result<PathBuf> {
        if path.as_os_str().is_empty() {
            bail!("tracked file path must not be empty");
        }
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            bail!("tracked file path {} contains `..`", path.display());
        }
        let absolute = if path.is_absolute() {
            lexical_normalize(path)
        } else {
            lexical_normalize(&self.root.join(path))
        };
        let relative = absolute
            .strip_prefix(&self.root)
            .map_err(|_| anyhow!("tracked file {} is outside the repository", path.display()))?;
        let mut normalized = PathBuf::new();
        for component in relative.components() {
            match component {
                Component::Normal(part) => normalized.push(part),
                Component::CurDir => {}
                _ => bail!("tracked file path {} is invalid", path.display()),
            }
        }
        if normalized.as_os_str().is_empty() {
            bail!("expected a file path, not the repository root");
        }
        Ok(normalized)
    }

    pub fn read_working_graph(&self, path: &Path) -> Result<(Format, SceneGraph)> {
        let absolute = self.resolve_repo_path(path, true)?;
        let bytes = fs::read(&absolute)
            .with_context(|| format!("could not read {}", absolute.display()))?;
        let format = self
            .format_for_path(path)
            .unwrap_or(Format::detect(path, &bytes)?);
        let graph = format.parse(&bytes, path)?;
        Ok((format, graph))
    }

    pub fn write_graph_file(&self, path: &Path, format: Format, graph: &SceneGraph) -> Result<()> {
        let absolute = self.resolve_repo_path(path, false)?;
        let bytes = format.serialize(graph)?;
        if let Some(parent) = absolute.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        write_atomic(&absolute, &bytes)
    }

    pub fn write_tracked_graph(&self, path: &Path, graph: &SceneGraph) -> Result<Format> {
        let format = self
            .format_for_path(path)
            .unwrap_or_else(|| Format::for_graph(graph));
        self.write_graph_file(path, format, graph)?;
        Ok(format)
    }

    pub fn write_working_files(&self, files: &BTreeMap<PathBuf, SceneGraph>) -> Result<()> {
        for (path, graph) in files {
            self.write_tracked_graph(path, graph)?;
        }
        Ok(())
    }

    pub fn manifest_at_commit(
        &self,
        commit_hash: BlobHash,
        legacy_path: Option<&Path>,
    ) -> Result<Manifest> {
        let commit = self
            .store
            .read_commit(commit_hash)
            .with_context(|| format!("could not read commit {commit_hash}"))?;
        if let Some(tree) = commit.tree {
            return Ok(self.store.read_manifest(tree)?);
        }
        let path = legacy_path
            .map(PathBuf::from)
            .or_else(|| self.config.tracked_file.clone())
            .or_else(|| self.config.tracked_files.keys().next().cloned())
            .ok_or_else(|| {
                anyhow!(
                    "legacy commit {commit_hash} has no manifest and no tracked file is configured"
                )
            })?;
        let path = self.normalize_manifest_path(&path)?;
        Ok(Manifest::new(BTreeMap::from([(path, commit.snapshot)])))
    }

    pub fn graphs_at_commit(
        &self,
        commit_hash: BlobHash,
        legacy_path: Option<&Path>,
    ) -> Result<BTreeMap<PathBuf, SceneGraph>> {
        let manifest = self.manifest_at_commit(commit_hash, legacy_path)?;
        let mut graphs = BTreeMap::new();
        for (path, snapshot) in manifest.files {
            let graph = self
                .store
                .read_snapshot(snapshot)
                .with_context(|| format!("could not read snapshot for {}", path.display()))?;
            graphs.insert(path, graph);
        }
        Ok(graphs)
    }

    pub fn formats_for_manifest(&self, manifest: &Manifest) -> Result<BTreeMap<PathBuf, Format>> {
        let mut formats = BTreeMap::new();
        for (path, snapshot) in &manifest.files {
            let format = self
                .format_for_path(path)
                .or_else(|| Format::from_path(path))
                .or_else(|| {
                    self.store
                        .read_snapshot(*snapshot)
                        .ok()
                        .map(|graph| Format::for_graph(&graph))
                })
                .ok_or_else(|| anyhow!("cannot determine format for {}", path.display()))?;
            formats.insert(path.clone(), format);
        }
        Ok(formats)
    }

    pub fn manifest_for_graphs(&self, files: &BTreeMap<PathBuf, SceneGraph>) -> Result<Manifest> {
        let mut manifest = BTreeMap::new();
        for (path, graph) in files {
            let path = self.normalize_manifest_path(path)?;
            manifest.insert(path, self.store.write_snapshot(graph)?);
        }
        Ok(Manifest::new(manifest))
    }

    pub fn discover_visual_files(&self) -> Result<Vec<PathBuf>> {
        let mut files = BTreeSet::new();
        discover_visual_files_in(&self.root, &self.root, &mut files)?;
        Ok(files.into_iter().collect())
    }

    pub fn compute_merge_state(&self, state: &MergeState) -> Result<MergeComputation> {
        let base = self.manifest_at_commit(state.base_commit, state.tracked_file.as_deref())?;
        let ours = self.manifest_at_commit(state.ours_commit, state.tracked_file.as_deref())?;
        let theirs = self.manifest_at_commit(state.theirs_commit, state.tracked_file.as_deref())?;

        let paths: BTreeSet<PathBuf> = base
            .files
            .keys()
            .chain(ours.files.keys())
            .chain(theirs.files.keys())
            .cloned()
            .collect();
        let mut files = BTreeMap::new();
        let mut conflicts = Vec::new();

        for path in paths {
            let base_snapshot = base.files.get(&path).copied();
            let ours_snapshot = ours.files.get(&path).copied();
            let theirs_snapshot = theirs.files.get(&path).copied();
            let file_resolution = state.resolutions.iter().find(|resolution| {
                resolution_path(state, resolution).as_deref() == Some(path.as_path())
                    && resolution.node_id.is_none()
                    && resolution.field == "file:content"
            });

            match (base_snapshot, ours_snapshot, theirs_snapshot) {
                (Some(_), Some(ours_hash), Some(theirs_hash)) if ours_hash == theirs_hash => {
                    files.insert(path.clone(), self.store.read_snapshot(ours_hash)?);
                }
                (Some(base_hash), Some(ours_hash), Some(theirs_hash)) => {
                    let base_graph = self.store.read_snapshot(base_hash)?;
                    let ours_graph = self.store.read_snapshot(ours_hash)?;
                    let theirs_graph = self.store.read_snapshot(theirs_hash)?;
                    let mut result = merge(&base_graph, &ours_graph, &theirs_graph)?;
                    for resolution in state.resolutions.iter().filter(|resolution| {
                        resolution_path(state, resolution).as_deref() == Some(path.as_path())
                            && resolution.node_id.is_some()
                    }) {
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
                    conflicts.extend(
                        result
                            .conflicts
                            .iter()
                            .cloned()
                            .map(|conflict| FileConflict::from_node(path.clone(), conflict)),
                    );
                    files.insert(path.clone(), result.graph);
                }
                (Some(base_hash), Some(ours_hash), None) => {
                    if ours_hash == base_hash {
                        continue;
                    }
                    let (chosen, unresolved) =
                        resolve_file_conflict(file_resolution, Some(ours_hash), None)?;
                    if unresolved {
                        conflicts.push(FileConflict::file(
                            path.clone(),
                            Some(base_hash),
                            Some(ours_hash),
                            None,
                        ));
                    }
                    if let Some(hash) = chosen {
                        files.insert(path.clone(), self.store.read_snapshot(hash)?);
                    }
                }
                (Some(base_hash), None, Some(theirs_hash)) => {
                    if theirs_hash == base_hash {
                        continue;
                    }
                    let (chosen, unresolved) =
                        resolve_file_conflict(file_resolution, None, Some(theirs_hash))?;
                    if unresolved {
                        conflicts.push(FileConflict::file(
                            path.clone(),
                            Some(base_hash),
                            None,
                            Some(theirs_hash),
                        ));
                    }
                    if let Some(hash) = chosen {
                        files.insert(path.clone(), self.store.read_snapshot(hash)?);
                    }
                }
                (None, Some(ours_hash), Some(theirs_hash)) if ours_hash == theirs_hash => {
                    files.insert(path.clone(), self.store.read_snapshot(ours_hash)?);
                }
                (None, Some(ours_hash), Some(theirs_hash)) => {
                    let (chosen, unresolved) =
                        resolve_file_conflict(file_resolution, Some(ours_hash), Some(theirs_hash))?;
                    if unresolved {
                        conflicts.push(FileConflict::file(
                            path.clone(),
                            None,
                            Some(ours_hash),
                            Some(theirs_hash),
                        ));
                    }
                    if let Some(hash) = chosen {
                        files.insert(path.clone(), self.store.read_snapshot(hash)?);
                    }
                }
                (None, Some(ours_hash), None) => {
                    files.insert(path.clone(), self.store.read_snapshot(ours_hash)?);
                }
                (None, None, Some(theirs_hash)) => {
                    files.insert(path.clone(), self.store.read_snapshot(theirs_hash)?);
                }
                (Some(_), None, None) | (None, None, None) => {}
            }
        }

        conflicts.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.field.cmp(&right.field))
                .then_with(|| left.node_id.cmp(&right.node_id))
        });
        Ok(MergeComputation { files, conflicts })
    }
}

fn resolve_file_conflict(
    resolution: Option<&StoredResolution>,
    ours: Option<SnapshotHash>,
    theirs: Option<SnapshotHash>,
) -> Result<(Option<SnapshotHash>, bool)> {
    match resolution {
        None => Ok((ours, true)),
        Some(resolution) => match resolution.choice {
            ResolutionChoice::Ours => Ok((ours, false)),
            ResolutionChoice::Theirs => Ok((theirs, false)),
            ResolutionChoice::Value(_) => {
                bail!("file-level conflicts can only be resolved with ours or theirs")
            }
        },
    }
}

fn resolution_path(state: &MergeState, resolution: &StoredResolution) -> Option<PathBuf> {
    resolution
        .path
        .clone()
        .or_else(|| state.tracked_file.clone())
}

fn display_repo_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn prune_empty_parents(root: &Path, path: &Path) {
    let mut current = path.parent();
    while let Some(directory) = current {
        if directory == root || !directory.starts_with(root) {
            break;
        }
        match fs::remove_dir(directory) {
            Ok(()) => current = directory.parent(),
            Err(_) => break,
        }
    }
}

pub fn read_document(path: &Path) -> Result<(Format, SceneGraph, Vec<u8>)> {
    let bytes = fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    let format = Format::detect(path, &bytes)?;
    let graph = format.parse(&bytes, path)?;
    Ok((format, graph, bytes))
}

pub fn parse_document(
    path: &Path,
    bytes: &[u8],
    expected: Option<Format>,
) -> Result<(Format, SceneGraph)> {
    let format = Format::detect(path, bytes)?;
    if let Some(expected) = expected {
        if format != expected {
            bail!(
                "{} is {}, expected {}",
                path.display(),
                format.id(),
                expected.id()
            );
        }
    }
    let graph = format.parse(bytes, path)?;
    Ok((format, graph))
}

pub fn find_merge_base(store: &Store, ours: BlobHash, theirs: BlobHash) -> Result<BlobHash> {
    if ours == theirs {
        return Ok(ours);
    }

    let mut ours_ancestors = BTreeSet::new();
    let mut queue = VecDeque::from([ours]);
    while let Some(commit_hash) = queue.pop_front() {
        if !ours_ancestors.insert(commit_hash) {
            continue;
        }
        let commit = store.read_commit(commit_hash)?;
        queue.extend(commit.parents);
    }

    let mut queue = VecDeque::from([theirs]);
    let mut seen = BTreeSet::new();
    while let Some(commit_hash) = queue.pop_front() {
        if !seen.insert(commit_hash) {
            continue;
        }
        if ours_ancestors.contains(&commit_hash) {
            return Ok(commit_hash);
        }
        let commit = store.read_commit(commit_hash)?;
        queue.extend(commit.parents);
    }

    bail!("the branches have no common ancestor")
}

pub fn short_hash(hash: BlobHash) -> String {
    let hex = hash.to_hex();
    hex[..12.min(hex.len())].to_owned()
}

fn canonicalize_root(root: PathBuf) -> Result<PathBuf> {
    fs::canonicalize(&root).with_context(|| format!("could not resolve {}", root.display()))
}

fn discover_visual_files_in(root: &Path, dir: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    let entries = fs::read_dir(dir).with_context(|| format!("could not read {}", dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("could not read {}", dir.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("could not inspect {}", path.display()))?;
        if file_type.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            discover_visual_files_in(root, &path, files)?;
        } else if file_type.is_file() && is_visual_file(&path) {
            if let Ok(relative) = path.strip_prefix(root) {
                let relative = lexical_normalize(relative);
                if !relative.as_os_str().is_empty() {
                    files.insert(relative);
                }
            }
        }
    }
    Ok(())
}

/// Whether a path is a supported SVG or W3C token document for bulk discovery.
pub fn is_visual_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".svg") || name.ends_with(".tokens") || name.ends_with(".tokens.json") {
        return true;
    }
    if !name.ends_with(".json") {
        return false;
    }
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|value| contains_token_value(&value))
}

fn contains_token_value(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            object.contains_key("$value") || object.values().any(contains_token_value)
        }
        serde_json::Value::Array(values) => values.iter().any(contains_token_value),
        _ => false,
    }
}

fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf> {
    let mut missing = Vec::new();
    let mut current = path;
    while !current.exists() {
        let Some(name) = current.file_name() else {
            bail!("path {} has no existing ancestor", path.display());
        };
        missing.push(name.to_os_string());
        current = current
            .parent()
            .ok_or_else(|| anyhow!("path {} has no existing ancestor", path.display()))?;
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

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("could not parse {}", path.display()))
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
