#!/usr/bin/env python3
"""Build the "Share to Starling" Apple Shortcut (app/src/share.shortcut).

The Shortcut holds no key and no address. When someone adds it, it asks for their share
code ("<base>|<key>", made in the Starling console: your name, then Share from other apps).
In any app's Share menu it then asks which agent to send to and for an optional note, and
posts each shared item to <base>/api/share with the key.

Run on a Mac (needs the `shortcuts` command to sign it):
    python3 scripts/make-share-shortcut.py
"""

import os
import plistlib
import subprocess
import sys
import tempfile
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "app", "src", "share.shortcut")
OBJ = "￼"  # where a variable sits inside a text field


def uid():
    return str(uuid.uuid4()).upper()


def out(u, name):
    """A previous action's output."""
    return {"OutputUUID": u, "Type": "ActionOutput", "OutputName": name}


REPEAT_ITEM = {"Type": "Variable", "VariableName": "Repeat Item"}
SHORTCUT_INPUT = {"Type": "ExtensionInput"}


def att(v):
    """A field that is just one variable."""
    return {"Value": v, "WFSerializationType": "WFTextTokenAttachment"}


def text(*parts):
    """A text field: plain strings and variables, in order."""
    s, atts = "", {}
    for p in parts:
        if isinstance(p, str):
            s += p
        else:
            atts[f"{{{len(s)}, 1}}"] = p
            s += OBJ
    return {"Value": {"string": s, "attachmentsByRange": atts}, "WFSerializationType": "WFTextTokenString"}


def fields(items):
    """A dictionary field (headers, form). items: (key, value, item type: 0 text, 5 file)."""
    rows = []
    for k, v, t in items:
        rows.append({"WFItemType": t, "WFKey": text(k), "WFValue": att(v) if t == 5 else text(*v)})
    return {"Value": {"WFDictionaryFieldValueItems": rows}, "WFSerializationType": "WFDictionaryFieldValue"}


def action(ident, **params):
    return {"WFWorkflowActionIdentifier": f"is.workflow.actions.{ident}", "WFWorkflowActionParameters": params}


def build():
    code, split, base, key = uid(), uid(), uid(), uid()
    agents_res, agents, msg0, chosen, note = uid(), uid(), uid(), uid(), uid()
    kinds, kind, endif, msg, ifa, rep, endrep = uid(), uid(), uid(), uid(), uid(), uid(), uid()
    auth = [("Authorization", ["Bearer ", out(key, "Item from List")], 0)]
    url = lambda path: text(out(base, "Item from List"), path)
    post = lambda form: action(
        "downloadurl",
        WFURL=url("/api/share"),
        WFHTTPMethod="POST",
        ShowHeaders=True,
        WFHTTPHeaders=fields(auth),
        WFHTTPBodyType="Form",
        WFFormValues=fields(form),
    )
    to_note = [("to", [out(chosen, "Chosen Item")], 0), ("note", [out(note, "Provided Input")], 0)]
    acts = [
        # 0: the share code, asked for when the Shortcut is added.
        action("gettext", UUID=code, WFTextActionText=""),
        action("text.split", UUID=split, text=att(out(code, "Text")), WFTextSeparator="Custom", WFTextCustomSeparator="|"),
        action("getitemfromlist", UUID=base, WFInput=att(out(split, "Split Text")), WFItemSpecifier="First Item"),
        action("getitemfromlist", UUID=key, WFInput=att(out(split, "Split Text")), WFItemSpecifier="Last Item"),
        # Which agents exist (your central AI first).
        action("downloadurl", UUID=agents_res, WFURL=url("/api/share/agents"), WFHTTPMethod="GET", ShowHeaders=True, WFHTTPHeaders=fields(auth)),
        action("getvalueforkey", UUID=agents, WFInput=att(out(agents_res, "Contents of URL")), WFDictionaryKey="agents"),
        # No list (a removed key, the laptops offline): say why and stop.
        action("conditional", GroupingIdentifier=ifa, WFControlFlowMode=0, WFCondition=101,
               WFInput={"Type": "Variable", "Variable": att(out(agents, "Dictionary Value"))}),
        action("getvalueforkey", UUID=msg0, WFInput=att(out(agents_res, "Contents of URL")), WFDictionaryKey="message"),
        action("alert", WFAlertActionTitle="Starling", WFAlertActionMessage=text("Couldn't reach Starling. ", out(msg0, "Dictionary Value")), WFAlertActionCancelButtonShown=False),
        action("exit"),
        action("conditional", GroupingIdentifier=ifa, WFControlFlowMode=2),
        action("choosefromlist", UUID=chosen, WFInput=att(out(agents, "Dictionary Value")), WFChooseFromListActionPrompt="Send to"),
        action("ask", UUID=note, WFAskActionPrompt="Add a note (optional)", WFInputType="Text", WFAskActionDefaultAnswer=""),
        # Each shared thing: links and text as text, anything else as a file.
        action("repeat.each", GroupingIdentifier=rep, WFControlFlowMode=0, WFInput=att(SHORTCUT_INPUT)),
        action("getitemtype", UUID=kind, WFInput=att(REPEAT_ITEM)),
        action("gettext", UUID=kinds, WFTextActionText="|URL|Text|Rich Text|Safari web page|Article|Email address|Phone number|Date|Location|"),
        action("conditional", GroupingIdentifier=endif, WFControlFlowMode=0, WFCondition=99,
               WFInput={"Type": "Variable", "Variable": att(out(kinds, "Text"))},
               WFConditionalActionString=text("|", out(kind, "Type"), "|")),
        post(to_note + [("text", [REPEAT_ITEM], 0)]),
        action("conditional", GroupingIdentifier=endif, WFControlFlowMode=1),
        post(to_note + [("file", REPEAT_ITEM, 5)]),
        action("conditional", UUID=endif, GroupingIdentifier=endif, WFControlFlowMode=2),
        action("getvalueforkey", UUID=msg, WFInput=att(out(endif, "If Result")), WFDictionaryKey="message"),
        action("repeat.each", UUID=endrep, GroupingIdentifier=rep, WFControlFlowMode=2),
        action("notification", WFNotificationActionTitle="Starling", WFNotificationActionBody=text(out(endrep, "Repeat Results")), WFNotificationActionSound=False),
    ]
    return {
        "WFWorkflowActions": acts,
        "WFWorkflowClientVersion": "2302.0.4",
        "WFWorkflowMinimumClientVersion": 900,
        "WFWorkflowMinimumClientVersionString": "900",
        "WFWorkflowIcon": {"WFWorkflowIconStartColor": 255, "WFWorkflowIconGlyphNumber": 61440},
        "WFWorkflowImportQuestions": [
            {
                "ActionIndex": 0,
                "Category": "Parameter",
                "ParameterKey": "WFTextActionText",
                "DefaultValue": "",
                "Text": "Paste your Starling share code (in Starling: tap your name, then Share from other apps).",
            }
        ],
        "WFWorkflowTypes": ["ActionExtension"],
        "WFWorkflowHasShortcutInputVariables": True,
        "WFWorkflowInputContentItemClasses": [
            "WFAppStoreAppContentItem", "WFArticleContentItem", "WFContactContentItem", "WFDateContentItem",
            "WFEmailAddressContentItem", "WFGenericFileContentItem", "WFImageContentItem", "WFiTunesProductContentItem",
            "WFLocationContentItem", "WFDCMapsLinkContentItem", "WFAVAssetContentItem", "WFPDFContentItem",
            "WFPhoneNumberContentItem", "WFRichTextContentItem", "WFSafariWebPageContentItem", "WFStringContentItem",
            "WFURLContentItem",
        ],
        "WFWorkflowOutputContentItemClasses": [],
        # Run from the Shortcuts app or a widget (no input): share what's on the clipboard.
        "WFWorkflowNoInputBehavior": {"Name": "WFWorkflowNoInputBehaviorGetClipboard", "Parameters": {}},
        "WFQuickActionSurfaces": [],
    }


def main():
    with tempfile.TemporaryDirectory() as d:
        raw = os.path.join(d, "Share to Starling.shortcut")
        with open(raw, "wb") as f:
            plistlib.dump(build(), f, fmt=plistlib.FMT_BINARY)
        r = subprocess.run(["shortcuts", "sign", "--mode", "anyone", "--input", raw, "--output", OUT], capture_output=True, text=True)
        if r.returncode != 0 or not os.path.exists(OUT):
            sys.exit(f"signing failed: {r.stderr.strip()}")
    print(f"wrote {os.path.relpath(OUT)} ({os.path.getsize(OUT)} bytes)")


if __name__ == "__main__":
    main()
