use crate::once::Once;
use alloc::vec::Vec;

// FLAG macro in harfbuzz.
#[inline]
pub const fn rb_flag(x: u32) -> u32 {
    1 << x
}

// FLAG_UNSAFE macro in harfbuzz.
#[inline]
pub fn rb_flag_unsafe(x: u32) -> u32 {
    if x < 32 {
        1 << x
    } else {
        0
    }
}

// FLAG64 macro in harfbuzz.
#[inline]
pub const fn rb_flag64(x: u32) -> u64 {
    1 << x as u64
}

// FLAG64_UNSAFE macro in harfbuzz.
#[inline]
pub fn rb_flag64_unsafe(x: u32) -> u64 {
    if x < 64 {
        1 << (x as u64)
    } else {
        0
    }
}

/* Encodes three unsigned integers in one 64-bit number.  If the inputs have more than 21 bits,
 * values will be truncated / overlap, and might not decode exactly. */
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_ENCODE3(x: u32, y: u32, z: u32) -> u64 {
    ((x as u64) << 42) | ((y as u64) << 21) | (z as u64)
}
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_DECODE3_1(v: u64) -> u32 {
    (v >> 42) as u32
}
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_DECODE3_2(v: u64) -> u32 {
    ((v >> 21) & 0x001F_FFFF) as u32
}
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_DECODE3_3(v: u64) -> u32 {
    (v & 0x001F_FFFF) as u32
}

/* Custom encoding used by hb-ucd. */
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_ENCODE3_11_7_14(x: u32, y: u32, z: u32) -> u32 {
    ((x & 0x07FF) << 21) | ((y & 0x007F) << 14) | (z & 0x3FFF)
}
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_DECODE3_11_7_14_1(v: u32) -> u32 {
    v >> 21
}
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_DECODE3_11_7_14_2(v: u32) -> u32 {
    ((v >> 14) & 0x007F) | 0x0300
}
#[allow(non_snake_case, dead_code)]
pub const fn HB_CODEPOINT_DECODE3_11_7_14_3(v: u32) -> u32 {
    v & 0x3FFF
}

/// The value of each range of code points in a table: how long the ranges are, and their values.
pub(crate) struct Ranges {
    lengths: &'static [u8],
    values: &'static [u8],
    ends: Once<Vec<u32>>,
}

impl Ranges {
    pub const fn new(lengths: &'static [u8], values: &'static [u8]) -> Self {
        Self {
            lengths,
            values,
            ends: Once::new(),
        }
    }

    /// The value of the range `c` is in, none past the last one.
    pub fn get(&self, c: u32) -> Option<u8> {
        let ends = self.ends.get_or_init(|| {
            let mut data = self.lengths;
            let mut end = 0;
            let mut ends = Vec::with_capacity(self.values.len());

            while !data.is_empty() {
                end += read_delta(&mut data);
                ends.push(end);
            }
            ends
        });

        self.values
            .get(ends.partition_point(|&end| end <= c))
            .copied()
    }
}

/// What `mapping` maps `c` to, or 0. It has the distances between the code points it maps, in
/// order, and between what it maps them to, whose lowest bit is the sign.
pub(crate) fn read_mapping(mut mapping: &[u8], c: u32) -> u32 {
    let mut key = 0;
    let mut value = 0_u32;

    while !mapping.is_empty() {
        key += read_delta(&mut mapping);
        let delta = read_delta(&mut mapping);

        value = value.wrapping_add((delta >> 1) ^ 0u32.wrapping_sub(delta & 1));
        if key == c {
            return value;
        }
    }
    0
}

/// Reads one unsigned LEB128 value from a generated table.
pub(crate) fn read_delta(bytes: &mut &[u8]) -> u32 {
    let mut value = 0;
    let mut shift = 0;

    loop {
        let byte = bytes[0];

        *bytes = &bytes[1..];
        value |= u32::from(byte & 127) << shift;
        if byte < 128 {
            return value;
        }
        shift += 7;
    }
}
