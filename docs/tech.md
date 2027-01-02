# The technology in Flow, explained

What the names mean, and where Flow uses them. No programming knowledge needed.
State: 2026-12-28, during milestone 4.

- **In use** means that it is built and has run on a real machine.
- **Planned** means that it is in the [spec](SPEC.md), but not built yet.

## The journey of one picture

A game or desktop at 120 pictures per second makes a new picture every 8.3 ms. Each one
goes through these steps:

| Step | What happens | Linux host (Griffon) | Windows host (Hawk, Viggen) |
| --- | --- | --- | --- |
| 1. Virtual screen | An extra screen that exists only in software | Hyprland headless output | Virtual Display Driver |
| 2. Capture | Get the finished picture | Wayland screen capture | Windows Graphics Capture |
| 3. Hand over | Pass it to the encoder without leaving the graphics card | DMA-BUF, then OpenGL and CUDA with NVIDIA, or VAAPI with AMD and Intel | Direct3D 11 |
| 4. Encode | Make it small enough for the network | NVENC or VAAPI, as HEVC | NVENC, as HEVC |
| 5. Send | Cut it into packets, encrypt, protect against loss | QUIC, Reed-Solomon | The same |

| Step | What happens | Client with NVIDIA, or with Windows | Linux client with AMD (the Z13) |
| --- | --- | --- | --- |
| 6. Decode | Turn it back into a full picture | FFmpeg with Vulkan Video | FFmpeg with VAAPI |
| 7. Draw | Put it in the window | Vulkan | Vulkan |

The client runs on Linux and Windows.

**Why the picture must stay on the graphics card:** one 1080p picture is about 8 MB. At
120 per second that is about 1 GB every second. Moving that through the computer's
normal memory and back costs time and work, so Flow avoids it from capture to encoding.

## Making video small, and big again

### Codec

The recipe for squeezing video. It mostly stores what changed since the last picture.
Both sides must know the same recipe.

| Codec | In short | In Flow |
| --- | --- | --- |
| **HEVC** (H.265) | Good quality at a low bitrate, on most graphics cards | **In use**, for everything so far |
| **H.264** (AVC) | Older and larger, but works nearly everywhere | Planned, as a fallback and for the web |
| **AV1** | Newest and smallest, needs a recent card. The RTX 5090 can make it, Hawk's P400 cannot | Planned, for games and the web |

### Keyframe

A complete picture that needs no earlier one. It is large, so Flow sends one at the
start and then only when something was lost.

### 4:2:0 and 4:4:4

How much colour detail is kept. **4:2:0** keeps full brightness but only a quarter of the
colour detail. That is fine for games and film, but thin coloured lines and text get
blurry. **4:4:4** keeps everything, which is why CAD needs it.

In Flow: 4:2:0 is **in use**. 4:4:4 is **planned** for CAD. The AMD chip in the Z13
cannot decode HEVC 4:4:4.

### NVENC

A separate part of NVIDIA cards that does nothing but encode video. It hardly slows a
game down, because the game uses other parts of the card.

In Flow: **in use** on hosts with NVIDIA. Encoding takes about 2.4 ms on the RTX 5090.

### NVDEC

NVENC's counterpart for decoding. Programs can reach it in several ways, such as through
CUDA or Vulkan Video.

In Flow: we tested it through CUDA. Decoding alone was faster that way, but decoding and
drawing together was slower than with Vulkan Video. So Flow does not use the CUDA way.

### CUDA

NVIDIA's system for letting the graphics card do general calculations, best known from
AI. It works only on NVIDIA cards.

In Flow: **in use** in one small place, on Linux hosts. It carries the picture from
OpenGL to NVENC. Flow does no calculations with it. Windows hosts do not need it, and
clients do not use it.

### VAAPI

The usual way on Linux to reach the video parts of AMD and Intel graphics.

In Flow: **in use** for decoding on Linux clients with AMD. In our tests it was steadier there than
Vulkan Video. Decoding with Intel should work the same way, but is not tested. Also **in use** for encoding
on Linux hosts with AMD: about 4 ms for a 1080p picture on the Radeon 680M in the Z13. Flow
talks to VAAPI itself there, because FFmpeg cannot change the bitrate during a stream. Encoding with Intel uses the same code: about 3 ms
for a 1080p picture on the Arc A310, with Resizable BAR on. Without it, Intel's driver crashed at times.

### AMF and QSV

The makers' own video systems: **AMF** from AMD, and **QSV** (Quick Sync) from Intel.

In Flow: AMF is **in use** on Windows hosts with AMD graphics: about 2 ms for a 1080p picture
on the RX 7800 XT. QSV is **planned**, for Windows hosts with Intel graphics.

### FFmpeg

A well-known free library that reads and writes nearly every video format. It can use the
graphics card in many ways, including Vulkan Video and VAAPI.

In Flow: **in use** in the client, for decoding. The host does not need it.

### Software decoding

The processor decodes the video, not the graphics card. It works for nearly everything,
but it is slower and keeps the processor busy.

In Flow: **in use** as a fallback, if the graphics card cannot decode the video. The window
says so when that happens.

## Graphics

### Vulkan and Vulkan Video

**Vulkan** is a modern way for programs to use any graphics card, on Linux and Windows.
**Vulkan Video** is its addition for video.

In Flow: both are **in use** in the client. Vulkan draws the picture on every make of
card. Vulkan Video decodes on NVIDIA and on Windows, and is the reserve on Linux if a
computer has no VAAPI.

### OpenGL and EGL

**OpenGL** is the older relative of Vulkan. **EGL** connects it to the rest of the system.

In Flow: **in use** on Linux hosts. They take the captured picture and copy it, still on
the card, into a form that CUDA accepts.

### Direct3D 11

Microsoft's graphics system, part of DirectX.

In Flow: **in use** on Windows hosts. NVENC accepts its pictures directly, so CUDA is not
needed there.

### DMA-BUF and GBM

**DMA-BUF** is Linux's way for programs to share a picture on the graphics card by passing
a ticket instead of copying the picture. **GBM** reserves the space for it.

In Flow: **in use** on Linux hosts, between Hyprland and our capture.

### Wayland and Hyprland

**Wayland** is the modern Linux system for windows and screens. **Hyprland** is a desktop
that uses it.

In Flow: **in use**. Hyprland makes the virtual screen, and an official Wayland addition
(`ext-image-copy-capture`) delivers the pictures. The client window uses Wayland too.

### Windows Graphics Capture and Desktop Duplication

Two ways in Windows to get a picture of the screen.

In Flow: Windows Graphics Capture is **in use**. Desktop Duplication reached only about
5 pictures per second on Hawk, so we dropped it. The spec keeps it as a possible fallback.

### Virtual Display Driver

An existing, signed driver that gives Windows a screen without a real monitor.

In Flow: **in use** on Hawk and Viggen. It is switched on only during a session.

## The network

### UDP and QUIC

**UDP** sends packets without checking whether they arrive. **QUIC** is built on UDP and
adds encryption and, where wanted, guaranteed delivery. Modern websites use it too.

In Flow: QUIC is **in use** for everything. Control messages are guaranteed. Video is not,
because a picture that arrives late is worth less than the next one.

### Reed-Solomon

A calculation that adds spare packets, so that lost ones can be worked out again without
asking. It also lets scratched CDs play.

In Flow: **in use** for video.

### Congestion control

Decides how fast to send, so that the network does not clog up.

In Flow: **in use**, and written by us. The standard one lost most pictures in our test
with 2% packet loss. Ours lowers the video quality before a queue builds up.

### NetBird

A private network between your own computers over the internet, built on **WireGuard**.

In Flow: not part of it. It is the intended way to reach a host from outside the home.
A real test of Flow over NetBird is **planned** (milestone 7).

## Security

### ML-KEM and X25519

They let two computers agree on a secret while others listen. **X25519** is today's
standard, and **ML-KEM-768** is made to withstand future quantum computers.

In Flow: **in use**, always both together. There is no weaker fallback.

### ML-DSA-65

A digital signature that also withstands quantum computers. It proves that a computer is
the one it claims to be.

In Flow: **in use**. Each host and client has its own key. People see only a short form of
it, the **fingerprint**.

### SPAKE2

A safe way to pair two computers with a short code that nobody can guess afterwards.

In Flow: **planned** (milestone 5). Until then, a client's key is approved by hand.

## Sound, input and USB

| Name | What it is | What it is for in Flow | State |
| --- | --- | --- | --- |
| **Opus** | A sound codec with very little delay | Sending the sound, in pieces of 5 ms | In use |
| **PipeWire** | The sound system in modern Linux | A virtual speaker on Linux hosts, and playing on Linux clients | In use |
| **WASAPI** | The sound system in Windows | Getting the sound on Windows hosts, and playing on Windows clients | In use |
| **uinput** | Lets a program act as a keyboard, mouse or gamepad on Linux | The keyboard on Linux hosts | In use |
| **SendInput** | The same in Windows, for mouse and keyboard | Input on Windows hosts | In use |
| **USB/IP** | Carries a USB device over the network | The SpaceMouse on the CAD computer | Planned |

Every packet of sound also repeats the piece before it, so a single lost packet is not heard.
The client keeps a few milliseconds of sound ready, and more if the network is uneven. The
clocks of two computers never run equally fast, so it also plays a tiny bit faster or slower,
by at most 0.3 %, which nobody hears.

## The web client

All of this is **planned** (milestone 8).

| Name | What it is | What it is for in Flow |
| --- | --- | --- |
| **WebTransport** | QUIC for web pages | The connection to the host |
| **WebCodecs** | Lets a web page use the browser's video decoder | Decoding the video |
| **WebAssembly** | Runs code from languages such as Rust in a browser | Using the same message code as the other clients |

## What Flow is built with

- **Rust:** the programming language. It rules out many common mistakes with memory, which
  matters for a program that takes data from the network.
- **Crate:** Rust's word for a building block. Flow's own ones start with `flow-`.

| Building block | Job |
| --- | --- |
| `flow-proto` | The messages, and Reed-Solomon |
| `flow-core` | Connection, security, network speed and measurements |
| `flow-platform-linux`, `flow-platform-windows` | Virtual screen and capture |
| `flow-encode` | NVENC with CUDA and OpenGL, and VAAPI |
| `flow-decode` | FFmpeg, Vulkan and VAAPI |
| `flow-host`, `flow-client` | The two programs that you start, called `remote-host` and `remote-client` |

## Words in the measurements

- **ms:** a millisecond, a thousandth of a second.
- **Median:** half of the pictures were faster than this, half were slower.
- **p95 and p99:** 95% or 99% of the pictures were at least this fast. They show the
  stutters that an average hides.
- **Mbit/s:** how much data goes over the network. 8 Mbit/s is 1 MB per second.

## Which method on which make

| Make | Encoding on the host | Decoding on a Linux client | Decoding on a Windows client |
| --- | --- | --- | --- |
| **NVIDIA** | NVENC, in use | Vulkan Video, in use | Vulkan Video, in use |
| **AMD** | VAAPI on Linux, in use. AMF on Windows, in use | VAAPI, in use | Vulkan Video, in use |
| **Intel** | VAAPI on Linux, in use. QSV on Windows, planned | VAAPI, built but not tested | Vulkan Video, not tested |

The measurements behind these choices are in [adr/](adr/): capture on
[Linux](adr/0001-linux-capture-path.md) and [Windows](adr/0002-windows-capture-path.md),
and [decoding](adr/0003-client-decoding.md).
