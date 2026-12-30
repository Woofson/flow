//! The theme "Woofsons Amber Charcoal", as in Remote and Brum.

use crate::canvas::Colour;

pub const fn hex(rgb: u32) -> Colour {
    let [_, red, green, blue] = rgb.to_be_bytes();
    [
        red as f32 / 255.0,
        green as f32 / 255.0,
        blue as f32 / 255.0,
    ]
}

pub const VOID: Colour = hex(0x121214);
pub const PANEL: Colour = hex(0x18181b);
pub const HEADER: Colour = hex(0x202024);
pub const ACTIVE: Colour = hex(0x27272a);
pub const BORDER: Colour = hex(0x3f3f46);
pub const TEXT: Colour = hex(0xf4f4f5);
pub const MUTED: Colour = hex(0xa1a1aa);
pub const DIM: Colour = hex(0x71717a);
pub const AMBER: Colour = hex(0xf59e0b);
pub const GREEN: Colour = hex(0x10b981);
pub const RED: Colour = hex(0xef4444);
pub const BLUE: Colour = hex(0x38bdf8);
pub const WHITE: Colour = [1.0; 3];
pub const BLACK: Colour = [0.0; 3];
