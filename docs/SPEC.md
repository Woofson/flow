# Remote Flow spec

Dec 22, 2026 · By Bolt J Woofson

Remote Flow is a self-written, low-latency streaming system for games and CAD. It extends Remote, and it also runs on its own. It has its own protocol, host agents and native clients for Linux and Windows, a lighter web client, and a USB gateway for a 3Dconnexion SpaceMouse. When Remote is present, it organises hosts and users but never carries the video.

## Scope

Version 1 streams a full desktop or game from a Linux or Windows host to a native or web client, with a SpaceMouse working on the remote machine.

**In version 1**

- Host agent for Linux (Hyprland first) and Windows 11
- Native client for Linux and Windows
- Web client with reduced performance, for desktop work and simpler games
- Video, audio, mouse, keyboard, gamepad and clipboard text
- A virtual display that matches the client's resolution
- USB gateway for allowlisted devices, tested with a 3Dconnexion SpaceMouse
- Standalone use, with pairing and settings on each host; Remote adds central hosts, users, permissions and wake-up

**Not in version 1**

- Moonlight, Sunshine or Artemis compatibility
- Hosts exposed directly to the internet; use the LAN or NetBird
- Self-written kernel drivers or cryptography
- Android app, macOS, HDR, microphone and several viewers on one session
- Replacing RDP and VNC in Remote; they stay for quick browser access

## Architecture

Clients connect straight to hosts. Remote is optional: when used, it handles login and permissions, then steps out of the way.

```mermaid
flowchart TB
    R["Remote (optional)<br/>Users, hosts, permissions, wake-up<br/>Signs session tokens, carries no media"]
    subgraph CM[Client machine]
        W["Web client<br/>WebTransport and WebCodecs<br/>Lighter use, no USB gateway"]
        N["Native client<br/>Linux and Windows<br/>Full speed, with USB gateway"]
    end
    subgraph HM[Host machines]
        L["Linux host agent<br/>Griffon, RTX 5090"]
        X["Windows host agent<br/>Hawk, Quadro P400"]
    end
    S[SpaceMouse] --> N
    CM <-->|"Direct QUIC: video, audio, input, USB"| HM
    CM <-.->|"log in, pick host, get token"| R
    R <-.->|"wake-up, status, public key"| HM
    X --> C[CAD sees it as a local device]
```

Without Remote, native and web clients pair with each host directly. Every feature except central management must work that way. A running session never depends on Remote.

## Protocol

One protocol serves every client. Native clients use raw QUIC and the web client uses WebTransport, which runs over QUIC. Message formats are identical on both.

| Channel | Transport | Carries |
| --- | --- | --- |
| Control | Reliable stream | Handshake, capabilities, display mode, bitrate, errors |
| Clipboard | Reliable stream | Copied text, behind everything else |
| Video | Datagrams | Encoded frames, split into packets with error correction |
| Audio | Datagrams | Opus frames of 5 ms; each packet repeats the one before |
| Input, critical | Reliable stream | Keys, mouse buttons, gamepad buttons |
| Input, motion | Datagrams | Mouse movement and stick positions; newest wins |
| USB | One reliable stream per device | USB/IP traffic |
| Stats | Reliable stream | Loss, round-trip time and timing per stage |

**Rules**

- **Versioning:** the handshake exchanges major and minor versions plus a capability list. A different major version refuses with a clear message. Unknown message types are skipped.
- **Size:** the client may ask for another screen size while video runs, if the host says that it can do that. Only the newest wish counts, and the host answers with the size it really has.
- **Highest bitrate:** the client may name a limit for the video, before the video starts and at any time while it runs, if the host says that it knows this. The lower of this limit and the one of the host counts, and the host never goes below 1 Mbit/s because of a client. It is a limit for the encoder: error correction and sound come on top.
- **Lock and Ctrl+Alt+Del:** the computer in front of the user keeps these keys for itself, so the client asks the host with a message. The host says which of them it can do, and ignores clients that may only watch.
- **Clipboard:** text only, up to 1 MB, on a stream that the client opens if both sides offer this. The client says first, and whenever that changes, whether it wants the texts of the host. A long text goes in small pieces with pauses, so that pictures, keys and sound are not late. The host tells what is copied during the session, and the client only while its window is in use. Nothing is read or pasted while the host is locked or shows a permission prompt, and texts that are marked as secret stay where they are. The network part sends nothing to clients without the right, and never reads what they send.
- **Video packet header:** stream ID, frame number, packet index, packet counts, frame type, capture timestamp and profile flags.
- **Packet size:** start at 1,100 bytes of payload so packets fit inside NetBird's WireGuard tunnel, then raise it if the path allows.
- **Loss:** Reed-Solomon error correction first. If a frame is still lost, the client asks for recovery and the host encodes from an older good frame, or sends a keyframe.
- **Late data:** a frame that misses its slot is dropped, never queued.
- **Congestion:** QUIC datagrams are subject to congestion control, so the host needs a controller tuned for low delay. It adjusts the encoder bitrate before queues build up.
- **Untrusted input:** every parser has length limits and a fuzz test.

## Host agent

The host is one Rust codebase with a shared core and a thin backend per platform. Sessions, bitrate control, error correction and pairing exist only once.

| Part | Linux | Windows |
| --- | --- | --- |
| Capture | Wayland screen capture into GPU buffers | Windows Graphics Capture, with Desktop Duplication as fallback |
| Virtual display | Hyprland headless output | Virtual Display Driver, an existing signed driver |
| Encoding | NVENC, then VAAPI | NVENC, then AMF and QSV |
| Audio | PipeWire virtual sink | WASAPI loopback |
| Mouse and keyboard | Hyprland's virtual pointer for the mouse, uinput for the keyboard | SendInput |
| Gamepad | uinput | Existing signed virtual gamepad driver |
| USB | Kernel USB/IP (`vhci_hcd`) | usbip-win2 |
| Runs as | Normal user; full level adds a small root helper | Normal user; full level adds a small system service |

**Requirements**

- Frames stay on the GPU from capture to encoder. A CPU copy is a logged fallback, never silent.
- The virtual display is created on connect and removed on disconnect, including after a crash.
- Physical monitors and their workspaces are unchanged after a session.
- On Windows, the virtual display is the only one during a session. A slower screen next to it would slow the capture down. Something outside the host process restores the old screens after a crash.
- Hosts and clients work with NVIDIA, AMD and Intel graphics. Each one counts as supported only after a test on a real machine.
- When the connection drops, all held keys and buttons are released.
- On Windows, the UAC prompt, the lock screen and the sign-in screen can be seen and controlled. That needs the full level below.

**Two levels of rights**

The host works without administrator or root rights, and does more if it is installed with them once.

| | Simple | Full |
| --- | --- | --- |
| Setup | Start it as a normal user | Install once as administrator or root |
| Streams | The screens that are there; on Hyprland also a virtual display | Also a virtual display on Windows |
| Mouse and keyboard | Yes, except in Windows programs that run as administrator | Everywhere |
| Lock screen, sign-in screen and UAC prompt on Windows | No | Yes |
| Gamepad and USB devices | No | Yes |

- The part that talks to the network never has administrator or root rights, at either level.
- That part is a program of its own. It has the key of the host and the list of clients, and sees only encoded pictures. The part with the screen checks everything that it says, as if it came from the network.
- On Windows, the full level is a service that Windows starts, the manager. It starts the network part with an account that can write nothing and start nothing, and the part with the screen with the rights of the user who is signed in. Neither can change the other, the manager or the installed program.
- The manager starts one more part while Windows shows a permission prompt or the lock screen, because only the system itself can see those. It can start nothing, and has its own two pipes to the network part, so what is typed there never reaches the part of the user. The network part shows its pictures instead of the others until it ends. Installing with `--no-prompts` leaves it out.
- While nobody is signed in, a sign-in part of the system itself takes the place of the user's part. It only sets up the virtual display, and the part above shows the sign-in screen. The network part keeps running when somebody signs in or out, so the client stays connected. There is no sound before that. If a client was connected when somebody signed in, or up to a minute before, the computer is locked after the session, or after 15 seconds if no client comes, unless `--lock off` was chosen. The same goes for another user who gets the screen that way without the sign-in screen. The manager remembers it until the computer was locked, also if a part fails before that. With `--no-prompts`, clients hear that nobody is signed in.
- A host that was locked during a session, and is not at its end, is locked again. On Windows, the option `--lock` makes that always or never. On Linux, this needs hyprlock. The host locks only after the virtual display is gone, because a lock that starts while it goes away can stay incomplete, and then checks that the desktop is really locked.
- Without installation, a Windows host shows the main screen as it is. The client hears the real size, which can change during a session, and is told when a prompt or the lock screen covers the desktop, or when a program of an administrator in front keeps the mouse and keyboard from working. Choosing between several screens comes later.
- A small helper does only what needs the rights: switch the virtual display, create input devices, attach USB devices, and reach the lock screen and UAC prompt. It takes a short list of fixed commands from the local host only, and checks each one.
- The host says which level it runs at, and what is missing because of it.
- Streaming a normal screen can be slower than a virtual display, for example if that screen does not run on the graphics card that encodes. The host says so.

## Clients

The native client is the full product. The web client covers convenience and lighter use.

| Feature | Native | Web |
| --- | --- | --- |
| Decoding | Hardware, with software fallback | WebCodecs, whatever the browser offers |
| Colour | 4:2:0 and 4:4:4 | 4:2:0; 4:4:4 only if the browser reports it |
| Target | Up to the display's refresh rate | 1080p at 60 fps |
| Pointer lock and gamepad | Yes | Yes, through browser APIs |
| System shortcuts | All, including Super and Alt+Tab | Only what the browser allows |
| USB gateway | Yes | No |
| Works without Remote | Yes, for paired hosts | Yes, from a page the host serves |

**Web requirements**

- Current desktop Chrome, Edge, Firefox and Safari have [WebCodecs](https://caniuse.com/webcodecs). Safari needs macOS or iOS 26.4 for [WebTransport](https://echo.semantic-ui.com/compat). Firefox for Android has no WebCodecs.
- The page checks for support first and says what is missing. Inside Remote, it offers RDP or VNC instead.
- The browser connects straight to the host, because ordinary reverse proxies generally cannot forward WebTransport.

**Native requirements**

- An on-screen overlay shows latency per stage, loss, bitrate and codec. Ctrl+Alt+Shift+S switches it from off to small, to full, and off again.
- A client that cannot show every picture asks the host for every second one, or every fourth, but not for fewer than 24 per second. When it has had room for a while, it asks for more again. It tells the user, and never changes the size of the picture by itself.
- A key combination always releases the mouse and keyboard. Ctrl+Alt+Shift+F switches full screen on and off.
- A toolbar like the one of Remote does the same with the mouse, and also switches the sound off and disconnects. It can be moved, hidden and shrunk to a button. Clicks on it never reach the host, and drawing it never holds up the video.
- The settings have a window of their own, which opens from "Machines" and from the toolbar. It is a program of its own, and saves every choice at once. It is laid out like the settings of Remote and Brum: a list of pages at the left, with a page for each machine, and everything about the chosen one beside it. No page leads to more settings. While it is open, "Machines" is away, as during a connection, so that there is one window at a time. An arrow goes back. In the toolbar, a pulled plug disconnects, and "Machines" comes back; the only X is the one of a title bar. Windows gives every window a title bar. On Linux, the user chooses: like the desktop, always, or never. With "always", "Machines" and the settings draw one themselves; the picture of a host has the toolbar instead. The user chooses how the host gets the mouse and keyboard again: with one click in the picture, a double click (the usual), or only with the toolbar. The theme follows the desktop, or is always light or dark.
- The settings also have a page about the program: its version and the source code it was built from, the author, the licence, this computer, and what the hosts spoke at the last connection. It asks nothing from the internet; a button opens the source code in the browser. Another one copies the technical part for a report of a problem, without keys, addresses and names of computers. On Linux, a small program of ours hands out what was copied until something else is copied, because Wayland has no other place for it.
- The page about the program also lists everything that is inside it, with the full text of each licence. The build makes the list from what Cargo knows, and stops at a library with a licence that nobody has approved, or without a text of it. It also stops if a text inside a library is stricter than what the library says. Fonts, icons, FFmpeg, and what the compilers put in are added by hand in `crates/licences`.
- The host has an icon next to the clock, or in the bar. It shows whether a client is connected, disconnects it, and stops the host. Its menu also opens the "Access list", a window with the machines that may connect, where they can be renamed and removed, and where their rights can be changed. That ends a running session if it matters for it. "About" opens the same page about the program as in the client, with what is inside the host, and never asks for an administrator. The icon runs as a program of its own, so that it cannot disturb the stream.
- The saved hosts have a window of their own, called "Machines". The picture of a host opens in another window and another program, so that the list cannot disturb the video. The list goes away while connected and comes back afterwards, with the reason if the connection was lost. A client that was started from a terminal shows the logo on a dark background after disconnecting.
- Each host has a page in the settings, which the three dots in "Machines" open. It changes the name, address and icon, deletes the host after asking, and has settings for this host alone: the size of its screen, which the toolbar changes too, whether the picture begins in full screen, where the sound plays, how the video is decoded, and the highest bitrate. The bitrate counts at once, also while connected, and the others from the next connection. For a host that is too old for the bitrate, that choice is greyed out; the client remembers this from the last connection. If this computer cannot decode as chosen, the client says so and decodes as usual. If a host answers with another key than the saved one, the client does not connect, says so, and offers to pair again.
- A host gets an icon by its system, or the one that the user picks. The icons are common ones: logos of systems belong to their owners, and are not part of the program. The host tells approved clients what runs on it, such as "Windows 11".
- All windows have the themes "Amber Charcoal" and "Amber Zink" of Remote and Brum. They follow the desktop, until the user picks the other one.
- The window opens at once. When something takes long or goes wrong, it says what, in plain words.
- Messages, colours, icons and sizes are those of Remote and Brum: short messages at the top, and a card in the middle for longer waits.
- Clients report their decoders at connect, and the host never sends a format the client cannot decode.

## USB gateway

The gateway makes a SpaceMouse on the client appear as a locally plugged-in device on the host. The normal 3Dconnexion driver and CAD plug-ins then work unchanged. It uses USB/IP, carried inside the encrypted session.

| Side | Linux | Windows |
| --- | --- | --- |
| Client shares the device | Kernel `usbip_host` | usbipd-win |
| Host receives the device | Kernel `vhci_hcd` | usbip-win2 |

**How a session works**

1. The client lists USB devices that match the allowlist.
2. The user, or a saved rule, attaches the SpaceMouse to the session.
3. The client detaches it from the local system and shares it on localhost only.
4. Client and host agents bridge that local connection over the session's USB stream.
5. The host attaches the device and Windows loads the 3Dconnexion driver.
6. On disconnect, the host detaches it and the client gives it back to the local system.

**Requirements**

- Raw USB/IP has no encryption, so its port is never reachable from the network.
- The allowlist matches vendor and product ID per host and per user. 3Dconnexion's vendor ID is `256f`. The default is deny.
- Storage devices and security keys are blocked unless allowed one by one.
- One owner at a time: a device is either local or on one host.
- After a dropped connection or crash, the device is back on the client within 5 seconds, without replugging.
- Ordinary mice, keyboards and gamepads use the input channel instead.

**Windows notes:** usbip-win2 drivers are [WHLK-certified or attestation-signed](https://winget.ragerworks.com/package/vadimgrn.usbip-win2), so test mode is not needed for those releases. The project advises a restore point first, and its installer briefly restarts USB 3.0 hubs. Snapshot Hawk before installing it.

## Profiles and targets

Games need speed and CAD needs sharp lines, so each session picks a profile. All numbers here are starting targets, to be adjusted after the first measurements.

| Setting | Game | CAD | Web |
| --- | --- | --- | --- |
| Colour | 4:2:0 | 4:4:4 | 4:2:0 |
| Codec order | AV1, HEVC, H.264 | HEVC 4:4:4, then 4:2:0 | AV1, H.264 |
| Frame rate | 120 fps or more | 60 fps | 60 fps |
| When bandwidth drops | Lower quality first | Lower frame rate first | Lower quality first |
| Still picture | No special handling | Refines until visually lossless | No special handling |

The CAD profile uses HEVC because NVENC encodes AV1 in 4:2:0 only. The RTX 5090, RTX A4000 and Quadro P400 all [encode HEVC in 4:4:4](https://developer.nvidia.com/video-encode-and-decode-gpu-support-matrix-new). Only the 5090 of the three encodes AV1.

**Latency budget, wired LAN, 1080p at 120 fps**

| Stage | Target (ms) |
| --- | --- |
| Capture | 2 |
| Encode | 5 |
| Network and reassembly | 2 |
| Decode | 4 |
| Present | 8 |
| **Total added** | **21** |

**Other targets**

- Stable for 4 hours with no growing delay or memory use
- Playable at 2% random packet loss
- Picture within 2 seconds of pressing connect
- 95% of frames inside the budget, not just the average

## Security

A paired client controls the whole machine, so every connection is encrypted and authenticated on both sides. The system is reached over the LAN or NetBird only.

**Two ways in**

- **Through Remote:** the user logs in to Remote and picks a host. Remote signs a token tied to that user, host and client key. It works once and expires after 60 seconds.
- **Direct pairing:** the host shows a short code, and the client enters it. A password-authenticated key exchange, such as SPAKE2, stops the code from being guessed offline. After that, both sides remember each other's keys. The exchange includes the keys of both sides, so a computer in between cannot pass it on. The part that shows the code also checks it: the network part passes the messages on, and never learns the code.

**Requirements**

- Only quantum-resistant cryptography is accepted, without a fallback. The key exchange is X25519 combined with ML-KEM-768, so a session that is recorded today stays secret. The keys that identify computers are ML-DSA-65. People and lists use their fingerprint, the SHA-256 of the public key.
- Browsers decide for themselves what they support. Before the web client is built, check which ones can do this.
- Hosts linked to Remote hold only its public key, so a stolen host cannot create tokens.
- Permissions are separate per user and host: view, input, clipboard, USB, and starting programs. The network part offers a client only what it may do, and drops everything else that it sends. A change of the permissions ends a running session, and the client can connect again with the new ones.
- A code has 6 digits, works once, and ends after 2 minutes or 3 wrong tries. While the host shows none, it answers only clients that it knows. On an installed Windows host, only an administrator can pair.
- Revoking a client ends its running sessions immediately.
- A client can get a new key in its settings, but not while it is connected or pairs. The new key takes the place of the old one in one step, so that there is always a whole key. No host is told: each of them keeps the old key until somebody removes it there, and the settings say so.
- The host shows a visible sign while someone is connected.
- Connections, denials and USB attachments go to an audit log. Keystrokes and clipboard contents are never logged.

**Web certificates:** a browser needs either a publicly trusted certificate for the host, or a pinned certificate hash. Pinned certificates may be [valid for 14 days at most](https://echo.semantic-ui.com/compat). Hosts therefore renew their own automatically, and the page that starts the session, from Remote or the host, supplies the current hash. The page itself must be served over HTTPS.

## Code layout

The project is one Cargo workspace. Platform code sits behind traits, and the shared core never contains an operating-system check.

Every crate name starts with `flow-`, so `proto` is published in the workspace as `flow-proto`. The binaries are `remote-host` and `remote-client`: Flow is the name of the project and its protocol, and people see the name Remote. No crate may depend on Remote.

| Crate | Contents |
| --- | --- |
| `proto` | Message formats, versioning, error correction. No I/O |
| `core` | Sessions, bitrate control, pairing, stats, and the platform traits |
| `pake` | The exchange for the pairing code: SPAKE2 of AWS-LC, and nothing else |
| `platform-linux` | Capture, display, audio, input and USB for Linux |
| `platform-windows` | The same traits for Windows |
| `draw` | Shapes, letters and colours for the windows of the host and the client |
| `encode` | NVENC, VAAPI, AMF and QSV behind one trait |
| `decode` | Decoding and drawing for the native client, with FFmpeg and Vulkan |
| `host` | Host agent binary |
| `client` | Native client binary: connection, window, input capture |
| `client-web` | Web client; `proto` compiled to WebAssembly plus TypeScript |
| `usb-gateway` | Allowlist, USB/IP bridge, device recovery |
| `bench` | Latency and packet-loss test tools |

**Rules**

- Every commit builds for Linux and Windows.
- `proto` has unit tests, saved sample packets and fuzz tests. An old sample that stops parsing fails the build.
- Unsafe code lives only in the platform, encode, decode and `pake` crates, with a comment explaining why it is sound. `pake` is an exception because the safe library has no function for the exchange.
- QUIC, TLS, cryptography and Opus come from established libraries.

## How the work is done

The codebase has one writer. Two local models on Griffon review risky parts and advise, but do not edit files.

| Who | Does |
| --- | --- |
| Bolt J Woofson | Decides scope, runs hardware tests, approves merges and driver installs |
| Developer | Plans, writes code and tests, reviews the whole branch before a merge, fixes findings |
| Qwen3.8 27B and Gemma 4 31B, local | Review risky parts only: code that reads network data, unsafe code, keys and access rights |

**For each change**

1. The developer opens an issue with the goal and the pass test.
2. The developer writes the change on a branch, with tests.
3. The developer reviews the whole branch separately, and runs tests that try to break it: bad data, lost connections, long runs, demanding pictures.
4. If the change touches a risky part, Qwen and Gemma review it one after the other, without seeing each other's answer.
5. The developer checks each finding against the code, then fixes it or records why it is wrong.
6. Bolt J Woofson runs the hardware test and merges.

## Milestones

Each milestone ends with a test that passes or fails. The next one starts only after a pass.

| No. | Milestone | Passes when |
| --- | --- | --- |
| 0 | SpaceMouse trial with existing USB/IP tools, Griffon to Hawk over RDP | The CAD program on Hawk navigates smoothly for 30 minutes |
| 1 | Capture to file on Griffon | A headless output records 10 minutes at 1080p120 with per-frame timing and no CPU copies |
| 2 | Capture to file on Hawk | The same test runs on the Quadro P400 at 1080p60 in HEVC, with no trait changes that break Linux |
| 3 | Video to the native client | Both hosts stream to Linux and Windows clients for 1 hour, including a Linux client that decodes on the Z13's AMD chip. Intel is tested too if there is a machine for it |
| 4 | Input and audio | A game is playable, and latency is measured against the budget |
| 5 | Pairing, permissions and clipboard text | Pairing works without Remote, an unpaired client gets nothing, revoking ends a live session, and text can be copied both ways by clients that may |
| 6 | USB gateway, gamepad and CAD profile | The SpaceMouse works in CAD on Hawk and returns after a pulled network cable, and a gamepad works in a game on both kinds of host |
| 7 | Bad networks | A session over NetBird stays usable at 2% loss |
| 8 | Web client | 1080p60 in Chrome and Firefox for 1 hour, from a page the host serves |
| 9 | Remote integration | A user logs in to Remote, clicks a host and is connected, on web and native |
| 10 | AMD and Intel hosts | Milestone 1's test passes on Linux with VAAPI, first on the Z13 at 1080p60, then on an Intel machine. It can start any time after milestone 3. AMF and QSV on Windows wait for a test machine |

Milestones 0, 1 and 2 carry the most technical risk, so they come first.

## Open questions

- [ ] What is Remote built with, and how does it handle login today?
- [ ] Which SpaceMouse model is it, and which CAD programs must it work in?
- [x] Can the Z13's graphics chip decode HEVC 4:4:4 in hardware? No, tested 2026-12-24 with VAAPI and Vulkan Video. CAD there falls back to software decoding or 4:2:0.
- [ ] Should the Z13 also be a host, or only a client?
- [ ] Which machines can test Intel, and AMD on Windows? The Z13 runs only Linux.
- [ ] Does Hawk stay on the Quadro P400, or should CAD move to a stronger GPU?
- [ ] Which existing Windows gamepad driver is still maintained and signed?
- [x] Is it private, or open source, and under which licence? Open source under AGPL-3.0, decided 2026-12-23.

## Sources

- [usbip-win2 package page](https://winget.ragerworks.com/package/vadimgrn.usbip-win2): driver signing and install warnings
- [NVIDIA encode and decode support matrix](https://developer.nvidia.com/video-encode-and-decode-gpu-support-matrix-new): codecs per GPU
- [WebTransport compatibility notes](https://echo.semantic-ui.com/compat): Safari versions and certificate limits
- [Can I use: WebCodecs](https://caniuse.com/webcodecs): browser support
