import unittest

from validator import validate

GOOD = {"id": "SHP-000001", "weight_kg": 2.5, "service": "standard", "country": "FR", "declared_value": 1500,
        "dimensions_cm": [30, 20, 10], "postcode": "75011", "created": "2024-03-01"}


class ValidatorTest(unittest.TestCase):
    def test_good_record(self):
        self.assertEqual(validate(dict(GOOD)), [])

    def test_bad_id(self):
        self.assertEqual(validate({**GOOD, "id": "SHP-1"}), ["R1"])


if __name__ == "__main__":
    unittest.main()
