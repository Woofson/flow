# 0001: Linux capture path

**Status:** accepted
**Date:** 2026-12-23

## Question

How do frames get from a Hyprland headless output to NVENC on the RTX 5090
without a CPU copy? The milestone 1 pipeline depends on the answer.

## Tested

On Griffon: Hyprland 0.57.2, RTX 5090, NVIDIA driver 620.85.02, kernel
7.3.9-1-cachyos. Small throwaway programs, not kept in this repo.

**1. Protocols offered**

- `ext_image_copy_capture_manager_v1` v1
- `ext_output_image_capture_source_manager_v1` v1
- `zwlr_screencopy_manager_v1` v3
- `zwp_linux_dmabuf_v1` v5
- `wp_linux_drm_syncobj_manager_v1` v1

**2. Headless output**

```sh
hyprctl eval 'hl.monitor({ output = "FLOW-1", mode = "1920x1080@120", position = "5120x0", scale = 1 })'
hyprctl output create headless FLOW-1
hyprctl output remove FLOW-1
```

- Gave exactly 1920x1080 at 120 Hz. Monitors, workspaces, window positions and
  the active window were identical before and after.
- The pointer moved to the centre of DP-1. In the second run it was unchanged
  after creation and had moved after removal.
- The monitor rule for `FLOW-1` was not removed.

**3. Capture into GPU buffers**, with `ext_image_copy_capture_v1`

- Device: 226:128, `/dev/dri/renderD128`.
- DMA-BUF formats: `AR24` and `XR24`. Modifiers for both:
  `0x300000000606010` to `...6015`, `0x300000000e08010` to `...8015`, and
  `0xffffffffffffff` (`INVALID`, an implicit layout). Linear is not offered.
- GBM picked `0x300000000e08014`: one plane, stride 7680.
- One frame per format was captured, in 3.1 ms and 2.2 ms. These are first
  frames of a new buffer, so they say nothing about steady speed.
- With nothing moving on the output, no second frame came within 1.5 s.

**4. GPU buffer to NVENC**

The test allocated its own `XR24` buffer with modifier `0x300000000e08014`, drew
moving blocks into it with OpenGL, and encoded 600 frames at 120 fps.

- DMA-BUF to EGLImage to OpenGL texture: works.
- Registering that texture directly with CUDA: refused, error 1.
- Copying it on the GPU to a normal `RGBA8` texture and registering that: works.
- HEVC, preset P3, ultra low latency, 30 Mbit/s, no B-frames. `ffprobe` read all
  600 frames, and a decoded frame had the right colours and positions.

| Stage (ms) | Median | p95 | p99 | Max |
| --- | --- | --- | --- | --- |
| GPU copy to CUDA | 0.119 | 0.295 | 1.242 | 3.070 |
| Encode | 2.422 | 2.609 | 2.703 | 2.919 |

The pixels were never mapped for the CPU. The content was simple, so real
content may take longer to encode.

**5. Capture and encode joined, 30 seconds**

A numbered, moving full-screen test picture on `FLOW-1` was captured into four
reused GBM buffers and encoded as in step 4. The number was drawn at the top and
bottom of every picture and read back from the recording.

- 3587 frames in 30.0 s (119.6 fps), with no timeouts or failed captures.
- No torn, repeated or out-of-order frames. 12 pictures were skipped, in 10 gaps.
- Process memory: 365.0 MB after 5 s, 365.1 MB at the end. Graphics memory in use
  on the whole card stayed between 4506 and 4584 MiB.
- Monitors and workspaces were identical afterwards. The pointer jumped to the
  centre of DP-1 on removal again.

| Stage (ms) | Median | p95 | p99 | Max |
| --- | --- | --- | --- | --- |
| Capture: Hyprland's timestamp to frame ready | 0.215 | 0.532 | 2.685 | 7.298 |
| GPU copy to CUDA | 0.181 | 0.298 | 0.405 | 24.589 |
| Encode | 2.328 | 2.490 | 2.670 | 3.306 |
| Test picture sent to frame ready | 8.132 | 9.112 | 11.021 | 16.869 |

The last row includes waiting for Hyprland's next refresh, up to 8.3 ms.

The 24.6 ms copy was the very first frame. After that, the copy took about
3.2 ms once every 205 frames or so (1.7 s). The cause is not known. It still fits
in the budget, but should be looked at while building the pipeline.

**Not tested**

- Runs longer than 30 seconds, and real content such as a game
- Explicit synchronisation. None was used, and no stale or torn frame was seen.
- DP-2, which was not active; HDR
- Cleanup after a panic or hard kill
- `zwlr_screencopy`, Vulkan, H.264, AV1 and 4:4:4

## Options

- **Capture with `ext_image_copy_capture_v1`:** works, and reports the exact
  formats and modifiers.
- **Capture with `zwlr_screencopy_v1`:** older. Offered, but not tested.
- **EGL and OpenGL to CUDA to NVENC:** works, with two GPU copies as tested,
  and keeps up with 120 fps.
- **Vulkan to CUDA to NVENC:** may save a copy and give clearer
  synchronisation. Not tested, and more code.

## Decision

Use `ext_image_copy_capture_v1` with GBM buffers, then EGL and OpenGL, CUDA and
NVENC. Copies on the GPU are accepted; copies through the CPU are not.

Change to Vulkan if frames tear or show old content, or if the GPU copy pushes
the pipeline over budget. Try `zwlr_screencopy_v1` if capture cannot hold
120 fps.

Added while building it:

- Wait for CUDA to finish the copy before encoding. Copies inside the GPU return
  early, and NVENC does not wait for them. The probe in step 5 did not do this.
- Use the NVENC 12.2 interface. It needs driver 550 or newer, which keeps older
  cards such as the Quadro P400 possible.
- NVENC converts RGB to BT.601 with limited range, so the file says so. A decoded
  recording was at most 9 of 255 off the original colours.

## Pass test, 2026-12-23

`scripts/pass-test-1.sh`, 10 minutes at 1920x1080 and 120 fps, DP-1 only:
one check
failed, and Bolt J Woofson accepted that as a known driver problem. Milestone 1 counts as passed.

- 71980 frames, none dropped. Capture p95 0.342 ms, encode p95 2.573 ms, shown to
  encoded p95 3.266 ms. The delay did not grow from minute to minute.
- `ffprobe` found every frame, `mpv` played the file, and monitors and workspaces
  were unchanged. Graphics memory stayed at 572 MiB.
- **Failed:** normal memory grew by 7.7 MB, about 110 bytes per frame.

The growth is in NVIDIA driver 620.85.02. A tracker for memory that is never
freed found almost all of it in a few blocks from `libnvidia-eglcore`, which get
larger in steps. Each part was run alone, faster than real time:

| Part | Growth |
| --- | --- |
| Encoder alone | None after the start |
| OpenGL copy alone | None |
| Only mapping and unmapping the texture for CUDA | 71 bytes per frame over 324,000 frames |
| NVENC reading the OpenGL texture without CUDA | About 77 bytes per frame |
| Vulkan copy into memory shared with CUDA | About 21 bytes per frame over 1,085,000 frames |

It did not stop within these runs, and closing and reopening OpenGL and CUDA did
not free it. At 120 fps, 70 to 110 bytes per frame is 30 to 50 MB per hour. Only
this driver version was tested.

The script now allows 60 MB per hour. Run it again after every driver update, and
go back to a limit of 2 MB once the growth is gone. If it stays, the encoder could
run in a helper process that restarts between sessions.

## Pipeline plan

1. **Workspace:** `flow-core` with the capture and encoder traits,
   `flow-platform-linux`, `flow-encode` and `flow-host`.
2. **Headless output:** create and remove it, restore the pointer, and clean up
   on exit, Ctrl+C and panic. On start, remove a leftover from a hard kill.
3. **Capture:** a small fixed set of buffers. Late frames are dropped and counted.
4. **Encode and write:** the video file, plus one CSV row per frame.
5. **Report:** median, p95 and p99 per stage, dropped frames and memory use.
6. **Pass test:** 10 minutes at 1920x1080 and 120 fps with moving content.
