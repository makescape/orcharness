"""Amounts written as text."""


def to_amount(text):
    """Parse "12.34" into a number of euros."""
    text = text.strip()
    if not text:
        raise ValueError("empty amount")
    return float(text)
