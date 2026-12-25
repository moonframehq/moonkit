#!/usr/bin/env bash
# No source file may exceed the limit. There is no allowlist: split the file.
set -euo pipefail

max_lines=1000
failed=0

while IFS= read -r -d '' file; do
  [ -f "$file" ] || continue # Deleted but not staged yet.
  lines=$(wc -l <"$file")
  if [ "$lines" -gt "$max_lines" ]; then
    echo "$file has $((lines)) lines; the limit is $max_lines." >&2
    failed=1
  fi
done < <(git ls-files --cached --others --exclude-standard -z -- '*.rs' '*.sh' '*.py')

exit "$failed"
