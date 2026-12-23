use alloc::{boxed::Box, vec::Vec};

use super::{coverage_binary_cached, covered};
use crate::buffer::{Buffer, GlyphInfo};
use crate::ot::apply::ApplyContext;
use crate::ot::apply::{
    apply_lookup, is_covered, match_backtrack, match_input, match_lookahead, Apply, BinaryCache,
    ClassCache, ContextClassCaches, ContextFormat2Cache, MappingCache, MaySkip, RuleSetDigest,
    SkippingIterator, SubtableExternalCache, SubtableExternalCacheMode, Values, WouldApply,
    WouldApplyContext,
};
use crate::ot::{ClassDefInfo, CoverageInfo};
use crate::set_digest::SetDigest;
use read_fonts::tables::gsub::ClassDef;
use read_fonts::tables::layout::{
    ChainedSequenceContextFormat1, ChainedSequenceContextFormat2, ChainedSequenceContextFormat3,
    ChainedSequenceRule, SequenceContextFormat1, SequenceContextFormat2, SequenceContextFormat3,
    SequenceLookupRecord, SequenceRule, SequenceRuleSet,
};
use read_fonts::types::{BigEndian, FixedSize, Offset16};
use read_fonts::{FontData, FontRead, ReadError};

/// The rule sets of a context subtable in format 1 or 2.
///
/// The four subtables that have them differ in what a rule's values stand for, glyphs or classes,
/// and in whether a rule has backtrack and lookahead sequences. The bytes are otherwise the same.
#[derive(Clone, Copy)]
pub(crate) struct RuleSets<'a> {
    data: FontData<'a>,
    offsets: &'a [BigEndian<u16>],
    chained: bool,
}

impl<'a> RuleSets<'a> {
    /// The offset array is at a fixed place, so a subtable is told apart by its header alone.
    fn new(data: FontData<'a>, count_at: usize, chained: bool) -> Self {
        let count = data.read_at::<u16>(count_at).unwrap_or_default();
        let start = count_at + u16::RAW_BYTE_LEN;
        Self {
            data,
            offsets: data
                .read_array(start..start + usize::from(count) * u16::RAW_BYTE_LEN)
                .unwrap_or_default(),
            chained,
        }
    }

    pub(crate) fn format1(data: FontData<'a>, chained: bool) -> Self {
        Self::new(data, 4, chained)
    }

    pub(crate) fn format2(data: FontData<'a>, chained: bool) -> Self {
        Self::new(data, if chained { 10 } else { 6 }, chained)
    }

    /// The set at `offset`: `None` for a null offset, an error for a set that cannot be read.
    fn resolve(&self, offset: BigEndian<u16>) -> Option<Result<SequenceRuleSet<'a>, ()>> {
        let offset = usize::from(offset.get());
        (offset != 0).then(|| {
            self.data
                .split_off(offset)
                .and_then(|data| SequenceRuleSet::read(data).ok())
                .ok_or(())
        })
    }

    fn get(&self, index: usize) -> Option<SequenceRuleSet<'a>> {
        self.resolve(*self.offsets.get(index)?)?.ok()
    }

    fn would_apply(&self, ctx: &WouldApplyContext, index: usize, values: Values<'_>) -> bool {
        let Some(set) = self.get(index) else {
            return false;
        };
        set.seq_rule_offsets().iter().any(|offset| {
            let offset = offset.get().to_u32() as usize;
            let Some(data) = set.offset_data().split_off(offset).filter(|_| offset != 0) else {
                return false;
            };
            let input = if self.chained {
                match ChainedSequenceRule::read(data) {
                    Ok(rule)
                        if !ctx.zero_context
                            || (rule.backtrack_glyph_count() == 0
                                && rule.lookahead_glyph_count() == 0) =>
                    {
                        rule.input_sequence()
                    }
                    _ => return false,
                }
            } else {
                match SequenceRule::read(data) {
                    Ok(rule) => rule.input_sequence(),
                    Err(_) => return false,
                }
            };
            ctx.glyphs.len() == input.len() + 1
                && input.iter().zip(&ctx.glyphs[1..]).all(|(value, &glyph)| {
                    let mut info = GlyphInfo {
                        glyph_id: glyph.into(),
                        ..GlyphInfo::default()
                    };
                    values.matches(&mut info, value.get().to_u16())
                })
        })
    }

    /// The glyphs that can follow the first in a match, as far as the rules tell. `classes` are the
    /// class definitions of the input and lookahead values, none when they are glyphs.
    pub(crate) fn second_digest(&self, classes: Option<[&ClassDef<'_>; 2]>) -> SetDigest {
        self.try_second_digest(classes)
            .unwrap_or_else(SetDigest::full)
    }

    fn try_second_digest(&self, classes: Option<[&ClassDef<'_>; 2]>) -> Option<SetDigest> {
        let mut digest = SetDigest::new();
        for &offset in self.offsets {
            let Some(set) = self.resolve(offset) else {
                continue;
            };
            let set = set.ok()?;
            for offset in set.seq_rule_offsets() {
                let offset = offset.get().to_u32() as usize;
                let data = set
                    .offset_data()
                    .split_off(offset)
                    .filter(|_| offset != 0)?;
                let (second, class) = if self.chained {
                    let rule = ChainedSequenceRule::read(data).ok()?;
                    match rule.input_sequence().first() {
                        Some(second) => (second, 0),
                        None => (rule.lookahead_sequence().first()?, 1),
                    }
                } else {
                    (SequenceRule::read(data).ok()?.input_sequence().first()?, 0)
                };
                let second = second.get().to_u16();
                match classes {
                    None => digest.add(u32::from(second)),
                    Some(classes) => super::lookup::add_class(&mut digest, classes[class], second),
                }
            }
        }
        Some(digest)
    }

    fn rule_digests(&self) -> Box<[RuleSetDigest]> {
        self.offsets
            .iter()
            .map(|&offset| match self.resolve(offset) {
                None => RuleSetDigest::default(),
                Some(Err(())) => RuleSetDigest::full(),
                Some(Ok(set)) => {
                    let mut digest = RuleSetDigest::default();
                    for offset in set.seq_rule_offsets() {
                        let first = rule_data_at(set.offset_data(), offset, self.chained)
                            .and_then(|data| rule_first_input(&data, self.chained));
                        let Some(first) = first else {
                            return RuleSetDigest::full();
                        };
                        digest.add(first);
                    }
                    digest
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice()
    }

    /// Creates the cache of a subtable in format 2, whose coverage and class definition offsets are
    /// `offsets`, in the order the subtable has them.
    fn format2_cache(&self, class_caches: bool) -> SubtableExternalCache {
        let data = &self.data;
        let class = |at: usize| {
            ClassDefInfo::new(data, data.read_at::<u16>(at).unwrap_or_default()).unwrap_or_default()
        };
        let [backtrack, input, lookahead] = if self.chained {
            [class(4), class(6), class(8)]
        } else {
            [ClassDefInfo::default(), class(4), ClassDefInfo::default()]
        };
        SubtableExternalCache::ContextFormat2Cache(Box::new(ContextFormat2Cache {
            coverage_cache: BinaryCache::new(),
            coverage: CoverageInfo::new(data, data.read_at::<u16>(2).unwrap_or_default())
                .unwrap_or_default(),
            backtrack,
            input,
            lookahead,
            class_caches: class_caches.then(|| {
                Box::new(ContextClassCaches {
                    input: MappingCache::new(),
                    lookahead: MappingCache::new(),
                })
            }),
            rule_sets: self.rule_digests(),
        }))
    }

    /// Applies a subtable in format 2. `syllables` keeps classes in the glyphs' syllables.
    fn apply_format2(
        &self,
        ctx: &mut ApplyContext,
        external_cache: &SubtableExternalCache,
        syllables: bool,
    ) -> Option<()> {
        let SubtableExternalCache::ContextFormat2Cache(cache) = external_cache else {
            return None;
        };
        let data = self.data;
        coverage_binary_cached(
            |gid| cache.coverage.index(&data, gid),
            ctx.buffer.cur(0).as_glyph(),
            &cache.coverage_cache,
        )?;
        let [input, lookahead] = if syllables && self.chained {
            [
                ClassCache::Syllable {
                    shift: 4,
                    limit: 15,
                },
                ClassCache::Syllable {
                    shift: 0,
                    limit: 15,
                },
            ]
        } else if syllables {
            [
                ClassCache::Syllable {
                    shift: 0,
                    limit: 255,
                },
                ClassCache::None,
            ]
        } else if let Some(caches) = &cache.class_caches {
            [
                ClassCache::Glyphs(&caches.input),
                ClassCache::Glyphs(&caches.lookahead),
            ]
        } else {
            [ClassCache::None; 2]
        };
        let input = Values::Class(&cache.input, data, input);
        let index = usize::from(input.class(&mut ctx.buffer.info[ctx.buffer.idx]));
        apply_rules(
            ctx,
            &self.get(index)?,
            self.chained,
            &[
                Values::Class(&cache.backtrack, data, ClassCache::None),
                input,
                Values::Class(&cache.lookahead, data, lookahead),
            ],
            cache.rule_sets.get(index).copied(),
        )
    }
}

macro_rules! rule_set_formats {
    ($format1:ident, $format2:ident, $chained:literal, $input_class_def:ident $(, $lookahead_class_def:ident)?) => {
        impl WouldApply for $format1<'_> {
            fn would_apply(&self, ctx: &WouldApplyContext) -> bool {
                self.coverage()
                    .ok()
                    .and_then(|coverage| coverage.get(ctx.glyphs[0]))
                    .is_some_and(|index| {
                        RuleSets::format1(self.offset_data(), $chained).would_apply(
                            ctx,
                            usize::from(index),
                            Values::Glyph,
                        )
                    })
            }
        }

        impl Apply for $format1<'_> {
            fn apply(&self, ctx: &mut ApplyContext) -> Option<()> {
                let glyph = ctx.buffer.cur(0).as_glyph();
                let index = usize::from(self.coverage().ok()?.get(glyph)?);
                let set = RuleSets::format1(self.offset_data(), $chained).get(index)?;
                apply_rules(ctx, &set, $chained, &[Values::Glyph; 3], None)
            }
        }

        impl WouldApply for $format2<'_> {
            fn would_apply(&self, ctx: &WouldApplyContext) -> bool {
                let class_def = self.$input_class_def().ok();
                let (index, values) = match &class_def {
                    Some(class_def) => (
                        class_def.get(ctx.glyphs[0]),
                        Values::ClassDef(class_def),
                    ),
                    None => (0, Values::Any),
                };
                RuleSets::format2(self.offset_data(), $chained).would_apply(
                    ctx,
                    usize::from(index),
                    values,
                )
            }
        }

        impl Apply for $format2<'_> {
            fn apply_with_external_cache(
                &self,
                ctx: &mut ApplyContext,
                external_cache: &SubtableExternalCache,
            ) -> Option<()> {
                RuleSets::format2(self.offset_data(), $chained).apply_format2(
                    ctx,
                    external_cache,
                    false,
                )
            }

            fn apply_cached(
                &self,
                ctx: &mut ApplyContext,
                external_cache: &SubtableExternalCache,
            ) -> Option<()> {
                RuleSets::format2(self.offset_data(), $chained).apply_format2(
                    ctx,
                    external_cache,
                    true,
                )
            }

            fn cache_cost(&self) -> u32 {
                class_cost(self.$input_class_def()) $(+ class_cost(self.$lookahead_class_def()))?
            }

            fn external_cache_create(
                &self,
                mode: SubtableExternalCacheMode,
            ) -> SubtableExternalCache {
                RuleSets::format2(self.offset_data(), $chained)
                    .format2_cache($chained && mode == SubtableExternalCacheMode::Full)
            }
        }
    };
}

rule_set_formats!(
    SequenceContextFormat1,
    SequenceContextFormat2,
    false,
    class_def
);
rule_set_formats!(
    ChainedSequenceContextFormat1,
    ChainedSequenceContextFormat2,
    true,
    input_class_def,
    lookahead_class_def
);

fn class_cost(class_def: Result<ClassDef<'_>, ReadError>) -> u32 {
    class_def.map_or(0, |class_def| class_def.cost())
}

impl WouldApply for SequenceContextFormat3<'_> {
    fn would_apply(&self, ctx: &WouldApplyContext) -> bool {
        // Unlike formats 1 and 2, the coverage array includes the first
        // glyph, so the sequence is as long as the array and glyph `i` is
        // matched against coverage `i` (as in HarfBuzz and
        // ChainedSequenceContextFormat3 below).
        let coverages = self.coverages();
        ctx.glyphs.len() == coverages.len()
            && coverages
                .iter()
                .skip(1)
                .enumerate()
                .all(|(i, coverage)| covered(coverage, ctx.glyphs[i + 1]))
    }
}

impl Apply for SequenceContextFormat3<'_> {
    fn apply(&self, ctx: &mut ApplyContext) -> Option<()> {
        let data = self.offset_data();
        let (first, input) = read_values(data, self.coverage_offsets_byte_range()).split_first()?;
        if !is_covered(data, first.get(), ctx.buffer.cur(0).as_glyph()) {
            return None;
        }
        let rule = ParsedRule {
            input,
            records: self.seq_lookup_records(),
            ..ParsedRule::default()
        };
        let mut match_end = 0;
        if rule.apply_plain(ctx, Values::Coverage(data), &mut match_end) {
            return Some(());
        }
        ctx.buffer
            .unsafe_to_concat(Some(ctx.buffer.idx), Some(match_end));
        None
    }
}

impl WouldApply for ChainedSequenceContextFormat3<'_> {
    fn would_apply(&self, ctx: &WouldApplyContext) -> bool {
        let input_coverages = self.input_coverages();
        (!ctx.zero_context
            || (self.backtrack_coverage_offsets().is_empty()
                && self.lookahead_coverage_offsets().is_empty()))
            && (ctx.glyphs.len() == input_coverages.len()
                && input_coverages
                    .iter()
                    .skip(1)
                    .enumerate()
                    .all(|(i, coverage)| covered(coverage, ctx.glyphs[i + 1])))
    }
}

impl Apply for ChainedSequenceContextFormat3<'_> {
    fn apply(&self, ctx: &mut ApplyContext) -> Option<()> {
        let data = self.offset_data();
        // The arrays follow one another, each after its length, so reading them in turn finds each
        // one's place once.
        let mut end = 2;
        let mut next = || {
            let start = end + u16::RAW_BYTE_LEN;
            let count = data.read_at::<u16>(end).unwrap_or_default();
            end = start + usize::from(count) * u16::RAW_BYTE_LEN;
            read_values(data, start..end)
        };
        let backtrack = next();
        let (first, input) = next().split_first()?;
        if !is_covered(data, first.get(), ctx.buffer.cur(0).as_glyph()) {
            return None;
        }
        let lookahead = next();
        let start = end + u16::RAW_BYTE_LEN;
        let count = data.read_at::<u16>(end).unwrap_or_default();
        ParsedRule {
            backtrack,
            input,
            lookahead,
            records: data
                .read_array(start..start + usize::from(count) * SequenceLookupRecord::RAW_BYTE_LEN)
                .unwrap_or_default(),
        }
        .apply_chained(ctx, &[Values::Coverage(data); 3])
    }
}

/// All of a context rule's fields, parsed in a single pass.
///
/// The generated getters re-derive the positions of all preceding fields on
/// every call, so fetching fields individually in the rule-matching loops
/// re-reads the leading counts many times over; this parses the whole rule
/// once instead. Glyph ids and classes are both read as raw u16s.
#[derive(Clone, Copy, Default)]
struct ParsedRule<'a> {
    backtrack: &'a [BigEndian<u16>],
    input: &'a [BigEndian<u16>],
    lookahead: &'a [BigEndian<u16>],
    records: &'a [SequenceLookupRecord],
}

impl<'a> ParsedRule<'a> {
    /// Parse a SequenceRule or ClassSequenceRule.
    fn from_rule_data(data: FontData<'a>) -> Option<Self> {
        let glyph_count = usize::from(data.read_at::<u16>(0).ok()?);
        let record_count = usize::from(data.read_at::<u16>(2).ok()?);
        let input_end = 4 + glyph_count.saturating_sub(1) * u16::RAW_BYTE_LEN;
        let records_end = input_end + record_count * SequenceLookupRecord::RAW_BYTE_LEN;
        Some(ParsedRule {
            input: data.read_array(4..input_end).ok()?,
            records: data.read_array(input_end..records_end).ok()?,
            ..ParsedRule::default()
        })
    }

    /// Parse a ChainedSequenceRule or ChainedClassSequenceRule.
    fn from_chain_rule_data(data: FontData<'a>) -> Option<Self> {
        let backtrack_count = usize::from(data.read_at::<u16>(0).ok()?);
        let backtrack_end = 2 + backtrack_count * u16::RAW_BYTE_LEN;
        let input_count = usize::from(data.read_at::<u16>(backtrack_end).ok()?);
        let input_end = backtrack_end + 2 + input_count.saturating_sub(1) * u16::RAW_BYTE_LEN;
        let lookahead_count = usize::from(data.read_at::<u16>(input_end).ok()?);
        let lookahead_end = input_end + 2 + lookahead_count * u16::RAW_BYTE_LEN;
        let record_count = usize::from(data.read_at::<u16>(lookahead_end).ok()?);
        let records_end = lookahead_end + 2 + record_count * SequenceLookupRecord::RAW_BYTE_LEN;
        Some(ParsedRule {
            backtrack: data.read_array(2..backtrack_end).ok()?,
            input: data.read_array(backtrack_end + 2..input_end).ok()?,
            lookahead: data.read_array(input_end + 2..lookahead_end).ok()?,
            records: data.read_array(lookahead_end + 2..records_end).ok()?,
        })
    }

    /// Parses the rule in `data`, empty when it is cut short.
    fn parse(data: FontData<'a>, chained: bool) -> Self {
        if chained {
            Self::from_chain_rule_data(data)
        } else {
            Self::from_rule_data(data)
        }
        .unwrap_or_default()
    }

    /// Matches the input sequence alone and applies the lookup records.
    fn apply_plain(
        &self,
        ctx: &mut ApplyContext,
        values: Values<'_>,
        match_end: &mut usize,
    ) -> bool {
        if !match_input(ctx, self.input, values, match_end, None) {
            return false;
        }
        ctx.buffer
            .unsafe_to_break(Some(ctx.buffer.idx), Some(*match_end));
        apply_lookup(ctx, self.input.len(), *match_end, self.records);
        true
    }

    /// Matches the input, lookahead, and backtrack sequences, whose values are `values` in the
    /// order backtrack, input, lookahead, and applies the lookup records.
    fn apply_chained(&self, ctx: &mut ApplyContext, values: &[Values<'_>; 3]) -> Option<()> {
        let mut end_index = ctx.buffer.idx;
        let mut match_end = 0;

        if !match_input(ctx, self.input, values[1], &mut match_end, None)
            || !match_lookahead(ctx, self.lookahead, values[2], match_end, &mut end_index)
        {
            ctx.buffer
                .unsafe_to_concat(Some(ctx.buffer.idx), Some(end_index));
            return None;
        }

        let mut start_index = ctx.buffer.out_len;

        if !match_backtrack(ctx, self.backtrack, values[0], &mut start_index) {
            ctx.buffer
                .unsafe_to_concat_from_outbuffer(Some(start_index), Some(end_index));
            return None;
        }

        ctx.buffer
            .unsafe_to_break_from_outbuffer(Some(start_index), Some(end_index));
        apply_lookup(ctx, self.input.len(), match_end, self.records);

        Some(())
    }

    fn apply(&self, ctx: &mut ApplyContext, chained: bool, values: &[Values<'_>; 3]) -> bool {
        if chained {
            self.apply_chained(ctx, values).is_some()
        } else {
            self.apply_plain(ctx, values[1], &mut 0)
        }
    }
}

/// The offsets or values at `range`, none when it is out of bounds.
#[inline(always)]
pub(crate) fn read_values(data: FontData<'_>, range: core::ops::Range<usize>) -> &[BigEndian<u16>] {
    data.read_array(range).unwrap_or_default()
}

/// `first_input` for SequenceRule/ClassSequenceRule.
///
/// The glyph count is at offset 0 and the input sequence starts at offset 4,
/// after the lookup record count. (The input sequence's first entry covers
/// the *second* glyph of the matched sequence.)
fn plain_rule_first_input(data: &FontData) -> Option<u16> {
    let glyph_count: u16 = data.read_at(0).ok()?;
    if glyph_count <= 1 {
        return None;
    }
    data.read_at(4).ok()
}

/// `second_input` for SequenceRule/ClassSequenceRule; see
/// [`plain_rule_first_input`] for the layout.
fn plain_rule_second_input(data: &FontData) -> Option<u16> {
    let glyph_count: u16 = data.read_at(0).ok()?;
    if glyph_count <= 2 {
        return None;
    }
    data.read_at(6).ok()
}

/// `first_input` for ChainedSequenceRule/ChainedClassSequenceRule.
///
/// The input glyph count follows the variable-length backtrack sequence, and
/// the input sequence follows it directly.
fn chain_rule_first_input(data: &FontData) -> Option<u16> {
    let backtrack_count = usize::from(data.read_at::<u16>(0).ok()?);
    let count_pos = 2 + backtrack_count * u16::RAW_BYTE_LEN;
    let input_count: u16 = data.read_at(count_pos).ok()?;
    if input_count <= 1 {
        return None;
    }
    data.read_at(count_pos + 2).ok()
}

/// Positional probes into a chain rule's raw data, reading only the values
/// the rule pre-match needs instead of parsing the whole rule.
struct ChainRuleProbe<'a> {
    data: FontData<'a>,
    count_pos: usize,
    input_end: usize,
    input_count: u16,
}

impl<'a> ChainRuleProbe<'a> {
    fn new(data: FontData<'a>) -> Option<Self> {
        let backtrack_count = usize::from(data.read_at::<u16>(0).ok()?);
        let count_pos = 2 + backtrack_count * u16::RAW_BYTE_LEN;
        let input_count: u16 = data.read_at(count_pos).ok()?;
        let input_end =
            count_pos + 2 + usize::from(input_count).saturating_sub(1) * u16::RAW_BYTE_LEN;
        Some(Self {
            data,
            count_pos,
            input_end,
            input_count,
        })
    }

    /// Matches `ParsedRule`: `input.len() + 1`, where the input array holds
    /// `input_count - 1` values (saturating).
    fn len_p1(&self) -> usize {
        usize::from(self.input_count).max(1)
    }

    /// The input value at `index`. Callers must keep `index` within the
    /// input array (`index + 1 < input_count`).
    fn input(&self, index: usize) -> Option<u16> {
        self.data
            .read_at(self.count_pos + 2 + index * u16::RAW_BYTE_LEN)
            .ok()
    }

    fn lookahead_len(&self) -> usize {
        usize::from(self.data.read_at::<u16>(self.input_end).ok().unwrap_or(0))
    }

    /// The lookahead value at `index`. Callers must keep `index` within
    /// `lookahead_len()`.
    fn lookahead(&self, index: usize) -> Option<u16> {
        self.data
            .read_at(self.input_end + 2 + index * u16::RAW_BYTE_LEN)
            .ok()
    }
}

fn rule_first_input(data: &FontData, chained: bool) -> Option<u16> {
    if chained {
        chain_rule_first_input(data)
    } else {
        plain_rule_first_input(data)
    }
}

/// The raw data of the rule at `off` within a rule set, gated the same
/// way the generated rule table's read would gate it. Working on the raw
/// data lets the rule walks below probe rules without constructing rule
/// tables for the ones they discard, which is most of them.
#[inline]
fn rule_data_at<'a>(
    set_data: FontData<'a>,
    off: &BigEndian<Offset16>,
    chained: bool,
) -> Option<FontData<'a>> {
    let data = set_data.split_off(off.get().to_u32() as usize)?;
    let min_size = if chained {
        ChainedSequenceRule::MIN_SIZE
    } else {
        SequenceRule::MIN_SIZE
    };
    (data.len() >= min_size).then_some(data)
}

/// Whether a rule's first two values can match the glyphs at `first` and `second`, or the skippable
/// glyphs that keep a rule from matching. `Err` says which of the two failed.
fn rule_prematch(
    buffer: &mut Buffer,
    data: FontData<'_>,
    chained: bool,
    values: &[Values<'_>; 3],
    first: usize,
    second: Option<usize>,
) -> Result<(), RuleMismatch> {
    if !chained {
        let first_value = plain_rule_first_input(&data);
        if !first_value.is_none_or(|v| values[1].matches(&mut buffer.info[first], v)) {
            return Err(RuleMismatch::First(first_value));
        }
        let matched = second.is_none_or(|second| {
            plain_rule_second_input(&data)
                .is_none_or(|v| values[1].matches(&mut buffer.info[second], v))
        });
        return if matched {
            Ok(())
        } else {
            Err(RuleMismatch::Second)
        };
    }
    // The full parse treats an unreadable header as an empty rule.
    let Some(probe) = ChainRuleProbe::new(data) else {
        return Ok(());
    };
    let len_p1 = probe.len_p1();
    let mut matches_at = |index: usize, info: usize| {
        // `index` counts from the glyph after the first.
        if len_p1 > index + 1 {
            probe
                .input(index)
                .is_some_and(|v| values[1].matches(&mut buffer.info[info], v))
        } else {
            let index = index + 1 - len_p1;
            probe.lookahead_len() <= index
                || probe
                    .lookahead(index)
                    .is_some_and(|v| values[2].matches(&mut buffer.info[info], v))
        }
    };
    if !matches_at(0, first) {
        return Err(RuleMismatch::First(if len_p1 > 1 {
            probe.input(0)
        } else {
            None
        }));
    }
    if second.is_none_or(|second| matches_at(1, second)) {
        Ok(())
    } else {
        Err(RuleMismatch::Second)
    }
}

enum RuleMismatch {
    /// The first value, when it is an input value, so the rules after it that share it are skipped.
    First(Option<u16>),
    Second,
}

fn apply_rules(
    ctx: &mut ApplyContext,
    set: &SequenceRuleSet<'_>,
    chained: bool,
    values: &[Values<'_>; 3],
    rule_set_digest: Option<RuleSetDigest>,
) -> Option<()> {
    // HarfBuzz bypasses the first/second-component pre-match below for rule
    // sets of at most 4 rules, because its pre-match setup costs more than
    // it saves there. For us the pre-match loop rejects rules on one or two
    // cheap probes without parsing them, and measures faster than direct
    // application at every rule-set size, so there is no bypass.
    //
    // This version is optimized for speed by matching the first & second
    // components of the rule here, instead of calling into the matching code.
    //
    // We use the iter_context instead of iter_input, to avoid skipping
    // default-ignorables and such.
    //
    // Related: https://github.com/harfbuzz/harfbuzz/issues/4813
    let set_data = set.offset_data();
    let rule_offsets = set.seq_rule_offsets();
    let mut skippy_iter = SkippingIterator::with_values(ctx, true, &[], Values::Always);
    skippy_iter.reset(skippy_iter.buffer.idx);
    let mut unsafe_to = None;
    let mut unsafe_to1 = 0;
    let mut unsafe_to2 = 0;
    // The first two glyphs, or none when one is skippable, eg. a default-ignorable, and the rules
    // cannot be matched ahead.
    let glyphs = if skippy_iter.next(Some(&mut unsafe_to1)) {
        let first = skippy_iter.index();
        if skippy_iter.may_skip(&skippy_iter.buffer.info[first]) != MaySkip::No {
            None
        } else {
            unsafe_to1 = first + 1;
            if !rule_offsets.is_empty()
                && rule_set_digest.is_some_and(|digest| {
                    !digest.is_full()
                        && !digest.may_have(values[1].class(&mut skippy_iter.buffer.info[first]))
                })
            {
                ctx.buffer
                    .unsafe_to_concat(Some(ctx.buffer.idx), Some(unsafe_to1));
                return None;
            }
            if skippy_iter.next(None) {
                let second = skippy_iter.index();
                unsafe_to2 = second + 1;
                (skippy_iter.may_skip(&skippy_iter.buffer.info[second]) == MaySkip::No)
                    .then_some((first, Some(second)))
            } else {
                Some((first, None))
            }
        }
    } else {
        let mut unsafe_to_concat = false;
        for off in rule_offsets {
            let Some(data) = rule_data_at(set_data, off, chained) else {
                continue;
            };
            let rule = ParsedRule::parse(data, chained);
            if !rule.input.is_empty() || !rule.lookahead.is_empty() {
                unsafe_to_concat = true;
                continue;
            }
            if rule.apply(ctx, chained, values) {
                if unsafe_to_concat {
                    ctx.buffer
                        .unsafe_to_concat(Some(ctx.buffer.idx), Some(unsafe_to1));
                }
                return Some(());
            }
        }
        if unsafe_to_concat {
            ctx.buffer
                .unsafe_to_concat(Some(ctx.buffer.idx), Some(unsafe_to1));
        }
        return None;
    };
    // The first value of the rule before, which did not match.
    let mut skipped = None;
    for off in rule_offsets {
        let Some(data) = rule_data_at(set_data, off, chained) else {
            continue;
        };
        if let Some((first, second)) = glyphs {
            // Skip ahead to next possible first glyph match.
            if skipped.is_some() && rule_first_input(&data, chained) == skipped {
                continue;
            }
            skipped = None;
            // Probe the first two values without parsing the whole rule;
            // most visited rules are rejected on these probes and never pay
            // for a full parse.
            match rule_prematch(ctx.buffer, data, chained, values, first, second) {
                Ok(()) => {}
                Err(RuleMismatch::First(value)) => {
                    unsafe_to = unsafe_to.or(Some(unsafe_to1));
                    skipped = value;
                    continue;
                }
                Err(RuleMismatch::Second) => {
                    unsafe_to = Some(unsafe_to2);
                    continue;
                }
            }
        }
        if ParsedRule::parse(data, chained).apply(ctx, chained, values) {
            if let Some(unsafe_to) = unsafe_to {
                ctx.buffer
                    .unsafe_to_concat(Some(ctx.buffer.idx), Some(unsafe_to));
            }
            return Some(());
        }
    }
    if let Some(unsafe_to) = unsafe_to {
        ctx.buffer
            .unsafe_to_concat(Some(ctx.buffer.idx), Some(unsafe_to));
    }
    None
}
