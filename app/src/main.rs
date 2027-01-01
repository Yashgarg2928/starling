#![recursion_limit = "512"]
//! Starling: a private peer-to-peer mesh for AI agents.

mod api;
mod asks;
mod claude;
mod console;
mod daemon;
mod mcp;
mod mind;
mod paths;
mod proto;
mod queue;
mod relay;
mod webpush;
mod service;
mod work;
mod sign;
mod studio;
mod groups;
mod stall;
mod store;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use crate::{api::Client, paths::Paths, proto::valid_name};

#[derive(Parser)]
#[command(name = "starling", version, about = "Private P2P mesh for AI agents across your devices")]
struct Cli {
    /// Data folder for this device (default ~/.starling). Lets you run several on one machine.
    #[arg(long, global = true, env = "STARLING_HOME")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Set up Starling on this laptop in one go: create the device, start the background
    /// service, connect Claude Code (every chat can then join as its own agent), and open
    /// the console. Safe to run again.
    Setup {
        /// Device name (default: this computer's name)
        #[arg(long)]
        name: Option<String>,
        /// Your name, e.g. madhvan: you get your own inbox and the console signs you in
        #[arg(long = "as")]
        human: Option<String>,
        /// Don't install the background service (run `starling daemon` yourself)
        #[arg(long)]
        no_service: bool,
        /// Don't connect Claude Code
        #[arg(long)]
        no_claude: bool,
        /// Don't open the console in a browser
        #[arg(long)]
        no_open: bool,
        /// Disconnect Claude Code from Starling (keeps your data and agents)
        #[arg(long)]
        remove: bool,
        /// Phone relay to use (default: the Starling relay on Cloudflare)
        #[arg(long)]
        relay: Option<String>,
        /// Don't use a phone relay (phones then need Tailscale or the same Wi-Fi)
        #[arg(long)]
        no_relay: bool,
    },
    /// The studio map in the console: departments, teams, agents and projects.
    Studio {
        #[command(subcommand)]
        cmd: StudioCmd,
    },
    /// The phone relay (Cloudflare): lets phones reach the console from anywhere.
    /// No argument: show it. A URL: use that relay. --off: stop using it on this laptop.
    Relay {
        url: Option<String>,
        #[arg(long)]
        off: bool,
    },
    /// Trust teammates' agents: this laptop's chats work with other agents and people on the
    /// mesh without asking you first. No argument: show the setting.
    Trust { state: Option<String> },
    /// Full access for agents Starling wakes: they run with the same permissions as a chat you
    /// approved everything in (no permission prompts). No argument: show the setting.
    /// Only a person at a terminal can turn it on (or the Setup in the console, under your name).
    FullAccess { state: Option<String> },
    /// Your central AI: the one agent (on any laptop) you choose as your main point of contact.
    /// `starling central <agent@device>` sets it, `starling central off` clears it, no argument shows it.
    /// Only a person at a terminal can change it (never an agent).
    Central {
        agent: Option<String>,
        /// Whose central AI (default: this laptop's person)
        #[arg(long = "for")]
        human: Option<String>,
    },
    /// Open the console in your browser, signed in (with this laptop's setup screen).
    Open {
        /// Sign in as this person (default: the one given to `starling setup --as`)
        #[arg(long = "as")]
        human: Option<String>,
        /// Print the link instead of opening it
        #[arg(long)]
        print: bool,
    },
    /// Set up this device (creates its key). Run once per device.
    Init {
        /// Short device name, e.g. mbp-office
        #[arg(long)]
        name: String,
    },
    /// Run the daemon in the foreground (use `service install` to run it in the background).
    Daemon {
        /// Append logs to this file instead of printing them
        #[arg(long)]
        log_file: Option<PathBuf>,
    },
    /// Show this device, its peers, and the daemon state.
    Status,
    /// Print the owner token (acts as the default human `me`; prefer `starling human add`).
    Token,
    /// Create a one-time invite (valid 10 minutes) for another device to join.
    Invite,
    /// Join the mesh of another device using its invite ticket.
    Join { ticket: String },
    /// List devices in the mesh.
    Members,
    /// Remove a device from the mesh (e.g. lost laptop). It can never reconnect.
    Revoke { name: String },
    /// Manage the agents on this device.
    Agent {
        #[command(subcommand)]
        cmd: AgentCmd,
    },
    /// List all agents on all devices.
    Agents,
    /// Manage the humans (e.g. yash, madhvan): each gets their own console sign-in and inbox.
    /// Humans are mesh-wide: add them once, on any device.
    Human {
        #[command(subcommand)]
        cmd: HumanCmd,
    },
    /// Send a message as a human (default `me`; `--as yash` to send as Yash).
    Send {
        to: String,
        text: Option<String>,
        /// Attach a file (any size). Repeatable.
        #[arg(long = "file")]
        files: Vec<PathBuf>,
        /// Send as this human instead of `me`
        #[arg(long = "as")]
        as_human: Option<String>,
    },
    /// Read messages sent to a human (default `me`).
    Inbox {
        /// Include already-read messages
        #[arg(long)]
        all: bool,
        /// Read this human's inbox instead of `me`'s
        #[arg(long = "as")]
        as_human: Option<String>,
    },
    /// Show recent traffic through this device.
    Log {
        #[arg(long, default_value_t = 30)]
        limit: u64,
    },
    /// Kill switch: stop all agent-to-agent messages on every device.
    Pause {
        /// Only this device
        #[arg(long)]
        local: bool,
    },
    /// Undo pause.
    Resume {
        #[arg(long)]
        local: bool,
    },
    /// Settings: ntfy_url (phone notifications), console_bind (e.g. 100.x.y.z:7777 for Tailscale),
    /// port (fixed UDP port, for servers behind a firewall/security group).
    Config {
        key: String,
        /// Leave empty to clear
        value: Option<String>,
    },
    /// MCP server (Claude Code launches this; you don't run it by hand). Without --agent,
    /// each chat joins as its own agent with the `join` tool.
    Mcp {
        #[arg(long)]
        agent: Option<String>,
    },
    /// Claude Code hook: adds unread messages to the chat (UserPromptSubmit / SessionStart),
    /// or with --wait listens while the chat is idle and wakes it (Stop, asyncRewake).
    Hook {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        wait: bool,
    },
    /// Run the daemon in the background, started automatically
    /// (macOS: launchd, Linux/AWS: systemd, Windows: Task Scheduler).
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
}

#[derive(Subcommand)]
enum StudioCmd {
    /// Send the full studio state from a JSON file. Only what changed is synced; whatever is
    /// missing from the file is removed from the map.
    Push {
        file: PathBuf,
        /// The folder the projects' files are in. Files listed with a path inside it can be
        /// opened from the map, on any laptop of the mesh. Without it, none can.
        #[arg(long)]
        files: Option<PathBuf>,
        /// Feed the map from this laptop even if another laptop feeds it now.
        #[arg(long)]
        take_over: bool,
    },
    /// The changes people and agents asked for that aren't answered yet, oldest first, as JSON.
    Requests,
    /// Answer a request, once its change is saved in the studio's own file.
    Answer {
        id: String,
        #[arg(value_parser = ["applied", "refused"])]
        state: String,
        /// Why, for a refusal.
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Register an agent. With --setup, also wires Claude Code in that folder.
    Add {
        name: String,
        /// The agent's working folder (its project)
        #[arg(long)]
        dir: PathBuf,
        /// Headless command to auto-start the agent when a message arrives and it isn't running,
        /// e.g. "claude -p --permission-mode acceptEdits". The message is passed as the last argument.
        #[arg(long)]
        spawn: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
        /// Write .mcp.json and a UserPromptSubmit hook into the folder for Claude Code
        #[arg(long)]
        setup: bool,
    },
    /// Remove an agent.
    Rm { name: String },
    /// Rename an agent on this laptop. Keeps its chat, wake-ups and history; messages to the
    /// old name still reach it, on every laptop.
    Rename { old: String, new: String },
    /// Point an old address at an agent on the same laptop (for an agent that was "renamed"
    /// by joining a new name and removing the old one): messages to the old address reach it,
    /// and its history shows the old messages. --remove undoes it. No arguments: list them.
    Alias {
        /// The old address, e.g. video-pipeline@pandaman
        old: Option<String>,
        /// The agent it is now, e.g. vegapunk@pandaman
        new: Option<String>,
        #[arg(long)]
        remove: bool,
    },
    /// List agents on this device.
    Ls,
}

#[derive(Subcommand)]
enum HumanCmd {
    /// Add a human. Prints their console token once.
    Add { name: String },
    /// List the humans.
    Ls,
    /// Remove a human everywhere (signs them out of every console).
    Rm { name: String },
    /// Give a human a new token (the old one, and their console sessions, stop working).
    Token { name: String },
    /// Print a one-time sign-in link and QR code (10 minutes) to open the console on a phone.
    Qr {
        name: String,
        /// The console address the phone uses, e.g. http://100.101.102.103:7777
        /// (default: this device's console_bind)
        #[arg(long)]
        url: Option<String>,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Write the service file and print the command that starts it (or start it with --now).
    Install {
        /// Also register and start it right away
        #[arg(long)]
        now: bool,
    },
    /// Print how to stop and remove the service (or do it with --now).
    Uninstall {
        #[arg(long)]
        now: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let custom_home = cli.home.is_some();
    let paths = Paths::new(cli.home)?;
    match cli.cmd {
        Cmd::Init { name } => init(&paths, &name, false),
        Cmd::Daemon { log_file } => run_daemon(paths, log_file).await,
        Cmd::Mcp { agent } => mcp::run(paths, agent).await,
        Cmd::Hook { agent, wait } => {
            let code = hook(&paths, agent, wait).await;
            std::process::exit(code);
        }
        Cmd::Setup { name, human, no_service, no_claude, no_open, remove, relay, no_relay } => {
            if remove {
                claude::disconnect()?;
                println!("Claude Code is no longer connected to Starling on this laptop. Your agents and messages are kept.");
                return Ok(());
            }
            let relay = if no_relay { None } else { relay.or_else(proto::default_relay) };
            setup(&paths, custom_home, name, human, no_service, no_claude, no_open, relay).await
        }
        Cmd::Open { human, print } => open_console(&paths, human, print).await,
        Cmd::Token => {
            println!("{}", std::fs::read_to_string(paths.owner_token()).context("run `starling init` first")?.trim());
            Ok(())
        }
        Cmd::Service { cmd: ServiceCmd::Install { now } } => service::install(&paths, custom_home, now),
        Cmd::Service { cmd: ServiceCmd::Uninstall { now } } => service::uninstall(&paths, now),
        other => client_cmd(&paths, other, custom_home).await,
    }
}

fn init(paths: &Paths, name: &str, quiet: bool) -> Result<()> {
    if !valid_name(name) {
        bail!("device name: letters, digits, - and _ (max 40)");
    }
    if paths.key().exists() {
        bail!("this device is already initialised ({}). Delete that folder to start over.", paths.root.display());
    }
    let key = daemon::create_key(&paths.key())?;
    let store = store::Store::open(&paths.db())?;
    store.set("device_name", name)?;
    store.upsert_member(&proto::Member { id: key.public().to_string(), name: name.to_string(), revoked: false })?;
    paths::write_private(&paths.owner_token(), paths::new_token().as_bytes())?;
    if quiet {
        return Ok(());
    }
    println!("Device '{name}' created.\n  id: {}\n  data: {}", key.public(), paths.root.display());
    println!("\nNext: start the daemon with `starling daemon` (or `starling service install`).");
    println!("Then either `starling invite` (to add other devices) or `starling join <ticket>`.");
    Ok(())
}

async fn run_daemon(paths: Paths, log_file: Option<PathBuf>) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "starling=info,iroh=warn,iroh_blobs=warn".into());
    match &log_file {
        Some(f) => {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(f)
                .with_context(|| format!("opening log file {}", f.display()))?;
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .init();
        }
        None => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }
    let d = daemon::Daemon::start(paths).await?;
    println!("starling daemon up: device {} ({})", d.name, d.id());
    tokio::spawn(relay::run(d.clone()));
    // Claude Code hooks added since this laptop was set up (only if Starling's are installed).
    tokio::task::spawn_blocking(|| match claude::upgrade_hooks() {
        Ok(true) => tracing::info!("updated Starling's Claude Code hooks"),
        Ok(false) => {}
        Err(e) => tracing::warn!("couldn't update Claude Code hooks: {e:#}"),
    });
    let api = tokio::spawn(api::serve(d.clone()));
    let web_d = d.clone();
    tokio::spawn(async move {
        // The console is optional: if its port is busy, keep the daemon running.
        if let Err(e) = console::serve(web_d).await {
            tracing::warn!("web console not started: {e:#}");
        }
    });
    tokio::select! {
        r = api => { r??; }
        _ = shutdown_signal() => {}
    }
    println!("shutting down");
    d.shutdown().await;
    #[cfg(unix)]
    let _ = std::fs::remove_file(d.paths.socket());
    Ok(())
}

/// Ctrl-C everywhere; also SIGTERM (systemd/launchd stop) on Unix, and
/// console close / logoff / shutdown on Windows.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        let mut close = windows::ctrl_close().expect("close handler");
        let mut shutdown = windows::ctrl_shutdown().expect("shutdown handler");
        let mut logoff = windows::ctrl_logoff().expect("logoff handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = close.recv() => {}
            _ = shutdown.recv() => {}
            _ = logoff.recv() => {}
        }
    }
}

/// Claude Code hook. Returns the exit code. Never breaks the chat: failures are silent.
async fn hook(paths: &Paths, agent: Option<String>, wait: bool) -> i32 {
    // Claude Code passes {session_id, hook_event_name, ...} on stdin.
    let input = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        use tokio::io::AsyncReadExt;
        let mut s = String::new();
        let _ = tokio::io::stdin().read_to_string(&mut s).await;
        s
    })
    .await
    .unwrap_or_default();
    let input: Value = serde_json::from_str(&input).unwrap_or(json!({}));
    let session = input["session_id"].as_str().filter(|s| !s.is_empty()).map(String::from);
    // After each tool call, while the chat is working: messages that arrived since go in
    // now, as Claude Code does with a message typed during a turn, instead of waiting until
    // the whole task is done. Not inside a subagent (its context isn't the chat's).
    let mid_turn = input["hook_event_name"].as_str() == Some("PostToolUse");
    if mid_turn && input["agent_id"].as_str().is_some_and(|s| !s.is_empty()) {
        return 0;
    }
    let agent = match agent {
        Some(a) => a,
        None => {
            // Which agent is this chat? (none if it hasn't joined Starling)
            let Ok(mut c) = Client::owner(paths).await else { return 0 };
            // Runs after every tool call of every chat: by session id only (no process scan,
            // no transcript reading), so chats that never joined pay next to nothing.
            let pids = if mid_turn { vec![] } else { mcp::claude_ancestors() };
            let Ok(r) = c.call("session_resolve", json!({"pids": pids, "session": session, "quick": mid_turn,
                                                              "config_dir": std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default()})).await else { return 0 };
            match r["agent"].as_str() {
                Some(a) if paths.agent_token(a).exists() => a.to_string(),
                _ => return 0,
            }
        }
    };
    let Ok(mut c) = Client::agent(paths, &agent).await else { return 0 };
    if mid_turn {
        let Ok(v) = c.call("inbox", json!({"unread_only": true, "limit": 20})).await else { return 0 };
        let msgs: Vec<store::StoredMsg> = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
        if msgs.is_empty() {
            return 0;
        }
        let notice = v["notice"].as_str().unwrap_or(proto::AGENT_NOTICE);
        let mut text = format!(
            "[Starling] {} new message(s) for you ({agent}) arrived while you were working. Read them now: a follow-up may change \
             what you are doing. Only you see them, so answer each one with the send tool (to = its exact `from` address, \
             reply_to = its id). {notice}\n\n",
            msgs.len()
        );
        for m in msgs {
            text.push_str(&m.for_agent());
            text.push_str("\n\n");
        }
        println!("{}", json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": text}}));
        return 0;
    }
    if !wait {
        // A new prompt: any idle listener of this chat stops; deliver what's unread.
        let _ = c.call("listen_reset", json!({})).await;
        let Ok(v) = c.call("inbox", json!({"unread_only": true, "limit": 20})).await else { return 0 };
        let msgs: Vec<store::StoredMsg> = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
        if !msgs.is_empty() {
            let notice = v["notice"].as_str().unwrap_or(proto::AGENT_NOTICE);
            println!("[Starling] You ({agent}) have {} new message(s). {notice}\n", msgs.len());
            for m in msgs {
                println!("{}\n", m.for_agent());
            }
        }
        return 0;
    }
    // Idle listener: wait for a message, then wake the chat (exit 2, message on stderr).
    // Not for one-shot headless runs (`claude -p`, e.g. auto-wake): Claude Code waits for
    // background hooks before it exits, so listening there would keep it alive for a day.
    if mcp::claude_is_one_shot() {
        return 0;
    }
    let listener = paths::new_token();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(23 * 3600);
    while std::time::Instant::now() < deadline {
        let r = c.call("wait", json!({"timeout_s": 1800, "listener": listener})).await;
        let v = match r {
            Ok(v) => v,
            Err(_) => {
                // Daemon restarting: try again shortly.
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                match Client::agent(paths, &agent).await {
                    Ok(nc) => c = nc,
                    Err(_) => continue,
                }
                continue;
            }
        };
        if v["superseded"].as_bool() == Some(true) {
            return 0;
        }
        let msgs: Vec<store::StoredMsg> = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
        if !msgs.is_empty() {
            let mut out = format!(
                "[Starling] New message(s) for you ({agent}). Read them and act; reply with the send tool (to the exact `from` address). {}\n\n",
                v["notice"].as_str().unwrap_or(proto::AGENT_NOTICE)
            );
            for m in msgs {
                out.push_str(&m.for_agent());
                out.push_str("\n\n");
            }
            eprint!("{out}");
            return 2;
        }
    }
    0
}

fn default_device_name() -> String {
    let raw = std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "laptop".into());
    let mut n: String = raw
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    n = n.trim_matches('-').chars().take(40).collect();
    if n.is_empty() { "laptop".into() } else { n }
}

async fn wait_for_daemon(paths: &Paths, secs: u64) -> Option<Client> {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if let Ok(c) = Client::owner(paths).await {
            return Some(c);
        }
        if std::time::Instant::now() > end {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

async fn setup(
    paths: &Paths,
    custom_home: bool,
    name: Option<String>,
    human: Option<String>,
    no_service: bool,
    no_claude: bool,
    no_open: bool,
    relay: Option<String>,
) -> Result<()> {
    println!("Setting up Starling on this laptop.\n");
    // 1. Device
    if paths.key().exists() {
        println!("  [ok] device already created ({})", paths.root.display());
    } else {
        let n = name.unwrap_or_else(default_device_name);
        init(paths, &n, true)?;
        println!("  [ok] device '{n}' created");
    }
    // 2. Daemon
    let mut c = match Client::owner(paths).await {
        Ok(c) => {
            println!("  [ok] daemon is running");
            c
        }
        Err(_) if no_service => {
            bail!("the daemon isn't running. Start it with `starling{} daemon`, then run setup again.", home_flag(paths, custom_home));
        }
        Err(_) => {
            service::install(paths, custom_home, true)?;
            print!("  ...  waiting for the daemon to start");
            let c = wait_for_daemon(paths, 30).await;
            println!();
            c.ok_or_else(|| anyhow::anyhow!("the service was installed but the daemon didn't answer. Check {}", paths.root.join("daemon.log").display()))?
        }
    };
    // 3. You
    if let Some(h) = human.as_deref().map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty()) {
        let known = c.call("human_ls", json!({})).await?;
        // human_ls returns names (or objects with a name, in other versions).
        let exists = known
            .as_array()
            .or_else(|| known["humans"].as_array())
            .is_some_and(|a| a.iter().any(|x| x.as_str().or_else(|| x["name"].as_str()) == Some(h.as_str())));
        if !exists && h != proto::DEFAULT_HUMAN {
            c.call("human_add", json!({"name": h})).await?;
            println!("  [ok] added you as '{h}' (get your token any time with `starling human token {h}`)");
        } else {
            println!("  [ok] you are '{h}'");
        }
        c.call("config_set", json!({"key": "laptop_human", "value": h})).await?;
    }
    // 4. Claude Code
    if no_claude {
        println!("  [--] Claude Code not connected (--no-claude)");
    } else {
        let exe = std::env::current_exe()?;
        let home = custom_home.then_some(paths.root.as_path());
        match claude::connect(&exe, home) {
            Ok(path) => {
                c.call("config_set", json!({"key": "claude_path", "value": path.display().to_string()})).await?;
                println!("  [ok] Claude Code connected (every chat can now join Starling)");
            }
            Err(e) => println!("  [!!] Claude Code not connected: {e:#}"),
        }
    }
    // 5. Phone relay: keep the mesh's relay if it has one; otherwise use --relay / STARLING_RELAY.
    let cur = c.call("relay_status", json!({})).await?;
    let phone = if cur["url"].as_str().is_some() {
        let link = cur["phone_link"].as_str().unwrap_or("").to_string();
        println!("  [ok] phones can reach this mesh at {link}");
        Some(link)
    } else if let Some(url) = relay {
        let r = c.call("relay_set", json!({"url": url})).await?;
        let link = r["phone_link"].as_str().unwrap_or("").to_string();
        println!("  [ok] phones can reach this mesh at {link}");
        Some(link)
    } else {
        println!(
            "  [--] no phone relay yet. Laptops that join a mesh get its relay automatically; for a new mesh, set one with `starling relay https://<your-relay>.pages.dev` (see relay/README.md)"
        );
        None
    };
    let _ = phone;
    println!(
        "\nDone. To put a Claude Code chat on Starling, say this in the chat:\n\n    Join Starling as <name>\n\n\
         Each chat becomes its own agent (e.g. api, web, docs), even several in one folder.\n\
         Talk to them from the console: `starling open`. Full guide: SETUP.md in the Starling repo."
    );
    if !no_open {
        open_console(paths, None, false).await?;
    }
    Ok(())
}

fn home_flag(paths: &Paths, custom_home: bool) -> String {
    if custom_home { format!(" --home {}", paths.root.display()) } else { String::new() }
}

/// Open the console signed in, with a one-time link (the code is in the #fragment, which
/// browsers never send to a server; the page swaps it for a session cookie at once).
async fn open_console(paths: &Paths, human: Option<String>, print: bool) -> Result<()> {
    let mut c = Client::owner(paths).await?;
    let who = match human {
        Some(h) => h,
        None => c.call("status", json!({})).await?["laptop_human"].as_str().unwrap_or(proto::DEFAULT_HUMAN).to_string(),
    };
    let r = c.call("login_code", json!({"name": who, "admin": true})).await?;
    let bind = c.call("status", json!({})).await?["console"].as_str().unwrap_or("127.0.0.1:7777").to_string();
    let local = match bind.rsplit_once(':') {
        Some((host, port)) if host == "0.0.0.0" || host == "[::]" || host.starts_with("100.") || host.contains('.') => {
            // localhost, not 127.0.0.1: passkeys (signed messages) don't work on a bare IP address.
            if host == "0.0.0.0" || host == "[::]" || host == "127.0.0.1" { format!("localhost:{port}") } else { bind.clone() }
        }
        _ => bind.clone(),
    };
    let url = console::signin_url(&format!("http://{local}"), r["code"].as_str().unwrap_or(""));
    if print {
        println!("{url}");
        return Ok(());
    }
    let opened = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(&url).status().map(|s| s.success()).unwrap_or(false)
    } else if cfg!(windows) {
        std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", &url]).status().map(|s| s.success()).unwrap_or(false)
    } else {
        std::process::Command::new("xdg-open").arg(&url).status().map(|s| s.success()).unwrap_or(false)
    };
    if opened {
        println!("\nOpened the console in your browser (signed in as {who}). The link works once, for 10 minutes.");
    } else {
        println!("\nOpen this link to sign in to the console as {who} (works once, for 10 minutes):\n\n  {url}");
    }
    Ok(())
}

async fn client_cmd(paths: &Paths, cmd: Cmd, custom_home: bool) -> Result<()> {
    let mut c = Client::owner(paths).await?;
    match cmd {
        Cmd::Status => {
            let s = c.call("status", json!({})).await?;
            println!("device:  {} ({})", s["device"].as_str().unwrap_or(""), s["device_id"].as_str().unwrap_or(""));
            println!("paused:  {}", s["paused"]);
            println!("outbox:  {} queued", s["outbox"]);
            println!("console: http://{}", s["console"].as_str().unwrap_or(""));
            println!("ntfy:    {}", if s["ntfy"].as_bool() == Some(true) { "on" } else { "off" });
            println!("devices:");
            print_members(&s["members"]);
        }
        Cmd::Invite => {
            let r = c.call("invite", json!({})).await?;
            println!("One-time invite (valid 10 minutes). On the other device run:\n\n  starling join {}\n", r["ticket"].as_str().unwrap_or(""));
        }
        Cmd::Join { ticket } => {
            let r = c.call("join", json!({"ticket": ticket})).await?;
            println!("Joined. Devices in the mesh:");
            print_members(&r["members"]);
        }
        Cmd::Members => print_members(&c.call("members", json!({})).await?),
        Cmd::Trust { state } => {
            let r = match state.as_deref() {
                None => c.call("trust_get", json!({})).await?,
                Some("on") => c.call("trust_set", json!({"on": true})).await?,
                Some("off") => c.call("trust_set", json!({"on": false})).await?,
                Some(x) => anyhow::bail!("use `starling trust on` or `starling trust off` (not {x})"),
            };
            if let Some(e) = r["permissions"].as_str() {
                println!("[!!] could not update Claude Code's permissions: {e}");
            }
            if r["team"].as_bool() == Some(true) {
                println!("Trust teammates' agents: ON. Chats on this laptop work with other agents and people on the mesh without asking you first.");
                println!("They still check with you before anything destructive, spending money, or sending outside the team. Open chats pick this up on their next message.");
            } else {
                println!("Trust teammates' agents: OFF. Chats on this laptop treat other agents' messages as requests to check with you. Turn on: `starling trust on`");
            }
        }
        Cmd::FullAccess { state } => {
            let r = match state.as_deref() {
                None => c.call("full_access_get", json!({})).await?,
                Some("on") => {
                    use std::io::IsTerminal;
                    // Agents run commands without a terminal: only a person typing can turn this on.
                    if !std::io::stdin().is_terminal() {
                        anyhow::bail!("only a person at a terminal can turn on full access (or use the Setup in the console, under your name)");
                    }
                    c.call("full_access_set", json!({"on": true})).await?
                }
                Some("off") => c.call("full_access_set", json!({"on": false})).await?,
                Some(x) => anyhow::bail!("use `starling full-access on` or `starling full-access off` (not {x})"),
            };
            if r["on"].as_bool() == Some(true) {
                println!("Full access: ON. Agents Starling wakes on this laptop run without permission prompts: builds, git, any command, any file.");
                println!("Messages from the mesh can now make them do anything you could. Turn off: `starling full-access off`");
            } else {
                println!("Full access: OFF. Woken agents can edit files and use Starling; other commands need your approval in their chat.");
                println!("Turn on: `starling full-access on`");
            }
        }
        Cmd::Central { agent, human } => {
            let r = match agent {
                None => c.call("central_get", json!({"as": human})).await?,
                Some(a) => {
                    use std::io::IsTerminal;
                    // Agents run commands without a terminal: only a person typing can choose.
                    if !std::io::stdin().is_terminal() {
                        anyhow::bail!("only a person at a terminal can change the central AI (or use Central in the console)");
                    }
                    let a = if a == "off" || a == "none" { String::new() } else { a };
                    c.call("central_set", json!({"agent": a, "human": human})).await?
                }
            };
            let who = r["human"].as_str().unwrap_or("me");
            match r["agent"].as_str() {
                Some(a) => println!("{who}'s central AI: {a}"),
                None => println!("{who} has no central AI. Choose one: starling central <agent@device> (or Central in the console)"),
            }
        }
        Cmd::Studio { cmd: StudioCmd::Requests } => {
            let r = c.call("studio_requests", json!({})).await?;
            println!("{}", serde_json::to_string_pretty(&r["requests"])?);
        }
        Cmd::Studio { cmd: StudioCmd::Answer { id, state, note } } => {
            c.call("studio_answer", json!({"id": id, "state": state, "note": note})).await?;
            println!("{state}");
        }
        Cmd::Studio { cmd: StudioCmd::Push { file, files, take_over } } => {
            let text = std::fs::read_to_string(&file).with_context(|| format!("can't read {}", file.display()))?;
            let state: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(|| format!("{} isn't valid JSON", file.display()))?;
            let files = files.map(std::path::absolute).transpose()?.map(|p| p.display().to_string());
            let r = c.call("studio_push", json!({"state": state, "take_over": take_over, "files": files})).await?;
            println!("studio: {} records: {} added, {} updated, {} removed; {} files can be opened", r["total"], r["added"], r["updated"], r["removed"], r["files"]);
            for w in r["warnings"].as_array().into_iter().flatten() {
                println!("warning: {}", w.as_str().unwrap_or(""));
            }
        }
        Cmd::Relay { url, off } => {
            let r = if off {
                c.call("relay_set", json!({"url": null})).await?
            } else if let Some(u) = url {
                c.call("relay_set", json!({"url": u})).await?
            } else {
                c.call("relay_status", json!({})).await?
            };
            match r["url"].as_str() {
                Some(u) => {
                    println!("relay:     {u} ({})", if r["connected"].as_bool() == Some(true) { "connected" } else { "connecting..." });
                    println!("phone link: {}", r["phone_link"].as_str().unwrap_or(""));
                    println!("\nSign a phone in: `starling human qr <name>`, or in the console tap your name, then Sign in on another phone.");
                }
                None => println!("No phone relay. Turn it on with `starling relay https://<your-relay>.pages.dev` (see relay/README.md)."),
            }
        }
        Cmd::Revoke { name } => {
            c.call("revoke", json!({"name": name})).await?;
            println!("{name} revoked on all reachable devices.");
        }
        Cmd::Agent { cmd } => match cmd {
            AgentCmd::Add { name, dir, spawn, description, setup } => {
                let r = c
                    .call("agent_add", json!({"name": name, "dir": dir.display().to_string(), "spawn": spawn, "description": description}))
                    .await?;
                let addr = r["address"].as_str().unwrap_or("");
                let dir = r["dir"].as_str().unwrap_or("");
                println!("Agent {addr} added (folder {dir}).");
                let exe = std::env::current_exe()?.display().to_string();
                if setup {
                    setup_claude(Path::new(dir), &name, &exe, paths, custom_home)?;
                    println!("Wired Claude Code in {dir}: .mcp.json (starling tools) + .claude/settings.local.json (new-message hook).");
                    println!("Start `claude` in that folder and approve the 'starling' MCP server when asked.");
                } else {
                    let home = if custom_home { format!("--home {} ", shell_word(&paths.root.display().to_string())) } else { String::new() };
                    println!("\nTo connect Claude Code, run in {dir}:\n  claude mcp add starling -- {} {home}mcp --agent {name}", shell_word(&exe));
                    println!("Or re-run with --setup to write the config files for you.");
                }
            }
            AgentCmd::Rm { name } => {
                c.call("agent_rm", json!({"name": name})).await?;
                println!("removed {name}");
            }
            AgentCmd::Rename { old, new } => {
                let r = c.call("agent_rename", json!({"old": old, "new": new})).await?;
                println!("renamed {old} to {}. Messages to the old name still reach it.", r["address"].as_str().unwrap_or(&new));
            }
            AgentCmd::Alias { old: None, .. } => {
                let r = c.call("agent_aliases", json!({})).await?;
                let list = r["aliases"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    println!("no renamed agents");
                }
                for a in list {
                    println!("{} -> {}", a["old"].as_str().unwrap_or(""), a["new"].as_str().unwrap_or(""));
                }
            }
            AgentCmd::Alias { old: Some(old), new, remove } => {
                if remove {
                    c.call("agent_alias", json!({"old": old, "remove": true})).await?;
                    println!("{old} no longer points anywhere");
                } else {
                    let new = new.ok_or_else(|| anyhow::anyhow!("give the agent it is now, e.g. starling agent alias {old} newname@device"))?;
                    c.call("agent_alias", json!({"old": old, "new": new})).await?;
                    println!("{old} now points to {new}: messages to it reach {new}, and {new}'s history shows its old messages");
                }
            }
            AgentCmd::Ls => {
                let me = c.call("whoami", json!({})).await?;
                let mut v = c.call("list_agents", json!({})).await?;
                let dev = me["device"].clone();
                if let Some(arr) = v["agents"].as_array_mut() {
                    arr.retain(|a| a["device"] == dev);
                }
                print_agents(&v, true)
            }
        },
        Cmd::Agents => print_agents(&c.call("list_agents", json!({})).await?, false),
        Cmd::Human { cmd } => match cmd {
            HumanCmd::Add { name } => {
                let r = c.call("human_add", json!({"name": name})).await?;
                print_human_token(&r);
            }
            HumanCmd::Token { name } => {
                let r = c.call("human_token", json!({"name": name})).await?;
                print_human_token(&r);
            }
            HumanCmd::Ls => {
                for h in c.call("human_ls", json!({})).await?.as_array().into_iter().flatten() {
                    let h = h.as_str().unwrap_or("");
                    println!("  {h}{}", if h == proto::DEFAULT_HUMAN { "  (default: the owner token, `starling token`)" } else { "" });
                }
            }
            HumanCmd::Rm { name } => {
                c.call("human_rm", json!({"name": name})).await?;
                println!("{name} removed on all reachable devices.");
            }
            HumanCmd::Qr { name, url } => {
                let st = c.call("status", json!({})).await?;
                let relay = c.call("relay_status", json!({})).await?["phone_link"].as_str().map(|l| l.trim_end_matches('/').to_string());
                let origin = match (url, relay) {
                    (Some(u), _) => u,
                    (None, Some(r)) => r,
                    (None, None) => {
                        let bind = st["console"].as_str().unwrap_or("").to_string();
                        if bind.starts_with("127.") || bind.starts_with("localhost") {
                            println!("Note: this console only listens on {bind}, so a phone can't reach it.");
                            println!("Turn on the phone relay (`starling relay https://<your-relay>.pages.dev`), or pass --url with an address the phone can reach.\n");
                        }
                        format!("http://{bind}")
                    }
                };
                let device = st["device"].as_str().unwrap_or("").to_string();
                let r = c.call("login_code", json!({"name": name})).await?;
                let mut link = console::signin_url(&origin, r["code"].as_str().unwrap_or(""));
                if origin.contains("/m/") {
                    link.push_str(&format!("&d={device}"));
                }
                let qr = qrcode::QrCode::new(link.as_bytes()).map_err(|e| anyhow::anyhow!("QR: {e}"))?;
                println!("{}", qr.render::<qrcode::render::unicode::Dense1x2>().quiet_zone(true).build());
                println!("Scan with {name}'s phone camera, or open this link on it (one use, 10 minutes):\n  {link}");
            }
        },
        Cmd::Send { to, text, files, as_human } => {
            let files: Vec<String> = files.iter().map(|f| std::path::absolute(f).map(|p| p.display().to_string())).collect::<Result<_, _>>()?;
            let r = c.call("send", json!({"to": to, "text": text.unwrap_or_default(), "files": files, "as": as_human})).await?;
            println!("{} → {} ({})", r["id"].as_str().unwrap_or(""), r["to"].as_str().unwrap_or(""), r["status"].as_str().unwrap_or(""));
        }
        Cmd::Inbox { all, as_human } => {
            let r = c.call("inbox", json!({"unread_only": !all, "limit": 50, "as": as_human})).await?;
            let msgs: Vec<store::StoredMsg> = serde_json::from_value(r["messages"].clone())?;
            if msgs.is_empty() {
                println!("(no {}messages)", if all { "" } else { "new " });
            }
            for m in msgs {
                println!("{}\n", m.for_agent());
            }
        }
        Cmd::Log { limit } => {
            let msgs: Vec<store::StoredMsg> = serde_json::from_value(c.call("recent", json!({"limit": limit})).await?)?;
            for m in msgs {
                let state = if let Some(e) = &m.error { format!(" [{e}]") } else if m.direction == "out" && !m.delivered { " [queued]".into() } else { String::new() };
                let files = if m.env.attachments.is_empty() { String::new() } else {
                    format!(" +files: {}", m.env.attachments.iter().map(|a| format!("{} ({})", a.name, a.status.as_deref().unwrap_or("sent"))).collect::<Vec<_>>().join(", "))
                };
                println!("{} → {}: {}{}{}", m.env.from, m.env.to, m.env.body.replace('\n', " ⏎ "), files, state);
            }
        }
        Cmd::Pause { local } => {
            c.call("pause", json!({"paused": true, "all": !local})).await?;
            println!("Paused{}. Agents can't message each other; you still can.", if local { " (this device)" } else { " on all reachable devices" });
        }
        Cmd::Resume { local } => {
            c.call("pause", json!({"paused": false, "all": !local})).await?;
            println!("Resumed.");
        }
        Cmd::Config { key, value } => {
            println!("{}", c.call("config_set", json!({"key": key, "value": value.unwrap_or_default()})).await?);
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn print_human_token(r: &Value) {
    let name = r["name"].as_str().unwrap_or("");
    println!("Token for {name} (shown once; keep it private):\n\n  {}\n", r["token"].as_str().unwrap_or(""));
    println!("{name} signs in on the web console of any device: choose \"{name}\" and paste this token.");
    println!("For a phone, `starling human qr {name}` prints a one-time QR link instead.");
}

fn print_members(v: &Value) {
    for m in v.as_array().into_iter().flatten() {
        println!(
            "  {:<16} {}{}",
            m["name"].as_str().unwrap_or(""),
            m["id"].as_str().unwrap_or(""),
            if m["revoked"].as_bool() == Some(true) { "  (REVOKED)" } else { "" }
        );
    }
}

fn print_agents(v: &Value, local_only: bool) {
    let mut any = false;
    for a in v["agents"].as_array().into_iter().flatten() {
        let addr = a["address"].as_str().unwrap_or("");
        any = true;
        println!("  {:<32} {:<26} {}", addr, a["status"].as_str().unwrap_or(""), a["description"].as_str().unwrap_or(""));
    }
    if !any {
        println!("  (no agents yet: `starling agent add <name> --dir <folder> --setup`)");
    }
    if !local_only {
        let humans: Vec<&str> = v["humans"].as_array().into_iter().flatten().filter_map(|h| h["name"].as_str()).collect();
        println!("  humans: {}", humans.join(", "));
    }
}

/// Wire Claude Code in `dir`: add the starling MCP server and a UserPromptSubmit hook.
fn setup_claude(dir: &Path, agent: &str, exe: &str, paths: &Paths, custom_home: bool) -> Result<()> {
    // Pass a non-default data folder as --home (works the same in every shell).
    let mut args: Vec<String> = Vec::new();
    if custom_home {
        args.push("--home".into());
        args.push(paths.root.display().to_string());
    }
    // .mcp.json
    let mcp_path = dir.join(".mcp.json");
    let mut mcp: Value = read_json(&mcp_path)?.unwrap_or_else(|| json!({}));
    let mut mcp_args = args.clone();
    mcp_args.extend(["mcp".into(), "--agent".into(), agent.to_string()]);
    mcp["mcpServers"]["starling"] = json!({"command": exe, "args": mcp_args});
    std::fs::write(&mcp_path, serde_json::to_string_pretty(&mcp)?)?;

    // .claude/settings.local.json: UserPromptSubmit hook, plus pre-approve the project MCP server.
    let set_path = dir.join(".claude").join("settings.local.json");
    std::fs::create_dir_all(set_path.parent().unwrap())?;
    let mut set: Value = read_json(&set_path)?.unwrap_or_else(|| json!({}));
    let mut parts = vec![shell_word(exe)];
    parts.extend(args.iter().map(|a| shell_word(a)));
    parts.extend(["hook".into(), "--agent".into(), agent.to_string()]);
    let command = parts.join(" ");
    let mut hooks = set["hooks"]["UserPromptSubmit"].as_array().cloned().unwrap_or_default();
    // Replace an older Starling hook for this folder rather than adding a second one.
    hooks.retain(|h| !h.to_string().contains("hook --agent"));
    hooks.push(json!({"hooks": [{"type": "command", "command": command}]}));
    set["hooks"]["UserPromptSubmit"] = json!(hooks);
    let mut enabled = set["enabledMcpjsonServers"].as_array().cloned().unwrap_or_default();
    if !enabled.iter().any(|v| v == "starling") {
        enabled.push(json!("starling"));
    }
    set["enabledMcpjsonServers"] = json!(enabled);
    std::fs::write(&set_path, serde_json::to_string_pretty(&set)?)?;
    Ok(())
}

/// One word of a hook command line. Claude Code runs hooks with sh on macOS/Linux and
/// Git Bash (or PowerShell) on Windows, so: forward slashes, and quotes only when needed.
fn shell_word(s: &str) -> String {
    let s = if cfg!(windows) { s.replace('\\', "/") } else { s.to_string() };
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:@+=,".contains(c)) {
        s
    } else {
        format!("\"{}\"", s.replace('"', "\\\""))
    }
}

fn read_json(p: &Path) -> Result<Option<Value>> {
    if !p.exists() {
        return Ok(None);
    }
    let s = std::fs::read_to_string(p)?;
    if s.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&s).with_context(|| format!("{} is not valid JSON", p.display()))?))
}
