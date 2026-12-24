//! Windows: only the key so far.

use std::error::Error;

pub use flow_platform_windows::private_files::*;

use crate::ConnectArgs;

pub fn connect(_: ConnectArgs) -> Result<(), Box<dyn Error>> {
    Err("the client cannot show video on Windows yet".into())
}
