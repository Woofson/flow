//! The numbers of keys: Linux's, which clients send, and those that keyboards send.

/// Keys that keyboards send with E0 in front have this added, as Windows does it.
pub const EXTENDED: u16 = 0xe000;

/// The key's scan code, from the tables in Microsoft's "Keyboard Scan Code Specification"
/// and linux/input-event-codes.h. Pause is not here, because it has no code of its own.
pub fn scan_code(key: u16) -> Option<u16> {
    Some(match key {
        // Linux took over the numbers of the first keyboards.
        1..=83 | 86..=88 => key,
        89 => 0x73,
        92 => 0x79,
        93 => 0x70,
        94 => 0x7b,
        96 => EXTENDED | 0x1c,
        97 => EXTENDED | 0x1d,
        98 => EXTENDED | 0x35,
        99 => EXTENDED | 0x37,
        100 => EXTENDED | 0x38,
        // Home, up, page up, left, right, end, down, page down, insert, delete.
        102..=104 => EXTENDED | (key - 102 + 0x47),
        105 => EXTENDED | 0x4b,
        106 => EXTENDED | 0x4d,
        107..=111 => EXTENDED | (key - 107 + 0x4f),
        113 => EXTENDED | 0x20,
        114 => EXTENDED | 0x2e,
        115 => EXTENDED | 0x30,
        117 => 0x59,
        121 => 0x7e,
        122 => 0x72,
        123 => 0x71,
        124 => 0x7d,
        125..=127 => EXTENDED | (key - 125 + 0x5b),
        163 => EXTENDED | 0x19,
        164 => EXTENDED | 0x22,
        165 => EXTENDED | 0x10,
        166 => EXTENDED | 0x24,
        // F13 to F23, and F24.
        183..=193 => key - 183 + 0x64,
        194 => 0x76,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn keys_have_the_codes_of_a_keyboard() {
        for (key, code) in [
            (30, 0x1e),
            (86, 0x56),
            (102, 0xe047),
            (103, 0xe048),
            (104, 0xe049),
            (107, 0xe04f),
            (108, 0xe050),
            (109, 0xe051),
            (110, 0xe052),
            (111, 0xe053),
            (125, 0xe05b),
            (127, 0xe05d),
            (193, 0x6e),
        ] {
            assert_eq!(scan_code(key), Some(code), "{key}");
        }
        assert_eq!(scan_code(0), None);
        assert_eq!(scan_code(u16::MAX), None);
    }

    #[test]
    fn no_two_keys_are_the_same() {
        let codes: Vec<u16> = (0..=flow_core::input::MAX_KEY)
            .filter_map(scan_code)
            .collect();
        assert_eq!(codes.iter().collect::<HashSet<_>>().len(), codes.len());
    }
}
