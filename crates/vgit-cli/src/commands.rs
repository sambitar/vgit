use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use vgit_core::{
    Author, AuthorKind, Manifest, OperationKind, PropValue, ResolutionChoice, SceneDiff, diff,
};
use vgit_html::render_with_title;

use crate::git;
use crate::git_state;
use vgit_mcp::repo::{
    FileConflict, Format, MergeState, Repo, StoredResolution, find_merge_base, is_visual_file,
    parse_document, read_document, short_hash,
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

pub(crate) fn checkpoint(
    files: &[PathBuf],
    all: bool,
    message: &str,
    author: Author,
) -> Result<()> {
    if message.trim().is_empty() {
        bail!("checkpoint message must not be empty");
    }
    if all && !files.is_empty() {
        bail!("use either explicit files or --all, not both");
    }
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
    repo.ensure_no_pending_merge()?;
    let branch = repo.config.head.clone();
    let previous = repo.store.branch_commit(&branch)?;
    let mut manifest_files = match previous {
        Some(commit) => repo.manifest_at_commit(commit, None)?.files,
        None => BTreeMap::new(),
    };

    let target_paths: Vec<PathBuf> = if all {
        let discovered = repo.discover_visual_files()?;
        if discovered.is_empty() {
            bail!("no supported SVG or token files found");
        }
        discovered
    } else {
        if files.is_empty() {
            bail!("provide at least one file or use --all");
        }
        let mut unique = BTreeSet::new();
        for file in files {
            let absolute = repo.resolve_repo_path(file, true)?;
            unique.insert(repo.normalize_manifest_path(&absolute)?);
        }
        unique.into_iter().collect()
    };

    for path in &target_paths {
        let (_, graph) = repo.read_working_graph(path)?;
        manifest_files.insert(path.clone(), repo.store.write_snapshot(&graph)?);
    }
    let manifest = Manifest::new(manifest_files);
    let formats = repo.formats_for_manifest(&manifest)?;
    let commit = repo
        .store
        .commit_manifest_at(&branch, &manifest, message, author, now_unix())?;
    vgit_core::failpoint("checkpoint:after-commit");
    repo.set_tracked_files(formats);
    repo.save_config()?;
    vgit_core::failpoint("checkpoint:after-config");

    println!(
        "[{} {}] {}",
        branch,
        short_hash(commit),
        message.lines().next().unwrap_or(message)
    );
    for path in &target_paths {
        println!("  {}", path.display());
    }
    Ok(())
}

pub(crate) fn branch(name: Option<&str>) -> Result<()> {
    let repo = Repo::open()?;
    if let Some(name) = name {
        let _lock = repo.lock()?;
        let mut repo = repo;
        repo.reload_config()?;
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

pub(crate) fn switch(branch: &str, force: bool) -> Result<()> {
    let mut repo = Repo::open()?;
    let outcome = repo.switch_branch(branch, force)?;
    println!(
        "Switched to branch '{branch}' ({})",
        short_hash(outcome.commit)
    );
    for path in &outcome.restored {
        println!("  restored {}", path.display());
    }
    for path in &outcome.removed {
        println!("  removed  {}", path.display());
    }
    Ok(())
}

pub(crate) fn rm(
    files: &[PathBuf],
    message: Option<&str>,
    author: Author,
    force: bool,
) -> Result<()> {
    if files.is_empty() {
        bail!("provide at least one tracked file to remove");
    }
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
    repo.ensure_no_pending_merge()?;
    let branch = repo.config.head.clone();
    let head = repo
        .store
        .branch_commit(&branch)?
        .ok_or_else(|| anyhow!("current branch '{branch}' has no commits"))?;
    let manifest = repo.manifest_at_commit(head, None)?;
    let paths = normalize_lifecycle_paths(&repo, files)?;
    for path in &paths {
        if !manifest.files.contains_key(path) {
            bail!("{} is not tracked on branch '{branch}'", path.display());
        }
    }
    let dirty = dirty_working_files_for(&repo, &manifest.files, &paths, false)?;
    if !force && !dirty.is_empty() {
        bail!(
            "refusing to remove files with uncheckpointed changes: {}\ncheckpoint first or use --force",
            dirty
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let mut new_manifest = manifest.files.clone();
    for path in &paths {
        new_manifest.remove(path);
    }
    let message = message
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Remove {}", display_paths(&paths)));
    let manifest = Manifest::new(new_manifest);
    let formats = repo.formats_for_manifest(&manifest)?;
    let commit =
        repo.store
            .commit_manifest_at(&branch, &manifest, &message, author.clone(), now_unix())?;
    repo.set_tracked_files(formats);
    repo.save_config()?;
    for path in &paths {
        remove_working_file(&repo, path)?;
    }
    println!(
        "[{} {}] {}\n  removed {}",
        branch,
        short_hash(commit),
        message,
        display_paths(&paths)
    );
    Ok(())
}

pub(crate) fn untrack(files: &[PathBuf], message: Option<&str>, author: Author) -> Result<()> {
    if files.is_empty() {
        bail!("provide at least one tracked file to untrack");
    }
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
    repo.ensure_no_pending_merge()?;
    let branch = repo.config.head.clone();
    let head = repo
        .store
        .branch_commit(&branch)?
        .ok_or_else(|| anyhow!("current branch '{branch}' has no commits"))?;
    let manifest = repo.manifest_at_commit(head, None)?;
    let paths = normalize_lifecycle_paths(&repo, files)?;
    for path in &paths {
        if !manifest.files.contains_key(path) {
            bail!("{} is not tracked on branch '{branch}'", path.display());
        }
    }

    let mut new_manifest = manifest.files.clone();
    for path in &paths {
        new_manifest.remove(path);
    }
    let message = message
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Untrack {}", display_paths(&paths)));
    let manifest = Manifest::new(new_manifest);
    let formats = repo.formats_for_manifest(&manifest)?;
    let commit = repo
        .store
        .commit_manifest_at(&branch, &manifest, &message, author, now_unix())?;
    repo.set_tracked_files(formats);
    repo.save_config()?;
    println!(
        "[{} {}] {}\n  untracked {} (files left on disk)",
        branch,
        short_hash(commit),
        message,
        display_paths(&paths)
    );
    Ok(())
}

pub(crate) fn mv(from: &Path, to: &Path, message: Option<&str>, author: Author) -> Result<()> {
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
    repo.ensure_no_pending_merge()?;
    let branch = repo.config.head.clone();
    let head = repo
        .store
        .branch_commit(&branch)?
        .ok_or_else(|| anyhow!("current branch '{branch}' has no commits"))?;
    let manifest = repo.manifest_at_commit(head, None)?;
    let from_absolute = repo.resolve_repo_path(from, true)?;
    let from = repo.normalize_manifest_path(&from_absolute)?;
    let to = repo.normalize_manifest_path(to)?;
    if from == to {
        bail!("source and destination are the same path");
    }
    let snapshot = *manifest
        .files
        .get(&from)
        .ok_or_else(|| anyhow!("{} is not tracked on branch '{branch}'", from.display()))?;
    if manifest.files.contains_key(&to) {
        bail!("{} is already tracked", to.display());
    }
    let to_absolute = repo.resolve_repo_path(&to, false)?;
    if to_absolute.exists() {
        bail!("destination {} already exists", to.display());
    }
    let source_format = repo
        .format_for_path(&from)
        .or_else(|| Format::from_path(&from))
        .unwrap_or(Format::for_graph(&repo.store.read_snapshot(snapshot)?));
    if let Some(destination_format) = Format::from_path(&to) {
        if destination_format != source_format {
            bail!(
                "cannot rename {} ({}) to {} ({})",
                from.display(),
                source_format.id(),
                to.display(),
                destination_format.id()
            );
        }
    }

    if let Some(parent) = to_absolute.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    fs::rename(&from_absolute, &to_absolute)
        .with_context(|| format!("could not rename {}", from.display()))?;

    let mut new_manifest = manifest.files.clone();
    new_manifest.remove(&from);
    new_manifest.insert(to.clone(), snapshot);
    let new_manifest = Manifest::new(new_manifest);
    let formats = repo.formats_for_manifest(&new_manifest)?;
    let message = message
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Rename {} to {}", from.display(), to.display()));
    let commit =
        match repo
            .store
            .commit_manifest_at(&branch, &new_manifest, &message, author, now_unix())
        {
            Ok(commit) => commit,
            Err(error) => {
                let _ = fs::rename(&to_absolute, &from_absolute);
                return Err(error.into());
            }
        };
    repo.set_tracked_files(formats);
    repo.save_config()?;
    prune_empty_parents(&repo, &from_absolute);
    println!(
        "[{} {}] {}\n  renamed {} → {}",
        branch,
        short_hash(commit),
        message,
        from.display(),
        to.display()
    );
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
    if git_state::has_pending()? {
        return git_state::print_status();
    }
    let vgit_exists = std::env::current_dir()?.join(".vgit").is_dir();
    if !vgit_exists && git::discover_repo()?.is_some() {
        println!("No structured Git merge conflicts recorded.");
        println!("No vgit repository in this directory; run `vgit init` for semantic VCS.");
        return Ok(());
    }

    let repo = Repo::open()?;
    let head = repo.config.head.clone();

    if let Some(state) = repo.load_merge_state()? {
        println!(
            "Merge in progress: '{}' into '{}'",
            state.target_branch, state.branch
        );
        let result = repo.compute_merge_state(&state)?;
        if result.conflicts.is_empty() {
            println!("No unresolved conflicts remain; the merge is ready to finalize.");
        } else {
            println!("Unresolved conflicts: {}", result.conflicts.len());
            print_conflict_list_stdout(&result.conflicts);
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

    let head_manifest = match repo.store.branch_commit(&head)? {
        Some(commit) => repo.manifest_at_commit(commit, None)?.files,
        None => BTreeMap::new(),
    };
    let mut paths: BTreeSet<PathBuf> = repo.config.tracked_files.keys().cloned().collect();
    paths.extend(head_manifest.keys().cloned());
    if paths.is_empty() {
        println!("No tracked files. Run `vgit checkpoint <file...> -m <message>`.");
        return Ok(());
    }

    let mut dirty = false;
    let mut dirty_changes = 0usize;
    for path in paths {
        let format = repo.format_for_path(&path);
        let label = match format {
            Some(format) => format.id(),
            None => "unknown",
        };
        match repo.read_working_graph(&path) {
            Ok((_, graph)) => match head_manifest.get(&path) {
                Some(snapshot) => match repo.store.read_snapshot(*snapshot) {
                    Ok(head_graph) => {
                        let scene_diff = diff(&head_graph, &graph);
                        if scene_diff.is_empty() {
                            println!("  clean     {} ({label})", path.display());
                        } else {
                            dirty = true;
                            dirty_changes += scene_diff.len();
                            println!(
                                "  modified  {} ({label}, {} changes)",
                                path.display(),
                                scene_diff.len()
                            );
                            print_change_lines(&scene_diff, "      ");
                        }
                    }
                    Err(error) => {
                        dirty = true;
                        println!(
                            "  unreadable HEAD snapshot for {}: {error:#}",
                            path.display()
                        );
                    }
                },
                None => {
                    dirty = true;
                    dirty_changes += 1;
                    println!("  untracked {} ({label})", path.display());
                }
            },
            Err(_) if !repo.root.join(&path).exists() => {
                dirty = true;
                println!("  missing   {} ({label})", path.display());
            }
            Err(error) => {
                dirty = true;
                println!("  unparseable {} ({label}): {error:#}", path.display());
            }
        }
    }
    if dirty {
        println!("Changes not checkpointed: {dirty_changes}");
    } else {
        let count = repo.config.tracked_files.len();
        println!(
            "Working tree clean ({count} file{})",
            if count == 1 { "" } else { "s" }
        );
    }
    Ok(())
}

pub(crate) fn merge(target_branch: &str, message: Option<&str>, author: Author) -> Result<u8> {
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
    repo.ensure_no_pending_merge()?;

    let branch = repo.config.head.clone();
    if branch == target_branch {
        bail!("cannot merge branch '{branch}' into itself");
    }
    let ours_commit = repo.store.branch_commit(&branch)?.ok_or_else(|| {
        anyhow!("current branch '{branch}' has no commits; checkpoint a file first")
    })?;
    let theirs_commit = repo
        .store
        .branch_commit(target_branch)?
        .ok_or_else(|| anyhow!("branch '{target_branch}' does not exist or has no commits"))?;
    let base_commit = find_merge_base(&repo.store, ours_commit, theirs_commit)?;
    let message = message
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Merge branch '{target_branch}' into '{branch}'"));
    let state = MergeState {
        branch: branch.clone(),
        target_branch: target_branch.to_owned(),
        base_commit,
        ours_commit,
        theirs_commit,
        tracked_file: None,
        message: message.clone(),
        author: author.clone(),
        resolutions: Vec::new(),
    };
    let result = repo.compute_merge_state(&state)?;
    repo.write_working_files(&result.files)?;
    let mut formats = BTreeMap::new();
    ensure_graph_formats(&repo, &result.files, &mut formats);
    repo.set_tracked_files(formats);
    repo.save_config()?;
    vgit_core::failpoint("merge:files-written");

    if result.conflicts.is_empty() {
        let manifest = repo.manifest_for_graphs(&result.files)?;
        let commit = repo.store.merge_manifest_at(
            &branch,
            target_branch,
            &manifest,
            &message,
            author,
            now_unix(),
        )?;
        vgit_core::failpoint("merge:after-commit");
        println!(
            "Merged '{target_branch}' into '{branch}' cleanly ({})",
            short_hash(commit)
        );
        for path in result.files.keys() {
            println!("  {}", path.display());
        }
        return Ok(0);
    }

    repo.save_merge_state(&state)?;
    vgit_core::failpoint("merge:state-saved");
    eprintln!(
        "vgit: {} unresolved semantic conflict{} while merging '{}' into '{}'",
        result.conflicts.len(),
        if result.conflicts.len() == 1 { "" } else { "s" },
        target_branch,
        branch
    );
    print_conflict_list(&result.conflicts);
    eprintln!(
        "The working files contain a valid provisional merge with 'ours' chosen for conflicts."
    );
    eprintln!("Resolve with `vgit resolve <index> --ours|--theirs`.");
    Ok(1)
}

pub(crate) fn resolve(conflict_index: usize, ours: bool, theirs: bool) -> Result<u8> {
    if ours == theirs {
        bail!("choose exactly one of --ours or --theirs");
    }
    if git_state::has_pending()? {
        let outcome = git_state::resolve(conflict_index, ours)?;
        println!(
            "Resolved Git conflict in {} with {}.",
            outcome.path.display(),
            if ours { "ours" } else { "theirs" }
        );
        if outcome.remaining == 0 {
            println!("All recorded Git merge conflicts are resolved. Stage the files with Git.");
            Ok(0)
        } else {
            println!("{} conflict(s) remain:", outcome.remaining);
            git_state::print_pending_conflicts()?;
            Ok(1)
        }
    } else {
        resolve_vgit(conflict_index, ours)
    }
}

fn resolve_vgit(conflict_index: usize, ours: bool) -> Result<u8> {
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
    let mut state = repo
        .load_merge_state()?
        .ok_or_else(|| anyhow!("no merge is in progress"))?;

    if repo.store.branch_commit(&state.branch)? != Some(state.ours_commit)
        || repo.store.branch_commit(&state.target_branch)? != Some(state.theirs_commit)
    {
        bail!("branches moved after the merge started; run `vgit merge` again");
    }

    let result = repo.compute_merge_state(&state)?;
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
        path: Some(conflict.path.clone()),
        node_id: conflict.node_id.clone(),
        field: conflict.field.clone(),
        choice,
    });

    let result = repo.compute_merge_state(&state)?;
    repo.write_working_files(&result.files)?;
    let mut formats = BTreeMap::new();
    ensure_graph_formats(&repo, &result.files, &mut formats);
    repo.set_tracked_files(formats);
    repo.save_config()?;
    println!(
        "Resolved conflict in {} on {} field '{}' with {}.",
        conflict.path.display(),
        conflict
            .node_id
            .as_ref()
            .map(|id| format!("node '{id}'"))
            .unwrap_or_else(|| "file".to_owned()),
        conflict.field,
        if ours { "ours" } else { "theirs" }
    );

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
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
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
            if matches!(
                entry.operation,
                OperationKind::Commit | OperationKind::Merge
            ) {
                if let Ok(graphs) = repo.graphs_at_commit(commit, None) {
                    if let Err(error) = repo.write_working_files(&graphs) {
                        eprintln!(
                            "vgit: branch restored, but working files were not updated: {error:#}"
                        );
                    } else {
                        let mut formats = BTreeMap::new();
                        ensure_graph_formats(&repo, &graphs, &mut formats);
                        repo.set_tracked_files(formats);
                        repo.save_config()?;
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

pub(crate) fn redo() -> Result<()> {
    let mut repo = Repo::open()?;
    let _lock = repo.lock()?;
    repo.reload_config()?;
    repo.ensure_no_pending_merge()?;
    let Some(entry) = repo.store.redo_last()? else {
        println!("Nothing to redo.");
        return Ok(());
    };

    println!(
        "Redid {} on branch '{}'.",
        operation_label(entry.operation),
        entry.branch
    );
    if entry.branch == repo.config.head {
        if let Some(commit) = repo.store.branch_commit(&repo.config.head)? {
            if matches!(
                entry.operation,
                OperationKind::Commit | OperationKind::Merge
            ) {
                if let Ok(graphs) = repo.graphs_at_commit(commit, None) {
                    if let Err(error) = repo.write_working_files(&graphs) {
                        eprintln!(
                            "vgit: branch restored, but working files were not updated: {error:#}"
                        );
                    } else {
                        let mut formats = BTreeMap::new();
                        ensure_graph_formats(&repo, &graphs, &mut formats);
                        repo.set_tracked_files(formats);
                        repo.save_config()?;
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
    if file_a.is_dir() || file_b.is_dir() {
        if !(file_a.is_dir() && file_b.is_dir()) {
            bail!("both sides must be directories, or both must be files");
        }
        return diff_directories(file_a, file_b, json_output, html_output);
    }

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

fn diff_directories(
    dir_a: &Path,
    dir_b: &Path,
    json_output: bool,
    html_output: Option<&Path>,
) -> Result<()> {
    let files_a = collect_visual_files(dir_a)?;
    let files_b = collect_visual_files(dir_b)?;
    let paths: BTreeSet<PathBuf> = files_a.keys().chain(files_b.keys()).cloned().collect();
    let mut entries = Vec::new();
    let mut total = 0usize;
    let mut renderable = Vec::new();

    for relative in paths {
        let from_path = files_a.get(&relative);
        let to_path = files_b.get(&relative);
        match (from_path, to_path) {
            (Some(from_path), Some(to_path)) => {
                let (format_a, from_graph, from_bytes) = read_document(from_path)?;
                let (format_b, to_graph, to_bytes) = read_document(to_path)?;
                if format_a != format_b {
                    bail!(
                        "{} has different formats between {} and {}",
                        relative.display(),
                        dir_a.display(),
                        dir_b.display()
                    );
                }
                let scene_diff = diff(&from_graph, &to_graph);
                total += scene_diff.len();
                let status = if scene_diff.is_empty() {
                    "unchanged"
                } else {
                    "modified"
                };
                entries.push(json!({
                    "path": relative.to_string_lossy().replace('\\', "/"),
                    "status": status,
                    "format": format_a.id(),
                    "change_count": scene_diff.len(),
                    "diff": serde_json::to_value(&scene_diff)?,
                }));
                if !scene_diff.is_empty() {
                    renderable.push((relative.clone(), format_a, from_bytes, to_bytes, scene_diff));
                }
            }
            (Some(from_path), None) => {
                let (format, _graph, _bytes) = read_document(from_path)?;
                entries.push(json!({
                    "path": relative.to_string_lossy().replace('\\', "/"),
                    "status": "removed",
                    "format": format.id(),
                    "change_count": 0,
                    "diff": Value::Null,
                }));
            }
            (None, Some(to_path)) => {
                let (format, _graph, _bytes) = read_document(to_path)?;
                entries.push(json!({
                    "path": relative.to_string_lossy().replace('\\', "/"),
                    "status": "added",
                    "format": format.id(),
                    "change_count": 0,
                    "diff": Value::Null,
                }));
            }
            (None, None) => {}
        }
    }

    if let Some(output) = html_output {
        write_directory_html(output, dir_a, dir_b, &renderable, &entries)?;
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mode": "directory",
                "from": dir_a.display().to_string(),
                "to": dir_b.display().to_string(),
                "total_changes": total,
                "files": entries,
            }))?
        );
    } else if total == 0 && entries.iter().all(|entry| entry["status"] == "unchanged") {
        println!("No semantic changes.");
    } else {
        println!("Directory diff: {} → {}", dir_a.display(), dir_b.display());
        for entry in &entries {
            if entry["status"] == "unchanged" {
                continue;
            }
            let count = entry["change_count"].as_u64().unwrap_or(0);
            println!(
                "  {:<9} {} ({} change{})",
                entry["status"].as_str().unwrap_or(""),
                entry["path"].as_str().unwrap_or(""),
                count,
                if count == 1 { "" } else { "s" }
            );
        }
        println!("Total semantic changes: {total}");
    }
    Ok(())
}

type RenderedFile = (PathBuf, Format, Vec<u8>, Vec<u8>, SceneDiff);

fn write_directory_html(
    output: &Path,
    dir_a: &Path,
    dir_b: &Path,
    renderable: &[RenderedFile],
    entries: &[Value],
) -> Result<()> {
    if output.exists() && !output.is_dir() {
        bail!("directory diff --html destination must be a directory");
    }
    fs::create_dir_all(output).with_context(|| format!("could not create {}", output.display()))?;
    let mut links = String::new();
    for (path, format, from_bytes, to_bytes, scene_diff) in renderable {
        let file_name = format!(
            "{}.html",
            path.to_string_lossy()
                .replace(['/', '\\'], "__")
                .replace("..", "__")
        );
        let target = output.join(&file_name);
        let from = std::str::from_utf8(from_bytes)
            .context("base document is not valid UTF-8; cannot render HTML")?;
        let to = std::str::from_utf8(to_bytes)
            .context("target document is not valid UTF-8; cannot render HTML")?;
        let title = format!("Diff: {} · {}", path.display(), format.id());
        let html = render_with_title(from, to, scene_diff, &[], &title);
        fs::write(&target, html)
            .with_context(|| format!("could not write {}", target.display()))?;
        links.push_str(&format!(
            "<li><code>{}</code> — {} changes <a href=\"{}\">open report</a></li>",
            escape_html(&path.to_string_lossy()),
            scene_diff.len(),
            escape_html(&file_name)
        ));
    }
    for entry in entries {
        if entry["status"] == "added" || entry["status"] == "removed" {
            links.push_str(&format!(
                "<li><code>{}</code> — {}</li>",
                escape_html(entry["path"].as_str().unwrap_or("")),
                escape_html(entry["status"].as_str().unwrap_or(""))
            ));
        }
    }
    let index = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>vgit directory diff</title><style>body{{font-family:system-ui,sans-serif;max-width:960px;margin:2rem auto;padding:0 1rem;line-height:1.6}}code{{background:#eef1f7;padding:.1rem .3rem;border-radius:4px}}</style></head><body><h1>vgit directory diff</h1><p>{} → {}</p><ul>{}</ul></body></html>",
        escape_html(&dir_a.display().to_string()),
        escape_html(&dir_b.display().to_string()),
        links
    );
    fs::write(output.join("index.html"), index)
        .with_context(|| format!("could not write {}", output.join("index.html").display()))?;
    eprintln!("Wrote directory HTML diff to {}", output.display());
    Ok(())
}

fn collect_visual_files(directory: &Path) -> Result<BTreeMap<PathBuf, PathBuf>> {
    let mut output = BTreeMap::new();
    collect_visual_files_in(directory, directory, &mut output)?;
    Ok(output)
}

fn collect_visual_files_in(
    root: &Path,
    directory: &Path,
    output: &mut BTreeMap<PathBuf, PathBuf>,
) -> Result<()> {
    let entries = fs::read_dir(directory)
        .with_context(|| format!("could not read {}", directory.display()))?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            collect_visual_files_in(root, &path, output)?;
        } else if file_type.is_file() && is_visual_file(&path) {
            let relative = path
                .strip_prefix(root)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| path.clone());
            output.insert(relative, path);
        }
    }
    Ok(())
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
    let base_text = std::str::from_utf8(&base_bytes)
        .context("base merge document is not valid UTF-8")?
        .to_owned();
    let ours_text = std::str::from_utf8(&ours_bytes)
        .context("ours merge document is not valid UTF-8")?
        .to_owned();
    let theirs_text = std::str::from_utf8(&theirs_bytes)
        .context("theirs merge document is not valid UTF-8")?
        .to_owned();
    let base_graph = format.parse(&base_bytes, base)?;
    let ours_graph = format.parse(&ours_bytes, ours)?;
    let theirs_graph = format.parse(&theirs_bytes, theirs)?;
    let result = vgit_core::merge(&base_graph, &ours_graph, &theirs_graph)
        .context("semantic merge failed; leaving the working file untouched")?;

    let merged = format.serialize(&result.graph)?;
    if let Some(parent) = ours.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    fs::write(ours, merged).with_context(|| format!("could not write {}", ours.display()))?;

    if result.conflicts.is_empty() {
        git_state::clear_conflict(ours)?;
        eprintln!("vgit: semantic merge clean.");
        Ok(0)
    } else {
        git_state::record_conflict(ours, format, &base_text, &ours_text, &theirs_text)?;
        eprintln!(
            "vgit: {} unresolved semantic conflict{} in {}",
            result.conflicts.len(),
            if result.conflicts.len() == 1 { "" } else { "s" },
            ours.display()
        );
        for (index, conflict) in result.conflicts.iter().enumerate() {
            eprintln!(
                "  [{index}] node \"{}\" field \"{}\"",
                conflict.node_id, conflict.field
            );
            eprintln!("      base:   {}", prop_text(conflict.base.as_ref()));
            eprintln!("      ours:   {}", prop_text(conflict.ours.as_ref()));
            eprintln!("      theirs: {}", prop_text(conflict.theirs.as_ref()));
        }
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

fn conflict_lines(conflicts: &[FileConflict]) -> Vec<String> {
    let mut lines = Vec::new();
    for (index, conflict) in conflicts.iter().enumerate() {
        let subject = conflict
            .node_id
            .as_ref()
            .map(|node_id| format!("node \"{node_id}\""))
            .unwrap_or_else(|| "file".to_owned());
        lines.push(format!(
            "  [{index}] {} — {} field \"{}\"",
            conflict.path.display(),
            subject,
            conflict.field
        ));
        lines.push(format!(
            "      base:   {}",
            prop_text(conflict.base.as_ref())
        ));
        lines.push(format!(
            "      ours:   {}",
            prop_text(conflict.ours.as_ref())
        ));
        lines.push(format!(
            "      theirs: {}",
            prop_text(conflict.theirs.as_ref())
        ));
    }
    lines
}

fn print_conflict_list(conflicts: &[FileConflict]) {
    for line in conflict_lines(conflicts) {
        eprintln!("{line}");
    }
}

fn print_conflict_list_stdout(conflicts: &[FileConflict]) {
    for line in conflict_lines(conflicts) {
        println!("{line}");
    }
}

fn normalize_lifecycle_paths(repo: &Repo, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut paths = BTreeSet::new();
    for file in files {
        paths.insert(repo.normalize_manifest_path(file)?);
    }
    Ok(paths.into_iter().collect())
}

fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn dirty_working_files_for(
    repo: &Repo,
    manifest: &BTreeMap<PathBuf, vgit_core::SnapshotHash>,
    paths: &[PathBuf],
    missing_is_dirty: bool,
) -> Result<Vec<PathBuf>> {
    let mut dirty = Vec::new();
    for path in paths {
        let Some(snapshot) = manifest.get(path) else {
            continue;
        };
        let absolute = repo.resolve_repo_path(path, false)?;
        if !absolute.is_file() {
            if missing_is_dirty {
                dirty.push(path.clone());
            }
            continue;
        }
        match repo.read_working_graph(path) {
            Ok((_, working)) => {
                let committed = repo.store.read_snapshot(*snapshot)?;
                if !diff(&committed, &working).is_empty() {
                    dirty.push(path.clone());
                }
            }
            Err(_) => dirty.push(path.clone()),
        }
    }
    Ok(dirty)
}

fn remove_working_file(repo: &Repo, path: &Path) -> Result<bool> {
    let absolute = repo.resolve_repo_path(path, false)?;
    match fs::remove_file(&absolute) {
        Ok(()) => {
            prune_empty_parents(repo, &absolute);
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("could not remove {}", absolute.display()))
        }
    }
}

fn prune_empty_parents(repo: &Repo, path: &Path) {
    let mut current = path.parent();
    while let Some(directory) = current {
        if directory == repo.root || !directory.starts_with(&repo.root) {
            break;
        }
        match fs::remove_dir(directory) {
            Ok(()) => current = directory.parent(),
            Err(_) => break,
        }
    }
}

fn ensure_graph_formats(
    repo: &Repo,
    graphs: &BTreeMap<PathBuf, vgit_core::SceneGraph>,
    formats: &mut BTreeMap<PathBuf, Format>,
) {
    for (path, graph) in graphs {
        formats.entry(path.clone()).or_insert_with(|| {
            repo.format_for_path(path)
                .unwrap_or_else(|| Format::for_graph(graph))
        });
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
