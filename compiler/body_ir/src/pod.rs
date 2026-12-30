//! Zero-copy Pod serialization and demand-paged `mmap` decoding for [`crate::BodyIr`].
//!
//! Layout guarantees (`04-downstream-no-package.md` §4.2):
//! - Every section offset is aligned to 8 bytes relative to the start of the blob.
//! - Hot sections precede cold sections (`spans`, `pat_spans`, `expansions`) at the tail so
//!   `.flimg` demand-paging never faults cold diagnostic pages during hot passes.
//! - Zero invalid-discriminant UB: every serialized slice is a sealed `#[repr(C)]` or
//!   `#[repr(transparent)]` Pod type whose bit patterns are all valid in Rust.
//! - All bounds, lengths, magic/version tags, and pointer alignments are validated before
//!   creating any zero-copy slice reference.

use crate::contracts::{
    BodyContractsRef, BodyFragmentRef, CompactOutcomeCase, CompactOutcomes, CompactOutcomesRef,
    EntrySnapshot, FragmentCaptureEntry, FragmentContextEntry, FragmentPortEntry, ParamDefault,
    PredicateLabel,
};
use crate::handles::{
    BodyIrHeader, ExpansionSource, ExprId, LocalMeta, RawOp, RawPatOp, ReturnEmptyReplacement,
    RuntimeDelivery, RuntimeEnvId, RuntimeEnvParam, SmallRange, SourceRange, TermId, TypeRef,
};
use crate::ir::{BodyIr, BodyIrRef, FragmentsRef, MatchPlansRef, TypeRefColumnRef};
use crate::match_plan::{
    CompactCaseViewOps, CompactDagNode, CompactListViewOps, CompactMatchPlanRef, CompactViewCall,
    MatchPlanFlags,
};
use crate::patterns::PatternStoreRef;
use std::fmt;

/// Magic bytes identifying a serialized `BodyIr` Pod blob.
pub const BODY_POD_MAGIC: [u8; 4] = *b"BDIR";

/// Current `BodyIr` Pod format version.
pub const BODY_POD_VERSION: u32 = 4;

/// Error returned when validating or zero-copy slicing a serialized `BodyIr` Pod blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PodError {
    Truncated,
    Misaligned,
    BadMagic([u8; 4]),
    UnsupportedVersion(u32),
    InvalidSectionBounds,
    LengthMismatch,
    InvalidOutcomeTag(u8),
}

impl fmt::Display for PodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("body_ir pod buffer truncated"),
            Self::Misaligned => f.write_str("body_ir pod buffer or section misaligned"),
            Self::BadMagic(m) => write!(f, "body_ir pod bad magic: {m:?}"),
            Self::UnsupportedVersion(v) => write!(f, "body_ir pod unsupported version: {v}"),
            Self::InvalidSectionBounds => f.write_str("body_ir pod section out of bounds"),
            Self::LengthMismatch => f.write_str("body_ir pod SoA column length mismatch"),
            Self::InvalidOutcomeTag(t) => write!(f, "body_ir pod invalid outcome tag: {t}"),
        }
    }
}

impl std::error::Error for PodError {}

/// Offset + element count descriptor inside a `BodyIr` Pod blob (`8 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PodSection {
    pub byte_offset: u32,
    pub elem_count: u32,
}

/// Fixed-size Pod header at offset `0` of every serialized `BodyIr` blob (`272 B`, 8-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct BodyPodHeader {
    pub magic: [u8; 4],
    pub version: u32,
    pub total_bytes: u32,
    pub root: ExprId,
    pub body_header: BodyIrHeader,

    pub contracts_preconditions: SmallRange,
    pub contracts_postconditions: SmallRange,
    pub contracts_decreases: SmallRange,
    pub contracts_reachability: SmallRange,

    pub outcomes_tag: u8,
    pub _pad0: [u8; 3],
    pub outcomes_effect: ExprId,
    pub outcomes_source: SourceRange,

    // Hot sections
    pub sec_ops: PodSection,
    pub sec_data: PodSection,
    pub sec_ty_cores: PodSection,
    pub sec_ty_envs: PodSection,
    pub sec_extra: PodSection,
    pub sec_pat_ops: PodSection,
    pub sec_pat_data: PodSection,
    pub sec_pat_extra: PodSection,
    pub sec_locals: PodSection,
    pub sec_env_params: PodSection,
    pub sec_runtime_deliveries: PodSection,
    pub sec_return_empty_replacements: PodSection,
    pub sec_entry_snapshots: PodSection,
    pub sec_defaults: PodSection,
    pub sec_outcome_cases: PodSection,
    pub sec_predicate_labels: PodSection,
    pub sec_match_plan_dir: PodSection,
    pub sec_fragment_dir: PodSection,

    // Cold sections (placed at tail of blob for OS demand-paging isolation)
    pub sec_spans: PodSection,
    pub sec_pat_spans: PodSection,
    pub sec_expansions: PodSection,
}

/// Directory entry for a single zero-copy [`CompactMatchPlanRef`] (`64 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchPlanPodDirEntry {
    pub scrutinee_ty: TypeRef,
    pub dag_root: u32,
    pub flags: u8,
    pub _pad: [u8; 3],
    pub sec_dag_nodes: PodSection,
    pub sec_dag_extra: PodSection,
    pub sec_list_views: PodSection,
    pub sec_case_views: PodSection,
    pub sec_view_calls: PodSection,
    pub sec_unreachable_arms: PodSection,
}

/// Directory entry for a single zero-copy [`BodyFragmentRef`] (`40 B`, Pod).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FragmentPodDirEntry {
    pub result_ty: TypeRef,
    pub ir_byte_offset: u32,
    pub ir_byte_len: u32,
    pub sec_context: PodSection,
    pub sec_ports: PodSection,
    pub sec_captures: PodSection,
}

/// Sealed marker trait for verified `#[repr(C)]`/`#[repr(transparent)]` Pod types with
/// no invalid bit patterns and no drop glue.
///
/// # Safety
/// Every implementing type must be `Copy + 'static`, have fixed C/transparent layout,
/// and treat all byte patterns as valid values.
unsafe trait Pod: Copy + 'static {}

unsafe impl Pod for u8 {}

unsafe impl Pod for u16 {}

unsafe impl Pod for u32 {}

unsafe impl Pod for u64 {}

unsafe impl Pod for RawOp {}

unsafe impl Pod for RawPatOp {}

unsafe impl Pod for TermId {}

unsafe impl Pod for RuntimeEnvId {}

unsafe impl Pod for SourceRange {}

unsafe impl Pod for ExpansionSource {}

unsafe impl Pod for LocalMeta {}

unsafe impl Pod for RuntimeEnvParam {}

unsafe impl Pod for RuntimeDelivery {}

unsafe impl Pod for ReturnEmptyReplacement {}

unsafe impl Pod for EntrySnapshot {}

unsafe impl Pod for ParamDefault {}

unsafe impl Pod for CompactOutcomeCase {}

unsafe impl Pod for PredicateLabel {}

unsafe impl Pod for CompactDagNode {}

unsafe impl Pod for CompactListViewOps {}

unsafe impl Pod for CompactCaseViewOps {}

unsafe impl Pod for CompactViewCall {}

unsafe impl Pod for FragmentContextEntry {}

unsafe impl Pod for FragmentPortEntry {}

unsafe impl Pod for FragmentCaptureEntry {}

unsafe impl Pod for BodyPodHeader {}

unsafe impl Pod for MatchPlanPodDirEntry {}

unsafe impl Pod for FragmentPodDirEntry {}

/// Owned 8-byte aligned byte buffer suitable for zero-copy [`BodyIrRef::from_bytes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlignedPodBytes {
    words: Vec<u64>,
    byte_len: usize,
}

impl AlignedPodBytes {
    pub fn from_slice(bytes: &[u8]) -> Self {
        let word_len = bytes.len().div_ceil(8);
        let mut words = vec![0u64; word_len];
        if !bytes.is_empty() {
            // Safety: `words` has at least `bytes.len()` writable bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    words.as_mut_ptr() as *mut u8,
                    bytes.len(),
                );
            }
        }
        Self {
            words,
            byte_len: bytes.len(),
        }
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        // Safety: `words` contains `word_len * 8 >= byte_len` initialized bytes.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr() as *const u8, self.byte_len) }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.byte_len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.byte_len == 0
    }
}

// ============================================================================
// Writer
// ============================================================================

#[inline]
fn pad_to_8(buf: &mut Vec<u8>, base: usize) {
    let rel = buf.len() - base;
    let rem = rel & 7;
    if rem != 0 {
        buf.resize(buf.len() + (8 - rem), 0);
    }
}

fn push_pod_slice<T: Pod>(buf: &mut Vec<u8>, base: usize, slice: &[T]) -> PodSection {
    if slice.is_empty() {
        return PodSection::default();
    }
    pad_to_8(buf, base);
    let rel_off = u32::try_from(buf.len() - base).expect("BodyIr Pod blob exceeds 4 GiB");
    let byte_len = std::mem::size_of_val(slice);
    let raw = unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, byte_len) };
    buf.extend_from_slice(raw);
    PodSection {
        byte_offset: rel_off,
        elem_count: u32::try_from(slice.len()).expect("BodyIr section count exceeds u32::MAX"),
    }
}

/// Serialize `body` into a standalone Pod byte buffer (8-byte internal alignment).
pub fn write_body_ir_bytes(body: &BodyIr) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.approx_bytes() + std::mem::size_of::<BodyPodHeader>());
    write_body_ir_into(body, &mut out);
    out
}

/// Serialize `body` into a guaranteed 8-byte aligned [`AlignedPodBytes`] buffer.
pub fn write_body_ir_aligned(body: &BodyIr) -> AlignedPodBytes {
    let bytes = write_body_ir_bytes(body);
    AlignedPodBytes::from_slice(&bytes)
}

/// Append a self-contained `BodyIr` Pod blob into `out` (starting at the current 8-byte aligned
/// cursor), returning the relative `(offset, byte_len)` of the written blob.
pub fn write_body_ir_into(body: &BodyIr, out: &mut Vec<u8>) -> (usize, usize) {
    let rem = out.len() & 7;
    if rem != 0 {
        out.resize(out.len() + (8 - rem), 0);
    }
    let base = out.len();
    let header_size = std::mem::size_of::<BodyPodHeader>();
    out.resize(base + header_size, 0);

    let (outcomes_tag, outcomes_effect, outcomes_source, outcome_cases_slice): (
        u8,
        ExprId,
        SourceRange,
        &[CompactOutcomeCase],
    ) = match &body.contracts.outcomes {
        None => (0, ExprId::NONE, SourceRange::DUMMY, &[]),
        Some(CompactOutcomes::Unconditional { effect, source }) => (1, *effect, *source, &[]),
        Some(CompactOutcomes::Conditional { cases, source }) => {
            (2, ExprId::NONE, *source, cases.as_slice())
        }
    };

    // --- Hot sections ---
    let sec_ops = push_pod_slice(out, base, &body.ops);
    let sec_data = push_pod_slice(out, base, &body.data);
    let sec_ty_cores = push_pod_slice(out, base, &body.tys.cores);
    let sec_ty_envs = push_pod_slice(out, base, &body.tys.envs);
    let sec_extra = push_pod_slice(out, base, &body.extra);
    let sec_pat_ops = push_pod_slice(out, base, &body.patterns.ops);
    let sec_pat_data = push_pod_slice(out, base, &body.patterns.data);
    let sec_pat_extra = push_pod_slice(out, base, &body.patterns.extra);
    let sec_locals = push_pod_slice(out, base, &body.locals);
    let sec_env_params = push_pod_slice(out, base, &body.env_params);
    let sec_runtime_deliveries = push_pod_slice(out, base, &body.runtime_deliveries);
    let sec_return_empty_replacements = push_pod_slice(out, base, &body.return_empty_replacements);
    let sec_entry_snapshots = push_pod_slice(out, base, &body.contracts.entry_snapshots);
    let sec_defaults = push_pod_slice(out, base, &body.contracts.defaults);
    let sec_outcome_cases = push_pod_slice(out, base, outcome_cases_slice);
    let sec_predicate_labels = push_pod_slice(out, base, &body.contracts.predicate_labels);

    // Match plans: write payload sections first, then directory.
    let mut mp_dir = Vec::with_capacity(body.match_plans.len());
    for mp in &body.match_plans {
        let sec_dag_nodes = push_pod_slice(out, base, &mp.dag_nodes);
        let sec_dag_extra = push_pod_slice(out, base, &mp.dag_extra);
        let sec_list_views = push_pod_slice(out, base, &mp.list_views);
        let sec_case_views = push_pod_slice(out, base, &mp.case_views);
        let sec_view_calls = push_pod_slice(out, base, &mp.view_calls);
        let sec_unreachable_arms = push_pod_slice(out, base, &mp.unreachable_arms);
        mp_dir.push(MatchPlanPodDirEntry {
            scrutinee_ty: mp.scrutinee_ty,
            dag_root: mp.dag_root,
            flags: mp.flags.bits(),
            _pad: [0; 3],
            sec_dag_nodes,
            sec_dag_extra,
            sec_list_views,
            sec_case_views,
            sec_view_calls,
            sec_unreachable_arms,
        });
    }
    let sec_match_plan_dir = push_pod_slice(out, base, &mp_dir);

    // Quote fragments: recursively write each nested BodyIr blob + context/ports, then directory.
    let mut frag_dir = Vec::with_capacity(body.quote_fragments.len());
    for frag in &body.quote_fragments {
        pad_to_8(out, base);
        let (sub_abs, sub_len) = write_body_ir_into(&frag.ir, out);
        let sec_context = push_pod_slice(out, base, &frag.context);
        let sec_ports = push_pod_slice(out, base, &frag.ports);
        let sec_captures = push_pod_slice(out, base, &frag.capture_outer_locals);
        frag_dir.push(FragmentPodDirEntry {
            result_ty: frag.result_ty,
            ir_byte_offset: u32::try_from(sub_abs - base).expect("fragment offset overflow"),
            ir_byte_len: u32::try_from(sub_len).expect("fragment len overflow"),
            sec_context,
            sec_ports,
            sec_captures,
        });
    }
    let sec_fragment_dir = push_pod_slice(out, base, &frag_dir);

    // --- Cold sections (tail) ---
    let sec_spans = push_pod_slice(out, base, &body.spans);
    let sec_pat_spans = push_pod_slice(out, base, &body.pat_spans);
    let sec_expansions = push_pod_slice(out, base, &body.expansions);

    pad_to_8(out, base);
    let total_bytes = u32::try_from(out.len() - base).expect("BodyIr Pod total_bytes overflow");

    let header = BodyPodHeader {
        magic: BODY_POD_MAGIC,
        version: BODY_POD_VERSION,
        total_bytes,
        root: body.root,
        body_header: body.header,
        contracts_preconditions: body.contracts.preconditions,
        contracts_postconditions: body.contracts.postconditions,
        contracts_decreases: body.contracts.decreases,
        contracts_reachability: body.contracts.result_reachability,
        outcomes_tag,
        _pad0: [0; 3],
        outcomes_effect,
        outcomes_source,
        sec_ops,
        sec_data,
        sec_ty_cores,
        sec_ty_envs,
        sec_extra,
        sec_pat_ops,
        sec_pat_data,
        sec_pat_extra,
        sec_locals,
        sec_env_params,
        sec_runtime_deliveries,
        sec_return_empty_replacements,
        sec_entry_snapshots,
        sec_defaults,
        sec_outcome_cases,
        sec_predicate_labels,
        sec_match_plan_dir,
        sec_fragment_dir,
        sec_spans,
        sec_pat_spans,
        sec_expansions,
    };

    let hdr_bytes = unsafe {
        std::slice::from_raw_parts(&header as *const BodyPodHeader as *const u8, header_size)
    };
    out[base..base + header_size].copy_from_slice(hdr_bytes);
    (base, total_bytes as usize)
}

// ============================================================================
// Zero-copy reader
// ============================================================================

fn read_pod_ref<T: Pod>(bytes: &[u8], offset: usize) -> Result<&T, PodError> {
    let size = std::mem::size_of::<T>();
    let end = offset.checked_add(size).ok_or(PodError::Truncated)?;
    if end > bytes.len() {
        return Err(PodError::Truncated);
    }
    let ptr = unsafe { bytes.as_ptr().add(offset) };
    if (ptr as usize) % std::mem::align_of::<T>() != 0 {
        return Err(PodError::Misaligned);
    }
    // Safety: bounds and alignment verified, T: Pod guarantees all bit patterns valid.
    Ok(unsafe { &*(ptr as *const T) })
}

fn read_pod_slice<T: Pod>(bytes: &[u8], sec: PodSection) -> Result<&[T], PodError> {
    if sec.elem_count == 0 {
        return Ok(&[]);
    }
    let offset = sec.byte_offset as usize;
    let count = sec.elem_count as usize;
    let byte_len = count
        .checked_mul(std::mem::size_of::<T>())
        .ok_or(PodError::InvalidSectionBounds)?;
    let end = offset
        .checked_add(byte_len)
        .ok_or(PodError::InvalidSectionBounds)?;
    if end > bytes.len() {
        return Err(PodError::InvalidSectionBounds);
    }
    let ptr = unsafe { bytes.as_ptr().add(offset) };
    if (ptr as usize) % std::mem::align_of::<T>() != 0 {
        return Err(PodError::Misaligned);
    }
    // Safety: bounds and alignment verified, T: Pod guarantees all bit patterns valid.
    Ok(unsafe { std::slice::from_raw_parts(ptr as *const T, count) })
}

/// Zero-copy decode of a `BodyIr` Pod byte slice (e.g. from `.flimg` `mmap`).
pub fn body_ir_ref_from_bytes<'a>(bytes: &'a [u8]) -> Result<BodyIrRef<'a>, PodError> {
    if (bytes.as_ptr() as usize) % 8 != 0 {
        return Err(PodError::Misaligned);
    }
    let hdr = read_pod_ref::<BodyPodHeader>(bytes, 0)?;
    if hdr.magic != BODY_POD_MAGIC {
        return Err(PodError::BadMagic(hdr.magic));
    }
    if hdr.version != BODY_POD_VERSION {
        return Err(PodError::UnsupportedVersion(hdr.version));
    }
    let total = hdr.total_bytes as usize;
    if total < std::mem::size_of::<BodyPodHeader>() || total > bytes.len() {
        return Err(PodError::Truncated);
    }
    let blob = &bytes[..total];

    let ops = read_pod_slice::<RawOp>(blob, hdr.sec_ops)?;
    let data = read_pod_slice::<u64>(blob, hdr.sec_data)?;
    let ty_cores = read_pod_slice::<TermId>(blob, hdr.sec_ty_cores)?;
    let ty_envs = read_pod_slice::<RuntimeEnvId>(blob, hdr.sec_ty_envs)?;
    let extra = read_pod_slice::<u32>(blob, hdr.sec_extra)?;

    let pat_ops = read_pod_slice::<RawPatOp>(blob, hdr.sec_pat_ops)?;
    let pat_data = read_pod_slice::<u64>(blob, hdr.sec_pat_data)?;
    let pat_extra = read_pod_slice::<u32>(blob, hdr.sec_pat_extra)?;

    let locals = read_pod_slice::<LocalMeta>(blob, hdr.sec_locals)?;
    let env_params = read_pod_slice::<RuntimeEnvParam>(blob, hdr.sec_env_params)?;
    let runtime_deliveries = read_pod_slice::<RuntimeDelivery>(blob, hdr.sec_runtime_deliveries)?;
    let return_empty_replacements =
        read_pod_slice::<ReturnEmptyReplacement>(blob, hdr.sec_return_empty_replacements)?;

    let entry_snapshots = read_pod_slice::<EntrySnapshot>(blob, hdr.sec_entry_snapshots)?;
    let defaults = read_pod_slice::<ParamDefault>(blob, hdr.sec_defaults)?;
    let outcome_cases = read_pod_slice::<CompactOutcomeCase>(blob, hdr.sec_outcome_cases)?;
    let predicate_labels = read_pod_slice::<PredicateLabel>(blob, hdr.sec_predicate_labels)?;

    let match_plan_dir = read_pod_slice::<MatchPlanPodDirEntry>(blob, hdr.sec_match_plan_dir)?;
    let fragment_dir = read_pod_slice::<FragmentPodDirEntry>(blob, hdr.sec_fragment_dir)?;

    let spans = read_pod_slice::<SourceRange>(blob, hdr.sec_spans)?;
    let pat_spans = read_pod_slice::<SourceRange>(blob, hdr.sec_pat_spans)?;
    let expansions = read_pod_slice::<ExpansionSource>(blob, hdr.sec_expansions)?;

    // Validate SoA column length invariants.
    if ops.len() != data.len() || ops.len() != ty_cores.len() || ops.len() != spans.len() {
        return Err(PodError::LengthMismatch);
    }
    if !ty_envs.is_empty() && ty_envs.len() != ty_cores.len() {
        return Err(PodError::LengthMismatch);
    }
    if pat_ops.len() != pat_data.len() || pat_ops.len() != pat_spans.len() {
        return Err(PodError::LengthMismatch);
    }

    let outcomes = match hdr.outcomes_tag {
        0 => None,
        1 => Some(CompactOutcomesRef::Unconditional {
            effect: hdr.outcomes_effect,
            source: hdr.outcomes_source,
        }),
        2 => Some(CompactOutcomesRef::Conditional {
            cases: outcome_cases,
            source: hdr.outcomes_source,
        }),
        other => return Err(PodError::InvalidOutcomeTag(other)),
    };

    // Validate nested directory entries up front so `.to_owned()` and `.get()` cannot see corrupt metadata.
    for &entry in match_plan_dir {
        let _ = decode_match_plan_pod(entry, blob)?;
    }
    for &entry in fragment_dir {
        let _ = decode_fragment_pod(entry, blob)?;
    }

    Ok(BodyIrRef {
        header: hdr.body_header,
        ops,
        data,
        tys: TypeRefColumnRef {
            cores: ty_cores,
            envs: ty_envs,
        },
        extra,
        patterns: PatternStoreRef {
            ops: pat_ops,
            data: pat_data,
            extra: pat_extra,
        },
        locals,
        env_params,
        runtime_deliveries,
        return_empty_replacements,
        match_plans: MatchPlansRef::Pod {
            dir: match_plan_dir,
            blob,
        },
        contracts: BodyContractsRef {
            preconditions: hdr.contracts_preconditions,
            postconditions: hdr.contracts_postconditions,
            decreases: hdr.contracts_decreases,
            result_reachability: hdr.contracts_reachability,
            entry_snapshots,
            defaults,
            outcomes,
            predicate_labels,
        },
        quote_fragments: FragmentsRef::Pod {
            dir: fragment_dir,
            blob,
        },
        root: hdr.root,
        spans,
        pat_spans,
        expansions,
    })
}

pub(crate) fn decode_match_plan_pod<'a>(
    entry: MatchPlanPodDirEntry,
    blob: &'a [u8],
) -> Result<CompactMatchPlanRef<'a>, PodError> {
    let dag_nodes = read_pod_slice::<CompactDagNode>(blob, entry.sec_dag_nodes)?;
    let dag_extra = read_pod_slice::<u32>(blob, entry.sec_dag_extra)?;
    let list_views = read_pod_slice::<CompactListViewOps>(blob, entry.sec_list_views)?;
    let case_views = read_pod_slice::<CompactCaseViewOps>(blob, entry.sec_case_views)?;
    let view_calls = read_pod_slice::<CompactViewCall>(blob, entry.sec_view_calls)?;
    let unreachable_arms = read_pod_slice::<u16>(blob, entry.sec_unreachable_arms)?;
    Ok(CompactMatchPlanRef {
        scrutinee_ty: entry.scrutinee_ty,
        flags: MatchPlanFlags::from_bits_truncate(entry.flags),
        dag_root: entry.dag_root,
        dag_nodes,
        dag_extra,
        list_views,
        case_views,
        view_calls,
        unreachable_arms,
    })
}

pub(crate) fn decode_fragment_pod<'a>(
    entry: FragmentPodDirEntry,
    blob: &'a [u8],
) -> Result<BodyFragmentRef<'a>, PodError> {
    let start = entry.ir_byte_offset as usize;
    let len = entry.ir_byte_len as usize;
    let end = start
        .checked_add(len)
        .ok_or(PodError::InvalidSectionBounds)?;
    if end > blob.len() {
        return Err(PodError::InvalidSectionBounds);
    }
    let ir = body_ir_ref_from_bytes(&blob[start..end])?;
    let context = read_pod_slice::<FragmentContextEntry>(blob, entry.sec_context)?;
    let ports = read_pod_slice::<FragmentPortEntry>(blob, entry.sec_ports)?;
    let capture_outer_locals = read_pod_slice::<FragmentCaptureEntry>(blob, entry.sec_captures)?;
    Ok(BodyFragmentRef {
        ir,
        context,
        ports,
        capture_outer_locals,
        result_ty: entry.result_ty,
    })
}

const _: () = {
    assert!(std::mem::size_of::<PodSection>() == 8);
    assert!(std::mem::size_of::<BodyPodHeader>() == 272);
    assert!(std::mem::align_of::<BodyPodHeader>() == 8);
    assert!(std::mem::size_of::<MatchPlanPodDirEntry>() == 64);
    assert!(std::mem::size_of::<FragmentPodDirEntry>() == 40);
};
