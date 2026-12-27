//! Starling Mind: the humans' library of things worth keeping (reels, shorts, posts,
//! threads, links and files), each a card an agent fills in: what it is, key points,
//! the tools and people it mentions, tags, which of our projects it's useful for, a
//! one-line verdict, and the resources it points to (a skill file, a prompt, a repo).
//!
//! Cards are kept on every laptop and synced: each laptop sends the others a short index
//! (id, last change) every 20 s, and a laptop that has a newer card sends it over. The
//! newest change wins. Files attached to a card stay on the laptop that has them.

use std::{path::Path, sync::Arc};

use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{daemon::Daemon, proto::now_ms, store::Store};

/// A card, serialized, stays under this so one fits in a mesh frame.
const MAX_ITEM: usize = 600 * 1024;
const MAX_FILE: u64 = 200 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Resource {
    /// file, prompt, skill, link, repo or note.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// A file: its path on `device` (files aren't copied to other laptops).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub added_by: String,
    #[serde(default)]
    pub added_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub id: String,
    #[serde(default)]
    pub url: String,
    /// instagram, youtube, x, web, file or text.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub key_points: Vec<String>,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Which of our projects it's useful for (video-pipeline, tdr, dasch, knomi, reel-club, starling).
    #[serde(default)]
    pub useful_for: Vec<String>,
    /// One line: is it any good for us, and for what.
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub transcript: String,
    /// A picture of it: an https URL, or a file path on `device`.
    #[serde(default)]
    pub thumbnail: String,
    /// The human's own note when they saved it.
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub resources: Vec<Resource>,
    /// new (saved, not read yet), reading, ready or failed.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub error: String,
    /// The Starling message it came in with, if any.
    #[serde(default)]
    pub msg_id: String,
    #[serde(default)]
    pub saved_by: String,
    /// The laptop it was saved on (and where its files are).
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub updated_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub deleted: bool,
}

// ---------------------------------------------------------------------------
// Links
// ---------------------------------------------------------------------------

/// Where a link is from.
pub fn source_of(url: &str) -> &'static str {
    let h = host(url);
    if h.ends_with("instagram.com") {
        "instagram"
    } else if h.ends_with("youtube.com") || h == "youtu.be" {
        "youtube"
    } else if h == "x.com" || h.ends_with(".x.com") || h.ends_with("twitter.com") {
        "x"
    } else if h.is_empty() {
        "text"
    } else {
        "web"
    }
}

fn host(url: &str) -> String {
    let rest = url.trim().split_once("://").map(|x| x.1).unwrap_or("");
    let h = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
    let h = h.rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("").to_string();
    h.trim_start_matches("www.").trim_start_matches("m.").to_string()
}

/// The same post shared twice (different tracking bits, app or web link) gives the same key.
pub fn link_key(url: &str) -> String {
    let u = url.trim();
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        return String::new();
    }
    let h = host(u);
    let rest = u.split_once("://").map(|x| x.1).unwrap_or("");
    let path_q = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    let (path, query) = path_q.split_once('?').unwrap_or((path_q, ""));
    let path = path.split('#').next().unwrap_or("").trim_end_matches('/');
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let q = |k: &str| query.split('&').find_map(|kv| kv.split_once('=').filter(|(a, _)| *a == k).map(|(_, v)| v.to_string()));
    match source_of(u) {
        "instagram" => match segs.as_slice() {
            [kind, id, ..] if ["reel", "reels", "p", "tv"].contains(kind) => format!("instagram.com/p/{id}"),
            [_, kind, id, ..] if ["reel", "reels", "p", "tv"].contains(kind) => format!("instagram.com/p/{id}"),
            _ => format!("instagram.com{path}"),
        },
        "youtube" => {
            if h == "youtu.be" {
                segs.first().map(|id| format!("youtube/{id}")).unwrap_or_default()
            } else if let Some(v) = q("v") {
                format!("youtube/{v}")
            } else {
                match segs.as_slice() {
                    ["shorts" | "live" | "embed", id, ..] => format!("youtube/{id}"),
                    _ => format!("youtube.com{path}"),
                }
            }
        }
        "x" => match segs.iter().position(|s| *s == "status") {
            Some(i) if i + 1 < segs.len() => format!("x/status/{}", segs[i + 1]),
            _ => format!("x.com{path}"),
        },
        _ => {
            // Drop tracking parameters, keep the rest.
            let mut kept: Vec<&str> = query
                .split('&')
                .filter(|kv| !kv.is_empty())
                .filter(|kv| {
                    let k = kv.split('=').next().unwrap_or("");
                    !(k.starts_with("utm_") || ["igsh", "igshid", "si", "fbclid", "gclid", "ref", "ref_src", "s", "t"].contains(&k))
                })
                .collect();
            kept.sort();
            let q = if kept.is_empty() { String::new() } else { format!("?{}", kept.join("&")) };
            format!("{h}{path}{q}")
        }
    }
}

/// Links in a piece of text.
pub fn links_in(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '"') {
        let Some(i) = w.find("http") else { continue };
        let w = w[i..].trim_end_matches(['.', ',', ')', ']', '!', '?', ';', ':', '\'']);
        if (w.starts_with("http://") || w.starts_with("https://")) && w.len() > 10 && !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Storage (on every laptop)
// ---------------------------------------------------------------------------

fn text_of(it: &Item) -> [String; 4] {
    let res: Vec<String> = it.resources.iter().map(|r| format!("{} {} {}", r.title, r.url, r.text.chars().take(4000).collect::<String>())).collect();
    [
        format!("{} {}", it.title, it.author),
        format!("{} {} {} {}", it.summary, it.key_points.join(" "), it.verdict, it.note),
        format!("{} {} {} {}", it.tags.join(" "), it.useful_for.join(" ").replace('-', " "), it.mentions.join(" "), it.source),
        format!("{} {} {} {}", it.caption, it.transcript, res.join(" "), it.url),
    ]
}

impl Store {
    /// Save a card if it's new here or newer than ours (the newest change wins). True if it changed.
    pub fn mind_put(&self, it: &Item) -> Result<bool> {
        let json = serde_json::to_string(it)?;
        if json.len() > MAX_ITEM || it.id.is_empty() || it.id.len() > 40 || !it.id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Ok(false);
        }
        let c = self.c();
        let old: Option<i64> = c.query_row("SELECT updated_at FROM mind WHERE id=?1", [&it.id], |r| r.get(0)).optional()?;
        if old.is_some_and(|t| t >= it.updated_at) {
            return Ok(false);
        }
        c.execute(
            "INSERT INTO mind(id,url,item,created_at,updated_at,deleted) VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(id) DO UPDATE SET url=excluded.url, item=excluded.item, updated_at=excluded.updated_at, deleted=excluded.deleted",
            params![it.id, link_key(&it.url), json, it.created_at, it.updated_at, it.deleted as i64],
        )?;
        c.execute("DELETE FROM mind_fts WHERE id=?1", [&it.id])?;
        if !it.deleted {
            let [a, b, t, body] = text_of(it);
            c.execute("INSERT INTO mind_fts(id,title,summary,tags,body) VALUES(?1,?2,?3,?4,?5)", params![it.id, a, b, t, body])?;
        }
        Ok(true)
    }

    pub fn mind_get(&self, id: &str) -> Result<Option<Item>> {
        let c = self.c();
        let j: Option<String> = c.query_row("SELECT item FROM mind WHERE id=?1", [id], |r| r.get(0)).optional()?;
        Ok(j.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// The live card for this link, if it's saved already.
    pub fn mind_by_link(&self, url: &str) -> Result<Option<Item>> {
        let k = link_key(url);
        if k.is_empty() {
            return Ok(None);
        }
        let c = self.c();
        let j: Option<String> =
            c.query_row("SELECT item FROM mind WHERE url=?1 AND deleted=0 ORDER BY created_at LIMIT 1", [&k], |r| r.get(0)).optional()?;
        Ok(j.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// Every card's id and last change (deleted ones too, so deletions spread).
    pub fn mind_index(&self) -> Result<Vec<(String, i64)>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id,updated_at FROM mind ORDER BY updated_at DESC LIMIT 20000")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Live cards, newest first.
    pub fn mind_recent(&self, limit: usize) -> Result<Vec<Item>> {
        let c = self.c();
        let mut st = c.prepare("SELECT item FROM mind WHERE deleted=0 ORDER BY created_at DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(|j| j.ok()).filter_map(|j| serde_json::from_str(&j).ok()).collect())
    }

    /// Full-text matches: (card, the phrase that matched), best first.
    pub fn mind_match(&self, query: &str, limit: usize) -> Result<Vec<(Item, String)>> {
        let c = self.c();
        let mut st = c.prepare(
            "SELECT m.item, snippet(mind_fts, -1, '[', ']', '...', 14) FROM mind_fts JOIN mind m ON m.id=mind_fts.id
             WHERE mind_fts MATCH ?1 AND m.deleted=0 ORDER BY bm25(mind_fts, 0.0, 10.0, 4.0, 6.0, 1.0) LIMIT ?2",
        )?;
        let rows = st.query_map(params![query, limit as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.filter_map(|r| r.ok()).filter_map(|(j, s)| serde_json::from_str(&j).ok().map(|i| (i, s))).collect())
    }
}

/// A rough description as an FTS query: any of its words (or words starting with them).
fn fts_query(q: &str) -> String {
    const STOP: &[&str] = &[
        "a", "an", "the", "that", "this", "these", "those", "about", "for", "with", "of", "to", "in", "on", "and", "or", "is", "it", "its", "was",
        "were", "be", "my", "me", "i", "we", "our", "you", "your", "which", "what", "where", "when", "who", "from", "by", "some", "any", "one",
        "thing", "things", "stuff", "saved", "save", "shared", "reel", "reels", "video", "videos", "post", "posts", "short", "shorts", "link",
        "links", "like", "there", "had", "has", "have", "how", "show", "find", "all",
    ];
    let words: Vec<String> = q
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !STOP.contains(w))
        .take(16)
        .map(|w| if w.chars().count() >= 3 { format!("{w}*") } else { format!("\"{w}\"") })
        .collect();
    words.join(" OR ")
}

// ---------------------------------------------------------------------------
// What agents and humans can do (dispatch methods mind_*)
// ---------------------------------------------------------------------------

fn s(p: &Value, k: &str) -> Option<String> {
    p.get(k).and_then(|v| v.as_str()).map(|v| v.to_string())
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// A list field: an array of strings, or one comma-separated string.
fn list(v: &Value, max: usize, each: usize, tag: bool) -> Option<Vec<String>> {
    let raw: Vec<String> = match v {
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).map(String::from).collect(),
        Value::String(s) if tag => s.split(',').map(String::from).collect(),
        Value::String(s) => vec![s.clone()],
        _ => return None,
    };
    let mut out: Vec<String> = Vec::new();
    for x in raw {
        let mut x = clip(&x, each);
        if tag {
            x = x.to_lowercase().trim_start_matches('#').split_whitespace().collect::<Vec<_>>().join("-");
        }
        if !x.is_empty() && !out.contains(&x) {
            out.push(x);
        }
        if out.len() >= max {
            break;
        }
    }
    Some(out)
}

/// Apply the fields given in `p` to a card. Returns true if anything was set.
fn apply(it: &mut Item, p: &Value) -> Result<bool> {
    let mut any = false;
    let mut set = |field: &mut String, k: &str, n: usize| {
        if let Some(v) = s(p, k) {
            *field = clip(&v, n);
            any = true;
        }
    };
    set(&mut it.title, "title", 300);
    set(&mut it.author, "author", 200);
    set(&mut it.summary, "summary", 8000);
    set(&mut it.verdict, "verdict", 500);
    set(&mut it.caption, "caption", 20_000);
    set(&mut it.transcript, "transcript", 150_000);
    set(&mut it.note, "note", 4000);
    set(&mut it.error, "error", 500);
    if let Some(t) = s(p, "thumbnail") {
        let t = clip(&t, 2000);
        if !(t.is_empty() || t.starts_with("https://") || t.starts_with("http://") || t.starts_with('/')) {
            bail!("thumbnail: give an https link or an absolute file path on this laptop");
        }
        it.thumbnail = t;
        any = true;
    }
    for (k, field, max, each, tag) in [
        ("key_points", &mut it.key_points, 30, 600, false),
        ("mentions", &mut it.mentions, 60, 200, false),
        ("tags", &mut it.tags, 30, 40, true),
        ("useful_for", &mut it.useful_for, 15, 40, true),
    ] {
        if let Some(v) = p.get(k).and_then(|v| list(v, max, each, tag)) {
            *field = v;
            any = true;
        }
    }
    if let Some(st) = s(p, "status") {
        if !["new", "reading", "ready", "failed"].contains(&st.as_str()) {
            bail!("status is one of: new, reading, ready, failed");
        }
        it.status = st;
        any = true;
    }
    Ok(any)
}

/// Keep a card under the frame size: cut the transcript, then the caption.
fn fit(it: &mut Item) {
    while serde_json::to_string(it).map(|j| j.len()).unwrap_or(0) > MAX_ITEM {
        if it.transcript.len() > 2000 {
            it.transcript = clip(&it.transcript, it.transcript.len() / 2);
        } else if it.caption.len() > 2000 {
            it.caption = clip(&it.caption, it.caption.len() / 2);
        } else if let Some(r) = it.resources.iter_mut().max_by_key(|r| r.text.len()).filter(|r| r.text.len() > 1000) {
            r.text = clip(&r.text, r.text.len() / 2);
        } else {
            break;
        }
    }
}

async fn save(d: &Arc<Daemon>, mut it: Item, by: &str) -> Result<Item> {
    it.updated_at = now_ms().max(it.updated_at + 1);
    it.updated_by = by.to_string();
    fit(&mut it);
    if !d.store.mind_put(&it)? {
        bail!("couldn't save the card (too big?)");
    }
    d.push_mind(vec![it.clone()]).await;
    Ok(it)
}

/// Save a link, text or files as a new card (or return the card that has this link).
pub async fn add(d: &Arc<Daemon>, by: &str, p: &Value) -> Result<(Item, bool)> {
    let url = s(p, "url").map(|u| u.trim().to_string()).unwrap_or_default();
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("url must start with http:// or https://");
    }
    if let Some(mut it) = d.store.mind_by_link(&url)? {
        // Saved before: keep the card, add the new note to it.
        if let Some(n) = s(p, "note").map(|n| n.trim().to_string()).filter(|n| !n.is_empty() && !it.note.contains(n.as_str())) {
            it.note = clip(&if it.note.is_empty() { n } else { format!("{}\n{n}", it.note) }, 4000);
            it = save(d, it, by).await?;
        }
        return Ok((it, false));
    }
    let now = now_ms();
    let mut it = Item {
        id: ulid::Ulid::generate().to_string(),
        source: if url.is_empty() { s(p, "source").filter(|x| x == "file").unwrap_or_else(|| "text".into()) } else { source_of(&url).into() },
        url,
        status: "new".into(),
        saved_by: s(p, "saved_by").filter(|x| !x.is_empty()).unwrap_or_else(|| by.to_string()),
        device: d.name.clone(),
        msg_id: s(p, "msg_id").unwrap_or_default(),
        created_at: now,
        updated_at: now,
        ..Default::default()
    };
    apply(&mut it, p)?;
    if let Some(t) = s(p, "text").filter(|t| !t.trim().is_empty()) {
        if it.caption.is_empty() {
            it.caption = clip(&t, 20_000);
        }
    }
    if it.url.is_empty() && it.caption.is_empty() && it.title.is_empty() && p.get("files").is_none() {
        bail!("give a url, some text or a title");
    }
    for f in p.get("files").and_then(|v| v.as_array()).cloned().unwrap_or_default() {
        if let Some(f) = f.as_str() {
            it.resources.push(file_resource(d, &it.id, Path::new(f), by, "")?);
        }
    }
    let it = save(d, it, by).await?;
    Ok((it, true))
}

/// Copy a file into Mind's folder on this laptop.
fn file_resource(d: &Daemon, id: &str, path: &Path, by: &str, title: &str) -> Result<Resource> {
    let path = path.canonicalize().map_err(|_| anyhow!("no such file: {}", path.display()))?;
    let home = std::env::var("HOME").unwrap_or_default();
    let root = d.paths.root.canonicalize().unwrap_or(d.paths.root.clone());
    let ps = path.display().to_string();
    if (path.starts_with(&root) && !path.starts_with(root.join("inbox")) && !path.starts_with(root.join("uploads")))
        || ps.contains("/.ssh/")
        || ps.contains("/.aws/")
        || ps.contains("/.gnupg/")
        || (!home.is_empty() && ps.starts_with(&format!("{home}/Library/Keychains")))
    {
        bail!("that file can't be attached");
    }
    let meta = std::fs::metadata(&path)?;
    if !meta.is_file() {
        bail!("not a file: {ps}");
    }
    if meta.len() > MAX_FILE {
        bail!("file too big (max {} MB)", MAX_FILE >> 20);
    }
    let name = crate::paths::safe_file_name(&path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string());
    let dir = d.paths.root.join("mind").join(id);
    std::fs::create_dir_all(&dir)?;
    let mut dest = dir.join(&name);
    if dest.exists() {
        dest = dir.join(format!("{}-{name}", ulid::Ulid::generate().to_string().to_lowercase()));
    }
    std::fs::copy(&path, &dest)?;
    Ok(Resource {
        kind: "file".into(),
        title: if title.trim().is_empty() { name } else { clip(title, 200) },
        file: dest.display().to_string(),
        device: d.name.clone(),
        size: meta.len(),
        added_by: by.to_string(),
        added_at: now_ms(),
        ..Default::default()
    })
}

/// Remember which Starling message a card came in with.
pub async fn link_msg(d: &Arc<Daemon>, id: &str, msg_id: &str) {
    if let Ok(Some(mut it)) = d.store.mind_get(id) {
        let by = it.updated_by.clone();
        it.msg_id = msg_id.to_string();
        save(d, it, &by).await.ok();
    }
}

pub async fn update(d: &Arc<Daemon>, by: &str, p: &Value) -> Result<Item> {
    let id = s(p, "id").ok_or_else(|| anyhow!("give the card's id"))?;
    let mut it = d.store.mind_get(&id)?.filter(|i| !i.deleted).ok_or_else(|| anyhow!("no card {id:?} in Mind"))?;
    if let Some(u) = s(p, "url").map(|u| u.trim().to_string()).filter(|u| *u != it.url) {
        if !u.is_empty() && !(u.starts_with("http://") || u.starts_with("https://")) {
            bail!("url must start with http:// or https://");
        }
        it.source = source_of(&u).into();
        it.url = u;
    }
    if !apply(&mut it, p)? && p.get("url").is_none() {
        bail!("nothing to change: give the fields to set (title, summary, key_points, mentions, tags, useful_for, verdict, caption, transcript, thumbnail, status, error)");
    }
    if it.status == "ready" {
        it.error.clear();
    }
    save(d, it, by).await
}

pub async fn attach(d: &Arc<Daemon>, by: &str, p: &Value) -> Result<Item> {
    let id = s(p, "id").ok_or_else(|| anyhow!("give the card's id"))?;
    let mut it = d.store.mind_get(&id)?.filter(|i| !i.deleted).ok_or_else(|| anyhow!("no card {id:?} in Mind"))?;
    if it.resources.len() >= 40 {
        bail!("this card has 40 resources already");
    }
    let kind = s(p, "kind").unwrap_or_else(|| "note".into()).to_lowercase();
    if !["file", "prompt", "skill", "link", "repo", "note"].contains(&kind.as_str()) {
        bail!("kind is one of: file, prompt, skill, link, repo, note");
    }
    let title = s(p, "title").unwrap_or_default();
    let mut r = if let Some(f) = s(p, "file").filter(|f| !f.is_empty()) {
        let mut r = file_resource(d, &it.id, Path::new(&f), by, &title)?;
        if kind != "file" {
            r.kind = kind.clone();
        }
        // Small text files (a skill, a prompt) are also kept as text, so every laptop has them.
        if r.size <= 200 * 1024
            && let Ok(t) = std::fs::read_to_string(&r.file)
        {
            r.text = t;
        }
        r
    } else {
        let text = s(p, "text").unwrap_or_default();
        let url = s(p, "url").unwrap_or_default();
        if text.trim().is_empty() && url.trim().is_empty() {
            bail!("give text, a url or a file");
        }
        if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
            bail!("url must start with http:// or https://");
        }
        Resource { kind: kind.clone(), title: clip(&title, 200), text: clip(&text, 200 * 1024), url: clip(&url, 2000), added_by: by.into(), added_at: now_ms(), ..Default::default() }
    };
    if r.title.is_empty() {
        r.title = if !r.url.is_empty() { r.url.clone() } else { kind.clone() };
    }
    it.resources.push(r);
    save(d, it, by).await
}

pub async fn remove(d: &Arc<Daemon>, by: &str, p: &Value) -> Result<()> {
    let id = s(p, "id").ok_or_else(|| anyhow!("give the card's id"))?;
    let it = d.store.mind_get(&id)?.filter(|i| !i.deleted).ok_or_else(|| anyhow!("no card {id:?} in Mind"))?;
    let gone = Item { id: it.id.clone(), url: it.url.clone(), created_at: it.created_at, updated_at: it.updated_at, deleted: true, ..Default::default() };
    save(d, gone, by).await?;
    let _ = std::fs::remove_dir_all(d.paths.root.join("mind").join(&it.id));
    Ok(())
}

/// A card for lists: no transcript, caption cut short.
pub fn brief(it: &Item, matched: Option<&str>) -> Value {
    json!({
        "id": it.id, "title": it.title, "source": it.source, "url": it.url, "status": it.status,
        "summary": clip(&it.summary, 400), "tags": it.tags, "useful_for": it.useful_for, "verdict": it.verdict,
        "thumbnail": it.thumbnail, "resources": it.resources.len(), "note": clip(&it.note, 200),
        "saved_by": it.saved_by, "created_at": it.created_at, "updated_at": it.updated_at,
        "match": matched.unwrap_or(""),
        "caption": if it.title.is_empty() && it.summary.is_empty() { clip(&it.caption, 200) } else { String::new() },
    })
}

pub fn search(d: &Daemon, p: &Value) -> Result<Value> {
    let q = s(p, "query").or_else(|| s(p, "q")).unwrap_or_default();
    let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 200) as usize;
    let f = |k: &str| s(p, k).map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty() && v != "all");
    let (source, tag, useful, status) = (f("source"), f("tag"), f("useful_for"), f("status"));
    let keep = |it: &Item| {
        source.as_ref().is_none_or(|x| &it.source == x)
            && status.as_ref().is_none_or(|x| &it.status == x)
            && useful.as_ref().is_none_or(|x| it.useful_for.iter().any(|u| u == x))
            && tag.as_ref().is_none_or(|x| it.tags.iter().chain(&it.useful_for).any(|t| t == x) || it.mentions.iter().any(|m| m.to_lowercase() == *x))
    };
    let fq = fts_query(&q);
    let found: Vec<Value> = if fq.is_empty() {
        d.store.mind_recent(2000)?.into_iter().filter(|i| keep(i)).take(limit).map(|i| brief(&i, None)).collect()
    } else {
        d.store.mind_match(&fq, 500)?.into_iter().filter(|(i, _)| keep(i)).take(limit).map(|(i, m)| brief(&i, Some(&m))).collect()
    };
    Ok(json!({"count": found.len(), "cards": found, "note": if found.is_empty() && !q.is_empty() { "Nothing matched. Try other words, or fewer filters." } else { "" }}))
}

/// Facets for the library screen: sources, tags and projects in use, with counts.
pub fn facets(d: &Daemon) -> Result<Value> {
    use std::collections::BTreeMap;
    let (mut src, mut tags, mut useful) = (BTreeMap::<String, u32>::new(), BTreeMap::<String, u32>::new(), BTreeMap::<String, u32>::new());
    let all = d.store.mind_recent(20000)?;
    for it in &all {
        *src.entry(it.source.clone()).or_default() += 1;
        for t in &it.tags {
            *tags.entry(t.clone()).or_default() += 1;
        }
        for u in &it.useful_for {
            *useful.entry(u.clone()).or_default() += 1;
        }
    }
    let mut tags: Vec<(String, u32)> = tags.into_iter().collect();
    tags.sort_by(|a, b| b.1.cmp(&a.1));
    tags.truncate(40);
    Ok(json!({"total": all.len(), "sources": src, "useful_for": useful, "tags": tags}))
}

// ---------------------------------------------------------------------------
// Sync between laptops
// ---------------------------------------------------------------------------

/// The cards a peer is missing or has an older copy of, at most ~800 KB per frame.
pub fn newer_than(store: &Store, theirs: &[(String, i64)]) -> Vec<Vec<Item>> {
    use std::collections::HashMap;
    let theirs: HashMap<&str, i64> = theirs.iter().map(|(i, t)| (i.as_str(), *t)).collect();
    let Ok(mine) = store.mind_index() else { return vec![] };
    let (mut batches, mut cur, mut size) = (Vec::new(), Vec::new(), 0usize);
    for (id, t) in mine {
        if theirs.get(id.as_str()).is_some_and(|x| *x >= t) {
            continue;
        }
        let Ok(Some(it)) = store.mind_get(&id) else { continue };
        let n = serde_json::to_string(&it).map(|j| j.len()).unwrap_or(0);
        if size + n > 800 * 1024 && !cur.is_empty() {
            batches.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += n;
        cur.push(it);
        if batches.len() >= 20 {
            break; // the rest goes in the next round
        }
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_post_same_key() {
        assert_eq!(link_key("https://www.instagram.com/reel/DhLDnAmsfjO/?igsh=abc"), "instagram.com/p/DhLDnAmsfjO");
        assert_eq!(link_key("https://instagram.com/p/DhLDnAmsfjO"), "instagram.com/p/DhLDnAmsfjO");
        assert_eq!(link_key("https://www.instagram.com/someone/reel/DhLDnAmsfjO/"), "instagram.com/p/DhLDnAmsfjO");
        assert_eq!(link_key("https://youtu.be/cn_ZSzRCCQA?si=x"), "youtube/cn_ZSzRCCQA");
        assert_eq!(link_key("https://www.youtube.com/shorts/cn_ZSzRCCQA"), "youtube/cn_ZSzRCCQA");
        assert_eq!(link_key("https://m.youtube.com/watch?v=cn_ZSzRCCQA&t=4"), "youtube/cn_ZSzRCCQA");
        assert_eq!(link_key("https://twitter.com/a/status/123?s=20"), "x/status/123");
        assert_eq!(link_key("https://x.com/b/status/123"), "x/status/123");
        assert_eq!(link_key("https://kenney.nl/assets/?utm_source=ig&b=2&a=1"), "kenney.nl/assets?a=1&b=2");
        assert_eq!(source_of("https://www.instagram.com/reel/x"), "instagram");
        assert_eq!(links_in("look (https://a.com/x), and https://b.org."), vec!["https://a.com/x", "https://b.org"]);
    }

    #[test]
    fn rough_descriptions_find_cards() {
        let dir = std::env::temp_dir().join(format!("starling-test-mind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(&dir.join("t.db")).unwrap();
        let mk = |id: &str, title: &str, summary: &str, tags: &[&str], t: i64| Item {
            id: id.into(),
            title: title.into(),
            summary: summary.into(),
            tags: tags.iter().map(|x| x.to_string()).collect(),
            created_at: t,
            updated_at: t,
            ..Default::default()
        };
        st.mind_put(&mk("A1", "Polyfork low-poly models", "Free low-poly 3D models plus an MCP server so agents can build Blender scenes", &["3d", "blender"], 1)).unwrap();
        st.mind_put(&mk("B2", "Vox style edits", "How to edit documentary videos like Vox", &["editing"], 2)).unwrap();
        let r = st.mind_match(&fts_query("that reel about a Blender tool for agents"), 10).unwrap();
        assert_eq!(r[0].0.id, "A1");
        assert!(r[0].1.contains('['));
        // Newest change wins; an older copy is ignored.
        let mut b = mk("B2", "Vox", "older", &[], 1);
        assert!(!st.mind_put(&b).unwrap());
        b.updated_at = 5;
        b.summary = "documentary editing tutorial".into();
        assert!(st.mind_put(&b).unwrap());
        assert_eq!(st.mind_match(&fts_query("tutorial"), 5).unwrap()[0].0.id, "B2");
        // Deleted cards leave search.
        let gone = Item { id: "A1".into(), deleted: true, created_at: 1, updated_at: 9, ..Default::default() };
        assert!(st.mind_put(&gone).unwrap());
        assert!(st.mind_match(&fts_query("blender"), 5).unwrap().is_empty());
        assert_eq!(newer_than(&st, &[("B2".into(), 5)]).concat().len(), 1); // only A1's deletion
        std::fs::remove_dir_all(&dir).ok();
    }
}
