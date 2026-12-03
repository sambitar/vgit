//! Shared repository, format, and merge-state layer used by the CLI and MCP server.
//!
//! Keeping this in one place guarantees that both surfaces read and write the
//! same `.vgit/config.json`, merge state, and semantic snapshots.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use vgit_adapters::{JsonTokensAdapter, SvgAdapter};
use vgit_core::{
    Author, BlobHash, MergeResult, NodeId, ResolutionChoice, SceneAdapter, SceneGraph, Store, merge,
};

pub const CONFIG_FILE: &str = "config.json";
pub const MERGE_STATE_FILE: &str = "merge-state.json";
pub const DEFAULT_BRANCH: &str = "main";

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
    #[serde(default)]
    pub tracked_file: Option<PathBuf>,
    #[serde(default)]
    pub tracked_format: Option<Format>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            head: default_branch(),
            tracked_file: None,
            tracked_format: None,
        }
    }
}

fn default_branch() -> String {
    DEFAULT_BRANCH.to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredResolution {
    pub node_id: NodeId,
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
    pub tracked_file: PathBuf,
    pub message: String,
    pub author: Author,
    pub resolutions: Vec<StoredResolution>,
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
        let store = Store::init(&root)
            .with_context(|| format!("could not initialize {}", root.join(".vgit").display()))?;
        let config = if root.join(".vgit").join(CONFIG_FILE).is_file() {
            read_json(&root.join(".vgit").join(CONFIG_FILE))?
        } else {
            Config::default()
        };
        let repo = Self {
            root,
            store,
            config,
        };
        repo.save_config()?;
        Ok(repo)
    }

    pub fn open() -> Result<Self> {
        let root = std::env::current_dir().context("could not read current directory")?;
        Self::open_at(root)
    }

    pub fn open_at(root: PathBuf) -> Result<Self> {
        let store = Store::open(&root).with_context(|| {
            format!(
                "no vgit repository at {} (run `vgit init`)",
                root.join(".vgit").display()
            )
        })?;
        let config_path = root.join(".vgit").join(CONFIG_FILE);
        let config = if config_path.is_file() {
            read_json(&config_path)?
        } else {
            Config::default()
        };
        Ok(Self {
            root,
            store,
            config,
        })
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join(".vgit").join(CONFIG_FILE)
    }

    pub fn merge_state_path(&self) -> PathBuf {
        self.root.join(".vgit").join(MERGE_STATE_FILE)
    }

    pub fn save_config(&self) -> Result<()> {
        write_json(&self.config_path(), &self.config)
    }

    pub fn tracked_path(&self) -> Option<PathBuf> {
        self.config.tracked_file.as_ref().map(|path| {
            if path.is_absolute() {
                path.clone()
            } else {
                self.root.join(path)
            }
        })
    }

    pub fn format_for_tracked(&self) -> Result<Format> {
        if let Some(format) = self.config.tracked_format {
            return Ok(format);
        }
        let path = self
            .tracked_path()
            .ok_or_else(|| anyhow!("no tracked file; run `vgit checkpoint <file>` first"))?;
        if let Some(format) = Format::from_path(&path) {
            return Ok(format);
        }
        if path.is_file() {
            let bytes =
                fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
            return Format::detect(&path, &bytes);
        }
        bail!(
            "cannot determine format for tracked file {}; checkpoint it again",
            path.display()
        )
    }

    pub fn write_tracked(&self, graph: &SceneGraph) -> Result<()> {
        let path = self
            .tracked_path()
            .ok_or_else(|| anyhow!("no tracked file; run `vgit checkpoint <file>` first"))?;
        let format = self.format_for_tracked()?;
        let bytes = format.serialize(graph)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        fs::write(&path, bytes).with_context(|| format!("could not write {}", path.display()))
    }

    pub fn load_merge_state(&self) -> Result<Option<MergeState>> {
        let path = self.merge_state_path();
        if !path.is_file() {
            return Ok(None);
        }
        read_json(&path).map(Some)
    }

    pub fn save_merge_state(&self, state: &MergeState) -> Result<()> {
        write_json(&self.merge_state_path(), state)
    }

    pub fn clear_merge_state(&self) -> Result<()> {
        match fs::remove_file(self.merge_state_path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("could not remove merge state"),
        }
    }

    pub fn graph_at_commit(&self, commit: BlobHash) -> Result<SceneGraph> {
        let commit = self
            .store
            .read_commit(commit)
            .with_context(|| format!("could not read commit {commit}"))?;
        self.store
            .read_snapshot(commit.snapshot)
            .with_context(|| format!("could not read snapshot {}", commit.snapshot))
    }

    pub fn recompute_merge_state(&self, state: &MergeState) -> Result<MergeResult> {
        let base = self.graph_at_commit(state.base_commit)?;
        let ours = self.graph_at_commit(state.ours_commit)?;
        let theirs = self.graph_at_commit(state.theirs_commit)?;
        let mut result = merge(&base, &ours, &theirs)?;
        for resolution in &state.resolutions {
            let Some(index) = result.conflicts.iter().position(|conflict| {
                conflict.node_id == resolution.node_id && conflict.field == resolution.field
            }) else {
                continue;
            };
            result.resolve_conflict(index, resolution.choice.clone())?;
        }
        Ok(result)
    }

    pub fn ensure_no_pending_merge(&self) -> Result<()> {
        if self.load_merge_state()?.is_some() {
            bail!(
                "a merge is in progress; resolve remaining conflicts with `vgit resolve <index> --ours|--theirs`"
            );
        }
        Ok(())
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

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("could not parse {}", path.display()))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    fs::write(path, bytes).with_context(|| format!("could not write {}", path.display()))
}
