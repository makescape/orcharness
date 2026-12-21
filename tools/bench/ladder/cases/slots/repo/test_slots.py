import unittest
from slots import free_slots


class SlotsTest(unittest.TestCase):
    def test_two_people(self):
        busy = {"ann": [("10:00", "11:00")], "bob": [("13:00", "14:00")]}
        self.assertEqual(free_slots(busy), [("09:00", "10:00"), ("11:00", "13:00"), ("14:00", "18:00")])

    def test_minimum(self):
        busy = {"ann": [("09:20", "17:00")]}
        self.assertEqual(free_slots(busy), [("17:00", "18:00")])


if __name__ == "__main__":
    unittest.main()
