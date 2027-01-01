//! Local API: newline-delimited JSON over a Unix socket (mode 0600, same user only)
//! on macOS/Linux, or a named pipe on Windows (local clients only).
//!
//! Every request carries a token:
//! - the device owner token (CLI) acts as the default human `me` and may administer
//!   the device (and act as any human with `"as"`),
//! - a human token (console) acts as that named human (yash, madhvan, ...),
//! - an agent token acts as that agent.
//! The daemon sets `from` itself, so nobody can impersonate anyone.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::{
    daemon::Daemon,
    paths::{Paths, new_token, write_private},
    proto::*,
    store::LocalAgent,
};

#[derive(Serialize, Deserialize)]
pub struct Req {
    pub token: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone)]
pub enum Caller {
    /// The device owner token: human `me`, plus device administration.
    Owner,
    /// A named human (console sign-in).
    Human(String),
    Agent(String),
}

impl Caller {
    /// The human this caller acts as (None for agents).
    pub fn human(&self) -> Option<&str> {
        match self {
            Caller::Owner => Some(DEFAULT_HUMAN),
            Caller::Human(h) => Some(h),
            Caller::Agent(_) => None,
        }
    }
}

/// Any local byte stream: a Unix socket or a Windows named pipe.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

#[cfg(unix)]
pub async fn serve(d: Arc<Daemon>) -> Result<()> {
    if let Err(e) = default_auto_wake(&d) {
        tracing::warn!("auto-wake defaults: {e:#}");
    }
    use tokio::net::UnixListener;
    let sock = d.paths.socket();
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).with_context(|| format!("binding {}", sock.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    }
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(serve_conn(d.clone(), stream));
    }
}

#[cfg(windows)]
pub async fn serve(d: Arc<Daemon>) -> Result<()> {
    if let Err(e) = default_auto_wake(&d) {
        tracing::warn!("auto-wake defaults: {e:#}");
    }
    use tokio::net::windows::named_pipe::ServerOptions;
    let name = d.paths.pipe_name();
    // first_pipe_instance: fail instead of sharing the name with another process
    // (e.g. a second daemon, or something squatting the name).
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&name)
        .with_context(|| format!("creating {name} (is another Starling daemon already running?)"))?;
    loop {
        server.connect().await?;
        let conn = server;
        server = ServerOptions::new().reject_remote_clients(true).create(&name)?;
        tokio::spawn(serve_conn(d.clone(), conn));
    }
}

async fn serve_conn<S: Io + 'static>(d: Arc<Daemon>, stream: S) {
    let (r, mut w) = tokio::io::split(stream);
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let resp = match serde_json::from_str::<Req>(&line) {
            Ok(req) => match handle(&d, req).await {
                Ok(v) => json!({"ok": true, "result": v}),
                Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
            },
            Err(e) => json!({"ok": false, "error": format!("bad request: {e}")}),
        };
        let mut s = resp.to_string();
        s.push('\n');
        if w.write_all(s.as_bytes()).await.is_err() {
            break;
        }
    }
}

pub fn auth(d: &Daemon, token: &str) -> Result<Caller> {
    let owner = std::fs::read_to_string(d.paths.owner_token()).unwrap_or_default();
    if !owner.trim().is_empty() && token == owner.trim() {
        return Ok(Caller::Owner);
    }
    if let Some(h) = d.human_by_token(token) {
        return Ok(Caller::Human(h));
    }
    if let Some(a) = d.store.agent_by_token(token)? {
        return Ok(Caller::Agent(a.name));
    }
    bail!("invalid token")
}

fn s(p: &Value, k: &str) -> Option<String> {
    p.get(k).and_then(|v| v.as_str()).map(|s| s.to_string())
}

fn owner_only(c: &Caller) -> Result<()> {
    match c {
        Caller::Owner => Ok(()),
        _ => bail!("only the device owner (the CLI on that laptop) can do that"),
    }
}

/// The calling chat (its session id in `session`) is an older chat this agent moved away from.
fn moved_away(d: &Daemon, agent: &str, p: &Value) -> Result<bool> {
    // The chat's session id, or the one its hooks reported for these processes.
    let pids: Vec<u32> = p.get("pids").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_u64()).map(|v| v as u32).collect()).unwrap_or_default();
    let Some(sid) = s(p, "session").filter(|x| !x.is_empty()).or_else(|| d.resolve_pids(&pids).1) else { return Ok(false) };
    Ok(d.store.agent(agent)?.and_then(|a| a.claude_session).is_some_and(|cur| cur != sid))
}

/// A sent message's status for the sender.
fn status_of(m: &crate::store::StoredMsg) -> String {
    if m.delivered {
        "delivered".to_string()
    } else if let Some(e) = m.error.as_ref().filter(|e| e.starts_with("refused")) {
        format!("failed: {e}")
    } else {
        "queued: the device isn't reachable right now; it will be delivered automatically when it is".to_string()
    }
}

/// Signing is personal: a named person signed in as themselves (not an agent, not `me`).
fn signer_name(who: &str, is_human: bool) -> Result<String> {
    if !is_human || who == DEFAULT_HUMAN {
        bail!("signing needs a person signed in as themselves");
    }
    Ok(who.to_string())
}

fn human_only(c: &Caller) -> Result<()> {
    match c {
        Caller::Agent(_) => bail!("only a human can do that"),
        _ => Ok(()),
    }
}

pub async fn handle(d: &Arc<Daemon>, req: Req) -> Result<Value> {
    let caller = auth(d, &req.token)?;
    dispatch(d, &caller, &req.method, &req.params).await
}

pub async fn dispatch(d: &Arc<Daemon>, caller: &Caller, method: &str, p: &Value) -> Result<Value> {
    let (who, is_human) = match caller {
        // The owner may act as a named human ("as"), e.g. `starling send --as yash`.
        Caller::Owner => match s(p, "as").filter(|a| !a.is_empty()) {
            Some(a) if d.is_human(&a) => (a, true),
            Some(a) => bail!("no human named {a:?} (humans: {})", d.human_names().join(", ")),
            None => (DEFAULT_HUMAN.to_string(), true),
        },
        Caller::Human(h) => (h.clone(), true),
        Caller::Agent(a) => (a.clone(), false),
    };
    let my_addr = format!("{who}@{}", d.name);
    if let Caller::Agent(a) = caller
        && method != "heartbeat"
    {
        d.touch(a); // real activity (a heartbeat only means "session open")
    }
    Ok(match method {
        "heartbeat" => {
            let Caller::Agent(a) = caller else { bail!("only agents send heartbeats") };
            if moved_away(d, a, p)? {
                return Ok(json!({"moved": true}));
            }
            d.heartbeat(a);
            if let Some(pids) = p.get("pids").and_then(|v| v.as_array()) {
                d.link_pids(pids.iter().filter_map(|v| v.as_u64()).map(|v| v as u32), Some(a), None);
            }
            json!("ok")
        }
        "rename" => {
            let Caller::Agent(a) = caller else { bail!("only an agent renames itself (a human: starling agent rename <old> <new>)") };
            let new = s(p, "name").ok_or_else(|| anyhow!("give the new name"))?;
            let addr = d.rename_agent(a, &new).await?;
            json!({"name": split_addr(&addr).0, "address": addr,
                   "note": format!("Renamed. You are {addr} now. Messages to {a}@{} still reach you, and your history includes your messages under the old name.", d.name)})
        }
        "leave" => {
            let Caller::Agent(a) = caller else { bail!("only agents can leave") };
            d.forget_online(a);
            if p.get("remove").and_then(|v| v.as_bool()).unwrap_or(false) {
                remove_agent(d, a).await?;
                json!("removed: this agent no longer exists")
            } else {
                d.store.set_agent_session(a, None)?;
                json!("left: the agent stays on the mesh (messages queue for it) but this chat is no longer attached")
            }
        }
        "whoami" => json!({
            "moved": if let Caller::Agent(a) = caller { moved_away(d, a, p)? } else { false },
            "address": my_addr, "device": d.name, "device_id": d.id().to_string(),
            "human": if is_human { Some(&who) } else { None },
            "owner": matches!(caller, Caller::Owner),
            "paused": d.paused.load(std::sync::atomic::Ordering::SeqCst),
            "notice": d.notice_for(if let Caller::Agent(a) = caller { Some(a.as_str()) } else { None }),
        }),
        "list_agents" => {
            let local: Vec<Value> = d
                .store
                .agents()?
                .iter()
                .map(|a| json!({"address": format!("{}@{}", a.name, d.name), "status": d.agent_status(a), "description": a.description, "activity": a.activity, "device": d.name}))
                .collect();
            let now = now_ms();
            let remote: Vec<Value> = d
                .store
                .remote_agents()?
                .iter()
                .map(|r| {
                    let stale = now - r.updated_at > 90_000;
                    json!({"address": r.addr, "status": if stale { "device offline (messages will queue)".to_string() } else { r.status.clone() }, "description": r.description, "activity": r.activity, "device": r.device})
                })
                .collect();
            // Humans are mesh-wide: send to the bare name ("yash"); `me` reaches whoever is around.
            let humans: Vec<Value> = d
                .human_names()
                .into_iter()
                .map(|h| json!({"name": h, "address": h, "note": if h == DEFAULT_HUMAN { "default human (any of the team)" } else { "" }}))
                .collect();
            let all: Vec<Value> = [local, remote].concat();
            json!({"agents": all, "humans": humans})
        }
        "describe_self" => {
            let Caller::Agent(a) = caller else { bail!("only agents have descriptions") };
            d.store.set_agent_description(a, &s(p, "description").unwrap_or_default())?;
            d.push_directory().await;
            json!("ok")
        }
        "set_activity" => {
            let Caller::Agent(a) = caller else { bail!("only agents have an activity") };
            let text: String = s(p, "text").unwrap_or_default().trim().chars().take(200).collect();
            d.store.set_agent_activity(a, &text)?;
            d.push_directory().await;
            json!("ok")
        }
        "send" => {
            let to = s(p, "to").ok_or_else(|| anyhow!("missing 'to'"))?;
            let text = s(p, "text").unwrap_or_default();
            let files: Vec<PathBuf> = p
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).map(PathBuf::from).collect())
                .unwrap_or_default();
            if text.is_empty() && files.is_empty() {
                bail!("nothing to send: give 'text' and/or 'files'");
            }
            let needs_you = p.get("needs_you").and_then(|v| v.as_bool()).unwrap_or(false);
            let forward = s(p, "forward").filter(|f| !f.is_empty());
            let m = d.send_ex(&who, is_human, &to, &text, s(p, "reply_to"), files, crate::daemon::SendFlags { needs_you, forward, ..Default::default() }).await?;
            json!({"id": m.env.id, "to": m.env.to, "status": status_of(&m)})
        }
        // ---------- Asks: typed cards in a person's "Needs you" list (asks.rs) ----------
        "ask" => {
            if is_human {
                bail!("only agents ask; a person answers with answer");
            }
            let to = s(p, "to").ok_or_else(|| anyhow!("missing 'to' (a person's name, e.g. yash)"))?;
            let files: Vec<PathBuf> = p
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).map(PathBuf::from).collect())
                .unwrap_or_default();
            let mut q = p.clone();
            if let Some(o) = q.as_object_mut() {
                // Friendlier names for some fields.
                if let Some(v) = o.remove("id") {
                    o.insert("ref_id".into(), v);
                }
                if let Some(v) = o.get("deadline").and_then(|v| v.as_str()).map(String::from) {
                    o.insert("deadline".into(), json!(crate::asks::parse_deadline(&v, crate::proto::now_ms())?));
                }
                for k in ["steps", "related", "acts"] {
                    if let Some(v) = o.get(k).and_then(|v| v.as_str()).map(String::from) {
                        o.insert(k.into(), json!(v.split(['\n', ',']).map(|x| x.trim()).filter(|x| !x.is_empty()).collect::<Vec<_>>()));
                    }
                }
                if let Some(opts) = o.get_mut("options").and_then(|v| v.as_array_mut()) {
                    for op in opts.iter_mut() {
                        if let Some(t) = op.as_str().map(String::from) {
                            *op = json!({"label": t});
                        }
                    }
                }
            }
            let ask: crate::asks::Ask = serde_json::from_value(q).map_err(|e| anyhow!("bad ask: {e}"))?;
            let mut ask = ask;
            for a in ask.acts.iter_mut() {
                if !a.contains('@') {
                    *a = format!("{a}@{}", d.name);
                }
            }
            let body = crate::asks::Ask { ..ask.clone() };
            let text = body.validate(&files.iter().filter_map(|f| f.file_name().map(|n| n.to_string_lossy().to_string())).collect::<Vec<_>>())?.body();
            let m = d
                .send_ex(&who, false, &to, &text, s(p, "reply_to"), files, crate::daemon::SendFlags { ask: Some(ask), ..Default::default() })
                .await?;
            let a = m.env.ask.as_deref().cloned().unwrap_or_default();
            json!({"id": m.env.id, "ask_id": if a.ref_id.is_empty() { m.env.id.clone() } else { a.ref_id }, "to": m.env.to, "status": status_of(&m),
                   "note": "It is a card in their Needs you list. Their answer comes back as a message replying to this id, ending with a [starling-decision] block; a question about it comes as a message you answer by replying to that question."})
        }
        "asks" => {
            let open_only = p.get("open").and_then(|v| v.as_bool()).unwrap_or(false);
            let from = match s(p, "from").filter(|x| !x.is_empty()) {
                Some(f) if f == "me" => Some(my_addr.clone()),
                Some(f) if !f.contains('@') => Some(format!("{f}@{}", d.name)),
                f => f,
            };
            let human = s(p, "to").filter(|x| !x.is_empty());
            let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(30).clamp(1, 500) as usize;
            let query = s(p, "query").unwrap_or_default().to_lowercase();
            let id = s(p, "id").filter(|x| !x.is_empty());
            let mut list = d.store.asks(open_only, from.as_deref(), human.as_deref(), 5000)?;
            if let Some(id) = &id {
                list.retain(|m| m.env.id == *id || m.env.ask.as_ref().is_some_and(|a| a.ref_id.eq_ignore_ascii_case(id)));
            }
            if !query.is_empty() {
                list.retain(|m| m.env.body.to_lowercase().contains(&query));
            }
            list.truncate(limit);
            let since = list.iter().map(|m| m.env.created_at).min().unwrap_or(0);
            let threads = d.store.ask_threads(since)?;
            let out: Vec<Value> = list
                .iter()
                .map(|m| {
                    let ans: Vec<&crate::store::StoredMsg> = threads.iter().filter(|t| t.env.answer.as_ref().is_some_and(|a| a.ask == m.env.id)).collect();
                    crate::asks::summary(m, &ans)
                })
                .collect();
            json!({"count": out.len(), "asks": out})
        }
        "answer" => {
            if !is_human {
                bail!("only a person answers an ask");
            }
            let id = s(p, "ask").ok_or_else(|| anyhow!("which ask? (its message id)"))?;
            let m = d.store.get_msg(&id)?.ok_or_else(|| anyhow!("no message {id}"))?;
            let ask = m.env.ask.as_deref().cloned().ok_or_else(|| anyhow!("message {id} isn't an ask"))?;
            let a = crate::asks::Answer {
                ask: id.clone(),
                kind: s(p, "kind").unwrap_or_else(|| "answer".into()),
                choice: s(p, "choice").unwrap_or_default(),
                verdict: s(p, "verdict").unwrap_or_default(),
                text: s(p, "text").unwrap_or_default(),
            };
            if a.kind == "context" && a.text.trim().is_empty() {
                bail!("type your question");
            }
            if a.kind == "answer" && a.choice.is_empty() && a.verdict.is_empty() && a.text.trim().is_empty() {
                bail!("nothing to answer with");
            }
            if !a.choice.is_empty() && ask.option(&a.choice).is_none() {
                bail!("no option {:?}", a.choice);
            }
            // Signed with the person's fingerprint or PIN: prepare it here, send with send_signed.
            if p.get("sign").and_then(|v| v.as_bool()).unwrap_or(false) && a.kind != "context" {
                let h = signer_name(&who, is_human)?;
                let text = crate::asks::answer_body(&ask, &id, &a, &h, crate::proto::now_ms(), true);
                let (sid, challenge) = d.sign_prepare(&h, &m.env.from, &text, Some(id.clone()), Some(a))?;
                let rp = s(p, "rp_id").unwrap_or_default();
                let creds: Vec<String> = d.store.trusted_keys()?.into_iter().filter(|k| k.human == h && (rp.is_empty() || k.rp_id == rp)).map(|k| k.cred).collect();
                if creds.is_empty() {
                    bail!("no signing key for you on this device yet");
                }
                d.human_read(&[id]).await.ok();
                return Ok(json!({"id": sid, "challenge": challenge, "creds": creds}));
            }
            let text = crate::asks::answer_body(&ask, &id, &a, &who, crate::proto::now_ms(), false);
            let sent = d.send_ex(&who, true, &m.env.from, &text, Some(id.clone()), vec![], crate::daemon::SendFlags { answer: Some(a.clone()), ..Default::default() }).await?;
            d.answer_copies(&who, &a, &text, None).await;
            d.human_read(&[id]).await.ok();
            json!({"id": sent.env.id, "status": status_of(&sent)})
        }
        // The agent that asked closes its own ask: the person answered in a message, or it no longer applies.
        "ask_close" => {
            if is_human {
                bail!("only the agent that asked closes its ask this way");
            }
            let id = s(p, "id").filter(|x| !x.is_empty()).ok_or_else(|| anyhow!("which ask? (its message id, or your own id for it)"))?;
            let mine = d.store.asks(false, Some(&my_addr), None, 5000)?;
            let m = mine
                .into_iter()
                .find(|m| m.env.id == id || m.env.ask.as_ref().is_some_and(|a| !a.ref_id.is_empty() && a.ref_id.eq_ignore_ascii_case(&id)))
                .ok_or_else(|| anyhow!("no ask {id} of yours"))?;
            if m.resolved {
                bail!("that ask is already closed");
            }
            let ask = m.env.ask.as_deref().cloned().unwrap_or_default();
            let note = s(p, "note").unwrap_or_default();
            let (a, body) = match s(p, "answered_by").filter(|x| !x.is_empty()) {
                Some(mid) => {
                    let w = d.store.get_msg(&mid)?.ok_or_else(|| anyhow!("no message {mid}"))?;
                    crate::asks::check_reported(&m.env, &w.env)?;
                    let choice = s(p, "choice").unwrap_or_default();
                    if !choice.is_empty() && ask.option(&choice).is_none() {
                        bail!("no option {choice:?}");
                    }
                    let a = crate::asks::Answer { ask: m.env.id.clone(), kind: "reported".into(), choice, text: w.env.body.trim().chars().take(4000).collect(), ..Default::default() };
                    let body = format!("Closed \"{}\": you answered it in a message. Taken as: {}", ask.title, ask.decision(&a));
                    (a, body)
                }
                None => {
                    if note.is_empty() {
                        bail!("give answered_by (the id of the person's message that answers it), or a note saying why you're withdrawing it");
                    }
                    let a = crate::asks::Answer { ask: m.env.id.clone(), kind: "withdrawn".into(), text: note.clone(), ..Default::default() };
                    (a, format!("Withdrew \"{}\": {note}", ask.title))
                }
            };
            let sent = d.send_ex(&who, false, &m.env.to, &body, Some(m.env.id.clone()), vec![], crate::daemon::SendFlags { answer: Some(a.clone()), ..Default::default() }).await?;
            json!({"closed": m.env.id, "decision": ask.decision(&a), "told": sent.env.to})
        }
        "history" | "search_history" | "read_message" => central_history(d, caller, &my_addr, method, p)?,
        // ---------- Starling Mind: the library of saved reels, posts, links and files ----------
        "mind_search" | "mind_get" | "mind_add" | "mind_update" | "mind_attach" | "mind_rm" | "mind_facets" => {
            let by = if is_human { d.central_human(&who) } else { my_addr.clone() };
            match method {
                "mind_search" => crate::mind::search(d, p)?,
                "mind_facets" => crate::mind::facets(d)?,
                "mind_get" => {
                    let id = s(p, "id").ok_or_else(|| anyhow!("give the card's id"))?;
                    let it = d.store.mind_get(&id)?.filter(|i| !i.deleted).ok_or_else(|| anyhow!("no card {id:?} in Mind"))?;
                    serde_json::to_value(&it)?
                }
                "mind_add" => {
                    let (it, created) = crate::mind::add(d, &by, p).await?;
                    json!({"created": created, "id": it.id, "card": crate::mind::brief(&it, None),
                           "next": if created { "Fill it in with mind_update (title, summary, key_points, mentions, tags, useful_for, verdict, status=ready)." } else { "Already saved: this is the existing card." }})
                }
                "mind_update" => json!({"card": crate::mind::brief(&crate::mind::update(d, &by, p).await?, None)}),
                "mind_attach" => {
                    let it = crate::mind::attach(d, &by, p).await?;
                    json!({"card": crate::mind::brief(&it, None), "resources": it.resources.iter().map(|r| json!({"kind": r.kind, "title": r.title})).collect::<Vec<_>>()})
                }
                _ => {
                    if !is_human {
                        bail!("only a human can delete a card");
                    }
                    crate::mind::remove(d, &by, p).await?;
                    json!("deleted")
                }
            }
        }
        // ---------- The work queue (queue.rs) ----------
        "queue_list" | "queue_add" | "queue_update" | "queue_move" | "queue_start" | "queue_rm" => {
            let from = if is_human { d.central_human(&who) } else { who.clone() };
            let by = if is_human { from.clone() } else { my_addr.clone() };
            Box::pin(crate::queue::call(d, method, &by, &from, is_human, p)).await?
        }
        // ---------- The studio map (studio.rs) ----------
        "studio_push" => crate::studio::push(d, p).await?,
        "studio_get" => crate::studio::get(d, &s(p, "studio").filter(|x| !x.is_empty()).unwrap_or_else(|| "main".into()))?,
        "studio_read" | "studio_edit" | "studio_set" | "studio_delete" => {
            use crate::studio::studios;
            let by = if is_human { d.central_human(&who) } else { my_addr.clone() };
            if matches!(method, "studio_set" | "studio_delete") {
                human_only(caller)?;
            }
            let (changed, out) = match method {
                "studio_read" => (vec![], studios::read(&d.store, &by, is_human, &s(p, "studio").unwrap_or_default())?),
                "studio_edit" => studios::edit(&d.store, &by, is_human, p)?,
                "studio_set" => {
                    let (id, c) = studios::set(&d.store, &by, p)?;
                    (c, json!({"id": id, "studios": studios::list(&d.store)?}))
                }
                _ => {
                    let c = studios::delete(&d.store, &s(p, "id").unwrap_or_default())?;
                    (c, json!({"studios": studios::list(&d.store)?}))
                }
            };
            let d = d.clone(); // in the background: a click doesn't wait for a sleeping laptop
            tokio::spawn(async move { crate::studio::share(&d, changed).await });
            out
        }
        "studio_request" | "studio_requests" | "studio_answer" => {
            let by = if is_human { d.central_human(&who) } else { my_addr.clone() };
            crate::studio::call(d, method, &by, is_human, p).await?
        }
        // ---------- share keys: sending from other apps' Share menus (an Apple Shortcut) ----------
        "share_keys" => {
            let h = &d.central_human(caller.human().ok_or_else(|| anyhow!("only a human can see share keys"))?);
            let keys: Vec<Value> = d
                .store
                .share_keys()?
                .into_iter()
                .filter(|k| &k.human == h && !k.revoked)
                .map(|k| json!({"id": k.hash[..16].to_string(), "label": k.label, "created_at": k.created_at}))
                .collect();
            json!({"keys": keys})
        }
        "share_key_new" => {
            let h = &d.central_human(caller.human().ok_or_else(|| anyhow!("only a human can make a share key"))?);
            let label: String = s(p, "label").unwrap_or_default().chars().filter(|c| !c.is_control()).take(60).collect();
            let label = if label.trim().is_empty() { "Device".to_string() } else { label.trim().to_string() };
            // Where the device will send to: the phone relay (works from anywhere), else this console.
            let base = match d.relay_base() {
                Some(b) => b,
                None => {
                    let o = s(p, "origin").unwrap_or_default();
                    let o = o.trim_end_matches('/');
                    if !(o.starts_with("http://") || o.starts_with("https://")) || o.len() > 200 {
                        bail!("no phone relay is set up, and no console address was given");
                    }
                    o.to_string()
                }
            };
            let key = format!("starling-share-{}", crate::paths::new_token());
            let now = now_ms();
            let k = crate::proto::ShareKey { hash: crate::proto::hash_token(&key), human: h.to_string(), label: label.clone(), created_at: now, revoked: false, updated_at: now };
            if !d.store.merge_share_key(&k)? {
                bail!("couldn't save the share key");
            }
            d.push_share_keys().await;
            tracing::info!("share key made for {h} ({label})");
            json!({"code": format!("{base}|{key}"), "label": label})
        }
        "share_key_rm" => {
            let h = &d.central_human(caller.human().ok_or_else(|| anyhow!("only a human can remove a share key"))?);
            let id = s(p, "id").unwrap_or_default();
            let mut k = d
                .store
                .share_keys()?
                .into_iter()
                .find(|k| &k.human == h && !k.revoked && id.len() >= 8 && k.hash.starts_with(&id))
                .ok_or_else(|| anyhow!("no such share key"))?;
            k.revoked = true;
            k.updated_at = now_ms();
            d.store.merge_share_key(&k)?;
            d.push_share_keys().await;
            json!("removed")
        }
        "end_thread" => {
            let Caller::Agent(a) = caller else { bail!("only agents end conversations") };
            let id = s(p, "reply_to").or_else(|| s(p, "id")).ok_or_else(|| anyhow!("give reply_to: the id of the last message"))?;
            let m = d.end_thread(a, &id, &s(p, "note").unwrap_or_default()).await?;
            json!({"closed": id, "note_id": m.env.id, "status": "closed: later replies in this conversation won't wake you. Don't send anything else to end it."})
        }
        "inbox" => {
            let unread_only = p.get("unread_only").and_then(|v| v.as_bool()).unwrap_or(true);
            let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).min(200) as usize;
            let mark = p.get("mark_read").and_then(|v| v.as_bool()).unwrap_or(true);
            let msgs = if is_human { d.store.human_inbox(&who, unread_only, limit)? } else { d.store.inbox(&my_addr, unread_only, limit)? };
            let ids: Vec<String> = msgs.iter().map(|m| m.env.id.clone()).collect();
            if mark && is_human {
                d.human_read(&ids).await?;
            } else if mark {
                d.store.mark_read(&ids)?;
            }
            let left = if is_human { d.store.human_unread(&who)? } else { d.store.unread_count(&my_addr)? };
            json!({"messages": msgs, "unread_left": left, "notice": d.notice_for(if let Caller::Agent(a) = caller { Some(a.as_str()) } else { None })})
        }
        "wait" => {
            let timeout = p.get("timeout_s").and_then(|v| v.as_u64()).unwrap_or(300).min(3600);
            // A listener id (from `starling hook --wait`): a newer listener for the same agent,
            // or a new prompt in the chat, makes this one give up (one listener per chat).
            let listener = s(p, "listener");
            if let (Caller::Agent(a), Some(l)) = (caller, &listener) {
                d.set_listener(a, l);
            }
            if let Caller::Agent(a) = caller {
                d.adjust_waiting(a, 1);
            }
            let guard = match (caller, &listener) {
                (Caller::Agent(a), Some(l)) => Some((a.as_str(), l.as_str())),
                _ => None,
            };
            let res = wait_for(d, &my_addr, is_human.then_some(who.as_str()), Duration::from_secs(timeout), guard).await;
            if let Caller::Agent(a) = caller {
                d.adjust_waiting(a, -1);
            }
            let msgs = res?;
            let ids: Vec<String> = msgs.iter().map(|m| m.env.id.clone()).collect();
            if is_human { d.human_read(&ids).await? } else { d.store.mark_read(&ids)? }
            let superseded = guard.is_some_and(|(a, l)| !d.listener_is(a, l));
            json!({"messages": msgs, "timed_out": msgs.is_empty(), "superseded": superseded, "notice": d.notice_for(if let Caller::Agent(a) = caller { Some(a.as_str()) } else { None })})
        }
        // ---------- central AI: chosen by a human only (console or CLI), never by an agent ----------
        "central_get" => {
            human_only(caller)?;
            let h = d.central_human(&who);
            json!({"human": h, "agent": d.store.central(&h)?})
        }
        "central_set" => {
            human_only(caller)?;
            // The owner (CLI) may choose for any human; a signed-in human only for themselves.
            let h = match (caller, s(p, "human").filter(|x| !x.is_empty())) {
                (Caller::Owner, Some(h)) => h,
                _ => d.central_human(&who),
            };
            let agent = d.set_central(&h, &s(p, "agent").unwrap_or_default()).await?;
            json!({"human": h, "agent": if agent.is_empty() { None } else { Some(agent) }})
        }
        // ---------- a human's own groups of chats (console) ----------
        "groups_get" => {
            human_only(caller)?;
            json!(d.store.groups_of(&d.central_human(&who))?)
        }
        "groups_set" => {
            human_only(caller)?;
            let list = serde_json::from_value(p["groups"].clone()).map_err(|e| anyhow!("bad groups: {e}"))?;
            let order = p["order"].as_array().map(|l| l.iter().filter_map(|x| x.as_str()).map(String::from).collect());
            let under = p.get("under").filter(|u| !u.is_null()).map(|u| serde_json::from_value(u.clone())).transpose().map_err(|e| anyhow!("bad groups: {e}"))?;
            json!(d.set_groups(&d.central_human(&who), list, under, order, p["base"].as_i64().unwrap_or(0)).await?)
        }
        // Agents may arrange a person's chats too: only how the list looks, never who can do what.
        "chat_groups" | "chat_groups_edit" => {
            let h = s(p, "human").filter(|x| !x.is_empty()).map(|x| x.to_lowercase()).unwrap_or_else(|| d.central_human(if is_human { &who } else { DEFAULT_HUMAN }));
            let people: Vec<String> = d.human_names().into_iter().filter(|n| n != DEFAULT_HUMAN).collect();
            if !people.contains(&h) && !people.is_empty() {
                bail!("whose chats? Give human: {}", people.join(" or "));
            }
            let g = if method == "chat_groups" { d.store.groups_of(&h)? } else { d.edit_groups(&h, &my_addr, p).await? };
            json!({"human": h, "groups": g.groups, "under": g.under, "order": g.order, "people": people})
        }
        // Does this laptop trust teammates' agents? (Any caller: agents' tools read it.)
        "trust_get" => json!({"team": d.team_trust()}),
        "trust_set" => {
            owner_only(caller)?;
            let on = p.get("on").and_then(|v| v.as_bool()).ok_or_else(|| anyhow!("missing on"))?;
            if on { d.store.set("agent_trust", "team")? } else { d.store.del("agent_trust")? }
            // Claude Code's own prompts: let every chat use the Starling tools without asking.
            let perm = tokio::task::spawn_blocking(move || crate::claude::allow_starling_tools(on)).await?;
            json!({"team": on, "permissions": perm.err().map(|e| format!("{e:#}"))})
        }
        // Full access for woken agents (no permission prompts). Off by default; owner only.
        "full_access_get" => json!({"on": d.full_access()}),
        "full_access_set" => {
            owner_only(caller)?;
            let on = p.get("on").and_then(|v| v.as_bool()).ok_or_else(|| anyhow!("missing on"))?;
            if on { d.store.set("wake_access", "full")? } else { d.store.del("wake_access")? }
            tracing::info!("full access for woken agents turned {}", if on { "on" } else { "off" });
            json!({"on": on})
        }
        "listen_reset" => {
            let Caller::Agent(a) = caller else { bail!("agents only") };
            d.set_listener(a, &crate::paths::new_token());
            json!("ok")
        }
        "message" => {
            let id = s(p, "id").ok_or_else(|| anyhow!("missing id"))?;
            json!(d.store.get_msg(&id)?)
        }
        // ---------- humans (owner or named human) ----------
        "read" => {
            human_only(caller)?;
            let ids: Vec<String> = p
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            d.human_read(&ids).await?;
            json!("ok")
        }
        // ---- signed messages (passkeys) ----
        "sign_prepare" => {
            let h = signer_name(&who, is_human)?;
            let (id, challenge) = d.sign_prepare(&h, &s(p, "to").unwrap_or_default(), &s(p, "text").unwrap_or_default(), s(p, "reply_to"), None)?;
            let rp = s(p, "rp_id").unwrap_or_default();
            let creds: Vec<String> = d.store.trusted_keys()?.into_iter().filter(|k| k.human == h && (rp.is_empty() || k.rp_id == rp)).map(|k| k.cred).collect();
            if creds.is_empty() {
                bail!("no signing key for you on this device yet: add one (tap your name, then Signing)");
            }
            json!({"id": id, "challenge": challenge, "creds": creds})
        }
        "send_signed" => {
            let h = signer_name(&who, is_human)?;
            let sig: crate::sign::Sig = serde_json::from_value(p.get("sig").cloned().unwrap_or_default()).map_err(|_| anyhow!("missing signature"))?;
            let m = d.send_signed(&h, &s(p, "id").unwrap_or_default(), sig).await?;
            json!({"id": m.env.id, "to": m.env.to, "status": status_of(&m)})
        }
        "sign_keys" => {
            let h = signer_name(&who, is_human)?;
            let trusted: std::collections::HashSet<String> = d.store.trusted_keys()?.into_iter().map(|k| k.cred).collect();
            let keys: Vec<Value> = d
                .store
                .sign_keys()?
                .into_iter()
                .map(|(k, _)| {
                    let mine = k.human == h;
                    json!({"cred": k.cred, "human": k.human, "label": k.label, "rp_id": k.rp_id, "added_at": k.added_at,
                           "trusted": trusted.contains(&k.cred), "mine": mine,
                           "challenge": (mine && !trusted.contains(&k.cred)).then(|| crate::sign::challenge(&crate::sign::key_payload(&k)))})
                })
                .collect();
            json!({"keys": keys})
        }
        "sign_key_add" => {
            // Keys come from a browser (the passkey prompt), signed in as that person.
            let Caller::Human(_) = caller else { bail!("add signing keys from the console, signed in as yourself") };
            let h = signer_name(&who, is_human)?;
            let spki = crate::sign::unb64(&s(p, "spki").unwrap_or_default())?;
            let k = crate::sign::SignKey {
                cred: s(p, "cred").unwrap_or_default(),
                human: h.clone(),
                pubkey: crate::sign::b64(&crate::sign::spki_to_point(&spki)?),
                rp_id: s(p, "rp_id").unwrap_or_default(),
                label: s(p, "label").unwrap_or_default().chars().take(80).collect(),
                added_at: crate::proto::now_ms(),
                endorse: None,
            };
            d.store.add_sign_key(&k)?;
            tracing::info!("signing key added for {h} ({})", k.label);
            d.push_sign_keys().await;
            let trusted = d.store.trusted_keys()?.iter().any(|x| x.cred == k.cred);
            json!({"trusted": trusted, "challenge": crate::sign::challenge(&crate::sign::key_payload(&k))})
        }
        // Approve one of your new keys with a key you already trust.
        "sign_key_approve" => {
            let Caller::Human(_) = caller else { bail!("approve keys from the console, signed in as yourself") };
            let h = signer_name(&who, is_human)?;
            let cred = s(p, "cred").unwrap_or_default();
            let sig: crate::sign::Sig = serde_json::from_value(p.get("sig").cloned().unwrap_or_default()).map_err(|_| anyhow!("missing signature"))?;
            let (mut k, _) = d.store.sign_keys()?.into_iter().find(|(k, _)| k.cred == cred && k.human == h).ok_or_else(|| anyhow!("no such key of yours"))?;
            let by = d.store.trusted_keys()?.into_iter().find(|x| x.cred == sig.cred && x.human == h).ok_or_else(|| anyhow!("approve with a key you already trust"))?;
            crate::sign::verify(&sig, &by, &crate::sign::key_payload(&k))?;
            k.endorse = Some(sig);
            d.store.add_sign_key(&k)?;
            tracing::info!("signing key approved for {h} ({})", k.label);
            d.push_sign_keys().await;
            json!({"trusted": d.store.trusted_keys()?.iter().any(|x| x.cred == k.cred)})
        }
        "sign_key_rm" => {
            let h = signer_name(&who, is_human)?;
            let cred = s(p, "cred").unwrap_or_default();
            let mine = d.store.sign_keys()?.into_iter().any(|(k, _)| k.cred == cred && k.human == h);
            if !mine && !matches!(caller, Caller::Owner) {
                bail!("you can only remove your own keys");
            }
            d.store.remove_sign_key(&cred)?;
            tracing::info!("signing key removed by {h}");
            d.push_sign_keys().await;
            json!("removed")
        }
        // What an agent is doing (its transcript, read on its own laptop).
        "work" => {
            human_only(caller)?;
            let addr = s(p, "agent").ok_or_else(|| anyhow!("missing agent"))?;
            match d.work(&addr).await? {
                Some(snap) => json!({"shared": true, "work": snap}),
                None => json!({"shared": false}),
            }
        }
        "work_share_set" => {
            owner_only(caller)?;
            let on = p.get("on").and_then(|v| v.as_bool()).ok_or_else(|| anyhow!("missing on"))?;
            if on { d.store.set("work_share", "on")? } else { d.store.del("work_share")? }
            tracing::info!("sharing agents' work with other laptops turned {}", if on { "on" } else { "off" });
            json!({"on": on})
        }
        // A human dealt with "Needs you" messages (the Done button).
        "resolve" => {
            human_only(caller)?;
            let ids: Vec<String> = p
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            d.resolve(&ids).await?;
            json!("ok")
        }
        "pause" => {
            human_only(caller)?;
            let paused = p.get("paused").and_then(|v| v.as_bool()).unwrap_or(true);
            let all = p.get("all").and_then(|v| v.as_bool()).unwrap_or(true);
            d.set_paused(paused, all, Some(who.clone())).await?;
            json!({"paused": paused, "all_devices": all})
        }
        "login_code" => {
            // A human may make a sign-in code for themself; the owner for anyone.
            human_only(caller)?;
            let for_whom = match caller {
                Caller::Owner => s(p, "name").unwrap_or(who.clone()),
                _ => who.clone(),
            };
            if !d.is_human(&for_whom) {
                bail!("no human named {for_whom:?}");
            }
            let admin = matches!(caller, Caller::Owner) && p.get("admin").and_then(|v| v.as_bool()).unwrap_or(false);
            json!({"name": for_whom, "code": d.login_code(&for_whom, admin), "expires_in_minutes": 10})
        }
        "status" => {
            human_only(caller)?;
            json!({
                "device": d.name, "device_id": d.id().to_string(),
                "paused": d.paused.load(std::sync::atomic::Ordering::SeqCst),
                "paused_by": d.store.get("paused_by")?,
                "humans": d.human_names(),
                "members": d.store.members()?, "outbox": d.store.outbox_len()?,
                "console": std::env::var("STARLING_CONSOLE_BIND").ok().filter(|v| !v.is_empty()).or(d.store.get("console_bind")?).unwrap_or_else(|| crate::console::DEFAULT_BIND.into()),
                "ntfy": d.store.get("ntfy_url")?.is_some(),
                "laptop_human": d.store.get("laptop_human")?,
            })
        }
        "recent" => {
            human_only(caller)?;
            let limit = p.get("limit").and_then(|v| v.as_u64()).unwrap_or(100).min(1000) as usize;
            json!(d.store.recent(limit)?)
        }
        "invite" => {
            owner_only(caller)?;
            json!({"ticket": d.create_invite()?, "expires_in_minutes": 10})
        }
        "join" => {
            owner_only(caller)?;
            let t = s(p, "ticket").ok_or_else(|| anyhow!("missing ticket"))?;
            json!({"members": d.join(&t).await?})
        }
        "members" => {
            owner_only(caller)?;
            json!(d.store.members()?)
        }
        "revoke" => {
            owner_only(caller)?;
            d.revoke(&s(p, "name").ok_or_else(|| anyhow!("missing name"))?).await?;
            json!("revoked")
        }
        // ---------- owner-only ----------
        "human_add" | "human_token" => {
            owner_only(caller)?;
            let name = s(p, "name").ok_or_else(|| anyhow!("missing name"))?;
            let token = d.human_set(&name, method == "human_add").await?;
            json!({"name": name, "token": token})
        }
        "human_rm" => {
            owner_only(caller)?;
            d.human_rm(&s(p, "name").ok_or_else(|| anyhow!("missing name"))?).await?;
            json!("removed")
        }
        "human_ls" => {
            human_only(caller)?;
            json!(d.human_names())
        }
        "agent_add" => {
            owner_only(caller)?;
            let name = s(p, "name").ok_or_else(|| anyhow!("missing name"))?;
            let dir = s(p, "dir").ok_or_else(|| anyhow!("missing dir"))?;
            let a = create_agent(d, &name, &dir, s(p, "spawn"), &s(p, "description").unwrap_or_default()).await?;
            json!({"address": format!("{name}@{}", d.name), "dir": a.dir, "spawn": a.spawn})
        }
        "agent_rename" => {
            owner_only(caller)?;
            let old = s(p, "old").ok_or_else(|| anyhow!("missing old name"))?;
            let new = s(p, "new").ok_or_else(|| anyhow!("missing new name"))?;
            let old = split_addr(old.trim()).0.to_lowercase();
            json!({"address": d.rename_agent(&old, &new).await?})
        }
        "agent_alias" => {
            owner_only(caller)?;
            let old = s(p, "old").ok_or_else(|| anyhow!("missing the old address"))?;
            let remove = p.get("remove").and_then(|v| v.as_bool()).unwrap_or(false);
            let new = if remove { None } else { Some(s(p, "new").ok_or_else(|| anyhow!("missing the new address"))?) };
            d.set_alias(&old, new.as_deref()).await?;
            json!(if remove { "removed" } else { "linked" })
        }
        "agent_aliases" => {
            owner_only(caller)?;
            json!({"aliases": d.store.aliases()?.into_iter().filter(|a| !a.removed).map(|a| json!({"old": a.old, "new": d.store.resolve_alias(&a.old)})).collect::<Vec<_>>()})
        }
        "agent_rm" => {
            owner_only(caller)?;
            remove_agent(d, &s(p, "name").ok_or_else(|| anyhow!("missing name"))?).await?;
            json!("removed")
        }
        // A Claude Code chat joins the mesh as its own agent (called by `starling mcp`,
        // which runs as the same OS user and so may use the owner token).
        "session_join" => {
            owner_only(caller)?;
            let name = s(p, "name").ok_or_else(|| anyhow!("missing name"))?.trim().to_lowercase();
            let session = s(p, "session").filter(|x| !x.is_empty());
            let desc = s(p, "description").unwrap_or_default();
            let created;
            let mut moved_from: Option<String> = None;
            let a = match d.store.agent(&name)? {
                Some(a) => {
                    let other_chat = a.claude_session.is_some() && a.claude_session != session;
                    // Moving an agent to this chat: asked for (move=true), or this chat is a
                    // fork of the agent's chat (carrying on in a copy is the usual reason to fork).
                    let forked = match &session {
                        Some(sid) if other_chat => d.fork_parent(sid).await.as_deref() == Some(name.as_str()),
                        _ => false,
                    };
                    let moving = other_chat && (forked || p.get("move").and_then(|v| v.as_bool()).unwrap_or(false));
                    if d.session_open(&name) && (other_chat || session.is_none()) && !moving {
                        bail!(
                            "{name} is attached to another open chat. If the user wants this chat to carry on as {name}, call join again \
                             with move=true: {name} moves here and the other chat stops getting its messages. Otherwise pick another name."
                        );
                    }
                    if other_chat {
                        moved_from = a.claude_session.clone();
                        if let Some(old) = &moved_from {
                            d.store.set(&format!("left:{old}"), &name)?;
                        }
                        // The old chat's processes, listener and hooks no longer speak for this agent.
                        d.unlink_agent_pids(&name);
                        d.set_listener(&name, &crate::paths::new_token());
                        d.forget_online(&name);
                        tracing::info!("agent {name} moved to another chat{}", if forked { " (a fork of its chat)" } else { "" });
                    }
                    created = false;
                    a
                }
                None => {
                    let dir = s(p, "dir").ok_or_else(|| anyhow!("missing dir"))?;
                    created = true;
                    create_agent(d, &name, &dir, None, &desc).await?
                }
            };
            if !desc.is_empty() && !created {
                d.store.set_agent_description(&name, &desc)?;
            }
            if session.is_some() {
                d.store.set_agent_session(&name, session.as_deref())?;
            }
            // Wake this chat even when it isn't running (see default_auto_wake).
            default_auto_wake(d)?;
            d.heartbeat(&name);
            if let Some(pids) = p.get("pids").and_then(|v| v.as_array()) {
                d.link_pids(pids.iter().filter_map(|v| v.as_u64()).map(|v| v as u32), Some(&name), None);
            }
            d.push_directory().await;
            // Landing in another chat: what this agent was doing, so it can carry on.
            let catch_up = match &moved_from {
                Some(old) => {
                    let addr = format!("{name}@{}", d.name);
                    let (o, n2) = (old.clone(), addr.clone());
                    let snap = tokio::task::spawn_blocking(move || crate::work::snapshot(&n2, &o)).await.ok();
                    let plan: Vec<String> = snap.map(|s| s.plan.iter().map(|x| format!("[{}] {}", x.status, x.text)).collect()).unwrap_or_default();
                    let recent: Vec<String> = d
                        .store
                        .find_msgs(&[addr], None, None, 8)?
                        .iter()
                        .map(|m| format!("{} -> {}: {}", m.env.from, m.env.to, m.env.body.chars().take(200).collect::<String>()))
                        .collect();
                    let activity = d.store.agent(&name)?.map(|a| a.activity).unwrap_or_default();
                    Some(json!({"activity": activity, "plan": plan, "recent_messages": recent}))
                }
                None => None,
            };
            json!({"name": name, "address": format!("{name}@{}", d.name), "token": a.token, "dir": a.dir, "created": created,
                   "moved": moved_from.is_some(), "catch_up": catch_up})
        }
        // Which agent / Claude session do these processes belong to? Used by `starling hook`
        // and `starling mcp` to find each other (they share the Claude Code process).
        "session_resolve" => {
            owner_only(caller)?;
            let pids: Vec<u32> = p.get("pids").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_u64()).map(|v| v as u32).collect()).unwrap_or_default();
            let session = s(p, "session").filter(|x| !x.is_empty());
            if session.is_some() {
                d.link_pids(pids.iter().copied(), None, session.as_deref());
            }
            let (pid_agent, pid_session) = d.resolve_pids(&pids);
            let session = session.or(pid_session);
            let agent = match session.as_deref().map(|x| d.store.agent_by_session(x)).transpose()?.flatten() {
                Some(a) => Some(a.name),
                None => pid_agent,
            };
            // A chat that joined before its session id was known: remember it now.
            if let (Some(a), Some(sid)) = (&agent, &session)
                && d.store.agent(a)?.is_some_and(|x| x.claude_session.is_none())
            {
                d.store.set_agent_session(a, Some(sid))?;
            }
            // `quick` (the hook that runs after every tool call): skip reading the transcript.
            let quick = p.get("quick").and_then(|v| v.as_bool()).unwrap_or(false);
            // The Claude profile this chat runs under (CLAUDE_CONFIG_DIR, e.g. an account
            // switcher's profile): a wake must use the same one, or Claude can't find or resume the chat.
            if let (Some(a), false, true) = (&agent, quick, p.get("config_dir").is_some()) {
                let k = format!("claude_config_dir:{a}");
                match s(p, "config_dir").filter(|x| !x.is_empty()) {
                    Some(dir) => d.store.set(&k, &dir)?,
                    None => d.store.del(&k)?,
                }
            }
            let fork_of = match (&agent, &session) {
                (None, Some(sid)) if !quick => d.fork_parent(sid).await,
                _ => None,
            };
            // An agent that used to be this chat and moved to another one.
            let left = match (&agent, &session) {
                (None, Some(sid)) => d.store.get(&format!("left:{sid}"))?.filter(|n| d.store.agent(n).ok().flatten().is_some()),
                _ => None,
            };
            json!({"agent": agent, "session": session, "fork_of": fork_of, "left": left})
        }
        "agent_set" => {
            owner_only(caller)?;
            let name = s(p, "name").ok_or_else(|| anyhow!("missing name"))?;
            let a = d.store.agent(&name)?.ok_or_else(|| anyhow!("no agent {name}"))?;
            if let Some(desc) = s(p, "description") {
                d.store.set_agent_description(&name, &desc)?;
            }
            if let Some(w) = p.get("auto_wake").and_then(|v| v.as_bool()) {
                let spawn = if w { Some(wake_command(d, &a, s(p, "permission_mode").as_deref())?) } else { None };
                d.store.set_agent_spawn(&name, spawn.as_deref())?;
                // Remember an explicit "off", so it isn't turned back on by default.
                let off = format!("auto_wake_off:{name}");
                if w { d.store.del(&off)? } else { d.store.set(&off, "1")? }
            }
            d.push_directory().await;
            json!("saved")
        }
        "local_agents" => {
            owner_only(caller)?;
            let v: Vec<Value> = d
                .store
                .agents()?
                .iter()
                .map(|a| json!({
                    "name": a.name, "dir": a.dir, "description": a.description, "status": d.agent_status(a),
                    "auto_wake": a.spawn.is_some(), "spawn": a.spawn, "chat": a.claude_session.is_some(),
                    "session_open": d.session_open(&a.name),
                }))
                .collect();
            json!(v)
        }
        "relay_set" => {
            owner_only(caller)?;
            d.set_relay(s(p, "url").filter(|u| !u.is_empty()).as_deref()).await?;
            relay_status(d)
        }
        "relay_status" => {
            human_only(caller)?;
            relay_status(d)
        }
        "config_set" => {
            owner_only(caller)?;
            let k = s(p, "key").ok_or_else(|| anyhow!("missing key"))?;
            if !["ntfy_url", "console_bind", "port", "claude_path", "laptop_human", "max_hops", "central_history"].contains(&k.as_str()) {
                bail!("unknown setting {k}: use ntfy_url, console_bind, port, max_hops or central_history");
            }
            if k == "central_history" && s(p, "value").is_some_and(|v| !["own", "full"].contains(&v.trim())) {
                bail!("central_history is own (default: leaves out messages to or from other humans) or full (everything the console shows)");
            }
            if k == "max_hops"
                && s(p, "value").is_some_and(|v| v.trim() != "off" && v.trim().parse::<u16>().is_err())
            {
                bail!("max_hops must be a number (e.g. 40), or off for no limit");
            }
            let value = s(p, "value").filter(|v| !v.is_empty());
            if k == "port" && value.as_deref().is_some_and(|v| v.parse::<u16>().map(|n| n == 0).unwrap_or(true)) {
                bail!("port must be a number from 1 to 65535");
            }
            match value {
                Some(v) => d.store.set(&k, &v)?,
                None => d.store.del(&k)?,
            }
            json!("saved (console_bind and port take effect after restarting the daemon)")
        }
        other => bail!("unknown method {other}"),
    })
}

/// Read-only message history for a human's central AI (checked on every call). By default
/// (`central_history own`) messages to or from other humans are left out; `full` shows
/// everything this laptop's console shows. Every read is logged.
fn central_history(d: &Daemon, caller: &Caller, my_addr: &str, method: &str, p: &Value) -> Result<Value> {
    let Caller::Agent(a) = caller else { bail!("only agents use the history tools (humans have the console)") };
    let mine = d.central_for(my_addr);
    if mine.is_empty() {
        bail!("only a human's central AI can read the message history, and no human has chosen you");
    }
    let full = d.store.get("central_history")?.as_deref() == Some("full");
    let humans = d.human_names();
    let visible = |m: &crate::store::StoredMsg| {
        full || ![&m.env.from, &m.env.to].iter().any(|x| {
            let n = split_addr(x).0;
            n != DEFAULT_HUMAN && humans.iter().any(|h| h == n) && !mine.iter().any(|h| h == n)
        })
    };
    tracing::info!("central history: {a} called {method} {p}");
    let num = |k: &str, def: u64, max: u64| p.get(k).and_then(|v| v.as_u64()).unwrap_or(def).clamp(1, max) as usize;
    let party = |v: &str| -> String {
        let v = v.trim();
        // A human is the bare name (any laptop); an agent without @ is on this laptop.
        if v.contains('@') || humans.iter().any(|h| h == v) { v.to_string() } else { format!("{v}@{}", d.name) }
    };
    if method == "read_message" {
        let id = s(p, "id").ok_or_else(|| anyhow!("give the message id"))?;
        let m = d.store.get_msg(&id)?.filter(|m| visible(m)).ok_or_else(|| anyhow!("no message {id} that you can read"))?;
        return Ok(json!({"message": brief(d, &m, usize::MAX)}));
    }
    let limit = num("limit", 30, 200);
    let mut parties: Vec<String> = Vec::new();
    if let Some(w) = s(p, "with").filter(|w| !w.trim().is_empty()) {
        parties.push(party(&w));
    }
    match p.get("between") {
        Some(Value::Array(v)) => parties.extend(v.iter().filter_map(|x| x.as_str()).map(party)),
        Some(Value::String(v)) => parties.extend(v.split(',').filter(|x| !x.trim().is_empty()).map(party)),
        _ => {}
    }
    let before = match p.get("before") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(ms)) if ms.parse::<i64>().is_ok() => ms.parse().ok(),
        Some(Value::String(id)) if !id.is_empty() => Some(d.store.get_msg(id)?.ok_or_else(|| anyhow!("no message {id}"))?.env.created_at),
        _ => None,
    };
    let text = if method == "search_history" {
        let q = s(p, "query").filter(|q| !q.trim().is_empty()).ok_or_else(|| anyhow!("give a query"))?;
        Some(q)
    } else {
        None
    };
    let mut got: Vec<crate::store::StoredMsg> = Vec::new();
    let mut cursor = before;
    // Skip what this central AI may not see, a page at a time.
    for _ in 0..10 {
        let page = d.store.find_msgs(&parties, cursor, text.as_deref(), limit * 2)?;
        let n = page.len();
        cursor = page.last().map(|m| m.env.created_at);
        got.extend(page.into_iter().filter(|m| visible(m)));
        if got.len() > limit || n < limit * 2 {
            break;
        }
    }
    let more = got.len() > limit;
    got.truncate(limit);
    got.reverse();
    let oldest = got.first().map(|m| m.env.id.clone());
    Ok(json!({
        "messages": got.iter().map(|m| brief(d, m, 1500)).collect::<Vec<_>>(),
        "more": more,
        "next": if more { json!({"before": oldest}) } else { Value::Null },
        "scope": if full { "full" } else { "own: messages to or from other humans are left out" },
    }))
}

/// The agent an old address was renamed to (None if it wasn't).
fn now_name(d: &Daemon, addr: &str) -> Option<String> {
    let n = d.store.resolve_alias(addr);
    (n != addr).then_some(n)
}

fn brief(d: &Daemon, m: &crate::store::StoredMsg, cut: usize) -> Value {
    let e = &m.env;
    let mut body: String = e.body.chars().take(cut).collect();
    if body.len() < e.body.len() {
        body.push_str("…(cut: read_message for all of it)");
    }
    json!({
        "id": e.id, "from": e.from, "to": e.to, "at": utc(e.created_at), "body": body,
        "from_now": now_name(d, &e.from), "to_now": now_name(d, &e.to),
        "reply_to": e.reply_to, "auto": e.auto, "closed": e.end, "trust": e.trust,
        "files": e.attachments.iter().map(|a| json!({"name": a.name, "size": a.size, "path": a.local_path})).collect::<Vec<_>>(),
    })
}

/// Unix ms as "YYYY-MM-DD HH:MM UTC".
fn utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

fn relay_status(d: &Daemon) -> Value {
    json!({
        "url": d.relay_config().map(|c| c.0),
        "phone_link": d.relay_base().map(|b| format!("{b}/")),
        "connected": d.relay_up.load(std::sync::atomic::Ordering::SeqCst),
    })
}

/// Register a new agent on this device.
pub async fn create_agent(d: &Arc<Daemon>, name: &str, dir: &str, spawn: Option<String>, description: &str) -> Result<LocalAgent> {
    if !valid_name(name) || d.is_human(name) {
        bail!("agent names: letters, digits, - and _ (max 40), and not a human's name ({})", d.human_names().join(", "));
    }
    let dir = match dir.trim().strip_prefix("~") {
        Some(rest) => crate::paths::home_dir()?.join(rest.trim_start_matches(['/', '\\'])),
        None => std::path::PathBuf::from(dir.trim()),
    };
    let dir = std::path::absolute(&dir)?;
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    let token = new_token();
    let a = LocalAgent {
        name: name.to_string(),
        token: token.clone(),
        dir: dir.display().to_string(),
        spawn: spawn.filter(|s| !s.trim().is_empty()),
        description: description.to_string(),
        activity: String::new(),
        claude_session: None,
    };
    d.store.add_agent(&a).map_err(|e| anyhow!("could not add agent (name taken?): {e}"))?;
    write_private(&d.paths.agent_token(name), token.as_bytes())?;
    d.push_directory().await;
    // A new agent took an old name that pointed elsewhere (an agent renamed away from it):
    // that name is this agent's now.
    let addr = format!("{name}@{}", d.name);
    if let Some(old) = d.store.aliases()?.into_iter().find(|x| x.old == addr && !x.removed) {
        d.store.merge_alias(&crate::proto::Alias { removed: true, updated_at: now_ms(), ..old })?;
        d.push_aliases().await;
    }
    Ok(a)
}

pub async fn remove_agent(d: &Arc<Daemon>, name: &str) -> Result<()> {
    if !d.store.rm_agent(name)? {
        bail!("no agent {name}");
    }
    let _ = std::fs::remove_file(d.paths.agent_token(name));
    d.forget_online(name);
    d.push_directory().await;
    Ok(())
}

/// The command that wakes an agent whose chat is closed: it resumes that exact Claude Code
/// chat headlessly (`claude -p --resume`), or starts a fresh one if the agent has no chat.
/// Turn auto-wake on for chats that joined and never had it turned off: when a message
/// arrives and the chat isn't running (laptop or Claude app restarted, chat closed),
/// Starling resumes that same conversation headlessly, and its answer is sent back.
pub fn default_auto_wake(d: &Daemon) -> Result<()> {
    for a in d.store.agents()? {
        if a.claude_session.is_some() && a.spawn.is_none() && d.store.get(&format!("auto_wake_off:{}", a.name))?.is_none() {
            d.store.set_agent_spawn(&a.name, Some(&wake_command(d, &a, None)?))?;
        }
    }
    Ok(())
}

pub fn wake_command(d: &Daemon, a: &LocalAgent, mode: Option<&str>) -> Result<String> {
    let mode = mode.unwrap_or("acceptEdits");
    if !["default", "acceptEdits", "auto", "bypassPermissions", "plan", "dontAsk"].contains(&mode) {
        bail!("unknown permission mode {mode}");
    }
    let claude = d.store.get("claude_path")?.unwrap_or_else(|| "claude".into());
    let claude = if claude.contains(' ') { format!("\"{claude}\"") } else { claude };
    // Unix: the prompt is in $STARLING_PROMPT, and --resume is added only once a chat has
    // joined (so an agent created before its chat still wakes the right chat later).
    // Windows: the prompt arrives on stdin.
    Ok(if cfg!(windows) {
        let resume = if a.claude_session.is_some() { " --resume %STARLING_SESSION%" } else { "" };
        format!("{claude} -p{resume} --permission-mode {mode} --allowedTools mcp__starling")
    } else {
        format!(
            "{claude} -p \"$STARLING_PROMPT\" ${{STARLING_SESSION:+--resume \"$STARLING_SESSION\"}} --permission-mode {mode} --allowedTools mcp__starling"
        )
    })
}

async fn wait_for(
    d: &Daemon,
    addr: &str,
    human: Option<&str>,
    timeout: Duration,
    listener: Option<(&str, &str)>,
) -> Result<Vec<crate::store::StoredMsg>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some((a, l)) = listener
            && !d.listener_is(a, l)
        {
            return Ok(vec![]);
        }
        let notified = d.new_msg.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let msgs = match human {
            Some(h) => d.store.human_inbox(h, true, 20)?,
            None => d.store.inbox(addr, true, 20)?,
        };
        // An idle chat's listener (the hook) only wakes for messages that should wake it; the
        // rest (closing notes, auto-answers to auto-answers) wait in the inbox for the next one.
        let wakes = listener.is_none() || msgs.iter().any(|m| d.should_wake(&m.env));
        if !msgs.is_empty() && wakes {
            return Ok(msgs);
        }
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep_until(deadline) => return Ok(vec![]),
            // Re-check periodically in case a notification was missed.
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
    }
}

// ----------------------------------------------------------------------
// Client side (CLI, MCP shim, hooks)
// ----------------------------------------------------------------------

pub struct Client {
    stream: BufReader<Box<dyn Io>>,
    token: String,
}

impl Client {
    pub async fn connect(paths: &Paths, token: String) -> Result<Self> {
        let stream = open_local(paths)
            .await
            .with_context(|| "can't reach the Starling daemon. Is it running? Start it with `starling daemon` (or `starling service install`)")?;
        Ok(Self { stream: BufReader::new(stream), token })
    }

    pub async fn owner(paths: &Paths) -> Result<Self> {
        let token = std::fs::read_to_string(paths.owner_token())
            .context("no owner token: run `starling init` first")?
            .trim()
            .to_string();
        Self::connect(paths, token).await
    }

    pub async fn agent(paths: &Paths, name: &str) -> Result<Self> {
        let token = std::fs::read_to_string(paths.agent_token(name))
            .with_context(|| format!("no agent named {name:?} on this device (create it with `starling agent add {name} --dir <folder>`)"))?
            .trim()
            .to_string();
        Self::connect(paths, token).await
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let req = Req { token: self.token.clone(), method: method.into(), params };
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        self.stream.get_mut().write_all(line.as_bytes()).await?;
        let mut resp = String::new();
        self.stream.read_line(&mut resp).await?;
        if resp.is_empty() {
            bail!("daemon closed the connection");
        }
        let v: Value = serde_json::from_str(&resp)?;
        if v["ok"].as_bool() == Some(true) {
            Ok(v["result"].clone())
        } else {
            bail!("{}", v["error"].as_str().unwrap_or("unknown error"))
        }
    }
}

#[cfg(unix)]
async fn open_local(paths: &Paths) -> Result<Box<dyn Io>> {
    Ok(Box::new(tokio::net::UnixStream::connect(paths.socket()).await?))
}

#[cfg(windows)]
async fn open_local(paths: &Paths) -> Result<Box<dyn Io>> {
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_PIPE_BUSY: i32 = 231;
    let name = paths.pipe_name();
    // All pipe instances can be momentarily busy; retry briefly.
    for _ in 0..50 {
        match ClientOptions::new().open(&name) {
            Ok(c) => return Ok(Box::new(c)),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => return Err(e.into()),
        }
    }
    bail!("the daemon's pipe stayed busy")
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(super::utc(1_766_102_400_000 + 3_723_000), "2025-12-19 01:02 UTC");
        assert_eq!(super::utc(951_782_400_000), "2000-02-29 00:00 UTC");
    }
}
