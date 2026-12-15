# Starling — Console UX (v2: two founders, one team of agents)

The console is where the humans run the agents. In practice that means **two co-founders, Yash and Madhvan, each on their own iPhone**, sharing a team of coding agents spread over 2 Macs and a Windows laptop on the same home network (or Tailscale). Most visits are short and one-handed. Some happen at a desk on a laptop browser.

This document has three parts: the real jobs, an honest critique of the v1 console against them, and the v2 design (identity model + UI) that replaces it.

---

## 1. The jobs

| # | Job | Moment | What "done" looks like in < 10 s |
|---|---|---|---|
| J1 | **What is each agent doing right now?** | Phone out of pocket | One screen: every agent, its state (working / listening / idle / laptop offline), *what it says it's working on*, and its last line |
| J2 | **Who is blocked waiting on me?** | Notification, or a glance | A count badge, and a list of the questions addressed to **me** (not to my co-founder) with the question text visible |
| J3 | **Give agent X a task, and follow it** | New idea away from the desk | Pick agent → type → send. Then the agent's thread shows the reply as it lands, without me hunting for it |
| J4 | **Reply fast** | An agent asked a yes/no question | Answer from the list itself, in one field + one tap, without opening anything |
| J5 | **See what agents said to each other about my task** | "Why did web change the API?" | The agent↔agent messages appear *inside* the thread where I gave the task, not on a separate tab |
| J6 | **Grab a file an agent produced** | A report, build or log | Tap → it downloads/opens on the phone, whichever laptop it's on |
| J7 | **Stop everything** | Something is going wrong | One always-visible control, impossible to fire by brushing it, obvious state while stopped, one tap to resume |
| J8 | **Hand a task between Yash and Madhvan** | "Can you take this one?" | From any message: "Hand to Madhvan". It lands in *his* list, with the context, and both can see it |
| J9 | **Know who I am and who said what** | Two people, one mesh | My name/colour always visible. Every human message is labelled Yash or Madhvan, so each sees what the other told agents |

Supporting jobs: see which laptops are online, add a laptop, sign in a phone.

---

## 2. Critique of v1 (honest)

v1 was a dark single-page app with Home ("Needs you" + agents by laptop), Agents, Activity (All / Agent↔agent / With me / Files), Mesh, a Broadcast sheet and a Stop-all button; it re-fetched the whole state every 2.5 s. Screenshots were taken on two test daemons before the rewrite.

**It's built for one person.** Everything assumes a single `me`. Yash and Madhvan are indistinguishable: you can't tell who told `api` to delete the table, an agent can't ask *Madhvan* specifically, and both phones share the same "needs you" list, so a question gets answered twice or not at all (J2, J8, J9 fail outright).

**"Needs you" is per-laptop, not per-person.** It only listed messages to `me@<the laptop serving the page>`. An agent on the Windows laptop asking `me@win` never showed up on the console of the Mac the phone was pointed at. The human had to know which laptop to open. (J2 broken across devices.)

**Opening a thread silently clears your to-do.** Visiting an agent's chat marked all its messages read, so the item vanished from "Needs you" before you had answered it.

**The agent list badge counted the wrong thing.** The red number next to an agent was "unread messages *to that agent*" (e.g. another agent's question to it), which looks exactly like "this agent needs you". Pure noise that trains you to ignore badges.

**Status said little.** "active", "idle (auto-wake)", "listening": presence, not *work*. Nothing answered "what is it doing" (J1) except the last message, which is often a reply to someone else.

**Context was split across tabs.** The agent screen had *Chat* (only human↔agent) and *Activity* (everything else). The agent↔agent conversation that explains what happened to your task was a tab away, rendered differently (J5).

**Files only opened if sent to `me` on this laptop.** A report sent from `api` to `web`, or to you via another laptop, could not be downloaded (J6).

**Stop all was one bare tap in the header**, next to the broadcast button, with a browser `confirm()` as the only guard. Easy to hit by accident, and the browser dialog looks like an error on iOS.

**Noise and polish.** Two entry points to the same agent list (Home and Agents). A "Mesh" tab on the bottom bar for something you visit once a month. An unlabelled megaphone icon for broadcast that nobody understood. The login screen asked for an "owner token" with no way to sign a phone in other than pasting a 48-char hex string. The whole state (600 messages) was re-downloaded every 2.5 s, which is slow over Tailscale on a phone.

**What v1 got right and v2 keeps:** dark theme, safe areas, drafts survive refreshes, quick reply inline, a mesh-wide view via observe copies, no external assets.

---

## 3. Identity: named humans (backend)

### Model

- A **human** is a mesh-wide identity: `{name, token_hash, updated_at, revoked}`. Names follow agent rules (letters, digits, `-`, `_`) and can't collide with an agent name.
- `me` stays as the built-in default human: the device's **owner token** (`~/.starling/owner.token`) acts as `me`, exactly as before. It's the "team" or "anyone" identity: existing agents that message `me@device` keep working, and those messages show up for *every* human.
- The **human registry is synced like members**: a `Humans` frame is broadcast whenever it changes, after pairing, and every 20 s with the directory. Merge is last-writer-wins on `updated_at` (ties broken by hash), so a revoke or token rotation on one Mac reaches the others and a stale device can't resurrect a removed human.
- Only the **token hash** (BLAKE3) is stored or synced; the token itself is printed once by the CLI. Any device's console can therefore sign in any human.

### Addresses and routing

- Agents (and humans) address a human by **bare name**: `send(to="madhvan")`. The daemon turns a bare human name into `madhvan@<this device>` and stores it locally; the existing observe copies put it on every other device. A human's inbox is "every message to `<name>@<any device>`", so it's the same on every console.
- A human sending from a console on device B is `yash@B`. Agents reply to the `from` address as usual (`yash@B`), so the reply reaches the right person. `list_agents` now returns `humans: [{name, address}]` and the MCP instructions tell agents to address humans by name.
- `trust="human"` is set by the sending daemon for `me` and every registered human. A receiving daemon refuses `trust="human"` from a name that is a known agent on the sending device.
- **Read state is synced**: when a human reads or answers a message, a `Read` frame marks it read on every device (human-addressed messages only, never an agent's inbox). Answering in one console clears it everywhere.

### Who may do what

| Action | Owner token (`me`, CLI) | Named human (console) | Agent |
|---|---|---|---|
| send, read own inbox, see the whole mesh, download any file | yes | yes | own inbox only |
| pause / resume everything | yes | yes | no |
| add / remove / rotate humans, invite / revoke devices, add agents, config | yes | no | no |

`starling human add madhvan` prints the token once. `starling human qr madhvan` prints a **one-time sign-in link + QR code** (valid 10 minutes, single use) for a phone. `starling human ls`, `starling human rm`, and `starling human token <name>` (rotate). The CLI can act as a human: `starling send --as yash api "…"` and `starling inbox --as yash`.

### Console auth

- `POST /api/login {name, token}` (or `{code}` for a one-time QR code) checks the token, then sets an **HttpOnly, SameSite=Strict** cookie. The page's JavaScript never holds the token after login, so an XSS can't steal it.
- Bearer tokens still work for scripts. Cookie-authenticated `POST`s must also carry `X-Starling: 1` (a cross-site form can't), as defence in depth on top of SameSite.
- **Tokens never appear in URLs.** The QR link carries only a one-time code in the URL fragment (never sent to the server, stripped from history at once), exchanged for the cookie by a `POST`.
- `GET /api/humans` (no auth) returns only names, for the "who are you?" picker.

---

## 4. UI design (v2): clean, only what each screen needs

Guiding rule from the founders: **every screen shows only what its job needs, nothing else, and no emojis** (simple line icons or words). v1's broadcast icon, quick-action chips, Mesh tab, Agents-on-Home duplication and per-agent "unread" badges are gone.

### Structure

```
Header (always):  [Y] Yash          ........          [Stop]
Bottom tabs (phone) / left rail (desktop):   Inbox (count)   Agents   Activity
Agent thread: full screen on phone, right pane on desktop
Sheets (open only on demand): Stop (hold to confirm), Account (who am I, sign in phone, laptops, sign out), New task
Inviting laptops and adding humans stay on the CLI (owner only).
```

**Inbox** (J2, J4, J8). Only unread messages for me (plus ones to "anyone", the legacy `me`). A card = who, when, the text, any file, a reply field, and two text buttons: **Done** and **Hand off** (to the other founder). Tap the sender's name to open the thread. Under my cards one line, "2 waiting for Madhvan", expands to show his. Opening a thread does not clear a card; replying or Done does. Empty state: "Nothing needs you."

**Agents** (J1). One row per agent, grouped by laptop name: status dot, name, one line of what it's doing (its `set_activity` text, else its last message), time. An amber dot only when the agent is waiting on me. Nothing else on the row. A small "New task" button at the top sends one message to several agents.

**Thread** (J3, J5, J9). Reads like a group chat between the agent and both founders: the agent on the left, humans on the right, each human's bubbles labelled with their name and colour. Agent-to-agent messages involving this agent appear inline as one-line grey rows ("api to web: ..."), tap to expand. Header: back, name, status. Bottom: attach icon, text field, Send. No tabs, no quick-action chips.

**Activity**. Whole mesh, newest first, three chips: All, Agents only, Files. Files rows have a Download button; files on another laptop are fetched peer-to-peer on first tap (J6).

**Stop** (J7). A plain "Stop" button in the header opens a sheet with one **press-and-hold** bar ("Hold to stop all agents", 1 s fill). While stopped: an amber banner "Stopped by Yash" with Resume.

**Who am I** (J9). The header shows my initial in my colour and my name. Tapping it opens Account: sign in another phone (QR), devices online, sign out. Page title: "(3) Starling - Yash".

### Interaction rules

- **No jumping, no lost input.** Lists are diffed by key; the composer, its draft, focus and caret are never re-created by a refresh. Drafts are kept per thread. The thread only auto-scrolls if you were already at the bottom.
- **Fast refresh.** `/api/state?since=<cursor>` returns only messages changed since the last call (new `updated_at` column); polled every 2 s while visible, paused while hidden, refreshed right after a send.
- **Phone first.** Tap targets at least 44 px, 16 px inputs (no iOS zoom), safe-area padding, composer above the home indicator, `100dvh` layout, bottom tabs within thumb reach.
- **Desktop at 900 px and up.** Left rail (tabs + agents list), centre view, thread on the right. Enter sends, Shift+Enter adds a line.
- **Colour means something.** Green working, blue listening, grey idle, dim offline, amber needs a human, red stopped or failed. Each human has a fixed colour.
- **One self-contained HTML file**, no build step, no CDN, no emojis, served by the daemon.

### Not in v2 (follow-ups)

- Per-human push notifications (ntfy is still one URL per device; the notification title now names the human).
- Stopping a single runaway agent; today Stop pauses all agent messaging and auto-spawn mesh-wide.

## 5. Setup screen (added later)

A fourth screen, **Setup**, shown only to the laptop's owner (the owner token, or a console session opened with `starling open` / `starling setup` on that laptop). It covers the one-time jobs, so nobody needs the terminal after `starling setup`:

- Claude Code: connected or not, and the sentence to type in a chat (`Join Starling as api`).
- Agents on this laptop: folder, chat open or closed, what it works on, "Wake when the chat is closed", remove.
- People: add (shows a one-time sign-in QR and link, never a token), new link, remove.
- Laptops: add (one-time code), join another mesh, remove.

Same rules as the rest: one card per job, rows that open a sheet, destructive buttons ask "Tap again to confirm" on the button itself, no emojis. The user guide is [SETUP.md](../SETUP.md).

