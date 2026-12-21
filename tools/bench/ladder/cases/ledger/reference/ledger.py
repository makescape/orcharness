import re

AMOUNT = re.compile(r"-?(\d+)(?:\.(\d+))?")


def _units(total, exponent):
    if not isinstance(total, str):
        raise ValueError("total must be a decimal string")
    match = AMOUNT.fullmatch(total)
    if not match:
        raise ValueError(f"not a decimal amount: {total!r}")
    whole, fraction = match.group(1), match.group(2) or ""
    if len(fraction) > exponent:
        raise ValueError(f"{total!r} has more than {exponent} decimal places")
    units = int(whole) * 10**exponent + int(fraction.ljust(exponent, "0") or "0")
    return -units if total.startswith("-") else units


def _format(units, exponent):
    sign = "-" if units < 0 else ""
    units = abs(units)
    if exponent == 0:
        return f"{sign}{units}"
    whole, fraction = divmod(units, 10**exponent)
    return f"{sign}{whole}.{fraction:0{exponent}d}"


def split(total, weights, exponent=2):
    if not isinstance(exponent, int) or isinstance(exponent, bool) or not 0 <= exponent <= 4:
        raise ValueError("exponent must be an int from 0 to 4")
    if not isinstance(weights, dict) or not weights:
        raise ValueError("weights must be a non-empty dict")
    for name, weight in weights.items():
        if not isinstance(name, str) or not name:
            raise ValueError("names must be non-empty strings")
        if not isinstance(weight, int) or isinstance(weight, bool) or weight < 0:
            raise ValueError(f"weight of {name!r} must be an int >= 0")
    whole = sum(weights.values())
    if whole == 0:
        raise ValueError("at least one weight must be positive")
    units = _units(total, exponent)
    magnitude = abs(units)
    shares = {name: magnitude * weight // whole for name, weight in weights.items()}
    left = magnitude - sum(shares.values())
    order = sorted(weights, key=lambda name: (-(magnitude * weights[name] % whole), -weights[name], name))
    for name in order[:left]:
        shares[name] += 1
    sign = -1 if units < 0 else 1
    return {name: _format(sign * share, exponent) for name, share in shares.items()}
