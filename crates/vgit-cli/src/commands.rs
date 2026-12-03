use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use vgit_core::{
    Author, AuthorKind, Conflict, OperationKind, PropValue, ResolutionChoice, SceneDiff, diff,
    merge as semantic_merge,
};
use vgit_html::render_with_title;

use crate::git;
use vgit_mcp::repo::{
    Format, MergeState, Repo, StoredResolution, find_merge_base, parse_document, read_document,
    short_hash,
};

pub(crate) fn init() -> Result<()> {
    let repo = Repo::init()?;
    println!(
        "Initialized empty vgit repository in {}",
        repo.root.join(".vgit").display()
    );
    println!("Current branch: {}", repo.config.head);
    Ok(())
}

pub(crate) fn checkpoint(file: &Path, message: &str, author: Author) -> Result<()> {
    if message.trim().is_empty() {
        bail!("checkpoint message must not be empty");
    }
    let mut repo = Repo::open()?;
    repo.ensure_no_pending_merge()?;
    let (format, graph, _) = read_document(file)?;
    let branch = repo.config.head.clone();
    let commit = repo.store.commit(&branch, &graph, message, author)?;
    repo.config.tracked_file = Some(file.to_path_buf());
    repo.config.tracked_format = Some(format);
    repo.save_config()?;
    println!(
        "[{} {}] {}",
        branch,
        short_hash(commit),
        message.lines().next().unwrap_or(message)
    );
    Ok(())
}

pub(crate) fn branch(name: Option<&str>) -> Result<()> {
    let repo = Repo::open()?;
    if let Some(name) = name {
        repo.ensure_no_pending_merge()?;
        let commit = repo
            .store
            .branch_commit(&repo.config.head)?
            .ok_or_else(|| {
                anyhow!(
                    "current branch '{}' has no commits; checkpoint a file first",
                    repo.config.head
                )
            })?;
        repo.store.create_branch(name, commit)?;
        println!("Created branch '{name}' at {}", short_hash(commit));
        return Ok(());
    }

    let branches = repo.store.branches()?;
    if branches.is_empty() {
        println!("No branches yet. Run `vgit checkpoint <file>` to create one.");
        return Ok(());
    }
    for (branch, commit) in branches {
        let marker = if branch == repo.config.head { "*" } else { " " };
        println!("{marker} {branch:<24} {}", short_hash(commit));
    }
    Ok(())
}

pub(crate) fn switch(branch: &str) -> Result<()> {
    let mut repo = Repo::open()?;
    repo.ensure_no_pending_merge()?;
    let commit = repo
        .store
        .branch_commit(branch)?
        .ok_or_else(|| anyhow!("branch '{branch}' does not exist or has no commits"))?;
    if repo.tracked_path().is_none() {
        bail!("no tracked file; checkpoint a file before switching branches");
    }
    let graph = repo.graph_at_commit(commit)?;
    repo.write_tracked(&graph)?;
    repo.config.head = branch.to_owned();
    repo.save_config()?;
    println!("Switched to branch '{branch}' ({})", short_hash(commit));
    Ok(())
}

pub(crate) fn log() -> Result<()> {
    let repo = Repo::open()?;
    let branch = &repo.config.head;
    let Some(head) = repo.store.branch_commit(branch)? else {
        println!("No commits on branch '{branch}'.");
        return Ok(());
    };

    let mut queue = VecDeque::from([head]);
    let mut seen = BTreeSet::new();
    let mut first = true;
    while let Some(hash) = queue.pop_front() {
        if !seen.insert(hash) {
            continue;
        }
        let commit = repo.store.read_commit(hash)?;
        if !first {
            println!();
        }
        first = false;
        println!("commit {}", short_hash(hash));
        println!(
            "Author: {} <{}>",
            author_kind_label(commit.author.kind),
            commit.author.name
        );
        println!("Date: {} (unix)", commit.timestamp);
        if commit.parents.len() > 1 {
            println!(
                "Merge: {}",
                commit
                    .parents
                    .iter()
                    .map(|parent| short_hash(*parent))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        println!();
        for line in commit.message.lines() {
            println!("    {line}");
        }
        queue.extend(commit.parents);
    }
    Ok(())
}

pub(crate) fn status() -> Result<()> {
    let repo = Repo::open()?;
    let head = repo.config.head.clone();

    if let Some(state) = repo.load_merge_state()? {
        println!(
            "Merge in progress: '{}' into '{}'",
            state.target_branch, state.branch
        );
        println!("Tracked file: {}", state.tracked_file.display());
        let result = repo.recompute_merge_state(&state)?;
        if result.conflicts.is_empty() {
            println!("No unresolved conflicts remain; the merge is ready to finalize.");
        } else {
            println!("Unresolved conflicts: {}", result.conflicts.len());
            print_conflict_list(&result.conflicts);
            println!("Resolve with `vgit resolve <index> --ours|--theirs`.");
        }
        return Ok(());
    }

    println!("On branch {head}");
    if let Some(commit) = repo.store.branch_commit(&head)? {
        println!("HEAD: {}", short_hash(commit));
    } else {
        println!("HEAD: (no commits)");
    }

    let Some(tracked_path) = repo.tracked_path() else {
        println!("No tracked file. Run `vgit checkpoint <file> -m <message>`.");
        return Ok(());
    };
    println!("Tracked file: {}", tracked_path.display());

    if !tracked_path.is_file() {
        println!("Working file is missing; the branch snapshot still exists.");
        return Ok(());
    }

    let Some(head_commit) = repo.store.branch_commit(&head)? else {
        println!("Working file is untracked on this branch.");
        return Ok(());
    };

    let (format, graph, _) = match read_document(&tracked_path) {
        Ok(document) => document,
        Err(error) => {
            println!("Working file could not be parsed: {error:#}");
            return Ok(());
        }
    };
    let head_graph = repo.graph_at_commit(head_commit)?;
    let scene_diff = diff(&head_graph, &graph);
    if scene_diff.is_empty() {
        println!("Working tree clean ({})", format.id());
    } else {
        println!(
            "Changes not checkpointed: {} ({})",
            scene_diff.len(),
            format.id()
        );
        print_change_lines(&scene_diff, "  ");
    }
    Ok(())
}

pub(crate) fn merge(target_branch: &str, message: Option<&str>, author: Author) -> Result<u8> {
    let repo = Repo::open()?;
    repo.ensure_no_pending_merge()?;

    let branch = repo.config.head.clone();
    if branch == target_branch {
        bail!("cannot merge branch '{branch}' into itself");
    }
    if repo.tracked_path().is_none() {
        bail!("no tracked file; checkpoint a file before merging");
    }

    let ours_commit = repo.store.branch_commit(&branch)?.ok_or_else(|| {
        anyhow!("current branch '{branch}' has no commits; checkpoint a file first")
    })?;
    let theirs_commit = repo
        .store
        .branch_commit(target_branch)?
        .ok_or_else(|| anyhow!("branch '{target_branch}' does not exist or has no commits"))?;
    let base_commit = find_merge_base(&repo.store, ours_commit, theirs_commit)?;

    let base = repo.graph_at_commit(base_commit)?;
    let ours = repo.graph_at_commit(ours_commit)?;
    let theirs = repo.graph_at_commit(theirs_commit)?;
    let result = semantic_merge(&base, &ours, &theirs).context("semantic merge failed")?;

    repo.write_tracked(&result.graph)?;
    let message = message
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Merge branch '{target_branch}' into '{branch}'"));

    if result.conflicts.is_empty() {
        let commit = repo
            .store
            .merge(&branch, target_branch, &result.graph, &message, author)?;
        println!(
            "Merged '{target_branch}' into '{branch}' cleanly ({})",
            short_hash(commit)
        );
        return Ok(0);
    }

    let state = MergeState {
        branch: branch.clone(),
        target_branch: target_branch.to_owned(),
        base_commit,
        ours_commit,
        theirs_commit,
        tracked_file: repo
            .config
            .tracked_file
            .clone()
            .expect("tracked file checked above"),
        message,
        author,
        resolutions: Vec::new(),
    };
    repo.save_merge_state(&state)?;

    eprintln!(
        "vgit: {} unresolved semantic conflict{} while merging '{}' into '{}'",
        result.conflicts.len(),
        if result.conflicts.len() == 1 { "" } else { "s" },
        target_branch,
        branch
    );
    print_conflict_list(&result.conflicts);
    eprintln!(
        "The working file contains a valid provisional merge with 'ours' chosen for conflicts."
    );
    eprintln!("Resolve with `vgit resolve <index> --ours|--theirs`.");
    Ok(1)
}

pub(crate) fn resolve(conflict_index: usize, ours: bool, theirs: bool) -> Result<u8> {
    if ours == theirs {
        bail!("choose exactly one of --ours or --theirs");
    }
    let repo = Repo::open()?;
    let mut state = repo
        .load_merge_state()?
        .ok_or_else(|| anyhow!("no merge is in progress"))?;

    if repo.store.branch_commit(&state.branch)? != Some(state.ours_commit)
        || repo.store.branch_commit(&state.target_branch)? != Some(state.theirs_commit)
    {
        bail!("branches moved after the merge started; run `vgit merge` again");
    }

    let result = repo.recompute_merge_state(&state)?;
    let Some(conflict) = result.conflicts.get(conflict_index).cloned() else {
        bail!(
            "conflict index {conflict_index} is out of range ({} unresolved)",
            result.conflicts.len()
        );
    };
    let choice = if ours {
        ResolutionChoice::Ours
    } else {
        ResolutionChoice::Theirs
    };
    state.resolutions.push(StoredResolution {
        node_id: conflict.node_id.clone(),
        field: conflict.field.clone(),
        choice: choice.clone(),
    });

    let result = repo.recompute_merge_state(&state)?;
    repo.write_tracked(&result.graph)?;
    println!(
        "Resolved conflict on node '{}' field '{}' with {}.",
        conflict.node_id,
        conflict.field,
        if ours { "ours" } else { "theirs" }
    );

    if result.conflicts.is_empty() {
        let commit = repo.store.merge(
            &state.branch,
            &state.target_branch,
            &result.graph,
            &state.message,
            state.author.clone(),
        )?;
        repo.clear_merge_state()?;
        println!(
            "All conflicts resolved. Merged '{}' into '{}' ({})",
            state.target_branch,
            state.branch,
            short_hash(commit)
        );
        Ok(0)
    } else {
        repo.save_merge_state(&state)?;
        println!("{} conflict(s) remain:", result.conflicts.len());
        print_conflict_list(&result.conflicts);
        Ok(1)
    }
}

pub(crate) fn undo() -> Result<()> {
    let repo = Repo::open()?;
    repo.ensure_no_pending_merge()?;
    let Some(entry) = repo.store.undo_last()? else {
        println!("Nothing to undo.");
        return Ok(());
    };

    println!(
        "Undid {} on branch '{}'.",
        operation_label(entry.operation),
        entry.branch
    );
    if entry.branch == repo.config.head {
        if let Some(commit) = repo.store.branch_commit(&repo.config.head)? {
            if repo.tracked_path().is_some() {
                if let Ok(graph) = repo.graph_at_commit(commit) {
                    if let Err(error) = repo.write_tracked(&graph) {
                        eprintln!(
                            "vgit: branch restored, but working file was not updated: {error:#}"
                        );
                    }
                }
            }
            println!(
                "Branch '{}' now points at {}.",
                entry.branch,
                short_hash(commit)
            );
        } else {
            println!("Branch '{}' no longer has commits.", entry.branch);
        }
    }
    Ok(())
}

pub(crate) fn diff_files(
    file_a: &Path,
    file_b: &Path,
    json_output: bool,
    html_output: Option<&Path>,
) -> Result<()> {
    let (format_a, graph_a, bytes_a) = read_document(file_a)?;
    let (format_b, graph_b, bytes_b) = read_document(file_b)?;
    if format_a != format_b {
        bail!(
            "cannot diff {} ({}) against {} ({})",
            file_a.display(),
            format_a.id(),
            file_b.display(),
            format_b.id()
        );
    }
    let scene_diff = diff(&graph_a, &graph_b);
    let title = format!("Diff: {} → {}", file_a.display(), file_b.display());
    emit_diff(
        format_a,
        &scene_diff,
        &bytes_a,
        &bytes_b,
        json_output,
        html_output,
        &title,
    )
}

pub(crate) fn git_diff(
    rev_a: &str,
    rev_b: &str,
    path: &Path,
    json_output: bool,
    html_output: Option<&Path>,
) -> Result<()> {
    let bytes_a = git::read_blob(rev_a, path)?;
    let bytes_b = git::read_blob(rev_b, path)?;
    let (format_a, graph_a) = parse_document(path, &bytes_a, None)?;
    let (_format_b, graph_b) = parse_document(path, &bytes_b, Some(format_a))?;
    let scene_diff = diff(&graph_a, &graph_b);
    let title = format!("Git diff: {rev_a} → {rev_b} · {}", path.display());
    emit_diff(
        format_a,
        &scene_diff,
        &bytes_a,
        &bytes_b,
        json_output,
        html_output,
        &title,
    )
}

pub(crate) fn git_merge_driver(base: &Path, ours: &Path, theirs: &Path) -> Result<u8> {
    let base_bytes =
        fs::read(base).with_context(|| format!("could not read {}", base.display()))?;
    let ours_bytes =
        fs::read(ours).with_context(|| format!("could not read {}", ours.display()))?;
    let theirs_bytes =
        fs::read(theirs).with_context(|| format!("could not read {}", theirs.display()))?;

    let format = Format::detect(ours, &ours_bytes)?;
    let base_graph = format.parse(&base_bytes, base)?;
    let ours_graph = format.parse(&ours_bytes, ours)?;
    let theirs_graph = format.parse(&theirs_bytes, theirs)?;
    let result = semantic_merge(&base_graph, &ours_graph, &theirs_graph)
        .context("semantic merge failed; leaving the working file untouched")?;

    let merged = format.serialize(&result.graph)?;
    if let Some(parent) = ours.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    fs::write(ours, merged).with_context(|| format!("could not write {}", ours.display()))?;

    if result.conflicts.is_empty() {
        eprintln!("vgit: semantic merge clean.");
        Ok(0)
    } else {
        eprintln!(
            "vgit: {} unresolved semantic conflict{} in {}",
            result.conflicts.len(),
            if result.conflicts.len() == 1 { "" } else { "s" },
            ours.display()
        );
        print_conflict_list(&result.conflicts);
        Ok(1)
    }
}

pub(crate) fn install_git_driver() -> Result<()> {
    let root = git::install_driver()?;
    println!("Configured Git semantic merge driver in {}", root.display());
    println!("  merge.vgit.driver = vgit git-merge-driver %O %A %B");
    println!("  .gitattributes: *.svg merge=vgit, *.tokens.json merge=vgit");
    Ok(())
}

pub(crate) fn clone(url: &str, directory: Option<&Path>) -> Result<()> {
    let target = git::clone_repo(url, directory)?;
    println!(
        "Cloned into {} and installed the vgit semantic merge driver.",
        target.display()
    );
    Ok(())
}

fn emit_diff(
    format: Format,
    scene_diff: &SceneDiff,
    base_bytes: &[u8],
    target_bytes: &[u8],
    json_output: bool,
    html_output: Option<&Path>,
    title: &str,
) -> Result<()> {
    if let Some(path) = html_output {
        let base = std::str::from_utf8(base_bytes)
            .context("base document is not valid UTF-8; cannot render HTML")?;
        let target = std::str::from_utf8(target_bytes)
            .context("target document is not valid UTF-8; cannot render HTML")?;
        let html = render_with_title(base, target, scene_diff, &[], title);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        fs::write(path, html).with_context(|| format!("could not write {}", path.display()))?;
        eprintln!("Wrote interactive HTML diff to {}", path.display());
    }

    if json_output {
        println!("{}", serde_json::to_string_pretty(scene_diff)?);
    } else if scene_diff.is_empty() {
        println!("No semantic changes ({}).", format.id());
    } else {
        println!(
            "{} semantic change{} ({}):",
            scene_diff.len(),
            if scene_diff.len() == 1 { "" } else { "s" },
            format.id()
        );
        print_change_lines(scene_diff, "  ");
    }
    Ok(())
}

fn print_change_lines(scene_diff: &SceneDiff, indent: &str) {
    for change in scene_diff.iter() {
        println!("{indent}{}", change_line(change));
    }
}

fn change_line(change: &vgit_core::SceneChange) -> String {
    match change {
        vgit_core::SceneChange::NodeAdded { node } => {
            format!("+ node \"{}\" ({})", node.id, node.kind)
        }
        vgit_core::SceneChange::NodeRemoved { node } => {
            format!("- node \"{}\" ({})", node.id, node.kind)
        }
        vgit_core::SceneChange::NodeMoved {
            node_id,
            from_parent,
            to_parent,
            ..
        } => format!(
            "→ node \"{}\" moved {} → {}",
            node_id,
            parent_text(from_parent.as_ref()),
            parent_text(to_parent.as_ref())
        ),
        vgit_core::SceneChange::NodeReordered { parent, before, .. } => {
            format!(
                "↻ node \"{}\" reordered ({} children)",
                parent,
                before.len()
            )
        }
        vgit_core::SceneChange::NodeKindChanged {
            node_id,
            before,
            after,
        } => format!("kind node \"{node_id}\": {before} → {after}"),
        vgit_core::SceneChange::PropChanged {
            node_id,
            field,
            before,
            after,
        } => format!(
            "~ node \"{}\" {}: {} → {}",
            node_id,
            field,
            prop_text(before.as_ref()),
            prop_text(after.as_ref())
        ),
        vgit_core::SceneChange::AssetChanged {
            node_id,
            before,
            after,
        } => format!(
            "asset node \"{}\": {} → {}",
            node_id,
            before.len(),
            after.len()
        ),
    }
}

fn parent_text(parent: Option<&vgit_core::NodeId>) -> String {
    parent
        .map(|parent| format!("\"{parent}\""))
        .unwrap_or_else(|| "<root>".to_owned())
}

fn prop_text(value: Option<&PropValue>) -> String {
    match value {
        None => "<absent>".to_owned(),
        Some(value) => compact_value(value),
    }
}

fn compact_value(value: &PropValue) -> String {
    match value {
        PropValue::Null => "null".to_owned(),
        PropValue::Bool(value) => value.to_string(),
        PropValue::Number(value) => {
            if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
                format!("{}", *value as i64)
            } else {
                format!("{value}")
            }
        }
        PropValue::String(value) => format!("\"{value}\""),
        PropValue::Color(value) => value.clone(),
        PropValue::List(values) => format!(
            "[{}]",
            values
                .iter()
                .map(compact_value)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        PropValue::Map(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!("{key}: {}", compact_value(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn print_conflict_list(conflicts: &[Conflict]) {
    for (index, conflict) in conflicts.iter().enumerate() {
        eprintln!(
            "  [{index}] node \"{}\" field \"{}\"",
            conflict.node_id, conflict.field
        );
        eprintln!("      base:   {}", prop_text(conflict.base.as_ref()));
        eprintln!("      ours:   {}", prop_text(conflict.ours.as_ref()));
        eprintln!("      theirs: {}", prop_text(conflict.theirs.as_ref()));
    }
}

fn author_kind_label(kind: AuthorKind) -> &'static str {
    match kind {
        AuthorKind::Human => "human",
        AuthorKind::Agent => "agent",
    }
}

fn operation_label(operation: OperationKind) -> &'static str {
    match operation {
        OperationKind::Commit => "commit",
        OperationKind::BranchCreate => "branch creation",
        OperationKind::BranchDelete => "branch deletion",
        OperationKind::Merge => "merge",
    }
}
