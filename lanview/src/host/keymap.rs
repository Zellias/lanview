//! Linux evdev keycode -> macOS virtual keycode.

pub fn evdev_to_mac(code: u16) -> Option<u16> {
    Some(match code {
        1 => 53,   // esc
        2 => 18, 3 => 19, 4 => 20, 5 => 21, 6 => 23, 7 => 22, 8 => 26, 9 => 28, 10 => 25, 11 => 29, // 1..0
        12 => 27,  // -
        13 => 24,  // =
        14 => 51,  // backspace
        15 => 48,  // tab
        16 => 12, 17 => 13, 18 => 14, 19 => 15, 20 => 17, 21 => 16, 22 => 32, 23 => 34, 24 => 31, 25 => 35, // q..p
        26 => 33,  // [
        27 => 30,  // ]
        28 => 36,  // enter
        29 => 59,  // left ctrl
        30 => 0, 31 => 1, 32 => 2, 33 => 3, 34 => 5, 35 => 4, 36 => 38, 37 => 40, 38 => 37, // a..l
        39 => 41,  // ;
        40 => 39,  // '
        41 => 50,  // `
        42 => 56,  // left shift
        43 => 42,  // backslash
        44 => 6, 45 => 7, 46 => 8, 47 => 9, 48 => 11, 49 => 45, 50 => 46, // z..m
        51 => 43,  // ,
        52 => 47,  // .
        53 => 44,  // /
        54 => 60,  // right shift
        55 => 67,  // kp *
        56 => 58,  // left alt -> option
        57 => 49,  // space
        58 => 57,  // caps lock
        59 => 122, 60 => 120, 61 => 99, 62 => 118, 63 => 96, 64 => 97, 65 => 98, 66 => 100, 67 => 101, 68 => 109, // F1..F10
        71 => 89, 72 => 91, 73 => 92, // kp 7 8 9
        74 => 78,  // kp -
        75 => 86, 76 => 87, 77 => 88, // kp 4 5 6
        78 => 69,  // kp +
        79 => 83, 80 => 84, 81 => 85, // kp 1 2 3
        82 => 82,  // kp 0
        83 => 65,  // kp .
        87 => 103, 88 => 111, // F11 F12
        96 => 76,  // kp enter
        97 => 62,  // right ctrl
        98 => 75,  // kp /
        100 => 61, // right alt -> right option
        102 => 115, // home
        103 => 126, // up
        104 => 116, // page up
        105 => 123, // left
        106 => 124, // right
        107 => 119, // end
        108 => 125, // down
        109 => 121, // page down
        111 => 117, // delete (forward)
        125 => 55, // left super -> command
        126 => 54, // right super -> right command
        _ => return None,
    })
}

/// Modifier bit for an evdev key, if it is a modifier.
pub fn modifier_flag(code: u16) -> Option<u64> {
    Some(match code {
        42 | 54 => 0x0002_0000,   // shift
        29 | 97 => 0x0004_0000,   // control
        56 | 100 => 0x0008_0000,  // option
        125 | 126 => 0x0010_0000, // command
        58 => 0x0001_0000,        // caps lock
        _ => return None,
    })
}
