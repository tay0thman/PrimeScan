#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Run without Rhino: python -m unittest discover -s importers/tests"""

import ast
import copy
import json
import math
import os
import re
import sys
import tempfile
import unittest

IMPORTERS = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, IMPORTERS)
import s2p_elements  # noqa: E402

SAMPLE = {
    "schema_version": "0.1.8",
    "source": {"file": "made-up.e57", "scan_count": 1, "points_read": 10},
    "units": "m",
    "origin_shift": [1000.0, 2000.0, 30.0],
    "levels": [{"id": "L1", "name": "Level 1", "z_floor": 0.5, "z_ceiling": None, "origin": "auto"}],
    "elements": [
        {
            "id": "pipe-000001",
            "class": "pipe",
            "level": "L1",
            "shape": {"type": "cylinder", "start": [1, 2, 3], "end": [5, 2, 3], "radius": 0.03},
            "size": {"measured_od": 0.06, "nominal": None, "insulated": None},
            "fit": {"rms": 0.001, "inliers": 900, "arc_deg": 180, "confidence": 0.8},
            "unseen": [[1.0, 1.5]],
            "method": "geometry",
        },
        {
            "id": "duct-000001",
            "class": "duct",
            "level": "L9",
            "shape": {
                "type": "box",
                "start": [0, 0, 3],
                "end": [0, 4, 3],
                "width": 0.6,
                "height": 0.3,
                "up": [0, 0.1, 1],
            },
            "observed_faces": ["bottom"],
            "method": "geometry",
        },
    ],
}

UP = [0, 0, 1]


def framed(data):
    """The room with a detail for its door: a frame around it and a leaf."""
    room(data)
    door = data["elements"][1]
    shape = door["shape"]
    run = [b - a for a, b in zip(shape["start"], shape["end"])]
    long = math.sqrt(sum(v * v for v in run))
    along = [v / long for v in run]
    side = [-along[1], along[0], 0.0]
    middle = [(a + b) / 2.0 for a, b in zip(shape["start"], shape["end"])]
    half, high = long / 2.0, shape["height"] / 2.0

    def at(a, s):
        return [m + a * u + s * v for m, u, v in zip(middle, along, side)]

    def ring(x, z):
        return [[-x, -z], [x, -z], [x, z], [-x, z]]

    wide = [[-half - 0.05, -high], [-half, -high], [-half, high], [half, high], [half, -high], [half + 0.05, -high]]
    wide += [[half + 0.05, high + 0.05], [-half - 0.05, high + 0.05]]
    cut = {"type": "box", "start": at(-half - 0.05, 0), "end": at(half + 0.05, 0), "width": 0.2, "up": UP}
    cut["height"] = 2 * high + 0.05
    cut["start"][2] = cut["end"][2] = middle[2] + 0.025
    door["detail"] = {
        "replaces": True,
        "bodies": [
            {
                "role": "frame",
                "basis": "measured",
                "shape": {"type": "profile", "start": at(0, -0.11), "end": at(0, 0.11), "up": UP, "outline": wide},
            },
            {
                "role": "leaf",
                "basis": "catalog",
                "source": "thickness of a 1 3/4 in leaf",
                "shape": {
                    "type": "profile",
                    "start": at(0, 0.0),
                    "end": at(0, 0.0445),
                    "up": UP,
                    "outline": ring(half - 0.003, high - 0.01),
                    # A small window in it.
                    "holes": [ring(0.1, 0.2)[::-1]],
                },
            },
        ],
        "cut": cut,
    }


# A wall of 6 x 3 m with a door and a window, and slabs.
ROOM = [
    {
        "id": "wall-000001",
        "class": "wall",
        "level": "L1",
        "shape": {"type": "box", "start": [0, 0, 2], "end": [3.6, 4.8, 2], "width": 0.2, "height": 3, "up": UP},
        "observed_faces": ["left"],
        "method": "geometry",
    },
    {
        "id": "door-000001",
        "class": "door",
        "level": "L1",
        "host": "wall-000001",
        "shape": {
            "type": "box",
            "start": [0.6, 0.8, 1.55],
            "end": [1.2, 1.6, 1.55],
            "width": 0.2,
            "height": 2.1,
            "up": UP,
        },
        "method": "geometry",
    },
    {
        "id": "window-000001",
        "class": "window",
        "level": "L1",
        "host": "wall-000001",
        "shape": {"type": "box", "start": [1.8, 2.4, 2], "end": [3, 4, 2], "width": 0.2, "height": 1, "up": UP},
        "method": "geometry",
    },
    {
        "id": "ceiling-000001",
        "class": "ceiling",
        "kind": "suspended",
        "level": "L1",
        "shape": {
            "type": "slab",
            "outline": [[0, 0], [4, 0], [4, 3], [1, 3]],
            "holes": [[[2, 1], [2, 2], [3, 2], [3, 1]]],
            "top": 3.0,
            "thickness": 0.02,
            "relief": {"origin": [0, 0], "step": 1.0, "columns": 2, "mm": [-4, None, 3, 0]},
        },
        "method": "geometry",
    },
]


PIPE = {"radius": 0.1}
DUCT = {"width": 0.6, "height": 0.3, "up": UP}


def made(new_id, shape, **more):
    return dict(more, id=new_id, level="L1", shape=shape, method="geometry", **{"class": new_id.split("-")[0]})


# Elbows, a reducer, a transition, and a column with its cone and cap.
SERVICES = [
    made(
        "pipe-fitting-000001",
        {"type": "bend", "start": [0, 0, 3], "corner": [1, 0, 3], "end": [1, 1, 3], "section": PIPE},
        connects=["pipe-000001", "pipe-000002"],
        unseen=[[0.0, 1.5]],
    ),
    made(
        "duct-fitting-000001",
        {"type": "bend", "start": [0, 5, 3], "corner": [1, 5, 3], "end": [1.6, 5.8, 3], "section": DUCT},
        kind="elbow",
    ),
    made(
        "pipe-fitting-000002",
        {"type": "taper", "start": [0, 10, 3], "end": [0.3, 10, 3.05], "axis": [1, 0, 0], "from": PIPE, "to": {"radius": 0.05}},
    ),
    made(
        "duct-fitting-000002",
        {"type": "taper", "start": [0, 15, 3], "end": [0.5, 15, 3], "axis": [1, 0, 0], "from": DUCT, "to": {"radius": 0.2}},
    ),
    made(
        "column-000001",
        {"type": "cylinder", "start": [5, 5, 0], "end": [5, 5, 2.5], "radius": 0.3},
        parts=[
            {
                "type": "taper",
                "start": [5, 5, 2.5],
                "end": [5, 5, 2.9],
                "axis": UP,
                "from": {"radius": 0.3},
                "to": {"radius": 0.6},
            },
            {
                "type": "slab",
                "outline": [[4, 4.5], [4.5, 4], [5.5, 4], [6, 4.5], [6, 5.5], [5.5, 6], [4.5, 6], [4, 5.5]],
                "top": 3.1,
                "thickness": 0.2,
            },
        ],
    ),
]


def room(data):
    data["elements"] = copy.deepcopy(ROOM)


def services(data):
    data["elements"] = copy.deepcopy(SERVICES)


class Reading(unittest.TestCase):
    def test_positions_are_those_of_the_scan_file(self):
        data = s2p_elements.ElementsFile(SAMPLE)
        pipe = data.elements[0]
        self.assertEqual(pipe.start, (1001.0, 2002.0, 33.0))
        self.assertEqual(pipe.end, (1005.0, 2002.0, 33.0))
        self.assertEqual((pipe.length, pipe.axis, pipe.radius), (4.0, (1.0, 0.0, 0.0), 0.03))
        self.assertEqual(data.levels[0].z_floor, 30.5)
        self.assertIsNone(data.levels[0].z_ceiling)

    def test_a_missing_nominal_size_stays_missing(self):
        pipe = s2p_elements.ElementsFile(SAMPLE).elements[0]
        self.assertEqual((pipe.measured_od, pipe.nominal), (0.06, None))
        self.assertEqual(pipe.unseen, [(1.0, 1.5)])

    def test_unsure_shapes_and_classes_need_a_look(self):
        for fit, of_class, wanted in ((0.8, None, False), (0.8, 0.69, True), (0.69, 0.9, True), (0.7, 0.7, False)):
            data = copy.deepcopy(SAMPLE)
            data["elements"][0]["fit"]["confidence"] = fit
            if of_class is not None:
                data["elements"][0]["class_confidence"] = of_class
            pipe, duct = s2p_elements.ElementsFile(data).elements
            self.assertEqual(pipe.needs_check, wanted)
            # Nothing is known about it, good or bad.
            self.assertFalse(duct.needs_check)

    def test_only_pipes_get_a_nominal_size(self):
        data = copy.deepcopy(SAMPLE)
        pipe = dict(s2p_elements.ElementsFile(data).elements[0].facts())
        self.assertEqual(pipe["nominal"], "no standard size")
        self.assertEqual(pipe["measured_od"], "2.362 in (60.0 mm)")
        data["elements"][0]["class"] = "bollard"
        bollard = s2p_elements.ElementsFile(data).elements[0]
        self.assertNotIn("nominal", dict(bollard.facts()))
        self.assertEqual(bollard.class_name, "Bollards")

    def test_box_directions_are_square_to_the_run(self):
        duct = s2p_elements.ElementsFile(SAMPLE).elements[1]
        self.assertEqual(duct.axis, (0.0, 1.0, 0.0))
        for got, want in zip(duct.side + duct.up, (-1.0, 0.0, 0.0, 0.0, 0.0, 1.0)):
            self.assertAlmostEqual(got, want)

    def test_walls_have_holes_for_doors_and_windows(self):
        data = copy.deepcopy(SAMPLE)
        room(data)
        wall, door, window, ceiling = s2p_elements.ElementsFile(data).elements
        self.assertEqual([e.id for e in wall.openings], [door.id, window.id])
        body = wall.body()
        ((outline, hole),) = body.pieces
        # The door reaches the floor, so it is a part of the outline.
        self.assertEqual((len(outline), len(hole)), (8, 4))
        self.assertAlmostEqual(body.volume, 0.2 * (6 * 3 - 1 * 2.1 - 2 * 1))
        # At the outer side of the wall, extruded to the other one.
        middle = [o + 3 * x + 1.5 * y + 0.1 * n for o, x, y, n in zip(body.origin, body.x, body.y, body.normal)]
        for got, want in zip(middle, (1001.8, 2002.4, 32.0)):
            self.assertAlmostEqual(got, want)
        self.assertEqual(dict(wall.facts())["thickness"], "7.874 in (200.0 mm), inferred")
        wall.observed_faces.append("right")
        self.assertEqual(dict(wall.facts())["thickness"], "7.874 in (200.0 mm)")
        self.assertEqual(dict(door.facts())["width"], "39.370 in (1000.0 mm)")
        self.assertEqual(dict(door.facts())["wall"], "wall-000001")

        self.assertEqual((ceiling.start, ceiling.end), ((1000.0, 2000.0, 32.98), (1004.0, 2003.0, 33.0)))
        self.assertAlmostEqual(ceiling.body().volume, 0.02 * (10.5 - 1))
        facts = dict(ceiling.facts())
        self.assertEqual((facts["kind"], facts["lowest_to_highest"]), ("suspended", "0.276 in (7.0 mm)"))

    def test_elbows_and_tapers(self):
        data = copy.deepcopy(SAMPLE)
        services(data)
        elbow, turn, reducer, transition, column = s2p_elements.ElementsFile(data).elements
        for got, want in (
            (elbow.center, (1000, 2001, 33)),
            (elbow.outward, (0, -1, 0)),
            (elbow.pivot, (0, 0, 1)),
            (turn.axis, (1, 0, 0)),
            (reducer.axis, (1, 0, 0)),
        ):
            for a, b in zip(got, want):
                self.assertAlmostEqual(a, b)
        self.assertAlmostEqual(elbow.length, math.pi / 2)
        self.assertAlmostEqual(turn.bend_radius, 1 / math.tan(math.atan2(0.8, 0.6) / 2))
        self.assertAlmostEqual(elbow.volume, math.pi * 0.1**2 * math.pi / 2)
        self.assertAlmostEqual(reducer.volume, math.pi * 0.3 / 3 * (0.1**2 + 0.1 * 0.05 + 0.05**2))
        self.assertIsNone(transition.volume)
        self.assertTrue(all(e.is_fitting for e in (elbow, turn, reducer, transition)) and not column.is_fitting)
        # Nobody saw the first one: it only follows from what it connects.
        self.assertEqual([e.needs_check for e in (elbow, turn, reducer)], [True, False, False])
        facts = dict(elbow.facts())
        self.assertEqual(facts["connects_to"], "pipe-000001, pipe-000002")
        self.assertEqual((facts["section"], facts["angle"]), ("diameter 7.874 in (200.0 mm)", "90.0 degrees"))
        self.assertIn(" to diameter 15.748 in", dict(transition.facts())["section"])

    def test_a_column_has_its_cap(self):
        data = copy.deepcopy(SAMPLE)
        services(data)
        column = s2p_elements.ElementsFile(data).elements[-1]
        self.assertEqual([body.kind for body in column.bodies], ["cylinder", "taper", "slab"])
        self.assertAlmostEqual(column.parts[1].volume, 0.2 * 3.5)
        self.assertEqual(column.parts[1].end[2], 33.1)

    def test_the_lower_side_of_a_floor_is_not_a_second_slab(self):
        data = copy.deepcopy(SAMPLE)
        data["schema_version"] = "0.1.4"
        room(data)
        data["elements"][3]["kind"] = "exposed"
        # Nothing above it.
        self.assertEqual(len(s2p_elements.ElementsFile(data).elements), 4)
        data["levels"].append(dict(data["levels"][0], id="L2", z_floor=4.0))
        read = s2p_elements.ElementsFile(data)
        self.assertEqual((len(read.elements), [e.id for e in read.undersides]), (3, ["ceiling-000001"]))
        # Newer files only have those that belong to no floor.
        data["schema_version"] = "0.1.5"
        self.assertEqual(len(s2p_elements.ElementsFile(data).elements), 4)

    def test_rectangles_with_all_kinds_of_holes(self):
        def shape(holes):
            pieces = s2p_elements.cut_rectangle(10.0, 3.0, holes)
            area = sum(s2p_elements.loop_area(loop) for piece in pieces for loop in piece)
            return [[len(loop) for loop in piece] for piece in pieces], round(area, 6)

        self.assertEqual(shape([]), ([[4]], 30.0))
        self.assertEqual(shape([(1, 2, 1, 2)]), ([[4, 4]], 29.0))
        # From the floor, a little below it, and up to the top.
        self.assertEqual(shape([(1, 2, -0.1, 2)]), ([[8]], 28.0))
        self.assertEqual(shape([(1, 2, 0.001, 3.5)]), ([[4], [4]], 27.0))
        # Two that touch at a corner, side by side, and one over the other.
        self.assertEqual(shape([(1, 2, 0.5, 1), (2, 3, 1, 2)])[1], 28.5)
        self.assertEqual(shape([(1, 2, 1, 2), (2, 3, 1, 2)]), ([[4, 4]], 28.0))
        self.assertEqual(shape([(1, 3, 1, 2), (2, 4, 1.5, 2.5)]), ([[4, 8]], 26.5))
        self.assertEqual(shape([(-1, 11, -1, 4)]), ([], 0))

    def test_level_names(self):
        data = s2p_elements.ElementsFile(SAMPLE)
        self.assertEqual([data.level_name(e) for e in data.elements], ["Level 1", "No level"])

    def test_a_work_folder_or_its_file_can_be_opened(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "elements.json")
            with open(path, "w", encoding="utf-8") as f:
                json.dump(SAMPLE, f)
            self.assertEqual(len(s2p_elements.load(folder).elements), 2)
            self.assertEqual(len(s2p_elements.load(path).elements), 2)

    def test_unusable_files_are_refused(self):
        def changed(change):
            data = copy.deepcopy(SAMPLE)
            change(data)
            return data

        bad = [
            [],
            {},
            changed(lambda d: d.update(schema_version="0.2.0")),
            changed(lambda d: d.update(units="ft")),
            changed(lambda d: d.pop("levels")),
            changed(lambda d: d["elements"].append(None)),
            changed(lambda d: d["elements"][0]["shape"].update(radius=0)),
            changed(lambda d: d["elements"][0]["shape"].update(end=[1, 2, 3])),
            changed(lambda d: d["elements"][0]["shape"].update(start=[1, 2, float("nan")])),
            changed(lambda d: d["elements"][0]["shape"].update(type="cone")),
            changed(lambda d: d["elements"][1]["shape"].update(up=[0, 1, 0])),
            # An elbow that goes straight on, and one that turns back.
            changed(lambda d: d["elements"][0]["shape"].update(type="bend", corner=[3, 2, 3], section=PIPE)),
            changed(lambda d: d["elements"][0]["shape"].update(type="bend", corner=[9, 2, 3], section=PIPE)),
            changed(lambda d: d["elements"][0].update(parts=[{"type": "cylinder"}])),
            changed(lambda d: d["elements"][1].update(shape={"type": "slab", "outline": [[0, 0], [1, 1]]})),
        ]
        for data in bad:
            with self.assertRaises(s2p_elements.ElementsError):
                s2p_elements.ElementsFile(data)
        with self.assertRaises(s2p_elements.ElementsError):
            s2p_elements.load(os.path.join(IMPORTERS, "no-such-folder", "elements.json"))
        with self.assertRaises(s2p_elements.ElementsError):
            s2p_elements.load(os.path.abspath(__file__))


class ItemTypes(unittest.TestCase):
    """Each type of the engine has a name, a color and a Revit category."""

    def engine(self):
        path = os.path.join(os.path.dirname(IMPORTERS), "s2p-core", "src", "items.rs")
        with open(path, encoding="utf-8") as f:
            text = f.read()
        ids = re.findall(r'ItemType::(\w+) => "([a-z_]+)"', text)
        labels = dict(re.findall(r'ItemType::(\w+) => "([A-Z][A-Za-z ]*)"', text))
        colors = dict(re.findall(r"ItemType::(\w+) => \[([\d, ]+)\]", text))
        self.assertGreater(len(ids), 20)
        return {i: (labels[t], tuple(int(v) for v in colors[t].split(","))) for t, i in ids}

    def table(self, script, name):
        """A table of a script that only runs inside of Rhino or Revit."""
        with open(os.path.join(IMPORTERS, script), encoding="utf-8") as f:
            tree = ast.parse(f.read())
        for node in tree.body:
            if isinstance(node, ast.Assign) and getattr(node.targets[0], "id", None) == name:
                return {k.value: v for k, v in zip(node.value.keys, node.value.values)}
        self.fail(name)

    def test_names_and_colors_are_those_of_the_engine(self):
        engine = self.engine()
        self.assertEqual(s2p_elements.CLASS_NAMES, {i: label for i, (label, _) in engine.items()})
        colors = self.table("import_to_rhino.py", "COLORS")
        self.assertEqual(
            {i: ast.literal_eval(v) for i, v in colors.items()},
            {i: color for i, (_, color) in engine.items()},
        )

    def test_revit_has_a_category_for_each_type(self):
        missing = set(self.engine()) - set(self.table("s2p_revit.py", "CATEGORIES"))
        self.assertEqual(missing, {"unclassified", "junk"})

    def test_a_stair_has_steps(self):
        step = {"type": "box", "width": 1.1, "height": 0.17, "up": UP}
        steps = [dict(step, start=[k * 0.28, 0, z], end=[k * 0.28 + 0.28, 0, z]) for k, z in enumerate((0.1, 0.27, 0.44))]
        data = copy.deepcopy(SAMPLE)
        data["elements"] = [made("stair-000001", steps[0], kind="flight", parts=steps[1:], size={"rise": 0.17, "run": 0.28})]
        stair = s2p_elements.ElementsFile(data).elements[0]
        self.assertEqual(len(stair.bodies), 3)
        facts = dict(stair.facts())
        self.assertEqual((facts["kind"], facts["steps"]), ("flight", "3"))
        self.assertEqual(facts["rise"], s2p_elements.both_units(0.17))
        self.assertEqual(facts["run"], s2p_elements.both_units(0.28))

    def test_a_person_has_the_last_word(self):
        data = copy.deepcopy(SAMPLE)
        first = data["elements"][0]
        first.update(confidence=0.4, review={"by": "Claude", "question": "Is this a pipe?", "or": ["conduit"]})
        pipe = s2p_elements.ElementsFile(data).elements[0]
        self.assertTrue(pipe.needs_check)
        self.assertEqual(dict(pipe.facts())["question"], "Is this a pipe?")
        first["confidence"] = 0.99
        self.assertTrue(s2p_elements.ElementsFile(data).elements[0].needs_check)
        first.update(confidence=0.4)
        first["review"].update(checked=True)
        pipe = s2p_elements.ElementsFile(data).elements[0]
        self.assertFalse(pipe.needs_check)
        self.assertEqual(dict(pipe.facts())["checked"], "by a person")
        self.assertNotIn("question", dict(pipe.facts()))

    def test_a_review_is_told(self):
        data = copy.deepcopy(SAMPLE)
        data["elements"][0]["review"] = {"by": "Claude", "was": "cable_tray", "why": "round and gray"}
        facts = dict(s2p_elements.ElementsFile(data).elements[0].facts())
        self.assertEqual(facts["reviewed_by"], "Claude")
        self.assertEqual(facts["taken_for_before"], "cable tray")
        self.assertEqual(facts["reason"], "round and gray")


class Details(unittest.TestCase):
    def setUp(self):
        self.data = copy.deepcopy(SAMPLE)
        framed(self.data)

    def test_the_clean_model_does_not_change(self):
        plain = copy.deepcopy(SAMPLE)
        room(plain)
        clean = s2p_elements.ElementsFile(self.data)
        self.assertEqual((clean.detailed, clean.details), (False, 1))
        for a, b in zip(clean.elements, s2p_elements.ElementsFile(plain).elements):
            self.assertEqual(a.facts(), b.facts())
            self.assertEqual([s.volume for s in a.bodies], [s.volume for s in b.bodies])

    def test_the_detailed_model_has_the_frame_and_makes_room_for_it(self):
        clean = s2p_elements.ElementsFile(self.data).elements
        found = s2p_elements.ElementsFile(self.data, True)
        wall, door = found.elements[:2]
        self.assertEqual([b.role for b in door.bodies], ["frame", "leaf"])
        frame, leaf = door.bodies
        long, high = door.length, door.height
        self.assertAlmostEqual(frame.volume, 0.22 * (2 * 0.05 * high + 0.05 * (long + 0.1)))
        self.assertAlmostEqual(leaf.volume, 0.0445 * ((long - 0.006) * (high - 0.02) - 0.2 * 0.4))
        more = clean[0].volume - wall.volume
        self.assertAlmostEqual(more, 0.2 * ((long + 0.1) * (high + 0.05) - long * high))
        self.assertEqual(
            dict(door.facts())["detail"], "frame measured, leaf catalog (thickness of a 1 3/4 in leaf)"
        )
        self.assertFalse(wall.detailed)

    def test_damaged_outlines_are_refused(self):
        shape = self.data["elements"][1]["detail"]["bodies"][0]["shape"]
        shape["outline"].reverse()
        with self.assertRaises(s2p_elements.ElementsError):
            s2p_elements.ElementsFile(self.data)

    def test_a_valve_is_added_to_its_pipe_and_a_machine_replaces_its_box(self):
        def tube(z, end, radius):
            return {"type": "cylinder", "start": [3.0, 3.0, z], "end": [3.0, 3.0, end], "radius": radius}

        def body(role, shape):
            return {"role": role, "basis": "measured", "shape": shape}

        def bodies_of(element, detail):
            data = copy.deepcopy(self.data)
            element = dict(element, id="new-000001", detail=detail)
            data["elements"].append(element)
            clean = s2p_elements.ElementsFile(copy.deepcopy(data)).elements[-1]
            return clean, s2p_elements.ElementsFile(data, True).elements[-1]

        pipe = {"class": "pipe", "level": "L1", "shape": tube(0.0, 2.0, 0.05)}
        valve = [body("flange", tube(1.0, 1.02, 0.1)), body("gate valve", tube(1.02, 1.2, 0.06))]
        clean, full = bodies_of(pipe, {"bodies": valve, "replaces": False})
        self.assertEqual((len(clean.bodies), len(full.bodies)), (1, 3))
        self.assertEqual([b.role for b in full.bodies[1:]], ["flange", "gate valve"])
        self.assertAlmostEqual(full.bodies[1].volume, math.pi * 0.01 * 0.02)

        machine = dict(pipe, **{"class": "equipment"})
        clean, full = bodies_of(machine, {"bodies": valve, "replaces": True})
        self.assertEqual((len(clean.bodies), len(full.bodies)), (1, 2))


class ProjectRules(unittest.TestCase):
    def test_scripts_start_as_agreed_and_run_on_python_3_9(self):
        scripts = [
            os.path.join(folder, name)
            for folder, _, names in os.walk(IMPORTERS)
            for name in names
            if name.endswith(".py")
        ]
        self.assertGreaterEqual(len(scripts), 3)
        for path in scripts:
            with open(path, encoding="utf-8") as f:
                text = f.read()
            self.assertEqual(
                text.splitlines()[:4],
                [
                    "#! python3",
                    "# -*- coding: utf-8 -*-",
                    "# Author: Tay Othman",
                    "# Copyright 2027 Tay Othman",
                ],
                path,
            )
            ast.parse(text, path, feature_version=(3, 9))


if __name__ == "__main__":
    unittest.main()
