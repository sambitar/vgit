use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::graph::SceneGraph;
use crate::ids::BlobHash;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static TXN_COUNTER: AtomicU64 = AtomicU64::new(0);
const TXN_VERSION: u32 = 1;
const TXN_FILE: &str = "txn.json";
const REDO_FILE: &str = "redo.json";
static REPOSITORY_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

thread_local! {
    static HELD_REPOSITORY_LOCKS: RefCell<BTreeMap<PathBuf, usize>> =
        const { RefCell::new(BTreeMap::new()) };
}

/// Advisory, process-wide and cross-process repository lock guard.
///
/// The lock file (`.vgit/lock`) is persistent; the OS advisory lock is held
/// while this guard is alive. Nested acquisitions by the same thread are
/// re-entrant so a CLI operation can hold the lock while calling store methods.
pub struct RepoLock {
    path: PathBuf,
    file: Option<File>,
    guard: Option<MutexGuard<'static, ()>>,
    nested: bool,
}

impl Drop for RepoLock {
    fn drop(&mut self) {
        if self.nested {
            HELD_REPOSITORY_LOCKS.with(|locks| {
                let mut locks = locks.borrow_mut();
                if let Some(depth) = locks.get_mut(&self.path) {
                    *depth -= 1;
                    if *depth == 0 {
                        locks.remove(&self.path);
                    }
                }
            });
            return;
        }

        HELD_REPOSITORY_LOCKS.with(|locks| {
            locks.borrow_mut().remove(&self.path);
        });
        if let Some(file) = &self.file {
            let _ = FileExt::unlock(file);
        }
        self.file = None;
        self.guard = None;
    }
}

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

/// Hash of a per-file [`Snapshot`] blob.
pub type SnapshotHash = BlobHash;

/// The multi-file tree referenced by a commit.
///
/// Paths are repository-relative and content hashes point at per-file snapshot
/// objects. The map ordering is deterministic because it is a `BTreeMap`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub files: BTreeMap<PathBuf, SnapshotHash>,
}

impl Manifest {
    pub fn new(files: BTreeMap<PathBuf, SnapshotHash>) -> Self {
        Self { files }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// An immutable commit object stored in the BLAKE3 object database.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Commit {
    /// Legacy/primary snapshot hash. Multi-file commits set this to the first
    /// manifest entry for compatibility with Milestone 3 readers.
    pub snapshot: BlobHash,
    /// Multi-file manifest tree. `None` denotes a legacy single-file commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<BlobHash>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txn: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BranchChange {
    branch: String,
    before: Option<BlobHash>,
    after: Option<BlobHash>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TransactionJournal {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<BranchChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oplog_append: Option<OplogEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oplog_remove_last: Option<OplogEntry>,
    #[serde(default)]
    files: BTreeMap<String, Option<String>>,
}

impl TransactionJournal {
    fn new() -> Self {
        Self {
            version: TXN_VERSION,
            branch: None,
            oplog_append: None,
            oplog_remove_last: None,
            files: BTreeMap::new(),
        }
    }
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
///   lock                     advisory repository mutation lock
/// ```
#[derive(Clone, Debug)]
pub struct Store {
    repo: PathBuf,
    vgit_dir: PathBuf,
    blobs_dir: PathBuf,
    refs_dir: PathBuf,
    oplog_path: PathBuf,
    lock_path: PathBuf,
    txn_path: PathBuf,
    redo_path: PathBuf,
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
        if !store.lock_path.exists() {
            write_file(&store.lock_path, b"")?;
        }
        drop(store.lock()?);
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
        drop(store.lock()?);
        Ok(store)
    }

    fn paths(repo: PathBuf) -> Self {
        let vgit_dir = repo.join(".vgit");
        Self {
            repo,
            blobs_dir: vgit_dir.join("blobs"),
            refs_dir: vgit_dir.join("refs").join("heads"),
            oplog_path: vgit_dir.join("oplog.jsonl"),
            lock_path: vgit_dir.join("lock"),
            txn_path: vgit_dir.join(TXN_FILE),
            redo_path: vgit_dir.join(REDO_FILE),
            vgit_dir,
        }
    }

    /// Acquires the advisory repository mutation lock.
    pub fn lock(&self) -> Result<RepoLock> {
        let path = self.lock_path.clone();
        let nested = HELD_REPOSITORY_LOCKS.with(|locks| {
            let mut locks = locks.borrow_mut();
            if let Some(depth) = locks.get_mut(&path) {
                *depth += 1;
                true
            } else {
                false
            }
        });
        if nested {
            return Ok(RepoLock {
                path,
                file: None,
                guard: None,
                nested: true,
            });
        }

        let guard = REPOSITORY_LOCK.lock().map_err(|_| {
            Error::InvalidOperation("repository lock was poisoned by another thread".to_owned())
        })?;
        create_dir(&self.vgit_dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| Error::io(&path, error))?;
        file.lock_exclusive()
            .map_err(|error| Error::io(&path, error))?;
        HELD_REPOSITORY_LOCKS.with(|locks| {
            locks.borrow_mut().insert(path.clone(), 1);
        });
        let lock_guard = RepoLock {
            path,
            file: Some(file),
            guard: Some(guard),
            nested: false,
        };
        if let Err(error) = self.recover_transaction() {
            drop(lock_guard);
            return Err(error);
        }
        Ok(lock_guard)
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

    /// Writes a deterministic multi-file manifest tree.
    pub fn write_manifest(&self, manifest: &Manifest) -> Result<BlobHash> {
        for (path, snapshot) in &manifest.files {
            validate_manifest_path(path)?;
            if !self.has_blob(*snapshot) {
                return Err(Error::NotFound(format!(
                    "manifest entry {} references missing snapshot {snapshot}",
                    path.display()
                )));
            }
        }
        let bytes =
            serde_json::to_vec(manifest).map_err(|error| Error::Serialize(error.to_string()))?;
        self.put_blob(&bytes)
    }

    pub fn read_manifest(&self, hash: BlobHash) -> Result<Manifest> {
        let bytes = self.get_blob(hash)?;
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        for (path, snapshot) in &manifest.files {
            validate_manifest_path(path)?;
            if !self.has_blob(*snapshot) {
                return Err(Error::NotFound(format!(
                    "manifest {} entry {} references missing snapshot {snapshot}",
                    hash,
                    path.display()
                )));
            }
        }
        Ok(manifest)
    }

    fn primary_snapshot_for_empty_manifest(&self, parent: Option<BlobHash>) -> Result<BlobHash> {
        let parent = parent.ok_or_else(|| {
            Error::InvalidOperation(
                "cannot create an empty manifest without an existing parent commit".to_owned(),
            )
        })?;
        Ok(self.read_commit(parent)?.snapshot)
    }

    /// Writes a commit object without moving a branch or touching the oplog.
    pub fn write_commit(&self, commit: &Commit) -> Result<BlobHash> {
        if !self.has_blob(commit.snapshot) {
            return Err(Error::NotFound(format!(
                "commit references missing snapshot {}",
                commit.snapshot
            )));
        }
        if let Some(tree) = commit.tree {
            self.read_manifest(tree)?;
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
        let _lock = self.lock()?;
        let name = validate_branch_name(name)?;
        if self.branch_commit(&name)?.is_some() {
            return Err(Error::InvalidOperation(format!(
                "branch {name:?} already exists"
            )));
        }
        self.read_commit(at)?;
        let timestamp = now_unix();
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: name.clone(),
            before: None,
            after: Some(at),
        });
        journal.oplog_append = Some(OplogEntry {
            operation: OperationKind::BranchCreate,
            branch: name,
            before: None,
            after: Some(at),
            timestamp,
            txn: Some(new_txn_id()),
        });
        journal.files.insert(REDO_FILE.to_owned(), None);
        self.execute_transaction(journal)
    }

    pub fn delete_branch(&self, name: &str) -> Result<BlobHash> {
        let _lock = self.lock()?;
        let name = validate_branch_name(name)?;
        let current = self
            .branch_commit(&name)?
            .ok_or_else(|| Error::InvalidOperation(format!("branch {name:?} does not exist")))?;
        let timestamp = now_unix();
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: name.clone(),
            before: Some(current),
            after: None,
        });
        journal.oplog_append = Some(OplogEntry {
            operation: OperationKind::BranchDelete,
            branch: name,
            before: Some(current),
            after: None,
            timestamp,
            txn: Some(new_txn_id()),
        });
        journal.files.insert(REDO_FILE.to_owned(), None);
        self.execute_transaction(journal)?;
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
        let _lock = self.lock()?;
        let branch = validate_branch_name(branch)?;
        let before = self.branch_commit(&branch)?;
        let snapshot = self.write_snapshot(graph)?;
        let parents = before.into_iter().collect();
        let commit = Commit {
            snapshot,
            tree: None,
            parents,
            author,
            timestamp,
            message: message.into(),
        };
        let hash = self.write_commit(&commit)?;
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: branch.clone(),
            before,
            after: Some(hash),
        });
        journal.oplog_append = Some(OplogEntry {
            operation: OperationKind::Commit,
            branch,
            before,
            after: Some(hash),
            timestamp,
            txn: Some(new_txn_id()),
        });
        journal.files.insert(REDO_FILE.to_owned(), None);
        self.execute_transaction(journal)?;
        Ok(hash)
    }

    /// Commits a multi-file manifest to a branch, creating it if needed.
    pub fn commit_manifest(
        &self,
        branch: &str,
        manifest: &Manifest,
        message: impl Into<String>,
        author: Author,
    ) -> Result<BlobHash> {
        self.commit_manifest_at(branch, manifest, message, author, now_unix())
    }

    pub fn commit_manifest_at(
        &self,
        branch: &str,
        manifest: &Manifest,
        message: impl Into<String>,
        author: Author,
        timestamp: i64,
    ) -> Result<BlobHash> {
        let _lock = self.lock()?;
        let branch = validate_branch_name(branch)?;
        let before = self.branch_commit(&branch)?;
        let tree = self.write_manifest(manifest)?;
        let primary = match manifest.files.values().next() {
            Some(snapshot) => *snapshot,
            None => self.primary_snapshot_for_empty_manifest(before)?,
        };
        let parents = before.into_iter().collect();
        let commit = Commit {
            snapshot: primary,
            tree: Some(tree),
            parents,
            author,
            timestamp,
            message: message.into(),
        };
        let hash = self.write_commit(&commit)?;
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: branch.clone(),
            before,
            after: Some(hash),
        });
        journal.oplog_append = Some(OplogEntry {
            operation: OperationKind::Commit,
            branch,
            before,
            after: Some(hash),
            timestamp,
            txn: Some(new_txn_id()),
        });
        journal.files.insert(REDO_FILE.to_owned(), None);
        self.execute_transaction(journal)?;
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
        let _lock = self.lock()?;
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
            tree: None,
            parents,
            author,
            timestamp,
            message: message.into(),
        };
        let hash = self.write_commit(&commit)?;
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: branch.clone(),
            before: Some(before),
            after: Some(hash),
        });
        journal.oplog_append = Some(OplogEntry {
            operation: OperationKind::Merge,
            branch,
            before: Some(before),
            after: Some(hash),
            timestamp,
            txn: Some(new_txn_id()),
        });
        journal.files.insert(REDO_FILE.to_owned(), None);
        self.execute_transaction(journal)?;
        Ok(hash)
    }

    pub fn merge_manifest(
        &self,
        branch: &str,
        other: &str,
        manifest: &Manifest,
        message: impl Into<String>,
        author: Author,
    ) -> Result<BlobHash> {
        self.merge_manifest_at(branch, other, manifest, message, author, now_unix())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn merge_manifest_at(
        &self,
        branch: &str,
        other: &str,
        manifest: &Manifest,
        message: impl Into<String>,
        author: Author,
        timestamp: i64,
    ) -> Result<BlobHash> {
        let _lock = self.lock()?;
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

        let tree = self.write_manifest(manifest)?;
        let primary = match manifest.files.values().next() {
            Some(snapshot) => *snapshot,
            None => self.primary_snapshot_for_empty_manifest(Some(before))?,
        };
        let commit = Commit {
            snapshot: primary,
            tree: Some(tree),
            parents,
            author,
            timestamp,
            message: message.into(),
        };
        let hash = self.write_commit(&commit)?;
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: branch.clone(),
            before: Some(before),
            after: Some(hash),
        });
        journal.oplog_append = Some(OplogEntry {
            operation: OperationKind::Merge,
            branch,
            before: Some(before),
            after: Some(hash),
            timestamp,
            txn: Some(new_txn_id()),
        });
        journal.files.insert(REDO_FILE.to_owned(), None);
        self.execute_transaction(journal)?;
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

    /// Writes one top-level control file under `.vgit/` through the transaction
    /// journal. Used by the CLI/MCP for config and merge-state persistence.
    pub fn write_control_file(&self, relative: &str, bytes: Option<&[u8]>) -> Result<()> {
        let _lock = self.lock()?;
        let content = match bytes {
            Some(bytes) => Some(
                String::from_utf8(bytes.to_vec())
                    .map_err(|_| Error::Serialize("control file is not UTF-8".to_owned()))?,
            ),
            None => None,
        };
        let mut journal = TransactionJournal::new();
        journal.files.insert(relative.to_owned(), content);
        self.execute_transaction(journal)
    }

    /// Undoes the most recent commit/branch/merge operation and stores it for a
    /// later redo.
    ///
    /// The branch ref, oplog truncation, and redo stack update are committed as
    /// one journalled transaction.
    pub fn undo_last(&self) -> Result<Option<OplogEntry>> {
        let _lock = self.lock()?;
        let mut entries = self.oplog()?;
        let Some(entry) = entries.pop() else {
            return Ok(None);
        };

        if let Some(hash) = entry.before {
            self.read_commit(hash)?;
        }
        let mut redo = self.read_redo_stack()?;
        redo.push(entry.clone());
        let redo_json = serde_json::to_string_pretty(&redo)?;

        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: entry.branch.clone(),
            before: entry.after,
            after: entry.before,
        });
        journal.oplog_remove_last = Some(entry.clone());
        journal.files.insert(REDO_FILE.to_owned(), Some(redo_json));
        self.execute_transaction(journal)?;
        Ok(Some(entry))
    }

    /// Re-applies the most recently undone operation. The redo stack is
    /// persisted in `.vgit/redo.json` and survives process restarts.
    pub fn redo_last(&self) -> Result<Option<OplogEntry>> {
        let _lock = self.lock()?;
        let mut redo = self.read_redo_stack()?;
        let Some(entry) = redo.pop() else {
            return Ok(None);
        };

        let mut replayed = entry.clone();
        replayed.txn = Some(new_txn_id());
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: entry.branch.clone(),
            before: entry.before,
            after: entry.after,
        });
        journal.oplog_append = Some(replayed);
        journal.files.insert(
            REDO_FILE.to_owned(),
            if redo.is_empty() {
                None
            } else {
                Some(serde_json::to_string_pretty(&redo)?)
            },
        );
        self.execute_transaction(journal)?;
        Ok(Some(entry))
    }

    fn read_redo_stack(&self) -> Result<Vec<OplogEntry>> {
        match fs::read(&self.redo_path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(Error::io(&self.redo_path, error)),
        }
    }

    fn execute_transaction(&self, journal: TransactionJournal) -> Result<()> {
        if journal.version != TXN_VERSION {
            return Err(Error::InvalidOperation(format!(
                "unsupported transaction version {}",
                journal.version
            )));
        }
        for relative in journal.files.keys() {
            self.control_file_path(relative)?;
        }
        self.write_txn_journal(&journal)?;
        crate::failpoint("store:txn-written");
        self.apply_transaction(&journal)?;
        self.remove_txn_journal()
    }

    fn write_txn_journal(&self, journal: &TransactionJournal) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(journal)?;
        write_atomic(&self.txn_path, &bytes)
    }

    fn recover_transaction(&self) -> Result<()> {
        if !self.txn_path.is_file() {
            return Ok(());
        }
        let bytes = fs::read(&self.txn_path).map_err(|error| Error::io(&self.txn_path, error))?;
        let journal: TransactionJournal = serde_json::from_slice(&bytes)?;
        if journal.version != TXN_VERSION {
            return Err(Error::InvalidOperation(format!(
                "unsupported transaction version {} in {}",
                journal.version,
                self.txn_path.display()
            )));
        }
        self.apply_transaction(&journal)?;
        self.remove_txn_journal()
    }

    fn apply_transaction(&self, journal: &TransactionJournal) -> Result<()> {
        for (relative, content) in &journal.files {
            let path = self.control_file_path(relative)?;
            match content {
                Some(content) => write_atomic(&path, content.as_bytes())?,
                None => match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(Error::io(&path, error)),
                },
            }
        }
        if let Some(branch) = &journal.branch {
            self.apply_branch_change(branch)?;
        }
        if let Some(entry) = &journal.oplog_remove_last {
            self.apply_oplog_remove(entry)?;
        }
        if let Some(entry) = &journal.oplog_append {
            self.apply_oplog_append(entry)?;
        }
        Ok(())
    }

    fn control_file_path(&self, relative: &str) -> Result<PathBuf> {
        let path = Path::new(relative);
        let mut components = path.components();
        let Some(Component::Normal(name)) = components.next() else {
            return Err(Error::InvalidOperation(format!(
                "invalid transaction control path {relative:?}"
            )));
        };
        if components.next().is_some() || name.is_empty() {
            return Err(Error::InvalidOperation(format!(
                "transaction control paths must be top-level .vgit files, got {relative:?}"
            )));
        }
        let name_string = name.to_string_lossy();
        if matches!(name_string.as_ref(), "txn.json" | "lock" | "oplog.jsonl")
            || name_string.starts_with('.')
        {
            return Err(Error::InvalidOperation(format!(
                "reserved repository file cannot be a control transaction: {relative:?}"
            )));
        }
        Ok(self.vgit_dir.join(name))
    }

    fn apply_branch_change(&self, change: &BranchChange) -> Result<()> {
        let current = self.branch_commit(&change.branch)?;
        if current == change.after {
            return Ok(());
        }
        if current != change.before {
            return Err(Error::ConcurrentModification(format!(
                "branch {:?} moved unexpectedly while applying transaction (expected {}, found {})",
                change.branch,
                display_head(change.before),
                display_head(current)
            )));
        }
        self.set_branch_ref_checked(&change.branch, change.before, change.after)
    }

    fn apply_oplog_append(&self, entry: &OplogEntry) -> Result<()> {
        let (mut entries, repair) = self.read_oplog_tolerant()?;
        let already_applied = match &entry.txn {
            Some(txn) => entries
                .iter()
                .any(|existing| existing.txn.as_deref() == Some(txn.as_str())),
            None => entries.last() == Some(entry),
        };
        if already_applied {
            if repair {
                self.write_oplog_entries(&entries)?;
            }
            return Ok(());
        }
        if repair {
            entries.push(entry.clone());
            self.write_oplog_entries(&entries)
        } else {
            self.append_op(entry.clone())
        }
    }

    fn apply_oplog_remove(&self, target: &OplogEntry) -> Result<()> {
        let (mut entries, repair) = self.read_oplog_tolerant()?;
        if entries.last() == Some(target) {
            entries.pop();
            return self.write_oplog_entries(&entries);
        }
        // The target is already absent: the crash happened after the oplog
        // rewrite. Just repair a partial trailing line if needed.
        if repair {
            self.write_oplog_entries(&entries)?;
        }
        Ok(())
    }

    fn read_oplog_tolerant(&self) -> Result<(Vec<OplogEntry>, bool)> {
        let bytes = match fs::read(&self.oplog_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Vec::new(), false));
            }
            Err(error) => return Err(Error::io(&self.oplog_path, error)),
        };
        let text = String::from_utf8(bytes)
            .map_err(|_| Error::NotFound("oplog is not valid UTF-8".to_owned()))?;
        let lines: Vec<&str> = text.split('\n').collect();
        let last_nonempty = lines.iter().rposition(|line| !line.trim().is_empty());
        let mut entries = Vec::new();
        let mut repair = !text.is_empty() && !text.ends_with('\n');
        for (index, line) in lines.iter().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<OplogEntry>(line) {
                Ok(entry) => entries.push(entry),
                Err(_) if Some(index) == last_nonempty && repair => {
                    repair = true;
                    break;
                }
                Err(error) => {
                    return Err(Error::NotFound(format!(
                        "malformed oplog entry on line {}: {error}",
                        index + 1
                    )));
                }
            }
        }
        Ok((entries, repair))
    }

    fn write_oplog_entries(&self, entries: &[OplogEntry]) -> Result<()> {
        let mut contents = Vec::new();
        for entry in entries {
            serde_json::to_writer(&mut contents, entry)?;
            contents.push(b'\n');
        }
        write_atomic(&self.oplog_path, &contents)
    }

    fn remove_txn_journal(&self) -> Result<()> {
        match fs::remove_file(&self.txn_path) {
            Ok(()) => {
                sync_parent(&self.txn_path)?;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(Error::io(&self.txn_path, error)),
        }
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
            .map_err(|error| Error::io(&self.oplog_path, error))?;
        file.sync_data()
            .map_err(|error| Error::io(&self.oplog_path, error))
    }

    fn set_branch_ref_checked(
        &self,
        branch: &str,
        expected: Option<BlobHash>,
        new: Option<BlobHash>,
    ) -> Result<()> {
        let path = self.ref_path(branch)?;
        let actual = self.branch_commit(branch)?;
        if actual != expected {
            return Err(Error::ConcurrentModification(format!(
                "branch {branch:?} moved unexpectedly (expected {}, found {})",
                display_head(expected),
                display_head(actual)
            )));
        }
        match new {
            Some(hash) => write_atomic(&path, format!("{hash}\n").as_bytes()),
            None => match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(Error::io(&path, error)),
            },
        }
    }

    fn ref_path(&self, branch: &str) -> Result<PathBuf> {
        let branch = validate_branch_name(branch)?;
        Ok(self.refs_dir.join(branch))
    }

    fn blob_path(&self, hash: BlobHash) -> PathBuf {
        self.blobs_dir.join(hash.to_hex())
    }
}

fn validate_manifest_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(Error::InvalidOperation(
            "manifest paths must not be empty".to_owned(),
        ));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir => {}
            _ => {
                return Err(Error::InvalidOperation(format!(
                    "manifest path {} must be repository-relative without traversal",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn display_head(head: Option<BlobHash>) -> String {
    head.map(|hash| hash.to_hex())
        .unwrap_or_else(|| "no commit".to_owned())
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
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| Error::io(&temp, error))?;
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&temp);
        return Err(Error::io(&temp, error));
    }
    drop(file);
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(Error::io(path, error));
    }
    sync_parent(path)?;
    Ok(())
}

fn new_txn_id() -> String {
    let counter = TXN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}-{counter}", std::process::id())
}

fn sync_parent(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let directory = match File::open(parent) {
        Ok(directory) => directory,
        Err(error) if is_benign_directory_sync_error(&error) => return Ok(()),
        Err(error) => return Err(Error::io(parent, error)),
    };
    match directory.sync_all() {
        Ok(()) => Ok(()),
        Err(error) if is_benign_directory_sync_error(&error) => Ok(()),
        Err(error) => Err(Error::io(parent, error)),
    }
}

fn is_benign_directory_sync_error(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        if matches!(error.kind(), std::io::ErrorKind::PermissionDenied)
            || matches!(error.raw_os_error(), Some(1 | 5 | 6 | 87))
        {
            return true;
        }
    }
    false
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{SceneGraph, SceneNode};
    use crate::ids::NodeId;

    fn graph() -> SceneGraph {
        let mut graph = SceneGraph::new("root", "group");
        graph
            .add_child(&NodeId::from("root"), SceneNode::new("shape", "rect"))
            .unwrap();
        graph
    }

    #[test]
    fn sync_parent_propagates_real_io_errors() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("file");
        fs::write(&file, b"x").unwrap();
        sync_parent(&file).unwrap();
        assert!(sync_parent(Path::new("/definitely/missing/vgit/file")).is_err());
    }

    #[test]
    fn branch_ref_compare_and_swap_rejects_unexpected_head() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let first = store
            .commit_at("main", &graph(), "first", Author::human("test"), 1)
            .unwrap();
        let error = store
            .set_branch_ref_checked("main", None, Some(first))
            .unwrap_err();
        assert!(matches!(error, Error::ConcurrentModification(_)));
        assert!(error.to_string().contains("moved unexpectedly"));
    }

    fn crash_graph() -> SceneGraph {
        let mut graph = SceneGraph::new("root", "group");
        graph
            .add_child(&NodeId::from("root"), SceneNode::new("crash-shape", "rect"))
            .unwrap();
        graph
    }

    fn prepare_commit_journal(
        store: &Store,
        message: &str,
        timestamp: i64,
    ) -> (TransactionJournal, BlobHash, OplogEntry) {
        let before = store.branch_commit("main").unwrap().unwrap();
        let graph = crash_graph();
        let snapshot = store.write_snapshot(&graph).unwrap();
        let commit = Commit {
            snapshot,
            tree: None,
            parents: vec![before],
            author: Author::human("crash-test"),
            timestamp,
            message: message.to_owned(),
        };
        let after = store.write_commit(&commit).unwrap();
        let entry = OplogEntry {
            operation: OperationKind::Commit,
            branch: "main".to_owned(),
            before: Some(before),
            after: Some(after),
            timestamp,
            txn: Some(new_txn_id()),
        };
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: "main".to_owned(),
            before: Some(before),
            after: Some(after),
        });
        journal.oplog_append = Some(entry.clone());
        journal.files.insert(REDO_FILE.to_owned(), None);
        (journal, after, entry)
    }

    #[test]
    fn recovers_commit_crash_after_txn_before_ref_update() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        store
            .commit_at("main", &crash_graph(), "base", Author::human("test"), 1)
            .unwrap();
        let (journal, after, entry) = prepare_commit_journal(&store, "crash", 2);
        store.write_txn_journal(&journal).unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.branch_commit("main").unwrap(), Some(after));
        assert!(!store.vgit_path().join(TXN_FILE).exists());
        let entries = store.oplog().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries.last().unwrap().txn, entry.txn);
    }

    #[test]
    fn recovers_commit_crash_after_ref_before_oplog() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let before = store
            .commit_at("main", &crash_graph(), "base", Author::human("test"), 1)
            .unwrap();
        let (journal, after, entry) = prepare_commit_journal(&store, "crash", 2);
        store.write_txn_journal(&journal).unwrap();
        store
            .set_branch_ref_checked("main", Some(before), Some(after))
            .unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.branch_commit("main").unwrap(), Some(after));
        let entries = store.oplog().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries.last().unwrap().txn, entry.txn);
    }

    #[test]
    fn recovers_commit_crash_after_oplog_before_txn_removal_without_duplicates() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let before = store
            .commit_at("main", &crash_graph(), "base", Author::human("test"), 1)
            .unwrap();
        let (journal, after, entry) = prepare_commit_journal(&store, "crash", 2);
        store.write_txn_journal(&journal).unwrap();
        store
            .set_branch_ref_checked("main", Some(before), Some(after))
            .unwrap();
        store.append_op(entry.clone()).unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.branch_commit("main").unwrap(), Some(after));
        assert!(!store.vgit_path().join(TXN_FILE).exists());
        let entries = store.oplog().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries
                .iter()
                .filter(|existing| existing.txn == entry.txn)
                .count(),
            1
        );
    }

    #[test]
    fn recovers_merge_crash_after_ref_before_oplog() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let base = store
            .commit_at("main", &crash_graph(), "base", Author::human("test"), 1)
            .unwrap();
        store.create_branch("feature", base).unwrap();
        let _feature_tip = store
            .commit_at(
                "feature",
                &crash_graph(),
                "feature",
                Author::human("test"),
                2,
            )
            .unwrap();
        let snapshot = store.write_snapshot(&crash_graph()).unwrap();
        let merge_commit = Commit {
            snapshot,
            tree: None,
            parents: vec![base, _feature_tip],
            author: Author::human("test"),
            timestamp: 3,
            message: "merge".to_owned(),
        };
        let after = store.write_commit(&merge_commit).unwrap();
        let entry = OplogEntry {
            operation: OperationKind::Merge,
            branch: "main".to_owned(),
            before: Some(base),
            after: Some(after),
            timestamp: 3,
            txn: Some(new_txn_id()),
        };
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: "main".to_owned(),
            before: Some(base),
            after: Some(after),
        });
        journal.oplog_append = Some(entry.clone());
        journal.files.insert(REDO_FILE.to_owned(), None);
        store.write_txn_journal(&journal).unwrap();
        store
            .set_branch_ref_checked("main", Some(base), Some(after))
            .unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.branch_commit("main").unwrap(), Some(after));
        assert!(
            store
                .oplog()
                .unwrap()
                .iter()
                .any(|existing| existing.txn == entry.txn)
        );
    }

    #[test]
    fn recovers_undo_crash_after_ref_before_oplog_and_redo_write() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let first = store
            .commit_at("main", &crash_graph(), "first", Author::human("test"), 1)
            .unwrap();
        let second = store
            .commit_at("main", &crash_graph(), "second", Author::human("test"), 2)
            .unwrap();
        let target = store.oplog().unwrap().last().cloned().unwrap();
        let mut redo = vec![target.clone()];
        let redo_json = serde_json::to_string_pretty(&redo).unwrap();
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: "main".to_owned(),
            before: Some(second),
            after: Some(first),
        });
        journal.oplog_remove_last = Some(target);
        journal.files.insert(REDO_FILE.to_owned(), Some(redo_json));
        store.write_txn_journal(&journal).unwrap();
        store
            .set_branch_ref_checked("main", Some(second), Some(first))
            .unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.branch_commit("main").unwrap(), Some(first));
        assert_eq!(store.oplog().unwrap().len(), 1);
        assert_eq!(store.read_redo_stack().unwrap().len(), 1);
        redo.clear();
    }

    #[test]
    fn recovers_file_only_control_transaction() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let mut journal = TransactionJournal::new();
        journal.files.insert(
            "config.json".to_owned(),
            Some("{\"head\":\"main\"}".to_owned()),
        );
        store.write_txn_journal(&journal).unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        let contents = fs::read_to_string(store.vgit_path().join("config.json")).unwrap();
        assert!(contents.contains("\"main\""));
        assert!(!store.vgit_path().join(TXN_FILE).exists());
    }

    #[test]
    fn recovers_merge_crash_after_txn_before_ref_update() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let base = store
            .commit_at("main", &crash_graph(), "base", Author::human("test"), 1)
            .unwrap();
        store.create_branch("feature", base).unwrap();
        let feature = store
            .commit_at(
                "feature",
                &crash_graph(),
                "feature",
                Author::human("test"),
                2,
            )
            .unwrap();
        let snapshot = store.write_snapshot(&crash_graph()).unwrap();
        let commit = Commit {
            snapshot,
            tree: None,
            parents: vec![base, feature],
            author: Author::human("test"),
            timestamp: 3,
            message: "merge".to_owned(),
        };
        let after = store.write_commit(&commit).unwrap();
        let entry = OplogEntry {
            operation: OperationKind::Merge,
            branch: "main".to_owned(),
            before: Some(base),
            after: Some(after),
            timestamp: 3,
            txn: Some(new_txn_id()),
        };
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: "main".to_owned(),
            before: Some(base),
            after: Some(after),
        });
        journal.oplog_append = Some(entry.clone());
        journal.files.insert(REDO_FILE.to_owned(), None);
        store.write_txn_journal(&journal).unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.branch_commit("main").unwrap(), Some(after));
        assert!(
            store
                .oplog()
                .unwrap()
                .iter()
                .any(|existing| existing.txn == entry.txn)
        );
    }

    #[test]
    fn recovers_undo_crash_after_txn_before_ref_update() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::init(directory.path()).unwrap();
        let first = store
            .commit_at("main", &crash_graph(), "first", Author::human("test"), 1)
            .unwrap();
        let second = store
            .commit_at("main", &crash_graph(), "second", Author::human("test"), 2)
            .unwrap();
        let target = store.oplog().unwrap().last().cloned().unwrap();
        let redo_json = serde_json::to_string_pretty(&vec![target.clone()]).unwrap();
        let mut journal = TransactionJournal::new();
        journal.branch = Some(BranchChange {
            branch: "main".to_owned(),
            before: Some(second),
            after: Some(first),
        });
        journal.oplog_remove_last = Some(target);
        journal.files.insert(REDO_FILE.to_owned(), Some(redo_json));
        store.write_txn_journal(&journal).unwrap();
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        assert_eq!(store.branch_commit("main").unwrap(), Some(first));
        assert_eq!(store.oplog().unwrap().len(), 1);
        assert_eq!(store.read_redo_stack().unwrap().len(), 1);
    }
}
