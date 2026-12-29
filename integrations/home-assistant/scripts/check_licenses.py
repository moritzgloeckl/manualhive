"""License check of the integration's Python test and lint dependencies.

The integration itself has no requirements (manifest.json: []), and nothing
installed here is shipped with Manual Hive: these packages only run the
tests in CI. Home Assistant itself is Apache-2.0.

Allowed: Apache-2.0, MIT, BSD-style (BSD, ISC, 0BSD) and PSF. For "A OR B"
one allowed choice is enough; for "A AND B" both must be allowed; a package
that lists several classifiers passes when one of them does. The
exceptions below are Home Assistant's own dependencies that its test
harness (pytest-homeassistant-custom-component) installs; each is listed
with its license so a new one fails the check until it is reviewed.

Run with the test virtualenv's Python: ``python scripts/check_licenses.py``.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys

ALLOWED = re.compile(
    r"^(MIT|MIT-CMU|The MIT License|Apache|Apache-2|BSD|0BSD|ISC|PSF|"
    r"Python Software Foundation)",
    re.IGNORECASE,
)

#: Reviewed exceptions: package -> (license as reported, why it is fine here).
EXCEPTIONS: dict[str, tuple[str, str]] = {
    "certifi": ("MPL-2.0", "Home Assistant dependency (CA bundle); MPL-2.0 is file-level"),
    "orjson": ("MPL-2.0 AND (Apache-2.0 OR MIT)", "Home Assistant dependency"),
    "tqdm": ("MPL-2.0 AND MIT", "test-harness dependency"),
    "regex": ("Apache-2.0 AND CNRI-Python", "CNRI-Python is a PSF-style permissive license"),
    "PyGithub": ("LGPL-3.0", "Home Assistant dependency; test-only, never shipped"),
    "icmplib": ("LGPL-3.0", "Home Assistant dependency; test-only, never shipped"),
    "zeroconf": ("LGPL-2.1-or-later", "Home Assistant dependency; test-only, never shipped"),
    "PyRIC": ("GPL-3.0", "Home Assistant dependency; test-only, never shipped"),
    "hass-nabucasa": ("GPL-3.0-only", "Home Assistant Cloud client; test-only, never shipped"),
    "snitun": ("GPL-3.0", "Home Assistant Cloud dependency; test-only, never shipped"),
    "text-unidecode": ("Artistic-1.0 OR GPL-2.0-or-later", "test-only, never shipped"),
}


def _split(expression: str, op: str) -> list[str]:
    """Splits at `op` outside parentheses."""
    parts, depth, start, i = [], 0, 0, 0
    while i < len(expression):
        c = expression[i]
        depth += c == "("
        depth -= c == ")"
        if depth == 0 and expression.startswith(op, i):
            parts.append(expression[start:i])
            i += len(op)
            start = i
            continue
        i += 1
    parts.append(expression[start:])
    return parts


def _unwrap(expression: str) -> str:
    """Drops parentheses around the whole expression."""
    e = expression.strip()
    while e.startswith("(") and e.endswith(")"):
        depth = 0
        for c in e[1:-1]:
            depth += c == "("
            depth -= c == ")"
            if depth < 0:
                return e
        e = e[1:-1].strip()
    return e


def allowed(expression: str) -> bool:
    """Whether an SPDX-like expression is allowed (AND binds tighter than OR)."""
    expression = _unwrap(expression)
    if len(ors := _split(expression, " OR ")) > 1:
        return any(allowed(p) for p in ors)
    if len(ands := _split(expression, " AND ")) > 1:
        return all(allowed(p) for p in ands)
    return bool(ALLOWED.match(expression))


def license_ok(reported: str) -> bool:
    """A package passes when one of its classifier entries is allowed."""
    first_line = reported.splitlines()[0] if reported else ""
    return any(allowed(part) for part in first_line.split(";") if part.strip())


def main() -> int:
    out = subprocess.run(
        [sys.executable, "-m", "piplicenses", "--format=json"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    packages = json.loads(out)
    bad: list[str] = []
    used_exceptions: set[str] = set()
    for p in packages:
        name, reported = p["Name"], p["License"]
        if license_ok(reported):
            continue
        if name in EXCEPTIONS:
            used_exceptions.add(name)
            continue
        bad.append(f"{name} {p['Version']}: {reported.splitlines()[0][:100]}")
    print(f"{len(packages)} packages checked; {len(used_exceptions)} reviewed exceptions used")
    for name in sorted(used_exceptions):
        lic, why = EXCEPTIONS[name]
        print(f"  exception: {name} ({lic}): {why}")
    if bad:
        print("Not allowed (Apache-2.0, MIT, BSD-style or PSF only):", file=sys.stderr)
        for line in bad:
            print(f"  {line}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
