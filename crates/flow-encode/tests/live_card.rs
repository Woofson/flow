//! Encodes demanding pictures on a real card that is not from NVIDIA, and checks the video by
//! decoding it with ffmpeg:
//!
//!     cargo test --release -p flow-encode --test live_card -- --ignored --nocapture
//!
//! On Linux it needs no desktop, and `FLOW_CARD` chooses a card other than
//! `/dev/dri/renderD128`. On Windows somebody has to be signed in, and `ffmpeg.exe` may be next
//! to the test.
#![cfg(any(target_os = "linux", windows))]

#[cfg_attr(target_os = "linux", path = "memory/linux.rs")]
#[cfg_attr(windows, path = "memory/windows.rs")]
mod memory;

use std::{
    io::Write,
    process::{Command, Stdio},
    time::Instant,
};

use flow_core::{
    display::DisplayMode,
    encode::{Encoder, EncoderConfig},
};
use memory::{Card, Image, Memory, OtherEncoder};

const MBIT: u32 = 1_000_000;

fn config(mode: &str, mbit: u32) -> EncoderConfig {
    EncoderConfig {
        mode: mode.parse::<DisplayMode>().unwrap(),
        bits_per_second: mbit * MBIT,
    }
}

/// Pictures in the memory of the card. The top half moves smoothly. The bottom half is made of
/// small squares in random colours, which move too, or are new ones in every picture if it
/// shall be `hard`.
struct Pictures {
    images: Vec<Image>,
    /// Blue, green, red and nothing for every pixel, as they were drawn.
    pixels: Vec<Vec<u8>>,
    _memory: Vec<Memory>,
}

fn pictures(card: &Card, mode: &str, count: usize, hard: bool) -> Pictures {
    let mode: DisplayMode = mode.parse().unwrap();
    let (w, h) = (mode.width(), mode.height());
    let mut all = Pictures {
        images: Vec::new(),
        pixels: Vec::new(),
        _memory: Vec::new(),
    };
    for index in 0..count {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let (x, far) = (x + index as u32 * 12, y + index as u32 * 4);
                let (green, blue) = ((x & 255) as u8, (far & 255) as u8);
                let noise = (x / 8).wrapping_mul(7919) ^ (far / 8).wrapping_mul(104_729);
                let noise = noise ^ if hard { index as u32 * 15_485_863 } else { 0 };
                let noise = (noise.wrapping_mul(2_654_435_761) >> 24) as u8;
                pixels.extend(match y < h / 2 {
                    true => [blue, green, green / 2 + blue / 2, 0],
                    false => [blue, noise / 2 + green / 2, noise, 0],
                });
            }
        }
        let (image, memory) = card.picture(index, (w, h), &pixels);
        all.images.push(image);
        all.pixels.push(pixels);
        all._memory.push(memory);
    }
    all
}

/// Decodes the video strictly. Returns the pixels of all pictures.
fn decode(video: &[u8], size: usize) -> Vec<Vec<u8>> {
    let mut ffmpeg = Command::new("ffmpeg")
        .args(["-v", "warning", "-xerror", "-err_detect", "explode"])
        .args(["-f", "hevc", "-i", "-", "-fps_mode", "passthrough"])
        .args(["-f", "rawvideo", "-pix_fmt", "bgr0", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = ffmpeg.stdin.take().unwrap();
    let video = video.to_vec();
    let writer = std::thread::spawn(move || input.write_all(&video));
    let out = ffmpeg.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && errors.is_empty(),
        "ffmpeg: {errors}"
    );
    out.stdout.chunks(size).map(<[u8]>::to_vec).collect()
}

/// How far the colours are off on average, of 255.
fn off(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let pixels = a.chunks(4).zip(b.chunks(4));
    let sum: u64 = pixels
        .flat_map(|(a, b)| (0..3).map(|i| u64::from(a[i].abs_diff(b[i]))))
        .sum();
    sum as f64 / (a.len() / 4 * 3) as f64
}

#[test]
#[ignore = "needs a card from AMD, or from Intel on Linux"]
fn the_bitrate_changes_without_a_key_frame() {
    let card = Card::open();
    for mode in ["1920x1080@60", "1920x1080@120", "2560x1440@60"] {
        keeps_to_the_bitrate(&card, mode);
    }
}

fn keeps_to_the_bitrate(card: &Card, mode: &str) {
    let from = pictures(card, mode, 12, true);
    let mut encoder = card.encoder(config(mode, 30)).unwrap();
    println!("{}", encoder.name());
    let (mut video, mut count, mut sent) = (Vec::new(), 0, Vec::new());
    let mut rates = Vec::new();
    let size = config(mode, 30).mode;
    let (hz, size) = (
        f64::from(size.refresh_hz()),
        (size.width() * size.height() * 4) as usize,
    );
    for mbit in [30, 5, 60, 15] {
        encoder.set_bitrate(mbit * MBIT).unwrap();
        let mut sizes = Vec::new();
        for _ in 0..90 {
            // Back and forth, so that no picture is far from the one before.
            let at = count % 22;
            let at = if at < 12 { at } else { 22 - at };
            let encoded = encoder.encode(&from.images[at], false).unwrap();
            assert_eq!(encoded.key, count == 0, "picture {count}");
            sizes.push(encoded.data.len());
            video.extend_from_slice(encoded.data);
            sent.push(at);
            count += 1;
        }
        // The first third is the time to get there.
        let later = &sizes[30..];
        let found = later.iter().sum::<usize>() as f64 * 8.0 * hz / later.len() as f64;
        let largest = *later.iter().max().unwrap() as f64 * 8.0 * hz;
        println!(
            "{mode}, {mbit} Mbit/s: {:.1} on average, the largest picture as for {:.1}",
            found / 1e6,
            largest / 1e6
        );
        let wanted = f64::from(mbit) * 1e6;
        rates.push((found, wanted));
    }
    let decoded = decode(&video, size);
    assert_eq!(decoded.len(), count);
    // The end of each bitrate.
    for at in [89, 179, 269, 359] {
        let off = off(&decoded[at], &from.pixels[sent[at]]);
        println!("picture {at}: {off:.1} of 255 off");
        assert!(off < 40.0);
    }
    for (found, wanted) in rates {
        // New squares in every picture cannot get any coarser than this.
        let coarsest = (size / 4) as f64 * 0.06 * hz;
        assert!(found < (wanted * 1.1).max(coarsest), "too much");
        assert!(found > wanted * 0.5, "too little for a picture like this");
    }
}

#[test]
#[ignore = "needs a card from AMD, or from Intel on Linux"]
fn key_frames_come_when_asked_for() {
    let card = Card::open();
    let mode = "1280x720@120";
    let from = pictures(&card, mode, 4, false);
    let mut encoder = card.encoder(config(mode, 20)).unwrap();
    let mut video = Vec::new();
    // More than 256 pictures, because their numbers start again there.
    for count in 0..600 {
        let wanted = matches!(count, 0 | 100 | 101 | 500);
        // The player is not told about the change of the bitrate between two pictures.
        encoder.set_bitrate((10 + count % 20) * MBIT).unwrap();
        let encoded = match count % 7 {
            3 => encoder.repeat(wanted).unwrap(),
            _ => encoder
                .encode(&from.images[count as usize % 4], wanted)
                .unwrap(),
        };
        assert_eq!(encoded.key, wanted, "picture {count}");
        // A player that comes in here has all it needs.
        if count == 100 {
            video.clear();
        }
        video.extend_from_slice(encoded.data);
    }
    assert_eq!(decode(&video, 1280 * 720 * 4).len(), 500);
}

#[test]
#[ignore = "needs a card from AMD, or from Intel on Linux"]
fn every_size_comes_out_as_it_was() {
    let card = Card::open();
    let mut encoder: Option<OtherEncoder> = None;
    for mode in [
        "640x480@60",
        "1366x768@60",
        "1920x1080@120",
        "2560x1440@60",
        "1280x800@60",
        "3840x2160@60",
        "5120x1440@60",
    ] {
        let from = pictures(&card, mode, 2, false);
        let config = config(mode, 80);
        let size = (config.mode.width() * config.mode.height() * 4) as usize;
        let start = Instant::now();
        let mut now = match encoder.take() {
            Some(encoder) => card.resize(encoder, config).unwrap(),
            None => card.encoder(config).unwrap(),
        };
        let started = start.elapsed();
        let (mut video, mut times) = (Vec::new(), Vec::new());
        for count in 0..20 {
            let encoded = now.encode(&from.images[count % 2], false).unwrap();
            times.push(encoded.import_time + encoded.encode_time);
            video.extend_from_slice(encoded.data);
        }
        times.sort();
        let decoded = decode(&video, size);
        assert_eq!(decoded.len(), 20, "{mode}");
        let off = off(&decoded[19], &from.pixels[1]);
        println!(
            "{mode}: started in {started:.0?}, a picture takes {:.1?}, {off:.1} of 255 off",
            times[10]
        );
        // Also finds pictures that are moved by one pixel or stretched.
        assert!(off < 12.0, "{mode}");
        encoder = Some(now);
    }
}

#[test]
#[ignore = "needs a card from AMD, or from Intel on Linux"]
fn wrong_images_are_refused() {
    let card = Card::open();
    let from = pictures(&card, "1280x720@60", 1, false);
    let mut encoder = card.encoder(config("1920x1080@60", 20)).unwrap();
    assert!(encoder.encode(&from.images[0], false).is_err());
    // The largest size there is. Intel cards can do it, and the others have to say no by
    // themselves, before the driver gets in trouble.
    match card.encoder(config("8192x8192@30", 20)) {
        Ok(_) => println!("this card can do 8192x8192"),
        Err(why) => println!("{why}"),
    }
}
