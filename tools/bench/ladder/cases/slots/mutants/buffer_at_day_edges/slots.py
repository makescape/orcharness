import re

TIME = re.compile(r"(\d\d):(\d\d)")


def _minutes(text, end=False):
    match = TIME.fullmatch(text) if isinstance(text, str) else None
    if not match:
        raise ValueError(f"not an HH:MM time: {text!r}")
    hours, minutes = int(match.group(1)), int(match.group(2))
    if (hours, minutes) == (24, 0) and end:
        return 1440
    if hours > 23 or minutes > 59:
        raise ValueError(f"not an HH:MM time: {text!r}")
    return hours * 60 + minutes


def _interval(pair):
    if not isinstance(pair, (tuple, list)) or len(pair) != 2:
        raise ValueError(f"not a (start, end) pair: {pair!r}")
    start, end = _minutes(pair[0]), _minutes(pair[1], end=True)
    if start >= end:
        raise ValueError(f"empty or reversed interval: {pair!r}")
    return start, end


def _text(minutes):
    return f"{minutes // 60:02d}:{minutes % 60:02d}"


def _count(value, low, name):
    if not isinstance(value, int) or isinstance(value, bool) or value < low:
        raise ValueError(f"{name} must be an int >= {low}")


def free_slots(busy, day=("09:00", "18:00"), minimum=30, buffer=0):
    _count(minimum, 1, "minimum")
    _count(buffer, 0, "buffer")
    day_start, day_end = _interval(day)
    day_start, day_end = day_start + buffer, day_end - buffer
    if not isinstance(busy, dict):
        raise ValueError("busy must map attendees to intervals")
    blocks = []
    for intervals in busy.values():
        for pair in intervals:
            start, end = _interval(pair)
            blocks.append((max(day_start, start - buffer), min(day_end, end + buffer)))
    blocks = sorted(b for b in blocks if b[0] < b[1])
    slots, cursor = [], day_start
    for start, end in blocks:
        if start > cursor and start - cursor >= minimum:
            slots.append((cursor, start))
        cursor = max(cursor, end)
    if day_end - cursor >= minimum:
        slots.append((cursor, day_end))
    return [(_text(s), _text(e)) for s, e in slots]
