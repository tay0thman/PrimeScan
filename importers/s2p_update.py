#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Which elements of an earlier import are the same as those of the file now.

A new search or a correction can give an element another name. So a name only
counts if the place fits, and others are looked for by their place. Needs no
Revit.
"""

import hashlib
import json
import math

# Goes up if the same element is built in another way than before.
BUILT = 1
# Classes that are level slabs, whose place is the box around them.
SLABS = ("floor", "ceiling")
# How far apart the same element can be before and after a correction, in meters.
SAME_NAME, OTHER_NAME = 0.5, 0.3


class Choice(object):
    """What of a file goes to the project.

    Types and levels that are left out are taken out of the project, too. What is
    outside of the box stays there as it is.
    """

    def __init__(self, without=(), without_levels=(), box=None):
        self.without = set(without or ())
        self.without_levels = set(without_levels or ())
        self.box = [float(v) for v in box] if box else None
        if self.box is not None and len(self.box) != 7:
            raise ValueError("a box has a center, a size and an angle")

    def takes(self, element):
        return element.class_id not in self.without and element.level_id not in self.without_levels

    def reaches(self, element):
        """Whether any part of its middle line is in the box."""
        return self.reaches_ends((element.start, element.end), element.kind == "slab")

    def reaches_ends(self, points, slab):
        """The same for what an earlier import made. One without a known place
        counts as outside of a box."""
        if self.box is None:
            return True
        if points is None:
            return False
        x, y, z, long, wide, high, turn = self.box
        c, s = math.cos(math.radians(turn)), math.sin(math.radians(turn))
        ends = []
        for p in points:
            dx, dy = p[0] - x, p[1] - y
            ends.append((dx * c + dy * s, dy * c - dx * s, p[2] - z))
        # Cuts the line at each pair of sides. For a slab, it is the diagonal
        # of the box around it, so that box counts instead.
        half = (long / 2.0, wide / 2.0, high / 2.0)
        if slab:
            middle = [(a + b) / 2.0 for a, b in zip(*ends)]
            w, d = (abs(points[1][i] - points[0][i]) / 2.0 for i in (0, 1))
            more = (w * abs(c) + d * abs(s), w * abs(s) + d * abs(c), abs(points[1][2] - points[0][2]) / 2.0)
            return all(abs(m) <= h + r for m, h, r in zip(middle, half, more))
        first, last = 0.0, 1.0
        for a, b, h in zip(ends[0], ends[1], half):
            if abs(b - a) < 1e-9:
                if abs(a) > h:
                    return False
                continue
            t = sorted(((-h - a) / (b - a), (h - a) / (b - a)))
            first, last = max(first, t[0]), min(last, t[1])
        return first <= last


def place(element):
    """Where it is, to be kept with it in the project."""
    return " ".join("{0:.4f}".format(v) for p in (element.start, element.end) for v in p)


def read_place(text):
    try:
        v = [float(word) for word in text.split()]
    except (AttributeError, ValueError):
        return None
    return (tuple(v[:3]), tuple(v[3:])) if len(v) == 6 else None


def state(element, *more):
    """Changes whenever the element would look different in the project. `more`
    is what else counts, such as its comment."""
    what = [
        BUILT,
        [body.raw for body in element.bodies],
        [opening.raw for opening in element.openings],
        [round(v, 6) for v in element.shift],
        list(more),
    ]
    return hashlib.sha1(json.dumps(what, sort_keys=True).encode("utf-8")).hexdigest()


def _distance(a, b):
    return math.sqrt(sum((x - y) ** 2 for x, y in zip(a, b)))


def _middle(ends):
    return tuple((a + b) / 2.0 for a, b in zip(*ends))


def _off(p, ends):
    """From a point to a line between two ends."""
    a, b = ends
    run = [y - x for x, y in zip(a, b)]
    long = sum(v * v for v in run)
    t = sum((q - x) * v for q, x, v in zip(p, a, run)) / long if long > 0.0 else 0.0
    t = max(0.0, min(1.0, t))
    return _distance(p, [x + v * t for x, v in zip(a, run)])


def overlaps(a, b):
    """Whether two lines are the same one, even if one of them is longer."""
    la, lb = _distance(*a), _distance(*b)
    if min(la, lb) > SAME_NAME:
        along = sum((q - p) * (s - r) for p, q, r, s in zip(a[0], a[1], b[0], b[1]))
        if abs(along) < 0.97 * la * lb:
            return False
    short, long = (a, b) if la < lb else (b, a)
    return _off(_middle(short), long) < SAME_NAME


def ends_apart(a, b):
    """The larger distance of the ends, whichever comes first."""
    return min(
        max(_distance(a[0], b[0]), _distance(a[1], b[1])),
        max(_distance(a[0], b[1]), _distance(a[1], b[0])),
    )


def match(old, new):
    """Pairs up `old`, which are (name, class, ends or None), with the elements of
    the file. Gives the number in `old` for each number in `new`."""
    pairs, free = {}, {}
    for i, (name, _, _) in enumerate(old):
        free.setdefault(name, []).append(i)
    used = set()
    for k, element in enumerate(new):
        ends = (element.start, element.end)
        for i in free.get(element.id, ()):
            _, kind, before = old[i]
            # Imports of older versions did not keep the place.
            same = before is None or (kind == element.class_id and overlaps(before, ends))
            if i not in used and same:
                pairs[k] = i
                used.add(i)
                break
    # The others by their place, the closest first.
    cells = {}
    for i, (_, kind, before) in enumerate(old):
        if i not in used and before is not None:
            cell = tuple(int(math.floor(v)) for v in _middle(before))
            cells.setdefault((kind, cell), []).append(i)
    close = []
    if cells:
        steps = [(a, b, c) for a in (-1, 0, 1) for b in (-1, 0, 1) for c in (-1, 0, 1)]
        for k, element in enumerate(new):
            if k in pairs:
                continue
            ends = (element.start, element.end)
            at = [int(math.floor(v)) for v in _middle(ends)]
            for step in steps:
                cell = tuple(a + b for a, b in zip(at, step))
                for i in cells.get((element.class_id, cell), ()):
                    off = ends_apart(old[i][2], ends)
                    if off < OTHER_NAME:
                        close.append((off, k, i))
    for _, k, i in sorted(close):
        if k not in pairs and i not in used:
            pairs[k] = i
            used.add(i)
    return pairs
