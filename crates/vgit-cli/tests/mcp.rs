use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};

use serde_json::{Value, json};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_vgit")
}

fn run_cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .current_dir(dir)
        .args(args)
        .env("VGIT_AUTHOR_NAME", "Tester")
        .output()
        .expect("failed to run vgit")
}

fn success(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed: status={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write_token(path: &Path, value: &str) {
    fs::write(
        path,
        format!(r##"{{"color":{{"brand":{{"$value":"{value}"}}}}}}"##),
    )
    .unwrap();
}

fn write_scene(path: &Path, header: &str, footer: &str, content: &str) {
    fs::write(
        path,
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" id="canvas"><g id="header"><rect id="logo" fill="{header}"/></g><g id="footer"><rect id="footer-box" fill="{footer}"/></g><rect id="content" fill="{content}"/></svg>"##
        ),
    )
    .unwrap();
}

struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn start(repo: &Path) -> Self {
        let mut child = Command::new(binary())
            .args(["mcp", "--repo", repo.to_str().unwrap()])
            .current_dir(repo.parent().unwrap_or_else(|| Path::new(".")))
            .env("VGIT_AUTHOR_NAME", "Tester")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("could not spawn vgit mcp");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().expect("missing stdout"));
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let initialized = client.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "vgit-tests", "version": "1.0"}
            }),
        );
        assert_eq!(initialized["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(
            initialized["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        client.notify("notifications/initialized", json!({}));
        client
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin closed");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn receive(&mut self) -> Value {
        let mut line = String::new();
        let count = self.stdout.read_line(&mut line).unwrap();
        assert!(count > 0, "MCP server closed stdout unexpectedly");
        serde_json::from_str(line.trim()).unwrap_or_else(|error| {
            panic!("invalid JSON-RPC response {line:?}: {error}");
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        let response = self.receive();
        assert_eq!(response["id"], id);
        assert_eq!(response["jsonrpc"], "2.0");
        response
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("tool response had no result: {response}"));
        assert_eq!(result["isError"], false, "tool {name} failed: {result}");
        result["structuredContent"].clone()
    }

    fn tool_error(&mut self, name: &str, arguments: Value) -> String {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        let result = &response["result"];
        assert_eq!(result["isError"], true, "expected {name} to fail: {result}");
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

fn initialized_repo() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let scene = directory.path().join("scene.svg");
    write_scene(&scene, "#000000", "#ffffff", "#888888");
    success(&run_cli(directory.path(), &["init"]));
    (directory, scene)
}

#[test]
fn initialize_tools_list_and_schemas() {
    let (directory, _scene) = initialized_repo();
    let mut client = McpClient::start(directory.path());

    let response = client.request("tools/list", json!({}));
    let tools = response["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 10);
    let mut names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "vgit_branch",
            "vgit_checkpoint",
            "vgit_cherry_pick_node",
            "vgit_diff",
            "vgit_log",
            "vgit_merge",
            "vgit_resolve_conflict",
            "vgit_status",
            "vgit_switch",
            "vgit_undo",
        ]
    );
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert!(tool["inputSchema"]["properties"].is_object());
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert!(!tool["description"].as_str().unwrap().is_empty());
    }
    assert!(
        tools
            .iter()
            .find(|tool| tool["name"] == "vgit_diff")
            .unwrap()["inputSchema"]["properties"]["path"]
            .is_object()
    );
    assert!(
        tools
            .iter()
            .find(|tool| tool["name"] == "vgit_cherry_pick_node")
            .unwrap()["inputSchema"]["properties"]["path"]
            .is_object()
    );

    let status = client.tool("vgit_status", json!({}));
    assert_eq!(status["branch"], "main");
    assert_eq!(status["head_commit"], Value::Null);
    assert_eq!(status["conflicts"].as_array().unwrap().len(), 0);
}

#[test]
fn full_agent_workflow_through_stdio_json_rpc() {
    let (directory, scene) = initialized_repo();
    let root = directory.path();
    let mut client = McpClient::start(root);

    let checkpoint = client.tool(
        "vgit_checkpoint",
        json!({"message": "initial", "file": "scene.svg"}),
    );
    assert_eq!(checkpoint["author"]["kind"], "agent");
    assert_eq!(checkpoint["tracked_file"], "scene.svg");
    let initial_commit = checkpoint["commit"].as_str().unwrap().to_owned();

    let branch = client.tool("vgit_branch", json!({"name": "ai/hero-v2"}));
    assert_eq!(branch["head_commit"], initial_commit.as_str());
    let branches = client.tool("vgit_branch", json!({}));
    assert!(
        branches["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "ai/hero-v2")
    );
    client.tool("vgit_switch", json!({"branch": "ai/hero-v2"}));

    write_scene(&scene, "#ff0000", "#0000ff", "#888888");
    let source_checkpoint = client.tool(
        "vgit_checkpoint",
        json!({"message": "redesign header and footer"}),
    );
    assert_eq!(source_checkpoint["change_count"], 2);
    client.tool("vgit_switch", json!({"branch": "main"}));

    let diff = client.tool(
        "vgit_diff",
        json!({
            "from": "main",
            "to": "ai/hero-v2",
            "html_out": "reports/hero-diff.html"
        }),
    );
    assert_eq!(diff["change_count"], 2);
    assert_eq!(diff["html_out"], "reports/hero-diff.html");
    assert!(root.join("reports/hero-diff.html").is_file());
    let html = fs::read_to_string(root.join("reports/hero-diff.html")).unwrap();
    assert!(html.contains("Side by side"));
    assert!(html.contains("#ff0000"));

    let cherry = client.tool(
        "vgit_cherry_pick_node",
        json!({
            "branch": "ai/hero-v2",
            "node_id": "header",
            "include_subtree": true
        }),
    );
    assert_eq!(cherry["status"], "applied");
    assert_eq!(cherry["action"], "applied");
    assert_eq!(cherry["change_count"], 1);
    let after_cherry = fs::read_to_string(&scene).unwrap();
    assert!(after_cherry.contains("#ff0000"));
    assert!(
        after_cherry.contains("id=\"footer-box\" fill=\"#ffffff\"")
            || after_cherry.contains("fill=\"#ffffff\" id=\"footer-box\""),
        "footer must not be cherry-picked: {after_cherry}"
    );
    assert!(after_cherry.contains("#888888"));

    client.tool("vgit_branch", json!({"name": "ai/conflict"}));
    client.tool("vgit_switch", json!({"branch": "ai/conflict"}));
    write_scene(&scene, "#ff0000", "#ffffff", "#111111");
    client.tool(
        "vgit_checkpoint",
        json!({"message": "conflicting content edit"}),
    );
    client.tool("vgit_switch", json!({"branch": "main"}));
    write_scene(&scene, "#ff0000", "#ffffff", "#222222");
    client.tool("vgit_checkpoint", json!({"message": "main content edit"}));

    let merge = client.tool("vgit_merge", json!({"branch": "ai/conflict"}));
    assert_eq!(merge["status"], "conflict");
    assert_eq!(merge["conflict_count"], 1);
    let conflict = &merge["conflicts"][0];
    assert_eq!(conflict["node_id"], "content");
    assert_eq!(conflict["field"], "prop:fill");
    assert_eq!(conflict["ours"]["color"], "#222222");
    assert_eq!(conflict["theirs"]["color"], "#111111");

    let status = client.tool("vgit_status", json!({}));
    assert_eq!(status["conflict_count"], 1);
    assert_eq!(status["conflicts"][0]["index"], 0);

    let resolved = client.tool(
        "vgit_resolve_conflict",
        json!({"index": 0, "resolution": "custom", "value": "#00aa00"}),
    );
    assert_eq!(resolved["status"], "merged");
    assert_eq!(resolved["conflict_count"], 0);
    let after_resolution = fs::read_to_string(&scene).unwrap();
    assert!(after_resolution.contains("#00aa00"));

    let clean_status = client.tool("vgit_status", json!({}));
    assert_eq!(clean_status["conflict_count"], 0);
    assert_eq!(clean_status["merge"], Value::Null);

    let log = client.tool("vgit_log", json!({"limit": 10}));
    let commits = log["commits"].as_array().unwrap();
    assert!(commits.len() >= 5);
    assert!(
        commits
            .iter()
            .all(|commit| commit["author"]["kind"] == "agent")
    );
    assert!(commits.iter().any(|commit| {
        commit["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Cherry-pick node 'header'")
    }));
    assert!(commits.iter().any(|commit| {
        commit["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Merge branch 'ai/conflict'")
    }));
    assert!(
        commits
            .iter()
            .any(|commit| commit["parents"].as_array().unwrap().len() == 2)
    );

    let head_before_undo = clean_status["head_commit"].clone();
    let undo = client.tool("vgit_undo", json!({}));
    assert_eq!(undo["undone"]["operation"], "merge");
    assert_eq!(undo["working_file_updated"], true);
    assert_ne!(undo["head_commit"], head_before_undo);
    let after_undo = fs::read_to_string(&scene).unwrap();
    assert!(after_undo.contains("#222222"));
    assert!(!after_undo.contains("#00aa00"));
    assert_eq!(client.tool("vgit_status", json!({}))["conflict_count"], 0);
}

#[test]
fn rejects_traversal_absolute_escape_and_symlink_escape() {
    let (directory, scene) = initialized_repo();
    let root = directory.path();
    let mut client = McpClient::start(root);
    client.tool(
        "vgit_checkpoint",
        json!({"message": "initial", "file": "scene.svg"}),
    );

    let traversal = client.tool_error(
        "vgit_checkpoint",
        json!({"message": "bad", "file": "../escape.svg"}),
    );
    assert!(traversal.contains("path traversal rejected"));

    let outside = std::env::temp_dir().join("vgit-mcp-outside.svg");
    let outside_text = outside.to_string_lossy().to_string();
    let absolute = client.tool_error(
        "vgit_checkpoint",
        json!({"message": "bad", "file": outside_text}),
    );
    assert!(absolute.contains("outside the repository sandbox"));

    let html_traversal = client.tool_error(
        "vgit_diff",
        json!({"from": "main", "to": "main", "html_out": "../escape.html"}),
    );
    assert!(html_traversal.contains("path traversal rejected"));
    assert!(!root.parent().unwrap().join("escape.html").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside_dir = tempfile::tempdir().unwrap();
        let outside_file = outside_dir.path().join("secret.svg");
        fs::write(&outside_file, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
        symlink(&outside_file, root.join("linked.svg")).unwrap();
        let symlink_error = client.tool_error(
            "vgit_checkpoint",
            json!({"message": "bad", "file": "linked.svg"}),
        );
        assert!(symlink_error.contains("symbolic link"));
    }

    assert!(scene.is_file());
    let status = client.tool("vgit_status", json!({}));
    assert_eq!(status["conflict_count"], 0);
}

#[test]
fn missing_repository_fails_to_start() {
    let directory = tempfile::tempdir().unwrap();
    let output = run_cli(
        directory.path(),
        &["mcp", "--repo", directory.path().to_str().unwrap()],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not an initialized vgit repository"));
}

#[test]
fn multi_file_mcp_checkpoint_diff_merge_and_resolution() {
    let (directory, scene) = initialized_repo();
    let root = directory.path();
    let tokens = root.join("tokens.tokens.json");
    write_token(&tokens, "#000000");
    let mut client = McpClient::start(root);

    client.tool(
        "vgit_checkpoint",
        json!({"message": "scene base", "file": "scene.svg"}),
    );
    client.tool(
        "vgit_checkpoint",
        json!({"message": "token base", "file": "tokens.tokens.json"}),
    );
    let status = client.tool("vgit_status", json!({}));
    assert_eq!(status["tracked_files"].as_array().unwrap().len(), 2);

    client.tool("vgit_branch", json!({"name": "ai/multi"}));
    client.tool("vgit_switch", json!({"branch": "ai/multi"}));
    write_scene(&scene, "#111111", "#ffffff", "#888888");
    write_token(&tokens, "#111111");
    client.tool("vgit_checkpoint", json!({"message": "feature files"}));

    client.tool("vgit_switch", json!({"branch": "main"}));
    write_scene(&scene, "#222222", "#ffffff", "#888888");
    write_token(&tokens, "#222222");
    client.tool("vgit_checkpoint", json!({"message": "main files"}));

    let diff = client.tool(
        "vgit_diff",
        json!({
            "from": "main",
            "to": "ai/multi",
            "html_out": "reports/multi"
        }),
    );
    assert_eq!(diff["files"].as_array().unwrap().len(), 2);
    assert_eq!(diff["change_count"], 2);
    assert_eq!(diff["html_out"], "reports/multi");
    assert!(root.join("reports/multi/index.html").is_file());

    let cherry_error = client.tool_error(
        "vgit_cherry_pick_node",
        json!({"branch": "ai/multi", "node_id": "header"}),
    );
    assert!(cherry_error.contains("multiple files"));
    let cherry = client.tool(
        "vgit_cherry_pick_node",
        json!({
            "branch": "ai/multi",
            "path": "scene.svg",
            "node_id": "footer",
            "include_subtree": true
        }),
    );
    assert_eq!(cherry["status"], "unchanged");
    assert_eq!(cherry["path"], "scene.svg");

    let merge = client.tool("vgit_merge", json!({"branch": "ai/multi"}));
    assert_eq!(merge["status"], "conflict");
    assert_eq!(merge["conflict_count"], 2);
    let paths: Vec<&str> = merge["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|conflict| conflict["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["scene.svg", "tokens.tokens.json"]);

    let first = client.tool(
        "vgit_resolve_conflict",
        json!({"index": 0, "resolution": "theirs"}),
    );
    assert_eq!(first["status"], "conflicts_remain");
    assert_eq!(first["conflict_count"], 1);
    let second = client.tool(
        "vgit_resolve_conflict",
        json!({"index": 0, "resolution": "theirs"}),
    );
    assert_eq!(second["status"], "merged");
    assert!(fs::read_to_string(&scene).unwrap().contains("#111111"));
    assert!(fs::read_to_string(&tokens).unwrap().contains("#111111"));
    assert_eq!(client.tool("vgit_status", json!({}))["conflict_count"], 0);
}

#[test]
fn mcp_switch_guards_unsaved_changes_and_supports_force() {
    let (directory, scene) = initialized_repo();
    let root = directory.path();
    let tokens = root.join("tokens.tokens.json");
    write_token(&tokens, "#000000");
    let mut client = McpClient::start(root);

    client.tool(
        "vgit_checkpoint",
        json!({"message": "base", "file": "scene.svg"}),
    );
    client.tool(
        "vgit_checkpoint",
        json!({"message": "base tokens", "file": "tokens.tokens.json"}),
    );
    client.tool("vgit_branch", json!({"name": "feature"}));

    write_scene(&scene, "#ff0000", "#ffffff", "#888888");
    let error = client.tool_error("vgit_switch", json!({"branch": "feature"}));
    assert!(error.contains("unsaved working changes"));
    assert!(fs::read_to_string(&scene).unwrap().contains("#ff0000"));

    client.tool("vgit_switch", json!({"branch": "feature", "force": true}));
    assert!(fs::read_to_string(&scene).unwrap().contains("#000000"));
    assert_eq!(client.tool("vgit_status", json!({}))["conflict_count"], 0);
}
