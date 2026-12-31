//! Windows implementations of the platform traits. Only the parts that do not
//! call Windows are built on other systems, so that their tests run anywhere.

#[cfg(windows)]
pub mod area;
#[cfg(windows)]
pub mod awake;
#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
pub mod clipboard;
#[cfg(any(windows, test))]
mod codes;
#[cfg(windows)]
pub mod controls;
#[cfg(any(windows, test))]
pub mod ctrl_alt_del;
#[cfg(windows)]
pub mod desktop;
#[cfg(windows)]
mod device;
#[cfg(windows)]
pub mod duplicate;
#[cfg(windows)]
mod error;
#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
mod guard;
#[cfg(any(windows, test))]
mod hold;
#[cfg(any(windows, test))]
mod icon;
#[cfg(windows)]
pub mod installed;
#[cfg(windows)]
pub mod layout;
#[cfg(windows)]
pub mod main_screen;
#[cfg(windows)]
pub mod manager;
#[cfg(windows)]
pub mod menu;
#[cfg(windows)]
pub mod parts;
#[cfg(windows)]
pub mod pointer;
#[cfg(windows)]
pub mod power;
#[cfg(windows)]
pub mod private_files;
#[cfg(any(windows, test))]
mod quote;
#[cfg(windows)]
pub mod refresh;
#[cfg(any(windows, test))]
mod rhythm;
#[cfg(windows)]
pub mod rights;
#[cfg(windows)]
pub mod service;
pub mod settings;
#[cfg(windows)]
pub mod shortcuts;
#[cfg(windows)]
pub mod sound;
#[cfg(windows)]
pub mod system;
#[cfg(windows)]
pub mod test_picture;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod virtual_screen;

#[cfg(windows)]
pub use error::Error;
#[cfg(any(windows, test))]
mod typematic;
#[cfg(any(windows, test))]
mod volume;
