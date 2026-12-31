//! What is inside this program, with the licences. The build makes the list, see
//! `crates/licences/list.rs`.

use flow_draw::about::{Part, Program};

include!(concat!(env!("OUT_DIR"), "/parts.rs"));

pub const PROGRAM: Program = Program {
    name: "Remote Client",
    version: env!("CARGO_PKG_VERSION"),
    build: env!("REMOTE_BUILD"),
    parts: &PARTS,
    texts: &TEXTS,
};

#[test]
fn every_text_is_complete_and_fits() {
    flow_draw::about::check(PROGRAM);
}
