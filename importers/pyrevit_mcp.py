#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Talks to Revit through the MCP server of pyRevit, and helps if that fails.

pyRevit 7 comes with an MCP server that runs Python inside Revit. It is off
until it is switched on in the settings of pyRevit. The wizard in here finds
what is missing and says how to fix it. It changes no settings itself.
"""

import json
import os
import queue
import shutil
import subprocess
import sys
import threading

FOLDERS = (
    ("ProgramFiles", "pyRevit-Master"),
    ("APPDATA", "pyRevit-Master"),
    ("ProgramData", "pyRevit-Master"),
    ("ProgramFiles", "pyRevit CLI"),
    ("APPDATA", "pyRevit CLI"),
)
ANSWER_SECONDS = 60


class RevitError(Exception):
    """Revit did not do it. The message is meant for the user."""


class Server(object):
    """The MCP server of pyRevit, as a program that is asked line by line."""

    def __init__(self, command):
        self._process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        self._lines = queue.Queue()
        self._last = 0
        self._reader = threading.Thread(target=self._read, daemon=True)
        self._reader.start()
        client = {"name": "PrimeScan", "version": "0.1"}
        try:
            self._ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client})
            self._send({"method": "notifications/initialized"})
        except RevitError:
            self.close()
            raise

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def close(self):
        try:
            self._process.stdin.close()
        except OSError:
            pass
        try:
            self._process.wait(10)
        except subprocess.TimeoutExpired:
            self._process.kill()
            self._process.wait()
        self._reader.join()
        self._process.stdout.close()

    def _read(self):
        for line in self._process.stdout:
            self._lines.put(line)
        self._lines.put(None)

    def _send(self, message):
        message["jsonrpc"] = "2.0"
        try:
            self._process.stdin.write((json.dumps(message) + "\n").encode("utf-8"))
            self._process.stdin.flush()
        except OSError:
            raise RevitError("The MCP server of pyRevit stopped.")

    def _ask(self, method, params, seconds=ANSWER_SECONDS):
        self._last += 1
        self._send({"id": self._last, "method": method, "params": params})
        while True:
            try:
                line = self._lines.get(timeout=seconds)
            except queue.Empty:
                raise RevitError("Revit did not answer. Look for an open window in Revit, then try again.")
            if line is None:
                raise RevitError("The MCP server of pyRevit stopped.")
            try:
                answer = json.loads(line.decode("utf-8"))
            except ValueError:
                continue
            if answer.get("id") == self._last:
                if "error" in answer:
                    raise RevitError(answer["error"].get("message", "The MCP server of pyRevit refused."))
                return answer["result"]

    def call(self, tool, arguments, seconds=ANSWER_SECONDS):
        """The answer of a tool as plain data. Errors are in it, under `error`."""
        result = self._ask("tools/call", {"name": tool, "arguments": arguments}, seconds)
        text = "".join(c.get("text", "") for c in result.get("content", []))
        try:
            return json.loads(text)
        except ValueError:
            return {"error": "unknown", "message": text}


class Computer(object):
    """What the wizard looks at. The tests use another one."""

    def __init__(self):
        self.exe = None

    def find_pyrevit(self):
        places = [os.path.join(os.environ.get(root, ""), name, "bin", "pyrevit.exe") for root, name in FOLDERS]
        places.append(shutil.which("pyrevit") or "")
        self.exe = next((p for p in places if os.path.isfile(p)), None)
        return self.exe

    def _ask_pyrevit(self, *words):
        found = subprocess.run([self.exe] + list(words), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60)
        return found.stdout.decode("utf-8", "replace")

    def has_mcp(self):
        return "MCP server" in self._ask_pyrevit("mcp", "--help")

    def is_switched_on(self):
        return "enabled" in self._ask_pyrevit("configs", "agent").lower()

    def is_revit_open(self):
        found = subprocess.run(["tasklist", "/fi", "imagename eq Revit.exe"], stdout=subprocess.PIPE)
        return b"revit.exe" in found.stdout.lower()

    def context(self):
        with Server([self.exe, "mcp"]) as server:
            return server.call("get_context", {})


INSTALL = """Install pyRevit
  1. Close Revit.
  2. Get the installer of pyRevit 7.1 or newer: github.com/pyrevitlabs/pyRevit/releases
  3. Run it, start Revit, and check that there is a pyRevit tab."""

UPDATE = """Update pyRevit
  This pyRevit is too old: its own MCP server came with version 7.
  1. Close Revit.
  2. Get the installer of pyRevit 7.1 or newer: github.com/pyrevitlabs/pyRevit/releases
  3. Run it over the old one, then start Revit."""

SWITCH_ON = """Switch on the MCP server of pyRevit
  1. In Revit, open the pyRevit tab, then Settings.
  2. Open the section "Agent Runtime (MCP)".
  3. Tick "Agent Host (Beta)".
  4. Keep "Ask for my approval in Revit before every change".
  5. Save the settings, and answer Yes to reload pyRevit.
  While it is on, programs of your Windows user can run Python in Revit."""

OPEN_REVIT = """Open Revit
  Start Revit and open the project that the scan belongs to."""

RELOAD = """Reload pyRevit
  Revit is open and the MCP server is switched on, but Revit does not answer.
  1. Close any window in Revit that waits for an answer.
  2. In the pyRevit tab, click Reload.
  3. If that does not help, restart Revit.
  Revit says: {0}"""

OPEN_PROJECT = """Open a project
  Open the project that the scan belongs to. A family does not work."""

ALLOW = """Allow changes
  pyRevit only lets the MCP server read at the moment.
  1. In Revit, open the pyRevit tab, then Settings, "Agent Runtime (MCP)".
  2. Choose "Ask for my approval in Revit before every change".
  3. Save the settings, and answer Yes to reload pyRevit."""

STEPS = (
    "pyRevit is installed",
    "It has its own MCP server",
    "The MCP server is switched on",
    "Revit is open",
    "Revit answers",
    "A project is open",
    "Changes are allowed",
)


def check(computer):
    """How many of the steps are fine, the help for the next one (None if all
    are), and what Revit says about itself."""
    if not computer.find_pyrevit():
        return 0, INSTALL, None
    if not computer.has_mcp():
        return 1, UPDATE, None
    if not computer.is_switched_on():
        return 2, SWITCH_ON, None
    if not computer.is_revit_open():
        return 3, OPEN_REVIT, None
    try:
        context = computer.context()
    except RevitError as e:
        return 4, RELOAD.format(e), None
    if context.get("error"):
        return 4, RELOAD.format(context.get("message") or context["error"]), None
    document = context.get("document") or {}
    if not document or document.get("is_family"):
        return 5, OPEN_PROJECT, None
    if (context.get("agent") or {}).get("policy") == "readonly":
        return 6, ALLOW, None
    return len(STEPS), None, context


def wizard(computer=None, ask=input, say=print, wait=True):
    """Walks through the steps until Revit can be reached. None if stopped."""
    computer = computer or Computer()
    while True:
        good, help_text, context = check(computer)
        if help_text is None:
            return context
        say("\nRevit cannot be reached yet:\n")
        for i, step in enumerate(STEPS):
            say("  [{0}] {1}".format("x" if i < good else " ", step))
        say("\nNext step: {0}\n".format(help_text))
        if not wait:
            return None
        try:
            if ask("Press Enter to check again, or type q to stop: ").strip().lower() == "q":
                return None
        except EOFError:
            return None


def is_interactive():
    return sys.stdin is not None and sys.stdin.isatty()
