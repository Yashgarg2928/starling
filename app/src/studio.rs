//! The studio map: departments, teams, devices, agents and projects, as one laptop's script
//! reports them with `starling studio push <file.json>`.
//!
//! The pushed file is the whole truth: each push is compared with what we have, and only the
//! records that changed (or went away) are saved and sent to the other laptops. Records sync
//! like queue tasks (see queue.rs): a short index every 20 s, newest change wins.

//!
//! Files: a project lists its files (id, label, path) and each stage the ids it takes in and
//! makes. The laptop that pushes keeps, in its own database only, which file each id stands
//! for; other laptops ask it for (project, id), never for a path, and it streams the file.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Result, anyhow, bail};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{daemon::Daemon, proto::now_ms, store::Store};

/// (record kind, its list in the file)
const KINDS: [(&str, &str); 6] = [
    ("department", "departments"),
    ("team", "teams"),
    ("device", "devices"),
    ("type", "project_types"),
    ("agent", "agents"),
    ("project", "projects"),
];
/// The record that says who pushed last, and when.
const FEED: &str = "feed/last";
const MAX_REC: usize = 250 * 1024;
const MAX_RECS: usize = 5000;
/// Deletions are forgotten after this long.
/// Setting: the files this laptop may serve, {"<project>/<file id>": "<real path>"}. Never synced.
const SERVES: &str = "studio_files";
/// Setting: the folder they must be in.
const ROOT: &str = "studio_files_root";
/// What can be opened from the map.
const TYPES: [&str; 24] = [
    "md", "txt", "json", "csv", "srt", "vtt", "pdf", "png", "jpg", "jpeg", "gif", "webp", "avif", "mp3", "wav", "m4a", "aac", "ogg", "opus",
    "flac", "mp4", "m4v", "mov", "webm",
];
const KEEP_DELETED: i64 = 30 * 86_400_000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Rec {
    /// "<kind>/<id>"
    pub id: String,
    pub item: Value,
    pub updated_at: i64,
    #[serde(default)]
    pub deleted: bool,
}

fn good_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 80 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

impl Store {
    /// Save a record if it's new here or newer than ours. True if it changed.
    pub fn studio_put(&self, r: &Rec) -> Result<bool> {
        let json = serde_json::to_string(&r.item)?;
        let ok = r.id == FEED || r.id.split_once('/').is_some_and(|(k, i)| KINDS.iter().any(|x| x.0 == k) && good_id(i));
        if !ok || !r.item.is_object() || json.len() > MAX_REC || (r.deleted && r.updated_at < now_ms() - KEEP_DELETED) {
            return Ok(false);
        }
        let n = self.c().execute(
            "INSERT INTO studio(id,item,updated_at,deleted) VALUES(?1,?2,?3,?4)
             ON CONFLICT(id) DO UPDATE SET item=excluded.item, updated_at=excluded.updated_at, deleted=excluded.deleted
             WHERE excluded.updated_at > studio.updated_at",
            params![r.id, json, r.updated_at, r.deleted as i64],
        )?;
        Ok(n > 0)
    }

    /// Every record's id and last change (deleted ones too, so deletions spread).
    pub fn studio_index(&self) -> Result<Vec<(String, i64)>> {
        Ok(self.studio_rows()?.into_iter().map(|r| (r.id, r.updated_at)).collect())
    }

    pub fn studio_rows(&self) -> Result<Vec<Rec>> {
        let c = self.c();
        c.execute("DELETE FROM studio WHERE deleted=1 AND updated_at<?1", [now_ms() - KEEP_DELETED])?;
        let mut st = c.prepare("SELECT id,item,updated_at,deleted FROM studio ORDER BY id")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)))?;
        Ok(rows
            .filter_map(|r| r.ok())
            .filter_map(|(id, j, updated_at, deleted)| Some(Rec { id, item: serde_json::from_str(&j).ok()?, updated_at, deleted }))
            .collect())
    }
}

/// Records a peer is missing or has older copies of, in batches that fit a mesh frame.
pub fn newer_than(store: &Store, theirs: &[(String, i64)]) -> Vec<Vec<Rec>> {
    let have: HashMap<&str, i64> = theirs.iter().map(|(i, t)| (i.as_str(), *t)).collect();
    let recs = store.studio_rows().unwrap_or_default();
    batches(recs.into_iter().filter(|r| have.get(r.id.as_str()).is_none_or(|t| *t < r.updated_at)).collect())
}

fn batches(recs: Vec<Rec>) -> Vec<Vec<Rec>> {
    let mut out: Vec<Vec<Rec>> = Vec::new();
    let mut size = 0;
    for r in recs {
        let n = serde_json::to_string(&r).map(|j| j.len()).unwrap_or(0);
        if out.last().is_none_or(|b| b.len() >= 400) || size + n > 800 * 1024 {
            out.push(vec![]);
            size = 0;
        }
        size += n;
        out.last_mut().unwrap().push(r);
    }
    out
}

/// Blank out anything that looks like an email address: this goes to every laptop and phone.
fn hide_emails(v: &mut Value, hits: &mut usize) {
    match v {
        Value::String(s) => {
            let is = |w: &str| w.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.trim_end_matches(['.', ',', ')', ';', ':']).contains('.'));
            if s.contains('@') && s.split_whitespace().any(is) {
                *hits += 1;
                *s = s.split_whitespace().map(|w| if is(w) { "[email]" } else { w }).collect::<Vec<_>>().join(" ");
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| hide_emails(x, hits)),
        Value::Object(o) => o.values_mut().for_each(|x| hide_emails(x, hits)),
        _ => {}
    }
}

fn st<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

/// Check a pushed file and turn it into records. A broken structure is refused; a bad
/// reference from an agent or project is dropped with a warning, so one bad run can't
/// freeze the map.
fn parse(state: &Value) -> Result<(HashMap<String, Value>, Vec<String>)> {
    if state["version"].as_i64() != Some(1) {
        bail!("version must be 1");
    }
    let mut out: HashMap<String, Value> = HashMap::new();
    let mut warn = Vec::new();
    for (kind, list) in KINDS {
        let items = state[list].as_array().ok_or_else(|| anyhow!("{list} is missing (use [] if there are none)"))?;
        if items.is_empty() && matches!(kind, "department" | "team") {
            bail!("{list} is empty: nothing was changed");
        }
        for it in items {
            let id = st(it, "id");
            if !it.is_object() || !good_id(id) {
                bail!("{list}: bad id {id:?} (letters, numbers, - _ and . only, up to 80)");
            }
            if st(it, if kind == "project" { "title" } else { "name" }).trim().is_empty() {
                bail!("{list}: {id} has no {}", if kind == "project" { "title" } else { "name" });
            }
            let mut it = it.clone();
            let mut hits = 0;
            hide_emails(&mut it, &mut hits);
            if hits > 0 {
                warn.push(format!("{kind} {id}: hid an email address"));
            }
            if serde_json::to_string(&it)?.len() > MAX_REC {
                bail!("{list}: {id} is over {} KB", MAX_REC / 1024);
            }
            if out.insert(format!("{kind}/{id}"), it).is_some() {
                bail!("{list}: {id} is there twice");
            }
        }
    }
    if out.len() > MAX_RECS {
        bail!("too many records ({}, the most is {MAX_RECS})", out.len());
    }
    let ids: HashSet<String> = out.keys().cloned().collect();
    let has = |kind: &str, id: &str| ids.contains(&format!("{kind}/{id}"));
    let stages: HashSet<String> = state["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["stages"].as_array().into_iter().flatten().map(move |s| format!("{}/{}", st(p, "id"), st(s, "id"))))
        .collect();
    let now = now_ms();
    for (key, it) in out.iter_mut() {
        let (kind, id) = key.split_once('/').unwrap_or_default();
        match kind {
            "team" => {
                if !has("department", st(it, "dept_id")) {
                    bail!("team {id}: no department {:?}", st(it, "dept_id"));
                }
                if let Some(e) = it["edges_to"].as_array().into_iter().flatten().find(|e| !has("team", e.as_str().unwrap_or(""))) {
                    bail!("team {id}: edges_to has no team {e}");
                }
            }
            "agent" => {
                if !["running", "idle", "blocked", "offline"].contains(&st(it, "status")) {
                    warn.push(format!("agent {id}: unknown status {:?}, shown as idle", st(it, "status")));
                    it["status"] = json!("idle");
                }
                for (k, kind) in [("team_id", "team"), ("device_id", "device"), ("project_id", "project")] {
                    if !it[k].is_null() && !has(kind, st(it, k)) {
                        warn.push(format!("agent {id}: no {kind} {}", it[k]));
                        it[k] = Value::Null;
                    }
                }
                if !it["stage_id"].is_null() && !stages.contains(&format!("{}/{}", st(it, "project_id"), st(it, "stage_id"))) {
                    warn.push(format!("agent {id}: its project has no stage {}", it["stage_id"]));
                    it["stage_id"] = Value::Null;
                }
            }
            "project" => {
                if !["active", "paused", "done", "cancelled"].contains(&st(it, "status")) {
                    warn.push(format!("project {id}: unknown status {:?}, shown as active", st(it, "status")));
                    it["status"] = json!("active");
                }
                if it["stages"].is_null() {
                    it["stages"] = json!([]);
                }
                let Some(list) = it["stages"].as_array_mut() else { bail!("project {id}: stages must be a list") };
                let mut names = HashSet::new();
                for s in list.iter() {
                    if !good_id(st(s, "id")) || !names.insert(st(s, "id").to_string()) {
                        bail!("project {id}: a stage's id is bad or there twice: {}", s["id"]);
                    }
                }
                for s in list.iter_mut() {
                    let sid = st(s, "id").to_string();
                    if !["next", "active", "blocked", "done", "skipped"].contains(&st(s, "state")) {
                        warn.push(format!("project {id}, stage {sid}: unknown state {:?}, shown as next", st(s, "state")));
                        s["state"] = json!("next");
                    }
                    if !has("team", st(s, "team_id")) {
                        warn.push(format!("project {id}, stage {sid}: no team {}", s["team_id"]));
                        s["team_id"] = Value::Null;
                    }
                    if let Some(a) = s["after"].as_array_mut() {
                        a.retain(|x| {
                            let ok = x.as_str().is_some_and(|x| names.contains(x) && x != sid);
                            if !ok {
                                warn.push(format!("project {id}, stage {sid}: after has no stage {x}"));
                            }
                            ok
                        });
                    }
                    for k in ["started_at", "ended_at"] {
                        if s[k].as_i64().is_some_and(|t| t > now + 5 * 60_000) {
                            warn.push(format!("project {id}, stage {sid}: {k} is in the future"));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    warn.sort();
    Ok((out, warn))
}

/// Save a pushed file: what changed, what's new, what went away. Returns the changed records.
fn apply(store: &Store, state: &Value, device: &str, take_over: bool) -> Result<(Vec<Rec>, Value)> {
    let (new, warnings) = parse(state)?;
    let old: HashMap<String, Rec> = store.studio_rows()?.into_iter().map(|r| (r.id.clone(), r)).collect();
    if let Some(f) = old.get(FEED) {
        let by = st(&f.item, "device");
        if by != device && !take_over {
            bail!("the studio map is fed from {by}. Two feeds would undo each other. To feed it from {device} instead, add --take-over");
        }
    }
    let now = now_ms();
    let (mut changed, mut added, mut removed, mut updated) = (vec![], 0, 0, 0);
    let mut put = |id: &str, item: Value, deleted: bool| -> Result<()> {
        let updated_at = old.get(id).map_or(now, |o| now.max(o.updated_at + 1));
        let r = Rec { id: id.into(), item, updated_at, deleted };
        if store.studio_put(&r)? {
            changed.push(r);
        }
        Ok(())
    };
    for (id, item) in &new {
        match old.get(id) {
            Some(o) if !o.deleted && &o.item == item => continue,
            Some(o) if !o.deleted => updated += 1,
            _ => added += 1,
        }
        put(id, item.clone(), false)?;
    }
    for (id, o) in &old {
        if !o.deleted && id != FEED && !new.contains_key(id) {
            removed += 1;
            put(id, json!({}), true)?;
        }
    }
    let name: String = st(&state["studio"], "name").trim().chars().take(60).collect();
    put(FEED, json!({"device": device, "at": now, "name": name}), false)?;
    Ok((changed, json!({"added": added, "updated": updated, "removed": removed, "total": new.len(), "warnings": warnings})))
}

/// The real path of a listed file, if it may be served: inside `root` once links are
/// followed, a type people open, and nothing hidden or named like a secret.
fn servable(root: &Path, rel: &str) -> std::result::Result<PathBuf, &'static str> {
    let rel = rel.replace('\\', "/");
    if rel.is_empty() || rel.starts_with('/') || rel.contains(':') || rel.split('/').any(|c| c == "..") {
        return Err("the path must be inside the files folder");
    }
    let real = root.join(&rel).canonicalize().map_err(|_| "not found")?;
    // Checked on the real path too, so a link can't lead to something hidden or outside.
    let inside = real.strip_prefix(root).map_err(|_| "it is outside the files folder")?;
    for part in inside.iter().map(|c| c.to_string_lossy().to_lowercase()).chain(rel.split('/').map(|c| c.to_lowercase())) {
        if part.starts_with('.') {
            return Err("hidden files are never shown");
        }
        if ["cookie", "credential", "secret", "token", "password"].iter().any(|w| part.contains(w)) {
            return Err("its name looks like it holds a secret");
        }
    }
    let ext = real.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !TYPES.contains(&ext.as_str()) {
        return Err("this type can't be opened");
    }
    if !real.is_file() {
        return Err("not a file");
    }
    Ok(real)
}

/// Fill in each listed file from the disk (size, time, whether it can be opened), and return
/// what this laptop may serve.
fn list_files(state: &mut Value, root: Option<&Path>, warn: &mut Vec<String>) -> serde_json::Map<String, Value> {
    let mut serves = serde_json::Map::new();
    for p in state["projects"].as_array_mut().into_iter().flatten() {
        let pid = st(p, "id").to_string();
        let mut ids = HashSet::new();
        if let Some(files) = p["files"].as_array_mut() {
            files.retain(|f| {
                let ok = f.is_object() && good_id(st(f, "id")) && ids.insert(st(f, "id").to_string());
                if !ok {
                    warn.push(format!("project {pid}: a file's id is bad or there twice: {}", f["id"]));
                }
                ok
            });
            for f in files.iter_mut() {
                let (fid, rel) = (st(f, "id").to_string(), st(f, "path").to_string());
                f["open"] = json!(false);
                let Some(root) = root.filter(|_| !rel.is_empty()) else { continue };
                match servable(root, &rel) {
                    Ok(real) => {
                        let meta = std::fs::metadata(&real).ok();
                        let at = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                        f["open"] = json!(true);
                        f["size"] = json!(meta.map(|m| m.len()).unwrap_or(0));
                        f["updated_at"] = json!(at.map(|t| t.as_millis() as i64).unwrap_or(0));
                        serves.insert(format!("{pid}/{fid}"), json!(real.to_string_lossy()));
                    }
                    Err(e) => warn.push(format!("project {pid}, file {fid}: {e}")),
                }
            }
        } else if let Some(o) = p.as_object_mut() {
            o.remove("files");
        }
        for s in p["stages"].as_array_mut().into_iter().flatten() {
            let sid = st(s, "id").to_string();
            for k in ["inputs", "outputs"] {
                if let Some(l) = s[k].as_array_mut() {
                    l.retain(|x| {
                        let ok = x.as_str().is_some_and(|x| ids.contains(x));
                        if !ok {
                            warn.push(format!("project {pid}, stage {sid}: {k} has no file {x}"));
                        }
                        ok
                    });
                }
            }
        }
    }
    serves
}

/// What a laptop answers before a file's bytes: one line of JSON.
#[derive(Serialize, Deserialize, Debug, Default)]
pub struct FileHead {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub name: String,
    /// The whole file's size, and the part that follows: `count` bytes from `start`.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub start: u64,
    #[serde(default)]
    pub count: u64,
    /// A part was asked for (an HTTP Range).
    #[serde(default)]
    pub partial: bool,
}

/// Open a file this laptop listed in its own last push. Everything is checked again: the
/// file may have been replaced by a link since.
pub async fn open_file(store: &Store, project: &str, file: &str, range: Option<&str>) -> Result<(FileHead, tokio::io::Take<tokio::fs::File>)> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let serves: Value = store.get(SERVES)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    let (Some(path), Some(root)) = (serves[format!("{project}/{file}")].as_str(), store.get(ROOT)?) else { bail!("no such file in the studio") };
    let root = PathBuf::from(root);
    let rel = Path::new(path).strip_prefix(&root).map_err(|_| anyhow!("no such file in the studio"))?;
    let real = servable(&root, &rel.to_string_lossy()).map_err(|e| anyhow!("can't open this file: {e}"))?;
    let mut f = tokio::fs::File::open(&real).await?;
    let size = f.metadata().await?.len();
    let part = match range {
        Some(r) if size > 0 => Some(crate::console::parse_range(r, size).ok_or_else(|| anyhow!("bad range"))?),
        _ => None,
    };
    let (start, end) = part.unwrap_or((0, size.saturating_sub(1)));
    let count = if size == 0 { 0 } else { end - start + 1 };
    if start > 0 {
        f.seek(std::io::SeekFrom::Start(start)).await?;
    }
    let name = real.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    Ok((FileHead { ok: true, error: None, name, size, start, count, partial: part.is_some() }, f.take(count)))
}

/// The laptop that feeds the map (and has its files).
pub fn feeder(store: &Store) -> Result<String> {
    let rows = store.studio_rows()?;
    rows.iter().find(|r| r.id == FEED).map(|r| st(&r.item, "device").to_string()).ok_or_else(|| anyhow!("no studio data yet"))
}

pub async fn push(d: &Arc<Daemon>, p: &Value) -> Result<Value> {
    let mut state = p["state"].clone();
    let root = match st(p, "files") {
        "" => None,
        r => {
            let root = Path::new(r).canonicalize().map_err(|_| anyhow!("no folder {r}"))?;
            if !root.is_dir() || root.parent().is_none() {
                bail!("--files must be a folder, and not a whole disk");
            }
            Some(root)
        }
    };
    let mut file_warnings = vec![];
    let serves = list_files(&mut state, root.as_deref(), &mut file_warnings);
    let (changed, mut out) = apply(&d.store, &state, &d.name, p["take_over"].as_bool() == Some(true))?;
    d.store.set(ROOT, &root.map(|r| r.to_string_lossy().to_string()).unwrap_or_default())?;
    d.store.set(SERVES, &serde_json::to_string(&serves)?)?;
    out["files"] = json!(serves.len());
    if let Some(w) = out["warnings"].as_array_mut() {
        w.extend(file_warnings.into_iter().map(Value::from));
    }
    for b in batches(changed) {
        d.push_studio(b).await;
    }
    Ok(out)
}

/// The whole map, with what Starling itself knows about each agent that is on the mesh.
pub fn get(d: &Daemon) -> Result<Value> {
    let mut live: HashMap<String, Value> = HashMap::new();
    for a in d.store.agents()? {
        live.insert(format!("{}@{}", a.name, d.name), json!({"status": d.agent_status(&a), "activity": a.activity}));
    }
    let now = now_ms();
    for r in d.store.remote_agents()? {
        let status = if now - r.updated_at > 90_000 { "offline".to_string() } else { r.status.clone() };
        live.insert(r.addr.clone(), json!({"status": status, "activity": r.activity}));
    }
    let mut out = json!({"now": now, "feed": null});
    for (_, list) in KINDS {
        out[list] = json!([]);
    }
    for r in d.store.studio_rows()?.into_iter().filter(|r| !r.deleted) {
        let kind = r.id.split('/').next().unwrap_or("");
        if r.id == FEED {
            out["feed"] = r.item;
            continue;
        }
        let Some((_, list)) = KINDS.iter().find(|k| k.0 == kind) else { continue };
        let mut it = r.item;
        if kind == "agent" && !st(&it, "address").is_empty() {
            it["live"] = live.get(st(&it, "address")).cloned().unwrap_or(Value::Null);
        }
        if let Some(a) = out[*list].as_array_mut() {
            a.push(it);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let dir = std::env::temp_dir().join(format!("starling-studio-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join("t.db")).unwrap()
    }
    fn file() -> Value {
        json!({"version": 1, "departments": [{"id": "d", "name": "D"}],
            "teams": [{"id": "a", "dept_id": "d", "name": "A", "edges_to": ["b"]}, {"id": "b", "dept_id": "d", "name": "B"}],
            "devices": [{"id": "box", "name": "Box"}], "project_types": [],
            "agents": [{"id": "w1", "name": "w1", "team_id": "a", "device_id": "box", "project_id": "p", "stage_id": "s1", "status": "running", "activity": "mail x@y.com now"}],
            "projects": [{"id": "p", "title": "P", "status": "active", "stages": [
                {"id": "s1", "team_id": "a", "state": "active"}, {"id": "s2", "team_id": "b", "state": "next", "after": ["s1"]}]}]})
    }

    #[test]
    fn push_saves_only_changes_and_syncs() {
        let (a, b) = (store(), store());
        let (c, r) = apply(&a, &file(), "mac", false).unwrap();
        assert_eq!((c.len(), r["added"].as_i64()), (7, Some(6)));
        assert!(r["warnings"][0].as_str().unwrap().contains("email"));
        for x in newer_than(&a, &b.studio_index().unwrap()).concat() {
            assert!(b.studio_put(&x).unwrap());
        }
        assert_eq!(a.studio_rows().unwrap(), b.studio_rows().unwrap());
        assert!(newer_than(&a, &b.studio_index().unwrap()).is_empty());
        // The same file again: only the feed's time changes.
        assert_eq!(apply(&a, &file(), "mac", false).unwrap().0.len(), 1);
        // An agent goes away, and the deletion reaches the other laptop.
        let mut f = file();
        f["agents"] = json!([]);
        assert_eq!(apply(&a, &f, "mac", false).unwrap().1["removed"], 1);
        for x in newer_than(&a, &b.studio_index().unwrap()).concat() {
            b.studio_put(&x).unwrap();
        }
        assert!(b.studio_rows().unwrap().iter().any(|r| r.id == "agent/w1" && r.deleted));
        // It can come back.
        assert_eq!(apply(&a, &file(), "mac", false).unwrap().1["added"], 1);
    }

    #[test]
    fn broken_files_and_second_feeds_change_nothing() {
        let s = store();
        apply(&s, &file(), "mac", false).unwrap();
        let before = s.studio_rows().unwrap();
        for (k, v) in [("teams", json!([])), ("version", json!(2)), ("projects", Value::Null), ("departments", json!([{"id": "x", "name": "X"}]))] {
            let mut f = file();
            f[k] = v;
            assert!(apply(&s, &f, "mac", false).is_err(), "{k}");
        }
        assert!(apply(&s, &file(), "win", false).is_err());
        assert_eq!(before, s.studio_rows().unwrap());
        assert!(apply(&s, &file(), "win", true).is_ok());
    }

    #[test]
    fn bad_references_are_dropped_with_a_warning() {
        let mut f = file();
        f["agents"][0]["project_id"] = json!("gone");
        f["projects"][0]["stages"][1]["after"] = json!(["s1", "nope", "s2"]);
        let (m, w) = parse(&f).unwrap();
        assert!(m["agent/w1"]["project_id"].is_null() && m["agent/w1"]["stage_id"].is_null());
        assert_eq!(m["project/p"]["stages"][1]["after"], json!(["s1"]));
        assert_eq!(w.len(), 5);
    }

    #[tokio::test]
    async fn only_listed_files_inside_the_folder_are_served() {
        use tokio::io::AsyncReadExt;
        let base = std::env::temp_dir().join(format!("starling-studio-files-{}", ulid::Ulid::generate()));
        let root = base.join("films");
        std::fs::create_dir_all(root.join("a/.git")).unwrap();
        for (f, t) in [("a/story.md", "0123456789"), ("a/unlisted.md", "x"), ("a/.git/x.md", "x"), ("a/api-token.txt", "x"), ("a/run.exe", "x"), ("../outside.md", "x")] {
            std::fs::write(root.join(f), t).unwrap();
        }
        let root = root.canonicalize().unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("outside.md"), root.join("a/link.md")).unwrap();
        for bad in ["../outside.md", "/etc/hosts", "a/../../outside.md", "a/.git/x.md", "a/api-token.txt", "a/run.exe", "a", "a/none.md", "C:/x.md", "a/link.md", ""] {
            assert!(servable(&root, bad).is_err(), "{bad}");
        }
        assert!(servable(&root, "a\\story.md").is_ok()); // Windows slashes

        let mut f = file();
        f["projects"][0]["files"] = json!([{"id": "story", "label": "Story", "path": "a/story.md"}, {"id": "out", "path": "../outside.md"}, {"id": "box", "note": "on the box"}]);
        f["projects"][0]["stages"][0]["outputs"] = json!(["story", "gone"]);
        let mut w = vec![];
        let serves = list_files(&mut f, Some(&root), &mut w);
        assert_eq!((serves.len(), w.len()), (1, 2));
        let l = &f["projects"][0]["files"];
        assert_eq!((l[0]["open"].as_bool(), l[0]["size"].as_i64(), l[1]["open"].as_bool(), l[2]["open"].as_bool()), (Some(true), Some(10), Some(false), Some(false)));
        assert_eq!(f["projects"][0]["stages"][0]["outputs"], json!(["story"]));

        let s = store();
        s.set(ROOT, &root.to_string_lossy()).unwrap();
        s.set(SERVES, &serde_json::to_string(&serves).unwrap()).unwrap();
        let (h, mut r) = open_file(&s, "p", "story", Some("bytes=2-4")).await.unwrap();
        let mut t = String::new();
        r.read_to_string(&mut t).await.unwrap();
        assert_eq!((t.as_str(), h.size, h.start, h.count, h.partial), ("234", 10, 2, 3, true));
        assert_eq!(open_file(&s, "p", "story", None).await.unwrap().0.count, 10);
        assert!(open_file(&s, "p", "out", None).await.is_err());
        assert!(open_file(&s, "p", "../outside", None).await.is_err());
        // A listed file swapped for a link out of the folder is refused.
        #[cfg(unix)]
        {
            std::fs::remove_file(root.join("a/story.md")).unwrap();
            std::os::unix::fs::symlink(base.join("outside.md"), root.join("a/story.md")).unwrap();
            assert!(open_file(&s, "p", "story", None).await.is_err());
        }
        std::fs::remove_dir_all(&base).ok();
    }
}
