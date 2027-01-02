# 0004: Encoding on AMD cards with Linux

**Status:** accepted
**Date:** 2027-01-02

## Question

How does a Linux host encode on a card that is not from NVIDIA, with a bitrate that follows
the network?

## Tested

On Vulture: Radeon 680M (Rembrandt), Mesa 26.3.3, kernel 7.4.0-3-cachyos, on a hidden
Hyprland desktop of its own.

**1. FFmpeg or VA-API itself.** FFmpeg 9.1 works out the bitrate once, when the encoder
is opened (`libavcodec/vaapi_encode.c`), so a change needs a new encoder and a key frame. AMD's driver in Mesa
takes a new bitrate with any picture (`radeon_vcn_enc.c`, `need_rate_control`). Our bitrate
changes often, and a key frame each time would cost a lot of data just when there is little
room. So Flow uses VA-API itself. This also keeps FFmpeg out of the host.

**2. Changing the bitrate.** 30, 5, 60 and 15 Mbit/s one after the other, 90 pictures each,
with no key frame except the first. A strict decoder finds no errors. The average is exact,
except at 5 Mbit/s: 6.6, because pictures of pure noise cannot get any coarser.

**3. Room for the encoder (HRD).** With pictures that change completely, at 1080p60:

| Room, in average pictures | Asked for 30 Mbit/s | Asked for 15 Mbit/s | Average error of the first picture, of 255 |
| --- | --- | --- | --- |
| 2 | 37.6 | 18.4 | 3.6 |
| 1 | 37.5 | 18.3 | 3.6 |
| 0.75 | 29.9 | 15.0 | 3.8 |
| 0.5 | 30.0 | 15.0 | 4.4 |
| 0.25 | 30.0 | 15.0 | 5.7 |

Single pictures can still be much larger when everything changes at once. The driver's limit
for the size of one picture had no effect.

**4. Layouts.** AMD cards offer layouts with extra planes for compression. The capture now
asks only for those with one plane.

## Decision

- VA-API without FFmpeg, loaded when an encoder is created. We write the stream headers.
- Colours are converted by the card to BT.709 with limited range, and the stream says so.
- Room for 0.75 average pictures.
- The card that the desktop draws with decides: NVENC for NVIDIA, VA-API for all others.

## Consequences

- Intel uses the same code, but is not tested.
- The driver has to tell its HEVC abilities, which Mesa does. Older ones are refused.
- 4:2:0 with 8 bits only, as with NVENC so far.
