#!/usr/bin/env bash
# Runs a program and writes down what it says and how much memory it uses.
#
#   scripts/long-run.sh FOLDER SECONDS PROGRAM [ARGUMENTS]
#
# Ends the program after SECONDS, or before if it ends itself. FOLDER then has `log.txt`,
# and `memory.csv` with one line every 10 seconds: seconds since the start, normal memory
# in kB, and graphics memory in kB if the driver tells. scripts/long-run-check.py reads both.

set -uo pipefail

folder="${1:?usage: long-run.sh FOLDER SECONDS PROGRAM [ARGUMENTS]}"
seconds="${2:?how many seconds?}"
shift 2
mkdir -p "$folder"
"$@" >"$folder/log.txt" 2>&1 &
program=$!
trap 'kill -INT $program 2>/dev/null' INT TERM

graphics() {
  local used
  used="$(nvidia-smi --query-compute-apps=pid,used_memory --format=csv,noheader,nounits 2>/dev/null |
    awk -F', *' -v p="$program" '$1 == p { sum += $2 } END { if (sum) print sum * 1024 }')"
  # Other drivers tell it for each open file of the graphics card. Several files can
  # belong to the same client, which counts once.
  [[ -n "$used" ]] || used="$(cat /proc/"$program"/fdinfo/* 2>/dev/null | awk '
    /^drm-client-id:/ { id = $2 }
    /^drm-(memory|resident)-vram:/ { vram[id] = $2 }
    END { for (i in vram) sum += vram[i]; if (sum) print sum }')"
  echo "$used"
}

echo "seconds,normal_kb,graphics_kb" >"$folder/memory.csv"
start=$SECONDS
next=0
while kill -0 "$program" 2>/dev/null; do
  passed=$((SECONDS - start))
  if ((passed >= seconds)); then
    kill -INT "$program" 2>/dev/null
    break
  fi
  if ((passed >= next)); then
    next=$((next + 10))
    normal="$(awk '/^VmRSS:/ { print $2 }' /proc/"$program"/status 2>/dev/null)"
    [[ -n "$normal" ]] && echo "$passed,$normal,$(graphics)" >>"$folder/memory.csv"
  fi
  sleep 1
done
wait "$program"
code=$?
# After a signal, the first `wait` can come back before the program has ended.
while kill -0 "$program" 2>/dev/null; do
  wait "$program"
  code=$?
done
echo "exit $code" >>"$folder/log.txt"
