import unittest
from ratelimit import Limiter


class Clock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now


class LimiterTest(unittest.TestCase):
    def test_limit(self):
        clock = Clock()
        limiter = Limiter(2, 10, clock)
        self.assertTrue(limiter.allow("a"))
        self.assertTrue(limiter.allow("a"))
        self.assertFalse(limiter.allow("a"))
        self.assertTrue(limiter.allow("b"))

    def test_window_slides(self):
        clock = Clock()
        limiter = Limiter(1, 10, clock)
        self.assertTrue(limiter.allow("a"))
        clock.now = 20
        self.assertTrue(limiter.allow("a"))


if __name__ == "__main__":
    unittest.main()
