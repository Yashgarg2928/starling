//! More than one studio. The first ("main") is the map one laptop pushes (studio.rs). The
//! others are kept in Starling itself: a person makes one, names it and chooses which agents
//! may change it, and those agents (or a person) edit it directly from any laptop.
//!
//! Records live in the same table and sync the same way. "studio/<id>" holds a studio's name
//! and its agents; what is in it is "<kind>/<studio>:<id>", which a push never touches.

use super::*;

pub const MAIN: &str = "main";
const MAX_STUDIOS: usize = 30;

/// What a person set for a studio.
fn setting<'a>(rows: &'a [Rec], sid: &str) -> Option<&'a Rec> {
    rows.iter().find(|r| !r.deleted && r.id.strip_prefix("studio/") == Some(sid))
}

/// The agents a person chose for a studio. None: nobody has chosen yet.
fn editors(rows: &[Rec], sid: &str) -> Option<Vec<String>> {
    let l = setting(rows, sid)?.item["editors"].as_array()?;
    Some(l.iter().filter_map(|a| a.as_str().map(String::from)).collect())
}

/// The studio a record belongs to, its kind, and its id there.
pub fn split(id: &str) -> Option<(&str, &str, &str)> {
    let (kind, rest) = id.split_once('/')?;
    KINDS.iter().find(|k| k.0 == kind)?;
    Some(match rest.split_once(':') {
        Some((sid, i)) => (sid, kind, i),
        None => (MAIN, kind, rest),
    })
}

/// A record id of this module: a studio's settings, or something in a studio kept here.
pub fn good_rec(id: &str) -> bool {
    match id.split_once('/') {
        Some(("studio", sid)) => good_id(sid),
        _ => split(id).is_some_and(|(sid, _, i)| sid != MAIN && good_id(sid) && good_id(i)),
    }
}

/// Every studio, for the sidebar: the pushed one first, then by when they were made.
pub fn list(store: &Store) -> Result<Vec<Value>> {
    Ok(list_of(&store.studio_rows()?))
}

fn list_of(rows: &[Rec]) -> Vec<Value> {
    let feed = rows.iter().find(|r| r.id == FEED).map(|r| &r.item);
    let mut own: Vec<&Rec> = rows.iter().filter(|r| !r.deleted && r.id.starts_with("studio/") && r.id != "studio/main").collect();
    own.sort_by_key(|r| (r.item["created_at"].as_i64().unwrap_or(0), r.id.clone()));
    let mut out = vec![];
    if feed.is_some() || own.is_empty() {
        let pushed = feed.map(|f| st(f, "name")).filter(|n| !n.is_empty()).unwrap_or("Studio");
        let name = setting(rows, MAIN).map(|r| st(&r.item, "name")).filter(|n| !n.is_empty()).unwrap_or(pushed);
        out.push(json!({"id": MAIN, "name": name, "editors": editors(rows, MAIN), "keeper": feed.map(|f| f["owner"].clone()), "device": feed.map(|f| f["device"].clone())}));
    }
    for r in own {
        out.push(json!({"id": &r.id["studio/".len()..], "name": r.item["name"], "editors": r.item["editors"]}));
    }
    out
}

/// May this agent or person change the studio?
fn may_edit(rows: &[Rec], sid: &str, by: &str, human: bool) -> Result<()> {
    if human {
        return Ok(());
    }
    let l = editors(rows, sid).unwrap_or_default();
    if l.iter().any(|a| a == by) {
        return Ok(());
    }
    let who = if l.is_empty() { "nobody yet: a person chooses in the studio's settings".into() } else { l.join(", ") };
    bail!("you can't change this studio. The agents who can: {who}. Ask one of them, or ask a person to add you")
}

/// For the pushed studio: once a person has chosen its agents, only they (and the agent that
/// keeps it) may ask for changes. Returns whether the caller was chosen.
pub fn may_ask(rows: &[Rec], by: &str, human: bool) -> Result<bool> {
    let keeper = rows.iter().find(|r| r.id == FEED).is_some_and(|f| st(&f.item, "owner") == by);
    match editors(rows, MAIN) {
        _ if human || keeper => Ok(true),
        None => Ok(false),
        Some(_) => may_edit(rows, MAIN, by, false).map(|_| true),
    }
}

fn put(store: &Store, rows: &[Rec], id: &str, item: Value, deleted: bool) -> Result<Option<Rec>> {
    let now = now_ms();
    let updated_at = rows.iter().find(|r| r.id == id).map_or(now, |o| now.max(o.updated_at + 1));
    let r = Rec { id: id.into(), item, updated_at, deleted };
    Ok(store.studio_put(&r)?.then_some(r))
}

/// Make a studio (no id), or change one's name or agents. People only (checked by the caller).
pub fn set(store: &Store, by: &str, p: &Value) -> Result<(String, Vec<Rec>)> {
    let rows = store.studio_rows()?;
    let all = list_of(&rows);
    let new = st(p, "id").is_empty();
    let sid = if new { ulid::Ulid::generate().to_string().to_lowercase() } else { st(p, "id").to_string() };
    if new && all.len() >= MAX_STUDIOS {
        bail!("too many studios (the most is {MAX_STUDIOS})");
    }
    if !new && !all.iter().any(|s| s["id"] == sid.as_str()) {
        bail!("no such studio");
    }
    let mut item = setting(&rows, &sid).map(|r| r.item.clone()).unwrap_or_else(|| json!({}));
    if new {
        item = json!({"created_at": now_ms(), "by": by, "editors": []});
    }
    if new || !p["name"].is_null() {
        let name = st(p, "name").split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() || name.chars().count() > 60 {
            bail!("give the studio a name, up to 60 letters");
        }
        item["name"] = json!(name);
    }
    if let Some(l) = p["editors"].as_array() {
        let mut l: Vec<&str> = l.iter().filter_map(|a| a.as_str()).filter(|a| a.contains('@') && a.len() <= 200).collect();
        l.sort();
        l.dedup();
        if l.len() > 200 {
            bail!("too many agents");
        }
        item["editors"] = json!(l);
    }
    Ok((sid.clone(), put(store, &rows, &format!("studio/{sid}"), item, false)?.into_iter().collect()))
}

/// Delete a studio kept here, and everything in it.
pub fn delete(store: &Store, sid: &str) -> Result<Vec<Rec>> {
    let rows = store.studio_rows()?;
    if sid == MAIN {
        bail!("this studio comes from a laptop's own file, so it can't be deleted here");
    }
    if setting(&rows, sid).is_none() {
        bail!("no such studio");
    }
    let mut out = vec![];
    for r in rows.iter().filter(|r| !r.deleted && (r.id == format!("studio/{sid}") || split(&r.id).is_some_and(|x| x.0 == sid))) {
        out.extend(put(store, &rows, &r.id, json!({}), true)?);
    }
    Ok(out)
}

/// A renamed agent stays on the lists it was on.
pub fn rename_editor(store: &Store, old: &str, new: &str) -> Result<Vec<Rec>> {
    let rows = store.studio_rows()?;
    let mut out = vec![];
    for r in rows.iter().filter(|r| !r.deleted && r.id.starts_with("studio/")) {
        let mut item = r.item.clone();
        let Some(l) = item["editors"].as_array_mut().filter(|l| l.iter().any(|a| a == old)) else { continue };
        l.retain(|a| a != old && a != new);
        l.push(json!(new));
        out.extend(put(store, &rows, &r.id, item, false)?);
    }
    Ok(out)
}

/// Put `from`'s fields over `to`'s.
fn merge(to: &mut Value, from: &Value) {
    if let (Some(t), Some(f)) = (to.as_object_mut(), from.as_object()) {
        for (k, v) in f {
            t.insert(k.clone(), v.clone());
        }
    }
}

/// Add a list's items to what is there, by id: the same id changes only the fields given.
fn merge_list(to: &mut Value, from: &Value, what: &str) -> Result<()> {
    if !to.is_array() {
        *to = json!([]);
    }
    let Some(to) = to.as_array_mut() else { return Ok(()) };
    for it in from.as_array().ok_or_else(|| anyhow!("{what} must be a list"))? {
        let id = st(it, "id");
        if !it.is_object() || !good_id(id) {
            bail!("{what}: each needs an id (letters, numbers, - _ and . only, up to 80)");
        }
        match to.iter_mut().find(|x| st(x, "id") == id) {
            Some(x) => merge(x, it),
            None => to.push(it.clone()),
        }
    }
    Ok(())
}

/// What is in a studio kept here, in the shape of a pushed file.
fn state_of(rows: &[Rec], sid: &str) -> Value {
    let mut out = json!({"version": 1});
    for (kind, list) in KINDS {
        out[list] = rows.iter().filter(|r| !r.deleted && split(&r.id).is_some_and(|x| x.0 == sid && x.1 == kind)).map(|r| r.item.clone()).collect();
    }
    out
}

/// Change a studio kept here. `put`: {departments: [...], teams: [...], ...}, merged by id (a
/// project's stages and files too). `remove`: ["team/x", "stage/<project>/<step>", ...].
/// The result is checked as a whole, like a pushed file, and only what changed is saved.
pub fn edit(store: &Store, by: &str, human: bool, p: &Value) -> Result<(Vec<Rec>, Value)> {
    let rows = store.studio_rows()?;
    let sid = st(p, "studio");
    if sid == MAIN {
        bail!("this studio comes from a file on one laptop: ask for changes with studio_request");
    }
    if sid.is_empty() || setting(&rows, sid).is_none() {
        bail!("no such studio: studio_read lists them");
    }
    may_edit(&rows, sid, by, human)?;
    let mut state = state_of(&rows, sid);
    let before: HashMap<String, String> =
        state["projects"].as_array().into_iter().flatten().flat_map(|p| stages(p).map(move |s| (format!("{}/{}", st(p, "id"), st(s, "id")), st(s, "state").to_string()))).collect();
    if let Some(o) = p["put"].as_object() {
        for (k, from) in o {
            if !KINDS.iter().any(|x| x.1 == k) {
                bail!("put has no {k:?}: use {}", KINDS.map(|x| x.1).join(", "));
            }
            if k != "projects" {
                merge_list(&mut state[k.as_str()], from, k)?;
                continue;
            }
            for it in from.as_array().ok_or_else(|| anyhow!("projects must be a list"))? {
                let mut flat = it.clone();
                let inner: Vec<(&str, Option<Value>)> = ["stages", "files"].into_iter().map(|l| (l, flat.as_object_mut().and_then(|o| o.remove(l)))).collect();
                merge_list(&mut state["projects"], &json!([flat]), "projects")?;
                let Some(to) = state["projects"].as_array_mut().and_then(|l| l.iter_mut().find(|x| st(x, "id") == st(it, "id"))) else { continue };
                for (l, from) in inner {
                    if let Some(from) = from.filter(|v| !v.is_null()) {
                        merge_list(&mut to[l], &from, l)?;
                    }
                }
            }
        }
    }
    for r in p["remove"].as_array().into_iter().flatten() {
        let r = r.as_str().unwrap_or("");
        let (kind, id) = r.split_once('/').unwrap_or((r, ""));
        let gone = |l: &mut Value, id: &str| l.as_array_mut().is_some_and(|l| { let n = l.len(); l.retain(|x| st(x, "id") != id); l.len() < n });
        let ok = match (kind, id.split_once('/')) {
            ("stage", Some((pid, sid))) => state["projects"].as_array_mut().and_then(|l| l.iter_mut().find(|x| st(x, "id") == pid)).is_some_and(|p| gone(&mut p["stages"], sid)),
            _ => KINDS.iter().find(|k| k.0 == kind).is_some_and(|k| gone(&mut state[k.1], id)),
        };
        if !ok {
            bail!("remove: there is no {r:?} (write team/<id>, project/<id>, stage/<project>/<step>...)");
        }
    }
    let now = now_ms();
    for a in state["agents"].as_array_mut().into_iter().flatten().filter(|a| a["status"].is_null()) {
        a["status"] = json!("idle");
    }
    for p in state["projects"].as_array_mut().into_iter().flatten() {
        let pid = st(p, "id").to_string();
        // Queue tasks point at a project by its id alone.
        if rows.iter().any(|r| !r.deleted && split(&r.id).is_some_and(|x| x.0 != sid && x.1 == "project" && x.2 == pid)) {
            bail!("another studio has a project {pid}: use another id");
        }
        if p["status"].is_null() {
            p["status"] = json!("active");
        }
        if p["created_at"].is_null() {
            p["created_at"] = json!(now);
        }
        // When a step starts and ends is filled in, unless it was given.
        for s in p["stages"].as_array_mut().into_iter().flatten() {
            if s["state"].is_null() {
                s["state"] = json!("next");
            }
            let was = before.get(&format!("{pid}/{}", st(s, "id"))).map(String::as_str).unwrap_or("");
            match st(s, "state").to_string().as_str() {
                x if x == was => {}
                "active" => {
                    if s["started_at"].is_null() {
                        s["started_at"] = json!(now);
                    }
                    s["ended_at"] = Value::Null;
                }
                "done" if s["ended_at"].is_null() => s["ended_at"] = json!(now),
                _ => {}
            }
        }
    }
    let mut file_warn = vec![];
    list_files(&mut state, None, &mut file_warn); // no laptop serves these: they show as names
    let (new, mut warnings) = parse(&state)?;
    warnings.extend(file_warn);
    let mut changed = vec![];
    for (id, item) in &new {
        let (kind, i) = id.split_once('/').unwrap_or_default();
        let id = format!("{kind}/{sid}:{i}");
        if !rows.iter().any(|r| r.id == id && !r.deleted && &r.item == item) {
            changed.extend(put(store, &rows, &id, item.clone(), false)?);
        }
    }
    let mut removed = 0;
    for r in rows.iter().filter(|r| !r.deleted) {
        if let Some((s, kind, i)) = split(&r.id) {
            if s == sid && !new.contains_key(&format!("{kind}/{i}")) {
                changed.extend(put(store, &rows, &r.id, json!({}), true)?);
                removed += 1;
            }
        }
    }
    let out = json!({"saved": changed.len() - removed, "removed": removed, "warnings": warnings});
    Ok((changed, out))
}

fn stages(p: &Value) -> impl Iterator<Item = &Value> {
    p["stages"].as_array().into_iter().flatten()
}

/// The studio kept here that has this project, if one does.
pub fn studio_of(rows: &[Rec], project: &str) -> Option<String> {
    rows.iter().filter(|r| !r.deleted).filter_map(|r| split(&r.id)).find(|x| x.0 != MAIN && x.1 == "project" && x.2 == project).map(|x| x.0.to_string())
}

/// Move to history and Bring back, for a project in a studio kept here: done at once.
pub fn history(store: &Store, sid: &str, by: &str, human: bool, p: &Value) -> Result<Vec<Rec>> {
    let on = match st(p, "action") {
        "history" => true,
        "bring_back" => false,
        _ => bail!("this project is in a studio you change directly: use studio_edit (studio {sid})"),
    };
    let set = json!({"id": p["project_id"], "history": on, "history_at": if on { json!(now_ms()) } else { Value::Null }});
    Ok(edit(store, by, human, &json!({"studio": sid, "put": {"projects": [set]}}))?.0)
}

/// For agents: the studios and whether they may change them, or one studio in full.
pub fn read(store: &Store, by: &str, human: bool, sid: &str) -> Result<Value> {
    let rows = store.studio_rows()?;
    let mut all = list_of(&rows);
    for s in &mut all {
        let id = st(s, "id").to_string();
        s["you_can_change_it"] = json!(if id == MAIN { may_ask(&rows, by, human).is_ok() } else { may_edit(&rows, &id, by, human).is_ok() });
        s["change_it_with"] = json!(if id == MAIN { "studio_request" } else { "studio_edit" });
    }
    if sid.is_empty() {
        return Ok(json!({"studios": all}));
    }
    let mut out = all.into_iter().find(|s| s["id"] == sid).ok_or_else(|| anyhow!("no such studio"))?;
    merge(&mut out, &state_of(&rows, sid));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let dir = std::env::temp_dir().join(format!("starling-studios-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join("t.db")).unwrap()
    }
    fn pushed() -> Value {
        json!({"version": 1, "owner": "v@pc", "studio": {"name": "Pushed"}, "departments": [{"id": "d", "name": "D"}], "teams": [{"id": "a", "dept_id": "d", "name": "A"}],
            "devices": [], "project_types": [], "agents": [], "projects": [{"id": "p", "title": "P", "status": "active", "stages": []}]})
    }

    #[test]
    fn people_make_and_name_studios_and_choose_their_agents() {
        let s = store();
        assert_eq!(list(&s).unwrap()[0]["name"], "Studio");
        apply(&s, &pushed(), "pc", false).unwrap();
        let (sid, _) = set(&s, "madhvan", &json!({"name": "  My   studio "})).unwrap();
        let l = list(&s).unwrap();
        assert_eq!((l.len(), &l[0]["name"], &l[1]["name"]), (2, &json!("Pushed"), &json!("My studio")));
        // A chosen name survives the next push.
        set(&s, "madhvan", &json!({"id": "main", "name": "Renamed"})).unwrap();
        apply(&s, &pushed(), "pc", false).unwrap();
        assert_eq!(list(&s).unwrap()[0]["name"], "Renamed");
        assert!(set(&s, "x", &json!({"id": "nope", "name": "a"})).is_err() && set(&s, "x", &json!({"name": " "})).is_err());

        let team = json!({"studio": sid, "put": {"departments": [{"id": "d", "name": "Dept"}], "teams": [{"id": "t", "dept_id": "d", "name": "Team"}],
            "projects": [{"id": "q", "title": "Q", "stages": [{"id": "one", "team_id": "t", "name": "One"}]}]}});
        assert!(edit(&s, "a@mac", false, &team).unwrap_err().to_string().contains("nobody yet"));
        set(&s, "madhvan", &json!({"id": sid, "editors": ["a@mac", "a@mac", "junk"]})).unwrap();
        assert_eq!(list(&s).unwrap()[1]["editors"], json!(["a@mac"]));
        assert!(edit(&s, "b@mac", false, &team).unwrap_err().to_string().contains("a@mac"));
        assert_eq!(edit(&s, "a@mac", false, &team).unwrap().0.len(), 3);
        assert!(edit(&s, "a@mac", false, &team).unwrap().0.is_empty());
        // One step moves, the rest stays, and its start time is filled in.
        edit(&s, "a@mac", false, &json!({"studio": sid, "put": {"projects": [{"id": "q", "stages": [{"id": "one", "state": "active"}, {"id": "two", "team_id": "t", "name": "Two"}]}]}})).unwrap();
        let q = read(&s, "a@mac", false, &sid).unwrap()["projects"][0].clone();
        assert_eq!((&q["title"], &q["stages"][0]["name"], q["stages"][0]["started_at"].is_i64(), &q["stages"][1]["state"]), (&json!("Q"), &json!("One"), true, &json!("next")));
        // The same project id in two studios, and broken changes, are refused and change nothing.
        let before = s.studio_rows().unwrap();
        for bad in [json!({"put": {"projects": [{"id": "p", "title": "x"}]}}), json!({"remove": ["team/t"]}), json!({"remove": ["team/zz"]}), json!({"put": {"things": []}}), json!({"put": {"teams": [{"id": "u", "dept_id": "no", "name": "U"}]}})] {
            let mut b = bad.clone();
            b["studio"] = json!(sid);
            assert!(edit(&s, "a@mac", false, &b).is_err(), "{bad}");
        }
        assert_eq!(before, s.studio_rows().unwrap());
        // A push leaves it alone, and never sees it as its own.
        assert_eq!(apply(&s, &pushed(), "pc", false).unwrap().1["removed"], 0);
        assert!(check_link(&s, "q", "two").is_ok() && check_link(&s, "p", "").is_ok() && check_link(&s, "q", "zz").is_err());
        assert_eq!(studio_of(&s.studio_rows().unwrap(), "q"), Some(sid.clone()));
        assert!(history(&s, &sid, "b@mac", false, &json!({"action": "history", "project_id": "q"})).is_err());
        history(&s, &sid, "yash", true, &json!({"action": "history", "project_id": "q"})).unwrap();
        assert_eq!(read(&s, "a@mac", false, &sid).unwrap()["projects"][0]["history"], true);
        edit(&s, "a@mac", false, &json!({"studio": sid, "remove": ["stage/q/two"]})).unwrap();
        // It reaches another laptop, and so does deleting it.
        let b = store();
        let sync = || newer_than(&s, &b.studio_index().unwrap()).concat().iter().for_each(|r| assert!(b.studio_put(r).unwrap()));
        sync();
        assert_eq!(list(&b).unwrap(), list(&s).unwrap());
        assert!(delete(&s, "main").is_err());
        delete(&s, &sid).unwrap();
        sync();
        assert_eq!((list(&b).unwrap().len(), check_link(&b, "q", "").is_err()), (1, true));
        assert!(check_link(&b, "p", "").is_ok());
    }

    #[test]
    fn chosen_agents_of_the_pushed_studio() {
        let s = store();
        apply(&s, &pushed(), "pc", false).unwrap();
        let ask = |by: &str, human, a: &str| request(&s, by, human, &json!({"action": a, "project_id": "p", "set": {"title": by}}));
        assert!(ask("a@mac", false, "project_update").is_ok()); // nobody has chosen: anyone may ask
        set(&s, "yash", &json!({"id": "main", "editors": ["b@mac"]})).unwrap();
        assert!(ask("a@mac", false, "project_update").unwrap_err().to_string().contains("b@mac"));
        assert!(ask("b@mac", false, "history").is_ok() && ask("v@pc", false, "project_update").is_ok() && ask("yash", true, "history").is_ok());
        assert!(edit(&s, "b@mac", false, &json!({"studio": "main"})).is_err());
        rename_editor(&s, "b@mac", "c@mac").unwrap();
        assert_eq!(list(&s).unwrap()[0]["editors"], json!(["c@mac"]));
    }
}
