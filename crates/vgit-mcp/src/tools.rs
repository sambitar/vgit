use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use vgit_core::{
    Author, BlobHash, Conflict, NodeId, OperationKind, PropValue, ResolutionChoice, SceneGraph,
    diff, merge as semantic_merge,
};
use vgit_html::render_with_title;

use crate::paths::SafeRoot;
use crate::repo::{Format, MergeState, Repo, StoredResolution, find_merge_base, short_hash};

const AGENT_NAME: &str = "vgit-mcp";

pub(crate) struct Service {
    root: SafeRoot,
}

impl Service {
    pub(crate) fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = SafeRoot::new(path)?;
        // Fail fast if the MCP server is not pointed at a real vgit repository.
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

    fn tracked_path(&self, repo: &Repo, must_exist: bool) -> Result<PathBuf> {
        let path = repo
            .config
            .tracked_file
            .as_ref()
            .ok_or_else(|| anyhow!("no tracked file; run vgit_checkpoint with a file first"))?;
        self.root.resolve(path, must_exist).with_context(|| {
            format!(
                "tracked file {} is outside the repository sandbox",
                path.display()
            )
        })
    }

    fn tracked_relative(&self, path: &Path) -> PathBuf {
        PathBuf::from(self.root.relative_display(path))
    }

    fn write_graph(&self, path: &Path, format: Format, graph: &SceneGraph) -> Result<()> {
        let bytes = format.serialize(graph)?;
        self.root.ensure_parent(path)?;
        fs::write(path, bytes).with_context(|| format!("could not write {}", path.display()))
    }

    fn state_format(&self, repo: &Repo, state: &MergeState) -> Result<Format> {
        if let Some(format) = Format::from_path(&state.tracked_file) {
            return Ok(format);
        }
        if let Some(format) = repo.config.tracked_format {
            return Ok(format);
        }
        let path = self.root.resolve(&state.tracked_file, false)?;
        if path.is_file() {
            let bytes =
                fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
            return Format::detect(&path, &bytes);
        }
        bail!("cannot determine the merge file format")
    }

    fn status(&self, _args: EmptyArgs) -> Result<Value> {
        let repo = self.repo()?;
        let head = self.head_commit(&repo)?;
        let state = repo.load_merge_state()?;
        let conflicts = if let Some(state) = &state {
            repo.recompute_merge_state(state)?.conflicts
        } else {
            Vec::new()
        };
        let conflicts = conflicts_json(&conflicts)?;
        let conflict_count = conflicts.len();
        Ok(json!({
            "branch": repo.config.head,
            "head_commit": head.map(|hash| hash.to_hex()),
            "head_commit_short": head.map(short_hash),
            "tracked_file": repo.config.tracked_file.as_ref().map(|path| path.to_string_lossy().to_string()),
            "format": repo.config.tracked_format.map(|format| format.id()),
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
                if commits.len() >= args.limit || !seen.insert(hash) {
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
            repo.ensure_no_pending_merge()?;
            let commit = if let Some(from) = args.from {
                self.resolve_revision(&repo, &from)?.0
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
        repo.ensure_no_pending_merge()?;
        let commit = repo
            .store
            .branch_commit(&args.branch)?
            .ok_or_else(|| anyhow!("branch '{}' does not exist or has no commits", args.branch))?;
        let tracked = self.tracked_path(&repo, false)?;
        let graph = repo.graph_at_commit(commit)?;
        let format = repo.format_for_tracked()?;
        self.write_graph(&tracked, format, &graph)?;
        repo.config.head = args.branch.clone();
        repo.save_config()?;
        Ok(json!({
            "branch": args.branch,
            "head_commit": commit.to_hex(),
            "head_commit_short": short_hash(commit),
            "tracked_file": self.root.relative_display(&tracked),
            "format": format.id(),
        }))
    }

    fn checkpoint(&self, args: CheckpointArgs) -> Result<Value> {
        if args.message.trim().is_empty() {
            bail!("message must not be empty");
        }
        let mut repo = self.repo()?;
        repo.ensure_no_pending_merge()?;
        let branch = repo.config.head.clone();
        let previous = self.head_commit(&repo)?;
        let path = match args.file {
            Some(file) => self
                .root
                .resolve_user_path(&file, true)
                .with_context(|| format!("checkpoint file {file:?} is not allowed"))?,
            None => self.tracked_path(&repo, true)?,
        };
        let bytes =
            fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
        let format = Format::detect(&path, &bytes)?;
        let graph = format.parse(&bytes, &path)?;
        let commit =
            repo.store
                .commit(&branch, &graph, &args.message, Author::agent(AGENT_NAME))?;

        repo.config.tracked_file = Some(self.tracked_relative(&path));
        repo.config.tracked_format = Some(format);
        repo.save_config()?;

        let change_count = match previous {
            Some(previous) => Some(diff(&repo.graph_at_commit(previous)?, &graph).len()),
            None => None,
        };
        Ok(json!({
            "branch": branch,
            "commit": commit.to_hex(),
            "commit_short": short_hash(commit),
            "message": args.message,
            "author": {"kind": "agent", "name": AGENT_NAME},
            "tracked_file": self.root.relative_display(&path),
            "format": format.id(),
            "change_count": change_count,
        }))
    }

    fn diff(&self, args: DiffArgs) -> Result<Value> {
        let repo = self.repo()?;
        let (from_commit, base_graph) = self.resolve_revision(&repo, &args.from)?;
        let (to_commit, target_graph) = self.resolve_revision(&repo, &args.to)?;
        let scene_diff = diff(&base_graph, &target_graph);
        let format = format_for_graphs(&repo, &base_graph, &target_graph);

        let html_out = if let Some(raw) = args.html_out {
            let path = self
                .root
                .resolve_user_path(&raw, false)
                .with_context(|| format!("html_out path {raw:?} is not allowed"))?;
            let base = format.serialize(&base_graph)?;
            let target = format.serialize(&target_graph)?;
            let base = String::from_utf8(base).context("base document is not UTF-8")?;
            let target = String::from_utf8(target).context("target document is not UTF-8")?;
            let title = format!("vgit diff {} → {}", args.from, args.to);
            let html = render_with_title(&base, &target, &scene_diff, &[], &title);
            self.root.ensure_parent(&path)?;
            fs::write(&path, html)
                .with_context(|| format!("could not write {}", path.display()))?;
            Some(self.root.relative_display(&path))
        } else {
            None
        };

        Ok(json!({
            "from": {"revision": args.from, "commit": from_commit.to_hex()},
            "to": {"revision": args.to, "commit": to_commit.to_hex()},
            "format": format.id(),
            "change_count": scene_diff.len(),
            "diff": serde_json::to_value(&scene_diff)?,
            "html_out": html_out,
        }))
    }

    fn merge(&self, args: MergeArgs) -> Result<Value> {
        let repo = self.repo()?;
        repo.ensure_no_pending_merge()?;
        let branch = repo.config.head.clone();
        if args.branch == branch {
            bail!("cannot merge branch '{branch}' into itself");
        }
        let tracked = self.tracked_path(&repo, false)?;
        let ours_commit = self.require_head(&repo)?;
        let theirs_commit = repo
            .store
            .branch_commit(&args.branch)?
            .ok_or_else(|| anyhow!("branch '{}' does not exist or has no commits", args.branch))?;
        let base_commit = find_merge_base(&repo.store, ours_commit, theirs_commit)?;
        let base = repo.graph_at_commit(base_commit)?;
        let ours = repo.graph_at_commit(ours_commit)?;
        let theirs = repo.graph_at_commit(theirs_commit)?;
        let result = semantic_merge(&base, &ours, &theirs).context("semantic merge failed")?;
        let format = repo.format_for_tracked()?;
        self.write_graph(&tracked, format, &result.graph)?;

        let message = args
            .message
            .unwrap_or_else(|| format!("Merge branch '{}' into '{branch}'", args.branch));
        if result.conflicts.is_empty() {
            let commit = repo.store.merge(
                &branch,
                &args.branch,
                &result.graph,
                &message,
                Author::agent(AGENT_NAME),
            )?;
            return Ok(json!({
                "status": "clean",
                "branch": branch,
                "target_branch": args.branch,
                "merge_commit": commit.to_hex(),
                "merge_commit_short": short_hash(commit),
                "conflict_count": 0,
                "working_file": self.root.relative_display(&tracked),
            }));
        }

        let state = MergeState {
            branch: branch.clone(),
            target_branch: args.branch.clone(),
            base_commit,
            ours_commit,
            theirs_commit,
            tracked_file: self.tracked_relative(&tracked),
            message,
            author: Author::agent(AGENT_NAME),
            resolutions: Vec::new(),
        };
        repo.save_merge_state(&state)?;
        let conflicts = conflicts_json(&result.conflicts)?;
        let conflict_count = conflicts.len();
        Ok(json!({
            "status": "conflict",
            "branch": branch,
            "target_branch": args.branch,
            "conflict_count": conflict_count,
            "conflicts": conflicts,
            "working_file": self.root.relative_display(&tracked),
            "message": "A valid provisional merge using 'ours' for conflicts is in the working file. Resolve with vgit_resolve_conflict.",
        }))
    }

    fn cherry_pick(&self, args: CherryPickArgs) -> Result<Value> {
        let repo = self.repo()?;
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
        let tracked = self.tracked_path(&repo, false)?;
        let format = repo.format_for_tracked()?;
        let source = repo.graph_at_commit(source_commit)?;
        let node_id = NodeId::from(args.node_id.clone());
        let before = repo.graph_at_commit(ours_commit)?;
        let mut graph = before.clone();
        let action = apply_node_from_source(&mut graph, &source, &node_id, args.include_subtree)?;
        let scene_diff = diff(&before, &graph);

        if scene_diff.is_empty() {
            return Ok(json!({
                "status": "unchanged",
                "branch": branch,
                "source_branch": args.branch,
                "node_id": args.node_id,
                "include_subtree": args.include_subtree,
                "action": action,
                "commit": Value::Null,
                "change_count": 0,
                "diff": serde_json::to_value(&scene_diff)?,
            }));
        }

        self.write_graph(&tracked, format, &graph)?;
        let commit = repo.store.commit(
            &branch,
            &graph,
            args.message.unwrap_or_else(|| {
                format!("Cherry-pick node '{}' from '{}'", args.node_id, args.branch)
            }),
            Author::agent(AGENT_NAME),
        )?;
        Ok(json!({
            "status": "applied",
            "branch": branch,
            "source_branch": args.branch,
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
        let repo = self.repo()?;
        let mut state = repo
            .load_merge_state()?
            .ok_or_else(|| anyhow!("no merge is in progress"))?;
        if repo.store.branch_commit(&state.branch)? != Some(state.ours_commit)
            || repo.store.branch_commit(&state.target_branch)? != Some(state.theirs_commit)
        {
            bail!("branches moved after the merge started; run vgit_merge again");
        }

        let current = repo.recompute_merge_state(&state)?;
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
                let value = args
                    .value
                    .ok_or_else(|| anyhow!("custom resolution requires a `value`"))?;
                let value = custom_value(&conflict, value)?;
                ResolutionChoice::Value(value)
            }
        };
        state.resolutions.push(StoredResolution {
            node_id: conflict.node_id.clone(),
            field: conflict.field.clone(),
            choice,
        });

        let result = repo.recompute_merge_state(&state)?;
        let tracked = self.root.resolve(&state.tracked_file, false)?;
        let format = self.state_format(&repo, &state)?;
        self.write_graph(&tracked, format, &result.graph)?;

        if result.conflicts.is_empty() {
            let commit = repo.store.merge(
                &state.branch,
                &state.target_branch,
                &result.graph,
                &state.message,
                state.author.clone(),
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
            }))
        } else {
            repo.save_merge_state(&state)?;
            let remaining = conflicts_json(&result.conflicts)?;
            Ok(json!({
                "status": "conflicts_remain",
                "branch": state.branch,
                "target_branch": state.target_branch,
                "resolved": {
                    "node_id": conflict.node_id.as_str(),
                    "field": conflict.field,
                },
                "conflict_count": remaining.len(),
                "remaining_conflicts": remaining,
            }))
        }
    }

    fn undo(&self, _args: EmptyArgs) -> Result<Value> {
        let repo = self.repo()?;
        repo.ensure_no_pending_merge()?;
        let Some(entry) = repo.store.undo_last()? else {
            return Ok(json!({
                "undone": Value::Null,
                "head_commit": self.head_commit(&repo)?.map(|hash| hash.to_hex()),
            }));
        };

        let mut working_file_updated = false;
        let mut warning = Value::Null;
        if entry.branch == repo.config.head
            && matches!(
                entry.operation,
                OperationKind::Commit | OperationKind::Merge
            )
        {
            if let Some(commit) = repo.store.branch_commit(&repo.config.head)? {
                if repo.config.tracked_file.is_some() {
                    match (|| -> Result<()> {
                        let tracked = self.tracked_path(&repo, false)?;
                        let format = repo.format_for_tracked()?;
                        let graph = repo.graph_at_commit(commit)?;
                        self.write_graph(&tracked, format, &graph)
                    })() {
                        Ok(()) => working_file_updated = true,
                        Err(error) => warning = Value::String(format!("{error:#}")),
                    }
                }
            }
        }

        Ok(json!({
            "undone": serde_json::to_value(entry)?,
            "head_commit": self.head_commit(&repo)?.map(|hash| hash.to_hex()),
            "working_file_updated": working_file_updated,
            "warning": warning,
        }))
    }

    fn resolve_revision(&self, repo: &Repo, revision: &str) -> Result<(BlobHash, SceneGraph)> {
        if revision.trim().is_empty() {
            bail!("revision must not be empty");
        }
        let hash = if revision == "HEAD" {
            self.require_head(repo)?
        } else if let Some(hash) = repo.store.branch_commit(revision)? {
            hash
        } else if revision.len() == 64 {
            let hash = BlobHash::from_hex(revision)?;
            if repo.store.read_commit(hash).is_ok() {
                hash
            } else {
                self.resolve_prefix(repo, revision)?
            }
        } else {
            self.resolve_prefix(repo, revision)?
        };
        let graph = repo.graph_at_commit(hash)?;
        Ok((hash, graph))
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
}

fn parse_args<T: DeserializeOwned>(arguments: Value, tool: &str) -> Result<T> {
    let arguments = if arguments.is_null() {
        json!({})
    } else {
        arguments
    };
    serde_json::from_value(arguments).with_context(|| format!("invalid arguments for {tool}"))
}

fn format_for_graphs(repo: &Repo, base: &SceneGraph, target: &SceneGraph) -> Format {
    if base.root_node().kind == "svg" && target.root_node().kind == "svg" {
        Format::Svg
    } else if let Some(format) = repo.config.tracked_format {
        format
    } else {
        Format::Tokens
    }
}

fn conflicts_json(conflicts: &[Conflict]) -> Result<Vec<Value>> {
    conflicts
        .iter()
        .enumerate()
        .map(|(index, conflict)| {
            Ok(json!({
                "index": index,
                "node_id": conflict.node_id.as_str(),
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

fn custom_value(conflict: &Conflict, value: Value) -> Result<PropValue> {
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
