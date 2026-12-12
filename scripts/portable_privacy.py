import re


PRIVATE_HOST = re.compile(
    r"(?<![\w-])(?:mac-?(?:book|mini)|win-(?:desktop|wsl))(?:-[\w-]+)?(?![\w-])"
    r"|\b[\w.-]+\.(?:ts\.net|local)\b",
    re.IGNORECASE,
)
