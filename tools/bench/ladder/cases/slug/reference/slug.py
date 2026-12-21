import re
import unicodedata


def slugify(text):
    if not isinstance(text, str):
        raise TypeError("text must be a str")
    text = text.replace("ß", "ss").replace("ẞ", "ss")
    plain = "".join(c for c in unicodedata.normalize("NFKD", text) if not unicodedata.combining(c))
    slug = re.sub(r"[^a-z0-9]+", "-", plain.lower()).strip("-")
    return slug or "n-a"
