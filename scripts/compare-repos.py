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


def blobs(tree):
    for row in tree.split(b"\0"):
        if not row:
            continue
        info, path = row.split(b"\t", 1)
        mode, kind, oid = info.split()
        if kind == b"blob" and mode.startswith(b"100"):
            yield path.decode("utf-8", "surrogateescape"), oid.decode("ascii")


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


def seed_at(lines, pos):
    window = lines[pos:pos + WIDTH]
    return window if sum(map(len, window)) >= MIN_BYTES else None


def starts(lines, ids):
    """Group possible starts by their exact prefix through the first seed."""
    # Walking backwards lets short lines before a seed share a suffix ID.
    # Without them a match could lose its leading lines, or be counted twice.
    prefix = None
    for pos in range(len(lines) - WIDTH, -1, -1):
        key = seed_at(lines, pos)
        if key is None:
            if prefix is None:
                continue
            key = (lines[pos], prefix)
        prefix = ids.setdefault(key, len(ids))
        yield prefix, lines[pos - 1] if pos else None, pos


def chunk_ids(lines, limit):
    """Equal IDs at level k mean equal runs of 2**k lines, byte for byte."""
    levels = [lines]
    width = 1
    while width * 2 <= limit:
        ids = {}
        previous = levels[-1]
        pairs = zip(previous, previous[width:])
        levels.append([ids.setdefault(pair, len(ids)) for pair in pairs])
        width *= 2
    return levels


def common_length(levels, a, b, limit):
    """Extend in logarithmic time even on long periodic files."""
    length = 0
    for k in reversed(range(len(levels))):
        width = 1 << k
        if length + width > limit:
            continue
        chunks = levels[k]
        if chunks[a + length] == chunks[b + length]:
            length += width
    return length


def matching_blocks(first, second):
    repo, other, nums, old = first
    root, path, numbers, lines = second
    ids = {}
    groups = defaultdict(lambda: defaultdict(list))
    for prefix, before, start in starts(old, ids):
        groups[prefix][before].append(start)

    # Only different predecessors can start a maximal match. Skip whole
    # groups of interior positions, even when the same seed repeats.
    levels = chunk_ids(old + lines, min(len(old), len(lines)))
    for prefix, before, pos in starts(lines, ids):
        for previous, offsets in groups.get(prefix, {}).items():
            if before is not None and before == previous:
                continue
            for start in offsets:
                limit = min(len(old) - start, len(lines) - pos)
                length = common_length(levels, start, len(old) + pos, limit)
                yield dict(
                    lines=length,
                    a=(repo, other, nums[start], nums[start + length - 1]),
                    b=(root, path, numbers[pos], numbers[pos + length - 1]),
                )


def compare(roots):
    trees = {}
    by_oid = defaultdict(list)
    for root in roots:
        commit = git(root, "rev-parse", "HEAD").decode().strip()
        files = list(blobs(git(root, "ls-tree", "-rz", commit)))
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

    indexes = []
    docs = []
    blocks = []
    for root in roots:
        index = defaultdict(list)
        stats = trees[root.name]
        for path, data in read_files(root, scan[root.name]):
            rows = list(lines_of(data))
            stats["sources"] += 1
            stats["lines"] += len(rows)
            if len(rows) < WIDTH:
                continue
            numbers, lines = zip(*rows)
            doc = (root.name, path, numbers, lines)
            # Hashes select file pairs only. Each file enters its repository's
            # index once per distinct seed and never queries that index.
            keys = {
                hash(seed) for pos in range(len(lines) - WIDTH + 1)
                if (seed := seed_at(lines, pos)) is not None
            }
            for earlier in indexes:
                candidates = {i for key in keys for i in earlier.get(key, ())}
                for i in sorted(candidates):
                    blocks.extend(matching_blocks(docs[i], doc))
            if root != roots[-1] and keys:
                for key in keys:
                    index[key].append(len(docs))
                docs.append(doc)
        indexes.append(index)

    return dict(trees=trees, identical=identical,
                blocks=sorted(blocks, key=lambda b: -b["lines"]))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("roots", type=Path, nargs="+")
    roots = parser.parse_args().roots
    if len(roots) < 2 or len({p.name for p in roots}) != len(roots):
        parser.error("supply at least two repositories with distinct directory names")
    print(json.dumps(compare(roots), indent=2))
