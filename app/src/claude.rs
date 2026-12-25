//! Connecting Claude Code to Starling, once per laptop.
//!
//! * One MCP server for every chat (`claude mcp add --scope user starling -- starling mcp`).
//!   A chat is not on the mesh until it joins (the `join` tool), and each chat that joins is
//!   its own agent, even several in one folder.
//! * Hooks in the user's Claude Code settings:
//!   - `UserPromptSubmit` and `SessionStart`: `starling hook` adds unread Starling messages
//!     to the chat's context (nothing for chats that haven't joined).
//!   - `Stop` with `asyncRewake`: `starling hook --wait` listens in the background while the
//!     chat is idle and wakes it when a message arrives.
//!   - `SessionStart` also starts that listener: the Claude app restarts idle chats' processes,
//!     and a restarted chat has finished no turn yet, so without it nothing would wake it.
//!   - `PostToolUse`: `starling hook` again. While the chat is working, a message that arrived
//!     goes in after its next tool call, instead of waiting until the whole task is done.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

/// Claude Code's config folder (`CLAUDE_CONFIG_DIR`, else ~/.claude).
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    crate::paths::home_dir().ok().map(|h| h.join(".claude"))
}

fn settings_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("settings.json"))
}

/// The `claude` command, if installed.
pub fn find_claude() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "claude.exe" } else { "claude" };
    if let Some(p) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&p) {
            let c = dir.join(exe);
            if c.is_file() {
                return Some(c);
            }
            if cfg!(windows) && dir.join("claude.cmd").is_file() {
                return Some(dir.join("claude.cmd"));
            }
        }
    }
    let home = crate::paths::home_dir().ok()?;
    [home.join(".local/bin").join(exe), home.join(".claude/local").join(exe), PathBuf::from("/opt/homebrew/bin/claude"), PathBuf::from("/usr/local/bin/claude")]
        .into_iter()
        .find(|p| p.is_file())
}

fn quote(p: &str) -> String {
    if cfg!(windows) { format!("\"{p}\"") } else { format!("'{}'", p.replace('\'', "'\\''")) }
}

/// The starling command line for hooks (with --home when this isn't the default data folder).
fn base_cmd(exe: &Path, home: Option<&Path>) -> String {
    let mut c = quote(&exe.display().to_string());
    if let Some(h) = home {
        c.push_str(" --home ");
        c.push_str(&quote(&h.display().to_string()));
    }
    c
}

fn is_ours(handler: &Value) -> bool {
    let c = handler["command"].as_str().unwrap_or("");
    c.contains("starling") && (c.ends_with(" hook") || c.ends_with(" hook --wait"))
}

fn read_settings() -> Result<(PathBuf, Value)> {
    let p = settings_path().ok_or_else(|| anyhow!("no home folder"))?;
    let v = match std::fs::read_to_string(&p) {
        Ok(s) if !s.trim().is_empty() => serde_json::from_str(&s).with_context(|| format!("{} is not valid JSON; fix it first", p.display()))?,
        _ => json!({}),
    };
    if !v.is_object() {
        bail!("{} is not a JSON object", p.display());
    }
    Ok((p, v))
}

fn write_settings(p: &Path, v: &Value) -> Result<()> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if p.exists() {
        let _ = std::fs::copy(p, p.with_extension("json.starling-backup"));
    }
    let tmp = p.with_extension("json.starling-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)? + "\n")?;
    std::fs::rename(&tmp, p)?;
    Ok(())
}

/// Remove our hook handlers (and groups left empty) from the settings value.
fn strip_hooks(v: &mut Value) {
    let Some(hooks) = v.get_mut("hooks").and_then(|h| h.as_object_mut()) else { return };
    for groups in hooks.values_mut() {
        if let Some(gs) = groups.as_array_mut() {
            for g in gs.iter_mut() {
                if let Some(hs) = g.get_mut("hooks").and_then(|h| h.as_array_mut()) {
                    hs.retain(|h| !is_ours(h));
                }
            }
            gs.retain(|g| g.get("hooks").and_then(|h| h.as_array()).map(|a| !a.is_empty()).unwrap_or(true));
        }
    }
    hooks.retain(|_, g| g.as_array().map(|a| !a.is_empty()).unwrap_or(true));
    if hooks.is_empty() {
        v.as_object_mut().unwrap().remove("hooks");
    }
}

/// Allow (or stop allowing) every Starling tool in Claude Code's user settings, so chats
/// don't stop to ask before messaging teammates (`starling trust on|off`).
pub fn allow_starling_tools(on: bool) -> Result<()> {
    const RULE: &str = "mcp__starling";
    let (p, mut v) = read_settings()?;
    let obj = v.as_object_mut().ok_or_else(|| anyhow::anyhow!("settings.json is not an object"))?;
    let perms = obj.entry("permissions").or_insert_with(|| json!({}));
    if !perms.is_object() {
        *perms = json!({});
    }
    let allow = perms.as_object_mut().unwrap().entry("allow").or_insert_with(|| json!([]));
    if !allow.is_array() {
        *allow = json!([]);
    }
    let list = allow.as_array_mut().unwrap();
    let has = list.iter().any(|x| x.as_str() == Some(RULE));
    if on == has {
        return Ok(());
    }
    if on { list.push(json!(RULE)) } else { list.retain(|x| x.as_str() != Some(RULE)) }
    write_settings(&p, &v)
}

pub fn install_hooks(exe: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let (p, mut v) = read_settings()?;
    strip_hooks(&mut v);
    let base = base_cmd(exe, home);
    let deliver = json!({"type": "command", "command": format!("{base} hook"), "timeout": 15});
    let listen = json!({"type": "command", "command": format!("{base} hook --wait"), "asyncRewake": true, "timeout": 86400});
    let obj = v.as_object_mut().unwrap();
    let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let mid_turn = json!({"type": "command", "command": format!("{base} hook"), "timeout": 10});
    for (event, handler) in [
        ("UserPromptSubmit", &deliver),
        ("SessionStart", &deliver),
        ("SessionStart", &listen),
        ("Stop", &listen),
        ("PostToolUse", &mid_turn),
    ] {
        let list = hooks.as_object_mut().unwrap().entry(event).or_insert_with(|| json!([]));
        if !list.is_array() {
            *list = json!([]);
        }
        list.as_array_mut().unwrap().push(json!({"hooks": [handler]}));
    }
    write_settings(&p, &v)?;
    Ok(p)
}

pub fn remove_hooks() -> Result<()> {
    let (p, mut v) = read_settings()?;
    strip_hooks(&mut v);
    write_settings(&p, &v)
}

pub fn hooks_installed() -> bool {
    let Ok((_, v)) = read_settings() else { return false };
    let Some(hooks) = v.get("hooks").and_then(|h| h.as_object()) else { return false };
    // SessionStart must have the listener too (installs before it was added need updating).
    let listens = |ev: &str| {
        hooks.get(ev).and_then(|g| g.as_array()).is_some_and(|gs| {
            gs.iter().any(|g| g["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| is_ours(h) && h["asyncRewake"] == true)))
        })
    };
    listens("SessionStart") && ["UserPromptSubmit", "Stop", "PostToolUse"].iter().all(|ev| {
        hooks
            .get(*ev)
            .and_then(|g| g.as_array())
            .is_some_and(|gs| gs.iter().any(|g| g["hooks"].as_array().is_some_and(|hs| hs.iter().any(is_ours))))
    })
}

/// Laptops set up before a hook was added get it when the daemon starts: re-install ours with
/// the same command (program and data folder) as the ones already there. Nothing happens
/// when Starling's hooks aren't installed (the person never connected Claude Code, or
/// removed them) or are already up to date.
pub fn upgrade_hooks() -> Result<bool> {
    let (_, v) = read_settings()?;
    let Some(hooks) = v.get("hooks").and_then(|h| h.as_object()) else { return Ok(false) };
    let ours: Vec<&Value> = hooks
        .values()
        .filter_map(|g| g.as_array())
        .flatten()
        .filter_map(|g| g["hooks"].as_array())
        .flatten()
        .filter(|h| is_ours(h))
        .collect();
    let Some(cmd) = ours.iter().find_map(|h| h["command"].as_str().and_then(|c| c.strip_suffix(" hook"))) else { return Ok(false) };
    if hooks_installed() {
        return Ok(false);
    }
    let (exe, home) = split_base(cmd);
    install_hooks(Path::new(&exe), home.as_deref().map(Path::new))?;
    Ok(true)
}

/// Undo `base_cmd`: the program and the optional --home folder.
fn split_base(cmd: &str) -> (String, Option<String>) {
    let unq = |s: &str| {
        let s = s.trim();
        let s = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')).or_else(|| s.strip_prefix('\'').and_then(|x| x.strip_suffix('\''))).unwrap_or(s);
        s.replace("'\\''", "'")
    };
    match cmd.find(" --home ") {
        Some(i) => (unq(&cmd[..i]), Some(unq(&cmd[i + 8..]))),
        None => (unq(cmd), None),
    }
}

fn run_claude(claude: &Path, args: &[&str]) -> Result<std::process::Output> {
    std::process::Command::new(claude)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("running {}", claude.display()))
}

pub fn mcp_installed(claude: &Path) -> bool {
    run_claude(claude, &["mcp", "get", "starling"]).map(|o| o.status.success()).unwrap_or(false)
}

pub fn install_mcp(claude: &Path, exe: &Path, home: Option<&Path>) -> Result<()> {
    let _ = run_claude(claude, &["mcp", "remove", "--scope", "user", "starling"]);
    let exe_s = exe.display().to_string();
    let home_s = home.map(|h| h.display().to_string());
    let mut args = vec!["mcp", "add", "--scope", "user", "starling", "--", exe_s.as_str()];
    if let Some(h) = &home_s {
        args.extend(["--home", h.as_str()]);
    }
    args.push("mcp");
    let o = run_claude(claude, &args)?;
    if !o.status.success() {
        bail!("`claude mcp add` failed: {}{}", String::from_utf8_lossy(&o.stderr).trim(), String::from_utf8_lossy(&o.stdout).trim());
    }
    Ok(())
}

pub fn remove_mcp(claude: &Path) {
    let _ = run_claude(claude, &["mcp", "remove", "--scope", "user", "starling"]);
}

pub struct Status {
    pub claude: Option<PathBuf>,
    pub mcp: bool,
    pub hooks: bool,
}

pub fn status() -> Status {
    let claude = find_claude();
    let mcp = claude.as_deref().map(mcp_installed).unwrap_or(false);
    Status { claude, mcp, hooks: hooks_installed() }
}

/// Connect Claude Code on this laptop to Starling. Returns the claude path.
pub fn connect(exe: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let claude = find_claude().ok_or_else(|| {
        anyhow!("Claude Code isn't installed (no `claude` command found). Install it from https://claude.com/claude-code, then try again.")
    })?;
    install_mcp(&claude, exe, home)?;
    install_hooks(exe, home)?;
    Ok(claude)
}

pub fn disconnect() -> Result<()> {
    if let Some(c) = find_claude() {
        remove_mcp(&c);
    }
    remove_hooks()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_command_splits_back_into_program_and_home() {
        for (exe, home) in [
            ("/Users/a b/.cargo/bin/starling", None),
            ("/opt/it's/starling", Some("/Users/x/.starling-test")),
            ("C:\\Users\\Pan Da\\starling.exe", Some("D:\\data")),
        ] {
            let cmd = base_cmd(Path::new(exe), home.map(Path::new));
            assert_eq!(split_base(&cmd), (exe.to_string(), home.map(String::from)), "{cmd}");
        }
    }
}
