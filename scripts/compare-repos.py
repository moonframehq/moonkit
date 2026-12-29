"""Compare committed files in two or more repositories. Print JSON to stdout."""

import argparse
import json
import re
import subprocess
from collections import defaultdict
from pathlib import Path

SOURCE = set("""
    c cc cpp cs css go h hpp html java js jsx kt kts lua luau m mm mjs
    ps1 py rb rs sh sql swift ts tsx zsh
""".split())
SKIP = {"third_party", "vendor", "node_modules"}
WIDTH = 8
MIN_BYTES = 160


def git(root, *args):
    return subprocess.check_output(["git", "-C", root, *args])


def source(path):
    file = Path(path)
    return file.suffix[1:] in SOURCE and not SKIP.intersection(file.parts)


def blobs(root, commit):
    for row in git(root, "ls-tree", "-rz", commit).split(b"\0"):
        if not row:
            continue
        info, path = row.split(b"\t", 1)
        mode, kind, oid = info.split()
        if kind == b"blob" and mode.startswith(b"100"):
            yield path.decode(), oid.decode()


def read_files(root, files):
    with subprocess.Popen(
        ["git", "-C", root, "cat-file", "--batch"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    ) as proc:
        for path, oid in files:
            proc.stdin.write(oid.encode() + b"\n")
            proc.stdin.flush()
            name, kind, size = proc.stdout.readline().split()
            if name.decode() != oid or kind != b"blob":
                raise ValueError(path)
            data = proc.stdout.read(int(size))
            if proc.stdout.read(1) != b"\n":
                raise ValueError(path)
            yield path, data
        proc.stdin.close()
        if proc.wait():
            raise RuntimeError(root)


def lines_of(data):
    for number, raw in enumerate(data.splitlines(), 1):
        line = raw.strip()
        if line.startswith((b"//", b"#", b"--", b"/*", b"* ")):
            continue
        if re.search(rb"[A-Za-z0-9]", line):
            yield number, line


def matching_blocks(index, docs, current):
    """Extend qualifying eight-line matches to both ends on each alignment."""
    root, path, numbers, lines = docs[current]
    ends = {}
    for pos in range(len(lines) - WIDTH + 1):
        window = lines[pos:pos + WIDTH]
        if sum(map(len, window)) < MIN_BYTES:
            continue
        # A single position saves a list allocation for most windows.
        key = hash(window)
        hit = index.get(key)
        here = (current, pos)
        if hit is None:
            index[key] = here
            continue
        if isinstance(hit, tuple):
            hit = [hit]
            index[key] = hit
        for previous, start in hit:
            repo, other, nums, old = docs[previous]
            alignment = (previous, start - pos)
            if repo == root or ends.get(alignment, 0) > pos:
                continue
            # Hashes select candidates only.
            if old[start:start + WIDTH] != window:
                continue
            left, right = 0, WIDTH
            while left < min(pos, start) and old[start-left-1] == lines[pos-left-1]:
                left += 1
            while (start+right < len(old) and pos+right < len(lines)
                   and old[start+right] == lines[pos+right]):
                right += 1
            ends[alignment] = pos + right
            yield dict(
                lines=left + right,
                a=(repo, other, nums[start-left], nums[start+right-1]),
                b=(root, path, numbers[pos-left], numbers[pos+right-1]),
            )
        hit.append(here)


def compare(roots):
    trees = {}
    by_oid = defaultdict(list)
    for root in roots:
        commit = git(root, "rev-parse", "HEAD").decode().strip()
        files = list(blobs(root, commit))
        trees[root.name] = dict(commit=commit, files=len(files), sources=0, lines=0)
        for path, oid in files:
            by_oid[oid].append((root.name, path))

    identical = []
    scan = defaultdict(list)
    for oid, copies in by_oid.items():
        if len({repo for repo, _ in copies}) > 1:
            identical.append(copies)
        for repo, path in copies:
            if source(path):
                scan[repo].append((path, oid))

    index = {}
    docs = []
    blocks = []
    for root in roots:
        stats = trees[root.name]
        for path, data in read_files(root, scan[root.name]):
            rows = list(lines_of(data))
            stats["sources"] += 1
            stats["lines"] += len(rows)
            if len(rows) < WIDTH:
                continue
            numbers, lines = zip(*rows)
            current = len(docs)
            docs.append((root.name, path, numbers, lines))
            blocks.extend(matching_blocks(index, docs, current))

    return dict(trees=trees, identical=identical,
                blocks=sorted(blocks, key=lambda b: -b["lines"]))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("roots", type=Path, nargs="+")
    roots = parser.parse_args().roots
    if len(roots) < 2 or len({p.name for p in roots}) != len(roots):
        parser.error("supply at least two repositories with distinct directory names")
    print(json.dumps(compare(roots), indent=2))
