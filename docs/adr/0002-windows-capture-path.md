# 0002: Windows capture path

**Status:** accepted
**Date:** 2026-12-23

## Question

How do frames get from a virtual display on Hawk to NVENC on the Quadro P400
without a CPU copy, at a steady 60 fps? The milestone 2 pipeline depends on the
answer.

## Tested

On Hawk: Windows 11 Pro build 26300 in a Proxmox VM, 8 CPU threads, Quadro P400
(2 GB) passed through, NVIDIA driver 577.12. Small throwaway programs, not kept in
this repo. All at 1920x1080 and 60 Hz.

**1. Encoder alone**, Direct3D 11 texture to NVENC, interface 12.2, HEVC, ultra low
latency, 30 Mbit/s, 300 frames per row. Hawk had 2 CPU threads at this point. The
times include drawing the picture.

| Mode (ms) | Median | p95 | p99 | Max |
| --- | --- | --- | --- | --- |
| 4:2:0, preset P3 | 6.53 | 11.40 | 16.83 | 20.08 |
| 4:2:0, preset P1 | 5.25 | 18.51 | 48.78 | 54.83 |
| 4:4:4, preset P3 | 7.74 | 12.85 | 22.86 | 44.78 |

With 8 threads, 4:2:0 with P3 took 6.79 median, 7.96 p99 and 13.89 max over 480
frames. The test program had changed too, so the threads are a likely reason for
the better result, not a proven one.

**2. Virtual display**

The P400 has no screen. The desktop runs on Microsoft Basic Display Adapter, which
Windows reports as 64 Hz.

- [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
  26.12.3, MIT licence, signed by SignPath Foundation. Its settings name the P400
  and allow only 1920x1080 at 60 Hz.
- Installing it without a prompt needs the publisher's certificate in Trusted
  Publishers. It was there for about 2 seconds. The display still starts without it.
- DXGI lists the new display under the P400. Disabling and enabling the device
  switches it off and on, without a restart.
- DXGI lists the P400 twice. Only one entry has the display.

**3. Capture method and display layout**, moving full-screen picture

| Capture | Layout | Rate (fps) | GPU copy, median (ms) |
| --- | --- | --- | --- |
| Desktop Duplication | Virtual beside the normal display | 5 | 61 |
| Desktop Duplication | Virtual display only | 4 | 83 |
| Graphics Capture, default settings | Virtual beside the normal display | 31 | 0.7 |
| Graphics Capture, 1 ms minimum interval | Virtual beside the normal display | 41 | 0.7 |
| Graphics Capture, 1 ms minimum interval | Virtual is main, normal still on | 39 | 0.7 |
| **Graphics Capture, 1 ms minimum interval** | **Virtual display only** | **60** | **0.7** |

- With the normal display on, the gaps between frames were multiples of 15.6 ms,
  which matches its 64 Hz.
- Why Desktop Duplication is slow is not known. The GPU was mostly under 10% busy.
  These did not explain it: the driver's Direct3D 12 setting (no difference when
  off), interrupts (already message signalled), and handing a texture from one
  Direct3D device to another (1.06 ms median).

**4. Capture and encode joined, 30 seconds**

Windows Graphics Capture, one GPU copy into our own texture, then NVENC as in step
1. Virtual display only. A number at the top and bottom of every picture was read
back from the recording.

- 1800 frames in 30 s. None missing, repeated, torn or out of order.
- No frame took longer than 16.7 ms from capture to encoded.

| Stage (ms) | Median | p95 | p99 | Max |
| --- | --- | --- | --- | --- |
| Between frames | 16.67 | 16.67 | 16.67 | 16.67 |
| Capture to encoded, including the GPU copy | 8.40 | 8.60 | 8.77 | 14.60 |
| Test picture drawn to captured | 68.28 | 68.82 | 69.09 | 71.37 |
| Test picture drawn to encoded | 76.62 | 77.24 | 77.51 | 85.23 |

The delay from drawn to captured is about four refreshes. The test program queues
its pictures, which probably explains most of it, but this was not measured
separately. It has to be understood before the latency work.

The pixels were never mapped for the CPU. The content was simple, so real content
may take longer to encode.

**5. Locked desktop**

With the signed-in session locked, Desktop Duplication returned one black frame,
then nothing, and no error. Windows Graphics Capture was not tried while locked.

**Not tested**

- Runs longer than 30 seconds, memory growth, and real content such as CAD
- 4:4:4 together with capture, and HDR
- The lock screen and UAC prompt with Windows Graphics Capture
- Whether the display stays off after a restart
- Other virtual display drivers, and other versions of this one

Tried later, on a PC with an RTX 3050 on 2026-12-25: 1920x1080, 2560x1440 and 3840x2160
at 60 Hz, and 2560x1440 at 120 Hz. 5120x1440 at 120 Hz works, but the card encodes only
80 to 90 pictures per second. After a hard kill, the normal screen is back in 0.7 s.

## Options

- **Desktop Duplication:** the first choice in the spec. Far too slow in every
  layout tried here.
- **Windows Graphics Capture:** steady 60 fps, but only when the virtual display is
  the only one.
- **Virtual display beside the normal one:** simpler and leaves the desktop alone,
  but the normal display slows everything down to about 40 fps.
- **Virtual display only:** full speed. The Proxmox console shows nothing useful
  while it is active, so it must always be undone.
- **A dummy plug in the P400:** no driver needed, but it cannot follow the client's
  resolution. Not tested.

## Decision

Use Virtual Display Driver, Windows Graphics Capture with a 1 ms minimum interval,
one GPU copy, and NVENC through Direct3D 11. Make the virtual display the only one
during a session.

- Apply the layout without saving it in Windows, and restore the old one afterwards.
- Something outside the host process must also undo it, for a crash or a hard kill.
  In the tests, a scheduled task that disables the display after two minutes did this.
- Do not install the driver or trust its certificate without asking.

The lock screen and UAC prompt are still open. The spec requires them, and they may
need a different capture method that runs as a system service.

Go back to Desktop Duplication if the cause of its delay is found and fixed. Try
another virtual display driver if this one is unstable in the 10-minute test.

Added while building it:

- A helper process waits for the host to end and restores the screens if the host
  did not. After a hard kill of the host this took about 0.25 s. If both are killed,
  the next start cleans up.
- The host needs administrator rights, and has to run in the desktop session of the
  user at the console.
- Driver 577.12 writes the frame rate upside down (1/60) if the timing information is
  set. It is left to the driver, which gets it right here and on Griffon.

## Pass test, 2026-12-23

`scripts/pass-test-2.sh`, 10 minutes at 1920x1080 and 60 fps with the test picture:
all 13 checks passed.

- 35974 frames. None dropped, torn, repeated or missing.
- Encode p95 7.720 ms. Captured to encoded: median 8.173 ms, p95 8.415 ms, p99
  8.560 ms, max 16.895 ms for the very first frame. The delay did not grow.
- Windows hands a frame over about 14.5 ms before the time it gives for showing it,
  so there is no "shown to captured" time as on Linux.
- Graphics memory did not grow. Normal memory grew by 1.8 MB, and the limit is 2 MB.
  Ten minutes do not show whether that goes on: a longer test should.
- The screens were as before.

The test for Linux was run again with the shared code, 10 minutes at 120 fps on
Griffon: all ten checks passed, with 71981 frames and none dropped. Normal memory
grew by 7.6 MB, the known driver problem.

**Still not tested on Hawk:** real CAD work, 4:4:4 together with capture, Ctrl+C and
closing the window, signing out, and restarting Windows while the display is on.

## The slow copy during a game, 2026-12-30

In the final test of milestone 4, "copy on the GPU" took 8.6 ms (median) on the RTX 3050
during Farming Simulator 25, and 0.3 ms without a game. At 1920x1200, the whole way from
shown to drawn then has a p95 of 21.7 ms. The budget is 21.

**Cause:** the graphics card is busy with the game, and all other work waits in line.

- A measuring version of the host split the time (heavy scenery, 1920x1200): 9.2 ms
  (median) and 13.1 ms (p95) until the card comes to our work, 0.08 ms from there until the
  picture is copied, and 0.08 ms for the copying alone.
- An unrelated program that made the same kind of copy during the same drive waited just as
  long: 5.6 to 11.2 ms (median), for each 10 seconds of the drive. It is not the capture.

**What does not help:**

- A higher graphics priority, for the whole process or also for the device. Set from the
  start of a program, the median was 7.9 ms with normal priority, 8.2 ms with "high", and
  8.6 ms with "high" and thread priority 7. Changing it on the running host made no
  difference either. "Realtime" was not tried: there are reports that NVENC can freeze.
- Saving the copy, or capturing in another way: the copy itself takes almost no time.
- The card's memory was not full (5.0 of 6.1 GB), and the processor was about a third busy.

**What helps:** a game that leaves the card some room. In lighter scenery, where it held about
60 pictures per second, shown to drawn had a median of about 9 ms instead of 16.

**Not reproduced without the game:** with made-up work, computing or drawing, the copy waited
for about 1 ms (median) or less. A test of this needs a real game.

**Not tested:** other games, AMD and Intel cards, and Windows' setting that lets the graphics
card plan its own work.

## Pipeline plan

1. **Virtual display:** switch it on and off, make it the only one, and restore the
   old layout on exit, Ctrl+C and panic. A safety net handles a hard kill.
2. **Capture:** Windows Graphics Capture behind the existing `Capture` trait. Late
   frames are dropped and counted.
3. **Encode:** Direct3D 11 input for the NVENC code in `flow-encode`.
4. **Host:** the same `flow-host capture` command and report as on Linux.
5. **Pass test:** 10 minutes at 1920x1080 and 60 fps, HEVC, with moving content. Then
   the live tests on Griffon again.
