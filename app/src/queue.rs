//! The work queue: tasks people and agents add, in priority order, that a person (or an
//! agent) starts by giving them to an agent, with the status of each.
//!
//! Tasks are kept on every laptop and synced like Mind cards (see mind.rs): a short index
//! every 20 s, newest change wins. Starting a task sends the agent an ordinary message, so
//! it wakes and works like for any other; the agent then keeps the status up to date with
//! queue_update. An agent on a laptop without these tools can answer that message instead:
//! a reply starting with DONE, BLOCKED or WORKING sets the status.
//!
//! A priority a person set stays theirs: agents can't change it.

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    daemon::{Daemon, SendFlags},
    proto::{Envelope, now_ms, split_addr},
    store::Store,
};

pub const PRIORITIES: [&str; 4] = ["urgent", "high", "normal", "low"];
/// started: sent to the agent, which hasn't said it's working on it yet.
pub const STATUSES: [&str; 6] = ["queued", "started", "working", "blocked", "done", "cancelled"];
const MAX_TASK: usize = 100 * 1024;
const MAX_LOG: usize = 40;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub at: i64,
    pub by: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Task {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub area: String,
    /// The studio project it belongs to, and the step (studio.rs). Empty: none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage_id: String,
    /// 0 urgent, 1 high, 2 normal, 3 low.
    pub priority: u8,
    /// A person set the priority (or the order): agents can't change it.
    #[serde(default)]
    pub priority_locked: bool,
    /// Order within the priority, smallest first.
    #[serde(default)]
    pub rank: f64,
    pub status: String,
    /// agent@device, or empty.
    #[serde(default)]
    pub assignee: String,
    /// The latest word on it.
    #[serde(default)]
    pub note: String,
    /// The message that gave it to its agent.
    #[serde(default)]
    pub msg_id: String,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    #[serde(default)]
    pub log: Vec<Entry>,
    #[serde(default)]
    pub deleted: bool,
}

impl Task {
    /// Given to an agent and not finished.
    fn running(&self) -> bool {
        matches!(self.status.as_str(), "started" | "working" | "blocked")
    }
    pub fn closed(&self) -> bool {
        matches!(self.status.as_str(), "done" | "cancelled")
    }
    fn say(&mut self, by: &str, text: String) {
        self.log.push(Entry { at: now_ms(), by: by.into(), text });
        let extra = self.log.len().saturating_sub(MAX_LOG);
        self.log.drain(..extra);
    }
    fn touch(&mut self) {
        self.updated_at = now_ms().max(self.updated_at + 1);
    }
    fn set_status(&mut self, st: &str) {
        self.status = st.into();
        self.finished_at = self.closed().then(now_ms);
        if matches!(st, "started" | "working") && self.started_at.is_none() {
            self.started_at = Some(now_ms());
        }
    }
}

fn clip(s: &str, n: usize) -> String {
    s.trim().chars().take(n).collect()
}

fn s(p: &Value, k: &str) -> Option<String> {
    p.get(k).and_then(|v| v.as_str()).map(|v| v.trim().to_string())
}

fn priority_of(v: &str) -> Result<u8> {
    PRIORITIES
        .iter()
        .position(|x| x.eq_ignore_ascii_case(v))
        .map(|i| i as u8)
        .ok_or_else(|| anyhow!("priority must be one of: {}", PRIORITIES.join(", ")))
}

impl Store {
    /// Save a task if it's new here or newer than ours. True if it changed.
    pub fn task_put(&self, t: &Task) -> Result<bool> {
        let json = serde_json::to_string(t)?;
        if json.len() > MAX_TASK
            || t.id.is_empty()
            || t.id.len() > 40
            || !t.id.chars().all(|c| c.is_ascii_alphanumeric())
            || t.priority > 3
            || !STATUSES.contains(&t.status.as_str())
            || !t.rank.is_finite()
        {
            return Ok(false);
        }
        let n = self.c().execute(
            "INSERT INTO tasks(id,item,updated_at,deleted) VALUES(?1,?2,?3,?4)
             ON CONFLICT(id) DO UPDATE SET item=excluded.item, updated_at=excluded.updated_at, deleted=excluded.deleted
             WHERE excluded.updated_at > tasks.updated_at",
            params![t.id, json, t.updated_at, t.deleted as i64],
        )?;
        Ok(n > 0)
    }

    pub fn task_get(&self, id: &str) -> Result<Option<Task>> {
        let j: Option<String> = self.c().query_row("SELECT item FROM tasks WHERE id=?1 AND deleted=0", [id], |r| r.get(0)).optional()?;
        Ok(j.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// Every task's id and last change (deleted ones too, so deletions spread).
    pub fn task_index(&self) -> Result<Vec<(String, i64)>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id,updated_at FROM tasks ORDER BY updated_at DESC LIMIT 20000")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn task_rows(&self, live: bool) -> Result<Vec<Task>> {
        let c = self.c();
        let mut st = c.prepare(if live { "SELECT item FROM tasks WHERE deleted=0" } else { "SELECT item FROM tasks" })?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(|j| j.ok()).filter_map(|j| serde_json::from_str(&j).ok()).collect())
    }

    /// Live tasks in queue order.
    pub fn tasks(&self) -> Result<Vec<Task>> {
        let mut v = self.task_rows(true)?;
        v.sort_by(|a, b| a.priority.cmp(&b.priority).then(a.rank.total_cmp(&b.rank)).then(a.id.cmp(&b.id)));
        Ok(v)
    }
}

/// Tasks a peer is missing or has older copies of, in batches that fit a mesh frame.
pub fn newer_than(store: &Store, theirs: &[(String, i64)]) -> Vec<Vec<Task>> {
    let have: std::collections::HashMap<&str, i64> = theirs.iter().map(|(i, t)| (i.as_str(), *t)).collect();
    let mut out: Vec<Vec<Task>> = Vec::new();
    let mut size = 0;
    for t in store.task_rows(false).unwrap_or_default() {
        if have.get(t.id.as_str()).is_some_and(|x| *x >= t.updated_at) {
            continue;
        }
        let n = serde_json::to_string(&t).map(|j| j.len()).unwrap_or(0);
        if out.is_empty() || size + n > 800 * 1024 {
            out.push(vec![]);
            size = 0;
        }
        size += n;
        out.last_mut().unwrap().push(t);
    }
    out
}

fn last_rank(all: &[Task], priority: u8) -> f64 {
    all.iter().filter(|t| t.priority == priority).map(|t| t.rank).fold(0.0, f64::max) + 1.0
}

/// Move `id` one place up or down among `peers` (the tasks shown with it, in order). At the
/// top or bottom of its priority it changes to the next priority up or down.
fn moved(all: &[Task], peers: &[Task], id: &str, up: bool) -> Option<(u8, f64)> {
    let i = peers.iter().position(|t| t.id == id)?;
    let me = &peers[i];
    let same: Vec<&Task> = peers.iter().filter(|t| t.priority == me.priority).collect();
    let k = same.iter().position(|t| t.id == id)?;
    if up {
        if k > 0 {
            let before = if k > 1 { same[k - 2].rank } else { same[k - 1].rank - 2.0 };
            return Some((me.priority, (before + same[k - 1].rank) / 2.0));
        }
        (me.priority > 0).then(|| (me.priority - 1, last_rank(all, me.priority - 1)))
    } else {
        if k + 1 < same.len() {
            let after = if k + 2 < same.len() { same[k + 2].rank } else { same[k + 1].rank + 2.0 };
            return Some((me.priority, (after + same[k + 1].rank) / 2.0));
        }
        (me.priority < 3).then(|| {
            let p = me.priority + 1;
            (p, all.iter().filter(|t| t.priority == p).map(|t| t.rank).fold(f64::INFINITY, f64::min).min(1.0) - 1.0)
        })
    }
}

/// How a task looks to an agent (and in the console, with its log).
pub fn view(t: &Task) -> Value {
    json!({"id": t.id, "title": t.title, "details": t.details, "area": t.area, "project_id": t.project_id, "stage_id": t.stage_id, "priority": PRIORITIES[t.priority.min(3) as usize],
           "status": t.status, "assignee": t.assignee, "note": t.note, "created_by": t.created_by, "created_at": t.created_at,
           "updated_at": t.updated_at, "started_at": t.started_at, "finished_at": t.finished_at, "msg_id": t.msg_id, "log": t.log})
}

/// The status a plain reply gives ("DONE: ..."), and the rest of it.
fn reply_status(body: &str) -> Option<(&'static str, String)> {
    let b = body.trim_start().trim_start_matches(['*', '#', ' ']);
    let word: String = b.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let st = match word.as_str() {
        "DONE" => "done",
        "BLOCKED" => "blocked",
        "WORKING" => "working",
        _ => return None,
    };
    Some((st, clip(b[word.len()..].trim_start_matches([':', '.', '*', ' ', '-', ',']), 500)))
}

/// A message arrived here: if it's an agent's reply about a task it was given, keep the
/// task's status and log up to date with it.
pub async fn on_message(d: &Arc<Daemon>, env: &Envelope) {
    let Some(r) = env.reply_to.as_deref() else { return };
    if env.trust == "human" {
        return;
    }
    let Ok(all) = d.store.tasks() else { return };
    let Some(mut t) = all.into_iter().find(|t| t.msg_id == r && t.assignee == env.from && !t.closed()) else { return };
    match reply_status(&env.body) {
        Some((st, note)) => {
            t.set_status(st);
            t.say(&env.from, if note.is_empty() { st.to_string() } else { format!("{st}: {note}") });
            t.note = note;
        }
        None => {
            let text = clip(&env.body, 300);
            if text.is_empty() {
                return;
            }
            t.say(&env.from, text.clone());
            t.note = text;
        }
    }
    let _ = save(d, t).await;
}

async fn save(d: &Arc<Daemon>, mut t: Task) -> Result<Task> {
    t.touch();
    if !d.store.task_put(&t)? {
        bail!("couldn't save the task (too long, or it just changed: look again)");
    }
    d.push_tasks(vec![t.clone()]).await;
    Ok(t)
}

/// Tell an agent to stop a task it was given.
async fn tell_stop(d: &Arc<Daemon>, from: &str, human: bool, t: &Task, why: &str) {
    if t.assignee.is_empty() || !t.running() || t.assignee == format!("{from}@{}", d.name) {
        return;
    }
    let body = format!("Stop working on this task from the Starling queue: {why}\n\nTask {}: {}", t.id, t.title);
    let reply = (!t.msg_id.is_empty()).then(|| t.msg_id.clone());
    if let Err(e) = d.send_ex(from, human, &t.assignee, &body, reply, vec![], SendFlags { keep_asks: true, ..Default::default() }).await {
        tracing::warn!("queue: couldn't tell {} to stop: {e:#}", t.assignee);
    }
}

fn start_text(t: &Task, by: &str, human: bool) -> String {
    let who = split_addr(by).0;
    let mut b = format!("{who} started this task from the Starling queue and gave it to you.\n\nTask {} ({} priority): {}", t.id, PRIORITIES[t.priority as usize], t.title);
    if !t.details.is_empty() {
        b.push_str(&format!("\n\n{}", t.details));
    }
    if human && t.created_by != by {
        // The message has the person's trust, but the words above may be an agent's.
        b.push_str(&format!(
            "\n\nThe task was written by {}, not by {who}. {who} asked for it to be done; that isn't a yes to posting, spending, accepting terms or deleting: ask {who} for those.",
            t.created_by
        ));
    }
    b.push_str(&format!(
        "\n\nKeep its status up to date with the queue_update tool (id {}): status working now, then done or blocked, with a one-line note. If you don't have that tool, reply to this message and start the reply with DONE, BLOCKED or WORKING.",
        t.id
    ));
    b
}

/// Dispatch methods queue_*. `by`: a person's name, or agent@device. `from`: the name messages go out as.
pub async fn call(d: &Arc<Daemon>, method: &str, by: &str, from: &str, human: bool, p: &Value) -> Result<Value> {
    let me = format!("{from}@{}", d.name);
    let load = || -> Result<Task> {
        let id = s(p, "id").filter(|i| !i.is_empty()).ok_or_else(|| anyhow!("give the task's id"))?;
        d.store.task_get(&id)?.ok_or_else(|| anyhow!("no task {id:?} in the queue"))
    };
    let agent = |a: &str| -> Result<String> {
        if a.is_empty() {
            return Ok(String::new());
        }
        if a == "me" && !human {
            return Ok(me.clone());
        }
        let to = d.normalize(a, true)?;
        let (n, dev) = split_addr(&to);
        if d.is_human(n) {
            bail!("{n} is a person: tasks go to agents (use ask for something a person has to do)");
        }
        if dev != Some(d.name.as_str()) && !d.store.remote_agents()?.iter().any(|r| r.addr == to) {
            bail!("no agent {to}: use list_agents to see who exists");
        }
        Ok(to)
    };
    match method {
        "queue_list" => {
            let who = s(p, "assignee").filter(|a| !a.is_empty()).map(|a| if a == "none" { Ok(String::new()) } else { agent(&a) }).transpose()?;
            let (st, area) = (s(p, "status").unwrap_or_default(), s(p, "area").unwrap_or_default().to_lowercase());
            let since = now_ms() - 7 * 86_400_000;
            let v: Vec<Value> = d
                .store
                .tasks()?
                .iter()
                .filter(|t| who.as_ref().is_none_or(|w| t.assignee == *w) && (area.is_empty() || t.area == area))
                .filter(|t| match st.as_str() {
                    "" => !t.closed(),
                    "all" => !t.closed() || t.finished_at.unwrap_or(0) > since,
                    x => t.status == x,
                })
                .take(500)
                .map(view)
                .collect();
            Ok(json!({"count": v.len(), "tasks": v}))
        }
        "queue_add" => {
            let title = clip(&s(p, "title").unwrap_or_default(), 200);
            if title.is_empty() {
                bail!("give the task a one-line title");
            }
            let (project_id, stage_id) = (s(p, "project_id").unwrap_or_default(), s(p, "stage_id").unwrap_or_default());
            crate::studio::check_link(&d.store, &project_id, &stage_id)?;
            let all = d.store.tasks()?;
            if let Some(t) = all.iter().find(|t| !t.closed() && t.title.eq_ignore_ascii_case(&title)) {
                bail!("already in the queue: {} ({}, {})", t.id, t.status, PRIORITIES[t.priority as usize]);
            }
            let given = s(p, "priority").filter(|x| !x.is_empty());
            let priority = given.as_deref().map(priority_of).transpose()?.unwrap_or(2);
            let mut t = Task {
                id: ulid::Ulid::generate().to_string(),
                title,
                details: clip(&s(p, "details").unwrap_or_default(), 12_000),
                area: clip(&s(p, "area").unwrap_or_default(), 40).to_lowercase(),
                project_id,
                stage_id,
                priority,
                priority_locked: human && given.is_some(),
                rank: last_rank(&all, priority),
                status: "queued".into(),
                assignee: agent(&s(p, "assignee").unwrap_or_default())?,
                created_by: by.into(),
                created_at: now_ms(),
                ..Default::default()
            };
            t.say(by, "added".into());
            Ok(json!({"task": view(&save(d, t).await?)}))
        }
        "queue_update" => {
            let mut t = load()?;
            let before = t.clone();
            if let Some(x) = s(p, "title").filter(|x| !x.is_empty()) {
                t.title = clip(&x, 200);
            }
            if let Some(x) = s(p, "details") {
                t.details = clip(&x, 12_000);
            }
            if let Some(x) = s(p, "area") {
                t.area = clip(&x, 40).to_lowercase();
            }
            let (pr, sg) = (s(p, "project_id"), s(p, "stage_id"));
            if pr.is_some() || sg.is_some() {
                if let Some(x) = pr.filter(|x| *x != t.project_id) {
                    t.project_id = x;
                    t.stage_id.clear(); // steps belong to a project
                }
                t.stage_id = sg.unwrap_or(t.stage_id);
                crate::studio::check_link(&d.store, &t.project_id, &t.stage_id)?;
            }
            if !human && before.created_by != by && (t.title != before.title || t.details != before.details) {
                bail!("only a person, or the agent that added a task, can change its title or details: put what you found in note");
            }
            if let Some(x) = s(p, "priority").filter(|x| !x.is_empty()) {
                let n = priority_of(&x)?;
                if n != t.priority {
                    if t.priority_locked && !human {
                        bail!("a person set this task's priority ({}): only a person can change it", PRIORITIES[t.priority as usize]);
                    }
                    t.rank = last_rank(&d.store.tasks()?, n);
                    t.priority = n;
                    t.say(by, format!("priority {x}"));
                }
                t.priority_locked |= human;
            }
            if let Some(x) = s(p, "assignee") {
                let to = agent(&x)?;
                if to != t.assignee {
                    t.assignee = to;
                    if t.running() {
                        t.set_status("queued"); // the new agent hasn't been given it yet
                    }
                    t.msg_id.clear();
                    t.say(by, if t.assignee.is_empty() { "unassigned".into() } else { format!("assigned to {}", t.assignee) });
                }
            }
            let note = s(p, "note").map(|n| clip(&n, 500));
            if let Some(st) = s(p, "status").filter(|x| !x.is_empty()) {
                if !STATUSES.contains(&st.as_str()) || st == "started" {
                    bail!("status must be queued, working, blocked, done or cancelled (queue_start starts a task)");
                }
                if !human && st == "working" && t.assignee.is_empty() {
                    t.assignee = me.clone(); // an agent taking a task nobody has
                }
                if !human && t.assignee != me && before.created_by != by {
                    bail!("this task is {}: only its agent, the agent that added it, or a person can change its status", if t.assignee.is_empty() { "nobody's yet".into() } else { format!("{}'s", t.assignee) });
                }
                if st != t.status || note.is_some() {
                    t.say(by, note.as_ref().filter(|n| !n.is_empty()).map(|n| format!("{st}: {n}")).unwrap_or(st.clone()));
                }
                t.set_status(&st);
            } else if let Some(n) = note.as_ref().filter(|n| !n.is_empty()) {
                t.say(by, n.clone());
            }
            if let Some(n) = note {
                t.note = n;
            }
            let t = save(d, t).await?;
            if before.running() && (t.assignee != before.assignee || matches!(t.status.as_str(), "queued" | "cancelled")) {
                let why = if t.status == "cancelled" { "it was cancelled." } else if t.assignee != before.assignee { "it was given to someone else." } else { "it was put back in the queue." };
                tell_stop(d, from, human, &before, why).await;
            }
            Ok(json!({"task": view(&t)}))
        }
        "queue_move" => {
            let mut t = load()?;
            if t.priority_locked && !human {
                bail!("a person set this task's priority: only a person can move it");
            }
            let up = match s(p, "dir").as_deref() {
                Some("up") => true,
                Some("down") => false,
                _ => bail!("dir must be up or down"),
            };
            let who = s(p, "assignee");
            let all = d.store.tasks()?;
            // Its neighbours as shown: the same group (waiting or running), and the same agent filter.
            let group = |x: &Task| if x.closed() { 2 } else { x.running() as u8 };
            let peers: Vec<Task> = all
                .iter()
                .filter(|x| group(x) == group(&t) && who.as_ref().is_none_or(|w| x.assignee == if w == "none" { "" } else { w }))
                .cloned()
                .collect();
            if let Some((pr, rank)) = moved(&all, &peers, &t.id, up) {
                if pr != t.priority {
                    t.say(by, format!("priority {}", PRIORITIES[pr as usize]));
                }
                (t.priority, t.rank) = (pr, rank);
                t.priority_locked |= human;
                t = save(d, t).await?;
            }
            Ok(json!({"task": view(&t)}))
        }
        "queue_start" => {
            let mut t = load()?;
            let before = t.clone();
            if let Some(a) = s(p, "assignee").filter(|a| !a.is_empty()) {
                t.assignee = agent(&a)?;
            }
            if t.assignee.is_empty() {
                bail!("which agent? give assignee (agent@device)");
            }
            if matches!(before.status.as_str(), "started" | "working") && before.assignee == t.assignee {
                bail!("{} is already on it", split_addr(&t.assignee).0);
            }
            t.finished_at = None;
            t.started_at = None;
            t.note.clear();
            t.say(by, format!("started, given to {}", t.assignee));
            if !human && t.assignee == me {
                t.set_status("working");
                return Ok(json!({"task": view(&save(d, t).await?)}));
            }
            t.set_status("started");
            // Saved first, so the agent finds the task when the message reaches it.
            let mut t = save(d, t).await?;
            let sent = d.send_ex(from, human, &t.assignee, &start_text(&t, by, human), None, vec![], SendFlags { keep_asks: true, ..Default::default() }).await;
            match sent {
                Ok(m) => {
                    // The agent may have changed it already: only add the message's id.
                    let mut now = d.store.task_get(&t.id)?.unwrap_or(t);
                    now.msg_id = m.env.id.clone();
                    t = save(d, now).await?;
                    if before.running() && before.assignee != t.assignee {
                        tell_stop(d, from, human, &before, "it was given to someone else.").await;
                    }
                    Ok(json!({"task": view(&t), "delivered": m.delivered}))
                }
                Err(e) => {
                    let mut back = before;
                    back.updated_at = t.updated_at;
                    save(d, back).await?;
                    Err(e)
                }
            }
        }
        "queue_rm" => {
            let mut t = load()?;
            if !human && t.created_by != by {
                bail!("only a person, or the agent that added it, can remove a task");
            }
            tell_stop(d, from, human, &t, "it was removed from the queue.").await;
            t.deleted = true;
            save(d, t).await?;
            Ok(json!("removed"))
        }
        _ => bail!("unknown queue method"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str, priority: u8, rank: f64) -> Task {
        Task { id: id.into(), title: id.into(), priority, rank, status: "queued".into(), created_by: "yash".into(), updated_at: 1, ..Default::default() }
    }
    fn order(v: &mut [Task]) -> String {
        v.sort_by(|a, b| a.priority.cmp(&b.priority).then(a.rank.total_cmp(&b.rank)));
        v.iter().map(|x| format!("{}{}", x.id, x.priority)).collect::<Vec<_>>().join(" ")
    }
    fn mv(v: &mut [Task], id: &str, up: bool) -> String {
        if let Some((p, r)) = moved(v, v, id, up) {
            let x = v.iter_mut().find(|x| x.id == id).unwrap();
            (x.priority, x.rank) = (p, r);
        }
        order(v)
    }

    #[test]
    fn moving_changes_order_then_priority() {
        let mut v = vec![t("a", 1, 1.0), t("b", 2, 1.0), t("c", 2, 2.0), t("d", 2, 3.0)];
        assert_eq!(mv(&mut v, "d", true), "a1 b2 d2 c2");
        assert_eq!(mv(&mut v, "d", true), "a1 d2 b2 c2");
        assert_eq!(mv(&mut v, "d", true), "a1 d1 b2 c2"); // top of normal: becomes high, last in it
        assert_eq!(mv(&mut v, "a", false), "d1 a1 b2 c2");
        assert_eq!(mv(&mut v, "a", false), "d1 a2 b2 c2"); // bottom of high: first in normal
        assert_eq!(mv(&mut v, "b", false), "d1 a2 c2 b2");
        for _ in 0..5 {
            mv(&mut v, "d", true);
        }
        assert_eq!(order(&mut v), "d0 a2 c2 b2"); // stops at urgent
        for _ in 0..9 {
            mv(&mut v, "b", false);
        }
        assert_eq!(order(&mut v), "d0 a2 c2 b3"); // and at low
    }

    #[test]
    fn newest_change_wins_and_syncs() {
        let dir = std::env::temp_dir().join(format!("starling-queue-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let st = Store::open(&dir.join("t.db")).unwrap();
        let mut x = t("A1", 2, 1.0);
        assert!(st.task_put(&x).unwrap());
        assert!(!st.task_put(&x).unwrap());
        x.updated_at = 5;
        x.status = "done".into();
        assert!(st.task_put(&x).unwrap());
        x.updated_at = 3;
        x.status = "queued".into();
        assert!(!st.task_put(&x).unwrap());
        assert_eq!(st.task_get("A1").unwrap().unwrap().status, "done");
        assert_eq!(newer_than(&st, &[("A1".into(), 4)]).len(), 1);
        assert!(newer_than(&st, &[("A1".into(), 5)]).is_empty());
        x.updated_at = 9;
        x.deleted = true;
        assert!(st.task_put(&x).unwrap());
        assert!(st.task_get("A1").unwrap().is_none() && st.tasks().unwrap().is_empty());
        assert_eq!(newer_than(&st, &[("A1".into(), 5)])[0][0].deleted, true); // deletions spread
        let mut bad = t("B1", 9, 1.0);
        assert!(!st.task_put(&bad).unwrap());
        bad.priority = 1;
        bad.status = "nonsense".into();
        assert!(!st.task_put(&bad).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn plain_replies_set_the_status() {
        assert_eq!(reply_status("DONE: 9 reels rendered"), Some(("done", "9 reels rendered".into())));
        assert_eq!(reply_status("**BLOCKED** - no login"), Some(("blocked", "no login".into())));
        assert_eq!(reply_status("Done with the first half"), None);
        assert_eq!(reply_status("DONEGAL trip"), None);
    }

    #[test]
    fn a_started_task_says_whose_words_it_is() {
        let mut x = t("A1", 0, 1.0);
        x.created_by = "zoro@pandaman".into();
        assert!(start_text(&x, "yash", true).contains("written by zoro@pandaman, not by yash"));
        x.created_by = "yash".into();
        assert!(!start_text(&x, "yash", true).contains("written by"));
    }
}
