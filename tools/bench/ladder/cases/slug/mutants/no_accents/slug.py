import re


def slugify(text):
    if not isinstance(text, str):
        raise TypeError("text must be a str")
    slug = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    return slug or "n-a"
