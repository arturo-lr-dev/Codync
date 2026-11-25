use super::*;

fn want() -> Want {
    Want { exe: "/opt/codync/codync-host".into(), port: None }
}

#[test]
fn only_this_hosts_network_server_counts_as_ours() {
    let w = want();
    let server = |command: &str, args: &[&str]| json!({"command": command, "args": args});
    assert_eq!(entry(None, &w), Entry::Absent);
    assert_eq!(entry(Some(&server("/opt/codync/codync-host", &["mcp", "network"])), &w), Entry::Current);
    assert_eq!(entry(Some(&server("/old/codync-host", &["mcp", "network"])), &w), Entry::Stale);
    assert_eq!(entry(Some(&server("/opt/codync/codync-host", &["mcp", "network", "--name", "x"])), &w), Entry::Stale);
    assert_eq!(entry(Some(&json!({"type": "http", "url": "https://mcp.codync.dev"})), &w), Entry::Foreign);
    assert_eq!(entry(Some(&server("npx", &["codync"])), &w), Entry::Foreign);
}

#[test]
fn codex_hooks_go_last_once_and_come_out_leaving_the_users_own() {
    let theirs = json!({"hooks": {"PostToolUse": [{"hooks": [{"type": "command", "command": "lint"}]}]}});
    let cmd = want().hook_command("codex");
    let once = with_hooks(Hooks::Shared, theirs.clone(), &cmd);
    assert_eq!(once["hooks"]["PostToolUse"][0], theirs["hooks"]["PostToolUse"][0], "the user's hook keeps its place");
    assert_eq!(once["hooks"]["PostToolUse"][1]["hooks"][0]["command"], cmd);
    assert_eq!(once["hooks"]["Stop"].as_array().map(Vec::len), Some(1));
    assert_eq!(with_hooks(Hooks::Shared, once.clone(), &cmd), once, "a second run changes nothing");
    let moved = with_hooks(Hooks::Shared, once.clone(), "/new/codync-host network hook codex");
    assert_eq!(
        moved["hooks"]["PostToolUse"].as_array().map(Vec::len),
        Some(2),
        "an older one of ours is replaced in place"
    );
    let back = without_hooks(once);
    assert_eq!(back["hooks"]["PostToolUse"], theirs["hooks"]["PostToolUse"]);
    assert_eq!(back["hooks"]["Stop"], json!([]));
}

#[test]
fn files_of_our_own_hold_both_events_in_each_agents_shape() {
    let copilot = own_hooks(Hooks::Copilot, "h");
    assert_eq!(copilot["version"], 1);
    assert_eq!(copilot["hooks"]["Stop"][0]["bash"], "h");
    assert_eq!(own_hooks(Hooks::Own, "h")["hooks"]["PostToolUse"][0]["hooks"][0]["command"], "h");
}

#[test]
fn a_file_that_doesnt_parse_is_left_alone() {
    let dir = std::env::temp_dir().join(format!("codync-setup-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hooks.json");
    std::fs::write(&file, "{ not json").unwrap();
    assert!(add_hooks(&file, Hooks::Shared, "h").is_err());
    assert!(read_server(&file).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not json");
    let cursor = dir.join("mcp.json");
    std::fs::write(&cursor, r#"{"mcpServers": {"other": {"command": "x"}}}"#).unwrap();
    set_key(&cursor, "mcpServers", Some(json!({"command": "c"}))).unwrap();
    assert_eq!(json_file(&cursor).unwrap()["mcpServers"]["other"]["command"], "x");
    set_key(&cursor, "mcpServers", None).unwrap();
    assert_eq!(json_file(&cursor).unwrap(), json!({"mcpServers": {"other": {"command": "x"}}}));
    let toml = dir.join("config.toml");
    std::fs::write(
        &toml,
        "[mcp_servers.codync]\ncommand = \"/opt/codync/codync-host\"\nargs = [\"mcp\", \"network\"]\n",
    )
    .unwrap();
    assert_eq!(entry(read_server(&toml).unwrap().as_ref(), &want()), Entry::Current);
    let opencode = dir.join("opencode.json");
    std::fs::write(
        &opencode,
        r#"{"mcp": {"codync": {"type": "local", "command": ["/opt/codync/codync-host", "mcp", "network"]}}}"#,
    )
    .unwrap();
    assert_eq!(entry(read_server(&opencode).unwrap().as_ref(), &want()), Entry::Current);
    std::fs::remove_dir_all(dir).unwrap();
}
