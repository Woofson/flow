//! Measuring the delay from a key press to the picture: what the host's test picture and
//! the client have to agree on.

/// F24, by its number on Linux. No keyboard has it, so it does nothing else by accident.
pub const KEY: u16 = 194;

/// The part of the test picture that changes between black and white with every press:
/// left, top, width and height on a picture of 1920x1080. Nothing is ever on top of it.
pub const SPOT: [u32; 4] = [1650, 980, 200, 80];

/// The middle of [`SPOT`], from 0 to 1 in both directions.
pub const MIDDLE: (f32, f32) = (
    (SPOT[0] + SPOT[2] / 2) as f32 / 1920.0,
    (SPOT[1] + SPOT[3] / 2) as f32 / 1080.0,
);
