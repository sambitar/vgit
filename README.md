<div align="center">

<img src="examples/vgit-logo/merged.svg" alt="vgit logo" width="128"/>

# vgit

**Semantic version control for visual & structured assets — SVGs, W3C design tokens, creative tools, and AI agents.**

[![CI](https://github.com/sambitar/vgit/actions/workflows/ci.yml/badge.svg)](https://github.com/sambitar/vgit/actions/workflows/ci.yml)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![MCP Ready](https://img.shields.io/badge/MCP-10%20agent%20tools-purple.svg)](#ai-agents-over-mcp)
[![Offline HTML Diff](https://img.shields.io/badge/visual%20diff-zero--CDN%20HTML-brightgreen.svg)](#see-it-in-action)

[See It in Action](#see-it-in-action) • [Why vgit](#why-vgit) • [Features](#key-features) • [Quickstart](#quickstart) • [AI Agents (MCP)](#ai-agents-over-mcp) • [Rust API](#rust-api)

</div>

---

Traditional version control compares files **line by line**. That works great for source code — and falls apart on visual assets. Moving one SVG group shifts dozens of lines, editing two properties on the same JSON token triggers a text conflict, and `<<<<<<< HEAD` markers corrupt the file completely.

**`vgit`** understands **structure and intent**:
1. Parses visual & structured files into a universal **`SceneGraph`** (`NodeId`, hierarchy, typed properties, content-addressed assets).
2. Diffs and 3-way merges by **`(NodeId, PropertyKey)`** — even matching **ID-less SVG elements** by structural/geometry fingerprint so insertions never look like mass replacements.
3. Never corrupts a file on conflict — conflicts are **first-class, non-blocking records** (`base`, `ours`, `theirs`) stored alongside a valid working document.
4. Drops straight into **existing Git repositories** (`vgit git-diff`, `vgit install-git-driver`, `vgit clone`) or runs standalone across multi-file design folders.

---

## See It in Action

### 1. Semantic 3-Way Merge on a Real Vector Logo ([`examples/vgit-logo/`](examples/vgit-logo/))

A human designer and an AI agent edit the **exact same SVG logo** in parallel on two branches — touching different elements and properties:

<table>
  <tr>
    <td align="center" width="25%">
      <img src="examples/vgit-logo/base.svg" width="140" alt="Base logo"/><br/>
      <strong>Base</strong><br/>
      <code>base.svg</code>
    </td>
    <td align="center" width="25%">
      <img src="examples/vgit-logo/main-human.svg" width="140" alt="Human branch"/><br/>
      <strong><code>main</code> (Human)</strong><br/>
      Thickens <code>shield-ring</code>, warms <code>core-gem</code> &amp; <code>merge-node</code>
    </td>
    <td align="center" width="25%">
      <img src="examples/vgit-logo/ai-agent.svg" width="140" alt="AI agent branch"/><br/>
      <strong><code>ai/v2</code> (Agent)</strong><br/>
      Recolors <code>branch-left/right</code>, <code>tip-*</code> &amp; <code>spark</code>
    </td>
    <td align="center" width="25%">
      <img src="examples/vgit-logo/merged.svg" width="140" alt="Merged logo"/><br/>
      <strong>Merged Cleanly ✓</strong><br/>
      Zero conflicts via <code>vgit</code>
    </td>
  </tr>
</table>

```sh
vgit diff examples/vgit-logo/base.svg examples/vgit-logo/merged.svg
```

```text
11 semantic changes (svg):
  ~ node "bg-plate"     fill: #0F172A → #090F1E
  ~ node "branch-left"  stroke: #64748B → #38BDF8
  ~ node "branch-right" stroke: #475569 → #10B981
  ~ node "core-gem"     fill: #3B82F6 → #F59E0B
  ~ node "merge-node"   fill: #3B82F6 → #F59E0B  (r: 16 → 18)
  ~ node "shield-ring"  stroke: #334155 → #E2E8F0  (stroke-width: 3 → 6)
  ~ node "spark"        fill: #475569 → #A78BFA
  ~ node "tip-left"     fill: #94A3B8 → #38BDF8
  ~ node "tip-right"    fill: #64748B → #34D399
```

### 2. Interactive Offline Visual Diff (Swipe Slider + Onion Skin + Semantic Inspector)

Run one command to inspect the exact same merge in a **100% offline, single-file HTML report** — drag the **Swipe Slider**, switch to **Side-by-Side** or **Onion Skin**, and click any semantic change to outline that exact SVG element:

```sh
vgit diff examples/vgit-logo/base.svg examples/vgit-logo/merged.svg --html diff.html
```

<div align="center">
  <img src="docs/assets/vgit-diff-swipe.png" alt="vgit interactive offline HTML visual diff showing Swipe Slider splitting the vgit logo and Semantic Changes panel with color swatches" width="540"/>
</div>

---

## Why vgit?

| Capability | Plain Git | **`vgit`** |
| :--- | :--- | :--- |
| **Diff granularity** | Line-by-line text (`+` / `-`) | **Semantic `(NodeId, PropKey)`** (`PropChanged`, `NodeMoved`, `NodeReordered`, `AssetChanged`) |
| **ID-less SVG edits** | Inserted elements shift lines & break diffs | **Structural fingerprint matching** recognizes shifted elements as additions, not replacements |
| **3-way merge** | Adjacent lines collide | **Auto-merges** disjoint nodes *and* different properties on the same node |
| **Merge conflicts** | `<<<<<<< HEAD` corrupts SVG/JSON | **Non-blocking `Conflict` records** — working files stay valid and resolvable via `vgit resolve` |
| **Visual review** | Raw XML / JSON text | **Offline single-file HTML diff** (Side-by-Side, Swipe Slider, Onion-Skin + color swatches) |
| **Multi-agent safety** | Concurrent writes race or clobber | **Advisory repo lock + `expected_head` CAS** + atomic writes + global `oplog` (`vgit undo` / `vgit redo`) |
| **Crash safety** | Partial ref/oplog/working-tree updates | **Write-ahead `.vgit/txn.json` + `.vgit/switch-txn.json`**, idempotent replay, fsync + atomic rename |
| **AI agent tooling** | No node-level semantics | **Sandboxed stdio MCP (`vgit mcp`)** with `Agent` vs `Human` history & `vgit_cherry_pick_node` |

---

## Who It's For

- **Design Systems & Frontend Teams** — Keep `*.svg` icons, illustrations, and `*.tokens.json` inside your normal Git/GitHub repo, review PRs with interactive **Swipe Slider HTML diffs**, and eliminate messy SVG/JSON merge conflicts.
- **AI Coding & Design Agents** — Let agents explore on isolated branches (`ai/hero-v2`), compare changes visually, cherry-pick a single redesigned `NodeId`, or roll back any step with `vgit undo` — safely protected by repository locking and compare-and-swap head checks.
- **Creative Tool & Engine Builders** — Embed [`vgit-core`](crates/vgit-core) directly in your Rust app or editor by implementing one trait (`SceneAdapter`) to get semantic diff, 3-way merge, BLAKE3 asset deduplication, and non-blocking conflicts out of the box.

---

## Key Features

- **Multi-File Repositories & Git Compatibility** — Track entire design folders (`hero.svg`, `icons.svg`, `tokens.json`) with `vgit checkpoint --all`, then add, modify, `vgit rm`, `vgit mv`, or `vgit untrack` individual files. Branch switching restores the target manifest, removes files not present there, and refuses to discard unsaved tracked edits unless `--force`.
- **Unified Conflict Resolution** — Whether a conflict comes from `vgit merge` or `git merge` (via `vgit git-merge-driver`), `vgit status` and `vgit resolve` share the exact same path-keyed structured resolution flow.
- **Fingerprint Identity Reconciliation** — Even when SVGs omit `id="..."` attributes, `vgit` matches moved or shifted elements by tag, geometry/path, and neighbor context before diffing and merging. Ambiguous repeated elements require unique context or remain unmatched instead of silently swapping identity.
- **Ordered SVG Mixed Content** — Text runs around child elements (`<text>Hello <tspan>world</tspan>!</text>`) are represented as ordered synthetic text nodes, so serialization never reorders text around tags.
- **Interactive Offline Visual Diffs (`vgit-html`)** — Zero-CDN single-file HTML report with **Side-by-Side**, **Swipe Slider**, and **Onion-Skin** modes, searchable/filterable change panels, inline color swatches, click-to-highlight IDs, XSS SVG sanitization, and structured token diff tables.
- **Concurrency-Safe BLAKE3 Store & `oplog`** — Content-addressed snapshots and blobs deduplicate assets across branches, guarded by `.vgit/lock`, atomic writes, and `expected_head` CAS.
- **Write-Ahead Crash Recovery & Persistent Redo** — Ref/oplog/config/merge-state mutations journal their intent to `.vgit/txn.json` before changing state. `Store::open` and every mutation replay or complete unfinished transactions idempotently. Branch switches journal target commits, content-addressed file writes, and deletions to `.vgit/switch-txn.json`, and the next command deterministically completes an interrupted working-tree switch. `vgit undo` pushes entries to `.vgit/redo.json`, so `vgit redo` survives process restarts.

---

## Architecture

```mermaid
flowchart LR
    subgraph Adapters["Format Adapters (SceneAdapter)"]
        SVG["SVG Adapter + Fingerprint Reconciliation"]
        TOK["JSON / W3C Tokens Adapter"]
        CUSTOM["Your App / Engine Adapter"]
    end

    subgraph Core["vgit-core"]
        IR["Universal SceneGraph IR"]
        DIFF["3-Way Semantic Diff & Merge"]
        STORE["BLAKE3 Store + Lock/CAS + Oplog"]
        IR --> DIFF --> STORE
    end

    subgraph Surfaces["Tools & Integrations"]
        HTML["vgit-html (Offline Swipe / Onion-Skin Diff)"]
        CLI["vgit-cli (Multi-File VCS + Git Bridge)"]
        MCP["vgit-mcp (Sandboxed AI Agent Server)"]
    end

    SVG --> IR
    TOK --> IR
    CUSTOM --> IR
    Core --> HTML
    Core --> CLI
    Core --> MCP
```

See [ARCHITECTURE.md](ARCHITECTURE.md) for full details on the `SceneGraph` IR, fingerprint reconciliation, conflict model, `.vgit/` storage format, HTML sanitizer, Git driver, and MCP security boundary.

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

### 1. Drop Into Any Existing Git Repo (30 Seconds)

Keep using `git` as usual — let `vgit` handle visual diffs and semantic merges:

```sh
# Visually diff any SVG or design token file in Git history (opens offline HTML report)
vgit git-diff HEAD~1 HEAD assets/logo.svg --html diff.html
vgit git-diff main feature design/tokens.tokens.json --json

# Enable semantic 3-way merging for *.svg and *.tokens.json in your Git repo
vgit install-git-driver

# Or clone any Git repo with the semantic merge driver pre-wired
vgit clone https://github.com/acme/design-system.git
```

If `git merge` hits a semantic conflict, `vgit git-merge-driver` keeps the file valid, exits `1`, and records the conflict so you can inspect and resolve it cleanly with `vgit status` and `vgit resolve`.

---

### 2. Interactive Offline Visual Diffs

Compare any two files or directories:

```sh
vgit diff before.svg after.svg --html diff.html
vgit diff before.tokens.json after.tokens.json --html tokens.html
vgit diff before.svg after.svg --json
```

The generated HTML requires **zero internet or CDN** and includes:
- **Side by Side**, **Swipe Slider** (draggable divider), and **Onion Skin** (opacity slider)
- Searchable & filterable semantic change list (`Added`, `Removed`, `Moved`, `Reordered`, `Property`, `Asset`, `Conflict`)
- Inline color swatches and click-to-highlight matching SVG elements

---

### 3. Standalone Multi-File Semantic VCS

Track one or more visual files in a folder with `Human` / `Agent` attribution and instant undo:

```sh
mkdir design-kit && cd design-kit
# add hero.svg, icons.svg, tokens.json...

vgit init
vgit checkpoint --all -m "initial kit"

vgit branch ai/dark-refresh
vgit switch ai/dark-refresh
# edit hero.svg and tokens.json...
vgit checkpoint --all -m "refresh palette" --author agent

vgit switch main
# edit hero.svg border...
vgit checkpoint hero.svg -m "thicker card border"

vgit merge ai/dark-refresh
vgit status
vgit log
vgit undo
vgit redo
```

File lifecycle is explicit:

```sh
vgit rm old-icon.svg -m "remove obsolete icon"     # delete + untrack
vgit mv icons.svg icons-v2.svg -m "rename icon set" # rename manifest path
vgit untrack notes.svg -m "stop tracking notes"     # leave file on disk
vgit switch ai/dark-refresh                          # refuses unsaved tracked edits
vgit switch ai/dark-refresh --force                  # discard and switch
```

When a conflict occurs, `vgit` keeps every file valid and lets you resolve conflicts by index:

```sh
vgit status
# [0] hero.svg :: node "badge" field "prop:fill" (ours: #8B5CF6, theirs: #EF4444)
vgit resolve 0 --theirs
```

---

### 4. AI Agents over MCP

`vgit mcp` runs a stdio Model Context Protocol server locked to a single repository. All paths are canonicalized and rejected if they contain `..`, point outside the repo, or escape through symlinks.

#### Client Config (Claude Code / Cursor / Antigravity)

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

#### Exposed Tools (10)

| Tool | Purpose |
| :--- | :--- |
| `vgit_status` | Active branch, tracked files, head commit, and unresolved conflicts |
| `vgit_log` | Commit history tagged with `Human` or `Agent` author |
| `vgit_branch` | List or create exploration branches (e.g. `ai/hero-v2`) |
| `vgit_switch` | Switch branches, clean up differing file sets, guard unsaved changes (`force` optional) |
| `vgit_checkpoint` | Snapshot one or more tracked files (`Agent` authored) |
| `vgit_diff` | Emit semantic `SceneDiff` JSON + optional offline HTML report |
| `vgit_merge` | Semantic 3-way merge returning clean commit or indexed conflicts |
| `vgit_cherry_pick_node` | Selectively apply one `NodeId` (or subtree) from another branch |
| `vgit_resolve_conflict` | Resolve an indexed conflict (`ours`, `theirs`, or custom value) |
| `vgit_undo` | Revert the latest operation via the `oplog` (redo state is persisted) |

---

## Rust API

Embed semantic diff, 3-way merge, and BLAKE3 storage in any Rust tool or editor:

```rust
use vgit_core::{merge, Author, NodeId, PropValue, SceneGraph, SceneNode, Store};

fn main() -> Result<(), vgit_core::Error> {
    let mut base = SceneGraph::new("root", "group");
    base.add_child(&NodeId::from("root"), SceneNode::new("box", "rect"))?;

    let mut ours = base.clone();
    ours.set_prop(&NodeId::from("box"), "fill", PropValue::color("#ff0000"))?;

    let mut theirs = base.clone();
    theirs.set_prop(&NodeId::from("box"), "stroke", PropValue::color("#0000ff"))?;

    let merged = merge(&base, &ours, &theirs)?;
    assert!(!merged.has_conflicts());

    let store = Store::init(".")?;
    store.commit("main", &merged.graph, "recolor box", Author::agent("design-bot"))?;
    let _ = store.undo_last()?;
    Ok(())
}
```

Implement `SceneAdapter` to plug in any custom format, and call `vgit_html::render` to generate standalone visual diff reports.

---

## Workspace Crates

| Crate | Responsibility |
| :--- | :--- |
| [`vgit-core`](crates/vgit-core) | `SceneGraph` IR, semantic diff/merge, ambiguity-safe fingerprint reconciliation, BLAKE3 store, WAL transactions, lock/CAS, persistent undo/redo |
| [`vgit-adapters`](crates/vgit-adapters) | SVG adapter (ID-less fingerprints, ordered mixed content) and JSON / W3C Design Tokens adapter |
| [`vgit-html`](crates/vgit-html) | Self-contained, XSS-sanitized interactive visual diff HTML renderer |
| [`vgit-cli`](crates/vgit-cli) | `vgit` binary, multi-file VCS commands, Git diff/merge bridge, MCP launcher |
| [`vgit-mcp`](crates/vgit-mcp) | Sandboxed stdio MCP server for AI agents |

---

## Verification

```sh
cargo test --workspace
```

All workspace tests cover graph invariants, deterministic canonicalization, typed diffs, 3-way merges and fuzzing, non-blocking conflicts, BLAKE3 dedupe, concurrent checkpoint CAS/locking, ID-less SVG fingerprint reconciliation, ordered mixed content including whitespace and `xml:space="preserve"`, multi-file manifests and lifecycle commands, WAL crash recovery at every phase, recoverable working-tree switches, persistent undo/redo, offline HTML rendering & sanitization, native and Git merge-driver conflicts, and MCP JSON-RPC security. A feature-gated suite spawns real `vgit` subprocesses, aborts them at controlled failpoints during checkpoint/switch/merge, and verifies recovery in fresh processes. GitHub Actions runs the suite on Ubuntu and macOS.

### v1.0 release gate

| Required behavior | Automated coverage |
| :--- | :--- |
| Crash recovery mid-commit/merge/switch | Transaction journal tests plus real subprocess failpoint recovery for checkpoint, switch, and merge |
| Concurrent checkpoints without lost history | Store-level and simultaneous CLI checkpoint tests |
| Deletion, rename, untracking | `vgit rm`, `vgit mv`, `vgit untrack` integration tests |
| Branch switching with differing file sets | Exact working-directory + manifest tests, empty manifests, and interrupted-switch completion at each failpoint |
| SVG mixed-content round-trip | Ordered text-run tests plus default inter-element spaces and `xml:space="preserve"` |
| ID-less insertion/deletion/reordering | Typed semantic diff and merge identity tests |
| Ambiguous identical elements | Disjoint-edit preservation and deterministic insertion/deletion/reorder tests |
| Native + Git conflict resolution | Standalone merge/resolve and `.git/vgit` merge-driver state tests |
| Undo/redo across reopen/restart | Core reopen tests and separate CLI process tests |
| Documented CLI & MCP workflows | Lifecycle, diff, merge, Git bridge, HTML, and stdio MCP integration suites |

---

## License

Licensed under the [MIT License](LICENSE).
