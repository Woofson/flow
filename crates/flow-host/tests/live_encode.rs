//! Records a test picture on a real Hyprland desktop, and checks the video by decoding
//! it with ffmpeg:
//!
//!     cargo test --release -p flow-host --test live_encode -- --ignored --nocapture
#![cfg(target_os = "linux")]

use std::{fs, process::Command};

const WIDTH: usize = 1920;
/// Rows that are cut out of every picture: the number at the top and at the
/// bottom, and the middle of the six moving blocks.
const ROWS: [usize; 8] = [60, 1018, 204, 334, 464, 594, 724, 854];
const COLOURS: [[u8; 3]; 6] = [
    [0xff, 0x40, 0x40],
    [0x40, 0xff, 0x40],
    [0x40, 0x40, 0xff],
    [0xff, 0xff, 0x40],
    [0xff, 0x40, 0xff],
    [0xff, 0xff, 0xff],
];
const BACKGROUND: [u8; 3] = [0x20, 0x30, 0x60];
/// Half a second at 120 fps.
const FADE_IN: usize = 60;

fn output(program: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new(program).args(args).output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{program}: {errors}");
    out.stdout
}

/// The largest difference in any colour channel.
fn off(a: [u8; 3], b: [u8; 3]) -> u8 {
    (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap()
}

#[test]
#[ignore = "needs a live Hyprland desktop and a card that encodes"]
fn the_recording_shows_every_picture() {
    let dir = std::env::temp_dir().join(format!("flow-live-encode-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let video = dir.join("test.h265");
    let path = video.to_str().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_remote-host"))
        .args([
            "capture",
            "--test-picture",
            "--seconds",
            "5",
            "--output",
            path,
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let entries = "stream=codec_name,profile,width,height,has_b_frames,color_space,color_range,r_frame_rate,nb_read_frames";
    let about = output(
        "ffprobe",
        &[
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            entries,
            "-of",
            "default=nw=1",
            path,
        ],
    );
    let about = String::from_utf8(about).unwrap();
    println!("{about}");
    for line in [
        "codec_name=hevc",
        "profile=Main",
        "width=1920",
        "height=1080",
        "has_b_frames=0",
        "color_range=tv",
        "r_frame_rate=120/1",
    ] {
        assert!(about.lines().any(|l| l == line), "{line} is missing");
    }
    // NVENC has a fixed way to convert colours. The others use the newer standard.
    let colours = ["color_space=smpte170m", "color_space=bt709"];
    assert!(about.lines().any(|l| colours.contains(&l)));

    let table = fs::read_to_string(video.with_extension("csv")).unwrap();
    let rows: Vec<Vec<&str>> = table
        .lines()
        .skip(1)
        .map(|l| l.split(',').collect())
        .collect();
    let keys: Vec<usize> = (0..rows.len()).filter(|i| rows[*i][8] == "1").collect();
    assert_eq!(keys, [0], "only the first frame should be a key frame");

    // Cut two pixels high, because colours are stored for two rows at a time.
    let splits: String = (0..ROWS.len()).map(|i| format!("[s{i}]")).collect();
    let crops: String = ROWS
        .iter()
        .enumerate()
        .map(|(i, y)| format!("[s{i}]crop={WIDTH}:2:0:{y}[c{i}];"))
        .collect();
    let joined: String = (0..ROWS.len()).map(|i| format!("[c{i}]")).collect();
    let n = ROWS.len();
    let filter = format!("[0:v]split={n}{splits};{crops}{joined}vstack={n}");
    let pixels = output(
        "ffmpeg",
        &[
            "-nostdin",
            "-v",
            "error",
            "-i",
            path,
            "-filter_complex",
            &filter,
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ],
    );
    let size = WIDTH * 2 * ROWS.len() * 3;
    assert_eq!(
        pixels.len(),
        rows.len() * size,
        "the video and the table differ in length"
    );

    let mut last = None;
    let (mut skipped, mut repeated, mut worst) = (0, 0, 0);
    // Hyprland can fade the test picture in, which mixes its colours at the start.
    for (index, picture) in pixels.chunks_exact(size).enumerate().skip(FADE_IN) {
        let pixel = |row: usize, x: usize| -> [u8; 3] {
            let at = (row * 2 * WIDTH + x) * 3;
            picture[at..at + 3].try_into().unwrap()
        };
        let number = |row: usize| -> usize {
            (0..16)
                .map(|bit| usize::from(pixel(row, bit * 100 + 50)[1] > 127) << bit)
                .sum()
        };
        // The display is empty until the test picture appears.
        let block = number(0) * 6 % (WIDTH - 200) + 100;
        if last.is_none()
            && (off(pixel(0, 1750), BACKGROUND) > 12 || off(pixel(2, block), COLOURS[0]) > 12)
        {
            continue;
        }
        let shown = number(0);
        assert_eq!(shown, number(1), "frame {index} is torn");
        if let Some(last) = last.replace(shown) {
            assert!(shown >= last, "frame {index} shows {shown} after {last}");
            // Hyprland may draw the same picture again when something else changes.
            repeated += usize::from(shown == last);
            skipped += (shown - last).saturating_sub(1);
        }
        let mut check = |found: [u8; 3], wanted: [u8; 3]| {
            let off = off(found, wanted);
            worst = worst.max(off);
            assert!(off <= 12, "frame {index}: {found:?} instead of {wanted:?}");
        };
        for (block, colour) in COLOURS.into_iter().enumerate() {
            let x = shown * (6 + block * 3) % (WIDTH - 200);
            check(pixel(2 + block, x + 100), colour);
            check(pixel(2 + block, (x + 700) % WIDTH), BACKGROUND);
        }
    }
    println!(
        "last picture {last:?}, {skipped} skipped, {repeated} repeated, colours at most {worst} of 255 off"
    );
    assert!(last.is_some_and(|l| l > 500), "too few pictures");
    assert!(repeated * 100 <= rows.len(), "too many repeated pictures");
    fs::remove_dir_all(&dir).unwrap();
}
