//! The graphics cards of this computer.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rustix::fs::{major, minor};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry::{self, WlRegistry},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

use crate::{
    capture::Error,
    hyprland::Hyprland,
    wayland::{self, Stop, wayland},
};

const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Maker {
    Nvidia,
    Amd,
    Intel,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    /// The file that programs use to draw and encode, for example `/dev/dri/renderD128`.
    pub path: PathBuf,
    pub maker: Maker,
}

/// The card that the desktop draws with. Captured images are in its memory.
pub fn desktop_card(hyprland: &Hyprland) -> Result<Card, Error> {
    let connection = wayland::connect(hyprland)?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
    let handle = queue.handle();
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&handle, 4..=4, ()).map_err(wayland)?;
    let feedback = dmabuf.get_default_feedback(&handle, ());
    let mut state = State::default();
    let stop = Stop::new().map_err(Error::Io)?;
    let deadline = Some(Instant::now() + TIMEOUT);
    wayland::wait(&connection, &mut queue, &mut state, &stop, deadline, |s| {
        s.device.is_some()
    })?;
    feedback.destroy();
    let unknown = || Error::NoGpuBuffers("the desktop does not say which card it uses".into());
    card_of(state.device.ok_or_else(unknown)?)
}

#[derive(Default)]
struct State {
    device: Option<u64>,
}

/// The desktop may name either of the two files that a card has.
fn card_of(device: u64) -> Result<Card, Error> {
    let about = format!("/sys/dev/char/{}:{}/device", major(device), minor(device));
    let about = PathBuf::from(about);
    let files = fs::read_dir(about.join("drm")).map_err(Error::Io)?;
    let names = files.flatten().map(|file| file.file_name());
    let name = names
        .filter_map(|name| name.into_string().ok())
        .find(|name| name.starts_with("renderD"));
    let unusable = || Error::NoGpuBuffers("the card of the desktop cannot draw".into());
    Ok(Card {
        path: Path::new("/dev/dri").join(name.ok_or_else(unusable)?),
        maker: maker(&number(&about.join("vendor")).unwrap_or_default()),
    })
}

/// From a file with a line such as `0x1002`, without the start.
fn number(file: &Path) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    Some(text.trim().strip_prefix("0x")?.to_owned())
}

fn maker(vendor: &str) -> Maker {
    match vendor {
        "10de" => Maker::Nvidia,
        "1002" => Maker::Amd,
        "8086" => Maker::Intel,
        _ => Maker::Other,
    }
}

/// All cards that the host may be able to use, and how they encode.
pub fn graphics() -> String {
    let mut cards: Vec<_> = nvidia_cards()
        .into_iter()
        .map(|name| format!("{name}, encodes with NVENC"))
        .collect();
    let files = fs::read_dir("/sys/class/drm").into_iter().flatten();
    let mut others: Vec<_> = files
        .flatten()
        .filter(|file| file.file_name().to_string_lossy().starts_with("renderD"))
        .filter_map(|file| other_card(&file.path().join("device")))
        .collect();
    others.sort();
    cards.extend(others);
    match cards.is_empty() {
        true => "No graphics card that the host can use".into(),
        false => cards.join("; "),
    }
}

fn other_card(about: &Path) -> Option<String> {
    let vendor = number(&about.join("vendor"))?;
    let brand = match maker(&vendor) {
        Maker::Amd => "AMD",
        Maker::Intel => "Intel",
        Maker::Nvidia | Maker::Other => return None,
    };
    let name = number(&about.join("device")).and_then(|device| {
        // Most distributions have this list of all cards.
        let list =
            fs::read("/usr/share/hwdata/pci.ids").or_else(|_| fs::read("/usr/share/misc/pci.ids"));
        name_in(&String::from_utf8_lossy(&list.ok()?), &vendor, &device)
    });
    let name = name.unwrap_or_else(|| "graphics".into());
    Some(format!("{brand} {name}, encodes with VA-API"))
}

/// A maker is at the start of a line, and its devices follow with a tab before them.
fn name_in(list: &str, vendor: &str, device: &str) -> Option<String> {
    let mut lines = list.lines();
    lines.find(|line| {
        line.strip_prefix(vendor)
            .is_some_and(|l| l.starts_with(' '))
    })?;
    let name = lines
        .take_while(|line| line.starts_with(['\t', '#']))
        .find_map(|line| {
            line.strip_prefix('\t')?
                .strip_prefix(device)?
                .strip_prefix(' ')
        })?;
    let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    Some(name).filter(|name| !name.is_empty())
}

/// The names of the cards from NVIDIA, each one once. Its driver tells them.
fn nvidia_cards() -> Vec<String> {
    let cards = fs::read_dir("/proc/driver/nvidia/gpus");
    let cards = cards.into_iter().flatten().flatten();
    let texts = cards.filter_map(|card| fs::read_to_string(card.path().join("information")).ok());
    let mut names: Vec<_> = texts.filter_map(|text| model(&text)).collect();
    names.sort();
    names.dedup();
    names
}

/// From lines such as "Model: \t\t NVIDIA GeForce RTX 5090".
fn model(about: &str) -> Option<String> {
    let name = about.lines().find_map(|line| line.strip_prefix("Model:"))?;
    let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    Some(name).filter(|name| !name.is_empty())
}

/// How much memory this program uses on its graphics cards, if their drivers say so. That of
/// NVIDIA does not.
pub fn own_memory_kib() -> Option<u64> {
    let files = fs::read_dir("/proc/self/fdinfo").ok()?;
    let texts = files
        .flatten()
        .filter_map(|f| fs::read_to_string(f.path()).ok());
    // Several files can belong to one connection, which counts once.
    let clients: BTreeMap<_, _> = texts.filter_map(|text| memory_in(&text)).collect();
    (!clients.is_empty()).then(|| clients.values().sum())
}

/// The number of the connection, and all its memory: on the card, and of the computer.
fn memory_in(about: &str) -> Option<(String, u64)> {
    let mut lines = about.lines().filter_map(|line| line.split_once(':'));
    let client = lines.clone().find(|l| l.0 == "drm-client-id")?.1;
    let card = lines
        .clone()
        .find(|l| l.0 == "drm-pdev")
        .map_or("", |l| l.1);
    let sizes: Vec<u64> = lines
        .by_ref()
        .filter(|l| ["drm-total-vram", "drm-total-gtt"].contains(&l.0))
        .filter_map(|l| {
            let mut words = l.1.split_whitespace();
            let size: u64 = words.next()?.parse().ok()?;
            match words.next() {
                None => Some(size / 1024),
                Some("KiB") => Some(size),
                Some("MiB") => size.checked_mul(1024),
                Some(_) => None,
            }
        })
        .collect();
    let client = format!("{} {}", card.trim(), client.trim());
    (!sizes.is_empty()).then(|| (client, sizes.iter().sum()))
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } = event {
            state.device = device.as_slice().try_into().ok().map(u64::from_ne_bytes);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore ZwpLinuxDmabufV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_driver_names_the_card() {
        let text = "IRQ:   16\nModel: \t\t NVIDIA GeForce RTX 5090\nBus Type: \t PCIe\n";
        assert_eq!(model(text).as_deref(), Some("NVIDIA GeForce RTX 5090"));
        assert_eq!(model("Model: \n"), None);
        assert_eq!(model(""), None);
    }

    #[test]
    fn the_list_names_the_card() {
        let list = "# A list\n1001  Somebody\n\t1681  Wrong\n\
            1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\
            \t1680  Another\n\t\t1002 1681  A board\n\
            \t1681  Rembrandt [Radeon 660M / 680M]\n\
            14e4  Somebody else\n\t1682  NetXtreme\n";
        let name = |device| name_in(list, "1002", device);
        assert_eq!(
            name("1681").as_deref(),
            Some("Rembrandt [Radeon 660M / 680M]")
        );
        // Of another maker.
        assert_eq!(name("1682"), None);
        assert_eq!(name_in(list, "8086", "1681"), None);
        assert_eq!(name_in("", "1002", "1681"), None);
    }

    #[test]
    fn memory_is_counted_for_each_connection() {
        let text = "pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t42\ndrm-pdev:\t0000:63:00.0\n\
            drm-total-vram:\t2048 KiB\ndrm-shared-vram:\t512 KiB\ndrm-total-gtt:\t1 MiB\n";
        let found = memory_in(text);
        assert_eq!(found, Some(("0000:63:00.0 42".into(), 3072)));
        assert_eq!(memory_in("pos:\t0\nflags:\t02\n"), None);
        assert_eq!(memory_in("drm-client-id:\t42\n"), None);
    }
}
