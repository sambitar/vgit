use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use vgit_core::{
    Author, BlobHash, Manifest, NodeId, OperationKind, PropValue, ResolutionChoice, SceneDiff,
    SceneGraph, diff, reconcile_ids,
};
use vgit_html::render_with_title;

use crate::paths::SafeRoot;
use crate::repo::{
    FileConflict, Format, MergeState, Repo, StoredResolution, find_merge_base, short_hash,
};

const AGENT_NAME: &str = "vgit-mcp";

pub(crate) struct Service {
    root: SafeRoot,
}

impl Service {
    pub(crate) fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = SafeRoot::new(path)?;
        Repo::open_at(root.root().to_path_buf()).with_context(|| {
            format!(
                "MCP repository root {} is not an initialized vgit repository",
                root.root().display()
            )
        })?;
        Ok(Self { root })
    }

    pub(crate) fn call(&self, name: &str, arguments: Value) -> Result<Value> {
        match name {
            "vgit_status" => self.status(parse_args(arguments, name)?),
            "vgit_log" => self.log(parse_args(arguments, name)?),
            "vgit_branch" => self.branch(parse_args(arguments, name)?),
            "vgit_switch" => self.switch(parse_args(arguments, name)?),
            "vgit_checkpoint" => self.checkpoint(parse_args(arguments, name)?),
            "vgit_diff" => self.diff(parse_args(arguments, name)?),
            "vgit_merge" => self.merge(parse_args(arguments, name)?),
            "vgit_cherry_pick_node" => self.cherry_pick(parse_args(arguments, name)?),
            "vgit_resolve_conflict" => self.resolve_conflict(parse_args(arguments, name)?),
            "vgit_undo" => self.undo(parse_args(arguments, name)?),
            other => bail!("unknown vgit MCP tool {other:?}"),
        }
    }

    fn repo(&self) -> Result<Repo> {
        Repo::open_at(self.root.root().to_path_buf())
    }

    fn head_commit(&self, repo: &Repo) -> Result<Option<BlobHash>> {
        repo.store
            .branch_commit(&repo.config.head)
            .with_context(|| format!("could not read branch '{}'", repo.config.head))
    }

    fn require_head(&self, repo: &Repo) -> Result<BlobHash> {
        self.head_commit(repo)?.ok_or_else(|| {
            anyhow!(
                "branch '{}' has no commits; run vgit_checkpoint first",
                repo.config.head
            )
        })
    }

    fn status(&self, _args: EmptyArgs) -> Result<Value> {
        let repo = self.repo()?;
        let head = self.head_commit(&repo)?;
        let state = repo.load_merge_state()?;
        let conflicts = match &state {
            Some(state) => repo.compute_merge_state(state)?.conflicts,
            None => Vec::new(),
        };
        let conflicts = conflicts_json(&conflicts)?;
        let conflict_count = conflicts.len();
        let tracked_files: Vec<Value> = repo
            .config
            .tracked_files
            .iter()
            .map(|(path, format)| {
                json!({
                    "path": path.to_string_lossy().replace('\\', "/"),
                    "format": format.id(),
                })
            })
            .collect();
        Ok(json!({
            "branch": repo.config.head,
            "head_commit": head.map(|hash| hash.to_hex()),
            "head_commit_short": head.map(short_hash),
            "tracked_files": tracked_files,
            "format": repo.config.tracked_files.values().next().map(|format| format.id()),
            "conflicts": conflicts,
            "conflict_count": conflict_count,
            "merge": state.map(|state| json!({
                "target_branch": state.target_branch,
                "base_commit": state.base_commit.to_hex(),
                "ours_commit": state.ours_commit.to_hex(),
                "theirs_commit": state.theirs_commit.to_hex(),
            })),
        }))
    }

    fn log(&self, args: LogArgs) -> Result<Value> {
        if args.limit == 0 || args.limit > 500 {
            bail!("limit must be between 1 and 500");
        }
        let repo = self.repo()?;
        let branch = repo.config.head.clone();
        let mut commits = Vec::new();
        if let Some(head) = self.head_commit(&repo)? {
            let mut queue = VecDeque::from([head]);
            let mut seen = BTreeSet::new();
            while let Some(hash) = queue.pop_front() {
                if commits.len() >= args.limit {
                    break;
                }
                if !seen.insert(hash) {
                    continue;
                }
                let commit = repo.store.read_commit(hash)?;
                commits.push(json!({
                    "id": hash.to_hex(),
                    "short_id": short_hash(hash),
                    "author": commit.author,
                    "timestamp": commit.timestamp,
                    "message": commit.message,
                    "parents": commit.parents.iter().map(|parent| parent.to_hex()).collect::<Vec<_>>(),
                }));
                queue.extend(commit.parents);
            }
        }
        Ok(json!({
            "branch": branch,
            "commits": commits,
            "count": commits.len(),
        }))
    }

    fn branch(&self, args: BranchArgs) -> Result<Value> {
        let repo = self.repo()?;
        if let Some(name) = args.name {
            let mut repo = repo;
            let _lock = repo.lock()?;
            repo.reload_config()?;
            repo.ensure_no_pending_merge()?;
            let commit = if let Some(from) = args.from {
                self.resolve_revision(&repo, &from)?
            } else {
                self.require_head(&repo)?
            };
            repo.store.create_branch(&name, commit)?;
            return Ok(json!({
                "branch": name,
                "head_commit": commit.to_hex(),
                "head_commit_short": short_hash(commit),
                "current": false,
            }));
        }

        let branches = repo.store.branches()?;
        let list: Vec<Value> = branches
            .into_iter()
            .map(|(name, commit)| {
                json!({
                    "name": name,
                    "head_commit": commit.to_hex(),
                    "head_commit_short": short_hash(commit),
                    "current": name == repo.config.head,
                })
            })
            .collect();
        Ok(json!({
            "branch": repo.config.head,
            "branches": list,
        }))
    }

    fn switch(&self, args: SwitchArgs) -> Result<Value> {
        let mut repo = self.repo()?;
        let _lock = repo.lock()?;
        repo.reload_config()?;
        repo.ensure_no_pending_merge()?;
        let commit = repo
            .store
            .branch_commit(&args.branch)?
            .ok_or_else(|| anyhow!("branch '{}' does not exist or has no commits", args.branch))?;
        let graphs = repo.graphs_at_commit(commit, None)?;
        repo.write_working_files(&graphs)?;
        let formats = formats_for_graphs(&repo, &graphs);
        repo.set_tracked_files(formats);
        repo.config.head = args.branch.clone();
        repo.save_config()?;
        let files = file_list(&graphs);
        Ok(json!({
            "branch": args.branch,
            "head_commit": commit.to_hex(),
            "head_commit_short": short_hash(commit),
            "files": files,
        }))
    }

    fn checkpoint(&self, args: CheckpointArgs) -> Result<Value> {
        if args.message.trim().is_empty() {
            bail!("message must not be empty");
        }
        let mut repo = self.repo()?;
        let _lock = repo.lock()?;
        repo.reload_config()?;
        repo.ensure_no_pending_merge()?;
        let branch = repo.config.head.clone();
        let previous = self.head_commit(&repo)?;
        let previous_manifest = match previous {
            Some(commit) => repo.manifest_at_commit(commit, None)?,
            None => Manifest::new(BTreeMap::new()),
        };

        let paths = if let Some(file) = args.file {
            let absolute = self
                .root
                .resolve_user_path(&file, true)
                .with_context(|| format!("checkpoint file {file:?} is not allowed"))?;
            let relative = relative_under_root(self.root.root(), &absolute)?;
            vec![repo.normalize_manifest_path(&relative)?]
        } else if !repo.config.tracked_files.is_empty() {
            repo.config.tracked_files.keys().cloned().collect()
        } else {
            bail!("no tracked files; provide a file or run vgit_checkpoint with file");
        };

        let mut manifest_files = previous_manifest.files.clone();
        let mut target_formats = BTreeMap::new();
        let mut parsed = Vec::new();
        for path in &paths {
            let (format, graph) = repo.read_working_graph(path)?;
            manifest_files.insert(path.clone(), repo.store.write_snapshot(&graph)?);
            target_formats.insert(path.clone(), format);
            parsed.push((path.clone(), graph));
        }
        let manifest = Manifest::new(manifest_files);
        let commit = repo.store.commit_manifest_at(
            &branch,
            &manifest,
            &args.message,
            Author::agent(AGENT_NAME),
            now_unix(),
        )?;

        let mut formats = repo.config.tracked_files.clone();
        formats.extend(target_formats);
        repo.set_tracked_files(formats);
        repo.save_config()?;

        let change_count = if let Some(previous) = previous {
            let previous_graphs = repo.graphs_at_commit(previous, None)?;
            Some(
                parsed
                    .iter()
                    .map(|(path, graph)| {
                        previous_graphs
                            .get(path)
                            .map(|previous| diff(previous, graph).len())
                            .unwrap_or(0)
                    })
                    .sum::<usize>(),
            )
        } else {
            None
        };
        Ok(json!({
            "branch": branch,
            "commit": commit.to_hex(),
            "commit_short": short_hash(commit),
            "message": args.message,
            "author": {"kind": "agent", "name": AGENT_NAME},
            "tracked_file": parsed.first().map(|(path, _)| path.to_string_lossy().replace('\\', "/")),
            "files": parsed.iter().map(|(path, graph)| json!({
                "path": path.to_string_lossy().replace('\\', "/"),
                "format": Format::for_graph(graph).id(),
            })).collect::<Vec<_>>(),
            "change_count": change_count,
        }))
    }

    fn diff(&self, args: DiffArgs) -> Result<Value> {
        let repo = self.repo()?;
        let from_commit = self.resolve_revision(&repo, &args.from)?;
        let to_commit = self.resolve_revision(&repo, &args.to)?;
        let from_manifest = repo.manifest_at_commit(from_commit, None)?;
        let to_manifest = repo.manifest_at_commit(to_commit, None)?;
        let from_graphs = repo.graphs_at_commit(from_commit, None)?;
        let to_graphs = repo.graphs_at_commit(to_commit, None)?;

        if let Some(raw_path) = &args.path {
            let path = self.normalize_user_relative(raw_path)?;
            let from_graph = from_graphs.get(&path);
            let to_graph = to_graphs.get(&path);
            if from_graph.is_none() && to_graph.is_none() {
                bail!("path {} is not present in either revision", path.display());
            }
            let status = file_status(from_graph, to_graph);
            let scene_diff = match (from_graph, to_graph) {
                (Some(from), Some(to)) => Some(diff(from, to)),
                _ => None,
            };
            let format = to_graph
                .map(Format::for_graph)
                .or_else(|| from_graph.map(Format::for_graph));
            let html_out = if let Some(raw) = args.html_out {
                match (from_graph, to_graph) {
                    (Some(from), Some(to)) => Some(
                        self.write_html_report(&repo, &raw, &path, from, to, &args.from, &args.to)?,
                    ),
                    _ => None,
                }
            } else {
                None
            };
            return Ok(json!({
                "from": {"revision": args.from, "commit": from_commit.to_hex()},
                "to": {"revision": args.to, "commit": to_commit.to_hex()},
                "path": path.to_string_lossy().replace('\\', "/"),
                "status": status,
                "format": format.map(|format| format.id()),
                "change_count": scene_diff.as_ref().map(SceneDiff::len).unwrap_or(0),
                "diff": scene_diff.as_ref().map(serde_json::to_value).transpose()?,
                "html_out": html_out,
            }));
        }

        let paths: BTreeSet<PathBuf> = from_manifest
            .files
            .keys()
            .chain(to_manifest.files.keys())
            .cloned()
            .collect();
        let mut changes = Vec::new();
        let mut total = 0usize;
        for path in paths {
            let from_graph = from_graphs.get(&path);
            let to_graph = to_graphs.get(&path);
            let status = file_status(from_graph, to_graph);
            let scene_diff = match (from_graph, to_graph) {
                (Some(from), Some(to)) => Some(diff(from, to)),
                _ => None,
            };
            let count = scene_diff.as_ref().map(SceneDiff::len).unwrap_or(0);
            if count == 0 && status == "unchanged" {
                continue;
            }
            total += count;
            let format = to_graph
                .map(Format::for_graph)
                .or_else(|| from_graph.map(Format::for_graph));
            changes.push(json!({
                "path": path.to_string_lossy().replace('\\', "/"),
                "status": status,
                "format": format.map(|format| format.id()),
                "change_count": count,
                "diff": scene_diff.as_ref().map(serde_json::to_value).transpose()?,
            }));
        }

        if changes.len() == 1 {
            let change = &changes[0];
            let path = PathBuf::from(change["path"].as_str().unwrap_or_default());
            let html_out = if let Some(raw) = args.html_out {
                match (from_graphs.get(&path), to_graphs.get(&path)) {
                    (Some(from), Some(to)) => Some(
                        self.write_html_report(&repo, &raw, &path, from, to, &args.from, &args.to)?,
                    ),
                    _ => Some(self.write_multi_html_reports(
                        &repo,
                        &raw,
                        &changes,
                        &from_graphs,
                        &to_graphs,
                        &args.from,
                        &args.to,
                    )?),
                }
            } else {
                None
            };
            return Ok(json!({
                "from": {"revision": args.from, "commit": from_commit.to_hex()},
                "to": {"revision": args.to, "commit": to_commit.to_hex()},
                "path": change["path"],
                "status": change["status"],
                "format": change["format"],
                "change_count": change["change_count"],
                "diff": change["diff"],
                "html_out": html_out,
            }));
        }

        let html_out = if let Some(raw) = args.html_out {
            Some(self.write_multi_html_reports(
                &repo,
                &raw,
                &changes,
                &from_graphs,
                &to_graphs,
                &args.from,
                &args.to,
            )?)
        } else {
            None
        };
        Ok(json!({
            "from": {"revision": args.from, "commit": from_commit.to_hex()},
            "to": {"revision": args.to, "commit": to_commit.to_hex()},
            "change_count": total,
            "files": changes,
            "html_out": html_out,
        }))
    }

    fn merge(&self, args: MergeArgs) -> Result<Value> {
        let mut repo = self.repo()?;
        let _lock = repo.lock()?;
        repo.reload_config()?;
        repo.ensure_no_pending_merge()?;
        let branch = repo.config.head.clone();
        if args.branch == branch {
            bail!("cannot merge branch '{branch}' into itself");
        }
        let ours_commit = self.require_head(&repo)?;
        let theirs_commit = repo
            .store
            .branch_commit(&args.branch)?
            .ok_or_else(|| anyhow!("branch '{}' does not exist or has no commits", args.branch))?;
        let base_commit = find_merge_base(&repo.store, ours_commit, theirs_commit)?;
        let message = args
            .message
            .unwrap_or_else(|| format!("Merge branch '{}' into '{branch}'", args.branch));
        let state = MergeState {
            branch: branch.clone(),
            target_branch: args.branch.clone(),
            base_commit,
            ours_commit,
            theirs_commit,
            tracked_file: None,
            message,
            author: Author::agent(AGENT_NAME),
            resolutions: Vec::new(),
        };
        let computation = repo.compute_merge_state(&state)?;
        repo.write_working_files(&computation.files)?;
        let formats = formats_for_graphs(&repo, &computation.files);
        repo.set_tracked_files(formats);
        repo.save_config()?;

        if computation.conflicts.is_empty() {
            let manifest = repo.manifest_for_graphs(&computation.files)?;
            let commit = repo.store.merge_manifest_at(
                &branch,
                &args.branch,
                &manifest,
                &state.message,
                Author::agent(AGENT_NAME),
                now_unix(),
            )?;
            return Ok(json!({
                "status": "clean",
                "branch": branch,
                "target_branch": args.branch,
                "merge_commit": commit.to_hex(),
                "merge_commit_short": short_hash(commit),
                "conflict_count": 0,
                "files": file_list(&computation.files),
            }));
        }

        repo.save_merge_state(&state)?;
        let conflicts = conflicts_json(&computation.conflicts)?;
        let conflict_count = conflicts.len();
        Ok(json!({
            "status": "conflict",
            "branch": branch,
            "target_branch": args.branch,
            "conflict_count": conflict_count,
            "conflicts": conflicts,
            "files": file_list(&computation.files),
            "message": "A valid provisional merge using 'ours' for conflicts is in the working files. Resolve with vgit_resolve_conflict.",
        }))
    }

    fn cherry_pick(&self, args: CherryPickArgs) -> Result<Value> {
        let mut repo = self.repo()?;
        let _lock = repo.lock()?;
        repo.reload_config()?;
        repo.ensure_no_pending_merge()?;
        let branch = repo.config.head.clone();
        if args.branch == branch {
            bail!("source branch must differ from the active branch");
        }
        let source_commit = repo
            .store
            .branch_commit(&args.branch)?
            .ok_or_else(|| anyhow!("branch '{}' does not exist or has no commits", args.branch))?;
        let ours_commit = self.require_head(&repo)?;
        let ours_manifest = repo.manifest_at_commit(ours_commit, None)?;
        let source_manifest = repo.manifest_at_commit(source_commit, None)?;

        let path = if let Some(raw) = args.path {
            self.normalize_user_relative(&raw)?
        } else if repo.config.tracked_files.len() == 1 {
            repo.config
                .tracked_files
                .keys()
                .next()
                .cloned()
                .expect("one tracked file")
        } else if repo.config.tracked_files.is_empty() {
            bail!("no tracked file is configured");
        } else {
            bail!("multiple files are tracked; specify `path` for vgit_cherry_pick_node");
        };

        let ours_snapshot = ours_manifest
            .files
            .get(&path)
            .ok_or_else(|| anyhow!("active branch does not track {}", path.display()))?;
        let source_snapshot = source_manifest
            .files
            .get(&path)
            .ok_or_else(|| anyhow!("source branch does not contain {}", path.display()))?;
        let before = repo.store.read_snapshot(*ours_snapshot)?;
        let mut source = repo.store.read_snapshot(*source_snapshot)?;
        reconcile_ids(&before, &mut source)?;
        let node_id = NodeId::from(args.node_id.clone());
        let mut graph = before.clone();
        let action = apply_node_from_source(&mut graph, &source, &node_id, args.include_subtree)?;
        let scene_diff = diff(&before, &graph);

        if scene_diff.is_empty() {
            return Ok(json!({
                "status": "unchanged",
                "branch": branch,
                "source_branch": args.branch,
                "path": path.to_string_lossy().replace('\\', "/"),
                "node_id": args.node_id,
                "include_subtree": args.include_subtree,
                "action": action,
                "commit": Value::Null,
                "change_count": 0,
                "diff": serde_json::to_value(&scene_diff)?,
            }));
        }

        repo.write_graph_file(&path, Format::for_graph(&graph), &graph)?;
        let mut manifest_files = ours_manifest.files.clone();
        manifest_files.insert(path.clone(), repo.store.write_snapshot(&graph)?);
        let manifest = Manifest::new(manifest_files);
        let commit = repo.store.commit_manifest_at(
            &branch,
            &manifest,
            args.message.unwrap_or_else(|| {
                format!(
                    "Cherry-pick node '{}' in {} from '{}'",
                    args.node_id,
                    path.display(),
                    args.branch
                )
            }),
            Author::agent(AGENT_NAME),
            now_unix(),
        )?;
        let mut formats = repo.config.tracked_files.clone();
        formats.insert(path.clone(), Format::for_graph(&graph));
        repo.set_tracked_files(formats);
        repo.save_config()?;
        Ok(json!({
            "status": "applied",
            "branch": branch,
            "source_branch": args.branch,
            "path": path.to_string_lossy().replace('\\', "/"),
            "node_id": args.node_id,
            "include_subtree": args.include_subtree,
            "action": action,
            "commit": commit.to_hex(),
            "commit_short": short_hash(commit),
            "change_count": scene_diff.len(),
            "diff": serde_json::to_value(&scene_diff)?,
        }))
    }

    fn resolve_conflict(&self, args: ResolveConflictArgs) -> Result<Value> {
        let mut repo = self.repo()?;
        let _lock = repo.lock()?;
        repo.reload_config()?;
        let mut state = repo
            .load_merge_state()?
            .ok_or_else(|| anyhow!("no merge is in progress"))?;
        if repo.store.branch_commit(&state.branch)? != Some(state.ours_commit)
            || repo.store.branch_commit(&state.target_branch)? != Some(state.theirs_commit)
        {
            bail!("branches moved after the merge started; run vgit_merge again");
        }

        let current = repo.compute_merge_state(&state)?;
        let Some(conflict) = current.conflicts.get(args.index).cloned() else {
            bail!(
                "conflict index {} is out of range ({} unresolved)",
                args.index,
                current.conflicts.len()
            );
        };

        let choice = match args.resolution {
            ResolutionMode::Ours => ResolutionChoice::Ours,
            ResolutionMode::Theirs => ResolutionChoice::Theirs,
            ResolutionMode::Custom => {
                if conflict.node_id.is_none() {
                    bail!("file-level conflicts can only use ours or theirs");
                }
                let value = args
                    .value
                    .ok_or_else(|| anyhow!("custom resolution requires a `value`"))?;
                ResolutionChoice::Value(custom_value(&conflict, value)?)
            }
        };
        state.resolutions.push(StoredResolution {
            path: Some(conflict.path.clone()),
            node_id: conflict.node_id.clone(),
            field: conflict.field.clone(),
            choice,
        });

        let result = repo.compute_merge_state(&state)?;
        repo.write_working_files(&result.files)?;
        let formats = formats_for_graphs(&repo, &result.files);
        repo.set_tracked_files(formats);
        repo.save_config()?;

        if result.conflicts.is_empty() {
            let manifest = repo.manifest_for_graphs(&result.files)?;
            let commit = repo.store.merge_manifest_at(
                &state.branch,
                &state.target_branch,
                &manifest,
                &state.message,
                state.author.clone(),
                now_unix(),
            )?;
            repo.clear_merge_state()?;
            Ok(json!({
                "status": "merged",
                "branch": state.branch,
                "target_branch": state.target_branch,
                "merge_commit": commit.to_hex(),
                "merge_commit_short": short_hash(commit),
                "conflict_count": 0,
                "remaining_conflicts": [],
                "files": file_list(&result.files),
            }))
        } else {
            repo.save_merge_state(&state)?;
            let remaining = conflicts_json(&result.conflicts)?;
            let count = remaining.len();
            Ok(json!({
                "status": "conflicts_remain",
                "branch": state.branch,
                "target_branch": state.target_branch,
                "resolved": {
                    "path": conflict.path.to_string_lossy().replace('\\', "/"),
                    "node_id": conflict.node_id.map(|id| id.into_string()),
                    "field": conflict.field,
                },
                "conflict_count": count,
                "remaining_conflicts": remaining,
                "files": file_list(&result.files),
            }))
        }
    }

    fn undo(&self, _args: EmptyArgs) -> Result<Value> {
        let mut repo = self.repo()?;
        let _lock = repo.lock()?;
        repo.reload_config()?;
        repo.ensure_no_pending_merge()?;
        let Some(entry) = repo.store.undo_last()? else {
            return Ok(json!({
                "undone": Value::Null,
                "head_commit": self.head_commit(&repo)?.map(|hash| hash.to_hex()),
            }));
        };

        let mut files = Vec::new();
        let mut warning = Value::Null;
        if entry.branch == repo.config.head
            && matches!(
                entry.operation,
                OperationKind::Commit | OperationKind::Merge
            )
        {
            if let Some(commit) = repo.store.branch_commit(&repo.config.head)? {
                match (|| -> Result<Vec<Value>> {
                    let graphs = repo.graphs_at_commit(commit, None)?;
                    repo.write_working_files(&graphs)?;
                    let formats = formats_for_graphs(&repo, &graphs);
                    repo.set_tracked_files(formats);
                    repo.save_config()?;
                    Ok(file_list(&graphs))
                })() {
                    Ok(updated) => files = updated,
                    Err(error) => warning = Value::String(format!("{error:#}")),
                }
            }
        }

        Ok(json!({
            "undone": serde_json::to_value(entry)?,
            "head_commit": self.head_commit(&repo)?.map(|hash| hash.to_hex()),
            "files": files,
            "working_file_updated": !files.is_empty() && warning.is_null(),
            "warning": warning,
        }))
    }

    fn resolve_revision(&self, repo: &Repo, revision: &str) -> Result<BlobHash> {
        if revision.trim().is_empty() {
            bail!("revision must not be empty");
        }
        if revision == "HEAD" {
            return self.require_head(repo);
        }
        if let Some(hash) = repo.store.branch_commit(revision)? {
            return Ok(hash);
        }
        if revision.len() == 64 {
            let hash = BlobHash::from_hex(revision)?;
            if repo.store.read_commit(hash).is_ok() {
                return Ok(hash);
            }
        }
        self.resolve_prefix(repo, revision)
    }

    fn resolve_prefix(&self, repo: &Repo, prefix: &str) -> Result<BlobHash> {
        if prefix.len() < 4
            || !prefix
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            bail!("unknown revision {prefix:?}");
        }
        let normalized = prefix.to_ascii_lowercase();
        let mut seen = BTreeSet::new();
        let mut matches = BTreeSet::new();
        let mut queue: VecDeque<BlobHash> = repo.store.branches()?.into_values().collect();
        while let Some(hash) = queue.pop_front() {
            if !seen.insert(hash) {
                continue;
            }
            if hash.to_hex().starts_with(&normalized) {
                matches.insert(hash);
            }
            let commit = repo.store.read_commit(hash)?;
            queue.extend(commit.parents);
        }
        match matches.len() {
            1 => Ok(*matches.iter().next().expect("one match")),
            0 => bail!("unknown revision {prefix:?}"),
            _ => bail!("ambiguous revision prefix {prefix:?}"),
        }
    }

    fn normalize_user_relative(&self, raw: &str) -> Result<PathBuf> {
        let absolute = self.root.resolve_user_path(raw, false)?;
        relative_under_root(self.root.root(), &absolute)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_html_report(
        &self,
        repo: &Repo,
        raw_out: &str,
        path: &Path,
        from: &SceneGraph,
        to: &SceneGraph,
        from_rev: &str,
        to_rev: &str,
    ) -> Result<String> {
        let absolute = self
            .root
            .resolve_user_path(raw_out, false)
            .with_context(|| format!("html_out path {raw_out:?} is not allowed"))?;
        let format = repo
            .format_for_path(path)
            .unwrap_or_else(|| Format::for_graph(to));
        let base =
            String::from_utf8(format.serialize(from)?).context("base document is not UTF-8")?;
        let target =
            String::from_utf8(format.serialize(to)?).context("target document is not UTF-8")?;
        let scene_diff = diff(from, to);
        let title = format!("vgit diff {from_rev} → {to_rev} · {}", path.display());
        let html = render_with_title(&base, &target, &scene_diff, &[], &title);
        self.root.ensure_parent(&absolute)?;
        fs::write(&absolute, html)
            .with_context(|| format!("could not write {}", absolute.display()))?;
        Ok(relative_under_root(self.root.root(), &absolute)?
            .to_string_lossy()
            .replace('\\', "/"))
    }

    #[allow(clippy::too_many_arguments)]
    fn write_multi_html_reports(
        &self,
        repo: &Repo,
        raw_out: &str,
        changes: &[Value],
        from_graphs: &BTreeMap<PathBuf, SceneGraph>,
        to_graphs: &BTreeMap<PathBuf, SceneGraph>,
        from_rev: &str,
        to_rev: &str,
    ) -> Result<String> {
        let directory = self
            .root
            .resolve_user_path(raw_out, false)
            .with_context(|| format!("html_out path {raw_out:?} is not allowed"))?;
        if directory.exists() && !directory.is_dir() {
            bail!("html_out must be a directory for a multi-file diff");
        }
        fs::create_dir_all(&directory)
            .with_context(|| format!("could not create {}", directory.display()))?;
        let canonical = fs::canonicalize(&directory)?;
        if !canonical.starts_with(self.root.root()) {
            bail!("html_out directory escapes the repository sandbox");
        }

        let mut links = String::new();
        for change in changes {
            let path = PathBuf::from(change["path"].as_str().unwrap_or_default());
            let status = change["status"].as_str().unwrap_or("changed");
            let file_name = format!(
                "{}.html",
                path.to_string_lossy()
                    .replace(['/', '\\'], "__")
                    .replace("..", "__")
            );
            let target_path = directory.join(&file_name);
            let mut link = None;
            if let (Some(from), Some(to)) = (from_graphs.get(&path), to_graphs.get(&path)) {
                let format = repo
                    .format_for_path(&path)
                    .unwrap_or_else(|| Format::for_graph(to));
                let base = String::from_utf8(format.serialize(from)?)?;
                let target = String::from_utf8(format.serialize(to)?)?;
                let scene_diff = diff(from, to);
                let title = format!("vgit diff {from_rev} → {to_rev} · {}", path.display());
                let html = render_with_title(&base, &target, &scene_diff, &[], &title);
                fs::write(&target_path, html)?;
                link = Some(file_name);
            }
            let label = format!(
                "<li><code>{}</code> — {} ({})</li>",
                escape_html(&path.to_string_lossy()),
                escape_html(status),
                change["change_count"].as_u64().unwrap_or(0)
            );
            links.push_str(&match link {
                Some(file_name) => label.replace(
                    "</li>",
                    &format!(
                        " <a href=\"{}\">open report</a></li>",
                        escape_html(&file_name)
                    ),
                ),
                None => label,
            });
        }

        let index = format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>vgit multi-file diff</title><style>body{{font-family:system-ui,sans-serif;max-width:960px;margin:2rem auto;padding:0 1rem;line-height:1.6}}code{{background:#eef1f7;padding:.1rem .3rem;border-radius:4px}}</style></head><body><h1>vgit multi-file diff</h1><p>{from_rev} → {to_rev}</p><ul>{links}</ul></body></html>",
            from_rev = escape_html(from_rev),
            to_rev = escape_html(to_rev),
            links = links
        );
        fs::write(directory.join("index.html"), index)?;
        Ok(relative_under_root(self.root.root(), &directory)?
            .to_string_lossy()
            .replace('\\', "/")
            .to_string())
    }
}

fn parse_args<T: DeserializeOwned>(arguments: Value, tool: &str) -> Result<T> {
    let arguments = if arguments.is_null() {
        json!({})
    } else {
        arguments
    };
    serde_json::from_value(arguments).with_context(|| format!("invalid arguments for {tool}"))
}

fn file_status(from: Option<&SceneGraph>, to: Option<&SceneGraph>) -> &'static str {
    match (from, to) {
        (Some(_), Some(_)) => "modified",
        (None, Some(_)) => "added",
        (Some(_), None) => "removed",
        (None, None) => "unchanged",
    }
}

fn file_list(files: &BTreeMap<PathBuf, SceneGraph>) -> Vec<Value> {
    files
        .iter()
        .map(|(path, graph)| {
            json!({
                "path": path.to_string_lossy().replace('\\', "/"),
                "format": Format::for_graph(graph).id(),
            })
        })
        .collect()
}

fn formats_for_graphs(
    repo: &Repo,
    graphs: &BTreeMap<PathBuf, SceneGraph>,
) -> BTreeMap<PathBuf, Format> {
    graphs
        .iter()
        .map(|(path, graph)| {
            (
                path.clone(),
                repo.format_for_path(path)
                    .unwrap_or_else(|| Format::for_graph(graph)),
            )
        })
        .collect()
}

fn relative_under_root(root: &Path, path: &Path) -> Result<PathBuf> {
    path.strip_prefix(root)
        .map(Path::to_path_buf)
        .map_err(|_| anyhow!("path {} is outside the repository", path.display()))
}

fn conflicts_json(conflicts: &[FileConflict]) -> Result<Vec<Value>> {
    conflicts
        .iter()
        .enumerate()
        .map(|(index, conflict)| {
            Ok(json!({
                "index": index,
                "path": conflict.path.to_string_lossy().replace('\\', "/"),
                "node_id": conflict.node_id.as_ref().map(|id| id.as_str()),
                "field": conflict.field,
                "base": option_prop_json(&conflict.base)?,
                "ours": option_prop_json(&conflict.ours)?,
                "theirs": option_prop_json(&conflict.theirs)?,
            }))
        })
        .collect()
}

fn option_prop_json(value: &Option<PropValue>) -> Result<Value> {
    match value {
        Some(value) => serde_json::to_value(value).map_err(Into::into),
        None => Ok(Value::Null),
    }
}

fn custom_value(conflict: &FileConflict, value: Value) -> Result<PropValue> {
    let color_field = conflict.field.starts_with("prop:")
        && [&conflict.base, &conflict.ours, &conflict.theirs]
            .iter()
            .any(|value| matches!(value, Some(PropValue::Color(_))));
    let prop = json_to_prop(value, color_field)?;
    prop.validate()?;
    Ok(prop)
}

fn json_to_prop(value: Value, string_as_color: bool) -> Result<PropValue> {
    match value {
        Value::Null => Ok(PropValue::Null),
        Value::Bool(value) => Ok(PropValue::Bool(value)),
        Value::Number(value) => {
            let number = value
                .as_f64()
                .filter(|number| number.is_finite())
                .ok_or_else(|| anyhow!("number is not a finite f64"))?;
            Ok(PropValue::Number(number))
        }
        Value::String(value) => {
            if string_as_color && value.trim_start().starts_with('#') {
                Ok(PropValue::Color(value))
            } else {
                Ok(PropValue::String(value))
            }
        }
        Value::Array(values) => Ok(PropValue::List(
            values
                .into_iter()
                .map(|value| json_to_prop(value, false))
                .collect::<Result<Vec<_>>>()?,
        )),
        Value::Object(values) => {
            const TAGS: &[&str] = &["null", "bool", "number", "string", "color", "list", "map"];
            if values.len() == 1 {
                if let Some(key) = values.keys().next() {
                    if TAGS.contains(&key.as_str()) {
                        return serde_json::from_value(Value::Object(values))
                            .context("invalid tagged PropValue");
                    }
                }
            }
            let mut map = BTreeMap::new();
            for (key, value) in values {
                map.insert(key, json_to_prop(value, false)?);
            }
            Ok(PropValue::Map(map))
        }
    }
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn apply_node_from_source(
    target: &mut SceneGraph,
    source: &SceneGraph,
    node_id: &NodeId,
    include_subtree: bool,
) -> Result<&'static str> {
    if target.root != source.root {
        bail!(
            "source root {:?} does not match active root {:?}",
            source.root,
            target.root
        );
    }
    let source_node = source.nodes.get(node_id);
    let target_node = target.nodes.get(node_id);

    match (source_node, target_node) {
        (None, None) => {
            bail!("node {node_id:?} exists in neither the source nor the active branch")
        }
        (None, Some(_)) => {
            if node_id == &target.root {
                bail!("the root node cannot be removed");
            }
            target.remove_subtree(node_id)?;
            target.validate()?;
            Ok("removed")
        }
        (Some(_), None) => {
            let source_parent = source.nodes[node_id]
                .parent
                .clone()
                .ok_or_else(|| anyhow!("cannot insert a second root node"))?;
            if !target.nodes.contains_key(&source_parent) {
                bail!("source parent {source_parent:?} is not present on the active branch");
            }
            let index = source.nodes[&source_parent]
                .children
                .iter()
                .position(|child| child == node_id)
                .unwrap_or(0);
            insert_source_subtree(
                target,
                source,
                node_id,
                &source_parent,
                index,
                include_subtree,
            )?;
            target.validate()?;
            Ok("applied")
        }
        (Some(source_node), Some(_)) if !include_subtree => {
            let target_node = target
                .nodes
                .get_mut(node_id)
                .expect("target node exists in this match arm");
            target_node.kind = source_node.kind.clone();
            target_node.props = source_node.props.clone();
            target_node.assets = source_node.assets.clone();
            target.validate()?;
            Ok("applied")
        }
        (Some(source_root), Some(_)) if node_id == &target.root => {
            let descendants = source.subtree_ids(node_id);
            target.nodes.retain(|id, _| id == node_id);
            {
                let root = target
                    .nodes
                    .get_mut(node_id)
                    .expect("active root is retained");
                root.kind = source_root.kind.clone();
                root.props = source_root.props.clone();
                root.assets = source_root.assets.clone();
                root.children = source_root.children.clone();
                root.parent = None;
            }
            for id in descendants.into_iter().skip(1) {
                if target.nodes.contains_key(&id) {
                    bail!("source subtree node {id:?} collides with the active graph");
                }
                target.nodes.insert(id.clone(), source.nodes[&id].clone());
            }
            target.validate()?;
            Ok("applied")
        }
        (Some(_), Some(target_node)) => {
            let parent = target_node
                .parent
                .clone()
                .ok_or_else(|| anyhow!("non-root node has no parent"))?;
            let index = target.nodes[&parent]
                .children
                .iter()
                .position(|child| child == node_id)
                .unwrap_or(0);
            target.remove_subtree(node_id)?;
            insert_source_subtree(target, source, node_id, &parent, index, true)?;
            target.validate()?;
            Ok("applied")
        }
    }
}

fn insert_source_subtree(
    target: &mut SceneGraph,
    source: &SceneGraph,
    node_id: &NodeId,
    parent: &NodeId,
    index: usize,
    include_subtree: bool,
) -> Result<()> {
    let ids = if include_subtree {
        source.subtree_ids(node_id)
    } else {
        vec![node_id.clone()]
    };
    for id in &ids {
        if target.nodes.contains_key(id) {
            bail!("source subtree node {id:?} collides with the active graph");
        }
    }

    for id in &ids {
        let mut node = source.nodes[id].clone();
        if id == node_id {
            node.parent = Some(parent.clone());
            if !include_subtree {
                node.children.clear();
            }
        }
        target.nodes.insert(id.clone(), node);
    }

    let parent_node = target
        .nodes
        .get_mut(parent)
        .ok_or_else(|| anyhow!("parent {parent:?} does not exist"))?;
    let insertion_index = index.min(parent_node.children.len());
    parent_node
        .children
        .insert(insertion_index, node_id.clone());
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogArgs {
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    20
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchArgs {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    from: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchArgs {
    branch: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointArgs {
    message: String,
    #[serde(default)]
    file: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffArgs {
    from: String,
    to: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    html_out: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeArgs {
    branch: String,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CherryPickArgs {
    branch: String,
    node_id: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default = "default_true")]
    include_subtree: bool,
    #[serde(default)]
    message: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveConflictArgs {
    index: usize,
    resolution: ResolutionMode,
    #[serde(default)]
    value: Option<Value>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ResolutionMode {
    Ours,
    Theirs,
    Custom,
}

#[cfg(test)]
mod tests {
    use super::*;
    use vgit_core::{NodeId, SceneNode};

    fn tree(group_fill: &str, child_fill: &str) -> SceneGraph {
        let mut graph = SceneGraph::new("root", "group");
        graph
            .add_child(&NodeId::from("root"), SceneNode::new("header", "group"))
            .unwrap();
        graph
            .add_child(&NodeId::from("header"), SceneNode::new("logo", "rect"))
            .unwrap();
        graph
            .set_prop(
                &NodeId::from("header"),
                "fill",
                PropValue::color(group_fill),
            )
            .unwrap();
        graph
            .set_prop(&NodeId::from("logo"), "fill", PropValue::color(child_fill))
            .unwrap();
        graph
    }

    #[test]
    fn cherry_pick_without_subtree_updates_only_the_node() {
        let source = tree("#ff0000", "#0000ff");
        let mut target = tree("#000000", "#111111");
        apply_node_from_source(&mut target, &source, &NodeId::from("header"), false).unwrap();
        target.validate().unwrap();
        assert_eq!(
            target.node(&NodeId::from("header")).unwrap().props["fill"],
            PropValue::color("#ff0000")
        );
        assert_eq!(
            target.node(&NodeId::from("logo")).unwrap().props["fill"],
            PropValue::color("#111111")
        );
    }

    #[test]
    fn cherry_pick_with_subtree_replaces_descendants() {
        let source = tree("#ff0000", "#0000ff");
        let mut target = tree("#000000", "#111111");
        apply_node_from_source(&mut target, &source, &NodeId::from("header"), true).unwrap();
        target.validate().unwrap();
        assert_eq!(
            target.node(&NodeId::from("logo")).unwrap().props["fill"],
            PropValue::color("#0000ff")
        );
    }

    #[test]
    fn cherry_pick_can_remove_a_node_that_is_absent_from_the_source() {
        let source = SceneGraph::new("root", "group");
        let mut target = tree("#000000", "#111111");
        let action =
            apply_node_from_source(&mut target, &source, &NodeId::from("header"), true).unwrap();
        assert_eq!(action, "removed");
        assert!(target.node(&NodeId::from("header")).is_none());
        target.validate().unwrap();
    }
}
