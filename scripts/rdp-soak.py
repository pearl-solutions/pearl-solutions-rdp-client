"""Measure the isolated RDP test process on Linux or macOS, excluding Cargo and the server."""

import argparse
import json
import os
import platform
import subprocess
import sys
import time
from pathlib import Path


def build():
    command = [
        "cargo", "test", "--release", "--locked", "-p", "pearl-rdp-engine",
        "--test", "shadow_e2e", "--no-run", "--message-format=json-render-diagnostics",
    ]
    result = subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True)
    for line in result.stdout.splitlines():
        event = json.loads(line)
        if event.get("target", {}).get("name") == "shadow_e2e" and event.get("executable"):
            return event["executable"]
    raise SystemExit("Cargo did not produce the RDP test executable")


def measure(binary, mode, count, seconds):
    name = f"soak::{mode}"
    args = [binary, "--ignored", "--exact", name, "--nocapture"]
    # libtest exits successfully even if a renamed test no longer matches.
    tests = subprocess.check_output([binary, "--list", "--ignored"], text=True)
    if f"{name}: test" not in tests.splitlines():
        raise SystemExit(f"missing workload {name}")
    env = dict(os.environ, PEARL_SOAK_SESSIONS=str(count), PEARL_SOAK_SECONDS=str(seconds))
    print(f"mode={mode} sessions={count} load_s={seconds}", flush=True)
    start = time.monotonic()
    pid = os.posix_spawn(binary, args, env)
    try:
        _, status, usage = os.wait4(pid, 0)
    except BaseException:
        os.kill(pid, 9)
        os.waitpid(pid, 0)
        raise
    elapsed = time.monotonic() - start
    if os.waitstatus_to_exitcode(status):
        raise SystemExit(f"{name} failed at {count} sessions")
    rss = usage.ru_maxrss / (1024 ** 2 if sys.platform == "darwin" else 1024)
    cpu = 100 * (usage.ru_utime + usage.ru_stime) / elapsed
    print(f"elapsed_s={elapsed:.2f} cpu_pct={cpu:.2f} peak_rss_mib={rss:.1f}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["frames", "shadow"])
    parser.add_argument("seconds", type=int, nargs="?", default=900, help="seconds per level")
    levels = (4, 8, 16, 32)
    parser.add_argument("--sessions", type=int, choices=levels, help="run a single level")
    args = parser.parse_args()
    if not 10 <= args.seconds <= 86400:
        parser.error("seconds must be between 10 and 86400")
    if args.mode == "shadow" and os.environ.get("RM_RDP_TEST_REQUIRED") != "1":
        parser.error("run scripts/rdp-shadow-test.sh --soak instead")
    os.chdir(Path(__file__).resolve().parents[1])
    print(platform.system(), platform.release(), platform.machine(), flush=True)
    binary = build()
    for count in (args.sessions,) if args.sessions else levels:
        measure(binary, args.mode, count, args.seconds)


if __name__ == "__main__":
    main()
