# vgit architecture (Milestone 3)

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

The diff walks the union of node IDs in sorted order, so output is deterministic.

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

The returned graph is always validated and valid. It never contains conflict markers. Every
conflict is a serializable record:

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
```

- `put_blob` hash-deduplicates arbitrary bytes; reads verify the digest.
- Snapshots wrap a `SceneGraph`; identical graphs produce one blob.
- Commits reference a snapshot hash, zero or more parent commits, an `Author { kind: Human|Agent,
  name }`, a Unix timestamp, and a message.
- Branch refs are atomically replaced files. Nested names such as `feature/colors` are supported;
  names are validated against traversal and control characters.
- The oplog records `commit`, `branch_create`, `branch_delete`, and `merge` operations with the
  affected branch, its before/after commit, and a timestamp.

`undo_last()` restores the affected branch to its prior ref (or deletes it if it did not exist),
then removes the oplog entry. Immutable blobs and commits remain, so undo is safe and repeatable
for successive operations. This directly covers one-step undo of commits, branch creation or
deletion, and merge commits.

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

vgit currently manages one tracked working file per repository. In addition to the core store, the
CLI keeps:

```text
.vgit/config.json        current branch + tracked file + format
.vgit/merge-state.json   merge inputs, unresolved workflow, resolution history
```

Commands map directly onto core operations:

- `checkpoint` parses the file with the appropriate adapter and commits its semantic snapshot.
- `switch` loads the branch snapshot and serializes it back to the tracked file.
- `merge` finds a common commit ancestor, loads all three snapshots, runs the semantic merge, and
  writes a valid provisional merge. A clean result creates a merge commit; otherwise it persists
  the merge state and exits 1.
- `resolve` replays prior choices onto a fresh merge of the immutable input commits, applies the
  new `ours`/`theirs` choice, rewrites the working file, and commits automatically when the last
  conflict is settled.
- `undo` delegates to the core oplog and restores the working file when the current branch moved.
- `diff` and `git-diff` emit human-readable summaries, JSON `SceneDiff` payloads, and/or
  self-contained HTML.
- `mcp` launches the stdio MCP server with `--repo` selecting the sandbox root.

The CLI validates that branch tips have not moved while a conflict resolution is pending before it
creates the final merge commit. A pending merge blocks checkpoint, switch, merge, and undo.

## 8. Git bridge

Git integration deliberately uses Git plumbing subprocesses instead of reimplementing object
storage:

- `git-diff <rev_a> <rev_b> <path>` resolves cwd-relative paths into repository-relative paths and
  reads each blob with `git cat-file blob <rev>:<path>`. The bytes then follow the same adapter,
  diff, JSON, and HTML pipeline as standalone diffs.
- `git-merge-driver` receives Git's `%O %A %B` files, detects the format from the `ours` path/content,
  performs the semantic merge, writes the merged document back to `%A`, and reports conflict exit
  status 1 after writing a valid provisional result.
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
Agent author.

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

- `vgit_diff` resolves branches, `HEAD`, full commit IDs, and unambiguous short hashes. It returns
  the `SceneDiff` object and can serialize the two snapshots through the tracked adapter to write a
  self-contained vgit-html report.
- `vgit_merge` uses the same merge base and replayable merge-state format as the CLI. A clean result
  creates a merge commit; conflicts leave a valid provisional document and indexed conflict records.
- `vgit_cherry_pick_node` transplants one source subtree into the active graph, preserving the
  active parent/position, validating the resulting tree, and committing only that change. With
  `include_subtree: false`, only the node's own kind/properties/assets are copied.
- `vgit_resolve_conflict` replays prior choices onto a fresh deterministic merge, applies
  ours/theirs/custom JSON, rewrites the tracked file, and commits when the last conflict is cleared.
- `vgit_undo` delegates to the core oplog and restores the tracked file when the current branch
  moves.

## 10. Boundaries

Milestone 3 has no network listener and no UI. `vgit-html` is a pure renderer, the CLI owns Git
process interactions, and the MCP server owns JSON-RPC and its filesystem sandbox. Semantic rules
remain in `vgit-core`; format identity remains in `vgit-adapters`.
