//! What an agent is doing right now, read from its Claude Code transcript
//! (`~/.claude/projects/<project>/<session>.jsonl`, plus `<session>/subagents/`).
//!
//! Only what the agent did is kept: what it said, thought and ran, files it touched, its plan,
//! subagents and background commands. Tool output is never included, and anything that looks
//! like a secret (tokens, keys, passwords) is replaced with [hidden] before it leaves this file.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How much of the end of a transcript to read (transcripts grow to many MB).
const TAIL_BYTES: u64 = 1_500_000;
const MAX_EVENTS: usize = 80;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Event {
    /// Unix ms.
    pub t: i64,
    /// prompt | say | think | run | read | edit | search | web | image | agent | plan | message | tool
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub err: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Step {
    pub text: String,
    /// pending | in_progress | completed
    pub status: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct FileTouch {
    pub path: String,
    /// edit | write | read | image
    pub how: String,
    pub t: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Sub {
    pub description: String,
    pub kind: String,
    pub running: bool,
    pub t: i64,
    /// Its latest step, when there is one.
    #[serde(default)]
    pub last: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Background {
    pub text: String,
    pub detail: String,
    pub t: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Snapshot {
    pub agent: String,
    /// Last change to the transcript (unix ms); 0 = no transcript found.
    pub updated: i64,
    /// The transcript changed in the last few seconds.
    pub busy: bool,
    pub plan: Vec<Step>,
    pub subagents: Vec<Sub>,
    pub background: Vec<Background>,
    pub files: Vec<FileTouch>,
    pub events: Vec<Event>,
}

/// The transcript of a Claude Code session, wherever its project folder is.
pub fn find_transcript(session: &str) -> Option<PathBuf> {
    if session.is_empty() || session.contains('/') || session.contains("..") {
        return None;
    }
    let root = home()?.join(".claude").join("projects");
    for e in std::fs::read_dir(&root).ok()?.flatten() {
        let p = e.path().join(format!("{session}.jsonl"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// The chats this chat was copied from: a forked chat's transcript starts with the parent's
/// history, still marked with the parent's session id.
pub fn parent_sessions(session: &str) -> Vec<String> {
    let Some(p) = find_transcript(session) else { return vec![] };
    let Ok(f) = std::fs::File::open(&p) else { return vec![] };
    let mut buf = Vec::new();
    if f.take(400_000).read_to_end(&mut buf).is_err() {
        return vec![];
    }
    let s = String::from_utf8_lossy(&buf);
    let mut out: Vec<String> = Vec::new();
    for part in s.split("\"sessionId\":\"").skip(1) {
        let id: String = part.chars().take_while(|c| c.is_ascii_hexdigit() || *c == '-').collect();
        if id.len() == 36 && id != session && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The last `max` bytes of a file as whole lines.
fn tail_lines(p: &Path, max: u64) -> Vec<String> {
    let Ok(mut f) = std::fs::File::open(p) else { return vec![] };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return vec![];
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return vec![];
    }
    let s = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = s.lines().map(String::from).collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // cut mid-line
    }
    lines
}

pub fn snapshot(agent: &str, session: &str) -> Snapshot {
    let mut snap = Snapshot { agent: agent.to_string(), ..Default::default() };
    let Some(path) = find_transcript(session) else { return snap };
    snap.updated = mtime_ms(&path);
    snap.busy = now_ms() - snap.updated < 15_000;
    let mut p = Parser::default();
    for line in tail_lines(&path, TAIL_BYTES) {
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            p.line(&v);
        }
    }
    // The plan and the files can be older than the tail: those come from a running scan.
    let (plan, files) = long_scan(&path);
    snap.plan = plan;
    let mut files: Vec<FileTouch> = files.into_values().collect();
    files.sort_by(|a, b| b.t.cmp(&a.t));
    files.truncate(40);
    snap.files = files;
    p.background.sort_by(|a, b| b.t.cmp(&a.t));
    p.background.truncate(10);
    snap.background = p.background;
    let skip = p.events.len().saturating_sub(MAX_EVENTS);
    snap.events = p.events.into_iter().skip(skip).collect();
    snap.subagents = subagents(&path, &p.sub_started);
    snap
}

/// How far back the first scan of a transcript goes (some reach gigabytes).
const LONG_FIRST: u64 = 64 * 1024 * 1024;

struct Long {
    offset: u64,
    /// `offset` is at the start of a line (false until the first read from mid-file).
    aligned: bool,
    plan: Vec<Step>,
    files: HashMap<String, FileTouch>,
}

static LONG: std::sync::Mutex<Option<HashMap<PathBuf, Long>>> = std::sync::Mutex::new(None);

/// The plan and the files touched, kept up to date by reading only what was added to the
/// transcript since last time (the first time: its last 64 MB).
fn long_scan(path: &Path) -> (Vec<Step>, HashMap<String, FileTouch>) {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut all = LONG.lock().unwrap_or_else(|e| e.into_inner());
    let map = all.get_or_insert_with(HashMap::new);
    let st = map.entry(path.to_path_buf()).or_insert(Long { offset: len.saturating_sub(LONG_FIRST), aligned: len <= LONG_FIRST, plan: vec![], files: HashMap::new() });
    if len < st.offset {
        *st = Long { offset: len.saturating_sub(LONG_FIRST), aligned: len <= LONG_FIRST, plan: vec![], files: HashMap::new() };
    }
    if len > st.offset
        && let Ok(mut f) = std::fs::File::open(path)
        && f.seek(SeekFrom::Start(st.offset)).is_ok()
    {
        let mut p = Parser { plan: std::mem::take(&mut st.plan), files: std::mem::take(&mut st.files), ..Default::default() };
        let mut r = std::io::BufReader::with_capacity(1 << 20, f.take(len - st.offset));
        let mut line = Vec::new();
        let mut pos = st.offset;
        let mut first = !st.aligned;
        loop {
            line.clear();
            let n = match std::io::BufRead::read_until(&mut r, b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if line.last() != Some(&b'\n') {
                break; // still being written: read it next time
            }
            pos += n as u64;
            if std::mem::take(&mut first) {
                continue; // started mid-line
            }
            let hit = |needle: &[u8]| line.windows(needle.len()).any(|w| w == needle);
            if hit(b"\"tool_use\"") && (hit(b"update_plan") || hit(b"TodoWrite") || hit(b"file_path") || hit(b"notebook_path"))
                && let Ok(v) = serde_json::from_slice::<Value>(&line)
            {
                p.line(&v);
                p.events.clear();
            }
        }
        st.offset = pos;
        st.aligned = true;
        st.plan = p.plan;
        st.files = p.files;
        // Keep the 200 most recent files.
        if st.files.len() > 200 {
            let mut v: Vec<_> = st.files.drain().collect();
            v.sort_by(|a, b| b.1.t.cmp(&a.1.t));
            st.files = v.into_iter().take(200).collect();
        }
    }
    (st.plan.clone(), st.files.clone())
}

/// Subagents of this session: `<session>/subagents/agent-*.meta.json` (+ their own transcripts).
/// A long-lived chat can have thousands, so go newest first and open only the ones shown.
fn subagents(transcript: &Path, started: &HashMap<String, i64>) -> Vec<Sub> {
    const SHOWN: usize = 15;
    const RUNNING: i64 = 10 * 60_000;
    let dir = transcript.with_extension("").join("subagents");
    let Ok(rd) = std::fs::read_dir(&dir) else { return vec![] };
    let mut found: Vec<(i64, PathBuf, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let Some(base) = name.strip_suffix(".meta.json") else { continue };
        let log = dir.join(format!("{base}.jsonl"));
        found.push((mtime_ms(&log).max(mtime_ms(&p)), p, log));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let now = now_ms();
    let mut out: Vec<(Sub, PathBuf)> = Vec::new();
    for (i, (t, p, log)) in found.into_iter().enumerate() {
        // Running ones go first in the list, and those all changed recently.
        // (300: a chat idle for days may have thousands of finished ones and nothing to show.)
        if (out.len() >= SHOWN || i >= 300) && now - t >= RUNNING {
            break;
        }
        let Ok(meta) = std::fs::read_to_string(&p).map(|s| serde_json::from_str::<Value>(&s).unwrap_or(Value::Null)) else { continue };
        let finished = meta["finished"].as_bool().unwrap_or(false);
        let tool_id = meta["toolUseId"].as_str().unwrap_or("");
        let t = started.get(tool_id).copied().map(|s| s.max(t)).unwrap_or(t);
        // Old finished ones are history, not current work.
        if finished && now - t > 24 * 3600_000 {
            continue;
        }
        let sub = Sub {
            description: clean(meta["description"].as_str().unwrap_or("Subagent"), 160),
            kind: meta["agentType"].as_str().unwrap_or("").to_string(),
            running: !finished && now - t < RUNNING,
            t,
            last: String::new(),
        };
        out.push((sub, log));
    }
    out.sort_by(|(a, _), (b, _)| b.running.cmp(&a.running).then(b.t.cmp(&a.t)));
    out.truncate(SHOWN);
    out.into_iter()
        .map(|(mut sub, log)| {
            // Its latest step, from the end of its own transcript.
            let mut sp = Parser::default();
            for line in tail_lines(&log, 60_000) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    sp.line(&v);
                }
            }
            sub.last = sp.events.iter().rev().find(|e| e.kind != "think" && !e.text.contains("Handback")).map(|e| e.text.clone()).unwrap_or_default();
            sub
        })
        .collect()
}

#[derive(Default)]
struct Parser {
    events: Vec<Event>,
    plan: Vec<Step>,
    files: HashMap<String, FileTouch>,
    background: Vec<Background>,
    /// tool_use id → index in events (to mark failures).
    tools: HashMap<String, usize>,
    sub_started: HashMap<String, i64>,
}

impl Parser {
    fn line(&mut self, v: &Value) {
        let t = v["timestamp"].as_str().and_then(parse_ts).unwrap_or(0);
        if v["isSidechain"].as_bool() == Some(true) && v["type"] != "assistant" {
            return;
        }
        match v["type"].as_str() {
            Some("user") => {
                let c = &v["message"]["content"];
                if let Some(s) = c.as_str() {
                    self.prompt(s, t);
                } else if let Some(arr) = c.as_array() {
                    for x in arr {
                        match x["type"].as_str() {
                            Some("text") => self.prompt(x["text"].as_str().unwrap_or(""), t),
                            Some("tool_result") if x["is_error"].as_bool() == Some(true) => {
                                if let Some(&i) = x["tool_use_id"].as_str().and_then(|id| self.tools.get(id)) {
                                    self.events[i].err = true;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Some("assistant") => {
                let Some(arr) = v["message"]["content"].as_array() else { return };
                for x in arr {
                    match x["type"].as_str() {
                        Some("text") => {
                            let s = x["text"].as_str().unwrap_or("").trim();
                            if !s.is_empty() {
                                self.push(t, "say", clean(s, 700), None);
                            }
                        }
                        Some("thinking") => {
                            let s = x["thinking"].as_str().unwrap_or("").trim();
                            if !s.is_empty() {
                                self.push(t, "think", clean(s, 500), None);
                            }
                        }
                        Some("tool_use") => self.tool(t, x),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn prompt(&mut self, s: &str, t: i64) {
        let s = s.trim();
        // Harness notes and command wrappers aren't something anyone typed.
        if s.is_empty() || s.starts_with("<system-reminder>") || s.starts_with("<local-command") || s.starts_with("<command-") {
            return;
        }
        let kind = if s.contains("<starling-message") { "message" } else { "prompt" };
        let text = if kind == "message" {
            let from = s.split("from=\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or("someone");
            format!("Message from {from}")
        } else {
            clean(s, 300)
        };
        let detail = (kind == "message").then(|| clean(&strip_tags(s), 300));
        self.push(t, kind, text, detail);
    }

    fn push(&mut self, t: i64, kind: &str, text: String, detail: Option<String>) -> usize {
        self.events.push(Event { t, kind: kind.into(), text, detail, err: false });
        self.events.len() - 1
    }

    fn touch(&mut self, path: &str, how: &str, t: i64) {
        if path.is_empty() {
            return;
        }
        let e = self.files.entry(path.to_string()).or_insert(FileTouch { path: path.to_string(), how: how.into(), t });
        // An edit outranks a read of the same file.
        if how != "read" || e.how == "read" {
            e.how = how.into();
        }
        e.t = e.t.max(t);
    }

    fn tool(&mut self, t: i64, x: &Value) {
        let name = x["name"].as_str().unwrap_or("");
        let i = &x["input"];
        let id = x["id"].as_str().unwrap_or("").to_string();
        let s = |k: &str| i[k].as_str().unwrap_or("").to_string();
        let idx = match name {
            "Bash" | "PowerShell" => {
                let cmd = s("command");
                let desc = s("description");
                let text = if desc.is_empty() { first_line(&cmd, 140) } else { clean(&desc, 140) };
                if i["run_in_background"].as_bool() == Some(true) {
                    self.background.push(Background { text: text.clone(), detail: clean(&cmd, 300), t });
                }
                Some(self.push(t, "run", text, Some(clean(&cmd, 400))))
            }
            "Read" => {
                let p = s("file_path");
                let img = is_image(&p);
                self.touch(&p, if img { "image" } else { "read" }, t);
                Some(self.push(t, if img { "image" } else { "read" }, format!("{} {}", if img { "Looked at" } else { "Read" }, short(&p)), None))
            }
            "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
                let p = if name == "NotebookEdit" { s("notebook_path") } else { s("file_path") };
                let how = if name == "Write" { "write" } else { "edit" };
                self.touch(&p, how, t);
                Some(self.push(t, "edit", format!("{} {}", if how == "write" { "Wrote" } else { "Edited" }, short(&p)), None))
            }
            "Grep" | "Glob" => Some(self.push(t, "search", format!("Searched for {}", clean(&s("pattern"), 100)), None)),
            "WebFetch" => Some(self.push(t, "web", format!("Read {}", clean(&s("url"), 160)), None)),
            "WebSearch" => Some(self.push(t, "web", format!("Searched the web: {}", clean(&s("query"), 140)), None)),
            "Agent" | "Task" => {
                self.sub_started.insert(id.clone(), t);
                let kind = s("subagent_type");
                Some(self.push(t, "agent", format!("Started a subagent: {}", clean(&s("description"), 140)), (!kind.is_empty()).then_some(kind)))
            }
            "TodoWrite" => {
                if let Some(todos) = i["todos"].as_array() {
                    self.plan = todos
                        .iter()
                        .map(|x| Step { text: clean(x["content"].as_str().unwrap_or(""), 160), status: x["status"].as_str().unwrap_or("pending").into() })
                        .collect();
                }
                None
            }
            n if n.ends_with("update_plan") => {
                self.update_plan(i);
                None
            }
            n if n.contains("starling__send") => Some(self.push(t, "message", format!("Sent a message to {}", clean(&s("to"), 80)), Some(clean(&s("text"), 300)))),
            n if n.ends_with("__computer") && s("action") == "screenshot" => Some(self.push(t, "image", "Took a screenshot".into(), None)),
            n if n.ends_with("__screenshot") || n.ends_with("__zoom") => Some(self.push(t, "image", "Took a screenshot".into(), None)),
            n if n.contains("Browser__") || n.contains("chrome__") => {
                let what = s("action");
                let what = if what.is_empty() { tool_word(n) } else { what };
                let url = s("url");
                Some(self.push(t, "web", format!("Browser: {}{}", what.replace('_', " "), if url.is_empty() { String::new() } else { format!(" {}", clean(&url, 120)) }), None))
            }
            // Bookkeeping tools aren't work worth showing.
            n if n.ends_with("set_activity") || n.ends_with("wrap_up") || n == "ToolSearch" || n.ends_with("mark_chapter") || n.contains("Handback") => None,
            n => Some(self.push(t, "tool", tool_word(n), None)),
        };
        if let Some(k) = idx
            && !id.is_empty()
        {
            self.tools.insert(id, k);
        }
    }

    /// The desktop app's task list: a whole list, or advance / done / start on the current one.
    fn update_plan(&mut self, i: &Value) {
        if let Some(items) = i["items"].as_array() {
            self.plan = items
                .iter()
                .map(|x| Step { text: clean(x["content"].as_str().unwrap_or(""), 160), status: x["status"].as_str().unwrap_or("pending").into() })
                .collect();
            return;
        }
        if i["advance"].as_bool() == Some(true) {
            if let Some(s) = self.plan.iter_mut().find(|s| s.status == "in_progress") {
                s.status = "completed".into();
            }
            if let Some(s) = self.plan.iter_mut().find(|s| s.status == "pending") {
                s.status = "in_progress".into();
            }
        }
        for n in i["done"].as_array().into_iter().flatten().filter_map(|n| n.as_u64()) {
            if let Some(s) = self.plan.get_mut((n as usize).wrapping_sub(1)) {
                s.status = "completed".into();
            }
        }
        if let Some(n) = i["start"].as_u64() {
            for s in self.plan.iter_mut().filter(|s| s.status == "in_progress") {
                s.status = "pending".into();
            }
            if let Some(s) = self.plan.get_mut((n as usize).wrapping_sub(1)) {
                s.status = "in_progress".into();
            }
        }
    }
}

/// `mcp__starling__send` → "starling send".
fn tool_word(n: &str) -> String {
    let parts: Vec<&str> = n.split("__").filter(|p| !p.is_empty() && *p != "mcp").collect();
    let s = match parts.as_slice() {
        [server, tool] if server.len() > 30 => tool.to_string(), // connector ids are long uuids
        [server, tool] => format!("{} {}", server.replace('_', " "), tool),
        _ => n.to_string(),
    };
    s.replace('_', " ")
}

fn is_image(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp", ".heic"].iter().any(|e| l.ends_with(e))
}

/// The last two parts of a path: enough to recognise it.
fn short(p: &str) -> String {
    let parts: Vec<&str> = p.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    let n = parts.len();
    clean(&parts[n.saturating_sub(2)..].join("/"), 120)
}

fn first_line(s: &str, max: usize) -> String {
    clean(s.lines().next().unwrap_or(""), max)
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in s.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out
}

/// Shorten to `max` characters and hide anything that looks like a secret.
pub fn clean(s: &str, max: usize) -> String {
    let s = redact(s);
    if s.chars().count() <= max {
        return s;
    }
    let mut t: String = s.chars().take(max).collect();
    t.push('…');
    t
}

/// Replace likely secrets with [hidden]: the value after `token=`, `password:`, `Bearer ` and
/// the like, and any long run of letters and digits that isn't a plain git hash.
pub fn redact(s: &str) -> String {
    const WORDS: [&str; 10] = ["token", "secret", "password", "passwd", "pwd", "apikey", "api_key", "key", "authorization", "credential"];
    let pieces = split_keep(s);
    let mut out = String::with_capacity(s.len());
    // 0 = nothing, 1 = saw a key word (waiting for = or :), 2 = hide the next value
    let mut state = 0u8;
    for piece in pieces {
        let tok = piece.chars().next().is_some_and(is_tok);
        if !tok {
            state = match state {
                1 if piece.contains('=') || piece.contains(':') => 2,
                2 if piece.trim().is_empty() || piece.trim() == "\"" || piece.trim() == "'" => 2,
                2 => 2,
                _ => 0,
            };
            out.push_str(piece);
            continue;
        }
        let lower = piece.to_ascii_lowercase();
        if lower == "bearer" || lower == "basic" {
            out.push_str(piece);
            state = 2;
        } else if state == 2 {
            out.push_str("[hidden]");
            state = 0;
        } else if WORDS.iter().any(|w| lower.ends_with(w)) {
            out.push_str(piece);
            state = 1;
        } else {
            out.push_str(if looks_secret(piece) { "[hidden]" } else { piece });
            state = 0;
        }
    }
    out
}

fn is_tok(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '.')
}

/// Split into runs of token characters and runs of everything else, keeping both.
fn split_keep(s: &str) -> Vec<&str> {
    let mut v = Vec::new();
    let mut start = 0;
    let mut cur: Option<bool> = None;
    for (i, c) in s.char_indices() {
        let k = is_tok(c);
        if cur.is_some_and(|x| x != k) {
            v.push(&s[start..i]);
            start = i;
        }
        cur = Some(k);
    }
    if start < s.len() {
        v.push(&s[start..]);
    }
    v
}

fn looks_secret(w: &str) -> bool {
    let core = w.trim_matches(|c: char| c == '.' || c == '/' || c == '=');
    if core.len() < 32 || core.contains('/') && core.chars().filter(|c| *c == '/').count() > 2 {
        return false; // short, or a file path
    }
    let hex = core.chars().all(|c| c.is_ascii_hexdigit());
    if hex && core.len() <= 40 {
        return false; // a git commit
    }
    let digits = core.chars().any(|c| c.is_ascii_digit());
    let letters = core.chars().any(|c| c.is_ascii_alphabetic());
    digits && letters
}

/// "2026-12-19T11:32:05.123Z" → unix ms.
pub fn parse_ts(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |a: usize, l: usize| s.get(a..a + l)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 2)?, n(8, 2)?, n(11, 2)?, n(14, 2)?, n(17, 2)?);
    let ms = if b.get(19) == Some(&b'.') { s.get(20..23).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0) } else { 0 };
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + h * 3600 + mi * 60 + se) * 1000) + ms)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_subagents_show_the_running_and_newest() {
        let root = std::env::temp_dir().join(format!("starling-subs-{}-{}", std::process::id(), now_ms()));
        let dir = root.join("s/subagents");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..40u64 {
            // 0 is the newest; every file is older than "running" except 0 to 2.
            let age = if i < 3 { i * 60 } else { 3600 + i * 60 };
            let at = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            let finished = i != 1;
            let log = format!(r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"step {i}"}}]}}}}"#);
            for (f, t) in [(format!("agent-{i}.meta.json"), format!(r#"{{"description":"d{i}","finished":{finished}}}"#)), (format!("agent-{i}.jsonl"), log + "\n")] {
                std::fs::write(dir.join(&f), t).unwrap();
                std::fs::File::options().write(true).open(dir.join(&f)).unwrap().set_modified(at).unwrap();
            }
        }
        let subs = subagents(&root.join("s.jsonl"), &HashMap::new());
        let names: Vec<_> = subs.iter().map(|s| s.description.as_str()).collect();
        assert_eq!(names.len(), 15);
        assert_eq!(names[..4], ["d1", "d0", "d2", "d3"]);
        assert!(subs[0].running && !subs[1].running);
        assert_eq!(subs[14].last, "step 14");
    }


    #[test]
    fn timestamps() {
        assert_eq!(parse_ts("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_ts("2026-12-19T00:00:01.500Z"), Some(1_797_638_401_500));
    }

    #[test]
    fn hides_secrets() {
        assert_eq!(redact("export TOKEN=abc123"), "export TOKEN=[hidden]");
        assert_eq!(redact("Authorization: Bearer xyz"), "Authorization: Bearer [hidden]");
        assert_eq!(redact("curl -H 'x-api-key: abc' url"), "curl -H 'x-api-key: [hidden]' url");
        assert_eq!(redact("the token is stored safely"), "the token is stored safely");
        assert_eq!(redact("password = \"hunter2\""), "password = \"[hidden]\"");
        assert!(redact("value q9Zr7Tm2Lw8Xc4Vb6Nn1Kd3Hs5Fg0Pj7Aa9").contains("[hidden]"));
        assert_eq!(redact("git show 78d065a1b2c3d4e5f60718293a4b5c6d7e8f9012"), "git show 78d065a1b2c3d4e5f60718293a4b5c6d7e8f9012");
        assert_eq!(redact("cargo build --release"), "cargo build --release");
        assert_eq!(redact("/Users/me/starling/app/src/console.html"), "/Users/me/starling/app/src/console.html");
    }

    #[test]
    fn plan_and_files() {
        let mut p = Parser::default();
        let l = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        p.line(&l(r#"{"type":"assistant","timestamp":"2026-12-19T10:00:00.000Z","message":{"content":[{"type":"tool_use","id":"a","name":"mcp__ccd_turn__update_plan","input":{"items":[{"content":"One","status":"in_progress"},{"content":"Two","status":"pending"}]}}]}}"#));
        p.line(&l(r#"{"type":"assistant","timestamp":"2026-12-19T10:00:01.000Z","message":{"content":[{"type":"tool_use","id":"b","name":"Edit","input":{"file_path":"/x/src/a.rs"}},{"type":"tool_use","id":"c","name":"Bash","input":{"command":"cargo test","description":"Run tests"}}]}}"#));
        p.line(&l(r#"{"type":"user","timestamp":"2026-12-19T10:00:02.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"c","is_error":true}]}}"#));
        p.line(&l(r#"{"type":"assistant","timestamp":"2026-12-19T10:00:03.000Z","message":{"content":[{"type":"tool_use","id":"d","name":"mcp__ccd_turn__update_plan","input":{"advance":true}}]}}"#));
        assert_eq!(p.plan[0].status, "completed");
        assert_eq!(p.plan[1].status, "in_progress");
        assert_eq!(p.files["/x/src/a.rs"].how, "edit");
        let run = p.events.iter().find(|e| e.kind == "run").unwrap();
        assert!(run.err);
        assert_eq!(run.text, "Run tests");
    }
}
