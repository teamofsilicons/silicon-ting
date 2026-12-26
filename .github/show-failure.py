"""Shows why a step failed on the page of the run, so that nobody has to open the log. Argument: the log file."""
import re
import sys

START = re.compile(r"^error|panicked at|^---- |FAILED|WRONG|^Traceback|^ERROR")
lines = [re.sub(r"\x1b\[[0-9;]*m", "", line) for line in open(sys.argv[1], errors="replace").read().splitlines()]
wanted = {n + i for n, line in enumerate(lines) if START.search(line) for i in range(16)}
wanted |= set(range(max(0, len(lines) - 25), len(lines)))
text = "\n".join(line[:400] for n, line in enumerate(lines) if n in wanted)
# GitHub shows ten messages per step, each up to 4 KB.
for start in range(0, min(len(text), 9 * 3500), 3500):
    part = text[start:start + 3500].replace("%", "%25").replace("\r", "").replace("\n", "%0A")
    print(f"::error title=Log {start // 3500 + 1}::{part}")
