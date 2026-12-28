#!/usr/bin/env bash
# The pass test for milestone 2: records Hawk's virtual display and checks speed,
# delay, memory, every picture and the screens.
#
#   scripts/pass-test-2.sh HOST [SECONDS]
#
# Runs on the Linux machine that builds the Windows programs, and needs ssh and scp
# access to HOST as an administrator. FLOW_SSH_CONFIG can name an ssh settings file.
# HOST's own screen is off during the test, and somebody must be signed in there.
# See scripts/windows-capture-test.ps1. The recording stays here in a new folder.

set -euo pipefail

host="${1:?usage: pass-test-2.sh HOST [SECONDS]}"
seconds="${2:-600}"
[[ "$seconds" =~ ^[0-9]+$ && "$seconds" -ge 10 ]] || { echo "SECONDS must be 10 or more" >&2; exit 2; }
cd "$(dirname "$0")/.."
options=(${FLOW_SSH_CONFIG:+-F "$FLOW_SSH_CONFIG"})
target=x86_64-pc-windows-gnu
work="$(mktemp -d "${TMPDIR:-/tmp}/flow-pass-2.XXXXXX")"
there='C:\ProgramData\flow-pass-test-2'
there_scp="$host:/C:/ProgramData/flow-pass-test-2"
echo "files: $work"

cargo build --quiet --release -p flow-host --target "$target"
built="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
ssh "${options[@]}" "$host" "mkdir $there"
trap 'ssh "${options[@]}" "$host" "rmdir /s /q $there"' EXIT
scp -q "${options[@]}" "$built/$target/release/remote-host.exe" scripts/windows-capture-test.ps1 "$there_scp/"
ssh "${options[@]}" "$host" "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $there\\windows-capture-test.ps1 $there $seconds" |
  tr -d '\r' | tee "$work/session"
scp -q "${options[@]}" "$there_scp/report.txt" "$there_scp/video.h265" "$there_scp/video.csv" "$work/"
tr -d '\r' <"$work/report.txt" | tee "$work/report"

ffprobe -v error -count_packets -show_entries stream=codec_name,width,height,r_frame_rate,nb_read_packets \
  -of default=nw=1 "$work/video.h265" >"$work/ffprobe"

python3 - "$work" "$seconds" <<'PY'
import csv, re, subprocess, sys

work, seconds = sys.argv[1], int(sys.argv[2])
read = lambda name: open(f"{work}/{name}").read()
rows = list(csv.DictReader(open(f"{work}/video.csv")))
column = lambda part, name: [float(r[name]) for r in part]
def rank(values, percent):
    values = sorted(values)
    return values[min(len(values) * percent // 100, len(values) - 1)]

minutes = {}
for row in rows:
    minutes.setdefault(int(float(row["presented_ms"]) // 60000), []).append(row)
print("\nminute  frames  dropped  encode p95  captured to encoded: median  p95  max (ms)")
for minute, part in sorted(minutes.items()):
    total = column(part, "total_ms")
    dropped = sum(int(r["dropped_before"]) for r in part)
    print(f"{minute + 1:6}  {len(part):6}  {dropped:7}  {rank(column(part, 'encode_ms'), 95):10.3f}"
          f"  {rank(total, 50):27.3f}  {rank(total, 95):.3f}  {max(total):.3f}")

# Each picture shows its number as 16 cells, at the top and at the bottom.
strip = lambda y: f"crop=1600:80:0:{y},scale=16:1:flags=area"
pixels = subprocess.run(
    ["ffmpeg", "-nostdin", "-v", "error", "-i", f"{work}/video.h265", "-filter_complex",
     f"[0:v]split[a][b];[a]{strip(20)}[t];[b]{strip(980)}[u];[t][u]vstack,format=gray",
     "-fps_mode", "passthrough", "-f", "rawvideo", "-"], capture_output=True)
number = lambda cells: sum((c > 127) << i for i, c in enumerate(cells))
tops = [number(pixels.stdout[i:i + 16]) for i in range(0, len(pixels.stdout), 32)]
bottoms = [number(pixels.stdout[i + 16:i + 32]) for i in range(0, len(pixels.stdout), 32)]
# The first second is left out: the test picture is just appearing.
steps = [(b - a) % 65536 for a, b in zip(tops[60:], tops[61:])]
torn = sum(a != b for a, b in zip(tops[60:], bottoms[60:]))
repeated, missing = steps.count(0), sum(s - 1 for s in steps if s > 1)
print(f"\npictures: {len(tops)} decoded, {torn} torn, {repeated} repeated, {missing} missing")

report, session, probe = read("report"), read("session"), read("ffprobe")
memory = re.findall(r"memory .*: (\d+) kB normal, (\d+) MiB graphics", report)
grown = int(memory[1][0]) - int(memory[0][0]) if len(memory) == 2 else None
full = [m for m in sorted(minutes) if len(minutes[m]) > 3000] or sorted(minutes)
first, last = (rank(column(minutes[m], "total_ms"), 95) for m in (full[0], full[-1]))
screens = {w: sorted(re.findall(rf"^screen {w} (.*)$", session, re.M)) for w in ("before", "after")}
few = len(rows) // 1000
late = sum(t > 1000 / 60 for t in column(rows, "total_ms"))
checks = {
    "at least 59.5 frames per second": len(rows) >= 59.5 * seconds,
    "every frame has all its times": all(r["total_ms"] and r["capture_ms"] for r in rows),
    "encode p95 within 10 ms": rank(column(rows, "encode_ms"), 95) <= 10,
    f"at most 0.1% of frames take longer than one refresh ({late})": late <= few,
    "delay does not grow (p95, last minute within 0.5 ms of the first)": last - first <= 0.5,
    "normal memory grows at most 2048 kB": grown is not None and grown <= 2048,
    "graphics memory does not grow": len(memory) == 2 and int(memory[1][1]) <= int(memory[0][1]),
    "ffprobe finds every frame, 1920x1080 HEVC at 60 fps": all(
        line in probe.split() for line in ("codec_name=hevc", "width=1920", "height=1080",
                                           "r_frame_rate=60/1", f"nb_read_packets={len(rows)}")),
    "every frame decodes without errors": len(tops) == len(rows) and not pixels.stderr and not pixels.returncode,
    "no torn pictures": torn == 0,
    f"at most 0.1% of pictures repeated or missing ({repeated + missing})": repeated + missing <= few,
    "remote-host ended normally": re.search(r"^exit 0$", report, re.M) is not None,
    "the screens are as before, and the virtual display is off":
        bool(screens["before"]) and screens["before"] == screens["after"] and "still on" not in session,
}
print()
for name, passed in checks.items():
    print("PASS " if passed else "FAIL ", name)
if grown is not None:
    print(f"\nnormal memory changed by {grown} kB")
sys.exit(not all(checks.values()))
PY
