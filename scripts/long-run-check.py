#!/usr/bin/env python3
"""Checks a long stream, for the pass test of milestone 3.

    scripts/long-run-check.py HOST CLIENT [--seconds 3600] [--host-limit-mb 10]

HOST and CLIENT are folders that scripts/long-run.sh or long-run.ps1 have written. The
client has to run with `--log 60` and `--seconds`.
"""

import argparse, csv, pathlib, re, sys

parser = argparse.ArgumentParser()
parser.add_argument("host", type=pathlib.Path)
parser.add_argument("client", type=pathlib.Path)
parser.add_argument("--seconds", type=int, default=3600)
parser.add_argument("--host-limit-mb", type=float, default=10,
                    help="how much the normal memory of the host may grow")
args = parser.parse_args()

# Windows PowerShell writes some files with a mark at the beginning.
read = lambda path: path.read_text("utf-8-sig", errors="replace").replace("\r", "")
host, client = read(args.host / "log.txt"), read(args.client / "log.txt")

MINUTE = re.compile(
    r"after (\d+) s: (\d+) arrived, (\d+) shown, (\d+) skipped, (\d+) lost, (\d+) repaired; "
    r"shown on the host to drawn: (.*?); arrived to drawn: (.*)")
TIMES = re.compile(r"median ([\d.]+) ms, p95 ([\d.]+) ms, p99 ([\d.]+) ms, max ([\d.]+) ms")

def times(text):
    found = TIMES.search(text)
    return [float(n) for n in found.groups()] if found else None

minutes = [(*(int(n) for n in m[:6]), times(m[6]), times(m[7])) for m in MINUTE.findall(client)]
print("      s  arrived   shown  skipped  lost  repaired  host to drawn: median  p95  p99  max (ms)")
for m in minutes:
    print(f"{m[0]:7}{m[1]:9}{m[2]:8}{m[3]:9}{m[4]:6}{m[5]:10}  "
          + ("  ".join(f"{t:.1f}" for t in m[6]) if m[6] else "-"))

def memory(folder):
    rows = [r for r in csv.DictReader(read(folder / "memory.csv").splitlines())]
    return [(int(r["seconds"]), int(r["normal_kb"]), int(r["graphics_kb"] or 0)) for r in rows]

def median(values):
    values = sorted(values)
    return values[len(values) // 2]

def grown(rows, column):
    """In MB, from the minute after the warm-up to the last minute."""
    # Short trials have no five minutes to spare.
    warm = min(300, args.seconds // 5)
    # The host starts first and ends last. Without a client, it needs less memory.
    rows = [r for r in rows if r[0] <= args.seconds]
    end = max((r[0] for r in rows), default=0)
    early = [r[column] for r in rows if warm <= r[0] < warm + 60]
    late = [r[column] for r in rows if r[0] > end - 60]
    return (median(late) - median(early)) / 1024 if early and late else None

def number(pattern, text):
    found = re.search(pattern, text)
    return int(found[1]) if found else None

sent = number(r"sent (\d+) frames", host)
total = re.search(r"(\d+) frames arrived, (\d+) shown, (\d+) replaced by a newer one, (\d+) more "
                  r"than the screen can show, (\d+) not taken by the desktop, (\d+) decoding", client)
arrived, shown, replaced, surplus, hidden, errors = (int(n) for n in total.groups()) if total else [None] * 6
lost = sum(m[4] for m in minutes)
repaired = sum(m[5] for m in minutes)
checks = {}

part = max(1, len(minutes) // 6)
# The median moves up and down by some milliseconds when the host has more pictures than the
# screen of the client: the two clocks drift past each other. p95 shows the worst of that.
first = [m[6][1] for m in minutes[:part] if m[6]]
last = [m[6][1] for m in minutes[-part:] if m[6]]
growth = median(last) - median(first) if first and last else None
checks[f"the client logged every minute ({len(minutes)})"] = len(minutes) >= args.seconds // 60 - 1
checks["pictures came in every minute"] = bool(minutes) and all(m[1] and m[2] for m in minutes)
checks["the connection held"] = not re.search(
    r"connection ended|does not answer|picture is late|error:|crashed", client)
# Over a cable. Wi-Fi can lose some.
checks[f"no picture was lost ({lost} lost, {repaired} repaired)"] = bool(minutes) and lost == 0
checks["both programs ended normally"] = all(
    re.search(r"^exit 0$", text, re.M) for text in (host, client))
checks[f"delay does not grow (p95, first to last sixth: {growth and round(growth, 3)} ms, at most 0.5)"] = (
    growth is not None and growth <= 0.5)
for name, folder, limit in (("host", args.host, args.host_limit_mb), ("client", args.client, 10)):
    rows = memory(folder)
    normal, graphics = grown(rows, 1), grown(rows, 2)
    if normal is None:
        checks[f"memory of the {name} was measured"] = False
        continue
    checks[f"normal memory of the {name} grows by at most {limit:g} MB ({normal:+.1f})"] = normal <= limit
    if any(r[2] for r in rows):
        checks[f"graphics memory of the {name} grows by at most 10 MB ({graphics:+.1f})"] = graphics <= 10
    else:
        print(f"\nThe driver did not tell the graphics memory of the {name}.")
if total and sent is not None:
    # Some frames can still be on their way, or in the decoder, when the client ends.
    missing = sent - arrived - lost
    undecoded = arrived - shown - replaced - surplus - hidden - errors
    print(f"\nsent {sent}, lost {lost}, arrived {arrived}: shown {shown}, more than the screen can show "
          f"{surplus}, replaced by a newer one {replaced}, not taken by the desktop {hidden}, decoding "
          f"errors {errors}; unexplained: {missing} on the way, {undecoded} at the client")
    checks["every picture is accounted for (at most 30 around the end)"] = (
        -5 <= missing <= 30 and 0 <= undecoded <= 30)
    checks["no decoding errors"] = errors == 0
else:
    checks["both final reports are there"] = False
for line in re.findall(r"remote-host: ((?:skipped because|left out|video|encode|shown or).*)", host):
    print("host:", line)
print()
for name, passed in checks.items():
    print("PASS " if passed else "FAIL ", name)
sys.exit(not all(checks.values()))
