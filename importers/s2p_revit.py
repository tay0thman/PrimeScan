#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Builds the elements of PrimeScan in a Revit project.

This part runs inside Revit and uses only the standard Revit API. The script
import_to_revit.py sends it there through the MCP server of pyRevit.

The elements can come in two ways:

- as shapes (DirectShape), exactly as measured, in the category they belong to
- as real pipes and ducts of Revit; everything else still comes in as shapes

Importing the same scan again updates its earlier elements. They stay the same
elements of Revit, so tags and dimensions on them are kept.
"""

import math

import clr

clr.AddReference("RevitAPI")
import Autodesk.Revit.DB as DB  # noqa: E402
import s2p_elements  # noqa: E402
import s2p_update  # noqa: E402
import System  # noqa: E402
from Autodesk.Revit.DB import ExtensibleStorage as Storage  # noqa: E402
from Autodesk.Revit.DB.Mechanical import Duct, DuctType, MechanicalSystemType  # noqa: E402
from Autodesk.Revit.DB.Plumbing import Pipe, PipeType, PipingSystemType  # noqa: E402
from System.Collections.Generic import List  # noqa: E402

TRANSACTION = "PrimeScan import"
FEET_PER_METER = 1.0 / 0.3048
# Revit draws badly farther than this from its internal origin: 10 miles.
REACH_FEET = 52800.0
# A standard size is used if its outside is this close to the measured one,
# the same as in the engine.
SIZE_METERS, SIZE_SHARE = 0.002, 0.01

CHECK_MARK = "to check"
CHECK_FILTER = "PrimeScan to check"
CHECK_COLOR = (215, 40, 60)

# Anything not listed, or not allowed for shapes, becomes a generic model.
CATEGORIES = {
    "pipe": DB.BuiltInCategory.OST_PipeCurves,
    "duct": DB.BuiltInCategory.OST_DuctCurves,
    "conduit": DB.BuiltInCategory.OST_Conduit,
    "cable_tray": DB.BuiltInCategory.OST_CableTray,
    "floor": DB.BuiltInCategory.OST_Floors,
    "wall": DB.BuiltInCategory.OST_Walls,
    "column": DB.BuiltInCategory.OST_StructuralColumns,
    "beam": DB.BuiltInCategory.OST_StructuralFraming,
    "lighting": DB.BuiltInCategory.OST_LightingFixtures,
    "furniture": DB.BuiltInCategory.OST_Furniture,
    "bollard": DB.BuiltInCategory.OST_Site,
    "mullion": DB.BuiltInCategory.OST_CurtainWallMullions,
    "ceiling": DB.BuiltInCategory.OST_Ceilings,
    "window": DB.BuiltInCategory.OST_Windows,
    "door": DB.BuiltInCategory.OST_Doors,
    "hanger": DB.BuiltInCategory.OST_FabricationHangers,
    "unistrut": DB.BuiltInCategory.OST_FabricationHangers,
    "light_support": DB.BuiltInCategory.OST_LightingFixtures,
    "equipment": DB.BuiltInCategory.OST_MechanicalEquipment,
    "air_terminal": DB.BuiltInCategory.OST_DuctTerminal,
    "sprinkler": DB.BuiltInCategory.OST_Sprinklers,
    "railing": DB.BuiltInCategory.OST_StairsRailing,
    "parking_space": DB.BuiltInCategory.OST_Parking,
    "stair": DB.BuiltInCategory.OST_Stairs,
    "vehicle": DB.BuiltInCategory.OST_Entourage,
    "electrical panel": DB.BuiltInCategory.OST_ElectricalEquipment,
    "pull box": DB.BuiltInCategory.OST_ElectricalEquipment,
    "wall box": DB.BuiltInCategory.OST_SpecialityEquipment,
    "rack": DB.BuiltInCategory.OST_SpecialityEquipment,
    "cabinet": DB.BuiltInCategory.OST_SpecialityEquipment,
    "pipe fitting": DB.BuiltInCategory.OST_PipeFitting,
    "duct fitting": DB.BuiltInCategory.OST_DuctFitting,
    "conduit fitting": DB.BuiltInCategory.OST_ConduitFitting,
}

WORKSET = "PrimeScans"

# Marks what an import made, so the next one can find it. The first one is of
# versions that did not keep the class, the place and the state.
OLD_STORAGE_ID = System.Guid("d6a1f8c2-39b7-4d5e-8e14-7b20c95fa3e6")
STORAGE_ID = System.Guid("5b0c7a94-e1d3-4f26-9a58-c3f7620d8be1")
FIELDS = ("Id", "Source", "Class", "Place", "State")

Params = DB.BuiltInParameter
SHAPE, PIPE, DUCT = "as shapes", "as Revit pipes", "as Revit ducts"


class Result(object):
    def __init__(self):
        self.made = {}  # by class name and way
        self.failed = []  # ids
        self.new = self.updated = self.unchanged = self.removed = 0
        self.busy = 0  # in use by someone else
        self.unsure = 0
        self.plain = 0  # with a detail that Revit could not build
        self.notes = []

    def count(self, element, way):
        key = (element.class_name, way)
        self.made[key] = self.made.get(key, 0) + 1
        self.unsure += element.needs_check

    @property
    def total(self):
        return sum(self.made.values())


def name_of(element):
    # The property is hidden behind another one in some classes.
    return DB.Element.Name.__get__(element)


def all_of(doc, kind):
    return list(DB.FilteredElementCollector(doc).OfClass(kind))


def check_document(doc):
    if doc is None:
        raise s2p_elements.ElementsError("Open a Revit project first.")
    if doc.IsFamilyDocument:
        raise s2p_elements.ElementsError("Open a project. This is a family.")
    if doc.IsReadOnly or doc.IsModifiable:
        raise s2p_elements.ElementsError("Revit does not allow changes to this project right now.")


def placement(doc, data):
    """How to get from the scan to the project, both in feet, and its name.

    The origin of the scan goes to the internal origin of the project. Scans in
    survey coordinates are too far away for that; they follow the shared
    coordinates of the project.
    """
    points = [DB.XYZ(*(v * FEET_PER_METER for v in p)) for e in data.elements for p in (e.start, e.end)]

    def fits(transform):
        return all(transform.OfPoint(p).GetLength() < REACH_FEET for p in points)

    internal = DB.Transform.Identity
    if fits(internal):
        return internal, "internal origin"
    shared = doc.ActiveProjectLocation.GetTotalTransform()
    if fits(shared):
        return shared, "shared coordinates"
    raise s2p_elements.ElementsError(
        "The scan is more than 10 miles from the origin of this project. "
        "Set up the shared coordinates of the project first, so that they match the scan."
    )


class Target(object):
    """What the project offers. Only reads, so it also serves the dry run."""

    def __init__(self, doc, data, native):
        self.doc = doc
        self.transform, self.position = placement(doc, data)
        self.categories = {}
        self.levels = sorted(all_of(doc, DB.Level), key=lambda level: level.ProjectElevation)
        self.notes = []
        self.pipe_types = []
        self.pipe_system = self.duct_system = None
        self.duct_types = {}
        if native:
            self._find_types()

    def _find_types(self):
        self.pipe_types = [(kind, pipe_sizes(self.doc, kind)) for kind in all_of(self.doc, PipeType)]
        for kind in all_of(self.doc, DuctType):
            self.duct_types.setdefault(kind.Shape.ToString(), kind)
        # The scan does not show what flows in a pipe or a duct.
        self.pipe_system = self._system(PipingSystemType, "OtherPipe")
        self.duct_system = self._system(MechanicalSystemType, "OtherAir")
        for system, what in ((self.pipe_system, "pipes"), (self.duct_system, "ducts")):
            if system is not None:
                text = "All {0} are in the system {1}. The scan does not show their use or material."
                self.notes.append(text.format(what, name_of(system)))
        if not (self.pipe_types and self.pipe_system and self.levels):
            self.notes.append("This project has no pipe types, so pipes come in as shapes.")
        if not (self.duct_types and self.duct_system and self.levels):
            self.notes.append("This project has no duct types, so ducts come in as shapes.")

    def _system(self, kind, wanted):
        found = all_of(self.doc, kind)
        found.sort(key=lambda s: s.SystemClassification.ToString() != wanted)
        return found[0] if found else None

    def way(self, element):
        """How an element comes in."""
        if element.parts or element.detailed:
            return SHAPE
        if element.class_id == "pipe" and element.kind == "cylinder":
            if self.levels and self.pipe_types and self.pipe_system:
                return PIPE
        if element.class_id == "duct" and self.levels and self.duct_system:
            if element.kind == "cylinder" and "Round" in self.duct_types:
                return DUCT
            # Revit chooses which side is up, so others stay shapes.
            level = abs(element.axis[2]) < 0.2 and element.up[2] > 0.98
            if element.kind == "box" and level and "Rectangular" in self.duct_types:
                return DUCT
        return SHAPE

    def category(self, element):
        sort = element.class_id + (" fitting" if element.is_fitting else "")
        if sort == "equipment" and element.variant in CATEGORIES:
            sort = element.variant
        if sort not in self.categories:
            generic = DB.ElementId(DB.BuiltInCategory.OST_GenericModel)
            wanted = CATEGORIES.get(sort)
            found = generic if wanted is None else DB.ElementId(wanted)
            if not DB.DirectShape.IsValidCategoryId(found, self.doc):
                found = generic
            self.categories[sort] = found
        return self.categories[sort]

    def point(self, p):
        return self.transform.OfPoint(DB.XYZ(*(v * FEET_PER_METER for v in p)))

    def direction(self, v):
        return self.transform.OfVector(DB.XYZ(*v)).Normalize()

    def level_at(self, z):
        """The highest level below, or the lowest one."""
        below = [level for level in self.levels if level.ProjectElevation <= z + 0.01]
        return (below or self.levels[:1])[-1]


def to_solids(element, target):
    """The closed solids of an element, in feet. Usually one, with all its parts;
    a door as high as its wall leaves two. A detail has one per body."""
    found = []
    for shape in element.bodies:
        found.extend(shape_solids(shape, target))
    if element.parts and not element.detailed:
        try:
            whole = found[0]
            for solid in found[1:]:
                whole = DB.BooleanOperationsUtils.ExecuteBooleanOperation(
                    whole, solid, DB.BooleanOperationsType.Union
                )
            return [whole]
        except Exception:
            # Revit cannot join everything. The parts are right as they are.
            pass
    return found


def circle(center, radius, x, y):
    """Two halves, because a loop needs more than one curve."""
    return [DB.Arc.Create(center, radius, a, a + math.pi, x, y) for a in (0.0, math.pi)]


def outline(section, at, shape, target):
    """A section of an elbow or a taper as the curves around it."""
    center = target.point(at)
    x, y = (target.direction(v) for v in (shape.side, shape.up))
    if section.radius is not None:
        return circle(center, section.radius * FEET_PER_METER, x, y)
    points = [
        center + x.Multiply(a * FEET_PER_METER) + y.Multiply(b * FEET_PER_METER)
        for a, b in section.corners()[1:]
    ]
    return [DB.Line.CreateBound(a, b) for a, b in zip(points, points[1:] + points[:1])]


def net_list(kind, items):
    """A list for Revit. Not every version of its Python can fill one from a
    Python list by itself."""
    made = List[kind]()
    for item in items:
        made.Add(item)
    return made


def curve_loop(curves):
    return DB.CurveLoop.Create(net_list(DB.Curve, curves))


def shape_solids(element, target):
    """The same for one body."""
    if element.kind == "bend":
        # Revolved around the z axis of the frame, from its x to its y axis.
        frame = DB.Frame(
            target.point(element.center),
            target.direction(element.outward),
            target.direction(element.axis),
            target.direction(element.pivot),
        )
        loops = net_list(DB.CurveLoop, [curve_loop(outline(element.sections[0], element.start, element, target))])
        return [DB.GeometryCreationUtilities.CreateRevolvedGeometry(frame, loops, 0.0, element.turn)]
    if element.kind == "taper":
        first, second = (
            curve_loop(outline(section, at, element, target))
            for section, at in zip(element.sections, (element.start, element.end))
        )
        return [DB.GeometryCreationUtilities.CreateBlendGeometry(first, second, None)]
    if element.kind == "cylinder":
        start, axis = target.point(element.start), target.direction(element.axis)
        plane = DB.Plane.CreateByNormalAndOrigin(axis, start)
        radius = element.radius * FEET_PER_METER
        return [extruded([circle(start, radius, plane.XVec, plane.YVec)], axis, element.length)]
    body = element.body()
    start = target.point(body.origin)
    x, y = (target.direction(v).Multiply(FEET_PER_METER) for v in (body.x, body.y))
    found = []
    for loops in body.pieces:
        outlines = []
        for loop in loops:
            points = [start + x.Multiply(a) + y.Multiply(b) for a, b in loop]
            following = points[1:] + points[:1]
            outlines.append([DB.Line.CreateBound(a, b) for a, b in zip(points, following)])
        found.append(extruded(outlines, target.direction(body.normal), body.length))
    return found


def extruded(outlines, direction, meters):
    loops = List[DB.CurveLoop]()
    for curves in outlines:
        loops.Add(curve_loop(curves))
    return DB.GeometryCreationUtilities.CreateExtrusionGeometry(loops, direction, meters * FEET_PER_METER)


def make_shape(element, target):
    shape = DB.DirectShape.CreateElement(target.doc, target.category(element))
    shape.ApplicationId = "PrimeScan"
    return fill_shape(shape, element, target)


def fill_shape(shape, element, target):
    shape.ApplicationDataId = element.id
    shape.SetShape(net_list(DB.GeometryObject, to_solids(element, target)))
    shape.SetName(element.id)
    return shape


def standard_size(name):
    """Material and nominal diameter in feet of a name such as "NPS 2-1/2"."""
    material, _, size = (name or "").partition(" ")
    if not size:
        return None
    whole, _, part = size.partition("-")
    inches = float(whole)
    if part:
        top, _, bottom = part.partition("/")
        inches += float(top) / float(bottom)
    return material, inches / 12.0


def is_same_size(a_feet, b_feet):
    return abs(a_feet - b_feet) <= max(SIZE_METERS * FEET_PER_METER, SIZE_SHARE * b_feet)


def pipe_sizes(doc, kind):
    """What a pipe type gives per nominal diameter: name of the segment, outside."""
    rules = kind.RoutingPreferenceManager
    group = DB.RoutingPreferenceRuleGroupType.Segments
    found = []
    for i in range(rules.GetNumberOfRules(group)):
        rule = rules.GetRule(group, i)
        segment = doc.GetElement(rule.MEPPartId)
        if segment is None:
            continue
        limits = [rule.GetCriterion(k) for k in range(rule.NumberOfCriteria)]
        for size in segment.GetSizes():
            nominal = size.NominalDiameter
            used = all(c.MinimumSize - 1e-6 <= nominal <= c.MaximumSize + 1e-6 for c in limits)
            # Revit takes the first rule that applies.
            if used and all(abs(nominal - f[0]) > 1e-6 for f in found):
                found.append((nominal, size.OuterDiameter, name_of(segment)))
    return found


def pipe_type_for(target, size, outside):
    """A pipe type that has this standard size, or None."""
    material, diameter = size
    word = "copper" if material == "Copper" else "steel"
    fitting = []
    for kind, sizes in target.pipe_types:
        for nominal, outer, segment in sizes:
            if abs(nominal - diameter) < 1e-4 and is_same_size(outer, outside):
                fitting.append((word not in segment.lower(), len(fitting), kind))
    return min(fitting)[2] if fitting else None


def make_pipe(element, target):
    outside = 2.0 * element.radius * FEET_PER_METER
    size = standard_size(element.nominal)
    kind = pipe_type_for(target, size, outside) if size else None
    a, b = target.point(element.start), target.point(element.end)
    level = target.level_at((a.Z + b.Z) / 2.0)
    pipe = Pipe.Create(
        target.doc,
        target.pipe_system.Id,
        (kind or target.pipe_types[0][0]).Id,
        level.Id,
        a,
        b,
    )
    return size_pipe(pipe, kind, size, outside)


def size_pipe(pipe, kind, size, outside):
    diameter = pipe.get_Parameter(Params.RBS_PIPE_DIAMETER_PARAM)
    if kind is not None:
        # What Revit calls the diameter is the name of the size.
        diameter.Set(size[1])
    if kind is None or not is_same_size(pipe.get_Parameter(Params.RBS_PIPE_OUTER_DIAMETER).AsDouble(), outside):
        # Not a size that Revit knows, so inside and outside are the same.
        diameter.Set(outside)
    return pipe


def make_duct(element, target):
    shape = "Round" if element.kind == "cylinder" else "Rectangular"
    a, b = target.point(element.start), target.point(element.end)
    level = target.level_at((a.Z + b.Z) / 2.0)
    duct = Duct.Create(target.doc, target.duct_system.Id, target.duct_types[shape].Id, level.Id, a, b)
    return size_duct(duct, element)


def size_duct(duct, element):
    if element.kind == "cylinder":
        sizes = ((Params.RBS_CURVE_DIAMETER_PARAM, 2.0 * element.radius),)
    else:
        sizes = (
            (Params.RBS_CURVE_WIDTH_PARAM, element.width),
            (Params.RBS_CURVE_HEIGHT_PARAM, element.height),
        )
    for parameter, meters in sizes:
        duct.get_Parameter(parameter).Set(meters * FEET_PER_METER)
    return duct


def way_of(made):
    return PIPE if isinstance(made, Pipe) else DUCT if isinstance(made, Duct) else SHAPE


def renew(made, element, target):
    """Changes an element of an earlier import into what it is now. None if it
    has to be another element."""
    way = target.way(element)
    if way != way_of(made):
        return None
    # Pinned ones cannot be moved. If this fails, they stay pinned.
    made.Pinned = False
    if way == SHAPE:
        if made.Category.Id != target.category(element):
            return None
        return fill_shape(made, element, target)
    a, b = target.point(element.start), target.point(element.end)
    made.ReferenceLevel = target.level_at((a.Z + b.Z) / 2.0)
    if way == PIPE:
        outside = 2.0 * element.radius * FEET_PER_METER
        size = standard_size(element.nominal)
        kind = pipe_type_for(target, size, outside) if size else None
        wanted = (kind or target.pipe_types[0][0]).Id
    else:
        wanted = target.duct_types["Round" if element.kind == "cylinder" else "Rectangular"].Id
    if made.GetTypeId() != wanted:
        made.ChangeTypeId(wanted)
    made.Location.Curve = DB.Line.CreateBound(a, b)
    return size_pipe(made, kind, size, outside) if way == PIPE else size_duct(made, element)


def comment(element, level_name):
    """The text in Comments. The size as measured always stays here."""
    parts = ["PrimeScan " + element.id, level_name]
    if element.needs_check:
        parts.append(CHECK_MARK)
    parts.extend("{0} {1}".format(name.replace("_", " "), value) for name, value in element.facts())
    return "; ".join(parts)


def storage():
    schema = Storage.Schema.Lookup(STORAGE_ID)
    if schema is None:
        builder = Storage.SchemaBuilder(STORAGE_ID)
        builder.SetSchemaName("PrimeScanElement")
        builder.SetDocumentation("Marks elements that PrimeScan imported from a scan.")
        builder.SetReadAccessLevel(Storage.AccessLevel.Public)
        builder.SetWriteAccessLevel(Storage.AccessLevel.Public)
        for field in FIELDS:
            builder.AddSimpleField(field, clr.GetClrType(System.String))
        schema = builder.Finish()
    return schema


def sign(made, element, source, state):
    entity = Storage.Entity(storage())
    values = (element.id, source, element.class_id, s2p_update.place(element), state)
    for field, value in zip(FIELDS, values):
        entity.Set[System.String](field, value)
    made.SetEntity(entity)
    old = Storage.Schema.Lookup(OLD_STORAGE_ID)
    if old is not None and made.GetEntity(old).IsValid():
        made.DeleteEntity(old)


class Earlier(object):
    """An element that an earlier import made."""

    def __init__(self, made, values):
        self.made = made
        self.id, _, self.class_id, place, self.state = values
        self.ends = s2p_update.read_place(place)


def earlier(doc, source):
    """What earlier imports of the same scan made."""
    found = []
    for key, fields in ((STORAGE_ID, FIELDS), (OLD_STORAGE_ID, FIELDS[:2])):
        schema = Storage.Schema.Lookup(key)
        if schema is None:
            continue
        marked = DB.FilteredElementCollector(doc).WhereElementIsNotElementType()
        for made in marked.WherePasses(Storage.ExtensibleStorageFilter(key)):
            entity = made.GetEntity(schema)
            if not entity.IsValid():
                continue
            values = [entity.Get[System.String](field) for field in fields]
            if values[1] == source:
                found.append(Earlier(made, values + [None] * (len(FIELDS) - len(values))))
    return found


def signed(doc, source):
    """The same as (id of the engine, element)."""
    return [(e.id, e.made) for e in earlier(doc, source)]


def is_busy(doc, made):
    """Whether someone else works on it, or it changed in the central model."""
    if not doc.IsWorkshared:
        return False
    if DB.WorksharingUtils.GetCheckoutStatus(doc, made.Id) == DB.CheckoutStatus.OwnedByOtherUser:
        return True
    status = DB.WorksharingUtils.GetModelUpdatesStatus(doc, made.Id)
    return status in (DB.ModelUpdatesStatus.UpdatedInCentral, DB.ModelUpdatesStatus.DeletedInCentral)


def our_workset(doc):
    """The workset for all of it. None if the project has no worksets."""
    if not doc.IsWorkshared:
        return None
    for workset in DB.FilteredWorksetCollector(doc).OfKind(DB.WorksetKind.UserWorkset):
        if workset.Name == WORKSET:
            return workset
    return DB.Workset.Create(doc, WORKSET)


def move_to(workset, made):
    if workset is None or made.WorksetId.IntegerValue == workset.Id.IntegerValue:
        return
    parameter = made.get_Parameter(Params.ELEM_PARTITION_PARAM)
    if parameter is not None and not parameter.IsReadOnly:
        parameter.Set(workset.Id.IntegerValue)


def show_unsure(doc, view, categories):
    """Colors the elements to check in a view, with a filter that can be edited."""
    if view is None or not view.AreGraphicsOverridesAllowed():
        return False
    found = [f for f in all_of(doc, DB.ParameterFilterElement) if name_of(f) == CHECK_FILTER]
    if found:
        marked = found[0]
    else:
        comments = DB.ElementId(Params.ALL_MODEL_INSTANCE_COMMENTS)
        possible = DB.ParameterFilterUtilities.GetAllFilterableCategories()
        usable = List[DB.ElementId]()
        for category in categories:
            alone = net_list(DB.ElementId, [category])
            if possible.Contains(category) and comments in list(
                DB.ParameterFilterUtilities.GetFilterableParametersInCommon(doc, alone)
            ):
                usable.Add(category)
        if usable.Count == 0:
            return False
        rule = DB.ParameterFilterRuleFactory.CreateContainsRule(comments, "; {0};".format(CHECK_MARK))
        marked = DB.ParameterFilterElement.Create(doc, CHECK_FILTER, usable, DB.ElementParameterFilter(rule))
    # A filter that is there already may have been changed on purpose.
    if marked.Id not in list(view.GetFilters()):
        look = DB.OverrideGraphicSettings()
        color = DB.Color(*CHECK_COLOR)
        look.SetProjectionLineColor(color)
        for pattern in all_of(doc, DB.FillPatternElement):
            if pattern.GetFillPattern().IsSolidFill:
                look.SetSurfaceForegroundPatternId(pattern.Id)
                look.SetSurfaceForegroundPatternColor(color)
                break
        view.AddFilter(marked.Id)
        view.SetFilterOverrides(marked.Id, look)
    return True


def notes(data, target):
    found = ["Placed at the {0} of the project.".format(target.position)] + target.notes
    if data.detailed:
        text = "{0:,} elements are detailed, all others are clean."
        found.append(text.format(data.details))
    if data.undersides:
        text = "{0:,} exposed ceilings are left out, because they are the lower side of the floor above."
        found.append(text.format(len(data.undersides)))
    return found


def compare(doc, data, choice):
    """What to do: elements with their earlier ones or None, earlier ones to take
    out, and those that someone else uses."""
    before = earlier(doc, data.source)
    pairs = s2p_update.match([(e.id, e.class_id, e.ends) for e in before], data.elements)
    gone = set(range(len(before))) - set(pairs.values())
    gone = {i for i in gone if choice.reaches_ends(before[i].ends, before[i].class_id in s2p_update.SLABS)}
    wanted, busy = [], 0
    for k, element in enumerate(data.elements):
        i = pairs.get(k)
        if not choice.reaches(element):
            continue
        if not choice.takes(element):
            if i is not None:
                gone.add(i)
            continue
        old = None if i is None else before[i]
        if old is not None and is_busy(doc, old.made):
            busy += 1
            continue
        wanted.append((element, old))
    out = []
    for i in sorted(gone):
        if is_busy(doc, before[i].made):
            busy += 1
        else:
            out.append(before[i].made.Id)
    return wanted, out, busy


def dry_run(doc, data, native=False, choice=None):
    """What an import would make. Changes nothing."""
    check_document(doc)
    target = Target(doc, data, native)
    result = Result()
    wanted, gone, result.busy = compare(doc, data, choice or s2p_update.Choice())
    for element, old in wanted:
        result.count(element, target.way(element))
        if old is None:
            result.new += 1
        else:
            result.updated += 1
    result.removed = len(gone)
    result.notes = notes(data, target) + workset_notes(doc)
    return result


def workset_notes(doc):
    if doc.IsWorkshared:
        return ["All of it is on the workset {0}.".format(WORKSET)]
    return [
        "This project has no worksets yet. To get the workset {0}, switch on worksharing in the "
        "tab Collaborate of Revit, then import again. That cannot be undone in a project.".format(WORKSET)
    ]


def make(doc, element, target, result):
    """A new element. The clean one is better than nothing, and so is a shape."""
    way = target.way(element)
    makers = {SHAPE: make_shape, PIPE: make_pipe, DUCT: make_duct}
    made = attempt(doc, makers[way], element, target)
    if made is None and way != SHAPE:
        made = attempt(doc, make_shape, element, target)
    if made is None and element.detailed:
        element.detailed = False
        result.plain += 1
        made = attempt(doc, make_shape, element, target)
    return made


def import_elements(doc, data, native=False, view=None, choice=None):
    """Brings all elements up to date in one transaction, which is one step to
    undo."""
    check_document(doc)
    target = Target(doc, data, native)
    result = Result()
    result.notes = notes(data, target) + workset_notes(doc)
    wanted, gone, result.busy = compare(doc, data, choice or s2p_update.Choice())
    transaction = DB.Transaction(doc, TRANSACTION)
    transaction.Start()
    try:
        workset = our_workset(doc)
        result.removed = len(gone)
        t = target.transform
        position = [round(v, 9) for p in (t.Origin, t.BasisX, t.BasisY) for v in (p.X, p.Y, p.Z)]
        for element, old in wanted:
            words = comment(element, data.level_name(element))
            state = s2p_update.state(element, words, element.class_id, target.way(element), position)
            made = None
            if old is not None and old.state == state:
                made = old.made
                result.unchanged += 1
            else:
                if old is not None:
                    made = attempt(doc, renew, old.made, element, target)
                    if made is None:
                        gone.append(old.made.Id)
                made = made or make(doc, element, target, result)
                if made is None:
                    result.failed.append(element.id)
                    continue
                if old is None:
                    result.new += 1
                else:
                    result.updated += 1
                made.get_Parameter(Params.ALL_MODEL_INSTANCE_COMMENTS).Set(words)
                sign(made, element, data.source, state)
            move_to(workset, made)
            # So that nobody moves or deletes them by accident.
            if not made.Pinned:
                made.Pinned = True
            result.count(element, way_of(made))
        if gone:
            doc.Delete(net_list(DB.ElementId, gone))
        if result.plain:
            result.notes.append("{0:,} could not be built with their detail and are clean.".format(result.plain))
        if result.busy:
            text = "{0:,} are left as they are, because someone else uses them or the central model is newer."
            result.notes.append(text.format(result.busy))
        if result.unsure:
            for element in data.elements:
                target.category(element)
            categories = set(target.categories.values())
            if show_unsure(doc, view, categories):
                result.notes.append("Elements to check are red in this view, by the filter {0}.".format(CHECK_FILTER))
        status = transaction.Commit()
    except Exception:
        if transaction.HasStarted() and not transaction.HasEnded():
            transaction.RollBack()
        raise
    finally:
        transaction.Dispose()
    if status != DB.TransactionStatus.Committed:
        raise s2p_elements.ElementsError("Revit did not accept the import, so nothing was changed.")
    return result


def attempt(doc, make, *what):
    """None if Revit refuses. Nothing of a failed attempt stays."""
    part = DB.SubTransaction(doc)
    part.Start()
    try:
        made = make(*what)
        if made is None:
            part.RollBack()
        else:
            part.Commit()
        return made
    except Exception:
        if part.HasStarted() and not part.HasEnded():
            part.RollBack()
        return None
    finally:
        part.Dispose()


def summary(result):
    """What happened, as plain data for the answer to the script outside."""
    return {
        "made": [[name, way, n] for (name, way), n in sorted(result.made.items())],
        "failed": result.failed,
        "new": result.new,
        "updated": result.updated,
        "unchanged": result.unchanged,
        "removed": result.removed,
        "unsure": result.unsure,
        "notes": result.notes,
    }


def run(doc, view, inputs):
    """Entry point. `inputs` has the path of the file and what to do with it."""
    try:
        data = s2p_elements.load(inputs["path"], bool(inputs.get("detailed")))
        choice = s2p_update.Choice(**(inputs.get("choice") or {}))
        if inputs["action"] == "plan":
            return {
                "project": doc.Title if doc else None,
                "shapes": summary(dry_run(doc, data, choice=choice)),
                "native": summary(dry_run(doc, data, True, choice)),
            }
        return summary(import_elements(doc, data, inputs["action"] == "native", view, choice))
    except s2p_elements.ElementsError as e:
        return {"error": str(e)}
