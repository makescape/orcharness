import unittest
import limits


class LimitsTest(unittest.TestCase):
    def test_limits_are_positive(self):
        values = [value for name, value in vars(limits).items() if name.isupper()]
        self.assertTrue(values and all(value > 0 for value in values))


if __name__ == "__main__":
    unittest.main()
