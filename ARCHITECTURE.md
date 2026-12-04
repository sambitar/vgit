# vgit architecture (Milestone 5.1 / v1.0 release gate)

## 1. SceneGraph: the universal IR

Every supported format is translated into one adapter-neutral tree:

```rust
pub struct SceneGraph {
    pub root: NodeId,
    pub nodes: BTreeMap<NodeId, SceneNode>,
}

pub struct SceneNode {
    pub id: NodeId,                              // stable semantic identity
    pub kind: String,                            // element/tag/type name
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,                   // ordered; document/z-order
    pub props: BTreeMap<String, PropValue>,      // semantic properties
    pub assets: Vec<BlobHash>,                   // content-addressed assets
}

pub enum PropValue {
    Null, Bool(bool), Number(f64), String(String), Color(String),
    List(Vec<PropValue>), Map(BTreeMap<String, PropValue>),
}
```

`NodeId` is a validated opaque string. `BlobHash` is a 32-byte BLAKE3 digest rendered as 64
hex characters. There is exactly one root; every other node is reachable from it exactly once.

Invariants enforced by `SceneGraph::validate()`:

- non-empty graph, root exists, and the root has no parent;
- every non-root node has a parent, and every parent/child edge agrees in both directions;
- no duplicate siblings, self-edges, unreachable nodes, or cycles;
- node map keys and embedded node IDs agree;
- property names are non-empty and numeric values are finite.

Determinism comes from three rules: nodes and properties are `BTreeMap`-backed, children preserve
their semantic order, and canonical snapshots are serde JSON serialized from that shape. Node
insertion order, hash-map iteration, and whitespace never affect content hashes.

## 2. Adapter boundary

```rust
pub trait SceneAdapter {
    fn format_id(&self) -> &'static str;
    fn extensions(&self) -> &'static [&'static str];
    fn parse(&self, bytes: &[u8]) -> Result<SceneGraph>;
    fn serialize(&self, graph: &SceneGraph) -> Result<Vec<u8>>;
    fn preview_svg(&self, graph: &SceneGraph) -> Option<String>;
}
```

Adapters own format-specific identity and typing. The core never sees source text.

### SVG

- Each element becomes a node; its tag is `kind`.
- `id` is preserved verbatim as both node identity and the `id` property.
- Missing IDs get deterministic structural IDs from ancestor ID, tag, and sibling index, e.g.
  `svg/g:0/rect:0`; collisions are disambiguated deterministically.
- Attributes become typed props. Numeric attribute values become `Number`; color attributes
  become `Color`; direct significant text becomes the reserved `#text` property.
- Namespace declarations are retained on the elements that declare them, so prefixed attributes
  round-trip through the format (not only the common `xlink` case).
- Generated structural IDs remain deterministic for a single parse. Before semantic diff/merge,
  `vgit_core::reconcile_ids` matches ID-less nodes across base/ours/theirs using tag, stable
  geometry/path attributes, ancestor context, and sibling context. Existing nodes are re-keyed to
  their base IDs and inserted nodes receive collision-free derived IDs. Fills, strokes, classes,
  text, and other presentation data are excluded from fingerprints so recolors preserve identity.
- Mixed content is preserved as an ordered sequence: when an element has both significant direct
  text and element children, each text run becomes a synthetic `#text` scene node interleaved in
  the parent `children` vector. The serializer emits text nodes in place instead of hoisting text
  before child elements. Simple text-only elements retain the legacy `#text` property.
- Whitespace-only runs between child elements are retained for text-content elements (`text`,
  `tspan`, `textPath`, `title`, `desc`) and anywhere `xml:space="preserve"` is in scope. The
  attribute is inherited by descendants and can be reset with `xml:space="default"`.
- Serialization is canonical, escaped, deterministic, and emits a valid SVG document plus an
  optional SVG preview.

### JSON / W3C Design Tokens

- Every object key path is a node ID. Paths use JSON Pointer escaping (`~` → `~0`, `/` → `~1`),
  rooted at `$`: the nested source key path `color / brand / $value` becomes
  `$/color/brand/$value`.
- Objects and arrays are structural nodes. Scalar leaves are nodes with a `$value` prop.
- Because identity follows the key path, edits to different tokens—and even different fields of
  one token—never collide at file-line granularity.

## 3. Semantic diff

`diff(base, target) -> SceneDiff` emits ordered typed changes:

- `NodeAdded` / `NodeRemoved`
- `NodeMoved` (parent changes, with source/target indices)
- `NodeReordered` (same child set, new order)
- `PropChanged` (per key, with optional before/after)
- `AssetChanged`
- `NodeKindChanged` (an extra structural change needed for complete round trips)

The diff walks the union of node IDs in sorted order, so output is deterministic. SVG targets are
first reconciled against the base graph, so an inserted ID-less sibling appears as one
`NodeAdded`, not as a cascade of replacements.

## 4. Three-way semantic merge

`merge(base, ours, theirs) -> Result<MergeResult>` uses stable identity, never text:

1. **Presence.** Each node's existence is merged. A clean one-sided deletion wins. Deleting a
   subtree while the other side changed it creates a deletion/modification `presence` conflict.
2. **Structure.** Parents and child ordering are merged three ways. One-sided moves/reorders
   apply; two different moves or incompatible reorders create `parent` / `children` conflicts.
   Disjoint insertions under the same parent are combined. If two individually valid moves
   combine into a cycle, one edge is broken deterministically toward the base/root, every node
   is retained, and the forced choice is surfaced as a `parent` conflict.
3. **Fields.** For nodes present on both sides, each property key merges independently:
   - only one side changed it → take that change;
   - both made the same change → take it;
   - both changed it differently → keep **ours** in the graph and record a conflict.
   Assets and node kind use the same three-way rule.

Inputs are first reconciled by structural fingerprint for ID-less SVG nodes, then merged. A
fingerprint group is matched only when it is unambiguous: unique candidates, or equal-sized groups
with unique neighbor-context scores. Ambiguous cardinality changes and context ties are left
unmatched so they become additions/removals rather than silently swapping identity. The returned
graph is always validated and valid. It never contains conflict markers. Every conflict is a
serializable record:

```rust
pub struct Conflict {
    pub node_id: NodeId,
    pub field: String,                 // "prop:fill", "presence", "parent", ...
    pub base: Option<PropValue>,
    pub ours: Option<PropValue>,
    pub theirs: Option<PropValue>,
}
```

`MergeResult::resolve_conflict(index, ResolutionChoice::Ours | Theirs | Value(...))` applies a
choice, revalidates the graph, and removes the resolved record. This is the Jujutsu-style
non-blocking model: the working result exists and can be inspected, rendered, committed, or
handed to an agent before every conflict is settled.

## 5. Content-addressed store and operation log

`Store` is rooted at a repository directory:

```text
.vgit/
  blobs/<b3-hex>       BLAKE3-addressed bytes
  refs/heads/<name>    branch tip commit hash
  oplog.jsonl          one JSON record per reversible ref operation
  lock                 advisory repository mutation lock
  txn.json             write-ahead transaction journal (present only mid-transaction)
  switch-txn.json      recoverable working-tree switch journal (present only mid-switch)
  redo.json            persistent undo/redo stack
```

- `put_blob` hash-deduplicates arbitrary bytes; reads verify the digest.
- Snapshots wrap a `SceneGraph`; identical graphs produce one blob.
- Multi-file commits reference a tree manifest:
  `Manifest { files: BTreeMap<PathBuf, SnapshotHash> }`. The legacy `Commit::snapshot` field remains
  populated with the first manifest snapshot, and commits without a tree are still readable as
  single-file repositories.
- Commits also carry zero or more parent commits, an `Author { kind: Human|Agent, name }`, a Unix
  timestamp, and a message.
- Branch refs are atomically replaced files. Nested names such as `feature/colors` are supported;
  names are validated against traversal and control characters.
- The oplog records `commit`, `branch_create`, `branch_delete`, and `merge` operations with the
  affected branch, its before/after commit, and a timestamp.

### Concurrency, transactions, and durability

- `Store::lock()` opens `.vgit/lock` and holds an OS advisory exclusive lock. In-process
  acquisitions are serialized and re-entrant per thread, so a CLI/MCP operation can hold the
  repository lock while nested store calls run.
- Every branch advancement uses expected-head compare-and-swap. If the ref changed unexpectedly,
  the operation fails with `ConcurrentModification` instead of silently losing an update.
- Ref/oplog/config/merge-state/redo mutations are write-ahead journaled. `execute_transaction`
  atomically writes `.vgit/txn.json` (temp file + fsync + rename), applies the ref change, oplog
  append/removal, and control-file writes, then removes the journal.
- `Store::open()` and every outer lock acquisition recover an unfinished journal. Recovery is
  idempotent: refs accept either the before or after value; oplog appends are matched by transaction
  ID; oplog truncation is a no-op when already applied; file writes/removals are replay-safe.
  Partial trailing oplog lines are repaired.
- Config and merge-state writes go through `Store::write_control_file`, so a crash before/after
  either file is recovered. On open, tracked-file config is also self-healed from the current HEAD
  manifest, covering a crash between a store transaction and a subsequent config write.
- Refs, config, merge state, and working files are written via unique temp file + atomic rename.
  Oplog appends happen only while holding the repository lock and are synced before release.
- Parent-directory fsync failures are propagated as durability errors. Known benign platform
  limitations (`InvalidInput`, `Unsupported`, and Windows directory-handle/access errors) are
  treated as success explicitly rather than silently ignoring every error.
- `undo_last()` restores the affected branch, truncates the oplog entry, and persists the entry to
  `redo.json` in one transaction. `redo_last()` reverses that transaction. Both survive process
  restarts; a new mutation clears the redo stack in its journal.
- Crash-simulation tests exercise commit at after-journal / after-ref / after-oplog phases, merge
  before and after ref updates, undo before and after ref updates, and file-only control writes.
- A multi-threaded test and a simultaneous CLI-process test verify concurrent checkpoints do not
  lose branch history or tracked-file config.

## 6. HTML renderer (`vgit-html`)

`vgit_html::render(base, target, &SceneDiff, &[Conflict])` returns one complete HTML document with
inline CSS and JavaScript. The renderer performs format detection itself: if both source documents
parse as SVG, it shows the visual comparison; otherwise it renders a structured key-path table that
works for JSON and W3C Design Tokens.

- Three CSS-grid modes share one base/target pair: side-by-side, swipe (clip-path reveal driven by
  a draggable divider and range control), and onion skin (adjustable target opacity).
- Change items carry node IDs and categories; client-side filtering searches category, node ID,
  field, and rendered values.
- Clicking a change locates elements by explicit SVG `id`, transforms their bounding boxes into SVG
  user coordinates, and appends focus rectangles to both previews. Generated structural IDs that do
  not exist as SVG attributes simply produce a no-addressable-id notice.
- Color values are rendered as inline swatch chips. The value is constrained to a safe CSS color
  grammar before it is placed in a style attribute.
- Before embedding, SVG is parsed through `SvgAdapter`, active nodes (`script`, `foreignObject`,
  iframes/objects/embeds/media) are removed, event-handler properties are stripped, and external or
  relative URL references are removed. The output therefore has no CDN, font, script, image, or
  stylesheet dependency.

## 7. CLI and repository state (`vgit-cli`)

The binary composes the core, adapters, and renderer without moving semantics into the CLI. The
repository/config/merge-state layer lives in `vgit_mcp::repo` and is shared by the CLI and MCP
server, so both always read and write the same state.

The CLI keeps multi-file state alongside the core store:

```text
.vgit/config.json        current branch + tracked_files: BTreeMap<PathBuf, Format>
.vgit/merge-state.json   merge inputs, path-keyed unresolved conflicts, resolution history
.vgit/lock               advisory mutation lock
```

`Config` retains legacy `tracked_file`/`tracked_format` fields and derives `tracked_files` from
them on open. Legacy commits without a manifest are read as a one-file manifest at the configured
legacy path; the next checkpoint writes a true manifest tree.

Commands map directly onto core operations:

- `checkpoint <file...>` parses selected files, updates their snapshots in the prior manifest, and
  commits the manifest. `--all` discovers supported SVG and token files. Other manifest entries are
  preserved. Modifying or adding a file is a checkpoint.
- `rm <file...>` commits manifest deletion and removes the working files; it refuses uncheckpointed
  modifications unless `--force`. `untrack <file...>` commits the same manifest deletion but leaves
  files on disk. `mv <from> <to>` moves a working file and its manifest entry without changing the
  snapshot.
- `switch` uses the shared repo switch implementation: it guards modified/missing tracked files and
  untracked target collisions, writes the target manifest, removes tracked files absent from the
  target (pruning empty directories), and updates the tracked-file map. `--force` bypasses the
  guard. Empty target manifests are supported.
- Before touching working-tree files, `switch` writes `.vgit/switch-txn.json` recording the target
  branch/commit, target path to snapshot mappings, and files to delete. It then applies writes,
  deletions, and config updates, removes the journal only after success. `Repo::open_at` acquires
  the repository lock and deterministically completes any leftover switch journal, so interrupting
  a switch at the journal, file-write, or config phase recovers on the next command.
- `merge` finds a common commit ancestor, loads all three manifests, and merges the union of file
  paths. Present/present files use semantic node merge; add/add and modify/delete cases become
  path-keyed file conflicts. A clean result creates a manifest merge commit; otherwise it writes
  valid provisional files, persists merge state, and exits 1.
- `resolve` replays prior choices onto a fresh deterministic merge of the immutable input commits,
  applies the new `ours`/`theirs` choice for a node or file conflict, rewrites all resulting files,
  and commits automatically when the last conflict is settled.
- `undo` delegates to the core oplog and restores all working files from the restored manifest.
  `redo` re-applies the most recently undone operation after reopen/restart.
- File-vs-file `diff` retains its direct `SceneDiff` output; directory diffs match relative paths
  and emit per-file JSON plus an HTML index and reports.
- `mcp` launches the stdio MCP server with `--repo` selecting the sandbox root.

The CLI validates that branch tips have not moved while a conflict resolution is pending before it
creates the final merge commit. A pending merge blocks checkpoint, switch, merge, and undo. All
mutating commands acquire `.vgit/lock` for the full read-merge-write sequence.

## 8. Git bridge

Git integration deliberately uses Git plumbing subprocesses instead of reimplementing object
storage:

- `git-diff <rev_a> <rev_b> <path>` resolves cwd-relative paths into repository-relative paths and
  reads each blob with `git cat-file blob <rev>:<path>`. The bytes then follow the same adapter,
  diff, JSON, and HTML pipeline as standalone diffs.
- `git-merge-driver` receives Git's `%O %A %B` files, detects the format from the `ours` path/content,
  performs the semantic merge, writes the merged document back to `%A`, and reports conflict exit
  status 1 after writing a valid provisional result. On conflicts it records the original
  base/ours/theirs documents and resolution list in `.git/vgit/merge-state.json`, keyed by the
  work-tree-relative file path. Clean runs remove any stale entry for that path.
- `vgit status` detects that path-keyed Git state before requiring `.vgit`, and `vgit resolve`
  replays resolutions, rewrites the working file, and removes the state file when all recorded
  conflicts are resolved. Drivers update this state under a `.git/vgit/lock` advisory lock and use
  atomic rename writes.
- `install-git-driver` sets `merge.vgit.name`, `merge.vgit.driver`, and appends `.gitattributes`
  rules for `*.svg` and `*.tokens.json`.
- `clone` delegates transport to `git clone`, then installs the same local driver configuration in
  the new work tree.

## 9. MCP server (`vgit-mcp`)

`vgit mcp --repo <path>` runs a Model Context Protocol server over newline-delimited JSON-RPC on
stdio. stdout is reserved for protocol responses; diagnostics go to stderr. The server implements
`initialize`, `tools/list`, `tools/call`, ping/shutdown, notifications, and JSON-RPC errors.

Ten tools expose the semantic workspace to agents:

```text
vgit_status  vgit_log  vgit_branch  vgit_switch  vgit_checkpoint
vgit_diff    vgit_merge  vgit_cherry_pick_node  vgit_resolve_conflict  vgit_undo
```

Each tool has an object JSON Schema with `additionalProperties: false`. Tool results include both
machine-readable `structuredContent` and a JSON text content block; operational failures set
`isError: true` instead of leaking logs onto stdout. Mutating checkpoints and merge commits use an
Agent author. Tool inputs and outputs are manifest-aware: status lists tracked files, checkpoint
can target one file or all tracked files, diff accepts an optional file path and emits per-file
results, merge/resolve use path-keyed conflicts, and cherry-pick accepts a file path when several
are tracked.

### Path sandbox

The server canonicalizes `--repo` once and treats it as an immutable root. Every tool-supplied file
path (checkpoint input and HTML output) is:

- rejected if any component is `..`;
- normalized and required to start with the canonical root;
- canonicalized through the nearest existing ancestor, then rechecked so a symlink cannot escape;
- required to be a regular file when reading;
- parent-created only after the containing directory resolves inside the root.

The config's tracked file is passed through the same resolver before any MCP read or write. Branch
names and node IDs never become filesystem paths.

### Agent operations

- `vgit_diff` resolves branches, `HEAD`, full commit IDs, and unambiguous short hashes. It compares
  every manifest path or one requested path, returns per-file `SceneDiff` data, and writes either a
  single report or an indexed report directory for multi-file diffs.
- `vgit_switch` uses the shared switch semantics, including file-set cleanup and an optional
  `force` flag for unsaved changes.
- `vgit_merge` uses the same manifest merge base and replayable merge-state format as the CLI. A
  clean result creates a merge commit; conflicts leave valid provisional files and path-keyed
  indexed conflict records.
- `vgit_cherry_pick_node` reconciles the selected source file against the active graph, transplants
  one source subtree, preserves the active parent/position, validates the resulting tree, and
  commits only that file change. With `include_subtree: false`, only the node's own
  kind/properties/assets are copied. A `path` selects the file when multiple are tracked.
- `vgit_resolve_conflict` replays prior choices onto a fresh deterministic multi-file merge, applies
  ours/theirs/custom JSON for node conflicts or ours/theirs for file conflicts, rewrites all files,
  and commits when the last conflict is cleared.
- `vgit_undo` delegates to the core oplog and restores all working files when the current branch
  moves.

All MCP mutations acquire the same `.vgit/lock` as the CLI. The config's tracked files and every
manifest path are passed through the sandbox resolver before reads or writes.

## 10. Boundaries

Milestone 5.1 is the v1.0 reliability gate. vgit has no network listener and no UI. `vgit-html` is
a pure renderer, the CLI owns Git process and conflict-state interactions, and the MCP server owns
JSON-RPC and its filesystem sandbox. Semantic rules, manifests, transactions, locking, undo/redo,
and reconciliation remain in `vgit-core`; format identity and mixed-content preservation remain in
`vgit-adapters`.

Release testing uses a `test-failpoints` feature. It compiles to an empty inline no-op in normal
builds; when enabled, `VGIT_FAILPOINT` aborts a real CLI subprocess at named checkpoint, switch, or
merge phases. Integration tests then reopen the repository in a fresh process and verify refs,
oplog, manifests, redo state, and working-tree files. GitHub Actions runs the workspace suite plus
the failpoint suite on Ubuntu and macOS.
