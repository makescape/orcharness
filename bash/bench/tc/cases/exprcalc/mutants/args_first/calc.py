from fractions import Fraction
import re


class CalcError(Exception):
    def __init__(self, message, position):
        super().__init__(f"{message} at {position}")
        self.position = position


class ParseError(CalcError):
    pass


class EvalError(CalcError):
    pass


TOKEN = re.compile(r"(?P<number>\d+(?:\.\d+)?)|(?P<name>[A-Za-z_][A-Za-z0-9_]*)|(?P<op>[-+*/^(),])")


def _tokens(expr):
    tokens, index = [], 0
    while index < len(expr):
        if expr[index] in " \t":
            index += 1
            continue
        match = TOKEN.match(expr, index)
        if not match:
            # Not raised here: an earlier token may already end the expression badly, and that position comes first.
            tokens.append(("bad", expr[index], index))
            return tokens
        kind = match.lastgroup
        tokens.append((kind, match.group(), index))
        index = match.end()
    tokens.append(("end", "", len(expr)))
    return tokens


class _Parser:
    def __init__(self, tokens):
        self.tokens, self.at = tokens, 0

    def peek(self):
        return self.tokens[self.at]

    def take(self, value=None):
        token = self.tokens[self.at]
        if value is not None and token[1] != value:
            raise ParseError(f"expected {value!r}", token[2])
        self.at += 1
        return token

    def expression(self):
        node = self.term()
        while self.peek()[1] in ("+", "-") and self.peek()[0] == "op":
            op = self.take()
            node = ("bin", op[1], op[2], node, self.term())
        return node

    def term(self):
        node = self.unary()
        while self.peek()[1] in ("*", "/") and self.peek()[0] == "op":
            op = self.take()
            node = ("bin", op[1], op[2], node, self.unary())
        return node

    def unary(self):
        token = self.peek()
        if token[0] == "op" and token[1] in ("+", "-"):
            self.take()
            return ("neg", self.unary()) if token[1] == "-" else self.unary()
        return self.power()

    def power(self):
        base = self.atom()
        token = self.peek()
        if token[0] == "op" and token[1] == "^":
            self.take()
            return ("pow", token[2], base, self.unary())
        return base

    def atom(self):
        kind, value, position = self.peek()
        if kind == "number":
            self.take()
            return ("num", Fraction(value))
        if kind == "name":
            self.take()
            if self.peek()[1] == "(" and self.peek()[0] == "op":
                self.take()
                args = [self.expression()]
                while self.peek()[1] == ",":
                    self.take()
                    args.append(self.expression())
                self.take(")")
                return ("call", value, position, args)
            return ("var", value, position)
        if kind == "op" and value == "(":
            self.take()
            node = self.expression()
            self.take(")")
            return node
        raise ParseError("expected a value", position)


FUNCTIONS = {"abs": (1, 1, lambda args: abs(args[0])), "min": (1, None, min), "max": (1, None, max)}


def _compute(node, variables):
    kind = node[0]
    if kind == "num":
        return node[1]
    if kind == "var":
        if node[1] not in variables:
            raise EvalError(f"unknown variable {node[1]!r}", node[2])
        return Fraction(variables[node[1]])
    if kind == "neg":
        return -_compute(node[1], variables)
    if kind == "call":
        _, name, position, args = node
        values = [_compute(arg, variables) for arg in args]
        if name not in FUNCTIONS:
            raise EvalError(f"unknown function {name!r}", position)
        low, high, function = FUNCTIONS[name]
        if len(args) < low or (high is not None and len(args) > high):
            raise EvalError(f"wrong number of arguments for {name}", position)
        return function([_compute(arg, variables) for arg in args])
    if kind == "pow":
        _, position, base_node, exponent_node = node
        base, exponent = _compute(base_node, variables), _compute(exponent_node, variables)
        if exponent.denominator != 1 or (base == 0 and exponent < 0):
            raise EvalError("invalid power", position)
        return base ** int(exponent)
    _, op, position, left_node, right_node = node
    left, right = _compute(left_node, variables), _compute(right_node, variables)
    if op == "+":
        return left + right
    if op == "-":
        return left - right
    if op == "*":
        return left * right
    if right == 0:
        raise EvalError("division by zero", position)
    return left / right


def evaluate(expr, variables=None):
    variables = {} if variables is None else variables
    if not isinstance(variables, dict):
        raise ValueError("variables must be a dict")
    for name, value in variables.items():
        if isinstance(value, bool) or not isinstance(value, (int, Fraction)):
            raise ValueError(f"variable {name!r} must be an int or a Fraction")
    if not isinstance(expr, str):
        raise ParseError("expected a string", 0)
    parser = _Parser(_tokens(expr))
    tree = parser.expression()
    if parser.peek()[0] != "end":
        raise ParseError("unexpected token", parser.peek()[2])
    return _compute(tree, variables)
