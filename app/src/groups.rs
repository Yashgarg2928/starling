//! A human's own groups of chats in the console: a name, a colour and the chats in it.
//! Each human has their own, the same on every laptop and phone: the whole list is one record,
//! and the newest one wins. Agents never see them.

use std::collections::HashSet;

use anyhow::{Result, bail};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::store::Store;

pub const COLORS: [&str; 8] = ["blue", "teal", "green", "yellow", "orange", "red", "pink", "purple"];
const MAX_GROUPS: usize = 50;
const MAX_CHATS: usize = 1000;
const MAX_NAME: usize = 40;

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
        if !COLORS.contains(&g.color.as_str()) {
            bail!("no colour {:?}", g.color);
        }
        g.chats.retain(|c| c.len() <= 200 && c.contains('@') && seen.insert(c.clone()));
    }
    if seen.len() > MAX_CHATS {
        bail!("too many chats in groups (the most is {MAX_CHATS})");
    }
    Ok(list)
}

/// A renamed agent keeps its group. True if it was in one.
pub fn rename(list: &mut [Group], old: &str, new: &str) -> bool {
    if !list.iter().any(|g| g.chats.iter().any(|c| c == old)) {
        return false;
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
        let mut st = c.prepare("SELECT human,groups,updated_at FROM chat_groups ORDER BY human")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)))?;
        Ok(rows
            .filter_map(|r| r.ok())
            .map(|(human, j, updated_at)| Groups { human, groups: serde_json::from_str(&j).unwrap_or_default(), updated_at })
            .collect())
    }

    pub fn groups_of(&self, human: &str) -> Result<Groups> {
        Ok(self.all_groups()?.into_iter().find(|g| g.human == human).unwrap_or_else(|| Groups { human: human.into(), groups: vec![], updated_at: 0 }))
    }

    /// Keep the newest (ties: the same one on every laptop). True if it changed.
    pub fn merge_groups(&self, g: &Groups) -> Result<bool> {
        let n = self.c().execute(
            "INSERT INTO chat_groups(human,groups,updated_at) VALUES(?1,?2,?3)
             ON CONFLICT(human) DO UPDATE SET groups=excluded.groups, updated_at=excluded.updated_at
             WHERE excluded.updated_at > chat_groups.updated_at
                OR (excluded.updated_at = chat_groups.updated_at AND excluded.groups > chat_groups.groups)",
            params![g.human, serde_json::to_string(&g.groups)?, g.updated_at],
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
        assert!(clean(vec![g("a", "A", "red;}", &[])]).is_err());
        assert!(clean(vec![g("a", "A", "red", &[]), g("a", "B", "red", &[])]).is_err());
        assert!(clean(vec![g("a\"", "A", "red", &[])]).is_err());
    }

    #[test]
    fn newest_groups_win_and_follow_a_rename() {
        let dir = std::env::temp_dir().join(format!("starling-test-groups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(&dir.join("t.db")).unwrap();
        assert_eq!(st.groups_of("yash").unwrap().updated_at, 0);
        let mut a = Groups { human: "yash".into(), groups: vec![g("a", "Video", "blue", &["old@mac", "z@pc"])], updated_at: 5 };
        assert!(st.merge_groups(&a).unwrap());
        assert!(!st.merge_groups(&a).unwrap());
        assert!(!st.merge_groups(&Groups { groups: vec![], updated_at: 4, ..a.clone() }).unwrap());
        assert!(st.groups_of("madhvan").unwrap().groups.is_empty());
        assert!(!rename(&mut a.groups, "nobody@mac", "new@mac"));
        assert!(rename(&mut a.groups, "old@mac", "new@mac"));
        a.updated_at = 6;
        assert!(st.merge_groups(&a).unwrap());
        assert_eq!(st.groups_of("yash").unwrap().groups[0].chats, vec!["new@mac", "z@pc"]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
