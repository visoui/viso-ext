#!/usr/bin/env python3
"""Set one version on every crate of this repository.

    ./bump-version.py            asks for the version
    ./bump-version.py 0.2        "0.2" means 0.2.0
    ./bump-version.py 0.2 -n     shows what would change, writes nothing

Every `[package]` and `[workspace.package]` version in this repository
becomes the new one, except under vendor/, which keeps its own. Every
requirement on these crates follows, in this repository and in the
sibling checkout (viso beside viso-ext): `{ path = ..., version = ... }`
entries, plain `name = "x.y"` ones, dotted `[dependencies.name]` tables,
`package = ` renames, and the `toml` snippets of README files. A
requirement keeps its operator and its precision: "0.1" becomes "0.2",
"=0.1.0" becomes "=0.2.0". Then each Cargo.lock of both checkouts is
refreshed, so none still records the old versions.
"""

import os
import re
import subprocess
import sys
from pathlib import Path

SIBLINGS = ("viso", "viso-ext")
SKIP_DIRS = {"target", "vendor", "node_modules"}
DEP_TABLES = {
    "dependencies",
    "dev-dependencies",
    "build-dependencies",
    "dev_dependencies",
    "build_dependencies",
}
SEMVER = re.compile(r"^(\d+)(?:\.(\d+))?(?:\.(\d+))?(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$")
HEADER = re.compile(r"^\s*\[\[?(.+?)\]\]?\s*(#.*)?$")
KEY = re.compile(r'^(\s*)("?)([A-Za-z0-9_.\-]+)\2\s*=\s*(.*)$')
VERSION_FIELD = re.compile(r'(?<![\w-])(version\s*=\s*")([^"]*)(")')
PACKAGE_FIELD = re.compile(r'(?<![\w-])package\s*=\s*"([^"]+)"')
STRING_VALUE = re.compile(r'^(")([^"]*)(")')
REQUIREMENT = re.compile(r"^(\s*(?:\^|~|=|>=|<=|>|<)?\s*)(\d[0-9A-Za-z.+-]*)\s*$")


def normalize(text):
    m = SEMVER.match(text.strip())
    if not m:
        return None
    major, minor, patch, pre, build = m.groups()
    return f"{major}.{minor or 0}.{patch or 0}{pre or ''}{build or ''}"


def manifests(root):
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(
            d for d in dirnames if d not in SKIP_DIRS and not d.startswith(".")
        )
        for name in filenames:
            if name in ("Cargo.toml", "README.md", "Cargo.lock"):
                yield Path(dirpath) / name


def split_keys(header):
    keys, cur, quote = [], "", None
    for ch in header.strip():
        if quote:
            if ch == quote:
                quote = None
            else:
                cur += ch
        elif ch in "\"'":
            quote = ch
        elif ch == ".":
            keys.append(cur.strip())
            cur = ""
        else:
            cur += ch
    keys.append(cur.strip())
    return keys


def is_dep_table(keys):
    if not keys or keys[-1] not in DEP_TABLES:
        return False
    return len(keys) == 1 or keys[0] == "workspace" or (keys[0] == "target" and len(keys) == 3)


def is_dotted_dep(keys):
    return len(keys) >= 2 and is_dep_table(keys[:-1])


def package_names(root):
    names = set()
    for path in manifests(root):
        if path.name != "Cargo.toml":
            continue
        section = None
        for line in path.read_text(encoding="utf-8").splitlines():
            h = HEADER.match(line)
            if h:
                section = split_keys(h.group(1))
                continue
            if section == ["package"]:
                m = re.match(r'^\s*name\s*=\s*"([^"]+)"', line)
                if m:
                    names.add(m.group(1))
    return names


def requirement(old, new):
    """`old` with its version replaced by `new`, keeping operator and precision."""
    m = REQUIREMENT.match(old)
    if not m:
        return None
    op, ver = m.groups()
    precision = ver.split("-")[0].split("+")[0].count(".") + 1
    if precision < 3 and "-" not in new and "+" not in new:
        new = ".".join(new.split(".")[:precision])
    return op + new


class Bump:
    def __init__(self, own, version, warnings):
        self.own = own
        self.version = version
        self.warnings = warnings

    def requirement_in(self, text, field, where):
        """Replaces the version inside `text` that `field` matches."""
        m = field.search(text)
        if not m:
            return text
        new = requirement(m.group(2), self.version)
        if new is None:
            self.warnings.append(f"{where}: left `{m.group(2)}` alone, not a plain requirement")
            return text
        return text[: m.start(2)] + new + text[m.end(2) :]

    def manifest(self, lines, where, own_packages):
        """Rewrites a Cargo.toml (or a README toml snippet), line by line."""
        out = list(lines)
        section = None
        dotted_start = None

        def finish_dotted(end):
            # A dotted `[dependencies.name]` table: its `package` may follow
            # its `version`, so the table is read whole first.
            if dotted_start is None:
                return
            name = dotted_name
            for i in range(dotted_start, end):
                p = PACKAGE_FIELD.search(out[i])
                if p:
                    name = p.group(1)
            if name not in self.own:
                return
            for i in range(dotted_start, end):
                if re.match(r"^\s*version\s*=", out[i]):
                    out[i] = self.requirement_in(out[i], VERSION_FIELD, f"{where}:{i + 1}")

        dotted_name = None
        for i, line in enumerate(lines):
            h = HEADER.match(line)
            if h and not line.lstrip().startswith("#"):
                finish_dotted(i)
                dotted_start = None
                section = split_keys(h.group(1))
                if is_dotted_dep(section):
                    dotted_start, dotted_name = i + 1, section[-1]
                continue
            if line.lstrip().startswith("#") or section is None:
                continue
            if own_packages and section in (["package"], ["workspace", "package"]):
                if re.match(r'^\s*version\s*=\s*"', line):
                    m = VERSION_FIELD.search(line)
                    out[i] = line[: m.start(2)] + self.version + line[m.end(2) :]
                continue
            if not is_dep_table(section):
                continue
            k = KEY.match(line)
            if not k:
                continue
            key, value = k.group(3), k.group(4)
            if "." in key:
                continue
            if value.startswith("{"):
                p = PACKAGE_FIELD.search(value)
                if (p.group(1) if p else key) in self.own:
                    out[i] = self.requirement_in(line, VERSION_FIELD, f"{where}:{i + 1}")
            elif value.startswith('"') and key in self.own:
                start = len(line) - len(value)
                fixed = self.requirement_in(value, STRING_VALUE, f"{where}:{i + 1}")
                out[i] = line[:start] + fixed
        finish_dotted(len(lines))
        return out

    def readme(self, lines, where):
        """Rewrites the dependency lines of each ```toml fence."""
        out, fence = list(lines), None
        for i, line in enumerate(lines):
            stripped = line.strip()
            if fence is None:
                if stripped.startswith("```") and "toml" in stripped:
                    fence = i + 1
            elif stripped.startswith("```"):
                block = self.manifest(
                    ["[dependencies]"] + lines[fence:i], where, own_packages=False
                )
                out[fence:i] = block[1:]
                fence = None
        return out


def find_roots():
    root = Path(__file__).resolve().parent
    roots = [root]
    for name in SIBLINGS:
        other = root.parent / name
        if other != root and (other / "Cargo.toml").is_file():
            roots.append(other)
    return root, roots


def current_versions(root):
    seen = {}
    for path in manifests(root):
        if path.name != "Cargo.toml":
            continue
        section = None
        for line in path.read_text(encoding="utf-8").splitlines():
            h = HEADER.match(line)
            if h:
                section = split_keys(h.group(1))
            elif section in (["package"], ["workspace", "package"]):
                m = re.match(r'^\s*version\s*=\s*"([^"]+)"', line)
                if m:
                    seen[m.group(1)] = seen.get(m.group(1), 0) + 1
    return seen


def refresh_lock(lock):
    base = ["cargo", "update", "--workspace", "--quiet"]
    for args in (base + ["--offline"], base):
        r = subprocess.run(args, cwd=lock.parent, capture_output=True, text=True)
        if r.returncode == 0:
            return None
        error = (r.stderr.strip().splitlines() or ["failed"])[-1]
    return error


def main():
    args = [a for a in sys.argv[1:] if a not in ("-n", "--dry-run")]
    dry = len(args) != len(sys.argv) - 1
    root, roots = find_roots()

    if args:
        given = args[0]
    else:
        found = current_versions(root)
        shown = ", ".join(f"{v} ({n})" for v, n in sorted(found.items()))
        print(f"{root.name}: {shown}")
        given = input("New version: ")
    version = normalize(given)
    if version is None:
        sys.exit(f"not a version: {given!r}")

    own = package_names(root)
    warnings = []
    bump = Bump(own, version, warnings)
    changed = []
    for base in roots:
        for path in manifests(base):
            if path.name == "Cargo.lock":
                continue
            # Bytes in and out, so each file keeps its own line endings.
            lines = path.read_bytes().decode("utf-8").split("\n")
            where = path.relative_to(root.parent)
            if path.name == "Cargo.toml":
                new = bump.manifest(lines, where, own_packages=base == root)
            else:
                new = bump.readme(lines, where)
            if new != lines:
                changed.append(where)
                if not dry:
                    path.write_bytes("\n".join(new).encode("utf-8"))

    for w in warnings:
        print(f"warning: {w}")
    verb = "would change" if dry else "changed"
    print(f"{root.name} -> {version}: {verb} {len(changed)} files")
    for where in changed:
        print(f"  {where}")
    if dry or not changed:
        return

    failed = []
    for base in roots:
        for lock in manifests(base):
            if lock.name != "Cargo.lock":
                continue
            error = refresh_lock(lock)
            if error:
                failed.append(f"{lock.relative_to(root.parent)}: {error}")
    if failed:
        print("Cargo.lock not refreshed:")
        for f in failed:
            print(f"  {f}")
        sys.exit(1)
    print("Cargo.lock refreshed")


if __name__ == "__main__":
    main()
