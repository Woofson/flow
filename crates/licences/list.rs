//! Makes the list of everything that is inside a program, with the licences, while it is built.
//! The build stops if something has a licence that nobody has approved, or no text of it.

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::Value;

/// The licences that go together with the AGPL-3.0 of Remote. Bolt J Woofson decides about more.
const APPROVED: [&str; 10] = [
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "MIT",
    "MIT-0",
    "Unicode-3.0",
    "Unlicense",
    "WTFPL",
    "Zlib",
];

/// Libraries without a text of their licence get the usual one.
const USUAL: [(&str, &str); 3] = [
    ("Apache-2.0", "Apache-2.0.txt"),
    ("MIT", "MIT.txt"),
    ("WTFPL", "WTFPL.txt"),
];

/// Libraries with a text of a stricter licence inside, after somebody has looked at them: what
/// the licence really is, if it is not what they say.
const MORE: [(&str, Option<&str>); 2] = [
    // A part of it can be used under the GPL or the BSD licence, and its authors chose the BSD one.
    ("aws-lc-sys", None),
    // Descriptions of KDE's protocols, for example for the blur behind windows. The LGPL lets
    // us use that part under its version 3, which goes together with the AGPL-3.0.
    (
        "wayland-protocols-plasma",
        Some("MIT AND LGPL-2.1-or-later AND MIT-CMU AND BSD-3-Clause"),
    ),
];

/// Words of licences that ask for more than a notice.
const STRICT: [&str; 6] = [
    "gnu general public license",
    "gnu lesser general public license",
    "gnu library general public license",
    "gpl-",
    "mozilla public license",
    "mpl-2",
];

/// Something that is inside the program.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Part {
    pub name: String,
    pub version: String,
    pub licence: String,
    /// Who made it, and where it is.
    pub about: String,
    pub texts: Vec<String>,
}

type Result<T> = std::result::Result<T, String>;

/// What is inside `program` (a package of this workspace) on this system, in the order of names.
pub fn parts(root: &Path, program: &str, target: &str) -> Result<Vec<Part>> {
    let inside = cargo(
        root,
        &[
            "tree",
            "--locked",
            "--package",
            program,
            "--target",
            target,
            // Without what only runs while building.
            "--edges",
            "normal,no-proc-macro",
            "--prefix",
            "none",
            "--no-dedupe",
            "--format",
            "{p}",
        ],
    )?;
    let inside: BTreeSet<_> = inside.lines().filter_map(name_and_version).collect();
    let all = cargo(
        root,
        &[
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            target,
        ],
    )?;
    let all: Value = serde_json::from_str(&all).map_err(|e| e.to_string())?;
    let all = all["packages"]
        .as_array()
        .ok_or("cargo lists no packages")?;

    let mut parts = by_hand(root, target, &inside)?;
    let mut found = 0;
    for package in all {
        let text = |field: &str| package[field].as_str().unwrap_or_default();
        if !inside.contains(&(text("name"), text("version"))) {
            continue;
        }
        found += 1;
        // Without a source, it is ours.
        if !package["source"].is_null() {
            parts.push(library(root, package)?);
        }
    }
    if found != inside.len() {
        return Err(format!("{found} of {} libraries were found", inside.len()));
    }
    parts.sort_by_key(|part| (part.name.to_lowercase(), part.version.clone()));
    Ok(parts)
}

fn cargo(root: &Path, arguments: &[&str]) -> Result<String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = Command::new(cargo)
        .args(arguments)
        .current_dir(root)
        .output()
        .map_err(|e| format!("cargo does not start: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

/// From a line such as "clap v4.5.1 (/some/folder)".
fn name_and_version(line: &str) -> Option<(&str, &str)> {
    let (name, rest) = line.split_once(" v")?;
    Some((name, rest.split(' ').next()?))
}

fn library(root: &Path, package: &Value) -> Result<Part> {
    let text = |field: &str| package[field].as_str().unwrap_or_default();
    let (name, version, licence) = (text("name"), text("version"), text("license"));
    if !is_approved(licence) {
        return Err(format!(
            "{name} {version} has a licence that is not approved: \"{licence}\". Ask first \
             whether it goes together with the AGPL-3.0, then add it to crates/licences/list.rs"
        ));
    }
    let authors = package["authors"].as_array().into_iter().flatten();
    let authors: Vec<_> = authors.filter_map(Value::as_str).map(author).collect();
    let authors = authors.join(", ");
    let folder = Path::new(text("manifest_path")).parent();
    let (mut files, mut notices) = (Vec::new(), BTreeSet::new());
    find(
        folder.ok_or("a library without a folder")?,
        &mut files,
        &mut notices,
    )?;
    // Short ones first, because the text of the Apache licence is long and always the same.
    let mut texts = Vec::new();
    for file in files {
        texts.push(read(&file)?);
    }
    texts.sort_by_key(|text| (text.len(), text.clone()));
    texts.dedup();
    if !notices.is_empty() {
        // Between them, there is a line without words.
        texts.push(notices.into_iter().collect::<Vec<_>>().join("\n\n"));
    }
    let more = MORE.into_iter().find(|(library, _)| *library == name);
    let strict = |text: &String| {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let text = text.to_lowercase();
        STRICT.into_iter().find(|words| text.contains(words))
    };
    if more.is_none()
        && let Some(words) = texts.iter().find_map(strict)
    {
        return Err(format!(
            "{name} {version} says \"{licence}\", but one of its texts has \"{words}\". Look \
             at what it has inside, ask, and add it to MORE in crates/licences/list.rs"
        ));
    }
    if texts.is_empty() {
        let usual = USUAL.into_iter().find(|(usual, _)| *usual == licence);
        let (_, file) = usual.ok_or_else(|| {
            format!("{name} {version} has no text of its licence, and {licence} is not in USUAL")
        })?;
        texts.push(format!(
            "{name} comes without a text of its licence. This is the usual one of {licence}. \
             The authors are: {authors}"
        ));
        texts.push(ours(root, file)?);
    }
    let about = [authors.as_str(), text("repository")];
    let about: Vec<_> = about.into_iter().filter(|text| !text.is_empty()).collect();
    Ok(Part {
        name: name.into(),
        version: version.into(),
        licence: more.and_then(|(_, all)| all).unwrap_or(licence).into(),
        about: about.join("\n"),
        texts,
    })
}

/// "Somebody <somebody@example.org>" without the address, which is not ours to spread. Our font
/// has no Arabic or Chinese letters, but many authors have their name in Latin ones beside it.
fn author(author: &str) -> &str {
    let name = author.split(" <").next().unwrap_or_default().trim();
    let latin = name.split_once('(').and_then(|(own, rest)| {
        let other = own.chars().any(|c| c.is_alphabetic() && c > '\u{530}');
        rest.strip_suffix(')').filter(|_| other)
    });
    latin.unwrap_or(name)
}

/// Whether one of the ways to choose needs only licences that are approved.
fn is_approved(licence: &str) -> bool {
    // Old packages write "MIT/Apache-2.0".
    let spaced = licence.replace('/', " OR ");
    let spaced = spaced.replace('(', " ( ").replace(')', " ) ");
    let words: Vec<_> = spaced.split_whitespace().collect();
    let mut rest = words.as_slice();
    either(&mut rest) == Some(true) && rest.is_empty()
}

fn either(rest: &mut &[&str]) -> Option<bool> {
    let mut good = both(rest)?;
    while let Some(("OR", after)) = rest.split_first().map(|(word, after)| (*word, after)) {
        *rest = after;
        good |= both(rest)?;
    }
    Some(good)
}

fn both(rest: &mut &[&str]) -> Option<bool> {
    let mut good = one(rest)?;
    while let Some(("AND", after)) = rest.split_first().map(|(word, after)| (*word, after)) {
        *rest = after;
        good &= one(rest)?;
    }
    Some(good)
}

fn one(rest: &mut &[&str]) -> Option<bool> {
    let (word, after) = rest.split_first()?;
    *rest = after;
    if *word == "(" {
        let good = either(rest)?;
        let (end, after) = rest.split_first()?;
        *rest = after;
        return (*end == ")").then_some(good);
    }
    // An exception only allows more.
    if let ["WITH", _, after @ ..] = *rest {
        *rest = after;
    }
    Some(APPROVED.contains(word))
}

/// The files with licences and notices. Some libraries have others inside, in their own folders.
/// The protocols of Wayland have a notice in each file.
fn find(folder: &Path, files: &mut Vec<PathBuf>, notices: &mut BTreeSet<String>) -> Result<()> {
    let wrong = |e| format!("{}: {e}", folder.display());
    let all_here = folder.file_name().is_some_and(|name| name == "LICENSES");
    for entry in fs::read_dir(folder).map_err(wrong)? {
        let path = entry.map_err(wrong)?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = name.to_lowercase();
        if path.is_dir() {
            find(&path, files, notices)?;
            continue;
        }
        if name.ends_with(".xml") {
            notices.extend(notice(&read(&path)?));
            continue;
        }
        let starts = ["licen", "copying", "copyright", "notice", "unlicense"];
        let is_code = [".rs", ".c", ".h", ".py", ".sh"]
            .iter()
            .any(|end| name.ends_with(end));
        if all_here || (starts.iter().any(|start| name.starts_with(start)) && !is_code) {
            files.push(path);
        }
    }
    Ok(())
}

/// What a protocol of Wayland says about its copyright.
fn notice(protocol: &str) -> Option<String> {
    let (_, after) = protocol.split_once("<copyright>")?;
    let (text, _) = after.split_once("</copyright>")?;
    let text = text.replace("<![CDATA[", "").replace("]]>", "");
    let lines: Vec<_> = text.trim().lines().map(str::trim).collect();
    Some(lines.join("\n")).filter(|text| !text.is_empty())
}

/// Without what cannot be seen.
fn read(file: &Path) -> Result<String> {
    let bytes = fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let text = String::from_utf8_lossy(&bytes).replace('\t', "    ");
    let lines = text.lines().map(|line| {
        let seen = line.chars().filter(|c| !c.is_control() && *c != '\u{feff}');
        seen.collect::<String>().trim_end().to_owned()
    });
    let text = lines.collect::<Vec<_>>().join("\n");
    let text = text.trim_matches('\n');
    if text.trim().is_empty() {
        return Err(format!("{} is empty", file.display()));
    }
    Ok(text.into())
}

/// One of the texts in this folder.
fn ours(root: &Path, file: &str) -> Result<String> {
    read(&root.join("crates/licences").join(file))
}

/// What Cargo knows nothing about.
fn by_hand(root: &Path, target: &str, inside: &BTreeSet<(&str, &str)>) -> Result<Vec<Part>> {
    let has = |library: &str| inside.iter().any(|(name, _)| *name == library);
    let windows = target.contains("windows");
    const FONTS: &str = "../flow-draw/fonts";
    let (inter, mono) = (
        format!("{FONTS}/Inter-LICENSE.txt"),
        format!("{FONTS}/JetBrainsMono-OFL.txt"),
    );
    let all: [(bool, &str, &str, &str, &[&str]); 11] = [
        (
            true,
            "Remote",
            "AGPL-3.0-only",
            "Bolt J Woofson\nhttps://github.com/Woofson/flow",
            &["../../LICENSE"],
        ),
        (
            true,
            "Rust standard library",
            "MIT OR Apache-2.0",
            "The Rust Project Developers\nhttps://github.com/rust-lang/rust",
            &["Rust.txt", "MIT.txt", "Apache-2.0.txt"],
        ),
        (
            has("flow-draw"),
            "Inter (font)",
            "OFL-1.1",
            "The Inter Project Authors\nhttps://github.com/rsms/inter",
            &[&inter],
        ),
        (
            has("flow-draw"),
            "JetBrains Mono (font)",
            "OFL-1.1",
            "The JetBrains Mono Project Authors\nhttps://github.com/JetBrains/JetBrainsMono",
            &[&mono],
        ),
        (
            has("flow-draw"),
            "Lucide (icons)",
            "ISC AND MIT",
            "Lucide Icons and Contributors. Our icons are drawn after theirs\n\
             https://github.com/lucide-icons/lucide",
            &["Lucide.txt"],
        ),
        (
            has("flow-encode"),
            "NVIDIA and Khronos headers",
            "MIT AND Apache-2.0",
            "NVIDIA Corporation, The Khronos Group Inc.\n\
             https://github.com/FFmpeg/nv-codec-headers",
            &["NVIDIA.txt", "Apache-2.0.txt"],
        ),
        (
            has("flow-encode") && !windows,
            "libva headers",
            "MIT",
            "Intel Corporation\nhttps://github.com/intel/libva",
            &["libva.txt"],
        ),
        (
            has("flow-encode") && windows,
            "AMF headers",
            "MIT",
            "Advanced Micro Devices, Inc.\n\
             https://github.com/GPUOpen-LibrariesAndSDKs/AMF",
            &["AMF.txt"],
        ),
        (
            has("ffmpeg-sys-next"),
            "FFmpeg",
            if windows {
                "LGPL-2.1-or-later"
            } else {
                "LGPL or GPL"
            },
            "The FFmpeg developers\nhttps://ffmpeg.org",
            if windows {
                &["FFmpeg-windows.txt", "FFmpeg-parts.txt", "LGPL-2.1.txt"]
            } else {
                &["FFmpeg-linux.txt"]
            },
        ),
        (
            target.ends_with("windows-gnu"),
            "MinGW-w64 runtime",
            "ZPL-2.1 and others",
            "The mingw-w64 project\nhttps://www.mingw-w64.org",
            &["MinGW-w64.txt"],
        ),
        (
            target.ends_with("windows-gnu"),
            "GCC runtime",
            "GPL-3.0-or-later WITH GCC-exception-3.1",
            "Free Software Foundation, Inc.\nhttps://gcc.gnu.org",
            &["GCC.txt", "GCC-exception-3.1.txt", "GPL-3.0.txt"],
        ),
    ];
    let mut parts = Vec::new();
    for (here, name, licence, about, files) in all {
        if here {
            let texts = files.iter().map(|file| ours(root, file));
            parts.push(Part {
                name: name.into(),
                version: String::new(),
                licence: licence.into(),
                about: about.into(),
                texts: texts.collect::<Result<_>>()?,
            });
        }
    }
    Ok(parts)
}

/// Writes them as Rust, each text only once.
pub fn write(parts: &[Part], file: &Path) -> Result<()> {
    let texts: BTreeSet<_> = parts.iter().flat_map(|part| &part.texts).collect();
    let texts: Vec<_> = texts.into_iter().collect();
    let mut code = format!("static PARTS: [Part; {}] = [\n", parts.len());
    for part in parts {
        let places = part.texts.iter().map(|text| texts.binary_search(&text));
        let places: Vec<_> = places.map(|at| at.expect("all are in it")).collect();
        code += &format!(
            "Part {{ name: {:?}, version: {:?}, licence: {:?}, about: {:?}, texts: &{places:?} }},\n",
            part.name, part.version, part.licence, part.about
        );
    }
    code += &format!("];\nstatic TEXTS: [&str; {}] = [\n", texts.len());
    for text in texts {
        code += &format!("{text:?},\n");
    }
    code += "];\n";
    fs::write(file, code).map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_approved_licences_pass() {
        for good in [
            "MIT",
            "MIT/Apache-2.0",
            "GPL-2.0-only OR MIT",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
            "ISC AND (Apache-2.0 OR ISC) AND (GPL-2.0-only OR MIT-0)",
        ] {
            assert!(is_approved(good), "{good}");
        }
        for bad in [
            "",
            "GPL-2.0-only",
            "MIT AND GPL-2.0-only",
            "MIT AND (GPL-2.0-only OR SSPL-1.0)",
            "(MIT",
            "MIT)",
            "MIT Apache-2.0",
            "MIT OR",
            "OR MIT",
            "()",
            "GPL-2.0-only WITH something",
            "MIT WITH",
        ] {
            assert!(!is_approved(bad), "{bad}");
        }
    }

    #[test]
    fn a_library_without_a_good_licence_stops_the_build() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let folder = env::temp_dir().join(format!("remote-licences-{}", std::process::id()));
        fs::create_dir_all(folder.join("inner/src")).unwrap();
        let package = |licence: &str| {
            let manifest = folder.join("Cargo.toml");
            serde_json::json!({
                "name": "thing", "version": "1.0.0", "license": licence,
                "authors": ["Some One <some@example.org>"], "manifest_path": manifest,
            })
        };
        assert!(
            library(&root, &package("SSPL-1.0"))
                .unwrap_err()
                .contains("not approved")
        );
        assert!(library(&root, &serde_json::json!({ "name": "thing" })).is_err());
        assert!(
            library(&root, &package("Zlib"))
                .unwrap_err()
                .contains("no text")
        );
        let usual = library(&root, &package("MIT")).unwrap();
        assert_eq!((usual.texts.len(), usual.about.as_str()), (2, "Some One"));
        // Its own text counts, also that of something inside it, but not the code.
        fs::write(
            folder.join("inner/COPYING"),
            "Do\twhat\u{c} you like\r\n\r\n",
        )
        .unwrap();
        fs::write(folder.join("inner/src/copying.rs"), "fn copy() {}").unwrap();
        let own = library(&root, &package("MIT")).unwrap();
        assert_eq!(own.texts, ["Do    what you like"]);
        // Something strict inside, whatever the library says, also over two lines.
        for strict in [
            "GNU Lesser\n  General Public License",
            "SPDX: LGPL-2.1-or-later",
        ] {
            fs::write(folder.join("inner/COPYING"), strict).unwrap();
            let error = library(&root, &package("MIT")).unwrap_err();
            assert!(error.contains("MORE"), "{error}");
        }
        fs::write(folder.join("inner/COPYING"), "Do what you like").unwrap();
        let protocol =
            "<protocol>\n<copyright><![CDATA[\n    By Some One\n\n    Free\n  ]]></copyright>";
        fs::write(folder.join("inner/a.xml"), protocol).unwrap();
        fs::write(folder.join("inner/b.xml"), "<other/>").unwrap();
        let own = library(&root, &package("MIT")).unwrap();
        assert_eq!(own.texts, ["Do what you like", "By Some One\n\nFree"]);
        assert_eq!(author("خالد (Khaled) <k@example.org>"), "Khaled");
        assert_eq!(author("Drakulix (Victor)"), "Drakulix (Victor)");
        fs::write(folder.join("LICENSE"), "\n").unwrap();
        assert!(
            library(&root, &package("MIT"))
                .unwrap_err()
                .contains("empty")
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn both_programs_have_a_list_on_both_systems() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for target in ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-gnu"] {
            for program in ["flow-client", "flow-host"] {
                let parts = parts(&root, program, target).unwrap();
                assert!(parts.len() > 60, "{program} {target}: {}", parts.len());
                let find = |name: &str| parts.iter().find(|part| part.name == name);
                for name in [
                    "Remote",
                    "Inter (font)",
                    "Lucide (icons)",
                    "aws-lc-sys",
                    "quinn",
                ] {
                    assert!(find(name).is_some(), "{name}");
                }
                assert_eq!(find("FFmpeg").is_some(), program == "flow-client");
                assert_eq!(find("GCC runtime").is_some(), target.contains("windows"));
                assert!(parts.iter().all(|part| !part.name.starts_with("flow-")));
                assert!(parts.iter().all(|part| !part.texts.is_empty()));
                let file = env::temp_dir().join(format!("remote-parts-{}", std::process::id()));
                write(&parts, &file).unwrap();
                let code = fs::read_to_string(&file).unwrap();
                assert_eq!(code.matches("Part { name").count(), parts.len());
                fs::remove_file(&file).unwrap();
                if let Some(plasma) = find("wayland-protocols-plasma") {
                    assert!(plasma.licence.contains("LGPL"));
                    assert!(
                        plasma
                            .texts
                            .iter()
                            .any(|text| text.contains("Marco Martin"))
                    );
                }
                // The C code of Opus is inside another library.
                if let Some(opus) = find("opusic-sys") {
                    assert!(opus.texts.iter().any(|text| text.contains("Xiph.Org")));
                }
            }
        }
    }
}
