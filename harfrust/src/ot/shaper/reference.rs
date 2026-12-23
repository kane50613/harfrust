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
            khmer_machine::find_syllables_khmer,
        ),
        (
            &super::myanmar_machine::MACHINE,
            |_, _| true,
            myanmar_machine::find_syllables_myanmar,
        ),
        (
            &super::use_machine::MACHINE,
            use_::included,
            use_machine::find_syllables,
        ),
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
                    for tail in &ways {
                        let sequence = [way, &[a, b][..], tail.as_ref().unwrap()].concat();
                        compare(machine, included, reference, &sequence);
                    }
                }
            }
        }
        let mut random = 1_u64;
        for _ in 0..300_000 {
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
