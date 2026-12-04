//! Command-line interface and Git bridge for vgit.

mod commands;
mod git;
mod git_state;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use vgit_core::Author;

#[derive(Debug, Parser)]
#[command(
    name = "vgit",
    version,
    about = "Semantic version control for SVG scenes and design tokens",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Initialize a vgit repository in the current directory.
    Init,

    /// Commit semantic snapshots of visual files to the current branch.
    Checkpoint {
        /// Files to checkpoint (.svg, .json, or .tokens).
        files: Vec<PathBuf>,
        /// Checkpoint every supported visual file in the repository.
        #[arg(long)]
        all: bool,
        /// Commit message.
        #[arg(short, long)]
        message: String,
        /// Commit author kind.
        #[arg(long, value_enum, default_value_t = AuthorArg::Human)]
        author: AuthorArg,
    },

    /// List branches, or create a branch at the current HEAD.
    Branch { name: Option<String> },

    /// Switch branches, restoring the target manifest and removing files absent there.
    Switch {
        branch: String,
        /// Force the switch even when tracked working files have unsaved changes.
        #[arg(long)]
        force: bool,
    },

    /// Show commit history for the current branch.
    Log,

    /// Show branch, tracked files, and semantic working-tree status.
    Status,

    /// Delete tracked files from the working tree and manifest.
    Rm {
        files: Vec<PathBuf>,
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long, value_enum, default_value_t = AuthorArg::Human)]
        author: AuthorArg,
        /// Delete even if a file has uncheckpointed semantic changes.
        #[arg(long)]
        force: bool,
    },

    /// Rename a tracked visual file and move its manifest entry.
    Mv {
        from: PathBuf,
        to: PathBuf,
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long, value_enum, default_value_t = AuthorArg::Human)]
        author: AuthorArg,
    },

    /// Remove files from tracking/manifest while leaving them on disk.
    Untrack {
        files: Vec<PathBuf>,
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long, value_enum, default_value_t = AuthorArg::Human)]
        author: AuthorArg,
    },

    /// Merge another branch into the current branch.
    Merge {
        branch: String,
        /// Commit message used for a clean or fully resolved merge.
        #[arg(short, long)]
        message: Option<String>,
        /// Merge commit author kind.
        #[arg(long, value_enum, default_value_t = AuthorArg::Human)]
        author: AuthorArg,
    },

    /// Resolve one pending semantic conflict.
    Resolve {
        /// Conflict index from `vgit merge` or `vgit status`.
        conflict_index: usize,
        /// Keep the current branch's value.
        #[arg(long, conflicts_with = "theirs")]
        ours: bool,
        /// Keep the incoming branch's value.
        #[arg(long, conflicts_with = "ours")]
        theirs: bool,
    },

    /// Undo the latest commit, branch, or merge operation.
    Undo,

    /// Redo the most recently undone operation.
    Redo,

    /// Semantically diff two files.
    Diff {
        file_a: PathBuf,
        file_b: PathBuf,
        /// Print the SceneDiff as JSON.
        #[arg(long)]
        json: bool,
        /// Write a self-contained interactive HTML diff.
        #[arg(long, value_name = "OUT.html")]
        html: Option<PathBuf>,
    },

    /// Diff a path between two Git revisions using Git object storage.
    GitDiff {
        rev_a: String,
        rev_b: String,
        path: PathBuf,
        /// Print the SceneDiff as JSON.
        #[arg(long)]
        json: bool,
        /// Write a self-contained interactive HTML diff.
        #[arg(long, value_name = "OUT.html")]
        html: Option<PathBuf>,
    },

    /// Git merge driver entry point: merge base/ours/theirs semantic documents.
    GitMergeDriver {
        base: PathBuf,
        ours: PathBuf,
        theirs: PathBuf,
    },

    /// Configure the current Git repository to use vgit as a merge driver.
    InstallGitDriver,

    /// Launch the vgit MCP stdio server for AI agents.
    Mcp {
        /// Repository root to sandbox MCP operations to.
        #[arg(long)]
        repo: Option<PathBuf>,
    },

    /// Clone a Git repository and install the semantic merge driver.
    Clone { url: String, dir: Option<PathBuf> },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AuthorArg {
    Human,
    Agent,
}

impl AuthorArg {
    fn into_author(self) -> Author {
        let configured = std::env::var("VGIT_AUTHOR_NAME")
            .ok()
            .filter(|name| !name.trim().is_empty());
        match self {
            Self::Human => Author::human(
                configured
                    .or_else(|| std::env::var("USER").ok())
                    .unwrap_or_else(|| "human".to_owned()),
            ),
            Self::Agent => Author::agent(configured.unwrap_or_else(|| "agent".to_owned())),
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("vgit: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<u8> {
    match cli.command {
        Command::Init => {
            commands::init()?;
            Ok(0)
        }
        Command::Checkpoint {
            files,
            all,
            message,
            author,
        } => {
            commands::checkpoint(&files, all, &message, author.into_author())?;
            Ok(0)
        }
        Command::Branch { name } => {
            commands::branch(name.as_deref())?;
            Ok(0)
        }
        Command::Switch { branch, force } => {
            commands::switch(&branch, force)?;
            Ok(0)
        }
        Command::Log => {
            commands::log()?;
            Ok(0)
        }
        Command::Status => {
            commands::status()?;
            Ok(0)
        }
        Command::Rm {
            files,
            message,
            author,
            force,
        } => {
            commands::rm(&files, message.as_deref(), author.into_author(), force)?;
            Ok(0)
        }
        Command::Mv {
            from,
            to,
            message,
            author,
        } => {
            commands::mv(&from, &to, message.as_deref(), author.into_author())?;
            Ok(0)
        }
        Command::Untrack {
            files,
            message,
            author,
        } => {
            commands::untrack(&files, message.as_deref(), author.into_author())?;
            Ok(0)
        }
        Command::Merge {
            branch,
            message,
            author,
        } => commands::merge(&branch, message.as_deref(), author.into_author()),
        Command::Resolve {
            conflict_index,
            ours,
            theirs,
        } => commands::resolve(conflict_index, ours, theirs),
        Command::Undo => {
            commands::undo()?;
            Ok(0)
        }
        Command::Redo => {
            commands::redo()?;
            Ok(0)
        }
        Command::Diff {
            file_a,
            file_b,
            json,
            html,
        } => {
            commands::diff_files(&file_a, &file_b, json, html.as_deref())?;
            Ok(0)
        }
        Command::GitDiff {
            rev_a,
            rev_b,
            path,
            json,
            html,
        } => {
            commands::git_diff(&rev_a, &rev_b, &path, json, html.as_deref())?;
            Ok(0)
        }
        Command::GitMergeDriver { base, ours, theirs } => {
            commands::git_merge_driver(&base, &ours, &theirs)
        }
        Command::InstallGitDriver => {
            commands::install_git_driver()?;
            Ok(0)
        }
        Command::Mcp { repo } => {
            let repo = match repo {
                Some(repo) => repo,
                None => std::env::current_dir()?,
            };
            vgit_mcp::serve_stdio(repo)?;
            Ok(0)
        }
        Command::Clone { url, dir } => {
            commands::clone(&url, dir.as_deref())?;
            Ok(0)
        }
    }
}
