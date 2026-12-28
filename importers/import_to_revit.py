#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Brings the fitted elements of PrimeScan into the open Revit project.

Open the project in Revit, then run this with the work folder of the scan:

    python import_to_revit.py X:\\work\\building

It first shows what would be made, without changing anything, and asks how the
elements should come in: as shapes, exactly as measured, or as real pipes and
ducts of Revit. If there are real profiles and parts, it also asks for the clean
or the detailed model. Revit then asks for approval before it keeps them. One undo in
Revit takes a whole import back.

Importing again updates what is there: nothing comes in twice, and what is no
longer in the file goes. `--without wall` leaves a type out and takes it out of
the project; repeat it for more types. What was imported is on the workset
PrimeScans, if the project has worksets.

It reaches Revit through the MCP server of pyRevit. If that is missing or
switched off, a wizard shows what to do. No Rhino is involved.
"""

import argparse
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import pyrevit_mcp  # noqa: E402
import s2p_elements  # noqa: E402

TITLE = "PrimeScan import"
# The approval in Revit waits for a person.
RUN_SECONDS, APPROVAL_SECONDS = 1800, 3600

SCRIPT = """
import s2p_revit
result = s2p_revit.run(doc, uidoc.ActiveView if uidoc else None, inputs)
"""


def in_revit(server, document, path, action, detailed=False, choice=None):
    """Runs s2p_revit.py in Revit. `action` is plan, shapes or native."""
    arguments = {
        "script": SCRIPT,
        "title": TITLE,
        "engine": "cpython",
        "workspace": HERE,
        "document": document,
        "timeout_s": RUN_SECONDS,
        "inputs": {"path": os.path.abspath(path), "action": action, "detailed": detailed, "choice": choice},
    }
    if action == "plan":
        answer = server.call("run_query", arguments, RUN_SECONDS)
    else:
        answer = server.call("run_modify", arguments, RUN_SECONDS + APPROVAL_SECONDS)
    return outcome(answer)


def outcome(answer):
    """The result of a run, or an error that says why there is none."""
    if "rejected" in (answer.get("status"), answer.get("decision")):
        raise pyrevit_mcp.RevitError("The import was not approved in Revit, so nothing was changed.")
    error = answer.get("error")
    if error:
        if isinstance(error, dict):
            error = error.get("message") or error.get("code")
        raise pyrevit_mcp.RevitError(answer.get("message") or str(error))
    result = answer.get("result")
    if not isinstance(result, dict):
        raise pyrevit_mcp.RevitError("Revit gave no result.")
    if result.get("error"):
        raise pyrevit_mcp.RevitError(result["error"])
    return result


def report(result):
    lines = ["  {0:,}  {1} {2}".format(n, name, way) for name, way, n in result["made"]]
    if result["unsure"]:
        lines.append("{0:,} of them need a look: the shape or the type is unsure.".format(result["unsure"]))
    failed = result["failed"]
    if failed:
        more = " and {0:,} more".format(len(failed) - 20) if len(failed) > 20 else ""
        lines.append("Could not be built: " + ", ".join(failed[:20]) + more)
    return lines + result["notes"]


def total(result):
    return sum(n for _, _, n in result["made"])


def show_plan(plan, say):
    say("\n{0:,} elements for the project {1}.".format(total(plan["shapes"]), plan["project"]))
    for title, key in (("1  As shapes, exactly as measured", "shapes"), ("2  As Revit pipes and ducts", "native")):
        say("\n" + title)
        for line in report(plan[key]):
            say("   " + line)
    there, removed = plan["shapes"]["updated"], plan["shapes"]["removed"]
    if there or removed:
        say(
            "\n{0:,} are in the project already and are updated where they changed, {1:,} are new, "
            "and {2:,} are taken out.".format(there, plan["shapes"]["new"], removed)
        )


def choose(ask):
    while True:
        answer = ask("\nType 1 or 2 to import, or q to stop: ").strip().lower()
        if answer in ("1", "2", "q"):
            return {"1": "shapes", "2": "native", "q": None}[answer]


def choose_model(ask, details):
    """Whether to bring in the detailed model. None to stop."""
    question = "\nType c for the clean model, d for real profiles and parts of {0:,} elements, or q to stop: "
    while True:
        answer = ask(question.format(details)).strip().lower()
        if answer in ("c", "d", "q"):
            return {"c": False, "d": True, "q": None}[answer]


def box(text):
    values = [float(v) for v in text.split(",")]
    if len(values) != 7:
        raise ValueError("not a box")
    return values


def main(arguments=None, ask=input, say=print):
    parser = argparse.ArgumentParser(description="Import the elements of PrimeScan into the open Revit project.")
    parser.add_argument("work", nargs="?", help="work folder of the scan, or its elements.json")
    parser.add_argument("--as", dest="way", choices=("shapes", "native"), help="do not ask how to import")
    parser.add_argument("--model", choices=("clean", "detailed"), help="do not ask which model; clean if only --as is given")
    parser.add_argument("--without", action="append", metavar="TYPE", help="leave out a type, such as wall")
    parser.add_argument("--without-level", action="append", metavar="ID", help="leave out a level, such as L2")
    parser.add_argument(
        "--box", type=box, help="only touch what is in it: center, size and angle, as X,Y,Z,LONG,WIDE,HIGH,TURN"
    )
    parser.add_argument("--answer", action="store_true", help="for other programs: one line of JSON at the end")
    parser.add_argument("--dry-run", action="store_true", help="only show what would be made")
    parser.add_argument("--check", action="store_true", help="only check that Revit can be reached")
    options = parser.parse_args(arguments)
    if not options.work and not options.check:
        parser.error("give the work folder of the scan")
    if not options.answer:
        return work(options, ask, say)
    if not options.way:
        parser.error("--answer needs --as")
    said = []
    code = work(options, ask, said.append)
    say(json.dumps({"good": code == 0, "text": "\n".join(said).strip()}))
    return code


def work(options, ask, say):
    choice = {"without": options.without, "without_levels": options.without_level, "box": options.box}
    try:
        if options.work:
            # Finds a wrong or damaged file before Revit is needed.
            details = s2p_elements.load(options.work).details
        wait = pyrevit_mcp.is_interactive() and not options.answer
        context = pyrevit_mcp.wizard(ask=ask, say=say, wait=wait)
        if context is None:
            return 1
        if options.check:
            say("Revit can be reached. The open project is {0}.".format(context["document"].get("title")))
            return 0
        document = context["document"].get("path") or context["document"].get("title")
        with pyrevit_mcp.Server([pyrevit_mcp.Computer().find_pyrevit(), "mcp"]) as server:
            if not options.answer or options.dry_run:
                detailed = options.model == "detailed"
                plan = in_revit(server, document, options.work, "plan", detailed, choice)
                show_plan(plan, say)
            if options.dry_run:
                say("\nNothing was changed.")
                return 0
            way = options.way or choose(ask)
            if way is None:
                say("Nothing was changed.")
                return 0
            detailed = options.model == "detailed"
            if options.model is None and options.way is None and details:
                detailed = choose_model(ask, details)
                if detailed is None:
                    say("Nothing was changed.")
                    return 0
            if not options.answer:
                say("\nImporting. Revit asks for your approval at the end.")
            result = in_revit(server, document, options.work, way, detailed, choice)
    except (s2p_elements.ElementsError, pyrevit_mcp.RevitError) as e:
        say("The import did not run. {0}".format(e))
        return 1
    say(
        "\n{0:,} elements in {1}: {2:,} new, {3:,} updated, {4:,} unchanged. {5:,} taken out. "
        "One undo in Revit takes this back.".format(
            total(result),
            context["document"].get("title"),
            result["new"],
            result["updated"],
            result["unchanged"],
            result["removed"],
        )
    )
    for line in report(result):
        say(line)
    return 0


if __name__ == "__main__":
    sys.exit(main())
