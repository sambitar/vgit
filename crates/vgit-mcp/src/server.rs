use std::io::{BufRead, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::tools::Service;

/// Runs the vgit MCP server over stdin/stdout, scoped to `repo_root`.
///
/// stdout is reserved exclusively for newline-delimited JSON-RPC responses.
pub fn serve_stdio(repo_root: impl AsRef<Path>) -> Result<()> {
    let service = Service::open(repo_root)?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let reader = stdin.lock();
    let writer = stdout.lock();
    run(service, reader, writer)
}

fn run<R: BufRead, W: Write>(service: Service, mut reader: R, mut writer: W) -> Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .context("could not read MCP input")?;
        if read == 0 {
            break;
        }
        let payload = line.trim();
        if payload.is_empty() {
            continue;
        }
        if let Some(response) = handle_payload(&service, payload) {
            serde_json::to_writer(&mut writer, &response)
                .context("could not serialize MCP response")?;
            writer
                .write_all(b"\n")
                .context("could not write MCP response")?;
            writer.flush().context("could not flush MCP output")?;
        }
    }
    Ok(())
}

fn handle_payload(service: &Service, payload: &str) -> Option<Value> {
    let value: Value = match serde_json::from_str(payload) {
        Ok(value) => value,
        Err(error) => {
            return Some(rpc_error(
                Value::Null,
                -32700,
                format!("Parse error: {error}"),
            ));
        }
    };

    match value {
        Value::Array(messages) => {
            let responses: Vec<Value> = messages
                .into_iter()
                .filter_map(|message| handle_message(service, message))
                .collect();
            if responses.is_empty() {
                None
            } else {
                Some(Value::Array(responses))
            }
        }
        other => handle_message(service, other),
    }
}

fn handle_message(service: &Service, message: Value) -> Option<Value> {
    // Notifications (no id) never receive responses.
    let id = message.get("id").cloned()?;
    let method = message.get("method").and_then(Value::as_str);
    let Some(method) = method else {
        return Some(rpc_error(id, -32600, "Invalid Request: missing method"));
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);

    let result = match method {
        "initialize" => Ok(initialize_result(&params)),
        "ping" => Ok(json!({})),
        "shutdown" => Ok(json!({})),
        "tools/list" => Ok(tools_list()),
        "tools/call" => call_tool(service, &params),
        other => Err(RpcFailure::new(
            -32601,
            format!("Method not found: {other}"),
        )),
    };

    Some(match result {
        Ok(result) => rpc_success(id, result),
        Err(failure) => rpc_error(id, failure.code, failure.message),
    })
}

fn initialize_result(params: &Value) -> Value {
    let protocol_version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("2024-11-05");
    json!({
        "protocolVersion": protocol_version,
        "capabilities": {
            "tools": {"listChanged": false}
        },
        "serverInfo": {
            "name": "vgit",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": "vgit exposes semantic version control for SVG scenes and W3C design tokens. Paths are sandboxed to the configured repository root. Check vgit_status, create or switch to an ai/* branch, checkpoint Agent-authored snapshots, inspect semantic diffs, merge, resolve conflicts, cherry-pick individual nodes, and undo operations."
    })
}

fn call_tool(service: &Service, params: &Value) -> std::result::Result<Value, RpcFailure> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcFailure::new(-32602, "Invalid params: missing tool name"))?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match service.call(name, arguments) {
        Ok(value) => Ok(tool_success(value)),
        Err(error) => Ok(tool_error(format!("{error:#}"))),
    }
}

fn tool_success(value: Value) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{\"ok\":true}".to_owned());
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": value,
        "isError": false
    })
}

fn tool_error(message: String) -> Value {
    json!({
        "content": [{"type": "text", "text": format!("vgit: {message}")}],
        "isError": true
    })
}

fn rpc_success(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()}
    })
}

struct RpcFailure {
    code: i64,
    message: String,
}

impl RpcFailure {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "vgit_status",
                "description": "Show the active branch, HEAD commit, tracked files, and any unresolved per-file merge conflicts.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "required": [],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_log",
                "description": "List recent checkpoints on the active branch, including Human/Agent author, message, timestamp, and parent commit IDs.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 20}
                    },
                    "required": [],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_branch",
                "description": "List branches, or create a branch (for example ai/hero-v2) at HEAD or another revision.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "Branch to create. Omit to list branches."},
                        "from": {"type": "string", "description": "Optional branch or commit to branch from; defaults to HEAD."}
                    },
                    "required": [],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_switch",
                "description": "Switch branches and restore the tracked visual file from the target branch snapshot.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "branch": {"type": "string", "description": "Branch to switch to."},
                        "force": {"type": "boolean", "default": false, "description": "Discard unsaved tracked-file changes and overwrite untracked collisions."}
                    },
                    "required": ["branch"],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_checkpoint",
                "description": "Commit semantic snapshots for a tracked multi-file manifest. With file, updates that file; without file, checkpoints all currently tracked files. Automatically tagged as an Agent author.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "message": {"type": "string", "description": "Checkpoint message."},
                        "file": {"type": "string", "description": "Repository-contained file to snapshot. Defaults to the tracked file."}
                    },
                    "required": ["message"],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_diff",
                "description": "Return structured semantic SceneDiff data between two branches or commits, optionally restricted to one tracked file. Optionally write a self-contained vgit-html report (or a report directory for multi-file diffs).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "from": {"type": "string", "description": "Base branch, commit hash, short hash, or HEAD."},
                        "to": {"type": "string", "description": "Target branch, commit hash, short hash, or HEAD."},
                        "path": {"type": "string", "description": "Optional tracked file path. Omit to diff every manifest file."},
                        "html_out": {"type": "string", "description": "Optional report path for one file, or output directory for a multi-file diff."}
                    },
                    "required": ["from", "to"],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_merge",
                "description": "Three-way semantic merge of all files in a branch manifest into the active branch. Returns either a clean merge commit or path-keyed non-blocking conflicts.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "branch": {"type": "string", "description": "Branch to merge into the active branch."},
                        "message": {"type": "string", "description": "Optional merge commit message."}
                    },
                    "required": ["branch"],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_cherry_pick_node",
                "description": "Copy one NodeId, and optionally its subtree, from a file in another branch onto the active branch and commit it. Useful for accepting just one redesigned section such as a Header.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "branch": {"type": "string", "description": "Source branch."},
                        "path": {"type": "string", "description": "Optional tracked file path; required when multiple files are tracked."},
                        "node_id": {"type": "string", "description": "Stable NodeId to copy."},
                        "include_subtree": {"type": "boolean", "default": true, "description": "Copy descendants as well as the node itself."},
                        "message": {"type": "string", "description": "Optional checkpoint message."}
                    },
                    "required": ["branch", "node_id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_resolve_conflict",
                "description": "Resolve the active path-keyed merge conflict at an index using ours, theirs, or a custom JSON property value.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "index": {"type": "integer", "minimum": 0, "description": "Conflict index from vgit_merge or vgit_status."},
                        "resolution": {"type": "string", "enum": ["ours", "theirs", "custom"]},
                        "value": {"description": "Custom value when resolution is custom. Hex strings for color properties, arbitrary JSON for strings/lists/maps, or tagged PropValue objects."}
                    },
                    "required": ["index", "resolution"],
                    "allOf": [
                        {
                            "if": {"properties": {"resolution": {"const": "custom"}}, "required": ["resolution"]},
                            "then": {"required": ["value"]}
                        }
                    ],
                    "additionalProperties": false
                }
            },
            {
                "name": "vgit_undo",
                "description": "Roll back the latest vgit commit, branch, or merge operation through the operation log.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "required": [],
                    "additionalProperties": false
                }
            }
        ]
    })
}
