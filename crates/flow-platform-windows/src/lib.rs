//! Windows implementations of the platform traits. Only the parts that do not
//! call Windows are built on other systems, so that their tests run anywhere.

#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
mod device;
#[cfg(windows)]
mod error;
#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
mod guard;
#[cfg(windows)]
mod layout;
pub mod settings;
#[cfg(windows)]
pub mod system;
#[cfg(windows)]
pub mod test_picture;
#[cfg(windows)]
pub mod virtual_screen;

#[cfg(windows)]
pub use error::Error;
