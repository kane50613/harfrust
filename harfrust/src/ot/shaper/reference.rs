//! HarfBuzz's own tables and Ragel machines, which the smaller ones have to agree with.
#![allow(warnings, clippy::all, clippy::pedantic)]

use super::{arabic, arabic::ArabicJoiningType, indic, shaper_tables, syllabic, use_};
use crate::buffer::{Buffer, GlyphInfo};

#[path = "../../../tests/reference/arabic_pua.rs"]
mod arabic_pua;
#[path = "../../../tests/reference/arabic_table.rs"]
mod arabic_table;
#[path = "../../../tests/reference/emoji_table.rs"]
mod emoji_table;
#[path = "../../../tests/reference/indic_machine.rs"]
mod indic_machine;
#[path = "../../../tests/reference/indic_table.rs"]
mod indic_table;
#[path = "../../../tests/reference/khmer_machine.rs"]
mod khmer_machine;
#[path = "../../../tests/reference/machine_cursor.rs"]
mod machine_cursor;
#[path = "../../../tests/reference/myanmar_machine.rs"]
mod myanmar_machine;
#[path = "../../../tests/reference/use_machine.rs"]
mod use_machine;
#[path = "../../../tests/reference/use_table.rs"]
mod use_table;

/// Writes the ranges of `shaper_tables.rs` from HarfBuzz's tables, for an update of Unicode, to the
/// file that `SHAPER_TABLES` names.
#[test]
#[ignore]
fn write_tables() {
    let indic = |c: u32| {
        let category = indic_table::get_categories(c);
        let index = shaper_tables::INDIC_CATEGORIES
            .iter()
            .position(|&each| each == category);
        index.unwrap_or_else(|| panic!("{category:?} is not in INDIC_CATEGORIES")) as u8
    };
    let tables: [(&str, &dyn Fn(u32) -> u8, u8); 3] = [
        (
            "USE",
            &|c| use_table::use_get_category(c as usize),
            use_::category::O,
        ),
        ("INDIC", &indic, 37),
        (
            "ARABIC_JOINING",
            &|c| arabic_table::joining_type(c) as u8,
            ArabicJoiningType::X as u8,
        ),
    ];
    let mut out = String::new();

    for (name, value, default) in tables {
        let mut lengths: Vec<u8> = vec![];
        let mut values = vec![];
        let end = (0..0x11_0000).rev().find(|&c| value(c) != default).unwrap() + 1;
        let mut start = 0;

        while start < end {
            let next = (start..end)
                .find(|&c| value(c) != value(start))
                .unwrap_or(end);
            let mut length = next - start;

            while length > 127 {
                lengths.push(length as u8 | 128);
                length >>= 7;
            }
            lengths.push(length as u8);
            values.push(value(start));
            start = next;
        }
        out += &format!("static {name}_LENGTHS: &[u8] = &{lengths:?};\nstatic {name}_VALUES: &[u8] = &{values:?};\n");
    }
    let mappings: [(&str, fn(usize) -> u16); 2] = [
        ("SIMPLIFIED", arabic_pua::arabic_pua_simp_map),
        ("TRADITIONAL", arabic_pua::arabic_pua_trad_map),
    ];
    for (name, map) in mappings {
        let mut bytes = vec![];
        let (mut key, mut value) = (0, 0);

        for c in 0..0x3_0000 {
            let mapped = i32::from(map(c));
            if mapped == 0 {
                continue;
            }
            let delta = mapped - value;
            for mut number in [(c - key) as u32, ((delta << 1) ^ (delta >> 31)) as u32] {
                while number > 127 {
                    bytes.push(number as u8 | 128);
                    number >>= 7;
                }
                bytes.push(number as u8);
            }
            (key, value) = (c, mapped);
        }
        out += &format!("pub(crate) static ARABIC_PUA_{name}: &[u8] = &{bytes:?};\n");
    }
    std::fs::write(std::env::var("SHAPER_TABLES").unwrap(), out).unwrap();
}

#[test]
fn tables_match_harfbuzz() {
    use crate::algs::read_mapping;

    for c in (0..=0x11_0000).chain([u32::MAX]) {
        assert_eq!(
            shaper_tables::USE.get(c).unwrap_or(use_::category::O),
            use_table::use_get_category(c as usize),
            "{c:x}"
        );
        assert_eq!(
            shaper_tables::indic_categories(c),
            indic_table::get_categories(c),
            "{c:x}"
        );
        assert_eq!(
            crate::unicode::CharExt::is_emoji_extended_pictographic(c),
            emoji_table::is_Extended_Pictographic(c),
            "{c:x}"
        );
        assert!(
            ArabicJoiningType::of(c) == arabic_table::joining_type(c),
            "{c:x}"
        );
        if c < 0x3_0000 {
            assert_eq!(
                read_mapping(shaper_tables::ARABIC_PUA_SIMPLIFIED, c),
                arabic_pua::arabic_pua_simp_map(c as usize).into(),
                "{c:x}"
            );
            assert_eq!(
                read_mapping(shaper_tables::ARABIC_PUA_TRADITIONAL, c),
                arabic_pua::arabic_pua_trad_map(c as usize).into(),
                "{c:x}"
            );
        }
    }
}

fn buffer(categories: &[u8]) -> Buffer {
    let mut buffer = Buffer::new();

    for (i, &category) in categories.iter().enumerate() {
        buffer.push(u32::from('a'), i as u32);
        // A mark for every third glyph of a kind, which only the Universal shaper looks at.
        buffer.info[i].set_general_category(if category % 3 == 0 {
            crate::unicode::GeneralCategory::NON_SPACING_MARK
        } else {
            crate::unicode::GeneralCategory::OTHER_LETTER
        });
        buffer.info[i].set_ot_shaper_var_u8_category(category);
    }
    buffer
}

fn syllables(buffer: &Buffer) -> (Vec<u8>, bool) {
    (
        buffer.info[..buffer.len]
            .iter()
            .map(GlyphInfo::syllable)
            .collect(),
        buffer.scratch_flags & crate::buffer::HB_BUFFER_SCRATCH_FLAG_HAS_BROKEN_SYLLABLE != 0,
    )
}

fn compare(
    machine: &syllabic::SyllableMachine,
    included: fn(&[GlyphInfo], usize) -> bool,
    reference: fn(&mut Buffer),
    categories: &[u8],
) {
    let (mut ours, mut theirs) = (buffer(categories), buffer(categories));

    syllabic::find_syllables(&mut ours, machine, included);
    reference(&mut theirs);
    assert_eq!(syllables(&ours), syllables(&theirs), "{categories:?}");
}

/// Takes the machine to each state by the shortest way, and compares what follows every category
/// after it, with every category after that, and what follows a way out of each.
#[test]
fn syllables_match_ragel() {
    let machines: [(_, fn(&[GlyphInfo], usize) -> bool, fn(&mut Buffer)); 4] = [
        (
            &super::indic_machine::MACHINE,
            |_, _| true,
            indic_machine::find_syllables_indic,
        ),
        (
            &super::khmer_machine::MACHINE,
            |_, _| true,
            |buffer| {
                khmer_machine::find_syllables_khmer(buffer);
            },
        ),
        (
            &super::myanmar_machine::MACHINE,
            |_, _| true,
            |buffer| {
                myanmar_machine::find_syllables_myanmar(buffer);
            },
        ),
        (&super::use_machine::MACHINE, use_::included, |buffer| {
            use_machine::find_syllables(buffer);
        }),
    ];

    for (machine, included, reference) in machines {
        let mut categories: Vec<u8> = (0..machine.columns.len() as u8)
            .filter(|&c| usize::from(machine.columns[usize::from(c)]) < machine.width - 1)
            .collect();
        // A category the machine does not name, and those the Universal shaper leaves out.
        categories.extend((0..machine.columns.len() as u8).find(|c| !categories.contains(c)));
        let mut ways = vec![None; machine.syllables.len()];
        let mut states = vec![0];

        ways[0] = Some(vec![]);
        while let Some(state) = states.pop() {
            for &category in &categories {
                let column = usize::from(machine.columns[usize::from(category)]);
                let next = usize::from(machine.states[state * machine.width + column]);
                if next != 0 && ways[next - 1].is_none() {
                    let mut way: Vec<u8> = ways[state].clone().unwrap();
                    way.push(category);
                    ways[next - 1] = Some(way);
                    states.push(next - 1);
                }
            }
        }
        for way in &ways {
            let way = way.as_ref().unwrap();
            for &a in &categories {
                for &b in &categories {
                    for tail in ways.iter().step_by(9) {
                        let sequence = [way, &[a, b][..], tail.as_ref().unwrap()].concat();
                        compare(machine, included, reference, &sequence);
                    }
                }
            }
        }
        let mut random = 1_u64;
        for _ in 0..30_000 {
            let sequence: Vec<u8> = (0..24)
                .map(|_| {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    categories[(random >> 32) as usize % categories.len()]
                })
                .collect();
            compare(machine, included, reference, &sequence);
        }
    }
}
