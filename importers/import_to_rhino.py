#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Brings the fitted elements of PrimeScan into the open Rhino document.

Run it in Rhino 8 or newer and choose the elements.json of a work folder. The
elements land where Rhino puts the scan (File > Import, E57), in the units of
the document. Importing the same scan again replaces its earlier elements.
"""

import os
import sys

import Rhino
import System
from Rhino.Geometry import (
    ArcCurve,
    Brep,
    Circle,
    Cylinder,
    Extrusion,
    Line,
    LoftType,
    Plane,
    Point3d,
    PolylineCurve,
    RevSurface,
    Vector3d,
)

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import s2p_elements  # noqa: E402

ROOT_LAYER = "PrimeScan"
# Unsure results go to a layer of their own.
CHECK_SUFFIX = " to check"
CHECK_COLOR = (215, 40, 60)

# The same colors as in the viewer.
COLORS = {
    "unclassified": (150, 155, 160),
    "pipe": (240, 125, 35),
    "duct": (55, 165, 215),
    "floor": (150, 125, 95),
    "wall": (205, 195, 170),
    "column": (150, 110, 190),
    "beam": (200, 70, 70),
    "cable_tray": (240, 205, 60),
    "conduit": (90, 185, 105),
    "unistrut": (225, 120, 180),
    "lighting": (255, 240, 150),
    "furniture": (110, 130, 165),
    "junk": (95, 85, 80),
    "bollard": (215, 185, 30),
    "mullion": (120, 200, 200),
    "ceiling": (185, 205, 225),
    "window": (70, 215, 235),
    "door": (185, 95, 45),
    "hanger": (170, 200, 90),
    "light_support": (215, 170, 105),
    "equipment": (130, 145, 90),
    "air_terminal": (140, 175, 255),
    "sprinkler": (235, 60, 90),
    "railing": (255, 160, 90),
    "parking_space": (245, 245, 90),
    "stair": (175, 140, 215),
    "vehicle": (100, 105, 120),
}


class Result(object):
    def __init__(self):
        self.added = {}  # by layer
        self.failed = []  # ids
        self.replaced = 0
        self.undersides = 0  # left out
        self.details = None  # with a detail, if the model is a detailed one
        self.plain = []  # ids that had to come in clean


def units_per_meter(doc):
    unit = doc.ModelUnitSystem
    # By text, because Rhino 8 and 9 give the member "None" different names in Python.
    if unit.ToString() in ("None", "Unset", "CustomUnits"):
        raise s2p_elements.ElementsError(
            "Set the units of the document first, for example to feet or meters."
        )
    return Rhino.RhinoMath.UnitScale(Rhino.UnitSystem.Meters, unit)


def to_breps(element, scale):
    """The closed solids of an element, in document units. Usually one, with all
    its parts; a door as high as its wall leaves two. A detail has one per body."""
    found = []
    for shape in element.bodies:
        found.extend(shape_breps(shape, scale))
    if element.parts and not element.detailed and all(brep is not None and brep.IsSolid for brep in found):
        whole = Brep.CreateBooleanUnion(found, 0.0001 * scale, True)
        if whole is not None and len(whole) == 1 and whole[0].IsValid and whole[0].IsSolid:
            return [whole[0]]
    return found


def closed(brep, scale):
    """Ends for an open tube, with the outside out."""
    if brep is None:
        return None
    brep.Faces.SplitKinkyFaces()
    solid = brep.CapPlanarHoles(0.0001 * scale)
    if solid is not None and solid.SolidOrientation == Rhino.Geometry.BrepSolidOrientation.Inward:
        solid.Flip()
    return solid if solid is not None and solid.IsSolid else None


def outline(section, at, shape, scale):
    """A section of an elbow or a taper as a closed curve."""
    plane = Plane(Point3d(*(v * scale for v in at)), Vector3d(*shape.side), Vector3d(*shape.up))
    if section.radius is not None:
        return ArcCurve(Circle(plane, section.radius * scale))
    corners = section.corners()
    return PolylineCurve([plane.PointAt(x * scale, y * scale) for x, y in corners + corners[:1]])


def shape_breps(element, scale):
    """The same for one body."""
    if element.kind == "bend":
        center = Point3d(*(v * scale for v in element.center))
        pivot = Line(center, center + Vector3d(*element.pivot))
        curve = outline(element.sections[0], element.start, element, scale)
        around = RevSurface.Create(curve, pivot, 0.0, element.turn)
        return [closed(around.ToBrep(), scale) if around is not None else None]
    if element.kind == "taper":
        curves = [outline(s, at, element, scale) for s, at in zip(element.sections, (element.start, element.end))]
        between = Brep.CreateFromLoft(curves, Point3d.Unset, Point3d.Unset, LoftType.Straight, False)
        return [closed(between[0], scale) if between else None]
    if element.kind == "cylinder":
        start = Point3d(*(v * scale for v in element.start))
        circle = Circle(Plane(start, Vector3d(*element.axis)), element.radius * scale)
        return [Cylinder(circle, element.length * scale).ToBrep(True, True)]
    body = element.body()
    start = Point3d(*(v * scale for v in body.origin))
    end = start + Vector3d(*body.normal) * (body.length * scale)
    found = []
    for loops in body.pieces:
        solid = Extrusion()
        good = solid.SetPathAndUp(start, end, Vector3d(*body.y))
        for i, loop in enumerate(loops):
            points = [Point3d(x * scale, y * scale, 0.0) for x, y in loop + loop[:1]]
            curve = PolylineCurve(points)
            good = good and (solid.AddInnerProfile(curve) if i else solid.SetOuterProfile(curve, True))
        found.append(solid.ToBrep(True) if good else None)
    return found


def user_text(element, level_name, source):
    text = {
        "s2p_id": element.id,
        "s2p_source": source,
        "s2p_class": element.class_id,
        "s2p_level": level_name,
    }
    text.update(("s2p_" + name, value) for name, value in element.facts())
    return text


class Layers(object):
    """PrimeScan > level > class. Existing layers are used as they are."""

    def __init__(self, doc):
        self.doc = doc
        self.known = {}

    def index_for(self, element, level_name):
        name, color = element.class_name, COLORS.get(element.class_id, COLORS["unclassified"])
        if element.needs_check:
            name, color = name + CHECK_SUFFIX, CHECK_COLOR
        path = (ROOT_LAYER, level_name.replace("::", ":").strip() or "No level", name)
        if path not in self.known:
            parent = None
            for depth in range(1, len(path) + 1):
                parent = self._get(path[:depth], parent, color if depth == len(path) else None)
            self.known[path] = parent.Index
        return self.known[path]

    def _get(self, path, parent, color):
        index = self.doc.Layers.FindByFullPath("::".join(path), -1)
        if index < 0:
            layer = Rhino.DocObjects.Layer()
            layer.Name = path[-1]
            if parent is not None:
                layer.ParentLayerId = parent.Id
            if color is not None:
                layer.Color = System.Drawing.Color.FromArgb(*color)
            index = self.doc.Layers.Add(layer)
            if index < 0:
                raise s2p_elements.ElementsError("Cannot add the layer {0}.".format(" > ".join(path)))
        return self.doc.Layers[index]


def earlier_objects(doc, source):
    """What an earlier import of the same scan added, hidden or locked too."""
    settings = Rhino.DocObjects.ObjectEnumeratorSettings()
    settings.HiddenObjects = True
    settings.LockedObjects = True
    settings.DeletedObjects = False
    return [
        o
        for o in doc.Objects.GetObjectList(settings)
        if o.Attributes.GetUserString("s2p_id") and o.Attributes.GetUserString("s2p_source") == source
    ]


def are_good(breps):
    return bool(breps) and all(brep is not None and brep.IsValid for brep in breps)


def add_breps(doc, element, breps, attributes):
    """The ids of the new objects. The bodies of a detail are a group, and each
    one says how it is known."""
    if not element.detailed or len(breps) != len(element.bodies):
        return [doc.Objects.AddBrep(brep, attributes) for brep in breps]
    ids = []
    for body, brep in zip(element.bodies, breps):
        own = attributes.Duplicate()
        role = getattr(body, "role", None)
        if role is not None:
            own.SetUserString("s2p_role", role)
            own.SetUserString("s2p_basis", body.basis)
            if body.source:
                own.SetUserString("s2p_not_measured", body.source)
        ids.append(doc.Objects.AddBrep(brep, own))
    if len(ids) > 1 and System.Guid.Empty not in ids:
        doc.Groups.Add(ids)
    return ids


def import_elements(doc, data):
    """Adds all elements as solids. One undo step takes everything back."""
    scale = units_per_meter(doc)
    result = Result()
    # Solids first: if anything is wrong, the document stays as it is.
    solids = []
    for element in data.elements:
        breps = to_breps(element, scale)
        if element.detailed and not are_good(breps):
            element.detailed = False
            result.plain.append(element.id)
            breps = to_breps(element, scale)
        if are_good(breps):
            solids.append((element, breps))
        else:
            result.failed.append(element.id)
    result.undersides = len(data.undersides)
    if data.detailed:
        result.details = sum(1 for element, _ in solids if element.detailed)

    undo = doc.BeginUndoRecord("PrimeScan import")
    redraw = doc.Views.RedrawEnabled
    doc.Views.RedrawEnabled = False
    try:
        for old in earlier_objects(doc, data.source):
            if doc.Objects.Delete(old, True, True):
                result.replaced += 1
        layers = Layers(doc)
        for element, breps in solids:
            level_name = data.level_name(element)
            attributes = Rhino.DocObjects.ObjectAttributes()
            attributes.Name = element.id
            attributes.LayerIndex = layers.index_for(element, level_name)
            for key, value in user_text(element, level_name, data.source).items():
                attributes.SetUserString(key, value)
            if System.Guid.Empty in add_breps(doc, element, breps, attributes):
                result.failed.append(element.id)
                continue
            path = doc.Layers[attributes.LayerIndex].FullPath
            result.added[path] = result.added.get(path, 0) + 1
    finally:
        doc.Views.RedrawEnabled = redraw
        # Zero means that the running command already records the undo step.
        if undo:
            doc.EndUndoRecord(undo)
    return result


def report(result):
    lines = ["{0:,} elements imported".format(sum(result.added.values()))]
    if result.replaced:
        lines[0] += ", replacing {0:,} from before".format(result.replaced)
    for path, count in sorted(result.added.items()):
        lines.append("  {0:6,}  {1}".format(count, path.replace("::", " > ")))
    if result.details is not None:
        text = "{0:,} of them are detailed, all others are clean"
        lines.append(text.format(result.details))
    if result.plain:
        text = "{0:,} could not be built with their detail and are clean: {1}"
        lines.append(text.format(len(result.plain), ", ".join(result.plain[:20])))
    if result.undersides:
        text = "{0:,} exposed ceilings left out, because they are the lower side of the floor above"
        lines.append(text.format(result.undersides))
    if result.failed:
        lines.append("Could not be built: " + ", ".join(result.failed[:20]))
        if len(result.failed) > 20:
            lines[-1] += " and {0:,} more".format(len(result.failed) - 20)
    return lines


def choose_file():
    dialog = Rhino.UI.OpenFileDialog()
    dialog.Title = "Choose the elements.json of a PrimeScan work folder"
    dialog.Filter = "PrimeScan elements (*.json)|*.json"
    return dialog.FileName if dialog.ShowOpenDialog() else None


def choose_model(data):
    """Whether to bring in the detailed model. None if the user cancels."""
    if not data.details:
        return False
    clean = "Clean: simple solids"
    detailed = "Detailed: real profiles and parts of {0:,} elements".format(data.details)
    answer = Rhino.UI.Dialogs.ShowListBox("PrimeScan", "Which model do you want?", [clean, detailed], clean)
    return None if answer is None else str(answer) == detailed


def may_replace(count):
    answer = Rhino.UI.Dialogs.ShowMessage(
        "This replaces {0:,} elements from an earlier import of the same scan. "
        "Changes made to them in Rhino are lost.".format(count),
        "PrimeScan",
        Rhino.UI.ShowMessageButton.OKCancel,
        Rhino.UI.ShowMessageIcon.Question,
    )
    return answer == Rhino.UI.ShowMessageResult.OK


def main():
    doc = Rhino.RhinoDoc.ActiveDoc
    path = choose_file()
    if path is None:
        return
    try:
        data = s2p_elements.load(path)
        units_per_meter(doc)
        detailed = choose_model(data)
        if detailed is None:
            return
        if detailed:
            data = s2p_elements.load(path, True)
        earlier = len(earlier_objects(doc, data.source))
        if earlier and not may_replace(earlier):
            return
        # Survey points and the like do not count: add-ons put them in new documents.
        points = Rhino.DocObjects.ObjectType.Point
        was_empty = all(o.ObjectType == points for o in doc.Objects)
        lines = report(import_elements(doc, data))
    except s2p_elements.ElementsError as e:
        Rhino.UI.Dialogs.ShowMessage(str(e), "PrimeScan")
        return
    if was_empty:
        for view in doc.Views:
            view.ActiveViewport.ZoomExtents()
    doc.Views.Redraw()
    for line in lines:
        Rhino.RhinoApp.WriteLine(line)


if __name__ == "__main__":
    main()
