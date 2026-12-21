from fractions import Fraction


class CalcError(Exception):
    def __init__(self, message, position):
        super().__init__(f"{message} at {position}")
        self.position = position


class ParseError(CalcError):
    pass


class EvalError(CalcError):
    pass


def evaluate(expr, variables=None):
    raise NotImplementedError
