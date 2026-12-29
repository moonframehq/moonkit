"""Run with uv run --no-project --no-config python scripts/test_compare_repos.py."""

import json
import runpy
import unittest
from collections import Counter
from pathlib import Path

scanner = runpy.run_path(str(Path(__file__).with_name("compare-repos.py")))
LONG = b"a" * 20


def matches(left, right):
    def document(name, lines):
        return name, "file.rs", range(1, len(lines) + 1), lines

    return scanner["matching_blocks"](document("a", left), document("b", right))


class ScannerTests(unittest.TestCase):
    def test_git_path_bytes_round_trip_through_json(self):
        paths = [b"\xff.txt", b"dir/\xfe.rs", b"normal.rs"]
        tree = b"".join(b"100644 blob " + b"0" * 40 + b"\t" + p + b"\0" for p in paths)
        names = [name for name, _ in scanner["blobs"](tree)]
        decoded = json.loads(json.dumps(names))
        self.assertEqual([p.encode("utf-8", "surrogateescape") for p in decoded], paths)
        self.assertEqual(list(map(scanner["source"], decoded)), [False, True, True])

    def test_repeated_lines_keep_every_maximal_alignment_once(self):
        lines = (LONG,) * 100_000
        lengths = Counter(block["lines"] for block in matches(lines, lines))
        expected = Counter({n: 2 for n in range(8, len(lines))})
        expected[len(lines)] = 1
        self.assertEqual(lengths, expected)

    def test_separate_seeds_extend_across_short_lines_once(self):
        shared = (b"x",) * 10 + (LONG,) * 8 + (b"y",) * 12 + (b"b" * 20,) * 8
        left = (b"left",) + shared + (b"end",)
        right = (b"right",) + shared + (b"stop",)
        self.assertEqual(list(matches(left, right)), [
            dict(lines=38, a=("a", "file.rs", 2, 39), b=("b", "file.rs", 2, 39))
        ])

    def test_short_windows_do_not_qualify_even_in_long_matches(self):
        lines = (b"x" * 19,) * 100
        self.assertEqual(list(matches(lines, lines)), [])


if __name__ == "__main__":
    unittest.main()
