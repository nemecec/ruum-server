#!/usr/bin/env python3
"""Whether every failed browser test met Chromium's net::ERR_NETWORK_CHANGED (backlog T-362).

    scripts/e2e_network_changed.py <Playwright output folder>

On the build server Chromium aborts its running requests each time another agent starts or stops a
container, because the host then gets or loses a network interface. A page that lost a script that
way stays blank, and the test fails for no fault of its own. scripts/e2e_browser.sh runs such tests
once more. Exit 0 only when 1 to 3 tests failed and each one's trace has the error; else exit 1. A
test without a trace, or a trace that cannot be read, counts as a real failure.
"""
import json
import pathlib
import sys
import zipfile

MARK = b"ERR_NETWORK_CHANGED"
MOST = 3  # more failures than this are looked at by a person (provisional)


def has_mark(trace):
    with zipfile.ZipFile(trace) as z:
        return any(MARK in z.read(n) for n in z.namelist() if n.endswith((".trace", ".network")))


def main(folder):
    results = pathlib.Path(folder)
    try:
        failed = json.loads((results / ".last-run.json").read_text())["failedTests"]
        traces = sorted(results.glob("*/trace.zip"))
        hit = [has_mark(t) for t in traces]
    except (OSError, ValueError, KeyError, zipfile.BadZipFile) as e:
        print(f"e2e_network_changed: {e}", file=sys.stderr)
        return 1
    return 0 if 1 <= len(failed) <= MOST and len(traces) == len(failed) and all(hit) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]) if len(sys.argv) == 2 else 64)
