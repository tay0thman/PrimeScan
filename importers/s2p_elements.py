#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Reads elements.json for the importers. Needs neither Rhino nor Revit.

Everything is in meters, at the position of the scan file: the origin shift is
already added. Each importer converts to the units of its own document.
"""

import json
import math
import os

# The part of schema_version that has to match.
SCHEMA = "0.1"

# Results below this confidence need a look. By eye on a real building, most
# wrong pipes were below it. The engine uses the same value.
CONFIDENT = 0.7

CLASS_NAMES = {
    "unclassified": "Unclassified",
    "pipe": "Pipes",
    "duct": "Ducts",
    "floor": "Floors",
    "wall": "Walls",
    "column": "Columns",
    "beam": "Beams",
    "cable_tray": "Cable tray",
    "conduit": "Conduit",
    "unistrut": "Unistrut",
    "lighting": "Lights",
    "furniture": "Furniture",
    "junk": "Junk",
    "bollard": "Bollards",
    "mullion": "Mullions",
    "ceiling": "Ceilings",
    "window": "Windows",
    "door": "Doors",
    "hanger": "Hangers",
    "light_support": "Light supports",
    "equipment": "Equipment",
    "air_terminal": "Air terminals",
    "sprinkler": "Sprinklers",
    "railing": "Railings",
    "parking_space": "Parking spaces",
    "stair": "Stairs",
    "vehicle": "Vehicles",
}

# Kind of a box in the line of a round duct, such as a terminal unit.
INLINE_UNIT = "inline unit"

# Edges this close are the same, in meters.
SAME = 0.002


class ElementsError(Exception):
    """The file cannot be used. The message is meant for the user."""


class Level(object):
    def __init__(self, data, shift):
        self.id = data["id"]
        self.name = data.get("name") or self.id
        self.z_floor = data["z_floor"] + shift[2]
        ceiling = data.get("z_ceiling")
        self.z_ceiling = None if ceiling is None else ceiling + shift[2]


class Body(object):
    """Flat outlines, extruded along `normal`.

    `pieces` has a list of loops per separate part: the outline, then its
    holes. Points are along the unit vectors `x` and `y` from `origin`; x, y and
    normal are right-handed. Outlines run counterclockwise, holes clockwise.
    """

    def __init__(self, origin, x, y, pieces, length):
        self.origin, self.x, self.y = origin, x, y
        self.normal = _cross(x, y)
        self.pieces, self.length = pieces, length

    @property
    def volume(self):
        return self.length * sum(loop_area(loop) for piece in self.pieces for loop in piece)


class Section(object):
    """A cut across: round, or a rectangle with its height along `up`."""

    def __init__(self, data):
        self.radius = self.width = self.height = self.up = None
        if "radius" in data:
            self.radius = _positive(data["radius"])
        else:
            self.width, self.height = _positive(data["width"]), _positive(data["height"])
            self.up = _unit(_vector(data["up"]))

    def area(self):
        if self.radius is not None:
            return math.pi * self.radius**2
        return self.width * self.height

    def middle(self, other):
        """The one halfway to another of the same kind."""
        if self.radius is not None:
            return Section({"radius": (self.radius + other.radius) / 2.0})
        sizes = ((self.width + other.width) / 2.0, (self.height + other.height) / 2.0)
        return Section({"width": sizes[0], "height": sizes[1], "up": self.up})

    def corners(self):
        """Along the side and up, from the middle of the right side on. This is
        also where circles start."""
        w, h = self.width / 2.0, self.height / 2.0
        return [(w, 0.0), (w, h), (-w, h), (-w, -h), (w, -h)]

    def text(self):
        if self.radius is not None:
            return "diameter " + both_units(2.0 * self.radius)
        return "{0} wide and {1} high".format(both_units(self.width), both_units(self.height))


class Shape(object):
    """One body: straight, a profile, an elbow, a taper or a level slab. `axis`, `side` and
    `up` are unit vectors, at the start of an elbow. For a slab, `start` and
    `end` are the corners around it."""

    def __init__(self, shape, shift):
        self.kind = shape["type"]
        # As in the file, to see whether anything changed.
        self.raw, self.shift = shape, shift
        self.openings = []
        self.radius = self.width = self.height = self.side = self.up = None
        self.loops = self.uneven = None
        if self.kind == "slab":
            self._read_slab(shape, shift)
            return
        self.start = _add(_vector(shape["start"]), shift)
        self.end = _add(_vector(shape["end"]), shift)
        run = _subtract(self.end, self.start)
        self.length = _length(run)
        self.axis = _unit(run)
        if self.kind == "cylinder":
            self.radius = _positive(shape["radius"])
        elif self.kind == "box":
            self.width = _positive(shape["width"])
            self.height = _positive(shape["height"])
            self._turn_to(_vector(shape["up"]))
        elif self.kind == "profile":
            # Corners to the side and up from the line between the ends.
            self._turn_to(_vector(shape["up"]))
            self.loops = [_loop(shape["outline"])] + [_loop(h) for h in shape.get("holes") or []]
            if loop_area(self.loops[0]) <= 0.0 or any(loop_area(h) >= 0.0 for h in self.loops[1:]):
                raise ValueError("not an outline")
        elif self.kind == "bend":
            self._read_bend(shape, shift)
        elif self.kind == "taper":
            self.axis = _unit(_vector(shape["axis"]))
            if _dot(run, self.axis) < 1e-9:
                raise ValueError("no direction")
            self.sections = [Section(shape["from"]), Section(shape["to"])]
            self._turn_to(self.sections[0].up or self.sections[1].up)
        else:
            raise ValueError("unknown shape")

    def _turn_to(self, up):
        """Same rule as the engine: height along `up`, width across it."""
        if up is None:
            up = (1.0, 0.0, 0.0) if abs(self.axis[2]) > 0.9 else (0.0, 0.0, 1.0)
        self.side = _unit(_cross(_unit(up), self.axis))
        self.up = _cross(self.axis, self.side)

    def _read_bend(self, shape, shift):
        """The centerline is the arc that touches both lines at the corner."""
        self.corner = _add(_vector(shape["corner"]), shift)
        self.sections = [Section(shape["section"])]
        into, out_of = _subtract(self.corner, self.start), _subtract(self.end, self.corner)
        self.axis, last = _unit(into), _unit(out_of)
        self.turn = math.acos(max(-1.0, min(1.0, _dot(self.axis, last))))
        if not 1e-3 < self.turn < 3.1:
            raise ValueError("not a bend")
        self.bend_radius = (_length(into) + _length(out_of)) / 2.0 / math.tan(self.turn / 2.0)
        inward = _unit(_subtract(last, _scaled(self.axis, _dot(self.axis, last))))
        self.center = _add(self.start, _scaled(inward, self.bend_radius))
        # From the center to the start, and what the bend turns around.
        self.outward = _scaled(inward, -1.0)
        self.pivot = _cross(self.outward, self.axis)
        self.length = self.bend_radius * self.turn
        self._turn_to(self.sections[0].up)

    def _read_slab(self, shape, shift):
        self.loops = [_loop(shape["outline"])] + [_loop(h) for h in shape.get("holes") or []]
        self.length = _positive(shape["thickness"])
        top = _vector((0.0, 0.0, shape["top"]))[2] + shift[2]
        self.loops = [[(x + shift[0], y + shift[1]) for x, y in p] for p in self.loops]
        xs, ys = zip(*self.loops[0])
        self.start = (min(xs), min(ys), top - self.length)
        self.end = (max(xs), max(ys), top)
        self.axis, self.side, self.up = (0.0, 0.0, 1.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0)
        seen = [mm for mm in (shape.get("relief") or {}).get("mm") or [] if mm is not None]
        if seen:
            self.uneven = (max(seen) - min(seen)) / 1000.0

    @property
    def volume(self):
        """In cubic meters. None from a circle to a rectangle."""
        if self.kind == "cylinder":
            return math.pi * self.radius**2 * self.length
        if self.kind == "bend":
            return self.sections[0].area() * self.length
        if self.kind == "taper":
            a, b = self.sections
            if (a.radius is None) != (b.radius is None):
                return None
            height = _dot(_subtract(self.end, self.start), self.axis)
            return height / 6.0 * (a.area() + 4.0 * a.middle(b).area() + b.area())
        return self.body().volume

    def body(self):
        """The shape as an extrusion. None if it is round, bent or a taper."""
        if self.kind == "slab":
            x0, y0 = self.loops[0][0]
            pieces = [[[(x - x0, y - y0) for x, y in loop] for loop in self.loops]]
            return Body((x0, y0, self.start[2]), self.side, self.up, pieces, self.length)
        if self.kind == "profile":
            return Body(self.start, self.side, self.up, [self.loops], self.length)
        if self.kind != "box":
            return None
        w, h = self.width / 2.0, self.height / 2.0
        if not self.openings:
            rectangle = [(-w, -h), (w, -h), (w, h), (-w, h)]
            return Body(self.start, self.side, self.up, [[rectangle]], self.length)
        # A wall is extruded across, so that openings are holes in its face.
        holes = []
        for o in self.openings:
            ends = [_dot(_subtract(p, self.start), self.axis) for p in (o.start, o.end)]
            middle = _dot(_subtract(o.start, self.start), self.up) + h
            holes.append((min(ends), max(ends), middle - o.height / 2.0, middle + o.height / 2.0))
        corner = tuple(s + w * a - h * b for s, a, b in zip(self.start, self.side, self.up))
        pieces = cut_rectangle(self.length, self.height, holes)
        return Body(corner, self.axis, self.up, pieces, self.width)


class DetailBody(Shape):
    """One body of a detail, and how its size and place are known."""

    def __init__(self, data, shift):
        Shape.__init__(self, data["shape"], shift)
        self.role = str(data["role"])
        # measured, catalog or inferred
        self.basis = str(data["basis"])
        # What was not measured, and where it comes from.
        self.source = data.get("source")


class Element(Shape):
    """What was found, with the shape of its main body."""

    def __init__(self, data, shift):
        Shape.__init__(self, data["shape"], shift)
        # More bodies that belong to it, such as the cap of a column.
        self.parts = [Shape(part, shift) for part in data.get("parts") or []]
        self.id = data["id"]
        self.class_id = data["class"]
        self.level_id = data["level"]
        # What sort within the class, such as suspended for a ceiling.
        self.variant = data.get("kind")
        # The wall that a window or door is in, and those in this wall.
        self.host = data.get("host")
        # What it is joined to, such as the pipes at both ends of an elbow.
        self.connects = [str(name) for name in data.get("connects") or []]
        size = data.get("size") or {}
        self.measured_od = size.get("measured_od")
        self.nominal = size.get("nominal")
        self.insulated = size.get("insulated")
        # Height and depth of each step of a stair.
        self.rise, self.run = size.get("rise"), size.get("run")
        self.confidence = (data.get("fit") or {}).get("confidence")
        # How sure the class is; None if there was nothing to decide.
        self.class_confidence = data.get("class_confidence")
        # Stretches the scan does not show, in meters from the start.
        self.unseen = [(float(a), float(b)) for a, b in data.get("unseen") or []]
        # None if the engine does not say.
        self.observed_faces = data.get("observed_faces")
        # What an AI review or a person decided about it; None if nothing.
        self.review = data.get("review")
        # Real profiles and parts, and what they need cut out of the wall.
        detail = data.get("detail") or {}
        self.detail = [DetailBody(body, shift) for body in detail.get("bodies") or []]
        self.detail_replaces = bool(detail.get("replaces"))
        self.cut = Shape(detail["cut"], shift) if detail.get("cut") else None
        # Whether `bodies` are the detailed ones.
        self.detailed = False

    @property
    def bodies(self):
        if self.detailed:
            return ([] if self.detail_replaces else [self] + self.parts) + self.detail
        return [self] + self.parts

    @property
    def is_fitting(self):
        """An elbow, a reducer or a box between runs."""
        return self.kind in ("bend", "taper") or self.variant == INLINE_UNIT

    @property
    def class_name(self):
        return CLASS_NAMES.get(self.class_id, self.class_id)

    @property
    def needs_check(self):
        """Whether the shape or the class is unsure. The same as in the engine."""
        review = self.review or {}
        if review.get("checked"):
            return False
        if review.get("question"):
            return True
        both = (self.confidence, self.class_confidence)
        return (self.is_fitting and bool(self.unseen)) or any(value is not None and value < CONFIDENT for value in both)

    def facts(self):
        """What is known besides the place, as (name, text)."""
        found = []
        # One side alone does not tell how thick something is.
        one_side = self.observed_faces is not None and len(self.observed_faces) < 2
        thick = ", inferred" if one_side else ""
        if self.variant:
            found.append(("kind", self.variant))
        if self.review:
            found.append(("reviewed_by", self.review.get("by") or "review"))
            if self.review.get("was"):
                found.append(("taken_for_before", self.review["was"].replace("_", " ")))
            if self.review.get("why"):
                found.append(("reason", self.review["why"]))
            if self.review.get("checked"):
                found.append(("checked", "by a person"))
            elif self.review.get("question"):
                found.append(("question", self.review["question"]))
        if self.kind == "slab":
            area = sum(loop_area(loop) for loop in self.loops)
            found.append(("area", "{0:.1f} sq ft ({1:.2f} m2)".format(area / 0.3048**2, area)))
            found.append(("thickness", both_units(self.length) + thick))
            if self.uneven is not None:
                found.append(("lowest_to_highest", both_units(self.uneven)))
        elif self.class_id == "stair":
            found.append(("steps", str(1 + len(self.parts))))
            for name, value in (("rise", self.rise), ("run", self.run)):
                if value is not None:
                    found.append((name, both_units(value)))
            found.append(("width", both_units(self.width)))
        elif self.class_id == "wall":
            found.append(("thickness", both_units(self.width) + thick))
            found.append(("height", both_units(self.height)))
        elif self.class_id in ("door", "window"):
            found.append(("width", both_units(self.length)))
            found.append(("height", both_units(self.height)))
            if self.host:
                found.append(("wall", self.host))
        elif self.kind == "box":
            found.append(("width", both_units(self.width)))
            found.append(("height", both_units(self.height)))
        elif self.kind in ("bend", "taper"):
            found.append(("section", " to ".join(section.text() for section in self.sections)))
        if self.kind == "bend":
            found.append(("angle", "{0:.1f} degrees".format(math.degrees(self.turn))))
            found.append(("bend_radius", both_units(self.bend_radius)))
        if self.measured_od is not None:
            found.append(("measured_od", both_units(self.measured_od)))
            if self.class_id == "pipe":
                # Never in place of the measured size.
                found.append(("nominal", self.nominal or "no standard size"))
        if self.confidence is not None:
            found.append(("confidence", "{0:.2f}".format(self.confidence)))
        if self.class_confidence is not None:
            found.append(("class_confidence", "{0:.2f}".format(self.class_confidence)))
        if self.unseen:
            found.append(
                (
                    "inferred",
                    "{0:.2f} of {1:.2f} m not seen in the scan, at {2} m from the start".format(
                        sum(b - a for a, b in self.unseen),
                        self.length,
                        ", ".join("{0:.2f}-{1:.2f}".format(a, b) for a, b in self.unseen),
                    ),
                )
            )
        if self.observed_faces is not None:
            found.append(("seen_sides", ", ".join(self.observed_faces) or "none"))
        if self.connects:
            found.append(("connects_to", ", ".join(self.connects)))
        if self.detailed:
            found.append(("detail", self.detail_text()))
        return found


    def detail_text(self):
        """What the detail has, and what of it was not measured."""
        counts = {}
        for body in self.detail:
            text = "{0} {1}".format(body.role, body.basis)
            if body.source:
                text += " ({0})".format(body.source)
            counts[text] = counts.get(text, 0) + 1
        return ", ".join(text if n == 1 else "{0} x {1}".format(n, text) for text, n in counts.items())


class ElementsFile(object):
    """All elements. `detailed` shows real profiles and parts, where they are
    known; everything else is as in the clean model."""

    def __init__(self, data, detailed=False):
        if not isinstance(data, dict) or "schema_version" not in data:
            raise ElementsError("This is not an elements.json file.")
        version = str(data["schema_version"])
        if version.rpartition(".")[0] != SCHEMA:
            raise ElementsError(
                "The file has schema {0}, but this importer reads {1}. "
                "Use the importer that came with your version of s2p.".format(version, SCHEMA)
            )
        if data.get("units") != "m":
            raise ElementsError("The file is not in meters.")
        try:
            shift = _vector(data["origin_shift"])
            self.source = data["source"]["file"]
            self.levels = [Level(level, shift) for level in data["levels"]]
            elements = data["elements"]
        except (KeyError, TypeError, ValueError):
            raise ElementsError("The file is damaged or incomplete.")
        self.elements = []
        for item in elements:
            try:
                self.elements.append(Element(item, shift))
            except (KeyError, TypeError, ValueError, AttributeError):
                name = item.get("id") if isinstance(item, dict) else None
                raise ElementsError("Element {0} cannot be read.".format(name or "without id"))
        self._names = {level.id: level.name for level in self.levels}
        by_id = {e.id: e for e in self.elements}
        for e in self.elements:
            host = by_id.get(e.host)
            if host is not None and host.kind == "box" and e.kind == "box":
                # A frame can need more room than the clean opening.
                host.openings.append(e.cut if detailed and e.cut is not None else e)
        # In older files, the lower side of a floor was a ceiling of its own.
        # These would be there twice.
        old = _numbers(version) < (0, 1, 5)
        below = {level.id for level in self.levels[:-1]} if old else set()
        self.undersides = [
            e
            for e in self.elements
            if e.class_id == "ceiling" and e.variant == "exposed" and e.level_id in below
        ]
        left_out = set(map(id, self.undersides))
        self.elements = [e for e in self.elements if id(e) not in left_out]
        self.detailed = detailed
        # How many have a detail, whether it shows or not.
        self.details = sum(1 for e in self.elements if e.detail)
        for e in self.elements:
            e.detailed = detailed and bool(e.detail)

    def level_name(self, element):
        return self._names.get(element.level_id, "No level")


def load(path, detailed=False):
    """Reads elements.json, or the one inside a work folder."""
    if os.path.isdir(path):
        path = os.path.join(path, "elements.json")
    try:
        with open(path, "r", encoding="utf-8-sig") as f:
            data = json.load(f)
    except (IOError, OSError) as e:
        raise ElementsError("Cannot open the file: {0}".format(e.strerror or e))
    except ValueError:
        raise ElementsError("This is not an elements.json file.")
    return ElementsFile(data, detailed)


def _loop(points):
    if len(points) < 3:
        raise ValueError("not an outline")
    return [_vector((x, y, 0.0))[:2] for x, y in points]


def loop_area(loop):
    """Positive for points that go counterclockwise."""
    following = loop[1:] + loop[:1]
    return sum(a[0] * b[1] - b[0] * a[1] for a, b in zip(loop, following)) / 2.0


def cut_rectangle(width, height, holes):
    """A rectangle from (0, 0) without `holes`, each as (x0, x1, y0, y1).

    Returns the parts that are left, each as a list of loops: the outline and
    the holes inside.
    """

    def stops(end, values):
        found = [0.0, end]
        for v in sorted(values):
            if all(abs(v - f) > SAME for f in found) and 0.0 < v < end:
                found.append(v)
        return sorted(found)

    def is_cut(x, y):
        return any(h[0] < x < h[1] and h[2] < y < h[3] for h in holes)

    xs = stops(width, [v for h in holes for v in h[:2]])
    ys = stops(height, [v for h in holes for v in h[2:]])
    left = {
        (i, j)
        for i in range(len(xs) - 1)
        for j in range(len(ys) - 1)
        if not is_cut((xs[i] + xs[i + 1]) / 2.0, (ys[j] + ys[j + 1]) / 2.0)
    }
    pieces = []
    while left:
        part, rest = set(), [min(left)]
        while rest:
            i, j = cell = rest.pop()
            if cell in left:
                left.remove(cell)
                part.add(cell)
                rest.extend(((i + 1, j), (i - 1, j), (i, j + 1), (i, j - 1)))
        loops = [[(xs[i], ys[j]) for i, j in loop] for loop in _outlines(part)]
        pieces.append(sorted(loops, key=loop_area, reverse=True))
    return pieces


def _outlines(cells):
    """Corners of the loops around connected cells of a grid, cells on the left."""
    edges = {}
    for i, j in cells:
        around = ((i, j - 1), (i + 1, j), (i, j + 1), (i - 1, j))
        corners = ((i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1))
        for k in range(4):
            if around[k] not in cells:
                edges.setdefault(corners[k], []).append(corners[(k + 1) % 4])
    loops = []
    while edges:
        first = min(edges)
        loop, at, before = [], first, None
        while True:
            ends = edges[at]
            if before is not None and len(ends) > 1:
                # Two cells touch at a corner. Turning left keeps them apart.
                ends.sort(key=lambda e: _turn(before, at, e))
            following = ends.pop()
            if not ends:
                del edges[at]
            if before is None or _turn(before, at, following) != 0:
                loop.append(at)
            before, at = at, following
            if at == first:
                break
        if _turn(before, first, loop[1]) == 0:
            loop.pop(0)
        loops.append(loop)
    return loops


def _turn(a, b, c):
    """Positive for a left turn at b."""
    return (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])


def both_units(meters):
    return "{0:.3f} in ({1:.1f} mm)".format(meters / 0.0254, meters * 1000.0)


def _vector(values):
    x, y, z = (float(v) for v in values)
    if not all(math.isfinite(v) for v in (x, y, z)):
        raise ValueError("not a number")
    return (x, y, z)


def _positive(value):
    value = float(value)
    if not (math.isfinite(value) and value > 0.0):
        raise ValueError("not a size")
    return value


def _numbers(version):
    """0.1.5 as (0, 1, 5)."""
    return tuple(int(part) if part.isdigit() else 0 for part in version.split("."))


def _scaled(a, by):
    return (a[0] * by, a[1] * by, a[2] * by)


def _add(a, b):
    return (a[0] + b[0], a[1] + b[1], a[2] + b[2])


def _subtract(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def _dot(a, b):
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def _cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def _length(a):
    return math.sqrt(a[0] * a[0] + a[1] * a[1] + a[2] * a[2])


def _unit(a):
    length = _length(a)
    if length < 1e-6:
        raise ValueError("no direction")
    return (a[0] / length, a[1] / length, a[2] / length)
