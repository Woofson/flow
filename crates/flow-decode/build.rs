//! Translates the shader into the form that Vulkan reads.

use std::{env, error::Error, fs, path::Path};

use naga::{
    back::spv,
    front::wgsl,
    valid::{Capabilities, ValidationFlags, Validator},
};

const SHADER: &str = "src/video.wgsl";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={SHADER}");
    let text = fs::read_to_string(SHADER)?;
    let module = wgsl::parse_str(&text).map_err(|e| e.emit_to_string(&text))?;
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES);
    let info = validator.validate(&module)?;
    let mut options = spv::Options::default();
    // Vulkan's own directions are used: up is negative.
    options.flags -= spv::WriterFlags::ADJUST_COORDINATE_SPACE;
    let words = spv::write_vec(&module, &info, &options, None)?;
    let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_ne_bytes).collect();
    fs::write(Path::new(&env::var("OUT_DIR")?).join("video.spv"), bytes)?;
    Ok(())
}
