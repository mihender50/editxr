#!/usr/bin/env python3
"""Run all runnable editxr examples against a built editxr binary.

Usage:
    python3 -B examples/run_examples.py --binary ./target/release/editxr
    python3 -B examples/run_examples.py --list
    python3 -B examples/run_examples.py --only 01-agents-ipc-collision
    python3 -B examples/run_examples.py --selftest

Exit codes:
    0  every selected example passed
    1  one or more examples failed
    2  usage error or missing/non-executable binary
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

EXAMPLES_DIR = Path(__file__).resolve().parent
REPO_ROOT = EXAMPLES_DIR.parent
DEFAULT_BINARY = REPO_ROOT / "target" / "release" / "editxr"
DEFAULT_TIMEOUT_SECS = 90


def discover_examples(examples_dir: Path = EXAMPLES_DIR) -> list[tuple[str, Path]]:
    """Return sorted ``(name, run_py_path)`` pairs for all runnable example directories."""
    found: list[tuple[str, Path]] = []
    for entry in sorted(examples_dir.iterdir()):
        if not entry.is_dir() or entry.name.startswith(("_", ".")):
            continue
        script = entry / "run.py"
        if script.is_file():
            found.append((entry.name, script))
    return found


def run_one(script: Path, binary: Path, timeout_secs: int) -> tuple[bool, float, str]:
    """Execute one example script in a clean child process and return ``(ok, elapsed, detail)``."""
    started = time.monotonic()
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    try:
        proc = subprocess.run(
            [sys.executable, "-B", str(script), "--binary", str(binary)],
            cwd=str(script.parent),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout_secs,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return False, time.monotonic() - started, f"timed out after {timeout_secs}s"
    elapsed = time.monotonic() - started
    output = (proc.stdout + ("\n" + proc.stderr if proc.stderr else "")).strip()
    return proc.returncode == 0, elapsed, output


def run_suite(
    examples: list[tuple[str, Path]],
    binary: Path,
    timeout_secs: int = DEFAULT_TIMEOUT_SECS,
) -> tuple[int, list[tuple[str, bool, float, str]]]:
    """Run all provided examples and return ``(exit_code, results)``."""
    if not examples:
        print("error: no runnable examples discovered", file=sys.stderr)
        return 2, []
    if not binary.is_file() or not os.access(binary, os.X_OK):
        print(
            f"error: editxr binary not found or not executable: {binary}",
            file=sys.stderr,
        )
        return 2, []

    results: list[tuple[str, bool, float, str]] = []
    failures = 0
    for name, script in examples:
        ok, elapsed, detail = run_one(script, binary, timeout_secs)
        results.append((name, ok, elapsed, detail))
        status = "PASS" if ok else "FAIL"
        first_line = detail.splitlines()[0] if detail else "(no output)"
        print(f"[{status}] {name} ({elapsed:.2f}s) - {first_line}")
        if not ok:
            failures += 1
            for extra in detail.splitlines()[1:]:
                print(f"    {extra}")
    print(f"examples summary: {len(examples) - failures}/{len(examples)} passed")
    return (1 if failures else 0), results


def selftest() -> int:
    """Prove the runner rejects missing binaries (exit 2) and failing examples (exit 1)."""
    checks: list[tuple[str, bool]] = []
    with tempfile.TemporaryDirectory(prefix="exr-runner-selftest-") as tmp:
        root = Path(tmp)
        fake_bin = root / "fake-editxr"
        fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        os.chmod(fake_bin, 0o755)

        ex_dir = root / "examples"
        (ex_dir / "01-ok").mkdir(parents=True)
        (ex_dir / "01-ok" / "run.py").write_text(
            "import sys\nprint('PASS ok')\nsys.exit(0)\n", encoding="utf-8"
        )
        (ex_dir / "02-bad").mkdir(parents=True)
        (ex_dir / "02-bad" / "run.py").write_text(
            "import sys\nprint('FAIL intentional defect', file=sys.stderr)\nsys.exit(1)\n",
            encoding="utf-8",
        )

        discovered = discover_examples(ex_dir)
        checks.append(("discover finds sorted examples", [n for n, _ in discovered] == ["01-ok", "02-bad"]))

        rc_missing, _ = run_suite(discovered[:1], root / "does-not-exist", timeout_secs=5)
        checks.append(("missing binary exits 2", rc_missing == 2))

        rc_ok, _ = run_suite(discovered[:1], fake_bin, timeout_secs=5)
        checks.append(("passing example exits 0", rc_ok == 0))

        rc_fail, _ = run_suite(discovered, fake_bin, timeout_secs=5)
        checks.append(("failing example exits 1", rc_fail == 1))

    failed = [label for label, ok in checks if not ok]
    for label in failed:
        print(f"SELFTEST FAIL: {label}", file=sys.stderr)
    print(f"run_examples selftest: {len(checks) - len(failed)}/{len(checks)} checks passed")
    return 1 if failed else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run editxr runnable examples against a release binary.")
    parser.add_argument(
        "--binary",
        default=None,
        help="Path to the editxr binary (default: ./target/release/editxr or $EDITXR_BINARY)",
    )
    parser.add_argument(
        "--only",
        action="append",
        default=[],
        help="Run only the named example directory (repeatable)",
    )
    parser.add_argument("--list", action="store_true", help="List discovered examples and exit 0")
    parser.add_argument("--selftest", action="store_true", help="Run runner negative controls and exit")
    parser.add_argument(
        "--timeout",
        type=int,
        default=DEFAULT_TIMEOUT_SECS,
        help=f"Per-example timeout in seconds (default: {DEFAULT_TIMEOUT_SECS})",
    )
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()

    discovered = discover_examples()
    if args.list:
        for name, script in discovered:
            print(f"{name}\t{script.relative_to(REPO_ROOT).as_posix()}")
        return 0

    if args.only:
        wanted = set(args.only)
        selected = [(n, p) for n, p in discovered if n in wanted]
        missing = sorted(wanted - {n for n, _ in selected})
        if missing:
            print(f"error: unknown example(s): {', '.join(missing)}", file=sys.stderr)
            return 2
    else:
        selected = discovered

    binary = Path(args.binary or os.environ.get("EDITXR_BINARY") or DEFAULT_BINARY).resolve()
    rc, _ = run_suite(selected, binary, timeout_secs=args.timeout)
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
