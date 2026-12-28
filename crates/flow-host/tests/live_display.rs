//! Checks on a real Hyprland desktop that virtual displays are always cleaned up.
//! Displays appear and disappear while it runs, so it only runs when asked:
//!
//!     cargo test -p flow-host --test live_display -- --ignored --nocapture
#![cfg(target_os = "linux")]

use std::{
    io::{BufRead, BufReader},
    process::{Child, ChildStderr, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use flow_core::display::{DisplayBackend, VirtualDisplay};
use flow_platform_linux::{
    headless::HeadlessBackend,
    hyprland::{Hyprland, Point},
};

mod desktop;

use desktop::{has_flow_display, layout, signal, wait_until_gone};

/// Starts `remote-host display` and waits until the display exists. Keep the
/// reader: closing it would break the program's output.
#[expect(clippy::zombie_processes, reason = "every caller waits for the child")]
fn start_host() -> (Child, BufReader<ChildStderr>, Vec<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_remote-host"))
        // The time limit makes sure nothing stays if this test itself dies.
        .args(["display", "--seconds", "20"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stderr.take().unwrap());
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            let status = child.wait();
            panic!("host ended early, {status:?}: {lines:?}");
        }
        lines.push(line.trim().to_owned());
        if line.contains("created") {
            return (child, reader, lines);
        }
    }
}

#[test]
#[ignore = "needs a live Hyprland desktop"]
fn displays_are_always_cleaned_up() {
    let hyprland = Hyprland::from_env().unwrap();
    let backend = HeadlessBackend::from_env().unwrap();
    assert!(
        !has_flow_display(&hyprland),
        "a FLOW display already exists"
    );
    let before = layout(&hyprland);
    let centres: Vec<Point> = hyprland
        .monitors()
        .unwrap()
        .iter()
        .map(|m| {
            let (w, h) = m.logical_size();
            Point {
                x: m.x + w / 2,
                y: m.y + h / 2,
            }
        })
        .collect();

    let check = |what: &str, pointer: Point| {
        // Long enough for a late pointer jump to show up.
        thread::sleep(Duration::from_millis(300));
        let now = hyprland.cursor().unwrap();
        println!("{what}: pointer {pointer:?} -> {now:?}");
        assert!(!has_flow_display(&hyprland), "{what}: display left behind");
        assert_eq!(layout(&hyprland), before, "{what}: layout changed");
        // Someone may be using the mouse, so only the known jump is an error.
        assert!(
            now == pointer || !centres.contains(&now),
            "{what}: pointer jumped"
        );
    };

    let pointer = hyprland.cursor().unwrap();
    let mut display = backend.create("1920x1080@120".parse().unwrap()).unwrap();
    thread::sleep(Duration::from_millis(500));
    display.remove().unwrap();
    // Also gives up the name, which the checks below expect to be free.
    drop(display);
    check("normal removal", pointer);

    let pointer = hyprland.cursor().unwrap();
    let panicked = thread::spawn(|| {
        let backend = HeadlessBackend::from_env().unwrap();
        let _display = backend.create("1280x720@60".parse().unwrap()).unwrap();
        panic!("on purpose, to test the cleanup");
    });
    assert!(panicked.join().is_err());
    check("panic", pointer);

    for name in ["-INT", "-TERM", "-HUP"] {
        let (mut child, _reader, _) = start_host();
        let pointer = hyprland.cursor().unwrap();
        let start = Instant::now();
        signal(child.id(), name);
        assert!(child.wait().unwrap().success(), "{name}: host failed");
        println!("{name}: ended after {:?}", start.elapsed());
        check(name, pointer);
    }

    let pointer = hyprland.cursor().unwrap();
    let (mut child, _reader, _) = start_host();
    signal(child.id(), "-KILL");
    child.wait().unwrap();
    println!("a hard kill: gone after {:?}", wait_until_gone(&hyprland));
    check("hard kill", pointer);

    // If the helper is killed too, the next start cleans up.
    let (mut child, _reader, _) = start_host();
    let id = child.id().to_string();
    let helper = Command::new("pgrep").args(["-P", &id]).output().unwrap();
    let helper = String::from_utf8(helper.stdout).unwrap();
    signal(helper.trim().parse().unwrap(), "-KILL");
    signal(child.id(), "-KILL");
    child.wait().unwrap();
    assert!(has_flow_display(&hyprland), "nobody was left to remove it");
    let (mut child, _reader, lines) = start_host();
    println!("after a hard kill: {lines:?}");
    assert!(lines[0].contains("removed FLOW-1"), "{lines:?}");
    let pointer = hyprland.cursor().unwrap();
    signal(child.id(), "-INT");
    assert!(child.wait().unwrap().success());
    check("start after a hard kill", pointer);
}
