"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from ratelimit import Limiter


class Clock:
    def __init__(self, now=0.0):
        self.now = now

    def __call__(self):
        return self.now


class HiddenLimiterTest(unittest.TestCase):
    def test_half_open_boundary(self):
        clock = Clock()
        limiter = Limiter(1, 10, clock)
        self.assertTrue(limiter.allow("a"))
        clock.now = 9.999
        self.assertFalse(limiter.allow("a"))
        clock.now = 10
        self.assertTrue(limiter.allow("a"))

    def test_refused_requests_do_not_count(self):
        clock = Clock()
        limiter = Limiter(2, 10, clock)
        self.assertTrue(limiter.allow("a"))
        clock.now = 5
        self.assertTrue(limiter.allow("a"))
        for t in (6, 7, 8, 9):
            clock.now = t
            self.assertFalse(limiter.allow("a"))
        clock.now = 10
        self.assertTrue(limiter.allow("a"))
        self.assertEqual(limiter.remaining("a"), 0)
        clock.now = 15
        self.assertEqual(limiter.remaining("a"), 1)

    def test_retry_after(self):
        clock = Clock()
        limiter = Limiter(2, 10, clock)
        self.assertEqual(limiter.retry_after("a"), 0.0)
        limiter.allow("a")
        clock.now = 4
        limiter.allow("a")
        clock.now = 6
        self.assertAlmostEqual(limiter.retry_after("a"), 4.0)
        clock.now = 10
        self.assertEqual(limiter.retry_after("a"), 0.0)
        self.assertIsInstance(limiter.retry_after("a"), float)
        self.assertEqual(limiter.remaining("b"), 2)

    def test_remaining_records_nothing(self):
        clock = Clock()
        limiter = Limiter(1, 10, clock)
        for _ in range(3):
            self.assertEqual(limiter.remaining("a"), 1)
        self.assertTrue(limiter.allow("a"))

    def test_validation(self):
        for limit, window in ((0, 1), (True, 1), (1.5, 1), (1, 0), (1, -2), (1, True), (1, "5"), (None, 1)):
            with self.subTest(limit=limit, window=window), self.assertRaises(ValueError):
                Limiter(limit, window, Clock())
        Limiter(1, 0.5, Clock())

    def test_clock_backwards_changes_nothing(self):
        clock = Clock(10)
        limiter = Limiter(1, 5, clock)
        self.assertTrue(limiter.allow("a"))
        clock.now = 9
        with self.assertRaises(ValueError):
            limiter.allow("a")
        clock.now = 15
        self.assertTrue(limiter.allow("a"))
