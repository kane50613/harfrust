use crate::buffer::*;
use crate::plan::ShapePlan;
use crate::BufferFlags;
use crate::GlyphInfo;
use crate::ShaperFont;

pub fn insert_dotted_circles(
    font: &ShaperFont<'_, '_>,
    buffer: &mut Buffer,
    broken_syllable_type: u8,
    dottedcircle_category: u8,
    repha_category: Option<u8>,
    dottedcircle_position: Option<u8>,
) -> bool {
    if buffer
        .flags()
        .contains(BufferFlags::DO_NOT_INSERT_DOTTED_CIRCLE)
    {
        return false;
    }

    if (buffer.scratch_flags & HB_BUFFER_SCRATCH_FLAG_HAS_BROKEN_SYLLABLE) == 0 {
        return false;
    }

    let dottedcircle_glyph = match font.nominal_glyph(0x25CC) {
        Some(g) => g.to_u32(),
        None => return false,
    };

    let mut dottedcircle = GlyphInfo {
        glyph_id: 0x25CC,
        ..GlyphInfo::default()
    };
    dottedcircle.set_ot_shaper_var_u8_category(dottedcircle_category);
    if let Some(dottedcircle_position) = dottedcircle_position {
        dottedcircle.set_ot_shaper_var_u8_auxiliary(dottedcircle_position);
    }
    dottedcircle.glyph_id = dottedcircle_glyph;

    buffer.clear_output();

    buffer.idx = 0;
    let mut last_syllable = 0;
    while buffer.idx < buffer.len {
        let syllable = buffer.cur(0).syllable();
        if last_syllable != syllable && (syllable & 0x0F) == broken_syllable_type {
            last_syllable = syllable;

            let mut ginfo = dottedcircle;
            ginfo.cluster = buffer.cur(0).cluster;
            ginfo.mask = buffer.cur(0).mask;
            ginfo.set_syllable(buffer.cur(0).syllable());

            // Insert dottedcircle after possible Repha.
            if let Some(repha_category) = repha_category {
                while buffer.idx < buffer.len
                    && last_syllable == buffer.cur(0).syllable()
                    && buffer.cur(0).ot_shaper_var_u8_category() == repha_category
                {
                    buffer.next_glyph();
                }
            }

            buffer.output_info(ginfo);
        } else {
            buffer.next_glyph();
        }
    }

    buffer.sync();

    true
}

pub(crate) fn syllabic_clear_var(
    _: &ShapePlan,
    _: &ShaperFont<'_, '_>,
    buffer: &mut Buffer,
) -> bool {
    for info in &mut buffer.info {
        info.set_syllable(0);
    }
    buffer.deallocate_var(GlyphInfo::SYLLABLE_VAR);

    false
}

/// A minimal automaton that matches the syllables of a shaper, generated from its Ragel grammar.
pub(crate) struct SyllableMachine {
    /// The column of each category. A category past the end has the last column.
    pub columns: &'static [u8],
    /// The number of columns.
    pub width: usize,
    /// The state after each category in each state, counted from 1, or 0 when no syllable goes on.
    pub states: &'static [u8],
    /// The type of the syllable that ends in each state, counted from 1, or 0 when none does.
    pub syllables: &'static [u8],
    pub broken_syllable: u8,
}

/// Splits the glyphs into syllables, numbers them, and marks them unsafe to break. Each syllable is
/// the longest match from the end of the one before. The machine does not see the glyphs that
/// `included` leaves out, which go with the syllable before them.
pub(crate) fn find_syllables(
    buffer: &mut Buffer,
    machine: &SyllableMachine,
    included: fn(&[GlyphInfo], usize) -> bool,
) {
    buffer.allocate_var(GlyphInfo::SYLLABLE_VAR);

    let len = buffer.len;
    let next = |infos: &[GlyphInfo], from: usize| {
        (from..len)
            .find(|&i| included(&infos[..len], i))
            .unwrap_or(len)
    };
    let mut start = next(&buffer.info, 0);
    let mut serial = 1;

    while start < len {
        let mut state = 1;
        let mut syllable = 0;
        let mut position = start;
        let mut end = start;

        while position < len {
            let category = buffer.info[position].ot_shaper_var_u8_category();
            let column = machine
                .columns
                .get(usize::from(category))
                .map_or(machine.width - 1, |&column| usize::from(column));

            state = usize::from(machine.states[(state - 1) * machine.width + column]);
            if state == 0 {
                break;
            }
            position = next(&buffer.info, position + 1);
            if machine.syllables[state - 1] != 0 {
                syllable = machine.syllables[state - 1] - 1;
                end = position;
            }
        }

        if syllable == machine.broken_syllable {
            buffer.scratch_flags |= HB_BUFFER_SCRATCH_FLAG_HAS_BROKEN_SYLLABLE;
        }
        for info in &mut buffer.info[start..end] {
            info.set_syllable(serial << 4 | syllable);
        }
        serial = if serial == 15 { 1 } else { serial + 1 };
        start = end;
    }

    foreach_syllable!(buffer, start, end, {
        buffer.unsafe_to_break(Some(start), Some(end));
    });
}
