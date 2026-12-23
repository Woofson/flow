//! What a platform must provide to capture a display.

use std::time::Duration;

/// When a frame was made. All times are on one clock, which the platform chooses.
#[derive(Clone, Copy, Debug)]
pub struct FrameInfo {
    /// Counts captured frames, dropped ones included.
    pub number: u64,
    /// When the desktop says it is shown. Some desktops hand a frame over before
    /// that, so it can be later than `ready`.
    pub presented: Option<Duration>,
    /// When we were told that the image is complete.
    pub ready: Duration,
}

/// A frame in GPU memory. Dropping it gives its buffer back.
pub trait CapturedFrame {
    /// What an encoder needs to read the image.
    type Image;

    fn image(&self) -> &Self::Image;
    fn info(&self) -> FrameInfo;
}

/// Delivers the frames of one display.
///
/// Capture runs on its own and never waits for the caller. A frame that is not
/// fetched before the next one arrives is dropped and counted.
pub trait Capture {
    type Frame: CapturedFrame;
    type Error: std::error::Error;

    /// Returns the newest frame that was not returned before. `None` means that
    /// nothing changed on the display within `timeout`, which is not an error.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Self::Frame>, Self::Error>;

    /// Frames that were replaced by a newer one before the caller took them.
    fn dropped(&self) -> u64;
}
