use crate::once::Once;
use alloc::vec::Vec;
use core::cmp::Ordering;

/// Sorts `items` by `compare`, keeping equal items in their original order.
///
/// An insertion sort, so quadratic: for sequences known to be short, as
/// HarfBuzz uses `hb_stable_sort`.
pub(crate) fn stable_sort_by<T: Copy>(
    items: &mut [T],
    mut compare: impl FnMut(&T, &T) -> Ordering,
) {
    for i in 1..items.len() {
        let item = items[i];
        let mut j = i;
        while j > 0 && compare(&items[j - 1], &item).is_gt() {
            items[j] = items[j - 1];
            j -= 1;
        }
        items[j] = item;
    }
}

/// Sorts `items` by `compare`, without allocating and without keeping equal
/// items in their original order.
///
/// A heap sort compiles to far less code per item type than the standard
/// library's sorts, and the sorts done while building a plan are small.
pub(crate) fn sort_unstable_by<T>(items: &mut [T], mut compare: impl FnMut(&T, &T) -> Ordering) {
    let len = items.len();
    for root in (0..len / 2).rev() {
        sift_down(items, root, len, &mut compare);
    }
    for end in (1..len).rev() {
        items.swap(0, end);
        sift_down(items, 0, end, &mut compare);
    }
}

fn sift_down<T>(
    items: &mut [T],
    mut root: usize,
    end: usize,
    compare: &mut impl FnMut(&T, &T) -> Ordering,
) {
    loop {
        let mut child = 2 * root + 1;
        if child >= end {
            break;
        }
        if child + 1 < end && compare(&items[child], &items[child + 1]).is_lt() {
            child += 1;
        }
        if !compare(&items[root], &items[child]).is_lt() {
            break;
        }
        items.swap(root, child);
        root = child;
    }
}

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
    index: Once<RangeIndex>,
}

/// Where each range ends, and the range that every 128th code point is in.
struct RangeIndex {
    ends: Vec<u32>,
    blocks: Vec<u16>,
}

impl Ranges {
    pub const fn new(lengths: &'static [u8], values: &'static [u8]) -> Self {
        Self {
            lengths,
            values,
            index: Once::new(),
        }
    }

    /// The value of the range `c` is in, none past the last one.
    pub fn get(&self, c: u32) -> Option<u8> {
        let RangeIndex { ends, blocks } = self.index.get_or_init(|| self.unpack());
        let block = c as usize >> 7;
        let first = usize::from(*blocks.get(block)?);
        let last = blocks
            .get(block + 1)
            .map_or(ends.len(), |&next| usize::from(next) + 1);
        let range = first + ends[first..last].partition_point(|&end| end <= c);

        self.values.get(range).copied()
    }

    #[cold]
    fn unpack(&self) -> RangeIndex {
        let mut lengths = self.lengths;
        let mut end = 0;
        let mut ends = Vec::with_capacity(self.values.len());
        let mut blocks = Vec::new();

        while !lengths.is_empty() {
            end += read_delta(&mut lengths);
            while blocks.len() << 7 < end as usize {
                blocks.push(ends.len() as u16);
            }
            ends.push(end);
        }
        RangeIndex { ends, blocks }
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

#[cfg(test)]
mod tests {
    use super::{sort_unstable_by, stable_sort_by};
    use alloc::vec::Vec;

    #[test]
    fn heap_sort_matches_std_sort() {
        for len in 0..200 {
            let mut items: Vec<u32> = (0..len).map(|i| (i * 173 + 31) % 37).collect();
            let mut expected = items.clone();
            expected.sort_unstable();
            sort_unstable_by(&mut items, Ord::cmp);
            assert_eq!(items, expected);
        }
    }

    #[test]
    fn insertion_sort_is_stable() {
        for len in 0..64 {
            let mut items: Vec<(u32, u32)> = (0..len).map(|i| ((i * 7 + 3) % 5, i)).collect();
            let mut expected = items.clone();
            expected.sort_by_key(|item| item.0);
            stable_sort_by(&mut items, |a, b| a.0.cmp(&b.0));
            assert_eq!(items, expected);
        }
    }
}
