<div align="center">
  <img src="assets/remotefull.webp" alt="Remote" width="600" />
  <h1>Remote Host and Client</h1>
  <p><em>Use your powerful computer from another one, as if you were sitting in front of it — By Woofson</em></p>
</div>

This is the part of Remote for fast streaming, made for the two things that ordinary remote
desktops struggle with: **games**, which need speed, and **CAD**, which needs sharp lines
and a working SpaceMouse. It is written from scratch in Rust, with its own protocol.

You install **Remote Host** on the computer you want to use, and **Remote Client** on the one
in front of you. They work on their own.
[Remote](https://github.com/Woofson/remote) itself is a gateway that you open in the browser.
Later, it can manage computers, users and permissions for these programs too. The video always
goes directly between your two computers.

> **Early development.** Today a Linux or Windows host can stream a virtual display to a
> client on Linux or Windows. You can use your mouse and keyboard there, and play games.
> The host's sound comes along. It has been tried on the same computer and over a wired
> network. There is no release yet.

## What it is going to do

- **Stream a desktop or game** from a Linux or Windows computer to another one, with
  picture, sound, mouse, keyboard, gamepad and clipboard text.
- **Fit your screen.** The host creates a virtual display in the size and refresh rate
  of the screen you are sitting at.
- **Keep the delay low.** Frames stay on the graphics card from capture to encoding,
  and a late frame is dropped instead of making the next ones wait.
- **Keep CAD sharp.** Full colour detail (4:4:4) for thin lines and small text.
- **Bring your SpaceMouse.** A USB gateway makes a 3Dconnexion SpaceMouse on your desk
  appear as if it were plugged into the remote computer.
- **Reach the whole computer**, including the Windows lock screen and permission
  prompts, so that you are not locked out when you are away from it.
- **Work in a browser too**, with a lighter web client for when you cannot install
  anything.

## Where it is now

| Step | State |
| --- | --- |
| Capture and encode on Linux | Done |
| Capture and encode on Windows | Done |
| Sending live video from the host | Done |
| Clients for Linux and Windows | Done |
| Mouse and keyboard on Linux and Windows hosts | Done |
| Sound from Linux and Windows hosts | Done |
| Pairing, saved machines and permissions | Done |
| Clipboard text | Done, final test of this step is next |
| Gamepad, SpaceMouse, web client | Planned |
| AMD graphics on the host | Works on Linux. First tests passed on Windows |
| Intel graphics on the host | Works on Linux, first tests passed. Windows is planned |

Capturing and encoding passed a 10-minute test with a moving test picture at 1920x1080,
without a dropped frame:

| Host | Frames per second | Typical time to encoded frame |
| --- | --- | --- |
| Linux, RTX 5090 | 120 | 2.8 ms, from when the frame was shown |
| Windows 11 virtual machine, Quadro P400 | 60 | 8.2 ms, from when it was captured |

These times do not include a network or a client. The [spec](docs/SPEC.md) has the
full plan, and the [decision documents](docs/adr/) have the details of the tests.

## Try it

This is only interesting for developers so far. You need Rust, and either
Hyprland on Linux with an NVIDIA, AMD or Intel graphics card, or Windows with one from
NVIDIA. AMD on Windows is new, and only tested on Windows 10 so far.
Intel Arc cards need Resizable BAR, which is a setting in the BIOS.
Building also needs CMake and, on Linux, clang and the development files of PipeWire.
In the code, the parts are called `flow`, which is the internal name.

```sh
cargo build --release -p flow-host
```

It records 30 seconds of a test picture to a video file, with the times of every frame
in a table next to it:

```sh
remote-host capture --test-picture --mode 1920x1080@60 --seconds 30 --output test.h265
```

To see it live, start a client on Linux or Windows. It also needs FFmpeg 9 and clang to
build. The host and the client have to get to know each other once, with a code that the host shows:

```sh
cargo build --release -p flow-client
remote-host serve --listen 0.0.0.0:47600        # on the host
remote-host pair                                # on the host, in another terminal
remote-client pair HOST_ADDRESS                 # on the client, asks for the code
remote-client connect HOST_NAME                 # from then on, this is enough
```

Instead of `remote-host pair`, you can pick "Pair a new machine" in the menu of the host's icon. Its
window shows the code, and what the new machine may do. An installed host asks for an administrator.

Without a command, `remote-client` opens a window with your machines: a click connects, and "Pair"
adds a new one. `remote-client add-to-menu` puts it into the menu of programs. The window goes away
while you are connected, and comes back afterwards. The wheel opens the settings, which
`remote-client settings` does too.

The code works once, for 2 minutes, and ends after 3 wrong tries. Nobody else can use it, not even
somebody who listens or sits in between. `remote-host pair laptop --may watch` gives the client a
name and says what it may do.

The settings have a list at the left: mouse and keyboard, appearance, this computer, and each of your
machines. The three dots beside a machine open them at its page, which has everything about it: its
name, address and icon, the size of its screen, full screen, where its sound plays, how the video is
decoded, whether copied text is shared, the highest bitrate, and a button to delete it. The arrow at the top left goes back. What you
say in the terminal comes before these.

The highest bitrate is for slow or expensive connections. It cannot go above what the host allows
(`--bitrate`), and hosts before protocol 0.11 do not know it. The protection against lost packets adds
about a quarter, and sound a little more.

"This computer" shows the key by which your machines recognise it, and can make a new one, for example
if somebody may have copied the old one. You have to pair again with every machine then. The old key
works until you remove it from the access list of each machine.

"About", at the bottom of the list or with a click on the logo, says which version this is, and how
this computer decodes. "Copy for a report" copies that for the report of a problem, without keys,
addresses and names of computers. "Made with" lists everything that is inside the program, and a
click on an entry shows its licence. The program asks nothing from the internet for this page.

The build makes that list. It stops if a library has a licence that is not approved in
`crates/licences/list.rs`, or no text of its licence.

The windows are light or dark like your desktop, and the button with the sun or moon switches. In a
terminal, `remote-client machines` lists the machines and `remote-client forget NAME` deletes one.
You can also exchange the keys by hand, with `remote-client add NAME HOST_ADDRESS HOST_KEY` on the
client and `remote-host approve` on the host.

The host's screen gets the size of your window, and follows when you change that. The button with
the screen in the toolbar opens a menu with other choices: the size of your monitor, or a fixed one.
The client remembers it for each machine. "Fit window to host", at the end of the menu, gives your
window the size of the host's screen once. A host on Windows has a list of sizes and takes the
nearest one. For one session, `--mode 1920x1080@60` sets the size too. Start with `--fullscreen`, or
press Ctrl+Alt+Shift+F to switch. The window says what it is waiting for when something takes long.
Ctrl+Alt+Shift+S shows how the
stream is doing: first small, then with all numbers, then not at all.

After disconnecting, a window that was started from the terminal stays, and its last button closes it.

### Copied text

Text that you copy on one side can be pasted on the other. It needs Hyprland or another desktop that
lets programs in the background do that, or Windows, and protocol 0.12 on both sides.

- What is copied on the host comes to you at once. What was copied there before you connected does not.
- What you copy goes to the host only while the window of the client is in use. If you copy something for
  another program, it stays on your computer until you go back to that window; then the latest text goes
  along, also if it is from before you connected.
- A text can have up to 1 MB. The client says so if one is too long. Pictures and files are not copied.
- While the host is locked, or Windows asks for permission, nothing is read there, and your text waits.
- What a password manager marks as secret is never sent. Not every one does that.
- "Copied text" in the settings of a machine switches it off, and so does `--no-clipboard` for one
  session. On the host, take the clipboard away from a client in the "Access list" or with `--may`.
- No copied text is ever written to a log.

### Icon of the host

While the host runs, its icon is next to the clock on Windows, and in the bar on Linux if the bar
shows such icons. A green light on it means that a client is connected. A click opens a menu that
says who it is, disconnects the client, or stops the host. "Access list" shows all the machines that
may connect, to rename or remove one, or to change what it may do. "About" shows the same page as in
the settings of the client: the version, this computer, and everything that is inside the host. New
icons on Windows 11 are behind the small arrow next to the clock, and can be dragged out of there.

The icon is a program of its own: if it fails, the host goes on. `--no-icon` leaves it out.

The host shows up several times in a list of running programs, and that is normal. One has the
screen, the sound, the mouse and the keyboard. One talks to the network. One shows the icon, and
one puts the screens back if the host fails.

To start the host without a terminal, add it to the Start menu, or to the menu of programs on
Linux. The options are those of `serve`:

```sh
remote-host add-to-menu --listen 0.0.0.0:47600
remote-host remove-from-menu
```

If you move the program, add it again.

### Without installing the host on Windows

`remote-host serve` works with the rights of an ordinary user. Clients then see the main screen as it
is, in its own size, and so does everybody who sits in front of it. If that screen changes, the
picture follows. The main screen has to be connected to a graphics card from
NVIDIA or AMD.

- There is no virtual display, so the picture does not have the size of the client's screen.
- Clients cannot answer prompts for permission, unlock the computer or sign in. They are told what
  the host waits for. Old clients only see a picture that stands still.
- While a window of a program that runs as administrator is in front, even if it is minimized,
  Windows takes no mouse and no keys from clients at all, not even to go to another window. Clients
  are told so. Somebody at the computer has to click on another window.
- The host does not change the firewall. Windows may ask when it starts for the first time, and only
  an administrator can allow it.

Started as administrator, `serve` makes a virtual display instead, as on Linux. For everything else,
install the host:

### Installing the host on Windows

```sh
remote-host install                             # asks for administrator rights once
remote-host uninstall
```

The host starts with Windows then, and listens on port 47600 of every network. It does not open the
firewall of Windows: allow `C:\Program Files\Remote Host\remote-host.exe` there for the computers
that should connect. `remote-host install --help` shows the options. To change them, install again.
`remote-host install --update` keeps the ones that the installed host has.

- The installed host has a key and a list of clients of its own. `--keys-from FOLDER` takes over those
  of another folder. Use the installed program to pair and to approve clients, in a terminal that runs as
  administrator.
- Stopping the host from its icon lasts until Windows starts again, or until you start **Remote Host**
  in the Start menu.
- Clients can use the mouse and keyboard in windows of administrators too.
- Nobody has to be signed in. Clients can sign in themselves, also after a restart, and can
  unlock a locked computer.
- Windows ignores Ctrl+Alt+Del from other programs, so the installer allows it for services
  (`SoftwareSASGeneration`), and uninstalling puts that back. If you or your organization have set
  it already, it stays as it is. With `--view-only` or `--no-prompts`, the installer leaves it alone.
- `C:\ProgramData\Remote Host\host.log` says what happened. Only administrators can read it.
- Uninstalling, here or in the settings of Windows, keeps the key and the clients unless you want them
  deleted.

The host runs as separate parts. The one that talks to the network can read the key and the list of
clients, but it can write no files and start no programs. The one with the picture, the sound and the
input has only the rights of the user. A manager with all rights starts them and switches the virtual
display on and off. It never talks to the network. While Windows asks for permission or is locked,
one more part with all rights shows that screen, and ends after it. While nobody is signed in, such
parts show the sign-in screen.

### Toolbar

The toolbar at the top of the window has buttons for the mouse and keyboard, the game mouse,
keys that do not reach the host in the usual way, the sound, the metrics, the size of the host's
screen, full screen, the settings, and a plug that disconnects and goes back to your machines.
Move the mouse onto a button to read what it does. What you click there never reaches the host.

- Drag it by the dots to move it. The client remembers the place. A middle click on the dots
  puts it back in the middle of the top.
- Double-click the dots to shrink it to a round button. Click that to open it again.
- **Ctrl+Alt+Shift+T** hides it and shows it again. Holding the mouse at the top edge of the
  window for a second shows it too.
- When a game holds the mouse, press Ctrl+Alt+Shift+Z first. The toolbar appears then.

### Mouse and keyboard

Your mouse and keyboard control the host while the window has them, including shortcuts such
as Alt+Tab and the Windows key. The computer in front of you keeps a few for itself, such as
Ctrl+Alt+Del on Windows. The keyboard layout is the one of the host.

Windows also keeps Windows+L, which locks the computer in front of you, and Windows+G, which
opens the Xbox Game Bar unless you remove that. The client cannot catch these two.

- The keyboard button in the toolbar locks the host, and sends Ctrl+Alt+Del and Ctrl+Shift+Esc to
  it. It shows only what the host can do: Ctrl+Alt+Del needs an installed host on Windows, and
  locking needs hyprlock on Linux.
- **Ctrl+Alt+Shift+L** locks the host too. Hosts that cannot do that get Windows+L instead, which
  only locks a Linux desktop that uses this shortcut.
- **Ctrl+Alt+Shift+Z** gives the mouse and keyboard back to your own computer. Double-click in
  the window or use the pointer in the toolbar to go back to the host. In the settings, you can change
  that to one click, or to the toolbar only.
- **Ctrl+Alt+Shift+M** switches the game mouse on or off. The client notices by itself when a game
  holds the mouse to look around. Use this if it gets that wrong.

If the connection is lost, the host lets go of every key and button after one second.

Every client that you have approved can use the mouse, the keyboard and the clipboard, unless you say
otherwise:

```sh
remote-host approve CLIENT_KEY --may watch      # it can only watch
remote-host approve CLIENT_KEY --may control    # it can use the mouse and keyboard
remote-host approve CLIENT_KEY --may clipboard  # it can share copied text, but not control
remote-host clients                             # who may do what
remote-host forget CLIENT_KEY                   # it may not connect any more
```

This also works while the client is connected. Its session ends within a second then, and it can
connect again if it still may. Start the host with `--view-only` if nobody should do more than watch.

A Linux host needs Hyprland, and the right to make a virtual keyboard. Without it, clients
that may control the computer cannot connect. Give it once, on the host:

```sh
remote-host allow-keyboard           # asks for the administrator's password
remote-host allow-keyboard --remove  # takes it back
```

This adds a small rule in `/etc/udev/rules.d`. Every program of whoever is signed in at the
computer may then act as a keyboard. Steam brings the same rule, so with Steam it works already.

The pointer is always an ordinary arrow for now, because Hyprland 0.57 does not tell what it
looks like. Games started through Xwayland, which are most Windows games, choose their size
from the virtual display. If one still has an old size saved, choose the right one once in
its settings.

While a client is connected, the host does not lock itself, sleep or switch its screens off
because nobody touches it. Locking it by hand still works, and afterwards your own settings
count again. On Linux, this works with programs that listen to Hyprland, such as hypridle.

A Windows host that is installed also shows prompts for permission and the lock screen, and you
can use them. If you unlock it or sign in that way, it locks itself again when the connection ends.
`remote-host install --lock on` makes it do that always, and `--lock off` never.

A Linux host with hyprlock also locks itself again if it was locked at any time during the
session, unless clients can only watch.

Every client that you have approved can answer such prompts. `remote-host install --no-prompts`
switches that off. Clients can use neither then, but are told about it. They cannot sign in either.
The same goes for a host that is not installed.

### Sound

What plays on the host is heard on the client, and the host's own speakers are silent
meanwhile. Linux computers need PipeWire for it.

- Start the host with `--speakers` if its own speakers should play too.
- Start the client with `--no-sound` if it should be silent. The host's speakers play then.
- The volume keys change the volume of the host while the window has the keyboard. The
  host's own speakers get their old volume back afterwards, even if the host crashes.

A Linux host has a virtual speaker called Remote Client during a connection, which is the
default one. Every connection starts with full volume.

A Windows host mutes its speakers during a connection, and Windows shows them as muted. The
connection starts with the volume that they had. Windows needs a sound device for this: if
there is none, for example because it is in a monitor that is off, the client hears nothing.

On both, a program that you have given speakers of its own keeps playing there, and the
client does not hear it.

### Windows

On Windows you also need
[Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver),
installed but disabled, with the NVIDIA card chosen in its settings. Run `remote-host` as
administrator, or install it. Your own screens go dark while it records and come back afterwards.

Programs for Windows are built on Linux, with MinGW-w64. `scripts/windows.sh` says what the
client needs for that, and which files of FFmpeg have to be next to `remote-client.exe`.
`scripts/windows-ffmpeg.sh` builds those, with nothing inside but the decoder for HEVC, and
`scripts/windows-package.sh` makes a zip file with an installer for both programs.

## Safety

Remote Host is meant for your home network or a private network such as NetBird. Do not
expose a host directly to the internet.

## Licence

Copyright (C) 2026 Bolt J Woofson. Licensed under the GNU Affero General Public
License, version 3 only: see [LICENSE](LICENSE). You may use, change and share it,
but if you pass it on, or let others use a changed version over a network, you must
share the source code under the same licence. There is no warranty.

The letters are [Inter](https://rsms.me/inter/) and [JetBrains Mono](https://www.jetbrains.com/lp/mono/),
and the icons are drawn after [Lucide](https://lucide.dev). Their licences are in `crates/flow-draw`.
Logos of operating systems belong to their owners, so none are part of this program.

`crates/flow-encode/src/nvidia/ffi.rs` is generated from NVIDIA and Khronos
headers and keeps their notices, and `crates/flow-encode/src/vaapi/ffi.rs` from those of libva.
