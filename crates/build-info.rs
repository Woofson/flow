//! Tells the programs which source code they are made of, for "About" and `--version`, and makes
//! the list of what is inside them.

use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "licences/list.rs"]
mod list;

/// What this Git command prints, if it works. It writes nothing, or the next build would think
/// that something has changed.
fn git(folder: &Path, arguments: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    let out = command
        .arg("-C")
        .arg(folder)
        .args(arguments)
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| text.trim().to_owned())
}

/// Such as "279c893 of 2026-12-31".
fn build(root: &Path) -> Option<String> {
    // Not the one of another project that has a copy of this one.
    let top = PathBuf::from(git(root, &["rev-parse", "--show-toplevel"])?);
    if top.canonicalize().ok()? != root.canonicalize().ok()? {
        return None;
    }
    let mut build = git(root, &["log", "-1", "--abbrev=7", "--format=%h of %cs"])?;
    let parts = [
        "status",
        "--porcelain",
        "--",
        "crates",
        "assets",
        "Cargo.toml",
        "Cargo.lock",
    ];
    if !git(root, &parts)?.is_empty() {
        build += ", with changes";
    }
    Some(build)
}

fn main() {
    let root =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it")).join("../..");
    println!("cargo::rerun-if-env-changed=REMOTE_BUILD");
    for part in [
        "crates",
        "assets",
        "Cargo.lock",
        "Cargo.toml",
        "LICENSE",
        ".git/HEAD",
        ".git/logs/HEAD",
    ] {
        let part = root.join(part);
        // With one that is missing, it would run every time.
        if part.exists() {
            println!("cargo::rerun-if-changed={}", part.display());
        }
    }
    // For a copy of the source code without Git.
    let given = env::var("REMOTE_BUILD")
        .ok()
        .filter(|text| !text.is_empty());
    let build = given
        .or_else(|| build(&root))
        .unwrap_or_else(|| "unknown".into());
    let build = build.lines().next().unwrap_or_default();
    let version = env::var("CARGO_PKG_VERSION").expect("cargo sets it");
    println!("cargo::rustc-env=REMOTE_BUILD={build}");
    println!("cargo::rustc-env=REMOTE_VERSION={version} (build {build})");

    let cargo = |name: &str| env::var(name).expect("cargo sets it");
    let file = PathBuf::from(cargo("OUT_DIR")).join("parts.rs");
    let parts = list::parts(&root, &cargo("CARGO_PKG_NAME"), &cargo("TARGET"));
    if let Err(e) = parts.and_then(|parts| list::write(&parts, &file)) {
        println!(
            "cargo::error=The list of licences: {}",
            e.trim().replace('\n', " ")
        );
    }
}
