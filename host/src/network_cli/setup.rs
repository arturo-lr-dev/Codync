//! `codync-host network setup`: puts this host's `codync` MCP server, and the hooks that tell a
//! session of new letters, into the coding agents installed here. The server goes in through each
//! agent's own `mcp add` where it has one; hooks go in a file of our own, or are appended to Codex's
//! shared `hooks.json` (never reordered: Codex trusts each hook by its place). A `codync` entry that
//! isn't this host's is left alone, and `--remove` takes out only ours.

use crate::analytics::reported::{App, Reported, SetupOutcome, Track};
use anyhow::{Context as _, Result, bail};
use codync_agent::shell;
use codync_network::AgentKind;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The name each agent knows our server by.
const NAME: &str = "codync";
/// The hook events every hooked agent runs us on.
const EVENTS: [&str; 2] = ["PostToolUse", "Stop"];

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum SetupAgent {
    Claude,
    Codex,
    Copilot,
    Grok,
    Pi,
    Antigravity,
    Cursor,
    Opencode,
}

impl SetupAgent {
    fn kind(self) -> AgentKind {
        match self {
            Self::Claude => AgentKind::ClaudeCode,
            Self::Codex => AgentKind::Codex,
            Self::Copilot => AgentKind::Copilot,
            Self::Grok => AgentKind::Grok,
            Self::Pi => AgentKind::Pi,
            Self::Antigravity => AgentKind::Antigravity,
            Self::Cursor => AgentKind::Cursor,
            Self::Opencode => AgentKind::Opencode,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Copilot => "Copilot CLI",
            Self::Grok => "Grok",
            Self::Pi => "pi",
            Self::Antigravity => "Antigravity",
            Self::Cursor => "Cursor",
            Self::Opencode => "opencode",
        }
    }

    /// Its CLI, which adds and removes MCP servers (Cursor's has no `add`; opencode's asks).
    fn cli(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Copilot => "copilot",
            Self::Grok => "grok",
            Self::Pi => "pi",
            Self::Antigravity => "agy",
            Self::Cursor => "cursor-agent",
            Self::Opencode => "opencode",
        }
    }

    /// `mcp add`/`mcp remove`'s scope flags: the user's config, for every project.
    fn scope(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::Grok => &["-s", "user"],
            _ => &[],
        }
    }

    /// The file its user-wide MCP servers live in, read to tell ours from another `codync`.
    fn mcp_file(self, home: &Path) -> PathBuf {
        match self {
            Self::Claude => std::env::var_os("CLAUDE_CONFIG_DIR")
                .map_or_else(|| home.join(".claude.json"), |d| PathBuf::from(d).join(".claude.json")),
            Self::Codex => codex_home(home).join("config.toml"),
            Self::Copilot => home.join(".copilot/mcp-config.json"),
            Self::Grok => home.join(".grok/config.toml"),
            Self::Pi => home.join(".pi/agent/mcp.json"),
            Self::Antigravity => home.join(".gemini/config/mcp_config.json"),
            Self::Cursor => home.join(".cursor/mcp.json"),
            // Its JSONC is edited only while it parses as plain JSON (no comments).
            Self::Opencode => {
                let dir = std::env::var_os("XDG_CONFIG_HOME")
                    .map_or_else(|| home.join(".config"), PathBuf::from)
                    .join("opencode");
                let jsonc = dir.join("opencode.jsonc");
                if jsonc.exists() { jsonc } else { dir.join("opencode.json") }
            }
        }
    }

    /// Where its hooks go, and in which shape: only the agents whose hooks were checked to name
    /// their sessions the way their MCP servers do (`network hook`).
    fn hooks(self, home: &Path) -> Option<(PathBuf, Hooks)> {
        match self {
            Self::Codex => Some((codex_home(home).join("hooks.json"), Hooks::Shared)),
            Self::Copilot => Some((home.join(".copilot/hooks/codync.json"), Hooks::Copilot)),
            Self::Grok => Some((home.join(".grok/hooks/codync.json"), Hooks::Own)),
            _ => None,
        }
    }

    /// How soon a session hears of a letter once set up.
    fn tier(self) -> &'static str {
        match self {
            Self::Claude if cfg!(unix) => {
                "sessions are told as soon as a letter comes: an idle one starts a turn (at most 12 an hour)"
            }
            Self::Codex | Self::Copilot | Self::Grok if cfg!(unix) => {
                "sessions are told of new letters at their next step"
            }
            _ => "sessions read their letters when they check (check_inbox)",
        }
    }

    fn installed(self, home: &Path) -> bool {
        match self {
            Self::Cursor => home.join(".cursor").is_dir(),
            _ => codync_agent::backends::which(self.cli()).is_some(),
        }
    }
}

fn codex_home(home: &Path) -> PathBuf {
    std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from)
}

/// The shape of an agent's hooks file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hooks {
    /// Codex's `hooks.json`, shared with the user's own hooks: ours appended as a group per event.
    Shared,
    /// A file of our own, in Codex's shape (Grok).
    Own,
    /// A file of our own, in Copilot's shape.
    Copilot,
}

/// What this host runs as: its own binary, with the port when it isn't the default.
pub struct Want {
    exe: String,
    port: Option<u16>,
}

impl Want {
    pub fn new(port: u16) -> Result<Self> {
        let exe = std::env::current_exe().context("finding codync-host")?;
        let port = (port != crate::service::DEFAULT_PORT).then_some(port);
        Ok(Self { exe: exe.to_string_lossy().into_owned(), port })
    }

    fn port_args(&self) -> Vec<String> {
        self.port.map(|p| vec!["--port".into(), p.to_string()]).unwrap_or_default()
    }

    /// The MCP server's arguments after the binary.
    fn mcp_args(&self) -> Vec<String> {
        [vec!["mcp".into(), "network".into()], self.port_args()].concat()
    }

    /// The hook's command line, for `agent`'s hook.
    fn hook_command(&self, agent: &str) -> String {
        let mut line = format!("{} network hook {agent}", shell::quote(&self.exe));
        for a in self.port_args() {
            line.push(' ');
            line.push_str(&a);
        }
        line
    }
}

/// An agent's `codync` MCP server, as its config has it.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Absent,
    /// This host's, as it should be.
    Current,
    /// A codync-host network server, at another path or with other arguments (an older install).
    Stale,
    /// Someone else's server under our name.
    Foreign,
}

fn entry(server: Option<&Value>, want: &Want) -> Entry {
    let Some(server) = server else { return Entry::Absent };
    let command = server["command"].as_str().unwrap_or_default();
    let args: Vec<&str> = server["args"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let ours =
        Path::new(command).file_stem().is_some_and(|s| s == "codync-host") && args.starts_with(&["mcp", "network"]);
    if !ours {
        Entry::Foreign
    } else if command == want.exe && args == want.mcp_args() {
        Entry::Current
    } else {
        Entry::Stale
    }
}

/// The `codync` server in `file` (JSON `mcpServers` or TOML `mcp_servers`); none when there's no
/// file. A file that doesn't parse is an error: nothing is written next to what can't be read.
fn read_server(file: &Path) -> Result<Option<Value>> {
    let Some(text) = read(file)? else { return Ok(None) };
    if file.extension().is_some_and(|e| e == "toml") {
        let doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("reading {}", file.display()))?;
        let Some(server) = doc.get("mcp_servers").and_then(|s| s.get(NAME)) else { return Ok(None) };
        let args: Vec<&str> =
            server.get("args").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|a| a.as_str()).collect();
        return Ok(Some(json!({"command": server.get("command").and_then(|c| c.as_str()), "args": args})));
    }
    let config: Value = serde_json::from_str(&text).with_context(|| {
        format!("reading {} (plain JSON only: add the server by hand if it has comments)", file.display())
    })?;
    let servers = ["mcp_servers", "mcpServers", "mcp"].into_iter().find_map(|k| config.get(k)).unwrap_or(&Value::Null);
    let Some(server) = servers.get(NAME) else { return Ok(None) };
    // opencode keeps the binary and its arguments in one array.
    if let Some([command, args @ ..]) = server["command"].as_array().map(Vec::as_slice) {
        return Ok(Some(json!({"command": command, "args": args})));
    }
    Ok(Some(server.clone()))
}

fn read(file: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// Writes `file` whole, through a temporary file beside it, so an agent never reads half of it.
fn write(file: &Path, value: &Value) -> Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = file.with_extension("codync-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(value)? + "\n")
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, file).with_context(|| format!("writing {}", file.display()))
}

fn json_file(file: &Path) -> Result<Value> {
    read(file)?
        .map_or(Ok(json!({})), |t| serde_json::from_str(&t).with_context(|| format!("reading {}", file.display())))
}

/// Runs `agent`'s CLI; its own message when it refuses.
fn cli(agent: SetupAgent, args: &[&str]) -> Result<()> {
    let out = Command::new(shell::program(agent.cli()))
        .args(args)
        .output()
        .with_context(|| format!("running {}", agent.cli()))?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_owned() + String::from_utf8_lossy(&out.stdout).trim();
        bail!("{} mcp: {said}", agent.cli());
    }
    Ok(())
}

/// Adds our server to `agent`, replacing an older one of ours; whether anything changed.
fn add_server(agent: SetupAgent, home: &Path, want: &Want) -> Result<Option<SetupOutcome>> {
    let file = agent.mcp_file(home);
    match entry(read_server(&file)?.as_ref(), want) {
        Entry::Current => return Ok(None),
        Entry::Foreign => return Ok(Some(SetupOutcome::Foreign)),
        Entry::Stale => remove_server(agent, home)?,
        Entry::Absent => {}
    }
    let server = json!({"command": want.exe, "args": want.mcp_args()});
    match agent {
        // No `mcp add` (Cursor) or one that asks (opencode): its file, our key only.
        SetupAgent::Cursor => set_key(&file, "mcpServers", Some(server))?,
        SetupAgent::Opencode => {
            let command = [vec![want.exe.clone()], want.mcp_args()].concat();
            let local = json!({"type": "local", "command": command});
            set_key(&file, "mcp", Some(local))?;
        }
        _ => {
            let mut args = vec!["mcp", "add"];
            args.extend(agent.scope());
            args.extend([NAME, "--", &want.exe]);
            let rest = want.mcp_args();
            args.extend(rest.iter().map(String::as_str));
            cli(agent, &args)?;
        }
    }
    Ok(Some(SetupOutcome::Added))
}

/// Takes our server out of `agent`; whether there was one.
fn remove_server(agent: SetupAgent, home: &Path) -> Result<()> {
    match agent {
        SetupAgent::Cursor => set_key(&agent.mcp_file(home), "mcpServers", None),
        SetupAgent::Opencode => set_key(&agent.mcp_file(home), "mcp", None),
        _ => {
            let mut args = vec!["mcp", "remove"];
            args.extend(agent.scope());
            args.push(NAME);
            cli(agent, &args)
        }
    }
}

/// Sets (or, with `None`, deletes) `codync` under `section` in the JSON `file`, keeping the rest.
fn set_key(file: &Path, section: &str, value: Option<Value>) -> Result<()> {
    let mut config = json_file(file)?;
    let Some(root) = config.as_object_mut() else { bail!("{} isn't a JSON object", file.display()) };
    let servers = root.entry(section).or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else { bail!("{section} in {} isn't an object", file.display()) };
    match value {
        Some(v) => servers.insert(NAME.into(), v),
        None => servers.remove(NAME),
    };
    write(file, &config)
}

/// `agent`'s hooks file with ours in it.
fn with_hooks(shape: Hooks, mut config: Value, command: &str) -> Value {
    if shape != Hooks::Shared {
        return own_hooks(shape, command);
    }
    if !config.is_object() {
        config = json!({});
    }
    for event in EVENTS {
        let groups = &mut config["hooks"][event];
        if !groups.is_array() {
            *groups = json!([]);
        }
        let group = json!({"hooks": [{"type": "command", "command": command}]});
        let list = groups.as_array_mut().expect("just made an array");
        // An older one of ours keeps its place: Codex trusts a hook by where it is.
        match list.iter_mut().find(|g| is_ours(g)) {
            Some(old) => *old = group,
            None => list.push(group),
        }
    }
    config
}

/// `config` without our groups (Codex's shared file).
fn without_hooks(mut config: Value) -> Value {
    for event in EVENTS {
        if let Some(list) = config["hooks"].get_mut(event).and_then(Value::as_array_mut) {
            list.retain(|g| !is_ours(g));
        }
    }
    config
}

/// A hook group that runs `network hook`.
fn is_ours(group: &Value) -> bool {
    group["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|h| h["command"].as_str().is_some_and(|c| c.contains("codync-host") && c.contains("network hook")))
}

fn own_hooks(shape: Hooks, command: &str) -> Value {
    let events = |hook: Value| {
        EVENTS.iter().map(|e| ((*e).to_owned(), json!([hook.clone()]))).collect::<serde_json::Map<_, _>>()
    };
    match shape {
        Hooks::Copilot => json!({"version": 1, "hooks": events(json!({"type": "command", "bash": command}))}),
        _ => json!({"hooks": events(json!({"hooks": [{"type": "command", "command": command}]}))}),
    }
}

/// Writes `agent`'s hooks; whether anything changed.
fn add_hooks(file: &Path, shape: Hooks, command: &str) -> Result<bool> {
    let old = json_file(file)?;
    let new = with_hooks(shape, old.clone(), command);
    if new == old {
        return Ok(false);
    }
    write(file, &new)?;
    Ok(true)
}

fn remove_hooks(file: &Path, shape: Hooks) -> Result<bool> {
    if read(file)?.is_none() {
        return Ok(false);
    }
    if shape != Hooks::Shared {
        std::fs::remove_file(file).with_context(|| format!("removing {}", file.display()))?;
        return Ok(true);
    }
    let old = json_file(file)?;
    let new = without_hooks(old.clone());
    if new == old {
        return Ok(false);
    }
    write(file, &new)?;
    Ok(true)
}

fn add_one(agent: SetupAgent, home: &Path, want: &Want, hooks: Option<&(PathBuf, Hooks)>) -> Result<SetupOutcome> {
    let server = add_server(agent, home, want)?;
    if server == Some(SetupOutcome::Foreign) {
        return Ok(SetupOutcome::Foreign);
    }
    let hooked = match hooks {
        Some((file, shape)) => add_hooks(file, *shape, &want.hook_command(agent.cli()))?,
        None => false,
    };
    Ok(if server.is_some() || hooked { SetupOutcome::Added } else { SetupOutcome::Current })
}

fn remove_one(agent: SetupAgent, home: &Path, want: &Want, hooks: Option<&(PathBuf, Hooks)>) -> Result<SetupOutcome> {
    let ours = matches!(entry(read_server(&agent.mcp_file(home))?.as_ref(), want), Entry::Current | Entry::Stale);
    if ours {
        remove_server(agent, home)?;
    }
    let hooked = match hooks {
        Some((file, shape)) => remove_hooks(file, *shape)?,
        None => false,
    };
    Ok(if ours || hooked { SetupOutcome::Removed } else { SetupOutcome::Current })
}

/// Sets up (or removes) one agent; the line to print and the outcome to count.
fn one(agent: SetupAgent, home: &Path, want: &Want, remove: bool) -> (String, SetupOutcome) {
    let name = agent.label();
    let hooks = agent.hooks(home).filter(|_| cfg!(unix));
    let result =
        if remove { remove_one(agent, home, want, hooks.as_ref()) } else { add_one(agent, home, want, hooks.as_ref()) };
    match result {
        Ok(outcome) => (line(agent, outcome, home, remove), outcome),
        Err(e) => {
            let what = if remove { "remove" } else { "set up" };
            (format!("{name}: couldn't {what}: {e:#}"), SetupOutcome::Failed)
        }
    }
}

fn line(agent: SetupAgent, outcome: SetupOutcome, home: &Path, remove: bool) -> String {
    let name = agent.label();
    let file = agent.mcp_file(home);
    match outcome {
        SetupOutcome::Added => {
            let approve =
                if agent == SetupAgent::Codex && cfg!(unix) { " Approve its hooks once in /hooks." } else { "" };
            format!("{name}: set up; {}.{approve}", agent.tier())
        }
        SetupOutcome::Current if remove => format!("{name}: nothing of ours to remove."),
        SetupOutcome::Current => format!("{name}: already set up; {}.", agent.tier()),
        SetupOutcome::Foreign => format!(
            "{name}: left alone: its \"{NAME}\" MCP server in {} isn't this computer's network server. Remove it, or rename it, and run setup again.",
            file.display()
        ),
        SetupOutcome::Removed => format!("{name}: removed."),
        SetupOutcome::Failed | SetupOutcome::Other => format!("{name}: nothing to do."),
    }
}

/// Sets up `agents` (none: every one installed here), prints a line for each and counts it.
pub async fn run(port: u16, agents: Vec<SetupAgent>, remove: bool) -> Result<()> {
    let want = Want::new(port)?;
    let home = crate::service::home();
    let done = tokio::task::spawn_blocking(move || {
        let all: Vec<SetupAgent> = <SetupAgent as clap::ValueEnum>::value_variants().to_vec();
        let picked = if agents.is_empty() { all.into_iter().filter(|a| a.installed(&home)).collect() } else { agents };
        picked.into_iter().map(|a| (a, one(a, &home, &want, remove))).collect::<Vec<_>>()
    })
    .await?;
    if done.is_empty() {
        println!(
            "No coding agent this works with is installed here (Claude Code, Codex, Copilot CLI, Grok, pi, Antigravity, Cursor, opencode)."
        );
    }
    if !remove && cfg!(windows) {
        println!(
            "On Windows, sessions read their letters when they check (check_inbox): hooks and push aren't set up here yet."
        );
    }
    for (agent, (text, outcome)) in done {
        println!("{text}");
        let body = Track::body(App::Cli, Reported::NetworkSetup { agent: agent.kind(), outcome });
        // Counted only when the host runs; setup itself never needs it.
        if let Err(e) = crate::local_api::local_call_for(port, "track", body, std::time::Duration::from_secs(2)).await {
            tracing::debug!(error = format!("{e:#}"), "network setup wasn't counted");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
