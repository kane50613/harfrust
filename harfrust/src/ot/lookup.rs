use crate::{
    ot::apply::{
        Apply, ApplyContext, SubtableExternalCache, SubtableExternalCacheMode, WouldApply,
        WouldApplyContext,
    },
    ot::contextual::RuleSets,
    ot::layout::LayoutTableKind,
    set_digest::SetDigest,
    GlyphInfo,
};
use alloc::vec::Vec;
use read_fonts::{
    tables::{
        gpos::{
            CursivePosFormat1, Gpos, MarkBasePosFormat1, MarkLigPosFormat1, MarkMarkPosFormat1,
            PairPosFormat1, PairPosFormat2, SinglePosFormat1, SinglePosFormat2,
        },
        gsub::{
            AlternateSubstFormat1, ExtensionSubstFormat1, Gsub, LigatureSubstFormat1,
            MultipleSubstFormat1, ReverseChainSingleSubstFormat1, SingleSubstFormat1,
            SingleSubstFormat2,
        },
        layout::{
            ChainedSequenceContextFormat1, ChainedSequenceContextFormat2,
            ChainedSequenceContextFormat3, ClassDef, CoverageTable, Lookup, LookupFlag,
            SequenceContextFormat1, SequenceContextFormat2, SequenceContextFormat3,
        },
    },
    types::Offset16,
    FontData, FontRead, Offset, ReadError, ResolveOffset,
};

pub struct LookupData<'a> {
    /// Offset of the lookup from the base of the layout table.
    offset: usize,
    /// True if the lookup comes from GSUB.
    is_subst: bool,
    /// Data of the layout table.
    table_data: FontData<'a>,
}

pub trait LookupHost<'a> {
    fn lookup_count(&self) -> u16;
    fn lookup_data(&self, index: u16) -> Result<LookupData<'a>, ReadError>;
}

impl<'a> LookupHost<'a> for Gsub<'a> {
    fn lookup_count(&self) -> u16 {
        self.lookup_list()
            .map(|list| list.lookup_count())
            .unwrap_or_default()
    }

    fn lookup_data(&self, index: u16) -> Result<LookupData<'a>, ReadError> {
        let list = self.lookup_list()?;
        let offset = list
            .lookup_offsets()
            .get(index as usize)
            .ok_or(ReadError::OutOfBounds)?
            .get()
            .to_usize()
            + self.lookup_list_offset().to_usize();
        Ok(LookupData {
            offset,
            is_subst: true,
            table_data: self.offset_data(),
        })
    }
}

impl<'a> LookupHost<'a> for Gpos<'a> {
    fn lookup_count(&self) -> u16 {
        self.lookup_list()
            .map(|list| list.lookup_count())
            .unwrap_or_default()
    }

    fn lookup_data(&self, index: u16) -> Result<LookupData<'a>, ReadError> {
        let list = self.lookup_list()?;
        let offset = list
            .lookup_offsets()
            .get(index as usize)
            .ok_or(ReadError::OutOfBounds)?
            .get()
            .to_usize()
            + self.lookup_list_offset().to_usize();
        Ok(LookupData {
            offset,
            is_subst: false,
            table_data: self.offset_data(),
        })
    }
}

#[cfg(feature = "std")]
mod cache {
    use super::{LookupHost, LookupInfo};
    use std::sync::OnceLock;

    #[derive(Default)]
    pub(crate) struct LookupCache {
        lookups: Vec<OnceLock<Option<Box<LookupInfo>>>>,
    }

    impl LookupCache {
        pub fn new<'a>(host: &impl LookupHost<'a>) -> Self {
            let mut lookups = Vec::new();
            lookups.resize_with(host.lookup_count() as usize, Default::default);
            Self { lookups }
        }

        pub fn get<'a>(&self, host: &impl LookupHost<'a>, index: u16) -> Option<&LookupInfo> {
            self.lookups
                .get(index as usize)?
                .get_or_init(|| {
                    host.lookup_data(index)
                        .ok()
                        .and_then(|data| LookupInfo::new(&data))
                        .map(Box::new)
                })
                .as_ref()
                .map(|v| &**v)
        }
    }
}

#[cfg(not(feature = "std"))]
mod cache {
    use super::{LookupHost, LookupInfo, Vec};

    #[derive(Default)]
    pub(crate) struct LookupCache {
        lookups: Vec<Option<LookupInfo>>,
    }

    impl LookupCache {
        pub fn new<'a>(host: &impl LookupHost<'a>) -> Self {
            let count = host.lookup_count();
            let mut lookups = Vec::with_capacity(count as usize);
            for i in 0..count {
                lookups.push(
                    host.lookup_data(i)
                        .ok()
                        .and_then(|data| LookupInfo::new(&data)),
                );
            }
            Self { lookups }
        }

        pub fn get<'a>(&self, _host: &impl LookupHost<'a>, index: u16) -> Option<&LookupInfo> {
            self.lookups.get(index as usize)?.as_ref()
        }
    }
}

pub(crate) use cache::LookupCache;

fn is_extension_lookup_type(is_subst: bool, lookup_type: u8) -> bool {
    (is_subst && lookup_type == 7) || (!is_subst && lookup_type == 9)
}

fn is_reversed(table_data: FontData, lookup: &Lookup<()>, lookup_offset: usize) -> Option<bool> {
    match lookup.lookup_type() {
        // Reverse chain context
        8 => Some(true),
        // Extension table
        7 => {
            let offset = lookup_offset + lookup.subtable_offsets().first()?.get().to_usize();
            let data = table_data.split_off(offset)?;
            let ext = ExtensionSubstFormat1::<()>::read(data).ok()?;
            if is_extension_lookup_type(true, ext.extension_lookup_type() as u8) {
                return None;
            }
            Some(ext.extension_lookup_type() == 8)
        }
        _ => Some(false),
    }
}

/// Cached information about a lookup.
#[derive(Default)]
pub struct LookupInfo {
    pub props: u32,
    pub is_subst: bool,
    pub is_reversed: bool,
    pub digest: SetDigest,
    pub digest_second: SetDigest,
    pub subtable_cache_user_idx: Option<usize>,
    pub subtables: Vec<SubtableInfo>,
}

impl LookupInfo {
    pub fn new(data: &LookupData) -> Option<Self> {
        let mut info = Self {
            is_subst: data.is_subst,
            ..Default::default()
        };
        let lookup_data = data.table_data.split_off(data.offset)?;
        let lookup: Lookup<()> = Lookup::read(lookup_data).ok()?;
        let lookup_type = lookup.lookup_type();
        let lookup_flag = lookup.lookup_flag();
        info.props = u32::from(lookup.lookup_flag().to_bits());
        if lookup_flag.to_bits() & LookupFlag::USE_MARK_FILTERING_SET.to_bits() != 0 {
            info.props |= (lookup.mark_filtering_set().unwrap_or_default() as u32) << 16;
        }
        if data.is_subst {
            info.is_reversed =
                is_reversed(data.table_data, &lookup, data.offset).unwrap_or_default();
        }
        let mut subtable_cache_user_cost = 0;
        info.subtables.reserve(lookup.sub_table_count() as usize);
        for (idx, subtable_offset) in lookup.subtable_offsets().iter().enumerate() {
            let cache_mode = if idx < 8 {
                SubtableExternalCacheMode::Full
            } else {
                SubtableExternalCacheMode::Small
            };
            let subtable_offset = subtable_offset.get().to_usize() + data.offset;
            if let Some((subtable_info, cache_cost, digest_second)) = SubtableInfo::new(
                data.table_data,
                subtable_offset as u32,
                data.is_subst,
                lookup_type as u8,
                cache_mode,
            ) {
                info.digest.union(&subtable_info.digest);
                info.digest_second.union(&digest_second);
                if cache_cost > subtable_cache_user_cost {
                    info.subtable_cache_user_idx = Some(info.subtables.len());
                    subtable_cache_user_cost = cache_cost;
                }
                info.subtables.push(subtable_info);
            }
        }
        info.subtables.shrink_to_fit();
        Some(info)
    }

    #[cfg(feature = "arabic_fallback")]
    pub(crate) fn new_subst(table_data: &[u8]) -> Option<Self> {
        Self::new(&LookupData {
            offset: 0,
            is_subst: true,
            table_data: FontData::new(table_data),
        })
    }

    pub fn props(&self) -> u32 {
        self.props
    }

    pub fn is_reverse(&self) -> bool {
        self.is_reversed
    }

    pub fn digest(&self) -> &SetDigest {
        &self.digest
    }

    pub fn digest_second(&self) -> &SetDigest {
        &self.digest_second
    }
}

impl LookupInfo {
    #[inline]
    pub(crate) fn apply(
        &self,
        ctx: &mut ApplyContext,
        table_data: &[u8],
        use_hot_subtable_cache: bool,
    ) -> Option<()> {
        let glyph = ctx.buffer.cur(0).glyph_id;
        if let [subtable_info] = self.subtables.as_slice() {
            // The lookup digest is the union of the subtable digests, so for
            // a single subtable it equals this subtable's digest, which the
            // caller has already tested; skip the redundant retest.
            let is_cached = use_hot_subtable_cache && (self.subtable_cache_user_idx == Some(0));
            return subtable_info.apply(ctx, table_data, is_cached);
        }
        for (subtable_idx, subtable_info) in self.subtables.iter().enumerate() {
            if !subtable_info.digest.may_have(glyph) {
                continue;
            }
            let is_cached =
                use_hot_subtable_cache && (self.subtable_cache_user_idx == Some(subtable_idx));
            if subtable_info.apply(ctx, table_data, is_cached).is_some() {
                return Some(());
            }
        }
        None
    }

    pub(crate) fn cache_enter(&self, ctx: &mut ApplyContext) -> bool {
        let Some(idx) = self.subtable_cache_user_idx else {
            return false;
        };
        let Some(subtable_info) = self.subtables.get(idx) else {
            return false;
        };
        if matches!(
            subtable_info.kind,
            SubtableKind::ContextFormat2 | SubtableKind::ChainedContextFormat2
        ) {
            cache_enter(ctx)
        } else {
            false
        }
    }
    pub(crate) fn cache_leave(&self, ctx: &mut ApplyContext) {
        let Some(idx) = self.subtable_cache_user_idx else {
            return;
        };
        let Some(subtable_info) = self.subtables.get(idx) else {
            return;
        };
        if matches!(
            subtable_info.kind,
            SubtableKind::ContextFormat2 | SubtableKind::ChainedContextFormat2
        ) {
            cache_leave(ctx);
        }
    }
}

impl LookupInfo {
    pub fn would_apply(&self, ot: &crate::ot::OtData<'_>, ctx: &WouldApplyContext) -> Option<bool> {
        let glyph = ctx.glyphs[0];
        if !self.digest.may_have(glyph.into()) {
            return Some(false);
        }
        let table_index = if self.is_subst {
            LayoutTableKind::Gsub
        } else {
            LayoutTableKind::Gpos
        };
        let table_data = ot.table_data(table_index)?;
        for subtable_info in &self.subtables {
            if !subtable_info.digest.may_have(glyph.into()) {
                continue;
            }
            let Some(data) = table_data.get(subtable_info.offset as usize..) else {
                continue;
            };
            let data = FontData::new(data);
            let result = match subtable_info.kind {
                SubtableKind::SingleSubst1 => {
                    SingleSubstFormat1::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::SingleSubst2 => {
                    SingleSubstFormat2::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::MultipleSubst1 => {
                    MultipleSubstFormat1::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::AlternateSubst1 => {
                    AlternateSubstFormat1::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::LigatureSubst1 => {
                    LigatureSubstFormat1::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::ReverseChainContext => {
                    ReverseChainSingleSubstFormat1::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::ContextFormat1 => {
                    SequenceContextFormat1::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::ContextFormat2 => {
                    SequenceContextFormat2::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::ContextFormat3 => {
                    SequenceContextFormat3::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::ChainedContextFormat1 => {
                    ChainedSequenceContextFormat1::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::ChainedContextFormat2 => {
                    ChainedSequenceContextFormat2::read(data).map(|t| t.would_apply(ctx))
                }
                SubtableKind::ChainedContextFormat3 => {
                    ChainedSequenceContextFormat3::read(data).map(|t| t.would_apply(ctx))
                }
                _ => continue,
            };
            if result == Ok(true) {
                return Some(true);
            }
        }
        None
    }
}

/// Cached information about a subtable.
pub struct SubtableInfo {
    /// The fully resolved type of the subtable.
    pub kind: SubtableKind,
    /// Byte offset to the subtable from the base of the GSUB or GPOS
    /// table.
    pub offset: u32,
    pub digest: SetDigest,
    pub apply_fns: [SubtableApplyFn; 2],
    pub external_cache: SubtableExternalCache,
}

pub type SubtableApplyFn = fn(&mut ApplyContext, &SubtableExternalCache, &[u8]) -> Option<()>;

impl SubtableInfo {
    #[inline]
    pub(crate) fn apply(
        &self,
        ctx: &mut ApplyContext,
        table_data: &[u8],
        is_cached: bool,
    ) -> Option<()> {
        let subtable_data = table_data.get(self.offset as usize..)?;
        self.apply_fns[is_cached as usize](ctx, &self.external_cache, subtable_data)
    }
}

fn coverage_digest(coverage: Result<CoverageTable, ReadError>) -> SetDigest {
    match coverage {
        Ok(coverage) => SetDigest::from_coverage(&coverage),
        Err(_) => SetDigest::full(),
    }
}

pub(crate) fn add_class(digest: &mut SetDigest, class_def: &ClassDef, class: u16) {
    if class == 0 {
        *digest = SetDigest::full();
        return;
    }

    for (glyph, glyph_class) in class_def.iter() {
        if glyph_class == class {
            digest.add(glyph.to_u32());
        }
    }
}

/// `classes` are the input and lookahead class definitions of a context subtable in format 2.
fn context_format2_digest<'a>(
    rule_sets: RuleSets<'_>,
    classes: [Result<ClassDef<'a>, ReadError>; 2],
) -> SetDigest {
    match classes {
        [Ok(input), Ok(lookahead)] => rule_sets.second_digest(Some([&input, &lookahead])),
        _ => SetDigest::full(),
    }
}

fn context_format3_digest(table: &SequenceContextFormat3) -> SetDigest {
    if table.coverages().len() <= 1 {
        SetDigest::full()
    } else {
        coverage_digest(table.coverages().get(1))
    }
}

fn chained_context_format3_digest(table: &ChainedSequenceContextFormat3) -> SetDigest {
    if table.input_coverages().len() > 1 {
        coverage_digest(table.input_coverages().get(1))
    } else if !table.lookahead_coverages().is_empty() {
        coverage_digest(table.lookahead_coverages().get(0))
    } else {
        SetDigest::full()
    }
}

fn pair_pos_format1_digest(table: &PairPosFormat1) -> SetDigest {
    let mut digest = SetDigest::new();
    for pair_set in table.pair_sets().iter() {
        let Ok(pair_set) = pair_set else {
            return SetDigest::full();
        };
        for pair_value in pair_set.pair_value_records().iter() {
            let Ok(pair_value) = pair_value else {
                return SetDigest::full();
            };
            digest.add(pair_value.second_glyph().to_u32());
        }
    }
    digest
}

fn apply_subtable<'a, T: Apply + FontRead<'a, Args = ()>>(
    ctx: &mut ApplyContext,
    external_cache: &SubtableExternalCache,
    table_data: &'a [u8],
) -> Option<()> {
    let table = T::read(FontData::new(table_data)).ok()?;
    table.apply_with_external_cache(ctx, external_cache)
}

fn apply_subtable_cached<'a, T: Apply + FontRead<'a, Args = ()>>(
    ctx: &mut ApplyContext,
    external_cache: &SubtableExternalCache,
    table_data: &'a [u8],
) -> Option<()> {
    let table = T::read(FontData::new(table_data)).ok()?;
    table.apply_cached(ctx, external_cache)
}

/// All possible subtables in a lookup.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SubtableKind {
    SingleSubst1,
    SingleSubst2,
    MultipleSubst1,
    AlternateSubst1,
    LigatureSubst1,
    SinglePos1,
    SinglePos2,
    PairPos1,
    PairPos2,
    CursivePos1,
    MarkBasePos1,
    MarkMarkPos1,
    MarkLigPos1,
    ContextFormat1,
    ContextFormat2,
    ContextFormat3,
    ChainedContextFormat1,
    ChainedContextFormat2,
    ChainedContextFormat3,
    ReverseChainContext,
}

impl SubtableKind {
    /// The kind of a subtable that is not an extension. Only the lookup types with more than one
    /// format look at `format`.
    fn new(is_subst: bool, lookup_type: u8, format: u16) -> Option<Self> {
        Some(match (is_subst, lookup_type, format) {
            (true, 1, 1) => Self::SingleSubst1,
            (true, 1, 2) => Self::SingleSubst2,
            (true, 2, _) => Self::MultipleSubst1,
            (true, 3, _) => Self::AlternateSubst1,
            (true, 4, _) => Self::LigatureSubst1,
            (true, 8, _) => Self::ReverseChainContext,
            (false, 1, 1) => Self::SinglePos1,
            (false, 1, 2) => Self::SinglePos2,
            (false, 2, 1) => Self::PairPos1,
            (false, 2, 2) => Self::PairPos2,
            (false, 3, _) => Self::CursivePos1,
            (false, 4, _) => Self::MarkBasePos1,
            (false, 5, _) => Self::MarkLigPos1,
            (false, 6, _) => Self::MarkMarkPos1,
            (true, 5, 1) | (false, 7, 1) => Self::ContextFormat1,
            (true, 5, 2) | (false, 7, 2) => Self::ContextFormat2,
            (true, 5, 3) | (false, 7, 3) => Self::ContextFormat3,
            (true, 6, 1) | (false, 8, 1) => Self::ChainedContextFormat1,
            (true, 6, 2) | (false, 8, 2) => Self::ChainedContextFormat2,
            (true, 6, 3) | (false, 8, 3) => Self::ChainedContextFormat3,
            _ => return None,
        })
    }

    /// How to apply a subtable without and with the classes of its glyphs in their syllables.
    fn apply_fns(self) -> [SubtableApplyFn; 2] {
        let apply: SubtableApplyFn = match self {
            Self::SingleSubst1 => |c, e, d| apply_subtable::<SingleSubstFormat1>(c, e, d),
            Self::SingleSubst2 => |c, e, d| apply_subtable::<SingleSubstFormat2>(c, e, d),
            Self::MultipleSubst1 => |c, e, d| apply_subtable::<MultipleSubstFormat1>(c, e, d),
            Self::AlternateSubst1 => |c, e, d| apply_subtable::<AlternateSubstFormat1>(c, e, d),
            Self::LigatureSubst1 => |c, e, d| apply_subtable::<LigatureSubstFormat1>(c, e, d),
            Self::SinglePos1 => |c, e, d| apply_subtable::<SinglePosFormat1>(c, e, d),
            Self::SinglePos2 => |c, e, d| apply_subtable::<SinglePosFormat2>(c, e, d),
            Self::PairPos1 => |c, e, d| apply_subtable::<PairPosFormat1>(c, e, d),
            Self::PairPos2 => |c, e, d| apply_subtable::<PairPosFormat2>(c, e, d),
            Self::CursivePos1 => |c, e, d| apply_subtable::<CursivePosFormat1>(c, e, d),
            Self::MarkBasePos1 => |c, e, d| apply_subtable::<MarkBasePosFormat1>(c, e, d),
            Self::MarkMarkPos1 => |c, e, d| apply_subtable::<MarkMarkPosFormat1>(c, e, d),
            Self::MarkLigPos1 => |c, e, d| apply_subtable::<MarkLigPosFormat1>(c, e, d),
            Self::ContextFormat1 => |c, e, d| apply_subtable::<SequenceContextFormat1>(c, e, d),
            Self::ContextFormat2 => {
                return [
                    |c, e, d| apply_subtable::<SequenceContextFormat2>(c, e, d),
                    |c, e, d| apply_subtable_cached::<SequenceContextFormat2>(c, e, d),
                ]
            }
            Self::ContextFormat3 => |c, e, d| apply_subtable::<SequenceContextFormat3>(c, e, d),
            Self::ChainedContextFormat1 => {
                |c, e, d| apply_subtable::<ChainedSequenceContextFormat1>(c, e, d)
            }
            Self::ChainedContextFormat2 => {
                return [
                    |c, e, d| apply_subtable::<ChainedSequenceContextFormat2>(c, e, d),
                    |c, e, d| apply_subtable_cached::<ChainedSequenceContextFormat2>(c, e, d),
                ]
            }
            Self::ChainedContextFormat3 => {
                |c, e, d| apply_subtable::<ChainedSequenceContextFormat3>(c, e, d)
            }
            Self::ReverseChainContext => {
                |c, e, d| apply_subtable::<ReverseChainSingleSubstFormat1>(c, e, d)
            }
        };
        [apply; 2]
    }
}

impl SubtableInfo {
    fn new(
        table_data: FontData,
        subtable_offset: u32,
        is_subst: bool,
        lookup_type: u8,
        cache_mode: SubtableExternalCacheMode,
    ) -> Option<(Self, u32, SetDigest)> {
        let data = table_data.split_off(subtable_offset as usize)?;
        if (is_subst, lookup_type) == (true, 7) || (is_subst, lookup_type) == (false, 9) {
            let ext = ExtensionSubstFormat1::<'_, ()>::read(data).ok()?;
            let ext_type = ext.extension_lookup_type() as u8;
            if is_extension_lookup_type(is_subst, ext_type) {
                return None;
            }
            let ext_offset = ext.extension_offset().to_u32();
            return Self::new(
                table_data,
                subtable_offset.checked_add(ext_offset)?,
                is_subst,
                ext_type,
                cache_mode,
            );
        }
        let kind = SubtableKind::new(is_subst, lookup_type, data.read_at(0).ok()?)?;
        // Where the offset of the first glyph's coverage is: after the format, or the first of the
        // input coverages in a context subtable in format 3.
        let coverage_at = match kind {
            SubtableKind::ContextFormat3 => 6,
            SubtableKind::ChainedContextFormat3 => {
                6 + 2 * usize::from(data.read_at::<u16>(2).ok()?)
            }
            _ => 2,
        };
        // The first glyph is in the coverage before it.
        if kind == SubtableKind::ContextFormat3 && data.read_at::<u16>(2) == Ok(0)
            || kind == SubtableKind::ChainedContextFormat3
                && data.read_at::<u16>(coverage_at - 2) == Ok(0)
        {
            return None;
        }
        let coverage = data
            .read_at::<Offset16>(coverage_at)
            .ok()?
            .resolve::<CoverageTable>(data)
            .ok()?;
        let cache = |table: &dyn Apply| table.external_cache_create(cache_mode);
        let mut external_cache = SubtableExternalCache::None;
        let mut cache_cost = 0;
        let digest_second = match kind {
            SubtableKind::LigatureSubst1 => {
                let table = LigatureSubstFormat1::read(data).ok()?;
                external_cache = cache(&table);
                super::gsub::collect_seconds(&table)
            }
            SubtableKind::PairPos1 => {
                let table = PairPosFormat1::read(data).ok()?;
                external_cache = cache(&table);
                pair_pos_format1_digest(&table)
            }
            SubtableKind::PairPos2 => {
                external_cache = cache(&PairPosFormat2::read(data).ok()?);
                SetDigest::full()
            }
            SubtableKind::CursivePos1 => coverage_digest(Ok(coverage.clone())),
            SubtableKind::MarkBasePos1 | SubtableKind::MarkLigPos1 | SubtableKind::MarkMarkPos1 => {
                // The glyphs the marks attach to.
                coverage_digest(data.read_at::<Offset16>(4).and_then(|at| at.resolve(data)))
            }
            SubtableKind::ContextFormat1 => RuleSets::format1(data, false).second_digest(None),
            SubtableKind::ContextFormat2 => {
                let table = SequenceContextFormat2::read(data).ok()?;
                external_cache = cache(&table);
                cache_cost = table.cache_cost();
                context_format2_digest(
                    RuleSets::format2(data, false),
                    [table.class_def(), table.class_def()],
                )
            }
            SubtableKind::ContextFormat3 => {
                context_format3_digest(&SequenceContextFormat3::read(data).ok()?)
            }
            SubtableKind::ChainedContextFormat1 => {
                RuleSets::format1(data, true).second_digest(None)
            }
            SubtableKind::ChainedContextFormat2 => {
                let table = ChainedSequenceContextFormat2::read(data).ok()?;
                external_cache = cache(&table);
                cache_cost = table.cache_cost();
                context_format2_digest(
                    RuleSets::format2(data, true),
                    [table.input_class_def(), table.lookahead_class_def()],
                )
            }
            SubtableKind::ChainedContextFormat3 => {
                chained_context_format3_digest(&ChainedSequenceContextFormat3::read(data).ok()?)
            }
            _ => SetDigest::full(),
        };
        let mut digest = SetDigest::new();
        digest.add_coverage(&coverage);
        Some((
            SubtableInfo {
                kind,
                offset: subtable_offset,
                digest,
                apply_fns: kind.apply_fns(),
                external_cache,
            },
            cache_cost,
            digest_second,
        ))
    }
}

fn cache_enter(ctx: &mut ApplyContext) -> bool {
    if !ctx.buffer.try_allocate_var(GlyphInfo::SYLLABLE_VAR) {
        return false;
    }
    for info in &mut ctx.buffer.info {
        info.set_syllable(255);
    }
    ctx.new_syllables = Some(255);
    true
}

fn cache_leave(ctx: &mut ApplyContext) {
    ctx.new_syllables = None;
    ctx.buffer.deallocate_var(GlyphInfo::SYLLABLE_VAR);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup_with_recursive_extension(lookup_type: u16) -> [u8; 16] {
        let mut data = [0; 16];
        // Lookup table.
        data[0..2].copy_from_slice(&lookup_type.to_be_bytes());
        data[4..6].copy_from_slice(&1u16.to_be_bytes());
        data[6..8].copy_from_slice(&8u16.to_be_bytes());
        // ExtensionSubstFormat1/ExtensionPosFormat1 subtable.
        data[8..10].copy_from_slice(&1u16.to_be_bytes());
        data[10..12].copy_from_slice(&lookup_type.to_be_bytes());
        data
    }

    #[test]
    fn gsub_extension_lookup_cannot_target_extension_lookup() {
        let data = lookup_with_recursive_extension(7);
        let lookup = LookupData {
            offset: 0,
            is_subst: true,
            table_data: FontData::new(&data),
        };
        let info = LookupInfo::new(&lookup).unwrap();

        assert!(info.subtables.is_empty());
    }

    #[test]
    fn gpos_extension_lookup_cannot_target_extension_lookup() {
        let data = lookup_with_recursive_extension(9);
        let lookup = LookupData {
            offset: 0,
            is_subst: false,
            table_data: FontData::new(&data),
        };
        let info = LookupInfo::new(&lookup).unwrap();

        assert!(info.subtables.is_empty());
    }
}
