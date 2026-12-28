#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Tests of the importer that need Rhino. Set S2P_LOG to a text file, then run
the script in Rhino. The open document is not touched."""

import copy
import io
import math
import os
import sys
import unittest

import Rhino
from Rhino.Geometry import Point3d, Sphere

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import import_to_rhino  # noqa: E402
import s2p_elements  # noqa: E402
from test_s2p_elements import SAMPLE, framed, room, services  # noqa: E402


def new_doc(unit="Feet"):
    doc = Rhino.RhinoDoc.CreateHeadless(None)
    doc.ModelUnitSystem = getattr(Rhino.UnitSystem, unit)
    return doc


def elements(change=None):
    data = copy.deepcopy(SAMPLE)
    if change:
        change(data)
    return s2p_elements.ElementsFile(data)


def by_id(doc):
    return {o.Attributes.Name: o for o in doc.Objects if o.Attributes.GetUserString("s2p_id")}


class Importing(unittest.TestCase):
    def test_solids_have_the_right_size_and_place(self):
        for unit, scale in (("Meters", 1.0), ("Feet", 1.0 / 0.3048), ("Millimeters", 1000.0)):
            doc = new_doc(unit)
            result = import_to_rhino.import_elements(doc, elements())
            self.assertEqual((sum(result.added.values()), result.failed), (2, []))
            pipe, duct = (by_id(doc)[i].Geometry for i in ("pipe-000001", "duct-000001"))
            for solid, low, high, volume in (
                (pipe, (1001, 2001.97, 32.97), (1005, 2002.03, 33.03), math.pi * 0.03**2 * 4),
                (duct, (999.7, 2000, 32.85), (1000.3, 2004, 33.15), 0.6 * 0.3 * 4),
            ):
                self.assertTrue(solid.IsSolid and solid.IsValid)
                box = solid.GetBoundingBox(True)
                for corner, want in ((box.Min, low), (box.Max, high)):
                    self.assertLess(corner.DistanceTo(Point3d(*(v * scale for v in want))), 1e-5 * scale)
                self.assertAlmostEqual(solid.GetVolume() / scale**3 / volume, 1.0, 4)
            doc.Dispose()

    def test_walls_with_openings_and_slabs(self):
        for unit, scale in (("Meters", 1.0), ("Feet", 1.0 / 0.3048)):
            doc = new_doc(unit)
            data = elements(room)
            result = import_to_rhino.import_elements(doc, data)
            self.assertEqual((sum(result.added.values()), result.failed), (4, []))
            found = by_id(doc)
            for e in data.elements:
                solid = found[e.id].Geometry
                self.assertTrue(solid.IsSolid and solid.IsValid, e.id)
                self.assertAlmostEqual(solid.GetVolume() / scale**3 / e.body().volume, 1.0, 5, e.id)
                box = solid.GetBoundingBox(True)
                middle = [(a + b) / 2.0 * scale for a, b in zip(e.start, e.end)]
                self.assertLess(box.Center.DistanceTo(Point3d(*middle)), 1e-5 * scale, e.id)
            # The door is open, the wall over it is not.
            wall = found["wall-000001"].Geometry
            for height, inside in ((31.5, False), (33.0, True)):
                p = Point3d(*(v * scale for v in (1000.9, 2001.2, height)))
                self.assertEqual(wall.IsPointInside(p, 1e-6, True), inside)
            path = doc.Layers[found["window-000001"].Attributes.LayerIndex].FullPath
            self.assertEqual(path, "PrimeScan::Level 1::Windows")
            doc.Dispose()

    def test_elbows_tapers_and_columns_with_caps(self):
        for unit, scale in (("Meters", 1.0), ("Feet", 1.0 / 0.3048), ("Millimeters", 1000.0)):
            doc = new_doc(unit)
            data = elements(services)
            result = import_to_rhino.import_elements(doc, data)
            self.assertEqual((sum(result.added.values()), result.failed), (5, []))
            # The cone and the cap are one solid with the column.
            self.assertEqual(len(list(doc.Objects)), 5)
            found = by_id(doc)
            for e in data.elements:
                solid = found[e.id].Geometry
                self.assertTrue(solid.IsSolid and solid.IsValid, e.id)
                volume = solid.GetVolume() / scale**3
                if e.volume is None:
                    # Between that of the circle and that of the rectangle.
                    self.assertTrue(0.5 * math.pi * 0.2**2 < volume < 0.5 * 0.6 * 0.3)
                else:
                    want = sum(body.volume for body in e.bodies)
                    self.assertAlmostEqual(volume / want, 1.0, 4, e.id)
            for name, low, high in (
                ("pipe-fitting-000001", (1000, 1999.9, 32.9), (1001.1, 2001, 33.1)),
                ("pipe-fitting-000002", (1000, 2009.9, 32.9), (1000.3, 2010.1, 33.1)),
                ("duct-fitting-000002", (1000, 2014.7, 32.8), (1000.5, 2015.3, 33.2)),
                ("column-000001", (1004, 2004, 30), (1006, 2006, 33.1)),
            ):
                box = found[name].Geometry.GetBoundingBox(True)
                for corner, want in ((box.Min, low), (box.Max, high)):
                    self.assertLess(corner.DistanceTo(Point3d(*(v * scale for v in want))), 1e-4 * scale, name)
            # In the middle of the bend, and where the corner would be.
            elbow = found["pipe-fitting-000001"].Geometry
            half = math.sqrt(0.5)
            for x, y, inside in ((1000 + half, 2001 - half, True), (1001, 2000, False)):
                p = Point3d(x * scale, y * scale, 33 * scale)
                self.assertEqual(elbow.IsPointInside(p, 1e-6, True), inside)
            doc.Dispose()

    def test_a_door_as_high_as_the_wall_leaves_two_parts(self):
        def high(data):
            room(data)
            shape = data["elements"][1]["shape"]
            shape["start"][2] = shape["end"][2] = 2
            shape["height"] = 3

        doc = new_doc()
        result = import_to_rhino.import_elements(doc, elements(high))
        self.assertEqual((sum(result.added.values()), len(list(doc.Objects))), (4, 5))
        self.assertEqual(import_to_rhino.import_elements(doc, elements(high)).replaced, 5)
        doc.Dispose()

    def test_a_door_with_its_frame(self):
        for unit, scale in (("Meters", 1.0), ("Feet", 1.0 / 0.3048), ("Millimeters", 1000.0)):
            doc = new_doc(unit)
            raw = copy.deepcopy(SAMPLE)
            framed(raw)
            data = s2p_elements.ElementsFile(raw, True)
            result = import_to_rhino.import_elements(doc, data)
            self.assertEqual((sum(result.added.values()), result.failed, result.plain), (4, [], []))
            self.assertEqual((result.details, len(list(doc.Objects))), (1, 5))
            parts = {o.Attributes.GetUserString("s2p_role"): o for o in doc.Objects}
            door = data.elements[1]
            for body in door.bodies:
                o = parts[body.role]
                self.assertTrue(o.Geometry.IsSolid and o.Geometry.IsValid)
                self.assertAlmostEqual(o.Geometry.GetVolume() / scale**3 / body.volume, 1.0, 5)
                self.assertEqual(o.Attributes.GetUserString("s2p_basis"), body.basis)
                self.assertEqual(o.Attributes.Name, door.id)
                self.assertEqual(o.Attributes.GroupCount, 1)
            # Both come out again.
            clean = s2p_elements.ElementsFile(raw)
            self.assertEqual(import_to_rhino.import_elements(doc, clean).replaced, 5)
            self.assertEqual(len(list(doc.Objects)), 4)
            doc.Dispose()

    def test_layers_and_user_text(self):
        doc = new_doc()

        def weak(data):
            data["elements"][0]["fit"]["confidence"] = 0.69

        import_to_rhino.import_elements(doc, elements(weak))
        found = by_id(doc)
        paths = {i: doc.Layers[o.Attributes.LayerIndex].FullPath for i, o in found.items()}
        self.assertEqual(
            paths,
            {
                "pipe-000001": "PrimeScan::Level 1::Pipes to check",
                "duct-000001": "PrimeScan::No level::Ducts",
            },
        )
        pipe, duct = (found[i].Attributes.GetUserString for i in ("pipe-000001", "duct-000001"))
        self.assertEqual(pipe("s2p_measured_od"), "2.362 in (60.0 mm)")
        self.assertEqual(pipe("s2p_nominal"), "no standard size")
        self.assertEqual(pipe("s2p_confidence"), "0.69")
        self.assertIn("0.50 of 4.00 m not seen", pipe("s2p_inferred"))
        self.assertEqual(duct("s2p_seen_sides"), "bottom")
        self.assertIsNone(duct("s2p_confidence"))
        doc.Dispose()

    def test_importing_again_replaces_only_the_same_scan(self):
        doc = new_doc()
        doc.Objects.AddSphere(Sphere(Point3d.Origin, 1.0))
        import_to_rhino.import_elements(doc, elements())
        import_to_rhino.import_elements(doc, elements(lambda d: d["source"].update(file="other.e57")))
        self.assertEqual(len(list(doc.Objects)), 5)
        # Hidden and locked ones too.
        first, second = [o for o in doc.Objects if o.Attributes.GetUserString("s2p_source") == "made-up.e57"]
        doc.Objects.Hide(first.Id, True)
        doc.Objects.Lock(second.Id, True)
        result = import_to_rhino.import_elements(doc, elements(lambda d: d["elements"].pop()))
        self.assertEqual(result.replaced, 2)
        settings = Rhino.DocObjects.ObjectEnumeratorSettings()
        settings.HiddenObjects = settings.LockedObjects = True
        self.assertEqual(len(list(doc.Objects.GetObjectList(settings))), 4)
        doc.Dispose()

    def test_layers_changed_by_the_user_stay_as_they_are(self):
        doc = new_doc()
        import_to_rhino.import_elements(doc, elements())
        index = doc.Layers.FindByFullPath("PrimeScan::Level 1::Pipes", -1)
        blue = Rhino.Display.Color4f(0, 0, 1, 1).AsSystemColor()
        doc.Layers[index].Color = blue
        count = doc.Layers.Count
        import_to_rhino.import_elements(doc, elements())
        self.assertEqual((doc.Layers[index].Color.ToArgb(), doc.Layers.Count), (blue.ToArgb(), count))
        doc.Dispose()

    def test_a_document_without_units_is_refused(self):
        doc = new_doc()
        for unit in ("Unset", "CustomUnits"):
            doc.ModelUnitSystem = getattr(Rhino.UnitSystem, unit)
            if doc.ModelUnitSystem.ToString() == unit:
                with self.assertRaises(s2p_elements.ElementsError):
                    import_to_rhino.import_elements(doc, elements())
        self.assertEqual(len(list(doc.Objects)), 0)
        doc.Dispose()


if __name__ == "__main__":
    text = io.StringIO()
    text.write("Rhino {0}\n".format(Rhino.RhinoApp.Version))
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(Importing)
    unittest.TextTestRunner(stream=text, verbosity=2).run(suite)
    with open(os.environ["S2P_LOG"], "w", encoding="utf-8") as log:
        log.write(text.getvalue() + "done\n")
