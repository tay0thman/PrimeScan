#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Checks in real Rhino that imported elements lie on the scan.

Rhino loads the scan with its own E57 importer. The elements are imported next
to it, and the shift, rotation and scale that would still improve the match are
computed. All should be close to zero.

Set these variables, then run the script in Rhino:
  S2P_SCAN      the E57 file
  S2P_ELEMENTS  its elements.json, or the truth file of a generated scan
  S2P_LOG       text file for the results
  S2P_UNITS     optional, such as Feet,Meters
  S2P_LIMIT_MM  optional: how far an element may be off, 1 by default
"""

import math
import os
import sys
import time
import traceback

import Rhino
from Rhino.Geometry import Point3d, RTree, Transform, Vector3d

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import import_to_rhino  # noqa: E402
import s2p_elements  # noqa: E402

NEAR_M = 0.015
# A random part of a large scan is enough, and keeps the search fast.
POINTS_PER_CLOUD = 15000000
POINTS_IN_ALL = 100000


def solve(a, b):
    """Gaussian elimination with pivoting; `a` and `b` are changed."""
    n = len(b)
    for i in range(n):
        p = max(range(i, n), key=lambda r: abs(a[r][i]))
        a[i], a[p], b[i], b[p] = a[p], a[i], b[p], b[i]
        for r in range(i + 1, n):
            f = a[r][i] / a[i][i]
            for c in range(i, n):
                a[r][c] -= f * a[i][c]
            b[r] -= f * b[i]
    x = [0.0] * n
    for i in reversed(range(n)):
        x[i] = (b[i] - sum(a[i][c] * x[c] for c in range(i + 1, n))) / a[i][i]
    return x


def median(values):
    values = sorted(values)
    return values[len(values) // 2] if values else float("nan")


def surface_points(brep, axis, step):
    """Points spread over the long faces; the ends are not in the scan."""
    found = []
    for face in brep.Faces:
        u, v = face.Domain(0), face.Domain(1)
        if abs(face.NormalAt(u.Mid, v.Mid) * axis) > 0.9:
            continue
        corner = face.PointAt(u.Min, v.Min)
        size_u = 2.0 * corner.DistanceTo(face.PointAt(u.Mid, v.Min))
        size_v = 2.0 * corner.DistanceTo(face.PointAt(u.Min, v.Mid))
        count_u, count_v = (max(8, min(40, int(s / step))) for s in (size_u, size_v))
        for i in range(count_u):
            for j in range(count_v):
                found.append(
                    face.PointAt(u.ParameterAt((i + 0.5) / count_u), v.ParameterAt((j + 0.5) / count_v))
                )
    return found


def points_near(clouds, breps, scale):
    """Scan points near the surface of each element."""
    needles, owner = [], []
    for k, (brep, axis) in enumerate(breps):
        points = surface_points(brep, axis, 0.1 * scale)
        needles.extend(points)
        owner.extend([k] * len(points))
    hits = [set() for _ in breps]
    for c, cloud in enumerate(clouds):
        for n, found in enumerate(RTree.PointCloudClosestPoints(cloud, needles, NEAR_M * scale)):
            for i in found:
                hits[owner[n]].add((c, i))
    most = max(20, min(300, POINTS_IN_ALL // len(breps)))
    near = []
    for some in hits:
        some = sorted(some)
        near.append([clouds[c][i].Location for c, i in some[:: max(1, len(some) // most)]])
    return near


def compare(near, breps, scale):
    """How the elements would have to change to match the scan.

    Shift in mm, turn and scale in mm per 100 m, and the largest of all these
    together at any point, in mm.
    """
    limit = NEAR_M * scale
    rows = []
    seen = 0
    for points, (brep, _) in zip(near, breps):
        used = 0
        for q in points:
            ok, p, _, _, _, normal = brep.ClosestPoint(q, limit)
            if ok and normal.Unitize():
                rows.append((p / scale, normal, ((q - p) * normal) / scale))
                used += 1
        seen += used >= 10
    if not rows:
        return None

    center = Point3d(*(sum(p[i] for p, _, _ in rows) / len(rows) for i in range(3)))
    equations = []
    for p, n, d in rows:
        arm = p - center
        turn = Vector3d.CrossProduct(arm, n)
        equations.append(([n.X, n.Y, n.Z, turn.X, turn.Y, turn.Z, arm * n], d))
    x = [0.0] * 7
    limit = NEAR_M
    for _ in range(12):
        a = [[0.0] * 7 for _ in range(7)]
        b = [0.0] * 7
        kept = [(e, d) for e, d in equations if abs(d - sum(s * t for s, t in zip(e, x))) <= limit]
        for e, d in kept:
            for i in range(7):
                b[i] += e[i] * d
                for j in range(7):
                    a[i][j] += e[i] * e[j]
        x = solve(a, b)
        # Points of other things nearby drop out step by step.
        rest = [abs(d - sum(s * t for s, t in zip(e, x))) for e, d in equations]
        limit = max(0.0002, 3.0 * median([r for r in rest if r <= limit]))
    turn = Vector3d(*x[3:6])
    offsets = [
        (Vector3d(*x[:3]) + Vector3d.CrossProduct(turn, p - center) + (p - center) * x[6]).Length
        for p, _, _ in rows
    ]
    return {
        "worst": 1000.0 * max(offsets),
        "center": center,
        "reach": max((p - center).Length for p, _, _ in rows),
        "shift": [1000.0 * v for v in x[:3]],
        "turn": [100000.0 * v for v in x[3:6]],
        "scale": 100000.0 * x[6],
        "typical": 1000.0 * median([abs(d) for _, d in kept]),
        "kept": len(kept),
        "points": len(rows),
        "elements": seen,
    }


def show(say, title, r):
    if r is None:
        say("{0}: no scan points near the elements".format(title))
        return
    say(
        "{0}: at most {12:.2f} mm off; shift {1:.2f} {2:.2f} {3:.2f} mm; over 100 m: turn {4:.2f} {5:.2f} {6:.2f} mm, scale {7:.2f} mm; "
        "points typically {8:.2f} mm from the surface ({9} of {10} points, {11} elements)".format(
            title, *(r["shift"] + r["turn"] + [r["scale"], r["typical"], r["kept"], r["points"], r["elements"], r["worst"]])
        )
    )


def check(say):
    limit = float(os.environ.get("S2P_LIMIT_MM", "1"))
    data = s2p_elements.load(os.environ["S2P_ELEMENTS"])
    axes = {e.id: Vector3d(*e.axis) for e in data.elements}
    passed = True
    for unit in os.environ.get("S2P_UNITS", "Meters,Feet,Inches,Millimeters").split(","):
        doc = Rhino.RhinoDoc.CreateHeadless(None)
        doc.ModelUnitSystem = getattr(Rhino.UnitSystem, unit)
        started = time.time()
        if not doc.Import(os.environ["S2P_SCAN"]):
            say(unit + ": Rhino could not import the scan")
            return False
        clouds, total = [], 0
        for o in doc.Objects:
            if isinstance(o.Geometry, Rhino.Geometry.PointCloud):
                total += o.Geometry.Count
                few = o.Geometry.Count <= POINTS_PER_CLOUD
                clouds.append(o.Geometry if few else o.Geometry.GetRandomSubsample(POINTS_PER_CLOUD))
        loaded = time.time()
        result = import_to_rhino.import_elements(doc, data)
        added = time.time()
        breps = [
            (o.Geometry, axes[o.Attributes.GetUserString("s2p_id")])
            for o in doc.Objects
            if o.Attributes.GetUserString("s2p_id")
        ]
        say(
            "{0}: scan of {1:,} points in {2:.1f} s, {3:,} of {4:,} elements in {5:.1f} s".format(
                unit, total, loaded - started, len(breps), len(data.elements), added - loaded
            )
        )
        scale = import_to_rhino.units_per_meter(doc)
        near = points_near(clouds, breps, scale)
        found = compare(near, breps, scale)
        show(say, "  as imported", found)
        good = (
            not result.failed
            and len({o.Attributes.GetUserString("s2p_id") for o in doc.Objects} - {None}) == len(data.elements)
            and found is not None
            and found["worst"] <= limit
        )

        if found is None:
            say("  FAILED")
            return False

        # The check has to notice elements that are off.
        move = Transform.Translation(0.003 * scale, -0.002 * scale, 0.004 * scale)
        # Small enough at the far ends to stay within NEAR_M.
        larger = 0.005 / found["reach"]
        enlarge = Transform.Scale(found["center"] * scale, 1.0 + larger)
        for title, change in (
            ("  moved by 3 -2 4 mm on purpose", move),
            ("  enlarged by {0:.2f} mm per 100 m on purpose".format(100000.0 * larger), enlarge),
        ):
            off = []
            for brep, axis in breps:
                brep = brep.DuplicateBrep()
                brep.Transform(change)
                off.append((brep, axis))
            r = compare(near, off, scale)
            show(say, title, r)
            if change is move:
                noticed = [r["shift"][i] - found["shift"][i] - want for i, want in enumerate((-3, 2, -4))]
            else:
                noticed = [(r["scale"] - found["scale"]) * found["reach"] / 100.0 + 5]
            # In mm, at the farthest element.
            good = good and max(abs(v) for v in noticed) < 0.5
        say("  " + ("PASSED" if good else "FAILED"))
        passed = passed and good
        doc.Dispose()
    return passed


def main():
    with open(os.environ["S2P_LOG"], "w", encoding="utf-8") as log:

        def say(text):
            log.write(text + "\n")
            log.flush()

        try:
            say("Rhino {0}, Python {1}".format(Rhino.RhinoApp.Version, sys.version.split()[0]))
            say("all passed" if check(say) else "FAILED")
        except Exception:
            say(traceback.format_exc())
            say("FAILED")
        say("done")


if __name__ == "__main__":
    main()
