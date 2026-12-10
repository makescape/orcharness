"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from slots import free_slots


class HiddenSlotsTest(unittest.TestCase):
    def test_overlap_containment_and_order(self):
        busy = {"ann": [("14:00", "15:00"), ("09:30", "12:00")], "bob": [("10:00", "11:00"), ("11:30", "13:00")]}
        self.assertEqual(free_slots(busy), [("09:00", "09:30"), ("13:00", "14:00"), ("15:00", "18:00")])

    def test_contained_interval_does_not_shrink_block(self):
        busy = {"ann": [("10:00", "16:00")], "bob": [("11:00", "12:00")]}
        self.assertEqual(free_slots(busy, minimum=60), [("09:00", "10:00"), ("16:00", "18:00")])

    def test_touching_blocks_merge(self):
        busy = {"ann": [("10:00", "11:00")], "bob": [("11:00", "12:00")]}
        self.assertEqual(free_slots(busy, minimum=1), [("09:00", "10:00"), ("12:00", "18:00")])

    def test_buffer_stays_inside_day(self):
        busy = {"ann": [("09:10", "10:00")], "bob": [("17:40", "18:30")]}
        self.assertEqual(free_slots(busy, buffer=15, minimum=30), [("10:15", "17:25")])
        self.assertEqual(free_slots({"ann": [("07:00", "08:50")]}, buffer=15), [("09:05", "18:00")])
        self.assertEqual(free_slots({}, buffer=15), [("09:00", "18:00")])
        self.assertEqual(free_slots({"ann": []}, buffer=60, minimum=540), [("09:00", "18:00")])
        self.assertEqual(free_slots({"ann": [("10:00", "10:30")]}, buffer=15, minimum=45),
                         [("09:00", "09:45"), ("10:45", "18:00")])

    def test_minimum_is_inclusive(self):
        self.assertEqual(free_slots({"ann": [("09:30", "17:30")]}, minimum=30), [("09:00", "09:30"), ("17:30", "18:00")])

    def test_midnight_and_empty(self):
        self.assertEqual(free_slots({}, day=("22:00", "24:00")), [("22:00", "24:00")])
        self.assertEqual(free_slots({"ann": []}, day=("00:00", "24:00"), minimum=1440), [("00:00", "24:00")])
        self.assertEqual(free_slots({"ann": [("23:00", "24:00")]}, day=("20:00", "24:00")), [("20:00", "23:00")])

    def test_invalid(self):
        bad = [
            ({"a": [("10:00", "10:00")]}, {}), ({"a": [("11:00", "10:00")]}, {}), ({"a": [("9:00", "10:00")]}, {}),
            ({"a": [("24:00", "24:00")]}, {}), ({"a": [("10:00", "24:01")]}, {}), ({"a": [("10:60", "11:00")]}, {}),
            ({"a": [("10:00",)]}, {}), ({}, {"day": ("24:00", "24:00")}), ({}, {"day": ("18:00", "09:00")}),
            ({}, {"minimum": 0}), ({}, {"minimum": True}), ({}, {"buffer": -1}), ({}, {"buffer": 1.5}),
        ]
        for busy, kwargs in bad:
            with self.subTest(busy=busy, kwargs=kwargs), self.assertRaises(ValueError):
                free_slots(busy, **kwargs)
