//! A human's own groups of chats in the console: a name, a colour and the chats in it.
//! Each human has their own, the same on every laptop and phone: the whole list is one record,
//! and the newest one wins. Chats can also sit under another chat (`under`): those follow it.
//! Agents can arrange them too, with the chat_groups tools.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Result, bail};
use serde_json::Value;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::store::Store;

pub const COLORS: [&str; 8] = ["blue", "teal", "green", "yellow", "orange", "red", "pink", "purple"];
/// One of COLORS, or any colour of the person's own as #rrggbb. It goes into the page's styles, so nothing else.
fn is_color(c: &str) -> bool {
    COLORS.contains(&c) || c.strip_prefix('#').is_some_and(|h| h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()))
}
const MAX_GROUPS: usize = 50;
const MAX_CHATS: usize = 1000;
const MAX_NAME: usize = 40;
/// How many chats can sit above one.
const MAX_DEPTH: usize = 5;
/// A chat -> the chat it sits under.
pub type Under = BTreeMap<String, String>;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub color: String,
    /// agent@device, each in one group only.
    #[serde(default)]
    pub chats: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Groups {
    pub human: String,
    /// In the order they are shown.
    pub groups: Vec<Group>,
    #[serde(default)]
    pub under: Under,
    /// The person's own order of chats. The ones not in it come after, by name.
    #[serde(default)]
    pub order: Vec<String>,
    /// 0: none saved yet.
    pub updated_at: i64,
}

/// Check a list of groups and tidy it: names trimmed, a chat kept only in the first group that has it.
pub fn clean(mut list: Vec<Group>) -> Result<Vec<Group>> {
    if list.len() > MAX_GROUPS {
        bail!("too many groups (the most is {MAX_GROUPS})");
    }
    let (mut ids, mut seen) = (HashSet::new(), HashSet::new());
    for g in &mut list {
        g.name = g.name.split_whitespace().collect::<Vec<_>>().join(" ");
        if g.name.is_empty() || g.name.chars().count() > MAX_NAME {
            bail!("give the group a name, up to {MAX_NAME} letters");
        }
        if g.id.is_empty() || g.id.len() > 40 || !g.id.chars().all(|c| c.is_ascii_alphanumeric()) || !ids.insert(g.id.clone()) {
            bail!("bad group id {:?}", g.id);
        }
        g.color.make_ascii_lowercase();
        if !is_color(&g.color) {
            bail!("no colour {:?}", g.color);
        }
        g.chats.retain(|c| c.len() <= 200 && c.contains('@') && seen.insert(c.clone()));
    }
    if seen.len() > MAX_CHATS {
        bail!("too many chats in groups (the most is {MAX_CHATS})");
    }
    Ok(list)
}

/// Check which chat sits under which (no loops). A chat under another is in that one's group,
/// so it is taken out of its own.
pub fn clean_under(list: &mut [Group], mut under: Under) -> Result<Under> {
    under.retain(|c, p| [&*c, &*p].iter().all(|a| a.len() <= 200 && a.contains('@')));
    if under.len() > MAX_CHATS {
        bail!("too many chats under others (the most is {MAX_CHATS})");
    }
    for c in under.keys() {
        let (mut at, mut n) = (c, 0);
        while let Some(p) = under.get(at) {
            n += 1;
            if p == c {
                bail!("{c} can't be under itself");
            }
            if n > MAX_DEPTH {
                bail!("too many levels: a chat can have up to {MAX_DEPTH} above it");
            }
            at = p;
        }
    }
    for g in list {
        g.chats.retain(|c| !under.contains_key(c));
    }
    Ok(under)
}

/// Each chat once.
pub fn clean_order(mut order: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    order.retain(|c| c.len() <= 200 && c.contains('@') && seen.insert(c.clone()));
    order.truncate(MAX_CHATS);
    order
}

/// The chat at the top, above this one (itself if it isn't under any).
fn top<'a>(under: &'a Under, mut at: &'a str) -> &'a str {
    for _ in 0..=MAX_DEPTH {
        let Some(p) = under.get(at) else { break };
        at = p;
    }
    at
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(String::from).collect()
}

/// An agent's change, merged into what is there: {groups: [{id or name, name, color, add, remove}],
/// under: {chat: parent, or "" to take it out}, order: [chats, first to last], remove_groups: [id or name]}. `addr` checks an
/// address and gives it in full. Groups and chats that aren't named stay as they are.
pub fn edit(g: &mut Groups, p: &Value, new_id: impl Fn() -> String, addr: impl Fn(&str) -> Result<String>) -> Result<()> {
    let find = |l: &[Group], k: &str| l.iter().position(|g| g.id == k).or_else(|| l.iter().position(|g| g.name.to_lowercase() == k.trim().to_lowercase()));
    for k in strings(&p["remove_groups"]) {
        let Some(i) = find(&g.groups, &k) else { bail!("no group {k:?}") };
        g.groups.remove(i);
    }
    for x in p["groups"].as_array().into_iter().flatten() {
        let (id, name) = (x["id"].as_str().unwrap_or_default(), x["name"].as_str().unwrap_or_default());
        let i = match find(&g.groups, if id.is_empty() { name } else { id }) {
            Some(i) => i,
            None if !id.is_empty() => bail!("no group {id:?}: leave id out to make a new one"),
            None => {
                let color = COLORS.iter().find(|c| !g.groups.iter().any(|g| g.color == **c)).unwrap_or(&COLORS[0]);
                g.groups.push(Group { id: new_id(), name: name.into(), color: color.to_string(), chats: vec![] });
                g.groups.len() - 1
            }
        };
        if !name.is_empty() {
            g.groups[i].name = name.into();
        }
        if let Some(c) = x["color"].as_str() {
            g.groups[i].color = c.into();
        }
        for a in strings(&x["remove"]) {
            let a = addr(&a)?;
            g.groups[i].chats.retain(|c| *c != a);
        }
        for a in strings(&x["add"]) {
            let a = addr(&a)?;
            g.under.remove(&a);
            g.groups.iter_mut().for_each(|g| g.chats.retain(|c| *c != a));
            g.groups[i].chats.push(a);
        }
    }
    for (c, p) in p["under"].as_object().into_iter().flatten() {
        let c = addr(c)?;
        match p.as_str().unwrap_or_default() {
            "" => {
                // It stays in the group it was shown in.
                let t = top(&g.under, &c).to_string();
                if g.under.remove(&c).is_some()
                    && let Some(i) = g.groups.iter().position(|g| g.chats.contains(&t))
                {
                    g.groups[i].chats.push(c);
                }
            }
            p => {
                let p = addr(p)?;
                g.under.insert(c, p);
            }
        }
    }
    // The ones given go first, in this order; the rest keep theirs.
    let first = strings(&p["order"]).iter().map(|a| addr(a)).collect::<Result<Vec<_>>>()?;
    g.order = clean_order(first.into_iter().chain(std::mem::take(&mut g.order)).collect());
    g.groups = clean(std::mem::take(&mut g.groups))?;
    g.under = clean_under(&mut g.groups, std::mem::take(&mut g.under))?;
    Ok(())
}

/// A renamed agent keeps its place. True if it had one.
pub fn rename(g: &mut Groups, old: &str, new: &str) -> bool {
    let sorted = g.order.iter().any(|c| c == old);
    if sorted {
        g.order.retain(|c| c != new);
        g.order.iter_mut().filter(|c| *c == old).for_each(|c| *c = new.to_string());
    }
    let nested = g.under.iter().any(|(c, p)| c == old || p == old);
    if nested {
        let swap = |a: String| if a == old { new.to_string() } else { a };
        g.under = std::mem::take(&mut g.under).into_iter().map(|(c, p)| (swap(c), swap(p))).filter(|(c, p)| c != p).collect();
    }
    let list = &mut g.groups;
    if !list.iter().any(|g| g.chats.iter().any(|c| c == old)) {
        return nested || sorted;
    }
    for g in list {
        g.chats.retain(|c| c != new);
        for c in g.chats.iter_mut().filter(|c| *c == old) {
            *c = new.to_string();
        }
    }
    true
}

impl Store {
    pub fn all_groups(&self) -> Result<Vec<Groups>> {
        let c = self.c();
        let mut st = c.prepare("SELECT human,groups,under,sort,updated_at FROM chat_groups ORDER BY human")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get(4)?)))?;
        Ok(rows
            .filter_map(|r| r.ok())
            .map(|(human, j, u, o, updated_at)| Groups {
                human,
                groups: serde_json::from_str(&j).unwrap_or_default(),
                under: serde_json::from_str(&u).unwrap_or_default(),
                order: serde_json::from_str(&o).unwrap_or_default(),
                updated_at,
            })
            .collect())
    }

    pub fn groups_of(&self, human: &str) -> Result<Groups> {
        Ok(self.all_groups()?.into_iter().find(|g| g.human == human).unwrap_or_else(|| Groups { human: human.into(), groups: vec![], under: Under::new(), order: vec![], updated_at: 0 }))
    }

    /// Keep the newest (ties: the same one on every laptop). True if it changed.
    pub fn merge_groups(&self, g: &Groups) -> Result<bool> {
        let n = self.c().execute(
            "INSERT INTO chat_groups(human,groups,under,sort,updated_at) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(human) DO UPDATE SET groups=excluded.groups, under=excluded.under, sort=excluded.sort, updated_at=excluded.updated_at
             WHERE excluded.updated_at > chat_groups.updated_at
                OR (excluded.updated_at = chat_groups.updated_at AND excluded.groups > chat_groups.groups)",
            params![g.human, serde_json::to_string(&g.groups)?, serde_json::to_string(&g.under)?, serde_json::to_string(&g.order)?, g.updated_at],
        )?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(id: &str, name: &str, color: &str, chats: &[&str]) -> Group {
        Group { id: id.into(), name: name.into(), color: color.into(), chats: chats.iter().map(|c| c.to_string()).collect() }
    }

    #[test]
    fn groups_are_checked() {
        let l = clean(vec![g("a", "  Video   work ", "blue", &["x@mac", "x@mac", "junk"]), g("b", "Store", "red", &["x@mac", "y@pc"])]).unwrap();
        assert_eq!((l[0].name.as_str(), l[0].chats.len()), ("Video work", 1));
        assert_eq!(l[1].chats, vec!["y@pc"]);
        assert!(clean(vec![g("a", " ", "blue", &[])]).is_err());
        assert_eq!(clean(vec![g("a", "A", "#1A2b3C", &[])]).unwrap()[0].color, "#1a2b3c");
        for bad in ["red;}", "#12345", "#1234567", "#12345g", "#1234é", "123456", ""] {
            assert!(clean(vec![g("a", "A", bad, &[])]).is_err(), "{bad}");
        }
        assert!(clean(vec![g("a", "A", "red", &[]), g("a", "B", "red", &[])]).is_err());
        assert!(clean(vec![g("a\"", "A", "red", &[])]).is_err());
    }

    #[test]
    fn chats_sit_under_chats() {
        let u = |l: &[(&str, &str)]| l.iter().map(|(c, p)| (c.to_string(), p.to_string())).collect::<Under>();
        let mut l = vec![g("a", "A", "red", &["x@m", "y@m"])];
        assert_eq!(clean_under(&mut l, u(&[("y@m", "x@m"), ("junk", "x@m")])).unwrap().len(), 1);
        assert_eq!(l[0].chats, vec!["x@m"]);
        assert!(clean_under(&mut l, u(&[("x@m", "x@m")])).is_err());
        assert!(clean_under(&mut l, u(&[("x@m", "y@m"), ("y@m", "z@m"), ("z@m", "x@m")])).is_err());
        // A loop further up, which this chat isn't part of.
        assert!(clean_under(&mut l, u(&[("a@m", "x@m"), ("x@m", "y@m"), ("y@m", "x@m")])).is_err());
        assert!(clean_under(&mut l, u(&[("1@m", "2@m"), ("2@m", "3@m"), ("3@m", "4@m"), ("4@m", "5@m"), ("5@m", "6@m"), ("6@m", "7@m")])).is_err());
    }

    #[test]
    fn agents_edit_by_merging() {
        let addr = |a: &str| if a.starts_with("no") { bail!("no agent {a}") } else { Ok(format!("{}@m", a.trim_end_matches("@m"))) };
        let mut x = Groups { human: "yash".into(), groups: vec![g("a", "Video", "blue", &["x@m", "y@m"])], under: Under::new(), order: vec![], updated_at: 1 };
        let mut go = |p: Value| edit(&mut x, &p, || "new1".into(), addr).map(|_| x.clone());
        let r = go(serde_json::json!({"groups": [{"name": "Store", "add": ["y"]}], "under": {"k": "x"}})).unwrap();
        assert_eq!((r.groups[0].chats.join(","), r.groups[1].chats.join(","), r.groups[1].color.as_str()), ("x@m".into(), "y@m".into(), "teal"));
        assert_eq!(r.under["k@m"], "x@m");
        let r = go(serde_json::json!({"groups": [{"name": "store", "color": "#ABCDEF"}], "under": {"k": ""}})).unwrap();
        assert_eq!((r.groups.len(), r.groups[1].color.as_str(), r.under.len()), (2, "#abcdef", 0));
        assert_eq!(r.groups[0].chats, vec!["x@m", "k@m"]);
        let r = go(serde_json::json!({"remove_groups": ["Video"]})).unwrap();
        assert_eq!(r.groups.len(), 1);
        assert!(go(serde_json::json!({"groups": [{"id": "zz", "name": "Q"}]})).is_err());
        assert!(go(serde_json::json!({"under": {"k": "nobody"}})).is_err());
        go(serde_json::json!({"order": ["k", "x"]})).unwrap();
        assert_eq!(go(serde_json::json!({"order": ["x", "y"]})).unwrap().order, vec!["x@m", "y@m", "k@m"]);
    }

    #[test]
    fn newest_groups_win_and_follow_a_rename() {
        let dir = std::env::temp_dir().join(format!("starling-test-groups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(&dir.join("t.db")).unwrap();
        assert_eq!(st.groups_of("yash").unwrap().updated_at, 0);
        let mut a = Groups { human: "yash".into(), groups: vec![g("a", "Video", "blue", &["old@mac", "z@pc"])], under: Under::from([("k@mac".into(), "old@mac".into())]), order: vec!["z@pc".into(), "old@mac".into()], updated_at: 5 };
        assert!(st.merge_groups(&a).unwrap());
        assert!(!st.merge_groups(&a).unwrap());
        assert!(!st.merge_groups(&Groups { groups: vec![], updated_at: 4, ..a.clone() }).unwrap());
        assert!(st.groups_of("madhvan").unwrap().groups.is_empty());
        assert!(!rename(&mut a, "nobody@mac", "new@mac"));
        assert!(rename(&mut a, "old@mac", "new@mac"));
        a.updated_at = 6;
        assert!(st.merge_groups(&a).unwrap());
        assert_eq!(st.groups_of("yash").unwrap().groups[0].chats, vec!["new@mac", "z@pc"]);
        assert_eq!(st.groups_of("yash").unwrap().under["k@mac"], "new@mac");
        assert_eq!(st.groups_of("yash").unwrap().order, vec!["z@pc", "new@mac"]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
