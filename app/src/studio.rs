//! The studio map: departments, teams, devices, agents and projects, as one laptop's script
//! reports them with `starling studio push <file.json>`.
//!
//! The pushed file is the whole truth: each push is compared with what we have, and only the
//! records that changed (or went away) are saved and sent to the other laptops. Records sync
//! like queue tasks (see queue.rs): a short index every 20 s, newest change wins.

use std::{
    collections::{HashMap, HashSet},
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
const MAX_REC: usize = 100 * 1024;
const MAX_RECS: usize = 5000;
/// Deletions are forgotten after this long.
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

pub async fn push(d: &Arc<Daemon>, p: &Value) -> Result<Value> {
    let (changed, out) = apply(&d.store, &p["state"], &d.name, p["take_over"].as_bool() == Some(true))?;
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
}
