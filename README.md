<div align="center">

# vgit

**Visual semantic version control for scenes, SVGs, design tokens, and AI agents.**

[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![MCP Ready](https://img.shields.io/badge/MCP-10%20agent%20tools-purple.svg)](#ai-agents-over-mcp)
[![Offline HTML Diff](https://img.shields.io/badge/visual%20diff-zero--CDN%20HTML-brightgreen.svg)](#interactive-offline-visual-diffs)

[Why vgit](#why-vgit) • [Features](#key-features) • [Architecture](#architecture) • [Quickstart](#quickstart) • [AI Agents (MCP)](#ai-agents-over-mcp) • [Rust API](#rust-api)

</div>

---

**`vgit`** compares and merges visual artifacts by **structure and intent** instead of by text line. It parses scenes into a universal `SceneGraph`, runs three-way semantic diffs and merges by stable node identity (`NodeId` + property key), deduplicates objects and binary blobs in a BLAKE3 content-addressed store, and generates self-contained interactive visual diff reports.

Conflicts are **first-class, non-blocking records** — so humans and AI agents can inspect and resolve them without `<<<<<<< HEAD` markers ever corrupting a design file.

---

## Why vgit?

| Capability | Plain Git | Cloud Design Tools | **`vgit`** |
| :--- | :--- | :--- | :--- |
| **Diff granularity** | Line-by-line text | None (manual inspection) | **Semantic `(NodeId, PropKey)`** (`PropChanged`, `NodeMoved`, `NodeReordered`) |
| **Branching & merging** | Breaks JSON/SVG across shifted lines | Linear history; dead "Duplicate" copies | **True 3-way semantic merge** across branches |
| **Merge conflicts** | `<<<<<<< HEAD` corrupts the file | Last-write-wins / overwrites | **Non-blocking first-class conflicts** stored cleanly alongside a valid document |
| **Visual inspection** | Raw XML / unreadable JSON | Cloud-locked preview | **Offline single-file HTML diff** (Side-by-Side, Swipe Slider, Onion-Skin) |
| **Rollbacks** | Manual reflog gymnastics | Basic checkpoints | **Global `oplog` (`vgit undo`)** across commits, branches, and merges |
| **Existing Git repos** | Native | Not compatible | **Drop-in `git-diff`, `git-merge-driver`, and `vgit clone`** |
| **AI agent safety** | Agents overwrite live files | Risky direct canvas edits | **Sandboxed stdio MCP server** with per-node cherry-picking (`vgit_cherry_pick_node`) |

---

## Key Features

- **Semantic Three-Way Merge (`(NodeId, PropKey)`)** — Disjoint node edits and even edits to *different properties on the same node* (e.g. `fill` on `main` + `stroke` on `feature`) auto-merge with zero conflicts.
- **First-Class Non-Blocking Conflicts** — Conflicting edits write a valid provisional document immediately and record typed `Conflict` entries (`base`, `ours`, `theirs`) for resolution via `ours`, `theirs`, or a custom value.
- **Interactive Offline Visual Diffs (`vgit-html`)** — Zero-CDN, zero-network single-file HTML output with **Side-by-Side**, **Swipe Slider**, and **Onion-Skin** modes, searchable/filterable change lists, inline color swatches, click-to-highlight SVG IDs, XSS sanitization, and structured fallback tables for W3C Design Tokens.
- **Drop-In Git Bridge** — Visually diff any Git history with `vgit git-diff`, install semantic merging into any existing repository with `vgit install-git-driver`, or clone open-source visual repos pre-wired with `vgit clone`.
- **Sandboxed AI Agent MCP (`vgit mcp`)** — 10 JSON-RPC tools over stdio (`vgit_status`, `vgit_log`, `vgit_branch`, `vgit_switch`, `vgit_checkpoint`, `vgit_diff`, `vgit_merge`, `vgit_cherry_pick_node`, `vgit_resolve_conflict`, `vgit_undo`) with strict canonical path containment against traversal and symlink escapes.
- **BLAKE3 Store & Global Undo** — Content-addressed snapshots and blobs deduplicate unchanged nodes/assets across branches, backed by an append-only `oplog.jsonl` so `vgit undo` cleanly reverses commits, branches, and merges.

---

## Architecture

```mermaid
flowchart LR
    subgraph Adapters["Format Adapters (SceneAdapter)"]
        SVG["SVG Adapter"]
        TOK["JSON / W3C Tokens Adapter"]
        CUSTOM["Custom App / Engine Adapters"]
    end

    subgraph Core["vgit-core"]
        IR["Universal SceneGraph IR"]
        DIFF["Semantic Diff & 3-Way Merge"]
        STORE["BLAKE3 Object Store + Oplog"]
        IR --> DIFF --> STORE
    end

    subgraph Interfaces["Surfaces"]
        HTML["vgit-html (Offline Swipe / Onion-Skin Diff)"]
        CLI["vgit-cli (Standalone VCS + Git Bridge)"]
        MCP["vgit-mcp (Sandboxed AI Agent Server)"]
    end

    SVG --> IR
    TOK --> IR
    CUSTOM --> IR
    Core --> HTML
    Core --> CLI
    Core --> MCP
```

See [ARCHITECTURE.md](ARCHITECTURE.md) for full details on the `SceneGraph` IR, merge conflict model, `.vgit/` storage format, HTML sanitizer, Git driver integration, and MCP security boundary.

---

## Installation

Requires **Rust 1.85+**:

```sh
cargo install --path crates/vgit-cli
```

Or build the release binary at `target/release/vgit`:

```sh
cargo build --release -p vgit-cli
```

---

## Quickstart

### 1. Use in Any Existing Git Repository Today

No repository migration required — `vgit` works alongside standard Git right away:

```sh
# Generate an interactive offline HTML visual diff directly from Git history
vgit git-diff HEAD~1 HEAD scene.svg --html git-diff.html
vgit git-diff main feature design/tokens.tokens.json --json

# Install semantic 3-way merging for *.svg and *.tokens.json in your current Git repo
vgit install-git-driver

# Or clone an existing Git repo with the semantic merge driver pre-configured
vgit clone https://github.com/acme/design-system.git
```

`vgit install-git-driver` configures local Git settings and `.gitattributes`:

```text
merge.vgit.name = vgit semantic merge driver
merge.vgit.driver = vgit git-merge-driver %O %A %B
```

```text
*.svg merge=vgit
*.tokens.json merge=vgit
```

During `git merge` or `git pull`, `vgit git-merge-driver` performs a semantic three-way merge, always writes a valid merged document, and exits `0` on clean merge or `1` with a conflict summary when unresolved semantic conflicts remain.

---

### 2. Interactive Offline Visual Diffs

Compare any two SVG or W3C Design Token JSON files:

```sh
vgit diff before.svg after.svg --html diff.html
vgit diff before.tokens.json after.tokens.json --html tokens.html
vgit diff before.svg after.svg --json
```

The generated HTML works completely offline (inline CSS & JS, zero external requests) and provides:

- **Side by Side**, **Swipe Slider** (draggable divider), and **Onion Skin** (opacity slider)
- Filterable and searchable semantic change panel
- Inline color swatches for color properties and hex values
- Click-to-highlight matching SVG `id` elements across both previews
- Automatic structured key-path diff table fallback for JSON / W3C Design Tokens

---

### 3. Standalone Semantic VCS

`vgit` tracks a working visual file inside `.vgit/` using semantic snapshots instead of text diffs:

```sh
mkdir scene-demo && cd scene-demo
# add scene.svg...

vgit init
vgit checkpoint scene.svg -m "initial scene"

vgit branch feature
vgit switch feature
# edit scene.svg...
vgit checkpoint scene.svg -m "feature edit" --author agent

vgit switch main
# edit scene.svg...
vgit checkpoint scene.svg -m "main edit"

vgit merge feature
vgit status
vgit log
vgit undo
```

When a merge encounters a conflict, `vgit` writes a valid provisional file (using `ours`), exits with status `1`, and records structured conflicts in `.vgit/merge-state.json`:

```sh
vgit merge feature
# conflict [0]: node "box", field "prop:fill"
vgit resolve 0 --theirs
vgit status
```

Resolving the final conflict completes the merge commit, and `vgit undo` reverses any latest commit, branch, or merge operation via the oplog.

---

### 4. AI Agents over MCP

`vgit mcp` runs a stdio Model Context Protocol server locked to a single initialized `vgit` repository. All file arguments are canonicalized and rejected if they contain `..`, point outside the repo, or escape via symlinks.

#### Client Configuration (Claude Code / Cursor / Antigravity)

Add to `.mcp.json` or `.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "vgit": {
      "command": "vgit",
      "args": ["mcp", "--repo", "/absolute/path/to/your/scene-repo"]
    }
  }
}
```

#### Exposed Agent Tools (10)

| Tool | Purpose |
| :--- | :--- |
| `vgit_status` | Active branch, head commit, and unresolved conflicts |
| `vgit_log` | Commit history tagged with `Human` or `Agent` author |
| `vgit_branch` | List or create exploration branches (e.g. `ai/hero-v2`) |
| `vgit_switch` | Switch branches and restore the tracked working file |
| `vgit_checkpoint` | Snapshot the tracked visual file (`Agent` authored) |
| `vgit_diff` | Emit semantic `SceneDiff` JSON + optional offline HTML report |
| `vgit_merge` | Semantic 3-way merge returning clean commit or indexed conflicts |
| `vgit_cherry_pick_node` | Selectively apply one `NodeId` (or subtree) from another branch |
| `vgit_resolve_conflict` | Resolve an indexed conflict (`ours`, `theirs`, or custom value) |
| `vgit_undo` | Revert the latest operation via the oplog |

Example exploration flow:

```text
1. vgit_branch { "name": "ai/hero-v2" }
2. vgit_switch { "branch": "ai/hero-v2" }
3. edit the SVG, then vgit_checkpoint { "message": "redesign hero" }
4. vgit_diff { "from": "main", "to": "ai/hero-v2", "html_out": "reports/hero.html" }
5. vgit_cherry_pick_node { "branch": "ai/hero-v2", "node_id": "header", "include_subtree": true }
6. vgit_merge { "branch": "ai/hero-v2" }
7. vgit_resolve_conflict { "index": 0, "resolution": "custom", "value": "#0057ff" }
8. vgit_undo
```

---

## Rust API

Embed semantic diff, merge, and content-addressed storage directly in any Rust application:

```rust
use vgit_core::{merge, Author, NodeId, SceneGraph, SceneNode, Store};

fn main() -> Result<(), vgit_core::Error> {
    let mut base = SceneGraph::new("root", "group");
    base.add_child(&NodeId::from("root"), SceneNode::new("box", "rect"))?;

    let mut ours = base.clone();
    ours.set_prop(&NodeId::from("box"), "fill", vgit_core::PropValue::color("#ff0000"))?;

    let mut theirs = base.clone();
    theirs.set_prop(&NodeId::from("box"), "stroke", vgit_core::PropValue::color("#0000ff"))?;

    let merged = merge(&base, &ours, &theirs)?;
    assert!(!merged.has_conflicts());

    let store = Store::init(".")?;
    store.commit("main", &merged.graph, "recolor box", Author::agent("design-bot"))?;
    let _ = store.undo_last()?;
    Ok(())
}
```

Custom formats only need to implement `SceneAdapter` in `vgit-core`, and `vgit_html::render` converts two documents, a `SceneDiff`, and conflicts into a standalone diff page.

---

## Workspace Crates

| Crate | Responsibility |
| :--- | :--- |
| [`vgit-core`](crates/vgit-core) | `SceneGraph` IR, `SceneAdapter` trait, semantic diff/merge, BLAKE3 store, `oplog` |
| [`vgit-adapters`](crates/vgit-adapters) | Built-in SVG and JSON / W3C Design Tokens adapters |
| [`vgit-html`](crates/vgit-html) | Self-contained, XSS-sanitized interactive visual diff HTML renderer |
| [`vgit-cli`](crates/vgit-cli) | `vgit` binary, standalone VCS commands, Git diff/merge bridge, MCP launcher |
| [`vgit-mcp`](crates/vgit-mcp) | Sandboxed stdio MCP server for AI design & coding agents |

---

## Repository Layout (`.vgit/`)

```text
.vgit/
  blobs/<blake3-hex>   Deduplicated raw blobs, snapshots, and commit objects
  refs/heads/<branch>  Branch tip commit hashes
  oplog.jsonl          Reversible commit / branch / merge operation log
  config.json          Current branch and tracked working file
  merge-state.json     Active unresolved conflict state (when present)
```

---

## Verification

Run the full workspace test suite:

```sh
cargo test --workspace
```

Tests cover graph invariants, deterministic canonical serialization, typed diffs, 3-way semantic merges and randomized fuzzing, non-blocking conflicts and resolution, BLAKE3 deduplication, `oplog` undo, SVG and W3C Design Token round-trips, HTML rendering and SVG XSS sanitization, full CLI lifecycles, Git merge-driver exit codes, `git-diff` against Git repositories, `vgit clone` wiring, and MCP JSON-RPC workflows with path-traversal and symlink-escape rejection.

---

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT) at your option.
