//! Checks the capture on a real Hyprland desktop, on temporary virtual displays:
//!
//!     cargo test -p flow-host --test live_capture -- --ignored --nocapture
#![cfg(target_os = "linux")]

use std::{
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    capture::Capture,
    display::{DisplayBackend, VirtualDisplay},
};
use flow_platform_linux::{
    capture::{Error, ScreenCapture},
    headless::HeadlessBackend,
    hyprland::Hyprland,
    now,
    test_picture::TestPicture,
};

const WAIT: Duration = Duration::from_millis(200);

#[test]
#[ignore = "needs a live Hyprland desktop"]
fn capture_keeps_up_and_fails_cleanly() {
    let hyprland = Hyprland::from_env().unwrap();
    let backend = HeadlessBackend::from_env().unwrap();
    let mut display = backend.create("1920x1080@120".parse().unwrap()).unwrap();
    let name = display.name().to_owned();

    assert!(matches!(
        ScreenCapture::start(&hyprland, "FLOW-none"),
        Err(Error::NoOutput(_))
    ));

    // Nothing moves: after the first frames, waiting must time out, not fail.
    let mut capture = ScreenCapture::start(&hyprland, &name).unwrap();
    let start = Instant::now();
    let mut idle = 0;
    while start.elapsed() < Duration::from_secs(2) {
        idle += u32::from(capture.next_frame(WAIT).unwrap().is_none());
    }
    println!("idle display: {idle} waits without a frame");
    assert!(idle > 0);
    let start = Instant::now();
    drop(capture);
    println!("stopping while idle took {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_millis(100));

    // A slow receiver must get fresh frames, and the rest must be dropped.
    let picture = TestPicture::show(&hyprland, &name, false).unwrap();
    let mut capture = ScreenCapture::start(&hyprland, &name).unwrap();
    let (start, mut taken, mut oldest) = (Instant::now(), 0u64, Duration::ZERO);
    let (mut last, mut first) = (0, None);
    while start.elapsed() < Duration::from_secs(4) {
        let frame = capture.next_frame(WAIT).unwrap().expect("no frame");
        oldest = oldest.max(now().saturating_sub(frame.ready));
        assert!(first.is_none() || frame.number > last, "out of order");
        first.get_or_insert(frame.number);
        last = frame.number;
        taken += 1;
        thread::sleep(Duration::from_millis(30));
    }
    let dropped = capture.dropped();
    println!("slow receiver: {taken} taken, {dropped} dropped, oldest was {oldest:?} old");
    assert!(dropped > 2 * taken, "capture waited for the receiver");
    // One refresh is 8.3 ms; this allows a missed one, but no queue.
    assert!(oldest < Duration::from_millis(25), "frames are queued");

    // Keeping every buffer must pause the capture, not break it.
    let mut kept = Vec::new();
    while let Some(frame) = capture.next_frame(WAIT).unwrap() {
        kept.push(frame);
        assert!(kept.len() <= 4);
    }
    println!("kept {} frames, then the capture paused", kept.len());
    drop(kept);
    assert!(
        capture.next_frame(WAIT).unwrap().is_some(),
        "did not resume"
    );

    // The display disappears while it is captured.
    display.remove().unwrap();
    let start = Instant::now();
    let error = loop {
        match capture.next_frame(WAIT) {
            Err(e) => break e,
            Ok(_) => assert!(start.elapsed() < Duration::from_secs(3), "no error"),
        }
    };
    println!("display removed: \"{error}\" after {:?}", start.elapsed());
    drop(capture);
    drop(picture);
    assert!(hyprland.monitors().unwrap().iter().all(|m| m.name != name));
}
