use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::graph::SceneGraph;
use crate::ids::BlobHash;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Whether a commit was authored by a person or an AI agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthorKind {
    Human,
    Agent,
}

/// Commit author metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub kind: AuthorKind,
    pub name: String,
}

impl Author {
    pub fn human(name: impl Into<String>) -> Self {
        Self {
            kind: AuthorKind::Human,
            name: name.into(),
        }
    }

    pub fn agent(name: impl Into<String>) -> Self {
        Self {
            kind: AuthorKind::Agent,
            name: name.into(),
        }
    }
}

/// A content-addressed scene snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub graph: SceneGraph,
}

impl Snapshot {
    pub fn new(graph: SceneGraph) -> Self {
        Self { graph }
    }
}

/// An immutable commit object stored in the BLAKE3 object database.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Commit {
    pub snapshot: BlobHash,
    pub parents: Vec<BlobHash>,
    pub author: Author,
    pub timestamp: i64,
    pub message: String,
}

/// Operations recorded in the one-step operation log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    Commit,
    BranchCreate,
    BranchDelete,
    Merge,
}

/// A single reversible branch-ref mutation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OplogEntry {
    pub operation: OperationKind,
    pub branch: String,
    pub before: Option<BlobHash>,
    pub after: Option<BlobHash>,
    pub timestamp: i64,
}

/// Repository-local content-addressed object store and operation log.
///
/// Layout:
///
/// ```text
/// .vgit/
///   blobs/<blake3-hex>       raw blobs, snapshots, and commit objects
///   refs/heads/<branch>      commit hash for each branch
///   oplog.jsonl              reversible branch-ref operations
/// ```
#[derive(Clone, Debug)]
pub struct Store {
    repo: PathBuf,
    vgit_dir: PathBuf,
    blobs_dir: PathBuf,
    refs_dir: PathBuf,
    oplog_path: PathBuf,
}

impl Store {
    /// Creates the repository metadata directory (or opens it if present).
    pub fn init(repo: impl AsRef<Path>) -> Result<Self> {
        let repo = repo.as_ref().to_path_buf();
        let store = Self::paths(repo);
        create_dir(&store.vgit_dir)?;
        create_dir(&store.blobs_dir)?;
        create_dir(&store.refs_dir)?;
        if !store.oplog_path.exists() {
            write_file(&store.oplog_path, b"")?;
        }
        Ok(store)
    }

    /// Opens an existing repository without creating one.
    pub fn open(repo: impl AsRef<Path>) -> Result<Self> {
        let store = Self::paths(repo.as_ref().to_path_buf());
        if !store.vgit_dir.is_dir() {
            return Err(Error::Io {
                path: store.vgit_dir,
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "not a vgit repository (run init first)",
                ),
            });
        }
        if !store.blobs_dir.is_dir() {
            return Err(Error::Io {
                path: store.blobs_dir,
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "repository is missing its blobs directory",
                ),
            });
        }
        Ok(store)
    }

    fn paths(repo: PathBuf) -> Self {
        let vgit_dir = repo.join(".vgit");
        Self {
            repo,
            blobs_dir: vgit_dir.join("blobs"),
            refs_dir: vgit_dir.join("refs").join("heads"),
            oplog_path: vgit_dir.join("oplog.jsonl"),
            vgit_dir,
        }
    }

    pub fn repo_path(&self) -> &Path {
        &self.repo
    }

    pub fn vgit_path(&self) -> &Path {
        &self.vgit_dir
    }

    /// Stores arbitrary bytes and returns their BLAKE3 address.
    pub fn put_blob(&self, bytes: &[u8]) -> Result<BlobHash> {
        let hash = BlobHash::of(bytes);
        let path = self.blob_path(hash);
        if path.exists() {
            return Ok(hash);
        }
        create_dir(&self.blobs_dir)?;
        write_atomic(&path, bytes)?;
        Ok(hash)
    }

    /// Reads and verifies a content-addressed blob.
    pub fn get_blob(&self, hash: BlobHash) -> Result<Vec<u8>> {
        let path = self.blob_path(hash);
        let bytes = fs::read(&path).map_err(|source| Error::io(&path, source))?;
        let actual = BlobHash::of(&bytes);
        if actual != hash {
            return Err(Error::NotFound(format!(
                "blob {hash} is corrupt (content hashes to {actual})"
            )));
        }
        Ok(bytes)
    }

    pub fn has_blob(&self, hash: BlobHash) -> bool {
        self.blob_path(hash).is_file()
    }

    pub fn blob_count(&self) -> Result<usize> {
        if !self.blobs_dir.is_dir() {
            return Ok(0);
        }
        let mut count = 0;
        for entry in
            fs::read_dir(&self.blobs_dir).map_err(|error| Error::io(&self.blobs_dir, error))?
        {
            let entry = entry.map_err(|error| Error::io(&self.blobs_dir, error))?;
            if entry
                .file_type()
                .map_err(|error| Error::io(entry.path(), error))?
                .is_file()
            {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Stores a scene snapshot and returns its content address.
    pub fn write_snapshot(&self, graph: &SceneGraph) -> Result<BlobHash> {
        graph.validate()?;
        let snapshot = Snapshot::new(graph.clone());
        let bytes =
            serde_json::to_vec(&snapshot).map_err(|error| Error::Serialize(error.to_string()))?;
        self.put_blob(&bytes)
    }

    pub fn read_snapshot(&self, hash: BlobHash) -> Result<SceneGraph> {
        let bytes = self.get_blob(hash)?;
        let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        snapshot.graph.validate()?;
        Ok(snapshot.graph)
    }

    /// Writes a commit object without moving a branch or touching the oplog.
    pub fn write_commit(&self, commit: &Commit) -> Result<BlobHash> {
        if !self.has_blob(commit.snapshot) {
            return Err(Error::NotFound(format!(
                "commit references missing snapshot {}",
                commit.snapshot
            )));
        }
        for parent in &commit.parents {
            if !self.has_blob(*parent) {
                return Err(Error::NotFound(format!(
                    "commit references missing parent {parent}"
                )));
            }
        }
        let bytes =
            serde_json::to_vec(commit).map_err(|error| Error::Serialize(error.to_string()))?;
        let hash = self.put_blob(&bytes)?;
        // Verify the object is a commit, not an asset that happens to share bytes.
        let _: Commit = serde_json::from_slice(&self.get_blob(hash)?)?;
        Ok(hash)
    }

    pub fn read_commit(&self, hash: BlobHash) -> Result<Commit> {
        let bytes = self.get_blob(hash)?;
        let commit: Commit = serde_json::from_slice(&bytes)?;
        Ok(commit)
    }

    /// Creates a branch pointing at an existing commit.
    pub fn create_branch(&self, name: &str, at: BlobHash) -> Result<()> {
        let name = validate_branch_name(name)?;
        if self.branch_commit(&name)?.is_some() {
            return Err(Error::InvalidOperation(format!(
                "branch {name:?} already exists"
            )));
        }
        self.read_commit(at)?;
        let path = self.ref_path(&name)?;
        write_atomic(&path, format!("{at}\n").as_bytes())?;
        self.append_op(OplogEntry {
            operation: OperationKind::BranchCreate,
            branch: name,
            before: None,
            after: Some(at),
            timestamp: now_unix(),
        })
    }

    pub fn delete_branch(&self, name: &str) -> Result<BlobHash> {
        let name = validate_branch_name(name)?;
        let current = self
            .branch_commit(&name)?
            .ok_or_else(|| Error::InvalidOperation(format!("branch {name:?} does not exist")))?;
        let path = self.ref_path(&name)?;
        fs::remove_file(&path).map_err(|error| Error::io(&path, error))?;
        self.append_op(OplogEntry {
            operation: OperationKind::BranchDelete,
            branch: name,
            before: Some(current),
            after: None,
            timestamp: now_unix(),
        })?;
        Ok(current)
    }

    /// Reads a branch's current commit.
    pub fn branch_commit(&self, name: &str) -> Result<Option<BlobHash>> {
        let name = validate_branch_name(name)?;
        let path = self.ref_path(&name)?;
        match fs::read_to_string(&path) {
            Ok(value) => {
                let value = value.trim();
                if value.is_empty() {
                    return Err(Error::NotFound(format!("branch {name:?} has an empty ref")));
                }
                Ok(Some(BlobHash::from_hex(value)?))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(&path, error)),
        }
    }

    /// Returns the scene graph at a branch tip.
    pub fn branch_graph(&self, name: &str) -> Result<Option<SceneGraph>> {
        let Some(commit) = self.branch_commit(name)? else {
            return Ok(None);
        };
        let commit = self.read_commit(commit)?;
        self.read_snapshot(commit.snapshot).map(Some)
    }

    pub fn branches(&self) -> Result<BTreeMap<String, BlobHash>> {
        let mut branches = BTreeMap::new();
        if !self.refs_dir.is_dir() {
            return Ok(branches);
        }
        collect_refs(&self.refs_dir, &self.refs_dir, &mut branches)?;
        Ok(branches)
    }

    /// Commits a scene graph to a branch, creating the branch if necessary.
    pub fn commit(
        &self,
        branch: &str,
        graph: &SceneGraph,
        message: impl Into<String>,
        author: Author,
    ) -> Result<BlobHash> {
        self.commit_at(branch, graph, message, author, now_unix())
    }

    pub fn commit_at(
        &self,
        branch: &str,
        graph: &SceneGraph,
        message: impl Into<String>,
        author: Author,
        timestamp: i64,
    ) -> Result<BlobHash> {
        let branch = validate_branch_name(branch)?;
        let before = self.branch_commit(&branch)?;
        let snapshot = self.write_snapshot(graph)?;
        let parents = before.into_iter().collect();
        let commit = Commit {
            snapshot,
            parents,
            author,
            timestamp,
            message: message.into(),
        };
        let hash = self.write_commit(&commit)?;
        self.set_branch_ref(&branch, hash)?;
        self.append_op(OplogEntry {
            operation: OperationKind::Commit,
            branch,
            before,
            after: Some(hash),
            timestamp,
        })?;
        Ok(hash)
    }

    /// Records a merge commit with two parents and advances `branch`.
    pub fn merge(
        &self,
        branch: &str,
        other: &str,
        graph: &SceneGraph,
        message: impl Into<String>,
        author: Author,
    ) -> Result<BlobHash> {
        self.merge_at(branch, other, graph, message, author, now_unix())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn merge_at(
        &self,
        branch: &str,
        other: &str,
        graph: &SceneGraph,
        message: impl Into<String>,
        author: Author,
        timestamp: i64,
    ) -> Result<BlobHash> {
        let branch = validate_branch_name(branch)?;
        let other = validate_branch_name(other)?;
        let before = self.branch_commit(&branch)?.ok_or_else(|| {
            Error::InvalidOperation(format!("target branch {branch:?} has no commits"))
        })?;
        let other_tip = self.branch_commit(&other)?.ok_or_else(|| {
            Error::InvalidOperation(format!("merge branch {other:?} has no commits"))
        })?;
        let mut parents = vec![before, other_tip];
        parents.dedup();

        let snapshot = self.write_snapshot(graph)?;
        let commit = Commit {
            snapshot,
            parents,
            author,
            timestamp,
            message: message.into(),
        };
        let hash = self.write_commit(&commit)?;
        self.set_branch_ref(&branch, hash)?;
        self.append_op(OplogEntry {
            operation: OperationKind::Merge,
            branch,
            before: Some(before),
            after: Some(hash),
            timestamp,
        })?;
        Ok(hash)
    }

    pub fn oplog(&self) -> Result<Vec<OplogEntry>> {
        let contents = fs::read_to_string(&self.oplog_path)
            .map_err(|error| Error::io(&self.oplog_path, error))?;
        let mut entries = Vec::new();
        for (line_index, line) in contents.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let entry = serde_json::from_str(line).map_err(|error| {
                Error::NotFound(format!(
                    "malformed oplog entry on line {}: {error}",
                    line_index + 1
                ))
            })?;
            entries.push(entry);
        }
        Ok(entries)
    }

    /// Undoes the most recent commit/branch/merge operation by restoring the
    /// affected branch ref and removing the entry from the oplog.
    ///
    /// A second call undoes the preceding operation, so this is a true one-step
    /// undo that can be applied repeatedly. Immutable objects are retained.
    pub fn undo_last(&self) -> Result<Option<OplogEntry>> {
        let mut entries = self.oplog()?;
        let Some(entry) = entries.pop() else {
            return Ok(None);
        };

        match entry.before {
            Some(hash) => {
                self.read_commit(hash)?;
                self.set_branch_ref(&entry.branch, hash)?;
            }
            None => {
                let path = self.ref_path(&entry.branch)?;
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(Error::io(&path, error)),
                }
            }
        }

        let mut contents = Vec::new();
        for entry in &entries {
            serde_json::to_writer(&mut contents, entry)?;
            contents.push(b'\n');
        }
        write_atomic(&self.oplog_path, &contents)?;
        Ok(Some(entry))
    }

    fn append_op(&self, entry: OplogEntry) -> Result<()> {
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.oplog_path)
            .map_err(|error| Error::io(&self.oplog_path, error))?;
        file.write_all(&line)
            .map_err(|error| Error::io(&self.oplog_path, error))
    }

    fn set_branch_ref(&self, branch: &str, hash: BlobHash) -> Result<()> {
        let path = self.ref_path(branch)?;
        write_atomic(&path, format!("{hash}\n").as_bytes())
    }

    fn ref_path(&self, branch: &str) -> Result<PathBuf> {
        let branch = validate_branch_name(branch)?;
        Ok(self.refs_dir.join(branch))
    }

    fn blob_path(&self, hash: BlobHash) -> PathBuf {
        self.blobs_dir.join(hash.to_hex())
    }
}

fn collect_refs(root: &Path, dir: &Path, branches: &mut BTreeMap<String, BlobHash>) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|error| Error::io(dir, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| Error::io(dir, error))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|error| Error::io(&path, error))?;
        if file_type.is_dir() {
            collect_refs(root, &path, branches)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .expect("ref path is under the refs root");
        let name = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if name.starts_with('.') || name.contains(".tmp-") {
            continue;
        }
        let value = fs::read_to_string(&path).map_err(|error| Error::io(&path, error))?;
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let hash = BlobHash::from_hex(value)?;
        branches.insert(name, hash);
    }
    Ok(())
}

fn validate_branch_name(name: &str) -> Result<String> {
    if name.is_empty() {
        return Err(Error::InvalidOperation(
            "branch name must not be empty".to_owned(),
        ));
    }
    if name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.contains("//")
        || name.contains("..")
        || name.contains('\\')
        || name.contains('\0')
        || name.ends_with(".lock")
    {
        return Err(Error::InvalidOperation(format!(
            "invalid branch name {name:?}"
        )));
    }
    for component in name.split('/') {
        if component.is_empty() || component.starts_with('.') {
            return Err(Error::InvalidOperation(format!(
                "invalid branch name {name:?}"
            )));
        }
    }
    if !name.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '/')
    }) {
        return Err(Error::InvalidOperation(format!(
            "invalid branch name {name:?}"
        )));
    }
    Ok(name.to_owned())
}

fn create_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|error| Error::io(path, error))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    fs::write(path, bytes).map_err(|error| Error::io(path, error))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".tmp-{}-{counter}", std::process::id()));
    fs::write(&temp, bytes).map_err(|error| Error::io(&temp, error))?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(Error::io(path, error));
    }
    Ok(())
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}
