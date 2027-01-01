//! MCP server over stdio: `starling mcp` (registered once for every Claude Code chat on
//! the laptop), or `starling mcp --agent <name>` (one fixed agent for a folder).
//!
//! A thin shim: each tool call is forwarded to the local daemon with this agent's token.
//! Without --agent, each chat joins as its own agent with the `join` tool. Joining uses the
//! owner token: this process runs as the laptop's user, who owns the mesh on this laptop.

use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::{api::Client, paths::Paths, store::StoredMsg};

/// Which agent this chat is. Fixed with `--agent`; otherwise the chat joins with the
/// `join` tool, or is re-attached automatically when a chat that had joined is resumed.
type Me = Arc<Mutex<Option<String>>>;

pub async fn run(paths: Paths, agent: Option<String>) -> Result<()> {
    let me: Me = Arc::new(Mutex::new(agent.clone()));
    let fixed = agent.is_some();
    let mut kin = None;
    if !fixed {
        // Resumed chat: pick up the agent it was, if any (quietly; the daemon may be down).
        kin = try_attach(&paths, &me).await;
    }
    heartbeat_loop(paths.clone(), me.clone(), fixed);
    let team = match Client::owner(&paths).await {
        Ok(mut c) => c.call("trust_get", json!({})).await.ok().and_then(|v| v["team"].as_bool()).unwrap_or(false),
        Err(_) => false,
    };
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = stdin.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
        let id = req.get("id").cloned();
        let method = req["method"].as_str().unwrap_or("");
        let result: Option<Result<Value, (i64, String)>> = match method {
            "initialize" => Some(Ok(json!({
                "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "starling", "version": env!("CARGO_PKG_VERSION")},
                "instructions": instructions(me.lock().unwrap().clone(), fixed, team, kin.as_ref()),
            }))),
            "ping" => Some(Ok(json!({}))),
            "tools/list" => Some(Ok(json!({"tools": tools()}))),
            "tools/call" => {
                let name = req["params"]["name"].as_str().unwrap_or("").to_string();
                let args = req["params"]["arguments"].clone();
                let out = call_tool(&paths, &me, fixed, &name, args).await;
                Some(Ok(match out {
                    Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
                    Err(e) => json!({"content": [{"type": "text", "text": format!("Error: {e:#}")}], "isError": true}),
                }))
            }
            m if m.starts_with("notifications/") => None,
            _ => Some(Err((-32601, format!("method not found: {method}")))),
        };
        let (Some(id), Some(result)) = (id, result) else { continue };
        let resp = match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err((code, msg)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}}),
        };
        let mut s = resp.to_string();
        s.push('\n');
        stdout.write_all(s.as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(())
}

/// How to write to a person: the console draws this (chartHtml, flowHtml and mdHtml in console.html).
const FORMAT: &str = "What you write to a person is shown formatted (Markdown: headings, bold, lists, quotes, links, code, tables). \
    Keep short answers plain; use a table to compare several things, and a graph when the shape of the numbers matters. \
    A graph is a fenced block marked chart, one `name: value` per line: `type: bar` (or line, pie), optional `title:` and `unit:`, then either \
    `Label: 12` lines, or `x: Mon, Tue, Wed` followed by one line per series such as `Views: 3, 5, 9` (plain numbers, no thousands separators, \
    - for a missing one). A diagram is a fenced block marked flow with lines such as `Script > Voice > Edit`; add (done), (working), (blocked) \
    or (next) after a name to show its state.";

fn instructions(agent: Option<String>, fixed: bool, team: bool, kin: Option<&Kin>) -> String {
    let who = match (&agent, fixed) {
        (Some(a), _) => format!("This chat is the agent '{a}' in the user's Starling mesh."),
        (None, _) if kin.is_some() => kin.map(kin_text).unwrap_or_default(),
        (None, _) => "This chat is not on the user's Starling mesh yet. When the user asks you to join or connect to Starling \
            (e.g. \"join Starling as api\"), call the join tool with that name (or a short lowercase name for this chat's \
            job if they gave none) and a one-line description. Each chat joins as its own agent, even several in one folder. \
            Don't join unless asked."
            .to_string(),
    };
    format!(
        "{who} Starling is a private network connecting AI agents on the user's laptops and the humans who run them. \
         Use list_agents to see who exists, send to message any agent (agent@device) or a human by name (e.g. yash, madhvan; \
         `me` reaches whichever human is around), inbox to read messages, wait_for_message to listen. New messages also \
         appear in this chat automatically. When you start or finish a piece of work, call set_activity with one short line \
         so the humans can see what you are doing. {FORMAT} {}",
        crate::proto::notice(team)
    )
}

/// The Claude Code process this process runs under, and the processes in between
/// (parent first, up to and including the first one named "claude"). The MCP server and
/// the hooks of one chat share that Claude Code process, which ties them together. Empty
/// if no Claude Code process is found, so unrelated processes are never linked.
/// Is the Claude Code process running this hook a one-shot headless run (`claude -p`)?
/// Interactive chats (terminal, Claude app, VS Code) never pass -p; the apps keep a
/// long-lived process with `--input-format stream-json` instead.
pub fn claude_is_one_shot() -> bool {
    #[cfg(unix)]
    {
        let Some(&pid) = claude_ancestors().last() else { return false };
        let Ok(out) = std::process::Command::new("ps").args(["-o", "args=", "-p", &pid.to_string()]).output() else {
            return false;
        };
        let args = String::from_utf8_lossy(&out.stdout);
        let words: Vec<&str> = args.split_whitespace().collect();
        let print = words.iter().any(|w| *w == "-p" || *w == "--print");
        let streaming = words.iter().any(|w| w.starts_with("--input-format"));
        print && !streaming
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn claude_ancestors() -> Vec<u32> {
    #[cfg(unix)]
    {
        let Ok(out) = std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid=,comm="]).output() else { return vec![] };
        let map: std::collections::HashMap<u32, (u32, String)> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let pid = it.next()?.parse().ok()?;
                let ppid = it.next()?.parse().ok()?;
                let comm: Vec<&str> = it.collect();
                Some((pid, (ppid, comm.join(" "))))
            })
            .collect();
        let mut v = Vec::new();
        let mut p = std::process::id();
        while let Some((pp, _)) = map.get(&p) {
            let pp = *pp;
            if pp <= 1 || v.len() >= 6 {
                break;
            }
            v.push(pp);
            let name = map.get(&pp).map(|x| x.1.rsplit('/').next().unwrap_or("").to_lowercase()).unwrap_or_default();
            if name.starts_with("claude") || name == "node" {
                return v;
            }
            p = pp;
        }
        vec![]
    }
    #[cfg(not(unix))]
    {
        vec![]
    }
}

/// The Claude Code session id, when Claude Code passes it to child processes.
pub fn env_session() -> Option<String> {
    std::env::var("CLAUDE_CODE_SESSION_ID").ok().filter(|s| !s.is_empty())
}

/// How this chat relates to an agent it isn't attached to.
#[derive(Clone)]
enum Kin {
    /// This chat is a copy (fork) of the agent's chat.
    Fork(String),
    /// This chat was the agent, which then moved to another chat.
    Left(String),
}

fn kin_text(k: &Kin) -> String {
    match k {
        Kin::Fork(f) => format!(
            "This chat is a copy (fork) of the chat that is the Starling agent '{f}' and isn't on Starling itself. If the user wants to \
             carry on as '{f}' here, call join with name '{f}': the agent moves to this chat and the old chat stops getting its messages."
        ),
        Kin::Left(f) => format!(
            "This chat used to be the Starling agent '{f}', but '{f}' moved to another chat, so this one no longer speaks for it. If the \
             user wants '{f}' back here, call join with name '{f}' and move=true; to be a different agent, join with a new name."
        ),
    }
}

/// Attach this chat to its agent if it has one. Otherwise, the agent this chat was forked
/// from or used to be, if any.
async fn try_attach(paths: &Paths, me: &Me) -> Option<Kin> {
    if me.lock().unwrap().is_some() {
        return None;
    }
    let mut c = Client::owner(paths).await.ok()?;
    let r = c.call("session_resolve", json!({"pids": claude_ancestors(), "session": env_session(),
                                             "config_dir": std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default()})).await.ok()?;
    if let Some(a) = r["agent"].as_str()
        && paths.agent_token(a).exists()
    {
        *me.lock().unwrap() = Some(a.to_string());
        return None;
    }
    if let Some(a) = r["left"].as_str() {
        return Some(Kin::Left(a.to_string()));
    }
    r["fork_of"].as_str().map(|a| Kin::Fork(a.to_string()))
}

/// The agent moved to another chat since this one attached: detach (true).
async fn check_moved(paths: &Paths, me: &Me, agent: &str) -> bool {
    let Ok(mut c) = Client::agent(paths, agent).await else { return false };
    let moved = c
        .call("whoami", json!({"session": env_session(), "pids": claude_ancestors()}))
        .await
        .ok()
        .and_then(|r| r["moved"].as_bool())
        .unwrap_or(false);
    if moved {
        *me.lock().unwrap() = None;
    }
    moved
}

/// While a chat is attached, tell the daemon every 30 s that it's open.
fn heartbeat_loop(paths: Paths, me: Me, fixed: bool) {
    tokio::spawn(async move {
        let pids = claude_ancestors();
        loop {
            if !fixed {
                try_attach(&paths, &me).await;
            }
            let agent = me.lock().unwrap().clone();
            if let Some(a) = agent
                && let Ok(mut c) = Client::agent(&paths, &a).await
            {
                // The agent moved to another chat: this one stops speaking for it.
                let r = c.call("heartbeat", json!({"pids": pids, "session": env_session()})).await;
                if !fixed && r.ok().and_then(|r| r["moved"].as_bool()) == Some(true) {
                    *me.lock().unwrap() = None;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
}

fn tools() -> Value {
    json!([
        {"name": "join", "description": "Join the user's Starling mesh as your own agent (only when the user asks). Each chat is a separate agent, even several in one folder. Joining with an existing agent's name attaches this chat to that agent: from a fork of its chat, or with move=true, the agent moves here (its messages and wake-ups follow; the old chat is detached).",
         "inputSchema": {"type": "object", "properties": {
            "name": {"type": "string", "description": "Short lowercase name, letters/digits/-/_ (e.g. api, web, docs-writer)"},
            "description": {"type": "string", "description": "One line: what this agent works on"},
            "move": {"type": "boolean", "description": "Move this agent here from another open chat (e.g. the user started a new chat to carry on). A fork of the agent's chat moves without it."}},
          "required": ["name"]}},
        {"name": "rename", "description": "Rename this Starling agent (only when the user asks). Keeps everything: this chat, its wake-ups, and its message history. Messages sent to the old name still reach you, on every laptop. Use this, never join-a-new-name-and-leave, which loses the history.",
         "inputSchema": {"type": "object", "properties": {"name": {"type": "string", "description": "The new name: letters, digits, - and _"}}, "required": ["name"]}},
        {"name": "leave", "description": "Detach this chat from its Starling agent. With remove=true the agent is deleted from the mesh (to rename it, use rename instead).",
         "inputSchema": {"type": "object", "properties": {"remove": {"type": "boolean", "default": false}}}},
        {"name": "whoami", "description": "Your Starling address, device, and whether the mesh is paused.",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "list_agents", "description": "List every agent on every device in the mesh (address, status, description, activity), plus the humans (send to them by name).",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "send", "description": "Send a message to an agent (agent@device) or to a human by name (e.g. yash, madhvan, or me for whoever is around). To answer a human, reply to the exact from address of their message. Optionally attach files by absolute path: any size, transferred peer-to-peer. Use reply_to with the id of the message you are answering.",
         "inputSchema": {"type": "object", "properties": {
            "to": {"type": "string", "description": "agent@device, or a human's name (yash, madhvan, me)"},
            "text": {"type": "string", "description": "Message text (max 64 KB; send bigger content as a file)"},
            "files": {"type": "array", "items": {"type": "string"}, "description": "Absolute paths of files to send"},
            "reply_to": {"type": "string", "description": "Id of the message you are replying to"},
            "forward": {"type": "string", "description": "Pass on a signed message (its id): the receiver's laptop checks the signature again and sees it as that person's own words"},
            "needs_you": {"type": "boolean", "description": "Only for messages to a human. Prefer the ask tool, which gives them a card they can answer in one tap; use this only for a quick free-form question."}},
          "required": ["to"]}},
        {"name": "ask", "description": "Ask a person (yash, madhvan...) for something: it becomes a card in their Needs you list, which they answer right there. One ask per card: split several questions into several asks. Keep the title to one line and put the detail in context; they won't scroll back through chat, so the card must stand on its own. Their answer comes back as a message replying to your ask, with their own words and a [starling-decision] block (id, area, topic, decision, choice, verdict, by, at, words). They can also ask you about it from the card: that arrives as a message, and your reply to it shows in their card. Look up asks and answers with asks.",
         "inputSchema": {"type": "object", "properties": {
            "to": {"type": "string", "description": "The person's name: yash, madhvan..."},
            "kind": {"type": "string", "enum": ["review", "pick", "approve", "do", "info", "confirm", "report"], "description": "review: look at or listen to something (attach it), then yes / change / no. pick: choose one of the options. approve: yes or no to posting, publishing, spending, accepting terms, deleting (never has a default). do: something only they can do (give steps). info: you need a fact, link, name or file. confirm: you'll go ahead unless they stop you (needs default + deadline). report: for their information, no answer needed."},
            "title": {"type": "string", "description": "One line: what you need from them."},
            "subject": {"type": "string", "description": "The exact thing a yes covers: file names with sha256, or a version (e.g. \"app 1.0.3, sha256 ab12...\"). Shown on the card and carried in the answer's block."},
            "why": {"type": "string", "description": "What their answer unblocks, and who is waiting on it."},
            "options": {"type": "array", "description": "For pick (and optionally review/approve): the choices. Each: {id (short, e.g. A), label, file (name of one of the attached files, shown with a player), note}. Plain strings work too.", "items": {}},
            "recommend": {"type": "string", "description": "What you recommend, and in a few words why."},
            "default": {"type": "string", "description": "What happens if they don't answer by the deadline. Needs deadline. Never for approve."},
            "deadline": {"type": "string", "description": "When the default applies: \"in 2h\", \"in 1d\", or an ISO time like 2026-12-28T13:00:00+05:30."},
            "cost": {"type": "string", "description": "Money, credits or hours it costs, if any."},
            "tried": {"type": "string", "description": "What was tried and the numbers, briefly."},
            "steps": {"type": "array", "items": {"type": "string"}, "description": "For do: the exact steps, and how long it takes."},
            "related": {"type": "array", "items": {"type": "string"}, "description": "Related decision or ask ids."},
            "acts": {"type": "array", "items": {"type": "string"}, "description": "Other agents (agent@device) that act on the answer: each gets a copy of their answer."},
            "area": {"type": "string", "description": "video, channels, store, tdr, dasch, knomi, accounts, ops, redraw, starling or other."},
            "topic": {"type": "string", "description": "A short topic for decision logs."},
            "id": {"type": "string", "description": "Your own id for it, e.g. a decision id D-20261227-14 (else the message id is used)."},
            "context": {"type": "string", "description": "The background, behind a Context button on the card: the goal, what changed since last time, details. Plain text."},
            "files": {"type": "array", "items": {"type": "string"}, "description": "Absolute paths of files to show in the card (audio, video, pictures, documents)."},
            "reply_to": {"type": "string", "description": "The message this follows up, if any."}},
          "required": ["to", "kind", "title"]}},
        {"name": "ask_close", "description": "Close one of your own open asks, so it leaves the person's Needs you list. Either they answered it in a plain message instead of on the card: give answered_by (that message's id) and, for a pick, choice. Or it no longer applies: leave answered_by out and say why in note. The person is told. An approval can't be closed as answered, only withdrawn.",
         "inputSchema": {"type": "object", "properties": {
            "id": {"type": "string", "description": "The ask's message id, or your own id for it"},
            "answered_by": {"type": "string", "description": "The id of the person's message that answers it. Their words are copied from it."},
            "choice": {"type": "string", "description": "The option they chose (its id), for a pick"},
            "note": {"type": "string", "description": "Why it's withdrawn"}},
          "required": ["id"]}},
        {"name": "asks", "description": "Look up asks to people and their answers: open ones, yours, by id (message id or your D- id), or by words. Each shows its state (open, answered, default applied, closed), the answer (decision, choice, verdict, their exact words, when) and questions they asked about it.",
         "inputSchema": {"type": "object", "properties": {
            "open": {"type": "boolean", "description": "Only unanswered ones"},
            "from": {"type": "string", "description": "Only from this agent (agent@device, or me for yours)"},
            "to": {"type": "string", "description": "Only to this person (yash...)"},
            "id": {"type": "string"},
            "query": {"type": "string", "description": "Words to look for"},
            "limit": {"type": "integer", "default": 30}}}},
        {"name": "inbox", "description": "Read your messages (unread by default; marks them read). Files sent to you show their local path once downloaded.",
         "inputSchema": {"type": "object", "properties": {
            "unread_only": {"type": "boolean", "default": true},
            "limit": {"type": "integer", "default": 20}}}},
        {"name": "wait_for_message", "description": "Block until a message arrives for you (or timeout). Use this to listen for work from other agents or the human.",
         "inputSchema": {"type": "object", "properties": {
            "timeout_s": {"type": "integer", "default": 300, "description": "Max seconds to wait (up to 3600)"}}}},
        {"name": "describe_self", "description": "Set the short description other agents see for you in list_agents (e.g. 'backend API agent for repo X').",
         "inputSchema": {"type": "object", "properties": {"description": {"type": "string"}}, "required": ["description"]}},
        {"name": "set_activity", "description": "Tell the humans what you are doing right now, in one short line (e.g. 'Running the test suite for the pagination change'). Shown next to your name in the console. Set it to '' when idle.",
         "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}},
        {"name": "end_thread", "description": "End a conversation with another agent when it's finished (instead of sending 'no reply needed' or thanks). Later replies in it are delivered to your inbox but don't wake you, your automatic final answer isn't sent, and the other agent gets a short closing note that doesn't wake them. A human's message, or a new conversation, still reaches you as usual.",
         "inputSchema": {"type": "object", "properties": {
            "reply_to": {"type": "string", "description": "Id of the last message in the conversation"},
            "note": {"type": "string", "description": "Optional short closing note for the other agent"}},
          "required": ["reply_to"]}},
        {"name": "history", "description": "Read-only, for a human's central AI only: past Starling messages, oldest first. Filter by who took part: with (one agent@device or human name) or between (two of them). Page back with before (a message id or unix ms). Bodies over 1500 characters are cut: read_message shows all of it.",
         "inputSchema": {"type": "object", "properties": {
            "with": {"type": "string"}, "between": {"type": "array", "items": {"type": "string"}},
            "before": {"type": "string", "description": "Message id (or unix ms): show messages older than it"},
            "limit": {"type": "integer", "default": 30, "description": "Up to 200"}}}},
        {"name": "search_history", "description": "Read-only, for a human's central AI only: search past Starling messages for text (newest matches, shown oldest first). Takes the same with/between/before filters as history.",
         "inputSchema": {"type": "object", "properties": {
            "query": {"type": "string"}, "with": {"type": "string"}, "between": {"type": "array", "items": {"type": "string"}},
            "before": {"type": "string"}, "limit": {"type": "integer", "default": 30}},
          "required": ["query"]}},
        {"name": "read_message", "description": "Read-only, for a human's central AI only: one past message in full, by id.",
         "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}},
        {"name": "queue_list", "description": "The team's work queue, in priority order: each task's id, title, details, priority (urgent, high, normal, low), status (queued, started, working, blocked, done, cancelled), the agent it's assigned to and the latest note. Look here before adding work, so nothing is in it twice.",
         "inputSchema": {"type": "object", "properties": {
            "assignee": {"type": "string", "description": "Only this agent's (agent@device; me for yours; none for unassigned)"},
            "status": {"type": "string", "description": "Only this status; all also shows the last 7 days' finished ones. Default: everything unfinished."},
            "area": {"type": "string"}}}},
        {"name": "queue_add", "description": "Put a piece of work in the team's queue, for you or another agent to do later. The humans see it, set its priority and start it. One task per piece of work, with enough in details for an agent that knows nothing about it.",
         "inputSchema": {"type": "object", "properties": {
            "title": {"type": "string", "description": "One line: the work"},
            "details": {"type": "string", "description": "What to do, where the files are, and what done looks like"},
            "priority": {"type": "string", "enum": ["urgent", "high", "normal", "low"], "default": "normal"},
            "assignee": {"type": "string", "description": "The agent it suits (agent@device, or me). It isn't told until the task is started."},
            "area": {"type": "string", "description": "video, channels, store, knomi, starling..."},
            "project_id": {"type": "string", "description": "The studio project it belongs to, if any (its id)"}, "stage_id": {"type": "string", "description": "The step of that project"}},
          "required": ["title"]}},
        {"name": "queue_update", "description": "Keep a queue task up to date. When you're given a task: status working as you begin, then done (or blocked, saying what you need), with a one-line note. Set working on an unassigned task to take it yourself. A priority a human set can't be changed.",
         "inputSchema": {"type": "object", "properties": {
            "id": {"type": "string"},
            "status": {"type": "string", "enum": ["queued", "working", "blocked", "done", "cancelled"]},
            "note": {"type": "string", "description": "One line: where it stands, or the result"},
            "priority": {"type": "string", "enum": ["urgent", "high", "normal", "low"]},
            "assignee": {"type": "string"}, "title": {"type": "string"}, "details": {"type": "string"}, "area": {"type": "string"},
            "project_id": {"type": "string", "description": "The studio project it belongs to, if any (its id)"}, "stage_id": {"type": "string", "description": "The step of that project"}},
          "required": ["id"]}},
        {"name": "chat_groups", "description": "How a person has arranged the agents' chats in their Starling list: groups (name, color, chats) under (a chat and the one it sits under, like a helper under its lead) and order (their own order; chats not in it come after, by name).",
         "inputSchema": {"type": "object", "properties": {"human": {"type": "string", "description": "Whose list (default: this laptop's person)"}}}},
        {"name": "chat_groups_edit", "description": "Arrange a person's list of chats: make, rename or color groups, move chats into them, put chats under a parent chat, and put chats in order. Merged into what is there: send only the changes. Do it when they ask, or to put your own helpers under you; don't rearrange what they made themselves unless they asked.",
         "inputSchema": {"type": "object", "properties": {
            "human": {"type": "string", "description": "Whose list (default: this laptop's person)"},
            "groups": {"type": "array", "items": {"type": "object"}, "description": "[{name, color, add: [agent@device], remove: [agent@device]}]. A name that doesn't exist yet makes a new group. To rename one, give its id and the new name. color: blue, teal, green, yellow, orange, red, pink, purple, or any #rrggbb. A chat is in one group at most."},
            "under": {"type": "object", "description": "{child chat: parent chat}, both agent@device or me. \"\" as the parent takes it out again. A chat under another is shown in that one's group."},
            "order": {"type": "array", "items": {"type": "string"}, "description": "Chats (agent@device), first to last. They go first, within their group or parent; the rest keep their order."},
            "remove_groups": {"type": "array", "items": {"type": "string"}, "description": "Ids or names of groups to delete. Their chats stay."}}}},
        {"name": "studio_read", "description": "The team's studios (maps of departments, teams, agents and projects with their steps). Without studio: each one's id, name, the agents a person chose to change it, and whether you can. With studio: everything in it.",
         "inputSchema": {"type": "object", "properties": {"studio": {"type": "string", "description": "A studio's id (main is the one fed from a laptop's file)"}}}},
        {"name": "studio_edit", "description": "Change a studio kept in Starling (any but main), if a person chose you for it. Everything is merged by id: send only what is new or changed. Start with departments and teams, then projects with their steps. Agents with an address show their live status by themselves. Keep steps current as the work moves: their start and end times are filled in.",
         "inputSchema": {"type": "object", "properties": {
            "studio": {"type": "string", "description": "The studio's id, from studio_read"},
            "put": {"type": "object", "description": "Any of: departments [{id, name, color, order}], teams [{id, dept_id, name, lead, edges_to: [team ids it hands work to], order}], agents [{id, name, address (agent@device), team_id, device_id, project_id, stage_id}], devices [{id, name}], project_types [{id, name}], projects [{id, title, type, owner, status: active|paused|done|cancelled, waiting_on: [{who, what}], stages: [{id, name, team_id, state: next|active|blocked|done|skipped, after: [step ids], note}]}]. Ids are short, with dashes."},
            "remove": {"type": "array", "items": {"type": "string"}, "description": "What to take out: team/<id>, project/<id>, agent/<id>, stage/<project>/<step>..."}},
          "required": ["studio"]}},
        {"name": "studio_request", "description": "Ask for a change to the main Studio map (projects, their steps and files). The map is kept by one agent, so your change is sent to it as a request and shows up once it is applied, or is refused with a reason. project_add: a new, separate piece of work. project_update: change a project's fields. stage: move or change a step. file: list a file a step used or made. history and bring_back are for people and the studio's own agent.",
         "inputSchema": {"type": "object", "properties": {
            "action": {"type": "string", "enum": ["project_add", "project_update", "stage", "file", "history", "bring_back"]},
            "project_id": {"type": "string", "description": "The project's id (for project_add, the new id: short, with dashes)"},
            "stage_id": {"type": "string", "description": "The step's id (for stage; for file, the step it belongs to)"},
            "set": {"type": "object", "description": "The fields to change. stage: {state: next|active|blocked|done|skipped, note, name}. file: {id, label, path (inside the studio's folder on its laptop) or note (where it is), as: input|output}. project_add: {title, type, stages...}."},
            "note": {"type": "string", "description": "Why, in one line"},
            "msg_id": {"type": "string", "description": "The Starling message this comes from, if any"}},
          "required": ["action", "project_id"]}},
        {"name": "queue_start", "description": "Start a queue task: gives it to its agent (or the assignee you name) with a message that wakes it. Only start work you'd be right to hand to that agent now; otherwise leave it for the humans to start.",
         "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}, "assignee": {"type": "string", "description": "agent@device, or me"}}, "required": ["id"]}},
        {"name": "mind_search", "description": "Search Starling Mind, the humans' library of saved reels, shorts, posts, links and files: each card has an AI description, key points, mentions, tags, the projects it's useful for, a verdict and attached resources. Rough descriptions work (e.g. 'that reel about a Blender tool for agents'); `match` shows the phrase that matched. No query: newest first. Filters: useful_for (a project: video-pipeline, tdr, dasch, knomi, reel-club, starling), tag, source (instagram, youtube, x, web, file, text), status (new = nobody has read it yet, reading, ready, failed).",
         "inputSchema": {"type": "object", "properties": {
            "query": {"type": "string"}, "useful_for": {"type": "string"}, "tag": {"type": "string"},
            "source": {"type": "string"}, "status": {"type": "string"}, "limit": {"type": "integer", "default": 20}}}},
        {"name": "mind_get", "description": "One Starling Mind card in full: description, key points, mentions, tags, caption, transcript and resources (with their text).",
         "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}},
        {"name": "mind_add", "description": "Save something to Starling Mind: a link (url), or text. If the link is saved already, returns that card (and adds your note). Then read it and fill the card in with mind_update.",
         "inputSchema": {"type": "object", "properties": {
            "url": {"type": "string"}, "text": {"type": "string", "description": "Text to keep (if there's no link), or the post's caption"},
            "title": {"type": "string"}, "note": {"type": "string", "description": "Why it was saved (the human's words)"},
            "tags": {"type": "array", "items": {"type": "string"}}, "useful_for": {"type": "array", "items": {"type": "string"}}}}},
        {"name": "mind_update", "description": "Fill in or correct a Starling Mind card. Only the fields you give change. When you've read the post: title, author, summary (what it is and why it matters, a few sentences), key_points, mentions (tools, products, people, sites), tags (lowercase), useful_for (which of our projects: video-pipeline, tdr, dasch, knomi, reel-club, starling), verdict (one line: good for what, or 'not for us'), caption, transcript, thumbnail (https link or a file path on this laptop), then status=ready. If you couldn't read it: status=failed with error.",
         "inputSchema": {"type": "object", "properties": {
            "id": {"type": "string"}, "title": {"type": "string"}, "author": {"type": "string"}, "summary": {"type": "string"},
            "key_points": {"type": "array", "items": {"type": "string"}}, "mentions": {"type": "array", "items": {"type": "string"}},
            "tags": {"type": "array", "items": {"type": "string"}}, "useful_for": {"type": "array", "items": {"type": "string"}},
            "verdict": {"type": "string"}, "caption": {"type": "string"}, "transcript": {"type": "string"}, "thumbnail": {"type": "string"},
            "note": {"type": "string"}, "url": {"type": "string"},
            "status": {"type": "string", "enum": ["new", "reading", "ready", "failed"]}, "error": {"type": "string"}},
          "required": ["id"]}},
        {"name": "mind_attach", "description": "Attach a resource a Starling Mind card points to: the skill file, prompt, repo or link the post offers (kind: file, prompt, skill, link, repo, note). Give text (a prompt or skill), url (a link or repo), or file (an absolute path on this laptop: it's copied into Mind).",
         "inputSchema": {"type": "object", "properties": {
            "id": {"type": "string"}, "kind": {"type": "string", "enum": ["file", "prompt", "skill", "link", "repo", "note"]},
            "title": {"type": "string"}, "text": {"type": "string"}, "url": {"type": "string"}, "file": {"type": "string"}},
          "required": ["id", "kind"]}},
        {"name": "message_status", "description": "Check a message you sent: delivered, queued, error; for received ones, file download status.",
         "inputSchema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}}
    ])
}

async fn call_tool(paths: &Paths, me: &Me, fixed: bool, name: &str, args: Value) -> Result<String> {
    if name == "join" {
        if fixed {
            bail!("this chat is fixed to agent {:?} by its folder's .mcp.json", me.lock().unwrap().clone().unwrap_or_default());
        }
        let agent_name = args["name"].as_str().ok_or_else(|| anyhow!("give a name"))?;
        let dir = std::env::var("CLAUDE_PROJECT_DIR").ok().filter(|d| !d.is_empty()).map(std::path::PathBuf::from)
            .unwrap_or(std::env::current_dir()?);
        let mut c = Client::owner(paths).await?;
        let r = c
            .call("session_join", json!({
                "name": agent_name, "dir": dir.display().to_string(),
                "description": args["description"].as_str().unwrap_or(""),
                "session": env_session(), "pids": claude_ancestors(),
                "move": args["move"].as_bool().unwrap_or(false),
            }))
            .await?;
        let n = r["name"].as_str().unwrap_or(agent_name).to_string();
        *me.lock().unwrap() = Some(n.clone());
        let mut ac = Client::agent(paths, &n).await?;
        let _ = ac.call("heartbeat", json!({"pids": claude_ancestors()})).await;
        let unread = ac.call("inbox", json!({"unread_only": true, "mark_read": false, "limit": 1})).await.ok();
        let waiting = unread.and_then(|u| u["unread_left"].as_i64()).unwrap_or(0);
        let mut catch_up = String::new();
        if let Some(cu) = r.get("catch_up").filter(|v| !v.is_null()) {
            let act = cu["activity"].as_str().unwrap_or("");
            if !act.is_empty() {
                catch_up.push_str(&format!("\nWhat it was doing: {act}"));
            }
            let plan: Vec<&str> = cu["plan"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
            if !plan.is_empty() {
                catch_up.push_str(&format!("\nIts plan in the other chat:\n  {}", plan.join("\n  ")));
            }
            let recent: Vec<&str> = cu["recent_messages"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
            if !recent.is_empty() {
                catch_up.push_str(&format!("\nIts latest Starling messages (oldest first):\n  {}", recent.join("\n  ")));
            }
        }
        return Ok(format!(
            "{} You are {} (folder {}). Humans and agents can now message you; new messages appear in this chat on their own. \
             Tell the user they can talk to you from the Starling console.{}{}",
            if r["created"].as_bool() == Some(true) {
                "Joined Starling as a new agent."
            } else if r["moved"].as_bool() == Some(true) {
                "Moved your Starling agent to this chat: the other chat no longer gets its messages, and wake-ups now resume this chat."
            } else {
                "Re-attached to your existing Starling agent."
            },
            r["address"].as_str().unwrap_or(""),
            r["dir"].as_str().unwrap_or(""),
            if waiting > 0 { format!(" You have {waiting} unread message(s): call inbox.") } else { String::new() },
            catch_up
        ));
    }
    // Renamed from outside (starling agent rename): attach again under the new name.
    let stale = me.lock().unwrap().clone().filter(|a| !fixed && !paths.agent_token(a).exists());
    if stale.is_some() {
        *me.lock().unwrap() = None;
    }
    let kin = if fixed { None } else { try_attach(paths, me).await };
    let agent = me.lock().unwrap().clone();
    if let Some(a) = &agent
        && !fixed
        && check_moved(paths, me, a).await
    {
        bail!("{}", kin_text(&Kin::Left(a.clone())));
    }
    let Some(agent) = agent else {
        if name == "list_agents" {
            return Ok(pretty(&Client::owner(paths).await?.call("list_agents", json!({})).await?));
        }
        if let Some(k) = kin {
            bail!("{}", kin_text(&k));
        }
        bail!("this chat hasn't joined Starling yet: call join first (only if the user wants this chat on Starling)");
    };
    let mut c = Client::agent(paths, &agent).await?;
    Ok(match name {
        "leave" => {
            let r = c.call("leave", args).await?;
            if !fixed {
                *me.lock().unwrap() = None;
            }
            pretty(&r)
        }
        "rename" => {
            if fixed {
                bail!("this chat is fixed to agent {agent:?} by its folder's .mcp.json: rename it there (and with starling agent rename)");
            }
            let r = c.call("rename", args).await?;
            if let Some(n) = r["name"].as_str() {
                *me.lock().unwrap() = Some(n.to_string());
            }
            pretty(&r)
        }
        "whoami" => pretty(&c.call("whoami", json!({})).await?),
        "list_agents" => pretty(&c.call("list_agents", json!({})).await?),
        "send" => pretty(&c.call("send", args).await?),
        "ask" | "asks" | "ask_close" | "queue_list" | "queue_add" | "queue_update" | "queue_start" | "studio_request" | "studio_read" | "studio_edit" | "chat_groups" | "chat_groups_edit" => pretty(&c.call(name, args).await?),
        "end_thread" => pretty(&c.call("end_thread", args).await?),
        "history" | "search_history" | "read_message" => pretty(&c.call(name, args).await?),
        "describe_self" => pretty(&c.call("describe_self", args).await?),
        "set_activity" => pretty(&c.call("set_activity", args).await?),
        "message_status" => pretty(&c.call("message", args).await?),
        "mind_search" | "mind_get" | "mind_add" | "mind_update" | "mind_attach" => pretty(&c.call(name, args).await?),
        "inbox" => render_msgs(&c.call("inbox", args).await?, "No unread messages."),
        "wait_for_message" => render_msgs(&c.call("wait", args).await?, "No message arrived before the timeout."),
        other => bail!("unknown tool {other}"),
    })
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

fn render_msgs(v: &Value, empty: &str) -> String {
    let msgs: Vec<StoredMsg> = serde_json::from_value(v["messages"].clone()).unwrap_or_default();
    if msgs.is_empty() {
        return empty.to_string();
    }
    let mut s: String = msgs.iter().map(|m| m.for_agent()).collect::<Vec<_>>().join("\n\n");
    if let Some(n) = v.get("unread_left").and_then(|n| n.as_i64())
        && n > 0
    {
        s.push_str(&format!("\n\n({n} more unread: call inbox again)"));
    }
    s
}
