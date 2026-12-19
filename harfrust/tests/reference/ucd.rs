#[rustfmt::skip]
mod ucd_table;

use crate::algs::*;
pub(crate) use ucd_table::ucd::ucd_gc;
use ucd_table::ucd::*;

pub(crate) fn compose_impl(a: u32, b: u32) -> Option<u32> {
    let u = if (a & 0xFFFF_F800) == 0x0000 && (b & 0xFFFF_FF80) == 0x0300 {
        /* If "a" is small enough and "b" is in the U+0300 range,
         * the composition data is encoded in a 32bit array sorted
         * by "a,b" pair. */
        let k = HB_CODEPOINT_ENCODE3_11_7_14(a, b, 0);
        let v = ucd_dm2_u32_map
            .binary_search_by(|probe| {
                let key = probe & HB_CODEPOINT_ENCODE3_11_7_14(0x001F_FFFF, 0x001F_FFFF, 0);
                key.cmp(&k)
            })
            .ok()
            .map(|index| ucd_dm2_u32_map[index]);

        HB_CODEPOINT_DECODE3_11_7_14_3(v?)
    } else {
        /* Otherwise it is stored in a 64bit array sorted by
         * "a,b" pair. */
        let k = HB_CODEPOINT_ENCODE3(a, b, 0);
        let v = ucd_dm2_u64_map
            .binary_search_by(|probe| {
                let key = probe & HB_CODEPOINT_ENCODE3(0x001F_FFFF, 0x001F_FFFF, 0);
                key.cmp(&k)
            })
            .ok()
            .map(|index| ucd_dm2_u64_map[index]);

        HB_CODEPOINT_DECODE3_3(v?)
    };

    if u == 0 {
        None
    } else {
        Some(u)
    }
}

pub(crate) fn decompose_impl(ab: u32) -> Option<(u32, u32)> {
    let mut i = ucd_dm(ab as usize) as usize;

    // If no data, there's no decomposition.
    if i == 0 {
        return None;
    }
    i -= 1;

    if i < ucd_dm1_p0_map.len() + ucd_dm1_p2_map.len() {
        let a = if i < ucd_dm1_p0_map.len() {
            ucd_dm1_p0_map[i] as u32
        } else {
            let j = i - ucd_dm1_p0_map.len();
            0x20000 | ucd_dm1_p2_map[j] as u32
        };
        return Some((a, 0));
    }

    i -= ucd_dm1_p0_map.len() + ucd_dm1_p2_map.len();

    if i < ucd_dm2_u32_map.len() {
        let v = ucd_dm2_u32_map[i];
        let a = HB_CODEPOINT_DECODE3_11_7_14_1(v);
        let b = HB_CODEPOINT_DECODE3_11_7_14_2(v);
        return Some((a, b));
    }

    i -= ucd_dm2_u32_map.len();

    let v = ucd_dm2_u64_map[i];
    let a = HB_CODEPOINT_DECODE3_1(v);
    let b = HB_CODEPOINT_DECODE3_2(v);
    Some((a, b))
}
