//! What several tests on a live desktop need.
#![allow(dead_code, reason = "not every test uses everything")]

use std::{
    process::Command,
    thread,
    time::{Duration, Instant},
};

use flow_platform_linux::hyprland::Hyprland;
use serde_json::Value;

/// Monitors and workspaces, without the values that change all the time.
pub fn layout(hyprland: &Hyprland) -> Vec<String> {
    let read = |what: &str| -> Vec<Value> {
        serde_json::from_str(&hyprland.request(&format!("j/{what}")).unwrap()).unwrap()
    };
    let monitors = read("monitors all").into_iter().map(|m| {
        let keys = [
            "name",
            "x",
            "y",
            "width",
            "height",
            "refreshRate",
            "scale",
            "transform",
            "disabled",
        ];
        let values: Vec<String> = keys.iter().map(|k| m[*k].to_string()).collect();
        format!(
            "{} workspace {}",
            values.join(" "),
            m["activeWorkspace"]["name"]
        )
    });
    let workspaces = read("workspaces")
        .into_iter()
        .map(|w| format!("workspace {} on {}", w["name"], w["monitor"]));
    let mut all: Vec<String> = monitors.chain(workspaces).collect();
    all.sort();
    all
}

pub fn has_flow_display(hyprland: &Hyprland) -> bool {
    let monitors = hyprland.monitors().unwrap();
    monitors.iter().any(|m| m.name.starts_with("FLOW-"))
}

/// Like `layout`, but without which workspace each monitor shows. Someone who uses the
/// computer during a longer test may switch between them.
pub fn places(hyprland: &Hyprland) -> Vec<String> {
    let mut all = layout(hyprland);
    for line in &mut all {
        if let Some((monitor, _)) = line.split_once(" workspace ") {
            *line = monitor.to_owned();
        }
    }
    all
}

/// Waits until the virtual display is removed, and returns how long that took.
pub fn wait_until_gone(hyprland: &Hyprland) -> Duration {
    let start = Instant::now();
    while has_flow_display(hyprland) {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "display left behind"
        );
        thread::sleep(Duration::from_millis(20));
    }
    start.elapsed()
}

pub fn signal(id: u32, name: &str) {
    let id = id.to_string();
    assert!(
        Command::new("kill")
            .args([name, &id])
            .status()
            .unwrap()
            .success()
    );
}
