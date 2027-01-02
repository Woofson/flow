#!/usr/bin/env bash
# The pass test of milestone 1, on a Hyprland desktop, for each card that is to be supported.
#
#   scripts/pass-test-1.sh [SECONDS [MODE]]      default: 600 1920x1080@120
#
# Records a moving test picture, then checks speed, delay, memory, the video file and the
# desktop. Keep other heavy graphics work off the machine while it runs. Needs jq, python3,
# ffmpeg, and plays the file with mpv if it is there. REMOTE_HOST names a finished program for machines that cannot build one.

set -euo pipefail
cd "$(dirname "$0")/.."

seconds="${1:-600}"
mode="${2:-1920x1080@120}"
hz="${mode#*@}"
host="${REMOTE_HOST:-./target/release/remote-host}"
for tool in hyprctl jq python3 ffmpeg ffprobe; do
  command -v "$tool" >/dev/null || { echo "$tool is not installed" >&2; exit 1; }
done
if [[ -z "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
  cd "$XDG_RUNTIME_DIR/hypr" && all=(*/) && cd - >/dev/null
  [[ ${#all[@]} == 1 ]] || { echo "set HYPRLAND_INSTANCE_SIGNATURE" >&2; exit 1; }
  export HYPRLAND_INSTANCE_SIGNATURE="${all[0]%/}"
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/flow-pass-1.XXXXXX")"
echo "files: $work"
if command -v nvidia-smi >/dev/null; then
  echo "NVIDIA driver: $(nvidia-smi --query-gpu=driver_version --format=csv,noheader)"
fi
layout() {
  hyprctl monitors all -j | jq -S 'map({name,x,y,width,height,refreshRate,scale,transform,disabled})|sort_by(.name)'
  hyprctl workspaces -j | jq -S 'map({name,monitor})|sort_by(.name)'
}

[[ -n "${REMOTE_HOST:-}" ]] || cargo build --release -q -p flow-host
layout >"$work/before"
"$host" capture --test-picture --mode "$mode" \
  --seconds "$seconds" --output "$work/video.h265" 2>&1 | tee "$work/report"
layout >"$work/after"

ffprobe -v error -count_packets -show_entries stream=codec_name,width,height,nb_read_packets \
  -of json "$work/video.h265" >"$work/probe" &
probe=$!
# Decodes the whole file as fast as possible, without a window.
if command -v mpv >/dev/null; then
  player=mpv
  mpv --no-config --no-audio --vo=null --untimed --hwdec=auto-copy --msg-level=all=error \
    --no-correct-pts --container-fps-override="$hz" \
    "$work/video.h265" >"$work/player" 2>&1 && played=0 || played=$?
else
  player=ffmpeg
  ffmpeg -nostdin -v error -xerror -err_detect explode -i "$work/video.h265" \
    -f null - >"$work/player" 2>&1 && played=0 || played=$?
fi
wait "$probe"

python3 - "$work" "$seconds" "$played" "$hz" "$player" <<'PYTHON'
import csv, json, re, sys
work, seconds, played, hz = sys.argv[1], *map(int, sys.argv[2:5])
frame = 1000 / hz
read = lambda name: open(f"{work}/{name}").read()
rows = list(csv.DictReader(open(f"{work}/video.csv")))
column = lambda rows, name: sorted(float(r[name]) for r in rows if r[name])
def rank(values, percent):
    return values[max(0, -(-len(values) * percent // 100) - 1)]

print("\nminute  frames  dropped  capture p95  encode p95  shown to encoded: median  p95  max (ms)")
minutes = {}
for row in rows:
    if row["presented_ms"]:
        minutes.setdefault(int(float(row["presented_ms"]) // 60000), []).append(row)
for minute, part in sorted(minutes.items()):
    total = column(part, "total_ms")
    dropped = sum(int(r["dropped_before"]) for r in part)
    print(f"{minute + 1:6}  {len(part):6}  {dropped:7}  {rank(column(part, 'capture_ms'), 95):11.3f}"
          f"  {rank(column(part, 'encode_ms'), 95):10.3f}  {rank(total, 50):24.3f}"
          f"  {rank(total, 95):.3f}  {total[-1]:.3f}")

memory = re.findall(r"memory .*: (\d+) kB normal, (\d+) MiB graphics", read("report"))
stream = json.loads(read("probe"))["streams"][0]
full = [m for m in sorted(minutes) if len(minutes[m]) > 30 * hz] or sorted(minutes)
first, last = (rank(column(minutes[m], "total_ms"), 95) for m in (full[0], full[-1]))
# NVIDIA driver 620.85.02 loses 30 to 50 MB per hour, see docs/adr/0001. The limit
# leaves room for that, and at least 2 MB because memory grows in steps.
grown = int(memory[1][0]) - int(memory[0][0]) if len(memory) == 2 else None
allowed = max(2048, 60 * 1024 * seconds // 3600)
checks = {
    f"at least {hz * 0.985:.0f} frames per second": len(rows) >= hz * 0.985 * seconds,
    "every frame has all its times": all(r["total_ms"] and r["capture_ms"] for r in rows),
    f"capture p95 within a quarter of a frame ({frame / 4:.1f} ms)": rank(column(rows, "capture_ms"), 95) <= frame / 4,
    f"encode p95 within 0.6 of a frame ({frame * 0.6:.1f} ms)": rank(column(rows, "encode_ms"), 95) <= frame * 0.6,
    "delay does not grow (p95, last minute within 0.5 ms of the first)": last - first <= 0.5,
    f"normal memory grows at most {allowed} kB (60 MB per hour)": grown is not None and grown <= allowed,
    "graphics memory does not grow": len(memory) == 2 and int(memory[1][1]) <= int(memory[0][1]),
    "ffprobe finds every frame": (stream["codec_name"], int(stream["nb_read_packets"])) == ("hevc", len(rows)),
    f"{sys.argv[5]} plays the file without errors": played == 0 and not read("player").strip(),
    "monitors and workspaces are unchanged": read("before") == read("after"),
}
print()
for name, passed in checks.items():
    print("PASS " if passed else "FAIL ", name)
if grown is not None:
    print(f"\nnormal memory grew by {grown} kB")
    if seconds >= 600 and grown < 2048:
        print("The driver's memory problem may be gone: consider the old limit of 2 MB.")
sys.exit(not all(checks.values()))
PYTHON
