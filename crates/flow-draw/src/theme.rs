//! The themes "Woofsons Amber Charcoal" and "Woofsons Amber Zink", as in Remote and Brum.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::canvas::Colour;

pub const fn hex(rgb: u32) -> Colour {
    let [_, red, green, blue] = rgb.to_be_bytes();
    [
        red as f32 / 255.0,
        green as f32 / 255.0,
        blue as f32 / 255.0,
    ]
}

pub struct Theme {
    /// Behind everything.
    pub void: Colour,
    pub panel: Colour,
    pub header: Colour,
    pub active: Colour,
    pub border: Colour,
    pub text: Colour,
    pub muted: Colour,
    pub dim: Colour,
    pub amber: Colour,
    /// Amber under the mouse.
    pub bright: Colour,
    pub green: Colour,
    pub red: Colour,
    pub blue: Colour,
    /// How strong shadows are.
    pub shade: f32,
}

pub static CHARCOAL: Theme = Theme {
    void: hex(0x121214),
    panel: hex(0x18181b),
    header: hex(0x202024),
    active: hex(0x27272a),
    border: hex(0x3f3f46),
    text: hex(0xf4f4f5),
    muted: hex(0xa1a1aa),
    dim: hex(0x71717a),
    amber: hex(0xf59e0b),
    bright: hex(0xfbbf24),
    green: hex(0x10b981),
    red: hex(0xef4444),
    blue: hex(0x38bdf8),
    shade: 1.0,
};

pub static ZINK: Theme = Theme {
    void: hex(0xfafafa),
    panel: hex(0xffffff),
    header: hex(0xf4f4f5),
    active: hex(0xe4e4e7),
    border: hex(0xd4d4d8),
    text: hex(0x18181b),
    muted: hex(0x52525b),
    dim: hex(0x71717a),
    amber: hex(0xd97706),
    bright: hex(0xb45309),
    green: hex(0x059669),
    red: hex(0xdc2626),
    blue: hex(0x0284c7),
    shade: 0.5,
};

/// On amber, in both themes.
pub const INK: Colour = hex(0x121214);
pub const WHITE: Colour = [1.0; 3];
pub const BLACK: Colour = [0.0; 3];

static LIGHT: AtomicBool = AtomicBool::new(false);

/// The one that this program uses now. All its windows have the same.
pub fn theme() -> &'static Theme {
    if is_light() { &ZINK } else { &CHARCOAL }
}

pub fn is_light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// What is on the screen already has to be drawn again after this.
pub fn set_light(light: bool) {
    LIGHT.store(light, Ordering::Relaxed);
}
