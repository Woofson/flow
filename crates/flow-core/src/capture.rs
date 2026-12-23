//! What a platform must provide to capture a display.

use std::time::Duration;

/// Delivers the frames of one display.
///
/// Capture runs on its own and never waits for the caller. A frame that is not
/// fetched before the next one arrives is dropped and counted.
pub trait Capture {
    /// A frame in GPU memory. Dropping it gives its buffer back.
    type Frame;
    type Error: std::error::Error;

    /// Returns the newest frame that was not returned before. `None` means that
    /// nothing changed on the display within `timeout`, which is not an error.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Self::Frame>, Self::Error>;

    /// Frames that were replaced by a newer one before the caller took them.
    fn dropped(&self) -> u64;
}
