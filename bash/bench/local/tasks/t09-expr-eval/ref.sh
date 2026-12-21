#!/usr/bin/env bash
cat > "$1/calc.py" <<'PY'
import re
import sys

_TOK = re.compile(r"\s*(?:(\d+\.\d*|\.\d+|\d+)|(\*\*|//|[-+*/%()]))")


def _tokens(s):
    pos, out = 0, []
    s = s.rstrip()
    while pos < len(s):
        m = _TOK.match(s, pos)
        if not m:
            raise ValueError("bad character at %d" % pos)
        if m.group(1) is not None:
            t = m.group(1)
            out.append(("n", float(t) if "." in t else int(t)))
        else:
            out.append(("o", m.group(2)))
        pos = m.end()
    return out


def evaluate(expr):
    toks = _tokens(expr)
    i = 0

    def peek():
        return toks[i] if i < len(toks) else (None, None)

    def expr_():
        nonlocal i
        v = term()
        while peek() in (("o", "+"), ("o", "-")):
            op = toks[i][1]; i += 1
            r = term()
            v = v + r if op == "+" else v - r
        return v

    def term():
        nonlocal i
        v = unary()
        while peek()[0] == "o" and peek()[1] in ("*", "/", "//", "%"):
            op = toks[i][1]; i += 1
            r = unary()
            v = v * r if op == "*" else v / r if op == "/" else v // r if op == "//" else v % r
        return v

    def unary():
        nonlocal i
        if peek() in (("o", "+"), ("o", "-")):
            op = toks[i][1]; i += 1
            v = unary()
            return -v if op == "-" else v
        return power()

    def power():
        nonlocal i
        b = atom()
        if peek() == ("o", "**"):
            i += 1
            e = unary()
            return b ** e
        return b

    def atom():
        nonlocal i
        k, v = peek()
        if k == "n":
            i += 1
            return v
        if (k, v) == ("o", "("):
            i += 1
            r = expr_()
            if peek() != ("o", ")"):
                raise ValueError("expected )")
            i += 1
            return r
        raise ValueError("unexpected token")

    if not toks:
        raise ValueError("empty")
    r = expr_()
    if i != len(toks):
        raise ValueError("trailing tokens")
    return r


def main():
    try:
        r = evaluate(sys.argv[1] if len(sys.argv) > 1 else "")
    except (ValueError, ZeroDivisionError) as e:
        print("error: %s" % e, file=sys.stderr)
        sys.exit(2)
    print(r)


if __name__ == "__main__":
    main()
PY
