#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Tests of s2p_revit.py that run inside Revit. Start them with run_in_revit.py.

They work in new projects that are closed without saving. The project that is
open in Revit is left alone.
"""

import copy
import io
import os
import re
import sys
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import s2p_elements  # noqa: E402
import s2p_revit  # noqa: E402
import s2p_update  # noqa: E402
from Autodesk.Revit.DB.Plumbing import PipeSegment  # noqa: E402
from s2p_revit import DB, Params, Storage, System  # noqa: E402
from test_s2p_elements import SAMPLE, framed, room, services  # noqa: E402

FEET = 1.0 / 0.3048
SETUP = {}  # the program and a template, from `run`


def new_doc():
    # Not every PC has the templates of Autodesk.
    return SETUP["app"].NewProjectDocument(SETUP["template"] or DB.UnitSystem.Imperial)


def sample(change=None):
    data = copy.deepcopy(SAMPLE)
    if change:
        change(data)
    return s2p_elements.ElementsFile(data)


def variety(data):
    """More kinds of elements, next to the two of the sample."""
    pipe, duct = data["elements"]
    pipe["class_confidence"] = 0.9

    def add(source, new_id, move, **changes):
        e = copy.deepcopy(source)
        e.update(id=new_id, **{k: v for k, v in changes.items() if k not in ("radius", "nominal")})
        for end in ("start", "end"):
            e["shape"][end] = [a + b for a, b in zip(e["shape"][end], move)]
        if "radius" in changes:
            e["shape"]["radius"] = changes["radius"]
            e["size"] = {"measured_od": 2 * changes["radius"], "nominal": changes.get("nominal")}
        data["elements"].append(e)
        return e

    add(pipe, "pipe-steel", (0, 1, 0), radius=0.0302, nominal="NPS 2")
    add(pipe, "pipe-copper", (0, 2, 0), radius=0.0525, nominal="Copper 4")
    add(pipe, "pipe-unsure", (0, 3, 0), radius=0.085, class_confidence=0.55)
    slanted = add(pipe, "pipe-slanted", (0, 4, 0), radius=0.1)
    slanted["shape"]["end"][2] += 1.7
    add(pipe, "round-duct", (0, 5, 0), radius=0.1775, **{"class": "duct"})
    add(pipe, "conduit-1", (0, 6, 0), radius=0.0365, **{"class": "conduit"})
    bollard = add(pipe, "bollard-1", (0, 7, 0), radius=0.084, **{"class": "bollard"})
    bollard["shape"].update(start=[1, 9, 0.5], end=[1, 9, 1.6])
    add(pipe, "mullion-1", (0, 8, 0), radius=0.05, **{"class": "mullion"})
    add(pipe, "junk-1", (0, 9, 0), radius=0.05, **{"class": "junk"})
    turned = add(duct, "duct-turned", (0, 5, 0))
    turned["shape"].update(end=[2.5, 9.5, 3.1], up=[0, 0, 1])
    riser = add(duct, "duct-riser", (5, 0, 0))
    riser["shape"].update(start=[5, 0, 1], end=[5, 0, 4], up=[0, 1, 0])


def imported(doc, data):
    return dict(s2p_revit.signed(doc, data.source))


def told(result):
    return result.new, result.updated, result.unchanged, result.removed


def numbers(doc, data):
    """What Revit calls each element."""
    return {name: own.Id.Value for name, own in imported(doc, data).items()}


def solids(made):
    found = [g for g in made.get_Geometry(DB.Options()) if isinstance(g, DB.Solid)]
    return [s for s in found if s.Volume > 1e-9]


def number(made, parameter):
    return made.get_Parameter(parameter).AsDouble()


def text(made):
    return made.get_Parameter(Params.ALL_MODEL_INSTANCE_COMMENTS).AsString()


def count(doc):
    return DB.FilteredElementCollector(doc).WhereElementIsNotElementType().GetElementCount()


def center(face):
    """Center of an end face: a circle or a rectangle."""
    curves = [edge.AsCurve() for loop in face.EdgeLoops for edge in loop]
    arcs = [c.Center for c in curves if isinstance(c, DB.Arc)]
    points = arcs or [c.Evaluate(0.5, True) for c in curves]
    total = DB.XYZ.Zero
    for p in points:
        total = total + p
    return total / float(len(points))


def off_from_file(doc, data, move=(0.0, 0.0, 0.0)):
    """Largest distance in mm between the ends of the elements in the project and
    those in the file, and the largest difference in size."""
    made = imported(doc, data)
    off = []
    for e in data.elements:
        want = [DB.XYZ(*((v + m) * FEET for v, m in zip(p, move))) for p in (e.start, e.end)]
        own = made[e.id]
        off.append((shape_off if isinstance(own, DB.DirectShape) else native_off)(own, e, want))
    return max(place for place, _ in off) * 304.8, max(size for _, size in off) * 304.8


def body_off(own, e, want):
    """The same for walls and slabs: the box around them, and the volume."""
    box = own.get_BoundingBox(None)
    place = ((box.Min + box.Max) / 2.0).DistanceTo((want[0] + want[1]) / 2.0)
    body = e.body()
    share = sum(s.Volume for s in solids(own)) / FEET**3 / body.volume - 1.0
    return place, abs(share) * body.length * FEET


def radius_off(solid, radius):
    """Of a round solid. Revit only estimates the volume of those."""
    round_ones = [f for f in solid.Faces if isinstance(f, DB.CylindricalFace)]
    return max(abs(f.get_Radius(0).GetLength() - radius * FEET) for f in round_ones)


def beam_off(own, e):
    """The same for a steel beam. Its flanges overlap the web, so the solid that
    Revit makes of them is a little smaller than their sum."""
    corners = [
        [p[i] + a * body.side[i] * body.width / 2.0 + b * body.up[i] * body.height / 2.0 for i in range(3)]
        for body in e.bodies
        for p in (body.start, body.end)
        for a in (-1.0, 1.0)
        for b in (-1.0, 1.0)
    ]
    box = own.get_BoundingBox(None)
    place = max(
        box.Min.DistanceTo(DB.XYZ(*(min(c[i] for c in corners) * FEET for i in range(3)))),
        box.Max.DistanceTo(DB.XYZ(*(max(c[i] for c in corners) * FEET for i in range(3)))),
    )
    share = sum(s.Volume for s in solids(own)) / FEET**3 / sum(body.volume for body in e.bodies)
    return place, 0.0 if 0.9 < share <= 1.000001 else abs(share - 1.0) * e.length * FEET


def curved_off(own, e, want):
    """The same for elbows, tapers, and columns with a cap. Its box stands for the
    place of a column."""
    if e.class_id == "beam":
        return beam_off(own, e)
    (solid,) = solids(own)
    if e.parts:
        box = own.get_BoundingBox(None)
        top = max(body.end[2] for body in e.bodies) - e.end[2]
        place = max(abs(box.Min.Z - want[0].Z), abs(box.Max.Z - want[1].Z - top * FEET))
    else:
        flat = [f for f in solid.Faces if isinstance(f, DB.PlanarFace)]
        place = max(min(center(f).DistanceTo(w) for f in flat) for w in want)
    volumes = [body.volume for body in e.bodies]
    if None in volumes:
        return place, 0.0
    if e.parts and e.kind == "cylinder":
        return place, min(radius_off(solid, body.radius) for body in e.bodies if body.kind == "cylinder")
    radii = [section.radius for section in e.sections] if e.kind in ("bend", "taper") else [None]
    if None not in radii:
        # Both ends are circles of the right size.
        arcs = [c.Radius for f in flat for loop in f.EdgeLoops for c in (g.AsCurve() for g in loop)]
        return place, max(min(abs(a - r * FEET) for a in arcs) for r in radii)
    return place, abs(solid.Volume / FEET**3 / sum(volumes) - 1.0) * e.length * FEET


def shape_off(own, e, want):
    if e.parts or e.kind in ("bend", "taper"):
        return curved_off(own, e, want)
    if e.openings or e.kind == "slab":
        return body_off(own, e, want)
    (solid,) = solids(own)
    # Both ends are flat faces square to the run.
    axis = (want[1] - want[0]).Normalize()
    flat = [f for f in solid.Faces if isinstance(f, DB.PlanarFace)]
    caps = [f for f in flat if abs(f.FaceNormal.DotProduct(axis)) > 0.9999]
    place = max(min(center(f).DistanceTo(w) for f in caps) for w in want)
    if e.kind == "cylinder":
        return place, radius_off(solid, e.radius)
    # A difference in volume, as one in width.
    share = solid.Volume / FEET**3 / (e.width * e.height * e.length) - 1.0
    return place, abs(share) * (e.width + e.height) / 4.0 * FEET


def native_off(own, e, want):
    curve = own.Location.Curve
    place = max(curve.GetEndPoint(i).DistanceTo(want[i]) for i in (0, 1))
    if e.class_id == "pipe":
        sizes = ((Params.RBS_PIPE_OUTER_DIAMETER, 2.0 * e.radius),)
    elif e.kind == "cylinder":
        sizes = ((Params.RBS_CURVE_DIAMETER_PARAM, 2.0 * e.radius),)
    else:
        sizes = ((Params.RBS_CURVE_WIDTH_PARAM, e.width), (Params.RBS_CURVE_HEIGHT_PARAM, e.height))
    return place, max(abs(number(own, parameter) - meters * FEET) for parameter, meters in sizes)


def detailed_off(doc, data):
    """Largest difference in volume between a detailed element and the file, as
    a share, with its name, and how many elements were compared."""
    made = imported(doc, data)
    worst, name, n = 0.0, None, 0
    for e in data.elements:
        volumes = [body.volume for body in e.bodies]
        if not e.detail or None in volumes:
            continue
        n += 1
        got = sum(s.Volume for s in solids(made[e.id])) / FEET**3
        off = abs(got / sum(volumes) - 1.0)
        if off >= worst:
            worst, name = off, e.id
    return worst, name, n


class Importing(unittest.TestCase):
    def setUp(self):
        self.doc = new_doc()

    def tearDown(self):
        self.doc.Close(False)

    def test_shapes_have_the_right_size_place_and_category(self):
        data = sample(variety)
        result = s2p_revit.import_elements(self.doc, data)
        self.assertEqual((result.total, result.failed), (len(data.elements), []))
        place, size = off_from_file(self.doc, data)
        self.assertLess(place, 0.001)
        self.assertLess(size, 0.001)
        made = imported(self.doc, data)
        # In numbers as well: 1001 m is 3284.12 ft.
        box = made["pipe-000001"].get_BoundingBox(None)
        self.assertAlmostEqual(box.Min.X, 1001.0 / 0.3048, 4)
        self.assertAlmostEqual(box.Max.Z, 33.03 / 0.3048, 4)
        for name, category in (
            ("pipe-000001", "OST_PipeCurves"),
            ("duct-000001", "OST_DuctCurves"),
            ("bollard-1", "OST_Site"),
            ("junk-1", "OST_GenericModel"),
        ):
            self.assertEqual(made[name].Category.BuiltInCategory.ToString(), category)

    def test_walls_with_openings_and_slabs(self):
        data = sample(room)
        result = s2p_revit.import_elements(self.doc, data)
        self.assertEqual((result.total, result.failed), (4, []))
        place, size = off_from_file(self.doc, data)
        self.assertLess(place, 0.001)
        self.assertLess(size, 0.001)
        made = imported(self.doc, data)
        for name, category in (
            ("wall-000001", "OST_Walls"),
            ("door-000001", "OST_Doors"),
            ("window-000001", "OST_Windows"),
            ("ceiling-000001", "OST_Ceilings"),
        ):
            allowed = DB.DirectShape.IsValidCategoryId(
                DB.ElementId(s2p_revit.CATEGORIES[name[:-7]]), self.doc
            )
            wanted = category if allowed else "OST_GenericModel"
            self.assertEqual(made[name].Category.BuiltInCategory.ToString(), wanted)

    def test_the_detailed_model_has_its_frames_and_leaves(self):
        source = copy.deepcopy(SAMPLE)
        framed(source)
        for detailed in (False, True):
            data = s2p_elements.ElementsFile(copy.deepcopy(source), detailed)
            result = s2p_revit.import_elements(self.doc, data)
            self.assertEqual((result.total, result.failed), (len(data.elements), []))
            made = imported(self.doc, data)
            for e in data.elements:
                want = sum(body.volume for body in e.bodies)
                got = sum(s.Volume for s in solids(made[e.id])) / FEET**3
                self.assertAlmostEqual(got / want, 1.0, 5, e.id)
        self.assertGreater(detailed_off(self.doc, data)[2], 0)

    def test_elbows_tapers_and_columns_with_caps(self):
        data = sample(services)
        result = s2p_revit.import_elements(self.doc, data)
        self.assertEqual((result.total, result.failed), (5, []))
        place, size = off_from_file(self.doc, data)
        self.assertLess(place, 0.001)
        # Revit estimates the volume of an elbow of a duct.
        self.assertLess(size, 0.02)
        made = imported(self.doc, data)
        for name, category in (
            ("pipe-fitting-000001", "OST_PipeFitting"),
            ("duct-fitting-000001", "OST_DuctFitting"),
            ("column-000001", "OST_StructuralColumns"),
        ):
            allowed = DB.DirectShape.IsValidCategoryId(
                DB.ElementId(getattr(DB.BuiltInCategory, category)), self.doc
            )
            wanted = category if allowed else "OST_GenericModel"
            self.assertEqual(made[name].Category.BuiltInCategory.ToString(), wanted)

    def test_native_pipes_and_ducts(self):
        data = sample(variety)
        result = s2p_revit.import_elements(self.doc, data, native=True)
        self.assertEqual((result.total, result.failed), (len(data.elements), []))
        made = imported(self.doc, data)
        kinds = {name: type(own).__name__ for name, own in made.items()}
        shapes = {n for n, k in kinds.items() if k == "DirectShape"}
        self.assertEqual(shapes, {"conduit-1", "bollard-1", "mullion-1", "junk-1", "duct-riser"})
        self.assertEqual(kinds["pipe-slanted"], "Pipe")
        self.assertEqual({kinds[n] for n in ("round-duct", "duct-000001", "duct-turned")}, {"Duct"})
        place, size = off_from_file(self.doc, data)
        self.assertLess(place, 0.001)
        # Only standard sizes differ, and by less than the tolerance.
        self.assertLess(size, 2.0)
        # The duct is as wide and as high as drawn, not the other way around.
        box = made["duct-000001"].get_BoundingBox(None)
        self.assertAlmostEqual((box.Max.X - box.Min.X) * 0.3048, 0.6, 3)
        self.assertAlmostEqual((box.Max.Z - box.Min.Z) * 0.3048, 0.3, 3)

    def test_a_measured_size_is_never_lost(self):
        self.use_steel_and_copper()
        data = sample(variety)
        s2p_revit.import_elements(self.doc, data, native=True)
        made = imported(self.doc, data)
        steel, copper, odd = (made[n] for n in ("pipe-steel", "pipe-copper", "pipe-unsure"))
        self.assertAlmostEqual(number(steel, Params.RBS_PIPE_DIAMETER_PARAM) * 12, 2.0, 6)
        self.assertAlmostEqual(number(steel, Params.RBS_PIPE_OUTER_DIAMETER) * 12, 2.375, 6)
        self.assertIn("measured od 2.378 in (60.4 mm); nominal NPS 2", text(steel))
        self.assertAlmostEqual(number(copper, Params.RBS_PIPE_OUTER_DIAMETER) * 12, 4.125, 6)
        self.assertAlmostEqual(number(odd, Params.RBS_PIPE_OUTER_DIAMETER) * 0.3048, 0.17, 6)
        self.assertIn("no standard size", text(odd))

    def use_steel_and_copper(self):
        """Not every template has a pipe type with these sizes."""
        change = DB.Transaction(self.doc, "pipe types")
        change.Start()
        group = DB.RoutingPreferenceRuleGroupType.Segments
        segments = s2p_revit.all_of(self.doc, PipeSegment)
        for word in ("Steel, Carbon - Schedule 40", "Copper - L"):
            segment = [s for s in segments if s2p_revit.name_of(s) == word][0]
            kind = s2p_revit.all_of(self.doc, s2p_revit.PipeType)[0].Duplicate("Only " + word)
            rules = kind.RoutingPreferenceManager
            while rules.GetNumberOfRules(group):
                rules.RemoveRule(group, 0)
            rule = DB.RoutingPreferenceRule(segment.Id, "")
            rule.AddCriterion(DB.PrimarySizeCriterion.All())
            rules.AddRule(group, rule)
        change.Commit()

    def test_unsure_elements_are_marked_and_red_in_the_view(self):
        data = sample(variety)
        views = s2p_revit.all_of(self.doc, DB.ViewPlan)
        view = [v for v in views if not v.IsTemplate and v.AreGraphicsOverridesAllowed()][0]
        for native in (False, True):
            result = s2p_revit.import_elements(self.doc, data, native, view)
            self.assertEqual(result.unsure, 1)
            marked = [self.doc.GetElement(i) for i in view.GetFilters()]
            marked = [f for f in marked if s2p_revit.name_of(f) == s2p_revit.CHECK_FILTER]
            self.assertEqual(len(marked), 1)
            found = DB.FilteredElementCollector(self.doc).WhereElementIsNotElementType()
            found = found.WherePasses(DB.ElementMulticategoryFilter(marked[0].GetCategories()))
            found = list(found.WherePasses(marked[0].GetElementFilter()))
            seen = [(e.Id.Value, type(e).__name__, e.Category.Name, text(e)) for e in found]
            self.assertEqual(len(seen), 1, seen)
            self.assertEqual(seen[0][0], imported(self.doc, data)["pipe-unsure"].Id.Value)

    def test_importing_again_updates_only_the_same_scan(self):
        data, other = sample(), sample(lambda d: d["source"].update(file="other.e57"))
        before = count(self.doc)
        s2p_revit.import_elements(self.doc, data)
        s2p_revit.import_elements(self.doc, other)
        self.assertEqual(count(self.doc), before + 4)
        result = s2p_revit.import_elements(self.doc, sample(lambda d: d["elements"].pop()))
        self.assertEqual(told(result), (0, 0, 1, 1))
        self.assertEqual(count(self.doc), before + 3)
        self.assertEqual(len(imported(self.doc, other)), 2)

    def test_the_same_again_changes_nothing(self):
        for native in (False, True):
            s2p_revit.import_elements(self.doc, sample(variety), native)
            before = numbers(self.doc, sample())
            result = s2p_revit.import_elements(self.doc, sample(variety), native)
            self.assertEqual(told(result), (0, 0, len(before), 0))
            self.assertEqual(numbers(self.doc, sample()), before)

    def test_corrected_elements_stay_the_same_ones_in_revit(self):
        def corrected(data):
            variety(data)
            for e in data["elements"]:
                if e["id"] in ("pipe-000001", "round-duct"):
                    e["shape"]["radius"] *= 1.5
                    e["shape"]["end"][0] += 0.2
                if e["id"] == "duct-000001":
                    e["shape"]["width"] += 0.1

        for native in (False, True):
            s2p_revit.import_elements(self.doc, sample(variety), native)
            before = numbers(self.doc, sample())
            data = sample(corrected)
            result = s2p_revit.import_elements(self.doc, data, native)
            self.assertEqual(told(result), (0, 3, len(before) - 3, 0))
            self.assertEqual(numbers(self.doc, data), before)
            place, size = off_from_file(self.doc, data)
            self.assertLess(place, 0.001)
            self.assertLess(size, 2.0 if native else 0.001)

    def test_types_that_are_left_out_go_and_come_back(self):
        data = sample(room)
        s2p_revit.import_elements(self.doc, data)
        before = numbers(self.doc, data)
        without = s2p_update.Choice(without=["wall"])
        planned = s2p_revit.dry_run(self.doc, data, choice=without)
        result = s2p_revit.import_elements(self.doc, data, choice=without)
        self.assertEqual((planned.removed, told(result)), (1, (0, 0, 3, 1)))
        del before["wall-000001"]
        self.assertEqual(numbers(self.doc, data), before)
        result = s2p_revit.import_elements(self.doc, data)
        self.assertEqual(told(result), (1, 0, 3, 0))

    def test_outside_of_the_box_nothing_changes(self):
        s2p_revit.import_elements(self.doc, sample(variety))
        before = numbers(self.doc, sample())
        far = s2p_update.Choice(box=(0, 0, 0, 1, 1, 1, 0), without=["pipe"])
        # Nor does what the file no longer has.
        result = s2p_revit.import_elements(self.doc, sample(), choice=far)
        self.assertEqual(told(result), (0, 0, 0, 0))
        self.assertEqual(numbers(self.doc, sample()), before)

    def test_imports_of_older_versions_are_updated_too(self):
        data = sample(variety)
        s2p_revit.import_elements(self.doc, data)
        before = numbers(self.doc, data)
        change = DB.Transaction(self.doc, "as before")
        change.Start()
        schema = Storage.Schema.Lookup(s2p_revit.OLD_STORAGE_ID)
        if schema is None:
            builder = Storage.SchemaBuilder(s2p_revit.OLD_STORAGE_ID)
            builder.SetSchemaName("PrimeScan")
            builder.SetDocumentation("Marks elements that PrimeScan imported from a scan.")
            builder.SetReadAccessLevel(Storage.AccessLevel.Public)
            builder.SetWriteAccessLevel(Storage.AccessLevel.Public)
            for field in ("Id", "Source"):
                builder.AddSimpleField(field, s2p_revit.clr.GetClrType(System.String))
            schema = builder.Finish()
        for name, own in imported(self.doc, data).items():
            own.DeleteEntity(s2p_revit.storage())
            entity = Storage.Entity(schema)
            entity.Set[System.String]("Id", name)
            entity.Set[System.String]("Source", data.source)
            own.SetEntity(entity)
        change.Commit()
        for expected in ((0, len(before), 0, 0), (0, 0, len(before), 0)):
            self.assertEqual(told(s2p_revit.import_elements(self.doc, data)), expected)
            self.assertEqual(numbers(self.doc, data), before)

    def test_everything_is_pinned_and_can_still_be_updated(self):
        def moved(data):
            variety(data)
            for e in data["elements"]:
                for end in ("start", "end"):
                    e["shape"][end][2] += 0.1

        def pinned(data):
            return {own.Pinned for own in imported(self.doc, data).values()}

        for native in (False, True):
            data = sample(variety)
            s2p_revit.import_elements(self.doc, data, native)
            self.assertEqual(pinned(data), {True})
            before = numbers(self.doc, data)
            # One that was unpinned by hand is pinned again.
            change = DB.Transaction(self.doc, "unpin")
            change.Start()
            imported(self.doc, data)["pipe-000001"].Pinned = False
            change.Commit()
            result = s2p_revit.import_elements(self.doc, data, native)
            self.assertEqual((told(result), pinned(data)), ((0, 0, len(before), 0), {True}))
            data = sample(moved)
            result = s2p_revit.import_elements(self.doc, data, native)
            self.assertEqual((told(result), pinned(data)), ((0, len(before), 0, 0), {True}))
            self.assertEqual(numbers(self.doc, data), before)
            self.assertLess(off_from_file(self.doc, data)[0], 0.001)
        # Leaving out takes pinned ones away, too.
        result = s2p_revit.import_elements(self.doc, data, choice=s2p_update.Choice(without=["pipe"]))
        self.assertGreater(result.removed, 0)
        self.assertNotIn("pipe-000001", imported(self.doc, data))

    def test_all_of_it_is_on_its_own_workset(self):
        data = sample(variety)
        result = s2p_revit.import_elements(self.doc, data)
        self.assertIn("no worksets yet", " ".join(result.notes))
        self.doc.EnableWorksharing("Shared Levels and Grids", "Workset1")
        # What was there moves; nothing else about it changes.
        for native in (False, True):
            result = s2p_revit.import_elements(self.doc, data, native)
            self.assertEqual(result.new, 0)
            table = self.doc.GetWorksetTable()
            names = {table.GetWorkset(own.WorksetId).Name for own in imported(self.doc, data).values()}
            self.assertEqual(names, {s2p_revit.WORKSET})
        found = DB.FilteredWorksetCollector(self.doc).OfKind(DB.WorksetKind.UserWorkset)
        self.assertEqual(len([w for w in found if w.Name == s2p_revit.WORKSET]), 1)

    def test_a_dry_run_changes_nothing_and_tells_the_truth(self):
        data = sample(variety)
        for native in (False, True):
            before = count(self.doc)
            planned = s2p_revit.dry_run(self.doc, data, native)
            self.assertEqual(count(self.doc), before)
            result = s2p_revit.import_elements(self.doc, data, native)
            self.assertEqual(planned.made, result.made)
            there = result.updated + result.unchanged
            self.assertEqual((planned.new, planned.updated, planned.removed), (result.new, there, result.removed))
            self.assertEqual(planned.unsure, result.unsure)

    def test_an_error_halfway_leaves_the_project_as_it_was(self):
        data = sample(variety)
        s2p_revit.import_elements(self.doc, data)
        before = count(self.doc)
        original, calls = s2p_revit.comment, []

        def failing(element, level_name):
            calls.append(element.id)
            if len(calls) == 4:
                raise RuntimeError("on purpose")
            return original(element, level_name)

        s2p_revit.comment = failing
        try:
            with self.assertRaises(RuntimeError):
                s2p_revit.import_elements(self.doc, data, native=True)
        finally:
            s2p_revit.comment = original
        self.assertEqual(count(self.doc), before)
        self.assertFalse(self.doc.IsModifiable)
        kinds = {type(own).__name__ for own in imported(self.doc, data).values()}
        self.assertEqual(kinds, {"DirectShape"})

    def test_scans_in_survey_coordinates(self):
        def far(data):
            data["origin_shift"] = [500000.0, 4000000.0, 30.0]

        data = sample(far)
        with self.assertRaises(s2p_elements.ElementsError):
            s2p_revit.import_elements(self.doc, data)
        # The internal origin of the project is at this place in the survey.
        change = DB.Transaction(self.doc, "survey")
        change.Start()
        position = DB.ProjectPosition(499990.0 * FEET, 3999950.0 * FEET, 25.0 * FEET, 0.0)
        self.doc.ActiveProjectLocation.SetProjectPosition(DB.XYZ.Zero, position)
        change.Commit()
        for native in (False, True):
            result = s2p_revit.import_elements(self.doc, data, native)
            self.assertIn("shared coordinates", result.notes[0])
            place, _ = off_from_file(self.doc, data, (-499990.0, -3999950.0, -25.0))
            self.assertLess(place, 0.01)

    def test_a_project_without_pipe_and_duct_types_gets_shapes(self):
        data = sample(variety)
        original = s2p_revit.all_of
        s2p_revit.all_of = lambda doc, kind: original(doc, kind) if kind is DB.Level else []
        try:
            result = s2p_revit.import_elements(self.doc, data, native=True)
        finally:
            s2p_revit.all_of = original
        self.assertEqual((result.total, result.failed), (len(data.elements), []))
        self.assertEqual({way for _, way in result.made}, {s2p_revit.SHAPE})
        self.assertIn("no pipe types", " ".join(result.notes))
        self.assertIn("no duct types", " ".join(result.notes))


def run(app, inputs):
    """Runs the tests, and imports a real file both ways if there is one."""
    SETUP.update(app=app, template=inputs["template"])
    out = io.StringIO()
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(Importing)
    done = unittest.TextTestRunner(stream=out, verbosity=2).run(suite)
    lines = [out.getvalue()]
    good = done.wasSuccessful()
    if inputs.get("path"):
        data = s2p_elements.load(inputs["path"])
        for native in (False, True):
            doc = new_doc()
            try:
                fine, told = import_a_scan(doc, data, native)
            finally:
                doc.Close(False)
            good = good and fine
            lines.extend(told)
        if data.details:
            doc = new_doc()
            try:
                fine, told = import_details(doc, s2p_elements.load(inputs["path"], True))
            finally:
                doc.Close(False)
            good = good and fine
            lines.extend(told)
    return {"good": good, "text": "\n".join(lines)}


def read_sat(app, inputs):
    """Whether Revit reads the solids of a saved project, all of them and as large
    as they should be."""
    SETUP.update(app=app, template=inputs["template"])
    data = s2p_elements.load(os.path.join(inputs["saved"], "elements.json"))
    doc = new_doc()
    try:
        change = DB.Transaction(doc, "read")
        change.Start()
        started = time.time()
        reader = DB.ShapeImporter()
        found = list(reader.Convert(doc, os.path.join(inputs["saved"], "model.sat")))
        took = time.time() - started
        change.RollBack()
    finally:
        doc.Close(False)
    kinds = {}
    for g in found:
        kinds[type(g).__name__] = kinds.get(type(g).__name__, 0) + 1
    got = sum(g.Volume for g in found if isinstance(g, DB.Solid)) / FEET**3
    # A column and its cap overlap a little, so this is not exact.
    want = sum(body.volume or 0.0 for e in data.elements for body in e.bodies)
    text = "model.sat: {0} from {1:,} elements in {2:.1f} s, {3:,.1f} of {4:,.1f} m3".format(
        kinds, len(data.elements), took, got, want
    )
    good = set(kinds) == {"Solid"} and abs(got / want - 1.0) < 0.05
    return {"good": good, "text": text}


def import_a_scan(doc, data, native):
    started = time.time()
    result = s2p_revit.import_elements(doc, data, native)
    took = time.time() - started
    made = len(imported(doc, data))
    place, size = off_from_file(doc, data)
    lines = [
        "A scan as {0}: {1:,} of {2:,} elements in {3:.1f} s".format(
            "Revit pipes and ducts" if native else "shapes", made, len(data.elements), took
        ),
        "  off by at most {0:.4f} mm in place, {1:.4f} mm in size".format(place, size),
    ]
    for name, way, n in s2p_revit.summary(result)["made"]:
        lines.append("  {0:,}  {1} {2}".format(n, name, way))
    lines.extend("  " + note for note in result.notes)
    warnings = {}
    for w in doc.GetWarnings():
        # Systems are numbered in theirs.
        words = re.sub(r" \d+:", ":", w.GetDescriptionText())
        warnings[words] = warnings.get(words, 0) + 1
    lines.append("  warnings of Revit: {0}".format(warnings or "none"))
    # A standard size may differ from the measured one, by a little.
    fine = made == len(data.elements) and place < 0.01 and size < (6.0 if native else 0.01)
    return fine, lines


def import_details(doc, data):
    started = time.time()
    result = s2p_revit.import_elements(doc, data)
    took = time.time() - started
    made = imported(doc, data)
    # One that Revit could not build came in as the clean one.
    plain = [e.id for e in data.elements if e.detail and not e.detailed]
    worst, name, n = detailed_off(doc, data)
    lines = [
        "The detailed model: {0:,} of {1:,} elements in {2:.1f} s".format(len(made), len(data.elements), took),
        "  {0:,} detailed ones, off by at most {1:.4f} % in volume ({2})".format(n, worst * 100.0, name),
        "  left clean: {0}".format(", ".join(plain) or "none"),
    ]
    lines.extend("  " + note for note in result.notes)
    return len(made) == len(data.elements) and not plain and worst < 0.001, lines


def count_all(doc, path):
    """How many elements there are, and how many of them are from this scan."""
    return {"all": count(doc), "scan": len(imported(doc, s2p_elements.load(path)))}
