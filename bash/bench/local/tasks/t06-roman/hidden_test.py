import os, sys, unittest
sys.path.insert(0, os.environ["WORKDIR"])
import roman


class H(unittest.TestCase):
    def test_known(self):
        for n, s in [(1, "I"), (4, "IV"), (9, "IX"), (14, "XIV"), (40, "XL"), (90, "XC"), (400, "CD"), (900, "CM"),
                     (1994, "MCMXCIV"), (2026, "MMXXVI"), (3888, "MMMDCCCLXXXVIII"), (3999, "MMMCMXCIX")]:
            self.assertEqual(roman.to_roman(n), s)
            self.assertEqual(roman.from_roman(s), n)

    def test_roundtrip(self):
        for n in range(1, 4000):
            self.assertEqual(roman.from_roman(roman.to_roman(n)), n)

    def test_to_errors(self):
        for bad in (0, -1, 4000, 10 ** 6):
            with self.assertRaises(ValueError):
                roman.to_roman(bad)
        for bad in (1.0, "5", None, True, [1]):
            with self.assertRaises(TypeError):
                roman.to_roman(bad)

    def test_from_errors(self):
        for bad in ("", "iv", "IIII", "VX", "IC", "MMMM", "IIX", "XM", "VV", "IXI", "CMC", "A", "XIXI", " X"):
            with self.assertRaises(ValueError, msg=bad):
                roman.from_roman(bad)
        for bad in (5, None, b"X"):
            with self.assertRaises(TypeError):
                roman.from_roman(bad)
