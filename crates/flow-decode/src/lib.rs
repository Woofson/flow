//! Decodes video on the graphics chip and draws it into a window, without copying
//! pictures through normal memory. FFmpeg decodes and Vulkan draws, see
//! `docs/adr/0003-client-decoding.md`.

mod bar;
mod canvas;
mod colour;
mod decoder;
mod error;
mod eye;
mod look;
mod player;
mod screen;
mod upload;

pub use bar::{Bar, Face, Item, Spot, Tool};
pub use colour::fit;
pub use decoder::{Fed, Feeder, Method, Picture};
pub use error::Error;
pub use look::{Artist, Card, Kind, Notice, Row, Scene, Stats, Toast, Tone};
pub use player::{Lead, Pane, Player, Window};
