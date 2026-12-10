"""Errors raised by plankit."""


class PlanError(Exception):
    """Invalid plan: bad input, unknown task, dependency cycle..."""
