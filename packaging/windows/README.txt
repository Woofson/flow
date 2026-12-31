Remote for Windows, pre-release
By Woofson. https://github.com/Woofson/flow

INSTALL
1. Extract the whole zip file: right-click it, "Extract All".
2. Double-click Install.cmd and answer the questions.
   Windows may warn, because these programs are not signed yet:
   "More info", then "Run anyway".
To update, close Remote Client and do the same with the newer zip file.
Keys, machines and settings stay.

REMOTE CLIENT: use other computers from this one
  Installed for your own user, without an administrator. It can open each
  time you sign in, if you want that.

REMOTE HOST: let others use this computer
  Starts with Windows, and has an icon next to the clock. It needs
  - an administrator to install it
  - an NVIDIA graphics card (AMD and Intel come later)
  - the Virtual Display Driver, installed but disabled, with the NVIDIA card
    chosen: https://github.com/VirtualDrivers/Virtual-Display-Driver
  The installer can let computers of your local network through the firewall
  of Windows, and asks you first.

CONNECT
1. On the host, click the icon next to the clock and choose to pair.
   It shows a code.
2. In Remote Client, add the machine with its address and that code.

REMOVE
  Double-click Uninstall.cmd, or use "Installed apps" in the settings of
  Windows. Keys and settings stay. Uninstall.cmd also removes the rule in the
  firewall; "Installed apps" does not.

LICENCES
  Remote is free software under the AGPL-3.0, without warranty, see
  files\LICENSE.txt. "About" lists what is inside. Remote Client uses FFmpeg
  9.1 (https://ffmpeg.org) under the LGPL 2.1 or later, see
  files\FFmpeg-LICENSE.txt. It has only the decoder for HEVC, and
  scripts/windows-ffmpeg.sh in our source code builds it.
