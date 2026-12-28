#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Tests of the Revit importer in a real Revit, through the MCP server of pyRevit.

    python run_in_revit.py TEMPLATE.rte [WORK [SAVED]]
        runs the tests in new projects, and imports the scan of a work folder
        both ways. SAVED is a folder made by "s2p save"; its model.sat is read
        as well. Needs no approval. The open project is left alone. "none" for
        TEMPLATE starts from an empty project without pipe and duct types.

    python run_in_revit.py --undo TITLE WORK
        imports into the open project, undoes it with one undo, and checks that
        everything is gone. The title is asked for so that this never runs in a
        real project by accident. Each import needs an approval in Revit.
"""

import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import import_to_revit as importer  # noqa: E402
import pyrevit_mcp  # noqa: E402

FIND = "import os, sys\nsys.path.insert(0, inputs['tests'])\nimport revit_cases\n"


def query(server, document, script, **inputs):
    inputs["tests"] = HERE
    arguments = {
        "script": FIND + script,
        "title": "PrimeScan tests",
        "engine": "cpython",
        "workspace": os.path.dirname(HERE),
        "timeout_s": importer.RUN_SECONDS,
        "inputs": inputs,
    }
    if document:
        arguments["document"] = document
    return importer.outcome(server.call("run_query", arguments, importer.RUN_SECONDS))


def cases(server, template, work=None, saved=None):
    template = "" if template == "none" else os.path.abspath(template)
    path = os.path.join(os.path.abspath(work), "elements.json") if work else None
    result = query(server, None, "result = revit_cases.run(app, inputs)", template=template, path=path)
    print(result["text"])
    good = result["good"]
    if saved:
        saved = os.path.abspath(saved)
        result = query(server, None, "result = revit_cases.read_sat(app, inputs)", template=template, saved=saved)
        print(result["text"])
        good = good and result["good"]
    return good


def undo(server, title, work):
    path = os.path.join(os.path.abspath(work), "elements.json")

    def counted():
        return query(server, title, "result = revit_cases.count_all(doc, inputs['path'])", path=path)

    before = counted()
    good = before["scan"] == 0
    for way in ("shapes", "native"):
        print("Importing as {0}. Please approve it in Revit.".format(way), flush=True)
        made = importer.total(importer.in_revit(server, title, path, way))
        during = counted()
        # The same command as Undo in the menu of Revit.
        query(
            server,
            title,
            "from Autodesk.Revit.UI import PostableCommand, RevitCommandId\n"
            "uiapp.PostCommand(RevitCommandId.LookupPostableCommandId(PostableCommand.Undo))\n"
            "result = {}",
        )
        time.sleep(3)
        after = counted()
        print("  {0} made; before {1}, imported {2}, after one undo {3}".format(made, before, during, after))
        good = good and during["scan"] == made > 0 and after == before
    return good


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with pyrevit_mcp.Server([pyrevit_mcp.Computer().find_pyrevit(), "mcp"]) as server:
        if sys.argv[1] == "--undo":
            good = undo(server, *sys.argv[2:4])
        else:
            good = cases(server, *sys.argv[1:4])
    print("PASSED" if good else "FAILED")
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
