# 0003: Decoding and drawing on the client

**Status:** accepted
**Date:** 2026-12-24

## Question

How does `flow-client` decode HEVC on the graphics chip and get the picture into a
window, on NVIDIA, AMD and Intel, on Linux now and on Windows later? The spec allows
4 ms for decoding and 8 ms for showing at 1080p and 120 Hz.

## Tested

Small throwaway programs, not kept in this repo, with FFmpeg 9.1. Every frame was handed
over at its real time, 120 per second. The video was noisy, about 80 Mbit/s, 1920x1080.

- **Griffon:** RTX 5090, NVIDIA driver 620.85.02, Hyprland 0.57.2
- **Vulture (the Z13):** Radeon 680M, Mesa 26.3.2, Hyprland 0.57.2, balanced power mode

**1. Decoding alone**, until the picture is ready on the chip (ms)

| Machine | Method | Median | p95 | p99 |
| --- | --- | --- | --- | --- |
| Griffon | Vulkan Video | 2.7 | 3.9 | 4.4 |
| Griffon | NVDEC through CUDA | 1.3 | 1.5 | 1.7 |
| Griffon | Software, 8 threads | 9.0 | 11.4 | 13.4 |
| Vulture | Vulkan Video | 3.1 | 4.4 | 5.2 |
| Vulture | VAAPI | 3.0 | 3.5 | 3.9 |
| Vulture | Software, 8 threads | 4.1 | 4.9 | 5.2 |

Vulture's video came from another encoder, so its rows cannot be compared with
Griffon's. At 5120x1440 and about 160 Mbit/s, Griffon had p95 7.8 ms with Vulkan and
4.0 ms with CUDA.

**2. Decoding and drawing into a window**, until the chip was done (ms, p95 of two runs)

| Machine | Vulkan Video | The other method |
| --- | --- | --- |
| Griffon | 1.6 and 1.9 | CUDA: 2.3 and 2.5 |
| Vulture | 6.8 and 8.8 | VAAPI: 4.6 and 4.6 |

On Griffon, Vulkan is faster here than in the first test. A likely reason is that the
card saves power when it only decodes. That was not checked.

**3. Until the picture is on the screen**, as the desktop reports it, full screen at
5120x1440 and 120 Hz

- Griffon: median 9.8 to 13.3 ms, p95 12.9 to 17.7 ms.
- Vulture: median 17.0 to 17.3 ms, p95 20.2 to 21.1 ms.
- With Hyprland's `render:direct_scanout` on, about 90% of the pictures were shown
  without a copy, but not sooner: medians of 14.8 to 17.1 ms and 16.6 to 17.8 ms.
- Probably a picture waits for the next refresh and appears one refresh later, so that
  single runs differ by luck. This is not proven.

**4. HEVC 4:4:4 on Vulture:** neither Vulkan Video nor VAAPI offered it.

Not tested: Intel, other AMD chips, 10-bit video, 4:4:4 on NVIDIA, Vulture in its fast
power mode, and other desktops than Hyprland.

## Options

- **FFmpeg with Vulkan:** one library for every make and for Windows, with software
  decoding included. Pictures stay on the chip.
- **NVDEC directly:** only NVIDIA, and slower once the picture has to be drawn.
- **VAAPI directly, without FFmpeg:** we would have to read the HEVC headers ourselves.
- **GStreamer:** does the same job with a larger framework around it.
- **A finished player such as mpv:** made for smooth playback, with too little control
  over single frames.

## Decision

FFmpeg decodes and Vulkan draws. On NVIDIA, FFmpeg decodes with Vulkan Video. On other
makes it decodes with VAAPI, and with Vulkan Video if there is no VAAPI. `--decoder`
overrides this. If the chip refuses the video, the processor decodes it
from that frame on, and the window says so.

- The code is in its own crate, `flow-decode`, like `flow-encode` for hosts. It needs
  unsafe code, and hosts should not need FFmpeg.
- The connection to FFmpeg comes from `ffmpeg-sys-next`, which reads the headers of the
  installed version. Building the client on Linux needs FFmpeg 9 and clang.
- Decoding and drawing happen on one thread, and the newest picture replaces one that
  still waits for the screen. With VAAPI, a second thread gives frames to the chip while
  the first one draws, so that the chip does not wait. Vulture shows 120 instead of 60
  pictures per second at 5120x1440 that way.
- CAD on Vulture needs 4:2:0, or software decoding for 4:4:4.

The present target of 8 ms is not met. Ideas for later: keep the host in step with the
client's screen, variable refresh rate, and tearing as an option for games.

We go back to this if FFmpeg cannot keep up at higher resolutions, or if Vulkan Video on
AMD becomes as steady as VAAPI. Then one method would be enough.

Added while building it, measured on Griffon on 2026-12-25 with the test picture, about
2 Mbit/s and 120 fps:

- Software decoding may use several threads on one frame, never on several frames at once,
  because that would hold frames back. This hardly helps so far: 3.8 ms with 16 threads
  and 4.2 ms with one, probably because the host sends each frame in one piece. Shown on the host to drawn: median 7.0 ms and p95
  11.6 ms at 1920x1080, 14.0 and 16.2 ms at 5120x1440. Demanding video was not tested.
- Without the `MAILBOX` mode, the NVIDIA driver holds a hidden window up for about 160 ms
  at a time. Frames may wait then, and the client catches up without a new keyframe.

## Windows

Tested on 2026-12-25 with throwaway programs and the same kind of video, 1920x1080 at 120
per second, on an RTX 3050 (driver 621.47, Windows 11) and an RX 7800 XT (driver 26.12.1,
Windows 10).

**Decoding alone**, as fast as possible (pictures per second, better of two runs)

| Card | Vulkan Video | Direct3D 11 | Direct3D 12 |
| --- | --- | --- | --- |
| RTX 3050 | 707 | 759 | 789 |
| RX 7800 XT | 721 | 732 | 718 |

**Decoding and drawing into a window** with Vulkan (ms, p95, without the first second)

| Card | Decoding | Both |
| --- | --- | --- |
| RTX 3050 | 4.1 to 4.9 | 4.8 to 6.3 |
| RTX 3050, kept awake | 3.2 | 3.5 |
| RX 7800 XT | 3.9 | 4.2 |

So Windows uses Vulkan Video on every make, with the same code as Linux. Direct3D would
save about 0.1 ms on the NVIDIA card and nothing on the AMD card, and FFmpeg cannot hand
its pictures to Vulkan.

- The client tells NVIDIA's driver to keep the card awake, like the host.
- It also tells it to hand pictures to Windows through DXGI ("Vulkan/OpenGL present
  method"). Otherwise, Windows copies each of them into its desktop first. From drawing to
  visible on the RTX 3050 with a 60 Hz screen, measured with PresentMon on 2026-12-26
  (median): 23 ms before and 12 to 16 ms after in full screen at 120 pictures per second, 30
  and 13 to 15 ms in a window at 60. The target of 8 ms needs a faster screen.
- With that setting, the first picture after a refresh is the one that is seen at the next. A
  newer one cannot replace it, also with 8 images for the window. So if pictures come faster
  than the screen shows them, the client holds the newest one until just before the refresh
  and draws only that. `WaitForVBlank` tells when the screen with the window is refreshed.
  From the host's screen to visible, at 120 pictures per second on the RTX 3050 with a 60 Hz
  screen, runs of 6 s, median: 15 to 23 ms without and 7 to 13 ms with it, depending on how
  the two screens line up. It begins 3 ms before the refresh, or earlier if decoding and
  drawing take longer: with 2 ms, up to 9% of the refreshes were missed. The time from the
  host to drawn contains the wait, so it looks longer than before.
- With that setting and 3 images for the window, the client sometimes had to wait for the
  screen after a switch between window and full screen (drawing 12 ms at p95). With 5 it
  hardly does (0.3 to 0.5 ms), so `MAILBOX` on Windows uses 5.
- AMD's driver for Windows has no `MAILBOX` mode. Until 2026-12-26 the client used
  `IMMEDIATE` and told the driver to show its pictures through the desktop
  (`VK_EXT_full_screen_exclusive`, "disallowed"). That is not enough: in 4 of 6 runs in full
  screen, Windows itself sent them straight to the screen, where they can tear.
- So it uses `FIFO` there, which never tears, and hands over exactly one picture per refresh,
  so that nothing queues up. It begins 5.5 ms before the refresh, because with 3 ms pictures
  came one refresh later. The window has 2 images: a queue then holds us up, and the client
  leaves out a refresh. After the start and after a new size it leaves a gap of 4 refreshes
  once, because the desktop has a queue of its own that we cannot see.
- From drawing to visible on the RX 7800 XT with two 60 Hz screens (median): 5 to 9 ms if
  Windows sends the pictures straight to the screen, and 22 to 25 ms if the desktop shows
  them. Before: 22 to 34 ms, or about 4 ms where they could tear. In a window it was always
  the desktop. Now and then a start still ends up with 40 ms there.
- In full screen, some starts of the client stay with the desktop until it ends, if the
  client was closed just before. With about 0.5 s in between, 7 of 18 starts did, and took
  22 to 40 ms. With 1 to 3 s in between, none of 24 did. We do not know why. It is not a
  second screen, the focus, administrator rights or how the client is started. We leave it,
  because people rarely start it again that fast.

Not tested: Intel, older cards, 10-bit video, screens faster than 60 Hz.
