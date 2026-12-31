//! Asks: what an agent needs from a person, as a card in their "Needs you" list.
//!
//! An ask is an ordinary Starling message (so it travels, wakes and keeps its files like any
//! other) that also carries an `ask`: its kind (review, pick, approve, do, info, confirm or
//! report), a one-line title, what it unblocks, the options (each can point at one of the
//! message's files), the agent's recommendation, a default and deadline, cost, what was
//! tried, related decisions, the agents that act on the answer, and the longer context.
//!
//! The person answers in the card. The answer is a message too, from the person to the
//! agent that asked, carrying an `answer` (which ask, the choice, verdict and their own
//! words), and a copy goes to each agent named in `acts`. Its text ends with a fixed block
//! (see `decision_block`) that agents can parse into their own decision logs. A "context?"
//! question from the card is an answer of kind "context": it doesn't close the card, and
//! the agent's reply (a message replying to that question) shows in the card.
//!
//! An ask with a default and a deadline that passes without an answer takes its default,
//! except approvals (posting, spending, terms, deletes), which always wait for the person.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use anyhow::{Result, bail};

use crate::proto::split_addr;

pub const KINDS: &[(&str, &str)] = &[
    ("review", "look at or listen to something and say yes or what to change"),
    ("pick", "choose one of the options"),
    ("approve", "say yes or no to something risky: posting, publishing, spending, accepting terms, deleting"),
    ("do", "something only the person can do (sign in, test, set up): give steps"),
    ("info", "the agent needs a fact, link, name or file from the person"),
    ("confirm", "the agent will go ahead with its plan unless the person stops it (give a default and deadline)"),
    ("report", "for their information only: no answer needed"),
];

pub const AREAS: &[&str] = &["video", "channels", "store", "tdr", "dasch", "knomi", "accounts", "ops", "redraw", "starling", "other"];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct AskOption {
    /// Short id the answer carries (A, B, a file name...).
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    /// The name of one of the message's attached files, shown with this option.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Ask {
    pub kind: String,
    /// The asking agent's own id for this (e.g. its decision id D-20261227-14), if any.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ref_id: String,
    pub title: String,
    /// The exact thing a yes covers: file names with sha256, or a version.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subject: String,
    /// What the answer unblocks, and who is waiting on it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskOption>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recommend: String,
    /// What happens if the person doesn't answer by `deadline`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default: String,
    /// Unix ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cost: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tried: String,
    /// Steps, for a "do".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<String>,
    /// Agents (agent@device) that act on the answer: each gets a copy of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acts: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub area: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub topic: String,
    /// The longer background, behind "context" on the card.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Answer {
    /// The ask's message id.
    pub ask: String,
    /// answer (closes the card), context (a question about it; the card stays open),
    /// default (no answer by the deadline: the default applied), done (marked done, no answer),
    /// or, sent by the agent that asked: reported (the person answered in a chat message, whose
    /// words these are) or withdrawn (it no longer needs an answer).
    #[serde(default)]
    pub kind: String,
    /// The option picked (its id).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub choice: String,
    /// yes, change, no (review / approve / confirm), done (do).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verdict: String,
    /// The person's own words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

fn clean(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.len() <= max {
        return s.to_string();
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &s[..cut])
}

impl Ask {
    /// Check and tidy an ask an agent sent. `files`: the names of the message's attachments.
    pub fn validate(mut self, files: &[String]) -> Result<Self> {
        self.kind = self.kind.trim().to_lowercase();
        if !KINDS.iter().any(|(k, _)| *k == self.kind) {
            bail!("kind must be one of: {}", KINDS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", "));
        }
        self.title = clean(&self.title, 200);
        if self.title.is_empty() {
            bail!("give a one-line title: what you need from them");
        }
        if self.kind == "pick" && self.options.len() < 2 {
            bail!("a pick needs at least two options");
        }
        if self.options.len() > 12 {
            bail!("at most 12 options: split it into several asks");
        }
        for (i, o) in self.options.iter_mut().enumerate() {
            o.label = clean(&o.label, 200);
            o.note = clean(&o.note, 400);
            if o.id.trim().is_empty() {
                o.id = ((b'A' + i as u8) as char).to_string();
            }
            o.id = clean(&o.id, 80);
            if !o.file.is_empty() {
                let base = o.file.rsplit(['/', '\\']).next().unwrap_or(&o.file).to_string();
                if !files.contains(&base) {
                    bail!("option {}: file {:?} isn't attached (attach it with files)", o.id, o.file);
                }
                o.file = base;
            }
            if o.label.is_empty() {
                o.label = if o.file.is_empty() { o.id.clone() } else { o.file.clone() };
            }
        }
        if self.default.trim().is_empty() != self.deadline.is_none() {
            bail!("give both a default and a deadline, or neither");
        }
        if self.kind == "approve" && !self.default.is_empty() {
            bail!("an approval can't have a default: posting, spending, terms and deletes wait for the person's own yes");
        }
        if self.kind == "confirm" && self.default.is_empty() {
            bail!("a confirm needs a default and a deadline (what you'll do if they don't stop you, and when)");
        }
        self.area = self.area.trim().to_lowercase();
        if !self.area.is_empty() && !AREAS.contains(&self.area.as_str()) {
            bail!("area must be one of: {}", AREAS.join(", "));
        }
        for f in [&mut self.why, &mut self.recommend, &mut self.default, &mut self.cost, &mut self.tried, &mut self.topic] {
            *f = clean(f, 600);
        }
        self.context = clean(&self.context, 20_000);
        self.subject = clean(&self.subject, 2000);
        self.ref_id = clean(&self.ref_id, 60);
        self.steps = self.steps.iter().map(|s| clean(s, 400)).filter(|s| !s.is_empty()).take(20).collect();
        self.related = self.related.iter().map(|s| clean(s, 60)).filter(|s| !s.is_empty()).take(20).collect();
        Ok(self)
    }

    /// The message text, for anything that reads it as plain text (older consoles, agents).
    pub fn body(&self) -> String {
        let mut s = format!("{}: {}", kind_label(&self.kind), self.title);
        fn line(s: &mut String, k: &str, v: &str) {
            if !v.is_empty() {
                s.push_str(&format!("\n{k}: {v}"));
            }
        }
        line(&mut s, "Covers", &self.subject);
        line(&mut s, "For", &self.why);
        for o in &self.options {
            let f = if o.file.is_empty() { String::new() } else { format!(" [{}]", o.file) };
            let n = if o.note.is_empty() { String::new() } else { format!(" ({})", o.note) };
            s.push_str(&format!("\n  {}. {}{f}{n}", o.id, o.label));
        }
        for (i, st) in self.steps.iter().enumerate() {
            s.push_str(&format!("\n  {}. {st}", i + 1));
        }
        line(&mut s, "Recommended", &self.recommend);
        if let Some(t) = self.deadline {
            s.push_str(&format!("\nIf no answer by {}: {}", when(t), self.default));
        }
        line(&mut s, "Cost", &self.cost);
        line(&mut s, "Tried", &self.tried);
        if !self.related.is_empty() {
            s.push_str(&format!("\nRelated: {}", self.related.join(", ")));
        }
        if !self.ref_id.is_empty() {
            s.push_str(&format!("\nId: {}", self.ref_id));
        }
        if !self.context.is_empty() {
            s.push_str(&format!("\n\n{}", self.context));
        }
        s
    }

    pub fn option(&self, id: &str) -> Option<&AskOption> {
        self.options.iter().find(|o| o.id.eq_ignore_ascii_case(id.trim()))
    }

    /// What the answer means, in a few words.
    pub fn decision(&self, a: &Answer) -> String {
        let pick = a.choice.trim();
        let opt = self.option(pick).map(|o| if o.label == o.id { o.id.clone() } else { format!("{}: {}", o.id, o.label) });
        match (a.kind.as_str(), self.kind.as_str()) {
            ("default", _) => format!("no answer by the deadline: default applied ({})", self.default),
            ("done", _) => "marked done".into(),
            ("withdrawn", _) => "withdrawn by the agent".into(),
            (_, "pick") => opt.map(|o| format!("picked {o}")).unwrap_or_else(|| "answered (see words)".into()),
            (_, "do") => if a.verdict == "done" { "done".into() } else { "answered (see words)".into() },
            (_, "info") => "answered (see words)".into(),
            (_, "report") => "seen".into(),
            _ => match a.verdict.as_str() {
                "yes" => if self.kind == "confirm" { "go ahead".into() } else { "yes".into() },
                "change" => "yes, with changes (see words)".into(),
                "no" => if self.kind == "confirm" { "stop".into() } else { "no".into() },
                _ => opt.unwrap_or_else(|| "answered (see words)".into()),
            },
        }
    }
}

pub fn kind_label(k: &str) -> &'static str {
    match k {
        "review" => "Review",
        "pick" => "Pick one",
        "approve" => "Approve",
        "do" => "To do",
        "info" => "Question",
        "confirm" => "Going ahead unless you stop it",
        "report" => "For your information",
        _ => "Needs you",
    }
}

/// A time for people: "27 Dec 14:05 UTC".
pub fn when(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|t| t.format("%d %b %H:%M UTC").to_string()).unwrap_or_default()
}

/// "2026-12-27T18:00:00+05:30", "2026-12-27 18:00" (UTC), "in 2h", "in 30m", "in 1d" -> unix ms.
pub fn parse_deadline(s: &str, now: i64) -> Result<i64> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("in ") {
        let rest = rest.trim();
        let (n, unit) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len()));
        let n: i64 = n.parse().map_err(|_| anyhow::anyhow!("deadline: like \"in 2h\", \"in 30m\" or a date and time"))?;
        let ms = match unit.trim() {
            "m" | "min" | "mins" | "minutes" => 60_000,
            "h" | "hour" | "hours" => 3_600_000,
            "d" | "day" | "days" => 86_400_000,
            _ => bail!("deadline: like \"in 2h\", \"in 30m\" or a date and time"),
        };
        return Ok(now + n * ms);
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(t.timestamp_millis());
    }
    for f in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return Ok(t.and_utc().timestamp_millis());
        }
    }
    bail!("deadline {s:?}: use \"in 2h\", an ISO time like 2026-12-27T18:00:00+05:30, or \"2026-12-27 12:30\" (UTC)")
}

/// The block at the end of an answer's text, for agents' decision logs. One `key: value`
/// per line between the two marker lines; `words` is last and may run over several lines.
pub fn decision_block(ask: &Ask, ask_id: &str, a: &Answer, by: &str, at: i64, signed: bool) -> String {
    let id = if ask.ref_id.is_empty() { ask_id.to_string() } else { ask.ref_id.clone() };
    // A default isn't anyone's words: nothing may log it as theirs.
    let (by, words) = if a.kind == "default" { ("deadline", "") } else { (by, a.text.trim()) };
    format!(
        "[starling-decision]\nid: {id}\nask_msg: {ask_id}\nkind: {}\narea: {}\ntopic: {}\nasked: {}\nsubject: {}\ndecision: {}\nchoice: {}\nverdict: {}\nby: {by}\nsigned: {}\nat: {}\nrelated: {}\nwords: {words}\n[/starling-decision]",
        a.kind,
        if ask.area.is_empty() { "other" } else { &ask.area },
        if ask.topic.is_empty() { &ask.title } else { &ask.topic },
        ask.title,
        ask.subject.replace('\n', " "),
        ask.decision(a),
        a.choice,
        a.verdict,
        if signed { "yes" } else { "no" },
        chrono::DateTime::from_timestamp_millis(at).map(|t| t.to_rfc3339()).unwrap_or_default(),
        ask.related.join(", "),
    )
}

/// The text of an answer message.
pub fn answer_body(ask: &Ask, ask_id: &str, a: &Answer, by: &str, at: i64, signed: bool) -> String {
    let head = match a.kind.as_str() {
        "context" => format!("Question about \"{}\": {}\n(Answer by replying to this message: your reply shows in their card.)", ask.title, a.text.trim()),
        "default" => format!(
            "No answer to \"{}\" by the deadline, so the default applies: {}. These aren't {by}'s own words.",
            ask.title, ask.default
        ),
        _ => {
            let words = if a.text.trim().is_empty() { String::new() } else { format!("\n{}", a.text.trim()) };
            format!("Answer to \"{}\": {}{words}", ask.title, ask.decision(a))
        }
    };
    if a.kind == "context" {
        head
    } else {
        format!("{head}\n\n{}", decision_block(ask, ask_id, a, by, at, signed))
    }
}

/// Whether `msg` can be the person's answer to `ask`: their own message, to the agent that
/// asked, sent after the ask. An approval is only ever answered on its card.
pub fn check_reported(ask: &crate::proto::Envelope, msg: &crate::proto::Envelope) -> Result<()> {
    if ask.ask.as_ref().is_some_and(|a| a.kind == "approve") {
        bail!("an approval has to be answered on its card. Leave it open, or withdraw it if it no longer applies");
    }
    let (person, to) = (split_addr(&ask.to).0, split_addr(&msg.from).0);
    if msg.trust != "human" || (person != to && person != "me") {
        bail!("message {} isn't from {person}", msg.id);
    }
    if msg.to != ask.from {
        bail!("message {} wasn't sent to you", msg.id);
    }
    if msg.created_at <= ask.created_at {
        bail!("message {} is older than the ask", msg.id);
    }
    if msg.body.trim().is_empty() {
        bail!("message {} has no words in it", msg.id);
    }
    Ok(())
}

/// An ask and its state, for the `asks` lookup.
pub fn summary(m: &crate::store::StoredMsg, answers: &[&crate::store::StoredMsg]) -> Value {
    let Some(ask) = &m.env.ask else { return Value::Null };
    let last = answers.iter().filter(|x| x.env.answer.as_ref().is_some_and(|a| a.kind != "context")).last();
    let state = if let Some(a) = last.and_then(|x| x.env.answer.as_ref()) {
        match a.kind.as_str() {
            "default" => "default applied",
            "withdrawn" => "withdrawn",
            _ => "answered",
        }
    } else if m.resolved {
        "closed"
    } else {
        "open"
    };
    json!({
        "msg_id": m.env.id, "id": if ask.ref_id.is_empty() { &m.env.id } else { &ask.ref_id },
        "from": m.env.from, "to": m.env.to, "kind": ask.kind, "title": ask.title, "area": ask.area,
        "asked_at": when(m.env.created_at), "state": state,
        "deadline": ask.deadline.map(when), "default": ask.default,
        "answer": last.map(|x| {
            let a = x.env.answer.clone().unwrap_or_default();
            json!({"decision": ask.decision(&a), "choice": a.choice, "verdict": a.verdict, "words": a.text, "by": if a.kind == "reported" { format!("{} (in a message, reported by {})", split_addr(&m.env.to).0, x.env.from) } else { x.env.from.clone() }, "at": when(x.env.created_at), "msg_id": x.env.id})
        }),
        "questions": answers.iter().filter(|x| x.env.answer.as_ref().is_some_and(|a| a.kind == "context")).map(|x| json!({"q": x.env.answer.as_ref().map(|a| a.text.clone()), "msg_id": x.env.id})).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(kind: &str) -> Ask {
        Ask { kind: kind.into(), title: "Pick the narrator".into(), ..Default::default() }
    }

    #[test]
    fn rules() {
        assert!(ask("pick").validate(&[]).is_err()); // needs options
        let mut a = ask("pick");
        a.options = vec![
            AskOption { file: "/tmp/x/A.mp3".into(), ..Default::default() },
            AskOption { label: "Keep the old one".into(), ..Default::default() },
        ];
        assert!(a.clone().validate(&[]).is_err()); // file not attached
        let v = a.validate(&["A.mp3".into()]).unwrap();
        assert_eq!((v.options[0].id.as_str(), v.options[0].label.as_str(), v.options[0].file.as_str()), ("A", "A.mp3", "A.mp3"));
        assert_eq!(v.options[1].id, "B");
        let mut ap = ask("approve");
        ap.default = "post it".into();
        ap.deadline = Some(1);
        assert!(ap.validate(&[]).is_err()); // approvals never default
        assert!(ask("confirm").validate(&[]).is_err()); // confirm needs a default
        let mut c = ask("confirm");
        c.default = "go ahead".into();
        assert!(c.clone().validate(&[]).is_err()); // default without deadline
        c.deadline = Some(5);
        assert!(c.validate(&[]).is_ok());
        assert!(ask("nonsense").validate(&[]).is_err());
    }

    #[test]
    fn answer_text_has_a_parsable_block() {
        let mut a = ask("pick");
        a.options = vec![AskOption { id: "A".into(), label: "Veda".into(), ..Default::default() }, AskOption { id: "B".into(), label: "Ralf".into(), ..Default::default() }];
        a.ref_id = "D-20261227-14".into();
        a.area = "video".into();
        let ans = Answer { ask: "M1".into(), kind: "answer".into(), choice: "b".into(), text: "this voice is good\nuse it everywhere".into(), ..Default::default() };
        let b = answer_body(&a, "M1", &ans, "yash", 0, false);
        assert!(b.starts_with("Answer to \"Pick the narrator\": picked B: Ralf"));
        assert!(b.contains("\n[starling-decision]\nid: D-20261227-14\n"));
        assert!(b.contains("\narea: video\n"));
        assert!(b.ends_with("words: this voice is good\nuse it everywhere\n[/starling-decision]"));
        let d = Answer { ask: "M1".into(), kind: "default".into(), text: "ignored".into(), ..Default::default() };
        let db = answer_body(&a, "M1", &d, "yash", 0, false);
        assert!(db.contains("\nby: deadline\n") && db.ends_with("words: \n[/starling-decision]"));
        let q = Answer { ask: "M1".into(), kind: "context".into(), text: "why B?".into(), ..Default::default() };
        assert!(!answer_body(&a, "M1", &q, "yash", 0, false).contains("starling-decision"));
    }

    #[test]
    fn deadlines() {
        assert_eq!(parse_deadline("in 2h", 1000).unwrap(), 1000 + 7_200_000);
        assert_eq!(parse_deadline("in 30m", 0).unwrap(), 1_800_000);
        assert_eq!(parse_deadline("2026-12-27T18:00:00+05:30", 0).unwrap(), parse_deadline("2026-12-27 12:30", 0).unwrap());
        assert!(parse_deadline("tomorrow-ish", 0).is_err());
    }

    #[test]
    fn an_agent_can_only_report_a_real_answer() {
        let env = |v: Value| -> crate::proto::Envelope { serde_json::from_value(v).unwrap() };
        let q = |kind: &str| env(json!({"v": 1, "id": "Q", "from": "bot@win", "to": "yash@mac", "body": "", "trust": "agent", "created_at": 10, "ask": {"kind": kind, "title": "T"}}));
        let a = |from: &str, to: &str, trust: &str, at: i64| env(json!({"v": 1, "id": "A", "from": from, "to": to, "body": "the first", "trust": trust, "created_at": at}));
        assert!(check_reported(&q("pick"), &a("yash@mac", "bot@win", "human", 11)).is_ok());
        assert!(check_reported(&q("approve"), &a("yash@mac", "bot@win", "human", 11)).is_err());
        assert!(check_reported(&q("pick"), &a("bot@win", "bot@win", "agent", 11)).is_err());
        assert!(check_reported(&q("pick"), &a("madhvan@mac", "bot@win", "human", 11)).is_err());
        assert!(check_reported(&q("pick"), &a("yash@mac", "other@win", "human", 11)).is_err());
        assert!(check_reported(&q("pick"), &a("yash@mac", "bot@win", "human", 9)).is_err());
    }
}
