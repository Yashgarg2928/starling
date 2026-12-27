#!/usr/bin/env python3
"""Import a saved-links markdown list (luffy's format) into Starling Mind.

    python3 scripts/mind-import-links.py ~/luffy/saved-links.md [--port 7777] [--home ~/.starling] [--dry-run]

Each entry looks like:

    - **Title**: description ...
      https://www.instagram.com/reel/ID/
      Repo: https://github.com/... (note)        -> attached as a repo
      Site: https://... (note)                   -> attached as a link
      To get: ...                                -> a key point
      Possibly useful for: TDR videos and ...    -> useful_for tags
      luffy's verdict: ...                       -> verdict

Already-saved links are not duplicated: Mind returns the existing card, and this
script then only fills in fields that are still empty.
"""
import argparse, json, os, re, sys, urllib.request

PROJECTS = [  # (tag, words that mean it)
    ("video-pipeline", ["video-pipeline", "video pipeline", "toon", "video production", "content"]),
    ("tdr", ["tdr", "drawing room"]),
    ("reel-club", ["reel club"]),
    ("dasch", ["dasch"]),
    ("knomi", ["knomi"]),
    ("starling", ["starling"]),
]


def projects_in(text):
    t = text.lower()
    return [tag for tag, words in PROJECTS if any(w in t for w in words)]


def parse(md):
    entries, cur, section = [], None, ""
    for line in md.splitlines():
        if line.startswith("## "):
            section = line[3:].strip()
            continue
        m = re.match(r"- \*\*(.+?)\*\*:?\s*(.*)", line)
        if m:
            t = m.group(1).strip()
            if len(t) > 1 and t[0] == '"' and t[-1] == '"':
                t = t[1:-1]
            cur = {"title": t, "summary": m.group(2).strip(),
                   "section": section, "lines": []}
            entries.append(cur)
            continue
        if cur and line.startswith("  ") and line.strip():
            cur["lines"].append(line.strip())
    out = []
    for e in entries:
        card = {"title": e["title"], "summary": e["summary"], "key_points": [], "resources": [], "status": "ready"}
        useful = projects_in(e["section"])
        for l in e["lines"]:
            low = l.lower()
            if re.match(r"https?://", l) and "url" not in card:
                card["url"] = l.split()[0]
            elif low.startswith(("repo:", "site:")):
                kind = "repo" if low.startswith("repo:") else "link"
                rest = l.split(":", 1)[1].strip()
                um = re.match(r"(https?://\S+)\s*(.*)", rest)
                if um:
                    card["resources"].append({"kind": kind, "url": um.group(1),
                                              "title": (um.group(2).strip(" ()") or kind.title())[:200]})
            elif low.startswith("possibly useful for:"):
                txt = l.split(":", 1)[1].strip()
                card["useful_text"] = txt
                useful += projects_in(txt)
            elif low.startswith("luffy's verdict:") or low.startswith("luffy’s verdict:"):
                card["verdict"] = l.split(":", 1)[1].strip()
            elif low.startswith("to get:"):
                card["key_points"].append(l)
            else:
                card["key_points"].append(l)
        if not card.get("verdict") and card.get("useful_text"):
            card["verdict"] = "Possibly useful for " + card["useful_text"]
        card.pop("useful_text", None)
        card["useful_for"] = sorted(set(useful))
        am = re.search(r"by (@[\w.]+(?: \([^)]+\))?)", e["summary"])
        if am:
            card["author"] = am.group(1)
        tags = re.findall(r"#(\w+)", e["summary"])
        if tags:
            card["tags"] = [t.lower() for t in tags][:10]
        if not card["key_points"]:
            card.pop("key_points")
        if card.get("url"):
            out.append(card)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("file")
    ap.add_argument("--port", type=int, default=7777)
    ap.add_argument("--home", default=os.environ.get("STARLING_HOME") or os.path.expanduser("~/.starling"))
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args()
    cards = parse(open(os.path.expanduser(a.file), encoding="utf-8").read())
    if a.dry_run:
        print(json.dumps(cards, indent=1, ensure_ascii=False))
        return
    token = open(os.path.join(a.home, "owner.token")).read().strip()

    def call(method, params):
        req = urllib.request.Request(f"http://127.0.0.1:{a.port}/api/mind",
                                     data=json.dumps({"method": method, "params": params}).encode(),
                                     headers={"Authorization": f"Bearer {token}", "X-Starling": "1",
                                              "Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=20) as r:
            return json.loads(r.read())

    made = existed = 0
    for c in cards:
        res = c.pop("resources")
        r = call("mind_add", c)
        cid = r["id"]
        if r.get("created"):
            made += 1
            for x in res:
                call("mind_attach", {"id": cid, **x})
        else:
            existed += 1
            full = call("mind_get", {"id": cid})
            fill = {k: v for k, v in c.items() if k != "url" and v and not full.get(k)}
            if fill:
                call("mind_update", {"id": cid, **fill})
            have = {x.get("url") for x in full.get("resources", [])}
            for x in res:
                if x["url"] not in have:
                    call("mind_attach", {"id": cid, **x})
        print(("saved   " if r.get("created") else "existed ") + cid + "  " + c["title"][:70])
    print(f"{made} new card(s), {existed} already saved.")


if __name__ == "__main__":
    sys.exit(main())
