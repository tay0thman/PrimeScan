#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""The parts of the Revit importer that need no Revit: wizard, questions, answers."""

import copy
import json
import os
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import import_to_revit as importer  # noqa: E402
import pyrevit_mcp  # noqa: E402
from test_s2p_elements import SAMPLE, framed  # noqa: E402

CONTEXT = {
    "agent": {"policy": "ask"},
    "document": {"title": "House", "path": "C:/House.rvt", "is_family": False},
}
DONE = {"new": 0, "updated": 2, "unchanged": 0, "removed": 3}
PLAN = {
    "project": "House",
    "shapes": {"made": [["Pipes", "as shapes", 2]], "failed": [], **DONE, "unsure": 1, "notes": ["Here."]},
    "native": {"made": [["Pipes", "as Revit pipes", 2]], "failed": [], **DONE, "unsure": 1, "notes": []},
}

# Answers like the MCP server of pyRevit: one line of JSON for each question.
FAKE_SERVER = """
import json, sys
for line in sys.stdin:
    q = json.loads(line)
    if "id" not in q:
        continue
    if q["method"] == "stop":
        break
    if q["method"] == "tools/call":
        print("a line that is not an answer")
        a = q["params"]["arguments"]
        text = json.dumps({"tool": q["params"]["name"], "arguments": a}) if a.get("json", True) else "just words"
        r = {"content": [{"type": "text", "text": text}]}
    else:
        r = {}
    print(json.dumps({"jsonrpc": "2.0", "id": q["id"], "result": r}), flush=True)
"""


class FakeComputer(object):
    """Everything is fine up to a step, and `fix` repairs one more."""

    def __init__(self, good):
        self.good = good

    def find_pyrevit(self):
        return "pyrevit.exe" if self.good > 0 else None

    def has_mcp(self):
        return self.good > 1

    def is_switched_on(self):
        return self.good > 2

    def is_revit_open(self):
        return self.good > 3

    def context(self):
        if self.good == 4:
            return {"error": "revit_busy", "message": "Revit is busy."}
        context = json.loads(json.dumps(CONTEXT))
        if self.good == 5:
            context["document"] = None
        if self.good == 6:
            context["agent"]["policy"] = "readonly"
        return context


class Wizard(unittest.TestCase):
    def test_each_missing_step_has_its_own_help(self):
        helps = []
        for good in range(len(pyrevit_mcp.STEPS)):
            found, text, context = pyrevit_mcp.check(FakeComputer(good))
            self.assertEqual((found, context), (good, None))
            helps.append(text)
        self.assertEqual(len(set(helps)), len(pyrevit_mcp.STEPS))
        self.assertIn("Revit is busy.", helps[4])
        found, text, context = pyrevit_mcp.check(FakeComputer(7))
        self.assertEqual((found, text, context), (7, None, CONTEXT))

    def test_it_goes_on_until_everything_works(self):
        computer, said = FakeComputer(0), []

        def fix(_):
            computer.good += 1
            return ""

        self.assertEqual(pyrevit_mcp.wizard(computer, fix, said.append), CONTEXT)
        text = "\n".join(said)
        self.assertEqual(text.count("Next step:"), 7)
        self.assertIn("[x] pyRevit is installed\n  [ ] It has", text)

    def test_it_can_be_stopped(self):
        self.assertIsNone(pyrevit_mcp.wizard(FakeComputer(2), lambda _: "q", lambda _: None))
        self.assertIsNone(pyrevit_mcp.wizard(FakeComputer(2), self.fail, lambda _: None, wait=False))

        def closed(_):
            raise EOFError

        self.assertIsNone(pyrevit_mcp.wizard(FakeComputer(2), closed, lambda _: None))

    def test_a_family_is_not_a_project(self):
        computer = FakeComputer(7)
        family = dict(CONTEXT, document={"title": "Door", "is_family": True})
        with mock.patch.object(computer, "context", lambda: family):
            self.assertEqual(pyrevit_mcp.check(computer)[0], 5)


class Talking(unittest.TestCase):
    def test_questions_and_answers(self):
        with pyrevit_mcp.Server([sys.executable, "-c", FAKE_SERVER]) as server:
            self.assertEqual(server.call("run", {"a": 1}), {"tool": "run", "arguments": {"a": 1}})
            self.assertEqual(server.call("run", {"json": False}), {"error": "unknown", "message": "just words"})

    def test_a_server_that_stops_is_reported(self):
        with self.assertRaises(pyrevit_mcp.RevitError):
            pyrevit_mcp.Server([sys.executable, "-c", "pass"])
        with pyrevit_mcp.Server([sys.executable, "-c", FAKE_SERVER]) as server:
            with self.assertRaises(pyrevit_mcp.RevitError):
                server._ask("stop", {})

    def test_a_silent_server_is_not_waited_for_forever(self):
        with mock.patch.object(pyrevit_mcp, "ANSWER_SECONDS", 0.2):
            with pyrevit_mcp.Server([sys.executable, "-c", FAKE_SERVER]) as server:
                server._process.stdin.flush()
                with mock.patch.object(server, "_send"):
                    with self.assertRaises(pyrevit_mcp.RevitError):
                        server.call("run", {}, 0.2)


class Outcomes(unittest.TestCase):
    def test_every_kind_of_failure_is_told(self):
        for answer, words in (
            ({"decision": "rejected", "result": {}}, "not approved"),
            ({"status": "failed", "error": {"code": "timeout", "message": "Too slow."}}, "Too slow."),
            ({"error": "document_changed", "message": "Another project."}, "Another project."),
            ({"error": "revit_busy"}, "revit_busy"),
            ({"result": {"error": "Too far away."}}, "Too far away."),
            ({}, "no result"),
        ):
            with self.assertRaisesRegex(pyrevit_mcp.RevitError, words):
                importer.outcome(answer)
        self.assertEqual(importer.outcome({"decision": "committed", "result": {"made": []}}), {"made": []})


class Importing(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = os.path.join(folder.name, "elements.json")
        with open(self.path, "w", encoding="utf-8") as f:
            json.dump(SAMPLE, f)
        self.asked = []
        self.said = []

    def run_with(self, arguments, typed=(), decision="committed"):
        typed = list(typed)
        test = self

        class FakeServer(object):
            def __init__(self, command):
                pass

            def __enter__(self):
                return self

            def __exit__(self, *_):
                pass

            def call(self, tool, arguments, seconds=0):
                test.asked.append((tool, arguments["inputs"]["action"], arguments["document"]))
                test.detailed = arguments["inputs"]["detailed"]
                test.choice = arguments["inputs"]["choice"]
                if arguments["inputs"]["action"] == "plan":
                    return {"decision": "rolled_back", "result": PLAN}
                return {"decision": decision, "result": PLAN[arguments["inputs"]["action"]]}

        with mock.patch.object(pyrevit_mcp, "Server", FakeServer):
            with mock.patch.object(pyrevit_mcp, "wizard", lambda **_: CONTEXT):
                return importer.main(arguments, lambda _: typed.pop(0), self.said.append)

    def test_nothing_is_changed_without_an_answer(self):
        plan = ("run_query", "plan", "C:/House.rvt")
        self.assertEqual(self.run_with([self.path, "--dry-run"]), 0)
        self.assertEqual(self.run_with([self.path], ["maybe", "", "q"]), 0)
        self.assertEqual(self.asked, [plan, plan])
        self.assertIn("2 are in the project already", "\n".join(self.said))

    def test_both_ways(self):
        for typed, way in (("1", "shapes"), ("2", "native")):
            self.assertEqual(self.run_with([self.path], [typed]), 0)
            self.assertEqual(self.asked[-1], ("run_modify", way, "C:/House.rvt"))
            self.assertEqual(self.run_with([self.path, "--as", way]), 0)
            self.assertEqual(self.asked[-1], ("run_modify", way, "C:/House.rvt"))
        self.assertIn("2 elements in House: 0 new, 2 updated, 0 unchanged. 3 taken out", "\n".join(self.said))

    def test_the_model_is_asked_for_only_if_there_is_a_detail(self):
        self.assertEqual(self.run_with([self.path], ["1"]), 0)
        self.assertFalse(self.detailed)
        data = copy.deepcopy(SAMPLE)
        framed(data)
        with open(self.path, "w", encoding="utf-8") as f:
            json.dump(data, f)
        for typed, detailed in (("c", False), ("d", True)):
            self.assertEqual(self.run_with([self.path], ["1", typed]), 0)
            self.assertEqual(self.detailed, detailed)
        # Without a person, the clean one comes in unless told otherwise.
        self.run_with([self.path, "--as", "shapes"])
        self.assertFalse(self.detailed)
        self.run_with([self.path, "--as", "shapes", "--model", "detailed"])
        self.assertTrue(self.detailed)
        count = len(self.asked)
        self.assertEqual(self.run_with([self.path], ["1", "q"]), 0)
        self.assertEqual([a[1] for a in self.asked[count:]], ["plan"])

    def test_other_programs_say_what_to_leave_out_and_get_one_line(self):
        words = [self.path, "--as", "shapes", "--without", "wall", "--without", "door"]
        words += ["--without-level", "L2", "--box=-1,2,3,4,5,6,30", "--answer"]
        self.assertEqual(self.run_with(words), 0)
        self.assertEqual(
            self.choice, {"without": ["wall", "door"], "without_levels": ["L2"], "box": [-1, 2, 3, 4, 5, 6, 30]}
        )
        (line,) = self.said
        self.assertTrue(json.loads(line)["good"])
        self.assertIn("2 elements in House", json.loads(line)["text"])
        self.assertEqual(self.run_with([self.path, "--as", "shapes", "--answer"], (), "rejected"), 1)
        self.assertFalse(json.loads(self.said[-1])["good"])

    def test_a_rejected_import_is_not_called_done(self):
        self.assertEqual(self.run_with([self.path], ["1"], "rejected"), 1)
        self.assertIn("nothing was changed", self.said[-1])

    def test_a_wrong_file_is_found_before_revit_is_needed(self):
        with mock.patch.object(pyrevit_mcp, "wizard", self.fail):
            self.assertEqual(importer.main([HERE], self.fail, self.said.append), 1)


if __name__ == "__main__":
    unittest.main()
