#! python3
# -*- coding: utf-8 -*-
# Author: Tay Othman
# Copyright 2027 Tay Othman
"""Finding the elements of an earlier import again. Needs no Revit."""

import copy
import os
import sys
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, HERE)
import s2p_elements  # noqa: E402
import s2p_update  # noqa: E402
from test_s2p_elements import SAMPLE, room  # noqa: E402


def pipe(name, start, end, kind="pipe", radius=0.03):
    shape = {"type": "cylinder", "start": list(start), "end": list(end), "radius": radius}
    return s2p_elements.Element({"id": name, "class": kind, "level": "L1", "shape": shape}, (0.0, 0.0, 0.0))


def kept(element):
    """As it is found in the project later."""
    return element.id, element.class_id, s2p_update.read_place(s2p_update.place(element))


class Matching(unittest.TestCase):
    def test_new_names_do_not_swap_elements(self):
        a, b = pipe("p1", (0, 0, 3), (5, 0, 3)), pipe("p2", (0, 1, 3), (5, 1, 3))
        # The next search counts them the other way round, and one is reversed.
        new = [pipe("p1", (0, 1, 3.01), (5, 1, 3)), pipe("p2", (5, 0, 3), (0, 0, 3))]
        self.assertEqual(s2p_update.match([kept(a), kept(b)], new), {0: 1, 1: 0})

    def test_a_joined_pipe_keeps_the_one_with_its_name(self):
        old = [pipe("p1", (0, 0, 3), (5, 0, 3)), pipe("p2", (5, 0, 3), (9, 0, 3))]
        new = [pipe("p1", (0, 0, 3), (9, 0, 3))]
        self.assertEqual(s2p_update.match([kept(e) for e in old], new), {0: 0})

    def test_another_class_or_a_far_place_is_another_element(self):
        old = [kept(pipe("p1", (0, 0, 3), (5, 0, 3))), kept(pipe("p2", (0, 4, 3), (5, 4, 3)))]
        new = [pipe("p1", (0, 0, 3), (5, 0, 3), "conduit"), pipe("p2", (0, 9, 3), (5, 9, 3))]
        self.assertEqual(s2p_update.match(old, new), {})
        # Across is not the same as along.
        self.assertEqual(s2p_update.match(old[:1], [pipe("p1", (2.5, -2, 3), (2.5, 2, 3))]), {})

    def test_older_imports_only_have_names(self):
        self.assertEqual(s2p_update.match([("p1", None, None)], [pipe("p1", (0, 0, 3), (5, 0, 3))]), {0: 0})
        self.assertIsNone(s2p_update.read_place(None))

    def test_a_copy_in_the_project_is_not_used_twice(self):
        a = pipe("p1", (0, 0, 3), (5, 0, 3))
        self.assertEqual(s2p_update.match([kept(a), kept(a)], [a]), {0: 0})

    def test_a_large_scan_with_all_new_names_is_quick(self):
        old = [kept(pipe("a%d" % i, (i % 100, i // 100, 3), (i % 100 + 0.9, i // 100, 3))) for i in range(10000)]
        new = [pipe("b%d" % i, (i % 100, i // 100, 3), (i % 100 + 0.9, i // 100, 3)) for i in range(10000)]
        start = time.time()
        self.assertEqual(s2p_update.match(old, new), {i: i for i in range(10000)})
        self.assertLess(time.time() - start, 8.0)


class States(unittest.TestCase):
    def test_only_what_shows_counts(self):
        data = copy.deepcopy(SAMPLE)
        room(data)

        def states(change=None, detailed=False):
            changed = copy.deepcopy(data)
            if change:
                change(changed["elements"])
            read = s2p_elements.ElementsFile(changed, detailed).elements
            return {e.id: s2p_update.state(e, "words") for e in read}

        before = states()
        self.assertEqual(states(), before)
        # Nothing has a detail, so the detailed model is the same.
        self.assertEqual(states(detailed=True), before)

        def wider(elements):
            elements[1]["shape"]["height"] += 0.1

        # The wall has another hole now.
        after = states(wider)
        self.assertEqual({i for i in after if after[i] != before[i]}, {"door-000001", "wall-000001"})


class Choices(unittest.TestCase):
    def test_types_and_levels(self):
        a = pipe("p1", (0, 0, 3), (5, 0, 3))
        self.assertTrue(s2p_update.Choice().takes(a))
        self.assertFalse(s2p_update.Choice(without=["pipe"]).takes(a))
        self.assertFalse(s2p_update.Choice(without_levels=["L1"]).takes(a))

    def test_the_box(self):
        def reaches(box, *ends):
            return s2p_update.Choice(box=box).reaches(pipe("p", *ends))

        middle = (0, 0, 3, 2, 2, 1, 0)
        self.assertTrue(reaches(middle, (-9, 0, 3), (9, 0, 3)))
        self.assertFalse(reaches(middle, (-9, 1.2, 3), (9, 1.2, 3)))
        # Turned by 45 degrees, its corner is there.
        self.assertTrue(reaches(middle[:6] + (45,), (-9, 1.2, 3), (9, 1.2, 3)))
        self.assertFalse(reaches(middle, (2, 0, 3), (9, 0, 3)))
        self.assertFalse(reaches(middle, (0, 0, 4), (0, 0, 9)))
        choice = s2p_update.Choice(box=middle)
        self.assertFalse(choice.reaches_ends(None, False))
        # A slab around the box, whose diagonal passes by it.
        self.assertTrue(choice.reaches_ends(((-9, -1, 2.9), (1, 9, 3)), True))
        with self.assertRaises(ValueError):
            s2p_update.Choice(box=(1, 2, 3))


if __name__ == "__main__":
    unittest.main()
