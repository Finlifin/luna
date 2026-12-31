//! Layer 1: `Fcu` (Flurry Compilation Unit) — the sole long-lived `Send + Sync`
//! compilation database replacing `nir::program::Package` and monolithic `Checker`
//! (`02-fcu-and-concurrency.md` §2.2 & `04-downstream-no-package.md` §1).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use semantic_pool::{DeclId, SemanticPool, TermId};

use crate::decl_table::DenseDeclTable;
use crate::dep_graph::{DepGraph, Dependee};
use crate::diagnostics::DiagnosticStore;
use crate::handles::{MAX_THREADS, ThreadId, TypeHeadKey};
use crate::per_thread::{PerThread, UnitExecutor};
use crate::scheduler::{WeightedUnit, WorkStealingPool};
use crate::scratch::{ThreadScratch, ThreadStats};
use crate::single_flight::UnitTable;
use crate::summary::SummaryStore;
use crate::tables::{
    BodyStore, BuildConfigTracker, BuildInstanceTable, BuildObservationLog, ColdMetaStore,
    ComptimeMemoTable, FrozenImplIndex, FrozenInherentIndex, GlobalRuntimeOrigins, HirStore,
    ModuleTree, OpenInstanceTable, PackageTable, Protocols, RefinementPool,
};
use crate::wait_graph::WaitGraph;

/// Target platform description carried by an [`Fcu`] for `build.target` and layout queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FcuTargetSpec {
    pub arch: String,
    pub os: String,
    pub pointer_bits: u32,
    pub features: Vec<(String, bool)>,
}

impl FcuTargetSpec {
    pub fn host() -> Self {
        Self {
            arch: Self::normalize_arch(std::env::consts::ARCH),
            os: Self::normalize_os(std::env::consts::OS),
            pointer_bits: usize::BITS,
            features: Vec::new(),
        }
    }

    pub fn normalize_arch(raw: &str) -> String {
        let lower = raw.to_ascii_lowercase();
        match lower.as_str() {
            "x86_64" | "amd64" | "x86-64" => "x86_64".to_string(),
            "x86" | "i386" | "i486" | "i586" | "i686" => "x86".to_string(),
            "aarch64" | "aarch64_be" | "arm64" => "aarch64".to_string(),
            s if s.starts_with("armv") || s.starts_with("thumb") || s == "arm" => "arm".to_string(),
            s if s.starts_with("riscv64") => "riscv64".to_string(),
            s if s.starts_with("riscv32") => "riscv32".to_string(),
            "wasm" | "wasm32" => "wasm32".to_string(),
            "wasm64" => "wasm64".to_string(),
            _ => lower,
        }
    }

    pub fn normalize_os(raw: &str) -> String {
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("linux") {
            "linux".to_string()
        } else if lower.starts_with("darwin") || lower.starts_with("macos") {
            "macos".to_string()
        } else if lower.starts_with("windows")
            || lower.starts_with("mingw")
            || lower.starts_with("msvc")
            || lower.starts_with("cygwin")
        {
            "windows".to_string()
        } else if lower.starts_with("wasi") {
            "wasi".to_string()
        } else if lower.starts_with("freebsd") {
            "freebsd".to_string()
        } else if lower.starts_with("openbsd") {
            "openbsd".to_string()
        } else if lower.starts_with("netbsd") {
            "netbsd".to_string()
        } else if lower == "unix" || lower == "posix" {
            "unix".to_string()
        } else if lower == "freestanding" || lower == "none" {
            "unknown".to_string()
        } else {
            lower
        }
    }

    pub fn default_pointer_bits_for_arch(arch: &str) -> u32 {
        match arch {
            "x86" | "arm" | "riscv32" | "wasm32" | "mips" | "mipsel" | "powerpc" => 32,
            _ => 64,
        }
    }

    pub fn from_triple(triple: &str) -> Self {
        let mut parts = triple.split('-');
        let raw_arch = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        let arch = if raw_arch.is_empty() {
            Self::normalize_arch(std::env::consts::ARCH)
        } else {
            Self::normalize_arch(raw_arch)
        };
        let mut os = None;
        for part in &rest {
            let norm = Self::normalize_os(part);
            if matches!(
                norm.as_str(),
                "linux" | "macos" | "windows" | "wasi" | "freebsd" | "openbsd" | "netbsd" | "unix"
            ) {
                os = Some(norm);
                break;
            }
        }
        let os = os.unwrap_or_else(|| {
            if matches!(arch.as_str(), "wasm32" | "wasm64") {
                "unknown".to_string()
            } else {
                Self::normalize_os(std::env::consts::OS)
            }
        });
        let pointer_bits = Self::default_pointer_bits_for_arch(&arch);
        Self {
            arch,
            os,
            pointer_bits,
            features: Vec::new(),
        }
    }

    pub fn is_unix(&self) -> bool {
        matches!(
            self.os.as_str(),
            "linux" | "macos" | "freebsd" | "openbsd" | "netbsd" | "unix"
        )
    }

    pub fn is_wasm(&self) -> bool {
        matches!(self.arch.as_str(), "wasm32" | "wasm64")
    }

    pub fn is_wasi(&self) -> bool {
        self.os == "wasi"
    }

    pub fn canonical_llvm_triple(&self) -> String {
        match (self.arch.as_str(), self.os.as_str(), self.pointer_bits) {
            ("wasm32", "wasi", _) => "wasm32-wasip1".to_string(),
            ("wasm64", "wasi", _) => "wasm64-wasip1".to_string(),
            ("wasm32", "unknown", _) => "wasm32-unknown-unknown".to_string(),
            ("wasm64", "unknown", _) => "wasm64-unknown-unknown".to_string(),
            ("x86_64", "windows", _) => "x86_64-pc-windows-gnu".to_string(),
            ("x86", "windows", _) => "i686-pc-windows-gnu".to_string(),
            ("aarch64", "windows", _) => "aarch64-pc-windows-gnullvm".to_string(),
            ("x86_64", "macos", _) => "x86_64-apple-darwin".to_string(),
            ("aarch64", "macos", _) => "aarch64-apple-darwin".to_string(),
            ("x86_64", "linux", _) => "x86_64-unknown-linux-gnu".to_string(),
            ("x86", "linux", _) => "i686-unknown-linux-gnu".to_string(),
            ("aarch64", "linux", _) => "aarch64-unknown-linux-gnu".to_string(),
            ("arm", "linux", _) => "armv7-unknown-linux-gnueabihf".to_string(),
            ("riscv64", "linux", _) => "riscv64-unknown-linux-gnu".to_string(),
            ("riscv32", "linux", _) => "riscv32-unknown-linux-gnu".to_string(),
            ("x86_64", "unix", _) | ("x86_64", "freebsd", _) => {
                "x86_64-unknown-freebsd".to_string()
            }
            ("aarch64", "unix", _) | ("aarch64", "freebsd", _) => {
                "aarch64-unknown-freebsd".to_string()
            }
            ("riscv64", "unix", _) | ("riscv64", "freebsd", _) => {
                "riscv64-unknown-freebsd".to_string()
            }
            ("arm", "unix", _) => "armv7-unknown-freebsd".to_string(),
            ("x86", "unix", _) => "i686-unknown-freebsd".to_string(),
            ("riscv32", "unix", _) => "riscv32-unknown-linux-gnu".to_string(),
            (a, o, _) => format!("{a}-unknown-{o}"),
        }
    }
}

impl Default for FcuTargetSpec {
    fn default() -> Self {
        Self::host()
    }
}

/// Configuration parameters for constructing an `Fcu`.
#[derive(Clone, Debug)]
pub struct FcuConfig {
    pub num_threads: usize,
    pub track_deps: bool,
    pub body_ir_budget_bytes: usize,
    pub target_pointer_bits: u32,
    pub target_arch: String,
    pub target_os: String,
    pub target_features: Vec<(String, bool)>,
}

impl Default for FcuConfig {
    fn default() -> Self {
        let host = FcuTargetSpec::host();
        Self {
            num_threads: 1,
            track_deps: true,
            body_ir_budget_bytes: BodyStore::DEFAULT_BUDGET_BYTES,
            target_pointer_bits: host.pointer_bits,
            target_arch: host.arch,
            target_os: host.os,
            target_features: host.features,
        }
    }
}

/// Per-field bit layout for a pattern-encoded enum variant (`add: 0b0000000 (rs2: BitVec<5>) ...`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternEnumFieldSpec {
    pub name: semantic_pool::SymId,
    pub bit_start: u32,
    pub bit_width: u32,
    pub ty: semantic_pool::TermId,
}

/// Bit-mask/value or inclusive-interval encoding and field bit ranges for one variant of a
/// pattern-encoded enum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternEnumVariantSpec {
    /// Total bit width of this variant (`== PatternEnumLayout.bit_width` for fixed-width enums,
    /// or a positive multiple of `PatternEnumLayout.bit_width` for `.dst true` variable-width enums).
    pub bit_width: u32,
    pub fixed_mask: u128,
    pub fixed_value: u128,
    /// Optional sorted, disjoint, coalesced inclusive unsigned bit-intervals `(lo, hi)` within
    /// `0..2^bit_width` defining this variant's accepted bit encodings.
    ///
    /// - When empty, this variant is defined by the bitmask `(fixed_mask, fixed_value)`
    ///   (`BitVec` / explicit constant variants).
    /// - When non-empty, this variant is defined by the union of `[lo..=hi]` in `ranges`
    ///   (integer `Range` / `Or` / `Not` pattern variants; `fixed_mask` & `fixed_value` are `0`).
    pub ranges: Vec<(u128, u128)>,
    pub fields: Vec<PatternEnumFieldSpec>,
}

/// Normalize a set of inclusive unsigned bit-intervals `(lo, hi)` within `0..=max_val`:
/// clamp/filter empty intervals, sort ascending, and coalesce overlapping or adjacent ranges.
pub fn normalize_bit_ranges(mut ranges: Vec<(u128, u128)>, max_val: u128) -> Vec<(u128, u128)> {
    ranges.retain_mut(|(lo, hi)| {
        if *lo > max_val || *lo > *hi {
            return false;
        }
        if *hi > max_val {
            *hi = max_val;
        }
        true
    });
    ranges.sort_unstable_by_key(|&(lo, hi)| (lo, hi));
    let mut out: Vec<(u128, u128)> = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        if let Some(last) = out.last_mut()
            && (last.1 == u128::MAX || lo <= last.1 + 1)
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            out.push((lo, hi));
        }
    }
    out
}

/// Compute the complement of normalized inclusive bit-intervals `ranges` inside `0..=max_val`.
pub fn complement_bit_ranges(ranges: &[(u128, u128)], max_val: u128) -> Vec<(u128, u128)> {
    let mut out = Vec::new();
    let mut cur: u128 = 0;
    let mut done = false;
    for &(lo, hi) in ranges {
        if done {
            break;
        }
        if lo > cur {
            out.push((cur, lo - 1));
        }
        if hi >= max_val {
            done = true;
        } else {
            cur = hi + 1;
        }
    }
    if !done && cur <= max_val {
        out.push((cur, max_val));
    }
    out
}

#[inline]
fn bit_width_mask(width: u32) -> u128 {
    if width == 0 {
        0
    } else if width >= 128 {
        u128::MAX
    } else {
        (1u128 << width) - 1
    }
}

#[inline]
fn add_u129((hi, lo): (u128, u128), d_hi: u128, d_lo: u128) -> (u128, u128) {
    let (nlo, ov) = lo.overflowing_add(d_lo);
    (hi.saturating_add(d_hi).saturating_add(u128::from(ov)), nlo)
}

/// Return the smallest `width`-bit unsigned integer `x >= lo` satisfying `(x & mask) == (val & mask)`.
pub fn min_ge_matching_mask(lo: u128, mask: u128, val: u128, width: u32) -> Option<u128> {
    if width == 0 {
        return None;
    }
    let wmask = bit_width_mask(width);
    if lo > wmask {
        return None;
    }
    let mask = mask & wmask;
    let val = val & mask;
    let diff = (lo & mask) ^ val;
    if diff == 0 {
        return Some(lo);
    }
    let k = 127 - diff.leading_zeros();
    let k_bit = 1u128 << k;
    let pivot = if (val & k_bit) != 0 {
        k
    } else {
        let above_mask = if k + 1 >= 128 {
            0
        } else {
            wmask & !((1u128 << (k + 1)) - 1)
        };
        let free_zero_above = above_mask & !mask & !lo;
        if free_zero_above == 0 {
            return None;
        }
        free_zero_above.trailing_zeros()
    };
    let low_mask = if pivot == 0 { 0 } else { (1u128 << pivot) - 1 };
    let high_mask = wmask & !low_mask & !(1u128 << pivot);
    Some((lo & high_mask) | (1u128 << pivot) | (val & low_mask))
}

impl PatternEnumVariantSpec {
    /// Returns `true` iff raw `bit_width`-bit unsigned word `bits` belongs to this variant.
    pub fn matches_bits(&self, bits: u128) -> bool {
        let masked_bits = bits & bit_width_mask(self.bit_width);
        if self.ranges.is_empty() {
            (masked_bits & self.fixed_mask) == self.fixed_value
        } else {
            self.ranges
                .iter()
                .any(|&(lo, hi)| masked_bits >= lo && masked_bits <= hi)
        }
    }

    /// Returns `true` iff this variant covers every possible `width`-bit unsigned value.
    pub fn covers_full_width(&self, width: u32) -> bool {
        let wmask = bit_width_mask(width);
        if self.ranges.is_empty() {
            (self.fixed_mask & wmask) == 0
        } else {
            self.ranges.len() == 1 && self.ranges[0] == (0, wmask)
        }
    }

    /// Exact 129-bit count `(hi, lo)` of values in the bit-prefix cube
    /// `(prefix_mask, prefix_val, rem_bits)` covered by this variant.
    pub fn covered_count_in_cube(
        &self,
        width: u32,
        prefix_mask: u128,
        prefix_val: u128,
        rem_bits: u32,
    ) -> (u128, u128) {
        let width_mask = bit_width_mask(width);
        if self.ranges.is_empty() {
            if ((self.fixed_value ^ prefix_val) & (self.fixed_mask & prefix_mask)) != 0 {
                return (0, 0);
            }
            let free_domain = width_mask & !prefix_mask;
            let fixed_in_rem = (self.fixed_mask & free_domain).count_ones();
            if fixed_in_rem > rem_bits {
                return (0, 0);
            }
            let free = rem_bits - fixed_in_rem;
            if free >= 128 {
                (1, 0)
            } else {
                (0, 1u128 << free)
            }
        } else {
            let low_mask = bit_width_mask(rem_bits);
            let cube_lo = prefix_val & width_mask;
            let cube_hi = cube_lo | low_mask;
            let mut acc = (0u128, 0u128);
            for &(rlo, rhi) in &self.ranges {
                let ilo = rlo.max(cube_lo);
                let ihi = rhi.min(cube_hi);
                if ilo <= ihi {
                    let span = ihi - ilo;
                    let (d_hi, d_lo) = if span == u128::MAX {
                        (1, 0)
                    } else {
                        (0, span + 1)
                    };
                    acc = add_u129(acc, d_hi, d_lo);
                }
            }
            acc
        }
    }

    /// Exact overlap check between two variants of a pattern-encoded enum.
    pub fn overlaps_with(&self, other: &Self, enum_width: u32, is_dst: bool) -> bool {
        match (self.ranges.is_empty(), other.ranges.is_empty()) {
            (true, true) => {
                let (w1, m1, v1) = (self.bit_width, self.fixed_mask, self.fixed_value);
                let (w2, m2, v2) = (other.bit_width, other.fixed_mask, other.fixed_value);
                let (em1, ev1, em2, ev2) = if is_dst && w1 != w2 {
                    let cw = w1.min(w2);
                    let sh1 = w1 - cw;
                    let sh2 = w2 - cw;
                    (m1 >> sh1, v1 >> sh1, m2 >> sh2, v2 >> sh2)
                } else {
                    (m1, v1, m2, v2)
                };
                ((ev1 ^ ev2) & (em1 & em2)) == 0
            }
            (false, false) => {
                let (mut i, mut j) = (0usize, 0usize);
                while i < self.ranges.len() && j < other.ranges.len() {
                    let (a_lo, a_hi) = self.ranges[i];
                    let (b_lo, b_hi) = other.ranges[j];
                    if a_lo <= b_hi && b_lo <= a_hi {
                        return true;
                    }
                    if a_hi < b_hi {
                        i += 1;
                    } else {
                        j += 1;
                    }
                }
                false
            }
            (true, false) => other.ranges.iter().any(|&(lo, hi)| {
                min_ge_matching_mask(lo, self.fixed_mask, self.fixed_value, enum_width)
                    .is_some_and(|x| x <= hi)
            }),
            (false, true) => self.ranges.iter().any(|&(lo, hi)| {
                min_ge_matching_mask(lo, other.fixed_mask, other.fixed_value, enum_width)
                    .is_some_and(|x| x <= hi)
            }),
        }
    }
}

/// Structural niche located inside a pattern-encoded enum or a non-volatile
/// `newtype`/`struct` wrapping one.
///
/// `field_path` gives the outer-to-inner LLVM struct field indices to reach the
/// leaf scalar pattern-encoded enum (`field_path` is empty for direct enums and
/// transparent `newtype` wrappers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralNiche {
    pub field_path: smallvec::SmallVec<[u32; 4]>,
    /// Intermediate concrete field `TermId`s corresponding to each step in `field_path`.
    /// Empty entries (`TermId::ANY_TYPE`) may appear when queried through an abstract env.
    pub field_types: smallvec::SmallVec<[TermId; 4]>,
    pub leaf_ty: TermId,
    pub bit_width: u32,
    pub sentinel: u128,
}

/// Bit-level encoding layout for a pattern-encoded enum (`.base_type` / `.width` / `.dst`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternEnumLayout {
    /// Fixed total bit width (when `is_dst == false`) or base element bit width (when `is_dst == true`).
    pub bit_width: u32,
    /// `true` for `.dst true` variable-width cross-element pattern enums (e.g. `Utf8CodePoint`).
    pub is_dst: bool,
    pub variants: Vec<PatternEnumVariantSpec>,
}

impl PatternEnumLayout {
    /// Returns `true` iff the pairwise-disjoint variant patterns exhaustively
    /// partition every possible `bit_width`-bit value (`0..2^bit_width`).
    pub fn is_exhaustive(&self) -> bool {
        if self.is_dst || self.bit_width == 0 || self.bit_width > 128 || self.variants.is_empty() {
            return false;
        }
        let mut total = (0u128, 0u128);
        for v in &self.variants {
            let (d_hi, d_lo) = v.covered_count_in_cube(self.bit_width, 0, 0, self.bit_width);
            total = add_u129(total, d_hi, d_lo);
        }
        if self.bit_width == 128 {
            total == (1, 0)
        } else {
            total == (0, 1u128 << self.bit_width)
        }
    }

    /// Find a deterministic unused encoding cube `(start, count, sentinel)` inside `0..2^bit_width`
    /// for a non-DST fixed-width pattern enum.
    ///
    /// Because variant bit-patterns and integer intervals are pairwise disjoint, the number of
    /// covered values inside any prefix cube is the exact sum over variants. Descending MSB-first
    /// (preferring the high `1` half so unused upper prefixes yield all-1s sentinels) finishes in
    /// at most `bit_width` steps with zero backtracking.
    pub fn niche_range_and_sentinel(&self) -> Option<(u128, u128, u128)> {
        if self.is_dst || self.bit_width == 0 || self.bit_width > 128 || self.variants.is_empty() {
            return None;
        }
        let width = self.bit_width;

        let cube_covered = |prefix_mask: u128, prefix_val: u128, rem_bits: u32| -> (u128, u128) {
            let mut acc = (0u128, 0u128);
            for v in &self.variants {
                let (d_hi, d_lo) =
                    v.covered_count_in_cube(width, prefix_mask, prefix_val, rem_bits);
                acc = add_u129(acc, d_hi, d_lo);
            }
            acc
        };

        let is_full = |(hi, lo): (u128, u128), rem_bits: u32| -> bool {
            if rem_bits >= 128 {
                hi == 1 && lo == 0
            } else {
                hi == 0 && lo == (1u128 << rem_bits)
            }
        };

        if is_full(cube_covered(0, 0, width), width) {
            return None;
        }

        let mut prefix_mask: u128 = 0;
        let mut prefix_val: u128 = 0;
        let mut rem_bits = width;

        while rem_bits > 0 {
            let bit_pos = rem_bits - 1;
            let bit = 1u128 << bit_pos;
            let next_mask = prefix_mask | bit;
            let next_rem = rem_bits - 1;

            // Prefer the high (`1`) half first so unused high prefixes yield clean all-1s sentinels.
            let mut chosen = None;
            for try_bit in [bit, 0u128] {
                let cand_val = prefix_val | try_bit;
                let cov = cube_covered(next_mask, cand_val, next_rem);
                if cov == (0, 0) {
                    let low_mask = if next_rem == 0 {
                        0
                    } else {
                        (1u128 << next_rem) - 1
                    };
                    let count = if next_rem >= 128 {
                        u128::MAX
                    } else {
                        1u128 << next_rem
                    };
                    return Some((cand_val, count, cand_val | low_mask));
                }
                if !is_full(cov, next_rem) && chosen.is_none() {
                    chosen = Some(cand_val);
                }
            }
            prefix_mask = next_mask;
            prefix_val = chosen?;
            rem_bits = next_rem;
        }
        None
    }

    /// Return a deterministic unused `bit_width`-bit sentinel for `?Self` niche optimization.
    pub fn niche_sentinel(&self) -> Option<u128> {
        self.niche_range_and_sentinel().map(|(_, _, s)| s)
    }

    /// Return a `u64` contiguous niche `(start, count)` for `NominalLayoutIds::EnumFixedBits`.
    pub fn niche_range_u64(&self) -> Option<(u64, u64)> {
        if self.bit_width > 64 {
            return None;
        }
        let (start, count, _) = self.niche_range_and_sentinel()?;
        Some((u64::try_from(start).ok()?, u64::try_from(count).ok()?))
    }
}

/// The trait epoch already includes nominal header publication. Structural
/// ownership also depends on the registered normal-form storage heads,
/// including the list used to decode tuple elements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TypePropsEpoch {
    resolution: TraitEpoch,
    copy_trait: Option<DeclId>,
    linear_trait: Option<DeclId>,
    drop_trait: Option<DeclId>,
    option_case_trait: Option<DeclId>,
    array_nf_decl: Option<DeclId>,
    tuple_nf_decl: Option<DeclId>,
    list_nf_decl: Option<DeclId>,
}

// Workers revisit the same closed trait obligations for almost every use of a
// local. Keep only value IDs in this bounded front cache. An FCU can move, or a
// later compilation can reuse its address, so pointer identity is insufficient.
static NEXT_RESOLUTION_DOMAIN: AtomicU64 = AtomicU64::new(1);

type TraitEpoch = (u64, u64, u64, u64);

type TraitKey = (u64, TraitEpoch, DeclId, TermId);

struct RecentTraits<T: Copy> {
    slots: [std::cell::Cell<Option<(TraitKey, T)>>; 128],
}

impl<T: Copy> RecentTraits<T> {
    const fn new() -> Self {
        Self {
            slots: [const { std::cell::Cell::new(None) }; 128],
        }
    }

    #[inline]
    fn slot(&self, key: TraitKey) -> &std::cell::Cell<Option<(TraitKey, T)>> {
        let hash = key.2.0.wrapping_mul(37) ^ key.3.0 ^ (key.3.0 >> 16);
        &self.slots[hash as usize % self.slots.len()]
    }

    #[inline]
    fn get(&self, key: TraitKey) -> Option<T> {
        let (saved, value) = self.slot(key).get()?;
        (saved == key).then_some(value)
    }

    #[inline]
    fn put(&self, key: TraitKey, value: T) {
        self.slot(key).set(Some((key, value)));
    }
}

// Keep all known properties of a type together. A miss on one bit still
// consults the shared table, since another lane may have proved it since
// the last local hit. Entries never contain borrowed FCU storage.
type PropertyKey = (u64, TypePropsEpoch, TermId);

struct RecentProperties {
    slots: [std::cell::Cell<Option<(PropertyKey, u8)>>; 128],
}

impl RecentProperties {
    #[inline]
    fn slot(&self, ty: TermId) -> &std::cell::Cell<Option<(PropertyKey, u8)>> {
        let hash = ty.0 ^ (ty.0 >> 16) ^ (ty.0 >> 24);
        &self.slots[hash as usize % self.slots.len()]
    }

    #[inline]
    fn get(&self, key: PropertyKey, known_mask: u8) -> Option<u8> {
        let (saved, bits) = self.slot(key.2).get()?;
        (saved == key && bits & known_mask != 0).then_some(bits)
    }

    #[inline]
    fn put(&self, key: PropertyKey, bits: u8) {
        self.slot(key.2).set(Some((key, bits)));
    }
}

thread_local! {
    static RECENT_PROPERTIES: RecentProperties = const { RecentProperties {
        slots: [const { std::cell::Cell::new(None) }; 128],
    }};
    static RECENT_MATCHES: RecentTraits<Option<DeclId>> = const { RecentTraits::new() };
    static RECENT_SAT: RecentTraits<bool> = const { RecentTraits::new() };
}

/// Key identifying a concrete trait implementation obligation `(trait_decl, subject, trait_args)`
/// in a specific `ImplPhase`. Includes full `TypeRef` (`core` + `RuntimeEnvId`) so distinct
/// runtime environments never collide.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TraitDispatchKey {
    pub trait_decl: semantic_pool::DeclId,
    pub subject: semantic_pool::TypeRef,
    pub trait_args: smallvec::SmallVec<[semantic_pool::TermId; 4]>,
    pub phase: crate::decl_table::ImplPhase,
}

/// Provenance of a committed trait implementation witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommittedImplOrigin {
    Global,
    LocalOverlay,
    NamedMount(semantic_pool::SymId),
}

/// Verifiable committed selection evidence produced during elaboration / resolution and
/// consumed by associated type reduction, method dispatch, and monomorphization.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommittedTraitWitness {
    pub impl_decl: semantic_pool::DeclId,
    pub subst_args: smallvec::SmallVec<[semantic_pool::TypeRef; 4]>,
    pub origin: CommittedImplOrigin,
}

/// The Flurry Compilation Unit (`Fcu`) — Layer 1 shared compilation database.
///
/// Strictly `Send + Sync` with zero `unsafe impl Sync` hacks and zero global cloning
/// across worker threads.
pub struct Fcu {
    // ── Immutable configuration & metadata ───────────────────────────────────
    pub target_pointer_bits: u32,
    pub target_arch: String,
    pub target_os: String,
    pub target_features: Vec<(String, bool)>,
    pub protocols: Protocols,
    pub packages: PackageTable,
    pub modules: ModuleTree,
    pub build_config: BuildConfigTracker,
    pub build_instances: BuildInstanceTable,
    pub build_observations: BuildObservationLog,

    // ── Per-file / per-package HIR store (NO whole-world hir::Package merge!) ─
    pub hir: HirStore,

    // ── Sharded lock-free-read semantic intern pool (01-semantic-pool.md) ────
    pub pool: SemanticPool,

    // ── Dense declaration catalog (replaces 40+ BTreeMap<OwnerId, _>) ────────
    pub decls: DenseDeclTable,

    // ── Frozen & demand-populated trait / inherent resolution indices ────────
    pub impl_index: FrozenImplIndex,
    pub inherent_index: FrozenInherentIndex,

    // ── Content-addressed specializations & comptime memoization ─────────────
    pub open_instances: OpenInstanceTable,
    pub comptime_memo: ComptimeMemoTable,
    /// Cached evaluations of `COMPTIME_PRED` impl clauses:
    /// maps `(impl_decl, pred_expr_term, ground_subst_args)` -> evaluated `bool`.
    pub comptime_pred_cache: parking_lot::RwLock<
        rustc_hash::FxHashMap<(DeclId, TermId, smallvec::SmallVec<[TermId; 4]>), bool>,
    >,
    comptime_pred_epoch: AtomicU64,
    resolution_domain: u64,
    trait_sat_cache: parking_lot::RwLock<(
        (u64, u64, u64, u64),
        rustc_hash::FxHashMap<(DeclId, TermId), bool>,
    )>,
    trait_match_cache: parking_lot::RwLock<(
        (u64, u64, u64, u64),
        rustc_hash::FxHashMap<(DeclId, TermId), Option<DeclId>>,
    )>,
    ensured_protocol_cache: parking_lot::RwLock<(
        TypePropsEpoch,
        rustc_hash::FxHashMap<TermId, smallvec::SmallVec<[Dependee; 4]>>,
    )>,
    ensured_trait_cache: parking_lot::RwLock<(
        (u64, u64, u64, u64),
        rustc_hash::FxHashMap<(DeclId, TermId), smallvec::SmallVec<[Dependee; 4]>>,
    )>,
    /// Epoch-invalidated per-`TermId` cache for `Copy` / `Linear` / `NeedsDrop` structural
    /// type queries in `fcu_verify`. Packed bits per `TermId`:
    /// - bit 0/1: `Copy` known/value
    /// - bit 2/3: `Linear` known/value (when `proven_linear_rigids` is empty)
    /// - bit 4/5: `NeedsDrop` known/value
    type_props_cache: parking_lot::RwLock<(TypePropsEpoch, rustc_hash::FxHashMap<TermId, u8>)>,
    /// Epoch-invalidated index from trait method `SymId` -> traits exporting that method name,
    /// keyed by `(decls.traits.publish_count(), modules.exported_trait_count())`.
    trait_methods_cache: parking_lot::RwLock<(
        (u64, u64),
        rustc_hash::FxHashMap<semantic_pool::SymId, smallvec::SmallVec<[DeclId; 4]>>,
    )>,
    pub runtime_origins: GlobalRuntimeOrigins,
    pub refinements: RefinementPool,
    pub pattern_enums:
        parking_lot::RwLock<rustc_hash::FxHashMap<semantic_pool::DeclId, PatternEnumLayout>>,
    pub symbol_enums: parking_lot::RwLock<
        rustc_hash::FxHashMap<semantic_pool::DeclId, Vec<semantic_pool::SymId>>,
    >,
    pub member_default_values: parking_lot::RwLock<
        rustc_hash::FxHashMap<semantic_pool::DeclId, Vec<Option<semantic_pool::TermId>>>,
    >,
    pub param_refinements: parking_lot::RwLock<
        rustc_hash::FxHashMap<(semantic_pool::DeclId, usize), (semantic_pool::FileId, u32)>,
    >,
    /// Refined callable field contract bits `(struct_decl, field_index) -> bits`:
    /// bit 0 (`1`): `repeatable(itself)`, bit 1 (`2`): `nonescaping_args(itself)`,
    /// bit 2 (`4`): `sub_view(itself'reach, .immortal)`.
    pub field_call_contracts:
        parking_lot::RwLock<rustc_hash::FxHashMap<(semantic_pool::DeclId, u32), u8>>,
    /// Native libraries requested at comptime (e.g. via `meta.bindings.link_library` / `StaticLink`).
    pub link_libs: parking_lot::RwLock<Vec<String>>,
    /// Global committed trait evidence table for concrete canonical selections.
    pub trait_evidence:
        parking_lot::RwLock<rustc_hash::FxHashMap<TraitDispatchKey, CommittedTraitWitness>>,
    /// Per-caller-body scoped trait evidence (local impl overlays & mounted named impls)
    /// transported across generic call boundaries during monomorphization.
    pub body_scoped_trait_evidence: parking_lot::RwLock<
        rustc_hash::FxHashMap<
            semantic_pool::DeclId,
            Vec<(TraitDispatchKey, CommittedTraitWitness)>,
        >,
    >,

    // ── Parallel single-flight execution & incremental dependency engine ─────
    pub units: UnitTable,
    pub wait_graph: Mutex<WaitGraph>,
    pub deps: DepGraph,
    pub diags: DiagnosticStore,

    // ── Streaming BodyIr memory controller, verification summaries & cold meta
    pub body_store: BodyStore,
    pub summaries: SummaryStore,
    pub cold_meta: ColdMetaStore,

    // ── Cooperative work-stealing scheduler & per-thread reusable scratches ──
    pub scheduler: WorkStealingPool,
    thread_scratches: Box<[ThreadScratch]>,
}

impl Fcu {
    pub fn new(num_threads: usize) -> Self {
        Self::with_config(FcuConfig {
            num_threads,
            ..FcuConfig::default()
        })
    }

    pub fn with_config(config: FcuConfig) -> Self {
        let num_threads = config.num_threads.clamp(1, MAX_THREADS);
        let mut scratches = Vec::with_capacity(num_threads);
        for _ in 0..num_threads {
            scratches.push(ThreadScratch::new());
        }
        let default_target = FcuTargetSpec {
            arch: config.target_arch.clone(),
            os: config.target_os.clone(),
            pointer_bits: config.target_pointer_bits,
            features: config.target_features.clone(),
        };
        Self {
            target_pointer_bits: config.target_pointer_bits,
            target_arch: config.target_arch,
            target_os: config.target_os,
            target_features: config.target_features,
            protocols: Protocols::default(),
            packages: PackageTable::new(),
            modules: ModuleTree::new(),
            build_config: BuildConfigTracker::new(),
            build_instances: BuildInstanceTable::new(default_target),
            build_observations: BuildObservationLog::new(),
            hir: HirStore::new(),
            pool: SemanticPool::with_threads(num_threads),
            decls: DenseDeclTable::new(),
            impl_index: FrozenImplIndex::new(),
            inherent_index: FrozenInherentIndex::new(),
            open_instances: OpenInstanceTable::new(),
            comptime_memo: ComptimeMemoTable::new(),
            comptime_pred_cache: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            comptime_pred_epoch: AtomicU64::new(0),
            resolution_domain: NEXT_RESOLUTION_DOMAIN
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .expect("exhausted compilation identities"),
            trait_sat_cache: parking_lot::RwLock::new((
                (0, 0, 0, 0),
                rustc_hash::FxHashMap::default(),
            )),
            trait_match_cache: parking_lot::RwLock::new((
                (0, 0, 0, 0),
                rustc_hash::FxHashMap::default(),
            )),
            ensured_protocol_cache: parking_lot::RwLock::new((
                TypePropsEpoch::default(),
                rustc_hash::FxHashMap::default(),
            )),
            ensured_trait_cache: parking_lot::RwLock::new((
                (0, 0, 0, 0),
                rustc_hash::FxHashMap::default(),
            )),
            type_props_cache: parking_lot::RwLock::new((
                TypePropsEpoch::default(),
                rustc_hash::FxHashMap::default(),
            )),
            trait_methods_cache: parking_lot::RwLock::new((
                (u64::MAX, u64::MAX),
                rustc_hash::FxHashMap::default(),
            )),
            runtime_origins: GlobalRuntimeOrigins::new(),
            refinements: RefinementPool::new(),
            pattern_enums: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            symbol_enums: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            member_default_values: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            param_refinements: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            field_call_contracts: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            link_libs: parking_lot::RwLock::new(Vec::new()),
            trait_evidence: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            body_scoped_trait_evidence: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            units: UnitTable::new(),
            wait_graph: Mutex::new(WaitGraph::new()),
            deps: DepGraph::new(config.track_deps),
            diags: DiagnosticStore::new(),
            body_store: BodyStore::new(config.body_ir_budget_bytes),
            summaries: SummaryStore::new(),
            cold_meta: ColdMetaStore::new(),
            scheduler: WorkStealingPool::new(num_threads),
            thread_scratches: scratches.into_boxed_slice(),
        }
    }

    #[inline]
    pub fn num_threads(&self) -> usize {
        self.thread_scratches.len()
    }

    /// Record a native link library directive (deduplicated, preserving insertion order).
    pub fn add_link_library(&self, lib: &str) {
        if lib.is_empty() {
            return;
        }
        let mut libs = self.link_libs.write();
        if !libs.iter().any(|l| l == lib) {
            libs.push(lib.to_string());
        }
    }

    /// Record a verified concrete global trait selection witness for downstream delivery.
    pub fn record_global_trait_evidence(
        &self,
        key: TraitDispatchKey,
        witness: CommittedTraitWitness,
    ) {
        debug_assert_eq!(witness.origin, CommittedImplOrigin::Global);
        let mut table = self.trait_evidence.write();
        table.entry(key).or_insert(witness);
    }

    /// Look up an already-verified concrete global trait selection witness.
    pub fn lookup_global_trait_evidence(
        &self,
        key: &TraitDispatchKey,
    ) -> Option<CommittedTraitWitness> {
        self.trait_evidence.read().get(key).cloned()
    }

    /// Record a caller-scoped (local impl overlay or mounted named impl) trait selection witness
    /// so monomorphization transports it across generic call boundaries.
    pub fn record_body_scoped_trait_evidence(
        &self,
        caller: semantic_pool::DeclId,
        key: TraitDispatchKey,
        witness: CommittedTraitWitness,
    ) {
        let mut map = self.body_scoped_trait_evidence.write();
        let list = map.entry(caller).or_default();
        if let Some((_, existing)) = list.iter_mut().find(|(k, _)| *k == key) {
            *existing = witness;
        } else {
            list.push((key, witness));
        }
    }

    /// Retrieve all caller-scoped trait witnesses recorded while elaborating `caller`.
    pub fn body_scoped_evidence_for(
        &self,
        caller: semantic_pool::DeclId,
    ) -> Vec<(TraitDispatchKey, CommittedTraitWitness)> {
        self.body_scoped_trait_evidence
            .read()
            .get(&caller)
            .cloned()
            .unwrap_or_default()
    }

    /// Process-local identity for bounded caches of FCU-relative IDs.
    /// Pair it with the publication epochs of every table the answer reads.
    /// Moving an FCU preserves this value. A fresh compilation never reuses it.
    #[inline]
    pub fn resolution_domain(&self) -> u64 {
        self.resolution_domain
    }

    #[inline]
    pub(crate) fn trait_resolution_epoch(&self) -> (u64, u64, u64, u64) {
        (
            self.decls.impls.publish_count(),
            self.decls.nominals.publish_count(),
            self.impl_index.publish_count(),
            self.comptime_pred_epoch.load(Ordering::Acquire),
        )
    }

    #[inline]
    pub fn trait_methods_epoch(&self) -> (u64, u64) {
        (
            self.decls.traits.publish_count(),
            self.modules.exported_trait_count(),
        )
    }

    /// Look up all currently-exported traits known to declare a member named `method_sym`.
    /// Returns `None` if the index has not been built for the current `(traits, exported_traits)` epoch.
    #[inline]
    pub fn lookup_traits_with_method(
        &self,
        method_sym: semantic_pool::SymId,
    ) -> Option<smallvec::SmallVec<[DeclId; 4]>> {
        let epoch = self.trait_methods_epoch();
        let guard = self.trait_methods_cache.read();
        if guard.0 == epoch {
            Some(guard.1.get(&method_sym).cloned().unwrap_or_default())
        } else {
            None
        }
    }

    /// Publish the full `method_sym -> traits` index built from all currently-exported trait headers
    /// under `epoch` (rejecting stale writes if traits changed concurrently).
    pub fn publish_trait_methods_cache(
        &self,
        epoch: (u64, u64),
        map: rustc_hash::FxHashMap<semantic_pool::SymId, smallvec::SmallVec<[DeclId; 4]>>,
    ) {
        if self.trait_methods_epoch() != epoch {
            return;
        }
        let mut guard = self.trait_methods_cache.write();
        if self.trait_methods_epoch() != epoch {
            return;
        }
        guard.0 = epoch;
        guard.1 = map;
    }

    #[inline]
    pub fn type_props_epoch(&self) -> TypePropsEpoch {
        TypePropsEpoch {
            resolution: self.trait_resolution_epoch(),
            copy_trait: self.protocols.copy_trait,
            linear_trait: self.protocols.linear_trait,
            drop_trait: self.protocols.drop_trait,
            option_case_trait: self.protocols.option_case_trait,
            array_nf_decl: self.protocols.array_nf_decl,
            tuple_nf_decl: self.protocols.tuple_nf_decl,
            list_nf_decl: self.protocols.list_nf_decl,
        }
    }

    #[inline]
    pub fn cached_type_prop(&self, ty: TermId, known_mask: u8, val_mask: u8) -> Option<bool> {
        let epoch = self.type_props_epoch();
        let key = (self.resolution_domain, epoch, ty);
        if let Some(bits) = RECENT_PROPERTIES.with(|recent| recent.get(key, known_mask)) {
            return Some(bits & val_mask != 0);
        }
        let guard = self.type_props_cache.read();
        if guard.0 == epoch {
            let bits = *guard.1.get(&ty)?;
            if (bits & known_mask) != 0 {
                RECENT_PROPERTIES.with(|recent| recent.put(key, bits));
                return Some((bits & val_mask) != 0);
            }
        }
        None
    }

    /// Record a structural type property computed under `pre_epoch`, rejecting the write if any
    /// impl, nominal, comptime predicate, or protocol binding changed concurrently while the
    /// query ran (prevents parallel TOCTOU stale-cache poisoning).
    #[inline]
    pub fn cache_type_prop(
        &self,
        pre_epoch: TypePropsEpoch,
        ty: TermId,
        known_mask: u8,
        val_mask: u8,
        val: bool,
    ) {
        if self.type_props_epoch() != pre_epoch {
            return;
        }
        let mut guard = self.type_props_cache.write();
        if self.type_props_epoch() != pre_epoch {
            return;
        }
        if guard.0 != pre_epoch {
            guard.0 = pre_epoch;
            guard.1.clear();
        }
        let entry = guard.1.entry(ty).or_insert(0);
        // A worker can retain this property until the epoch changes.
        // Racing publishers must agree and cannot overwrite the first result.
        if *entry & known_mask != 0 {
            debug_assert_eq!(
                *entry & val_mask != 0,
                val,
                "conflicting property for {ty:?}"
            );
        } else {
            *entry |= known_mask;
            if val {
                *entry |= val_mask;
            }
        }
        let bits = *entry;
        drop(guard);
        RECENT_PROPERTIES.with(|recent| recent.put((self.resolution_domain, pre_epoch, ty), bits));
    }

    pub(crate) fn lookup_ensured_protocol(
        &self,
        ty: TermId,
    ) -> Option<smallvec::SmallVec<[Dependee; 4]>> {
        let epoch = self.type_props_epoch();
        let guard = self.ensured_protocol_cache.read();
        if guard.0 == epoch {
            guard.1.get(&ty).cloned()
        } else {
            None
        }
    }

    pub(crate) fn record_ensured_protocol(
        &self,
        epoch: TypePropsEpoch,
        ty: TermId,
        deps: smallvec::SmallVec<[Dependee; 4]>,
    ) {
        let mut guard = self.ensured_protocol_cache.write();
        // The traversal may itself have published a header or another
        // worker may have replaced a candidate list. Do not stamp the old
        // dependency set with that newer generation.
        if self.type_props_epoch() != epoch {
            return;
        }
        if guard.0 != epoch {
            guard.0 = epoch;
            guard.1.clear();
        }
        guard.1.insert(ty, deps);
    }

    pub(crate) fn lookup_ensured_trait(
        &self,
        trait_id: DeclId,
        ty: TermId,
    ) -> Option<smallvec::SmallVec<[Dependee; 4]>> {
        let epoch = self.trait_resolution_epoch();
        let guard = self.ensured_trait_cache.read();
        if guard.0 == epoch {
            guard.1.get(&(trait_id, ty)).cloned()
        } else {
            None
        }
    }

    pub(crate) fn record_ensured_trait(
        &self,
        epoch: TraitEpoch,
        trait_id: DeclId,
        ty: TermId,
        deps: smallvec::SmallVec<[Dependee; 4]>,
    ) {
        let mut guard = self.ensured_trait_cache.write();
        // The traversal may itself have published a header or another
        // worker may have replaced a candidate list. Do not stamp the old
        // dependency set with that newer generation.
        if self.trait_resolution_epoch() != epoch {
            return;
        }
        if guard.0 != epoch {
            guard.0 = epoch;
            guard.1.clear();
        }
        guard.1.insert((trait_id, ty), deps);
    }

    /// Cache the evaluated boolean value of a `COMPTIME_PRED` clause on `impl_decl` under
    /// ground substitution `subst`.
    pub fn cache_comptime_pred(
        &self,
        impl_decl: DeclId,
        pred_expr: TermId,
        subst: smallvec::SmallVec<[TermId; 4]>,
        value: bool,
    ) {
        self.comptime_pred_cache
            .write()
            .insert((impl_decl, pred_expr, subst), value);
        self.comptime_pred_epoch.fetch_add(1, Ordering::Release);
    }

    /// Evaluate a compiler-builtin unary `Type.predicates.<pred>(subject)` predicate on a
    /// concrete type term. Returns `None` when `subject` is still symbolic (`Rigid`, `Bound`,
    /// `DomainMarker`, unreduced `AssociatedType`/`FieldType`/`ComptimeCall`, etc.).
    pub fn eval_builtin_type_predicate(&self, pred: &str, subject: TermId) -> Option<bool> {
        use crate::DeclKind;
        use semantic_pool::{Primitive, TermData};
        let view = self.pool.view(self.pool.callback_base(subject));
        match view {
            TermData::Rigid { .. }
            | TermData::Bound { .. }
            | TermData::DomainMarker(_)
            | TermData::Hole { .. }
            | TermData::FieldType { .. }
            | TermData::AssociatedType { .. }
            | TermData::AssociatedTypeCall { .. }
            | TermData::ComptimeCall { .. } => return None,
            _ => {}
        }
        let res = match pred {
            "is_function" => matches!(
                view,
                TermData::Function { .. }
                    | TermData::PureFunction(_)
                    | TermData::UnsafeFunction(_)
                    | TermData::AbiFunction { .. }
                    | TermData::Closure { .. }
                    | TermData::ContextualClosure { .. }
            ),
            "is_closure" => matches!(
                view,
                TermData::Closure { .. } | TermData::ContextualClosure { .. }
            ),
            "is_pointer" => matches!(view, TermData::Pointer(_)),
            "is_optional" => matches!(view, TermData::Optional(_)),
            "is_error" => matches!(view, TermData::ErrorResult { .. }),
            "is_tuple" => match view {
                TermData::Tuple(_) => true,
                TermData::NormalForm { head, .. } => self
                    .decls
                    .meta(head)
                    .is_some_and(|m| self.pool.sym_str(m.name) == "Tuple"),
                _ => false,
            },
            "is_record" => matches!(view, TermData::Record(_)),
            "is_struct" => matches!(view, TermData::Nominal { decl, .. } if self
                .decls
                .meta(decl)
                .is_some_and(|m| matches!(m.kind, DeclKind::Struct | DeclKind::SyntheticStruct))),
            "is_enum" => matches!(view, TermData::Nominal { decl, .. } if self
                .decls
                .meta(decl)
                .is_some_and(|m| m.kind == DeclKind::Enum)),
            "is_union" => matches!(view, TermData::Nominal { decl, .. } if self
                .decls
                .meta(decl)
                .is_some_and(|m| m.kind == DeclKind::Union)),
            "is_newtype" => matches!(view, TermData::Nominal { decl, .. } if self
                .decls
                .meta(decl)
                .is_some_and(|m| m.kind == DeclKind::Newtype)),
            "is_nominal" => matches!(view, TermData::Nominal { .. }),
            "is_dyn" => matches!(view, TermData::TraitObject { .. }),
            "is_trait" => matches!(view, TermData::Nominal { decl, .. } if self
                .decls
                .meta(decl)
                .is_some_and(|m| m.kind == DeclKind::Trait)),
            "is_primitive" => matches!(view, TermData::Primitive(_)),
            "is_integer" | "is_int" => matches!(
                view,
                TermData::Primitive(
                    Primitive::I8
                        | Primitive::I16
                        | Primitive::I32
                        | Primitive::I64
                        | Primitive::I128
                        | Primitive::Isize
                        | Primitive::U8
                        | Primitive::U16
                        | Primitive::U32
                        | Primitive::U64
                        | Primitive::U128
                        | Primitive::Usize
                        | Primitive::SizedInt { .. }
                        | Primitive::Integer
                )
            ),
            "is_signed_integer" | "is_signed_int" | "is_signed" => matches!(
                view,
                TermData::Primitive(
                    Primitive::I8
                        | Primitive::I16
                        | Primitive::I32
                        | Primitive::I64
                        | Primitive::I128
                        | Primitive::Isize
                        | Primitive::SizedInt { signed: true, .. }
                )
            ),
            "is_unsigned_integer" | "is_unsigned_int" | "is_unsigned" => matches!(
                view,
                TermData::Primitive(
                    Primitive::U8
                        | Primitive::U16
                        | Primitive::U32
                        | Primitive::U64
                        | Primitive::U128
                        | Primitive::Usize
                        | Primitive::SizedInt { signed: false, .. }
                )
            ),
            "is_float" => matches!(
                view,
                TermData::Primitive(
                    Primitive::F16
                        | Primitive::Bf16
                        | Primitive::F32
                        | Primitive::F64
                        | Primitive::Float
                )
            ),
            "is_bool" => matches!(view, TermData::Primitive(Primitive::Bool)),
            "is_char" => matches!(view, TermData::Primitive(Primitive::Char)),
            "is_str" => matches!(view, TermData::Primitive(Primitive::Str)),
            "is_bitvec" => matches!(view, TermData::Primitive(Primitive::BitVec(_))),
            "is_void" => matches!(view, TermData::Primitive(Primitive::Void)),
            "is_unit" => matches!(view, TermData::Primitive(Primitive::Unit)),
            "is_never" => matches!(view, TermData::Primitive(Primitive::Never)),
            "is_type" => matches!(view, TermData::Primitive(Primitive::Type)),
            "is_code_expr" => matches!(view, TermData::CodeExpr { .. }),
            "is_code_pattern" => matches!(view, TermData::CodePattern { .. }),
            "is_array" => matches!(view, TermData::Nominal { decl, .. } if self
                .decls
                .meta(decl)
                .is_some_and(|m| self.pool.sym_str(m.name) == "Array")),
            "is_slice" => matches!(view, TermData::Nominal { decl, .. } if self
                .decls
                .meta(decl)
                .is_some_and(|m| self.pool.sym_str(m.name) == "Slice")),
            "is_not_sized" => match view {
                TermData::Primitive(Primitive::Str) | TermData::TraitObject { .. } => true,
                TermData::Nominal { decl, .. } => self
                    .decls
                    .nominals
                    .get(decl.0)
                    .is_some_and(|nh| !nh.is_sized),
                _ => false,
            },
            "is_sized" => match view {
                TermData::Primitive(Primitive::Str) | TermData::TraitObject { .. } => false,
                TermData::Nominal { decl, .. } => {
                    self.decls.nominals.get(decl.0).is_none_or(|nh| nh.is_sized)
                }
                _ => true,
            },
            _ => return None,
        };
        Some(res)
    }

    /// Look up a cached `COMPTIME_PRED` evaluation for `(impl_decl, pred_expr, subst)`.
    pub fn lookup_comptime_pred(
        &self,
        impl_decl: DeclId,
        pred_expr: TermId,
        subst: &[TermId],
    ) -> Option<bool> {
        let key_subst: smallvec::SmallVec<[TermId; 4]> = subst.iter().copied().collect();
        self.comptime_pred_cache
            .read()
            .get(&(impl_decl, pred_expr, key_subst))
            .copied()
    }

    /// The definition fixes the implementation form independently of the
    /// calling expression and each member's function signature.
    pub fn trait_impl_kind(&self, trait_decl: DeclId) -> crate::ImplPhase {
        if self.decls.meta(trait_decl).is_some_and(|m| {
            m.kind == crate::DeclKind::Trait && m.flags.contains(crate::DeclFlags::IS_COMPTIME)
        }) {
            crate::ImplPhase::Comptime
        } else {
            crate::ImplPhase::Runtime
        }
    }

    /// Match `impl_decl`'s `hdr.subject` against a closed target type `ty`, returning the
    /// bound ground substitution arguments if the subject matches (skipping named and mismatched impls).
    pub(crate) fn match_impl_subject_closed(
        &self,
        impl_decl: DeclId,
        ty: TermId,
    ) -> Option<smallvec::SmallVec<[TermId; 4]>> {
        let hdr = self.decls.impls.get(impl_decl.0)?;
        if hdr.named_impl.is_some() || hdr.phase != self.trait_impl_kind(hdr.trait_decl) {
            return None;
        }
        let mut subst = smallvec::SmallVec::<[Option<EnvBinding<'_>>; 4]>::new();
        if !match_pattern_against_binding(
            &self.pool,
            &self.decls,
            hdr.subject,
            EnvBinding::Closed(ty),
            &mut subst,
            0,
        ) {
            return None;
        }
        let mut out = smallvec::SmallVec::<[TermId; 4]>::with_capacity(subst.len());
        for slot in subst {
            out.push(slot.map_or(TermId::ANY_TYPE, |b| b.term()));
        }
        Some(out)
    }

    /// Resolve a matching trait implementation for concrete type `ty` (with optional positional
    /// `trait_args`), verifying BOTH structural subject/trait-arg unification against `hdr.subject`
    /// and recursive satisfaction of every constraint in `hdr.clauses`.
    ///
    /// Returns `Some(impl_decl)` if a valid matching impl exists whose constraints all hold;
    /// returns `None` when no candidate matches or any constraint is unsatisfied/unprovable.
    pub fn find_matching_trait_impl(
        &self,
        trait_decl: DeclId,
        ty: TermId,
        proven_copy_rigids: &[TermId],
        proven_linear_rigids: &[TermId],
    ) -> Option<DeclId> {
        let cacheable = proven_copy_rigids.is_empty() && proven_linear_rigids.is_empty();
        let epoch = if cacheable {
            let e = self.trait_resolution_epoch();
            let key = (self.resolution_domain, e, trait_decl, ty);
            if let Some(cached) = RECENT_MATCHES.with(|recent| recent.get(key)) {
                return cached;
            }
            let guard = self.trait_match_cache.read();
            if guard.0 == e
                && let Some(&cached) = guard.1.get(&(trait_decl, ty))
            {
                RECENT_MATCHES.with(|recent| recent.put(key, cached));
                return cached;
            }
            e
        } else {
            (0, 0, 0, 0)
        };
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        let res = self
            .resolve_trait_impl_rec(
                trait_decl,
                EnvBinding::Closed(ty),
                &[],
                proven_copy_rigids,
                proven_linear_rigids,
                &[],
                0,
                &mut visited,
            )
            .map(|(decl, _)| decl);
        if cacheable && self.trait_resolution_epoch() == epoch {
            RECENT_MATCHES
                .with(|recent| recent.put((self.resolution_domain, epoch, trait_decl, ty), res));
            let mut guard = self.trait_match_cache.write();
            if guard.0 != epoch {
                guard.0 = epoch;
                guard.1.clear();
            }
            guard.1.insert((trait_decl, ty), res);
        }
        res
    }

    /// Resolve a matching trait implementation for `ty` under additional lexical trait bounds
    /// `proven_bounds` (pairs of `(subject_term, trait_decl)` already assumed in the caller's
    /// generic scope, e.g. `A :- Allocator` from `DeclSigData::capabilities`).
    pub fn find_matching_trait_impl_with_bounds(
        &self,
        trait_decl: DeclId,
        ty: TermId,
        proven_copy_rigids: &[TermId],
        proven_linear_rigids: &[TermId],
        proven_bounds: &[(TermId, DeclId)],
    ) -> Option<DeclId> {
        if proven_bounds.is_empty() {
            return self.find_matching_trait_impl(
                trait_decl,
                ty,
                proven_copy_rigids,
                proven_linear_rigids,
            );
        }
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        self.resolve_trait_impl_rec(
            trait_decl,
            EnvBinding::Closed(ty),
            &[],
            proven_copy_rigids,
            proven_linear_rigids,
            proven_bounds,
            0,
            &mut visited,
        )
        .map(|(decl, _)| decl)
    }

    /// Resolve a matching trait implementation for concrete type `ty` with explicit positional
    /// `trait_args` (e.g. `Index<usize>` for `Array<T, N>`).
    pub fn find_matching_trait_impl_with_args(
        &self,
        trait_decl: DeclId,
        ty: TermId,
        trait_args: &[TermId],
        proven_copy_rigids: &[TermId],
        proven_linear_rigids: &[TermId],
    ) -> Option<DeclId> {
        let arg_bindings: smallvec::SmallVec<[EnvBinding<'_>; 4]> =
            trait_args.iter().copied().map(EnvBinding::Closed).collect();
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        self.resolve_trait_impl_rec(
            trait_decl,
            EnvBinding::Closed(ty),
            &arg_bindings,
            proven_copy_rigids,
            proven_linear_rigids,
            &[],
            0,
            &mut visited,
        )
        .map(|(decl, _)| decl)
    }

    /// Resolve a closed trait call and preserve the bindings of the selected
    /// impl. Its parameters can differ in both number and order from those of
    /// the interface, including parameters inferred solely from the subject.
    pub fn closed_trait_witness(
        &self,
        tid: ThreadId,
        interface: DeclId,
        subject: TermId,
        args: &[TermId],
    ) -> Option<(DeclId, smallvec::SmallVec<[TermId; 4]>)> {
        let inputs: smallvec::SmallVec<[_; 4]> =
            args.iter().copied().map(EnvBinding::Closed).collect();
        let (decl, bindings) = self.resolve_trait_impl_rec(
            interface,
            EnvBinding::Closed(subject),
            &inputs,
            &[],
            &[],
            &[],
            0,
            &mut smallvec::SmallVec::new(),
        )?;
        let terms = bindings
            .into_iter()
            .map(|value| value.map(|v| materialize_env_binding(&self.pool, tid, v, 0)))
            .collect::<Option<_>>()?;
        Some((decl, terms))
    }

    /// Canonicalize a `TypeHeadKey` so polymorphic `NormalForm(bitvec_decl, ...)` shares the
    /// same `PrimitiveBitVec(0)` impl/inherent bucket as concrete `Primitive::BitVec(w)`.
    #[inline]
    pub fn canonicalize_type_head(&self, head: TypeHeadKey) -> TypeHeadKey {
        match head.kind {
            crate::handles::TypeHeadKind::PrimitiveBitVec => {
                TypeHeadKey::new(crate::handles::TypeHeadKind::PrimitiveBitVec, 0)
            }
            crate::handles::TypeHeadKind::NormalForm
                if self.decls.is_builtin_bitvec(DeclId(head.payload)) =>
            {
                TypeHeadKey::new(crate::handles::TypeHeadKind::PrimitiveBitVec, 0)
            }
            _ => head,
        }
    }

    /// Resolve a matching trait `impl` for closed concrete/generic type `ty` and return
    /// both the matched `impl` declaration and its positional parameter bindings from
    /// matching `hdr.subject` against `ty`.
    pub fn find_matching_trait_impl_with_subst(
        &self,
        trait_decl: DeclId,
        ty: TermId,
        proven_copy_rigids: &[TermId],
        proven_linear_rigids: &[TermId],
    ) -> Option<(DeclId, smallvec::SmallVec<[Option<TermId>; 4]>)> {
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        let (decl, subst) = self.resolve_trait_impl_rec(
            trait_decl,
            EnvBinding::Closed(ty),
            &[],
            proven_copy_rigids,
            proven_linear_rigids,
            &[],
            0,
            &mut visited,
        )?;
        let terms = subst
            .into_iter()
            .map(|binding| {
                binding.and_then(|b| match b {
                    EnvBinding::Closed(t) | EnvBinding::InEnv(t, _) => Some(t),
                    EnvBinding::BitVecWidth(_) => None,
                })
            })
            .collect();
        Some((decl, terms))
    }

    /// Returns `true` iff concrete type `ty` satisfies `trait_decl` (with zero trait args),
    /// verifying structural subject unification and recursive `hdr.clauses` constraints, plus
    /// builtin `Copy` / `Linear` base cases when `trait_decl` matches `protocols.copy_trait` /
    /// `protocols.linear_trait`.
    pub fn type_satisfies_trait_impl(&self, trait_decl: DeclId, ty: TermId) -> bool {
        let epoch = self.trait_resolution_epoch();
        {
            let key = (self.resolution_domain, epoch, trait_decl, ty);
            if let Some(cached) = RECENT_SAT.with(|recent| recent.get(key)) {
                return cached;
            }
            let guard = self.trait_sat_cache.read();
            if guard.0 == epoch
                && let Some(&cached) = guard.1.get(&(trait_decl, ty))
            {
                RECENT_SAT.with(|recent| recent.put(key, cached));
                return cached;
            }
        }
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        let res = self.satisfies_trait_rec(
            trait_decl,
            EnvBinding::Closed(ty),
            &[],
            &[],
            &[],
            &[],
            0,
            &mut visited,
        );
        if self.trait_resolution_epoch() == epoch {
            RECENT_SAT
                .with(|recent| recent.put((self.resolution_domain, epoch, trait_decl, ty), res));
            let mut guard = self.trait_sat_cache.write();
            if guard.0 != epoch {
                guard.0 = epoch;
                guard.1.clear();
            }
            guard.1.insert((trait_decl, ty), res);
        }
        res
    }

    /// Same as [`Self::type_satisfies_trait_impl`], resolving `TermData::Bound { index, .. }` in
    /// `ty` against `env` without mutating or interning into `SemanticPool`.
    pub fn type_satisfies_trait_impl_with_env(
        &self,
        trait_decl: DeclId,
        ty: TermId,
        env: &[TermId],
    ) -> bool {
        if env.is_empty() {
            return self.type_satisfies_trait_impl(trait_decl, ty);
        }
        let env_bindings: smallvec::SmallVec<[EnvBinding<'_>; 8]> =
            env.iter().copied().map(EnvBinding::Closed).collect();
        let target = if env_bindings.is_empty() {
            EnvBinding::Closed(ty)
        } else {
            EnvBinding::InEnv(ty, &env_bindings)
        };
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        self.satisfies_trait_rec(trait_decl, target, &[], &[], &[], &[], 0, &mut visited)
    }

    /// Return `(bit_width, sentinel)` if `decl` is a non-DST fixed-width pattern-encoded enum
    /// with at least one unused encoding suitable as an automatic `?Self` niche.
    pub fn pattern_enum_niche_for_decl(&self, decl: DeclId) -> Option<(u32, u128)> {
        let pe = self.pattern_enums.read();
        let layout = pe.get(&decl)?;
        let sentinel = layout.niche_sentinel()?;
        Some((layout.bit_width, sentinel))
    }

    /// Return `(bit_width, sentinel)` if concrete type `ty` is a non-DST fixed-width
    /// pattern-encoded enum with an automatic `?ty` niche.
    pub fn pattern_enum_niche(&self, ty: TermId) -> Option<(u32, u128)> {
        let semantic_pool::TermData::Nominal { decl, .. } = self.pool.view(ty) else {
            return None;
        };
        self.pattern_enum_niche_for_decl(decl)
    }

    /// Propagate a non-DST fixed-width pattern-encoded enum niche through transparent
    /// `newtype` and non-volatile, non-bit-packed `struct` wrappers.
    ///
    /// Never propagates through `Optional`, `Union`, `^attrs.packed.bit`, volatile
    /// wrappers/fields, or custom `OptionCase` impls so outer/inner absence can never collide.
    pub fn structural_pattern_enum_niche(&self, ty: TermId) -> Option<StructuralNiche> {
        if term_has_symbolic_binder_shallow(&self.pool, ty, 0) {
            return None;
        }
        self.structural_pattern_enum_niche_in_env(None, EnvBinding::Closed(ty), 0)
    }

    /// Like [`Self::structural_pattern_enum_niche`], additionally materializing concrete
    /// substituted `field_types` and `leaf_ty` in `self.pool` using `tid` so callers emitting
    /// typed IIR projections (e.g., drop glue) never see unsubstituted `TermData::Bound` types.
    pub fn structural_pattern_enum_niche_for_tid(
        &self,
        tid: ThreadId,
        ty: TermId,
    ) -> Option<StructuralNiche> {
        if term_has_symbolic_binder_shallow(&self.pool, ty, 0) {
            return None;
        }
        self.structural_pattern_enum_niche_in_env(Some(tid), EnvBinding::Closed(ty), 0)
    }

    fn structural_pattern_enum_niche_in_env(
        &self,
        tid: Option<ThreadId>,
        raw_target: EnvBinding<'_>,
        depth: usize,
    ) -> Option<StructuralNiche> {
        if depth > 16 || env_binding_is_symbolic(&self.pool, raw_target, 0) {
            return None;
        }
        let resolved = resolve_env_binding(&self.pool, raw_target);
        let semantic_pool::TermData::Nominal { decl, args } = self.pool.view(resolved.term())
        else {
            return None;
        };
        if let Some((bit_width, sentinel)) = self.pattern_enum_niche_for_decl(decl) {
            let leaf_ty = match tid {
                Some(t) => materialize_env_binding(&self.pool, t, resolved, 0),
                None => resolved.term(),
            };
            return Some(StructuralNiche {
                field_path: smallvec::SmallVec::new(),
                field_types: smallvec::SmallVec::new(),
                leaf_ty,
                bit_width,
                sentinel,
            });
        }
        let hdr = self.decls.nominals.get(decl.0)?;
        if self.decls.is_nominal_volatile(decl) {
            return None;
        }
        let child_env: smallvec::SmallVec<[EnvBinding<'_>; 4]> = match resolved {
            EnvBinding::Closed(_) | EnvBinding::BitVecWidth(_) => {
                args.into_iter().map(EnvBinding::Closed).collect()
            }
            EnvBinding::InEnv(_, parent_env) => args
                .into_iter()
                .map(|a| EnvBinding::InEnv(a, parent_env))
                .collect(),
        };
        let child_binding = |field_ty: TermId| -> EnvBinding<'_> {
            if child_env.is_empty() {
                EnvBinding::Closed(field_ty)
            } else {
                EnvBinding::InEnv(field_ty, &child_env)
            }
        };
        let resolve_concrete_field = |field_ty: TermId| -> TermId {
            let binding = child_binding(field_ty);
            match tid {
                Some(t) => materialize_env_binding(&self.pool, t, binding, 0),
                None => resolve_env_binding(&self.pool, binding).term(),
            }
        };
        match hdr.kind {
            crate::decl_table::DeclKind::Newtype => {
                let words = self.pool.extra_slice(hdr.fields);
                let first_field = words.chunks_exact(2).next()?;
                self.structural_pattern_enum_niche_in_env(
                    tid,
                    child_binding(TermId(first_field[1])),
                    depth + 1,
                )
            }
            crate::decl_table::DeclKind::Struct | crate::decl_table::DeclKind::SyntheticStruct => {
                if hdr.packed_mode == semantic_pool::PackedMode::Bit as u8 {
                    return None;
                }
                let words = self.pool.extra_slice(hdr.fields);
                for (fi, chunk) in words.chunks_exact(2).enumerate() {
                    if self.decls.is_field_volatile(&self.pool, decl, fi as u32) {
                        continue;
                    }
                    let raw_fty = TermId(chunk[1]);
                    if let Some(mut inner) = self.structural_pattern_enum_niche_in_env(
                        tid,
                        child_binding(raw_fty),
                        depth + 1,
                    ) {
                        inner.field_path.insert(0, fi as u32);
                        inner.field_types.insert(0, resolve_concrete_field(raw_fty));
                        return Some(inner);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Mirrors [`Self::has_option_case_impl`] while resolving `TermData::Bound` in `raw_inner`
    /// against `env` and verifying all `hdr.clauses` constraints.
    pub fn has_option_case_impl_with_env(&self, raw_inner: TermId, env: &[TermId]) -> bool {
        let env_bindings: smallvec::SmallVec<[EnvBinding<'_>; 8]> =
            env.iter().copied().map(EnvBinding::Closed).collect();
        let target = if env_bindings.is_empty() {
            EnvBinding::Closed(raw_inner)
        } else {
            EnvBinding::InEnv(raw_inner, &env_bindings)
        };
        if env_binding_is_symbolic(&self.pool, target, 0) {
            return false;
        }
        if self
            .structural_pattern_enum_niche_in_env(None, target, 0)
            .is_some()
        {
            return true;
        }
        let Some(opt_tr) = self.protocols.option_case_trait else {
            return false;
        };
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        self.resolve_trait_impl_rec(opt_tr, target, &[], &[], &[], &[], 0, &mut visited)
            .is_some()
    }

    /// Resolve the `builtin.OptionCase` implementation for concrete type `ty`, returning
    /// the impl declaration, `option_case_is_some` / `option_case_null` method declarations,
    /// and the monomorphization type arguments for calling those methods.
    pub fn resolve_option_case_impl(&self, ty: TermId) -> Option<OptionCaseResolution> {
        let opt_tr = self.protocols.option_case_trait?;
        if term_has_symbolic_binder_shallow(&self.pool, ty, 0) {
            return None;
        }
        let mut visited = smallvec::SmallVec::<[(DeclId, DeclId); 8]>::new();
        let (impl_decl, subst) = self.resolve_trait_impl_rec(
            opt_tr,
            EnvBinding::Closed(ty),
            &[],
            &[],
            &[],
            &[],
            0,
            &mut visited,
        )?;
        let hdr = self.decls.impls.get(impl_decl.0)?;
        let method_words = self.pool.extra_slice(hdr.methods);
        let mut is_some_decl = None;
        let mut null_decl = None;
        for &raw_m in method_words {
            let m = DeclId(raw_m);
            if let Some(mm) = self.decls.meta(m) {
                match self.pool.sym_str(mm.name) {
                    "option_case_is_some" => is_some_decl = Some(m),
                    "option_case_null" => null_decl = Some(m),
                    _ => {}
                }
            }
        }
        let (Some(is_some), Some(null_fn)) = (is_some_decl, null_decl) else {
            return None;
        };
        let is_derived = self
            .decls
            .meta(is_some)
            .and_then(|m| m.parent.get())
            .and_then(|p| self.decls.meta(p))
            .is_some_and(|pm| pm.kind == crate::decl_table::DeclKind::CodeGenerator);
        let mut type_args = smallvec::SmallVec::<[TermId; 4]>::new();
        if is_derived {
            type_args.push(ty);
        }
        for b in subst {
            match b {
                Some(EnvBinding::Closed(t)) => type_args.push(t),
                Some(other) => {
                    let resolved = resolve_env_binding(&self.pool, other);
                    type_args.push(resolved.term());
                }
                None => type_args.push(TermId::ANY_TYPE),
            }
        }
        Some(OptionCaseResolution {
            impl_decl,
            is_some_decl: is_some,
            null_decl: null_fn,
            type_args,
        })
    }

    /// Fast query for layout/codegen: returns `true` iff concrete type `ty` implements
    /// `builtin.OptionCase` or carries an automatic structural pattern-enum niche,
    /// authorizing zero-overhead `?ty` niche layout (`size_of(?ty) == size_of(ty)`).
    pub fn has_option_case_impl(&self, ty: TermId) -> bool {
        if term_has_symbolic_binder_shallow(&self.pool, ty, 0) {
            return false;
        }
        if self.structural_pattern_enum_niche(ty).is_some() {
            return true;
        }
        let Some(opt_tr) = self.protocols.option_case_trait else {
            return false;
        };
        self.find_matching_trait_impl(opt_tr, ty, &[], &[])
            .is_some()
    }

    #[allow(clippy::too_many_arguments)]
    fn satisfies_trait_rec<'a>(
        &self,
        trait_decl: DeclId,
        raw_target: EnvBinding<'a>,
        trait_args: &[EnvBinding<'a>],
        proven_copy: &[TermId],
        proven_linear: &[TermId],
        proven_bounds: &[(TermId, DeclId)],
        depth: usize,
        visited: &mut smallvec::SmallVec<[(DeclId, DeclId); 8]>,
    ) -> bool {
        if depth > 16 {
            return false;
        }
        let target = resolve_env_binding(&self.pool, raw_target);
        if trait_args.is_empty()
            && proven_bounds
                .iter()
                .any(|&(subj, tr)| tr == trait_decl && subj == target.term())
        {
            return true;
        }
        if self.protocols.copy_trait == Some(trait_decl) && trait_args.is_empty() {
            let t = target.term();
            let env = target.env();
            match self.pool.view(t) {
                semantic_pool::TermData::Rigid { .. } | semantic_pool::TermData::Bound { .. } => {
                    return proven_copy.contains(&t);
                }
                semantic_pool::TermData::Primitive(semantic_pool::Primitive::Continuation) => {
                    return false;
                }
                semantic_pool::TermData::Primitive(_)
                | semantic_pool::TermData::Pointer(_)
                | semantic_pool::TermData::Function { .. }
                | semantic_pool::TermData::PureFunction(_)
                | semantic_pool::TermData::UnsafeFunction(_)
                | semantic_pool::TermData::ComptimeFunction(_)
                | semantic_pool::TermData::NormalFormFunction { .. }
                | semantic_pool::TermData::AbiFunction { .. } => return true,
                semantic_pool::TermData::Optional(inner)
                | semantic_pool::TermData::Computation { result: inner, .. } => {
                    return self.satisfies_trait_rec(
                        trait_decl,
                        EnvBinding::with_env(inner, env),
                        &[],
                        proven_copy,
                        proven_linear,
                        proven_bounds,
                        depth + 1,
                        visited,
                    );
                }
                semantic_pool::TermData::Tuple(elems) => {
                    return elems.into_iter().all(|e| {
                        self.satisfies_trait_rec(
                            trait_decl,
                            EnvBinding::with_env(e, env),
                            &[],
                            proven_copy,
                            proven_linear,
                            proven_bounds,
                            depth + 1,
                            visited,
                        )
                    });
                }
                semantic_pool::TermData::Record(fields) => {
                    return fields.into_iter().all(|(_, fty)| {
                        self.satisfies_trait_rec(
                            trait_decl,
                            EnvBinding::with_env(fty, env),
                            &[],
                            proven_copy,
                            proven_linear,
                            proven_bounds,
                            depth + 1,
                            visited,
                        )
                    });
                }
                semantic_pool::TermData::ErrorResult { errors, result } => {
                    return self.satisfies_trait_rec(
                        trait_decl,
                        EnvBinding::with_env(result, env),
                        &[],
                        proven_copy,
                        proven_linear,
                        proven_bounds,
                        depth + 1,
                        visited,
                    ) && errors.into_iter().all(|e| {
                        self.satisfies_trait_rec(
                            trait_decl,
                            EnvBinding::with_env(e, env),
                            &[],
                            proven_copy,
                            proven_linear,
                            proven_bounds,
                            depth + 1,
                            visited,
                        )
                    });
                }
                semantic_pool::TermData::NormalForm { args, .. } if args.len() == 1 => {
                    match self.pool.view(args[0]) {
                        semantic_pool::TermData::ValTuple(elems) => {
                            return elems.into_iter().all(|e| {
                                self.satisfies_trait_rec(
                                    trait_decl,
                                    EnvBinding::with_env(e, env),
                                    &[],
                                    proven_copy,
                                    proven_linear,
                                    proven_bounds,
                                    depth + 1,
                                    visited,
                                )
                            });
                        }
                        semantic_pool::TermData::ValListConcat { parts, .. } => {
                            return parts.into_iter().all(|e| {
                                self.satisfies_trait_rec(
                                    trait_decl,
                                    EnvBinding::with_env(e, env),
                                    &[],
                                    proven_copy,
                                    proven_linear,
                                    proven_bounds,
                                    depth + 1,
                                    visited,
                                )
                            });
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            if let Some(linear_tr) = self.protocols.linear_trait
                && self.satisfies_trait_rec(
                    linear_tr,
                    target,
                    &[],
                    proven_copy,
                    proven_linear,
                    proven_bounds,
                    depth + 1,
                    visited,
                )
            {
                return false;
            }
        } else if self.protocols.linear_trait == Some(trait_decl) && trait_args.is_empty() {
            let t = target.term();
            match self.pool.view(t) {
                semantic_pool::TermData::Rigid { .. } | semantic_pool::TermData::Bound { .. } => {
                    return proven_linear.contains(&t);
                }
                semantic_pool::TermData::Primitive(semantic_pool::Primitive::Continuation) => {
                    return true;
                }
                _ => {}
            }
        }
        self.resolve_trait_impl_rec(
            trait_decl,
            target,
            trait_args,
            proven_copy,
            proven_linear,
            proven_bounds,
            depth,
            visited,
        )
        .is_some()
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_trait_impl_rec<'a>(
        &self,
        trait_decl: DeclId,
        raw_target: EnvBinding<'a>,
        trait_args: &[EnvBinding<'a>],
        proven_copy: &[TermId],
        proven_linear: &[TermId],
        proven_bounds: &[(TermId, DeclId)],
        depth: usize,
        visited: &mut smallvec::SmallVec<[(DeclId, DeclId); 8]>,
    ) -> Option<(DeclId, smallvec::SmallVec<[Option<EnvBinding<'a>>; 4]>)> {
        if depth > 16 {
            return None;
        }
        let target = resolve_env_binding(&self.pool, raw_target);
        let mut candidates = smallvec::SmallVec::<[DeclId; 8]>::new();
        if let Some(head) = type_head_of_binding(&self.pool, &self.decls, target) {
            for d in self.impl_index.lookup_bucket_small(trait_decl, head) {
                if !candidates.contains(&d) {
                    candidates.push(d);
                }
            }
        }
        for d in self.impl_index.lookup_blankets_small(trait_decl) {
            if !candidates.contains(&d) {
                candidates.push(d);
            }
        }
        if candidates.is_empty() {
            return None;
        }

        for impl_decl in candidates {
            if visited.contains(&(trait_decl, impl_decl)) || self.decls.is_negative_impl(impl_decl)
            {
                continue;
            }
            let Some(hdr) = self.decls.impls.get(impl_decl.0) else {
                // Synthetic unit tests may publish a mock impl DeclId into `impl_index`
                // without registering a real HIR `DeclMeta` or `ImplHeaderData`. Never fall
                // back for real HIR impls (which always have `DeclMeta`)!
                if self.decls.meta(impl_decl).is_none() {
                    return Some((impl_decl, smallvec::SmallVec::new()));
                }
                continue;
            };
            if hdr.named_impl.is_some() || hdr.phase != self.trait_impl_kind(hdr.trait_decl) {
                continue;
            }
            let mut subst = smallvec::SmallVec::<[Option<EnvBinding<'a>>; 4]>::new();
            if !match_pattern_against_binding(
                &self.pool,
                &self.decls,
                hdr.subject,
                target,
                &mut subst,
                0,
            ) {
                continue;
            }

            // Pass 1: match positional `TRAIT_ARG` clauses (tag 1) against `trait_args`.
            let words = self.pool.extra_slice(hdr.clauses);
            let mut arg_idx = 0usize;
            let mut args_ok = true;
            let mut wi = 0usize;
            while wi < words.len() {
                match words[wi] {
                    1 if wi + 1 < words.len() => {
                        let arg_pat = TermId(words[wi + 1]);
                        if let Some(&want) = trait_args.get(arg_idx) {
                            if !match_pattern_against_binding(
                                &self.pool,
                                &self.decls,
                                arg_pat,
                                want,
                                &mut subst,
                                0,
                            ) {
                                args_ok = false;
                                break;
                            }
                        } else {
                            args_ok = false;
                            break;
                        }
                        arg_idx += 1;
                        wi += 2;
                    }
                    2 | 6 if wi + 3 < words.len() => {
                        let n = words[wi + 3] as usize;
                        if wi + 4 + n > words.len() {
                            break;
                        }
                        wi += 4 + n;
                    }
                    3..=5 | 7 if wi + 2 < words.len() => {
                        wi += 3;
                    }
                    _ => break,
                }
            }
            if !args_ok || arg_idx != trait_args.len() {
                continue;
            }

            // Pass 2: verify every constraint clause in `hdr.clauses` under `subst`.
            let subst_slice: smallvec::SmallVec<[EnvBinding<'a>; 4]> = subst
                .iter()
                .map(|o| o.unwrap_or(EnvBinding::Closed(TermId::ANY_TYPE)))
                .collect();
            visited.push((trait_decl, impl_decl));
            let mut constraints_ok = true;
            wi = 0;
            while wi < words.len() {
                match words[wi] {
                    1 if wi + 1 < words.len() => {
                        wi += 2;
                    }
                    2 if wi + 3 < words.len() => {
                        // TRAIT_BOUND: `[2, subject, trait_id, arg_count, args...]`
                        let b_subj = TermId(words[wi + 1]);
                        let b_trait = DeclId(words[wi + 2]);
                        let n = words[wi + 3] as usize;
                        if wi + 4 + n > words.len() {
                            constraints_ok = false;
                            break;
                        }
                        let mut b_args =
                            smallvec::SmallVec::<[EnvBinding<'_>; 2]>::with_capacity(n);
                        for k in 0..n {
                            b_args.push(EnvBinding::InEnv(TermId(words[wi + 4 + k]), &subst_slice));
                        }
                        if !self.satisfies_trait_rec(
                            b_trait,
                            EnvBinding::InEnv(b_subj, &subst_slice),
                            &b_args,
                            proven_copy,
                            proven_linear,
                            proven_bounds,
                            depth + 1,
                            visited,
                        ) {
                            constraints_ok = false;
                            break;
                        }
                        wi += 4 + n;
                    }
                    3 if wi + 2 < words.len() => {
                        // TYPE_EQ
                        let l = EnvBinding::InEnv(TermId(words[wi + 1]), &subst_slice);
                        let r = EnvBinding::InEnv(TermId(words[wi + 2]), &subst_slice);
                        if !env_binding_eq(&self.pool, l, r, 0) {
                            constraints_ok = false;
                            break;
                        }
                        wi += 3;
                    }
                    4 if wi + 2 < words.len() => {
                        // TYPE_NEQ
                        let l = EnvBinding::InEnv(TermId(words[wi + 1]), &subst_slice);
                        let r = EnvBinding::InEnv(TermId(words[wi + 2]), &subst_slice);
                        if env_binding_is_symbolic(&self.pool, l, 0)
                            || env_binding_is_symbolic(&self.pool, r, 0)
                            || env_binding_eq(&self.pool, l, r, 0)
                        {
                            constraints_ok = false;
                            break;
                        }
                        wi += 3;
                    }
                    5 if wi + 2 < words.len() => {
                        // SUBTYPE
                        let sub = resolve_env_binding(
                            &self.pool,
                            EnvBinding::InEnv(TermId(words[wi + 1]), &subst_slice),
                        );
                        let sup = resolve_env_binding(
                            &self.pool,
                            EnvBinding::InEnv(TermId(words[wi + 2]), &subst_slice),
                        );
                        if sub.term() != TermId::NEVER && !env_binding_eq(&self.pool, sub, sup, 0) {
                            constraints_ok = false;
                            break;
                        }
                        wi += 3;
                    }
                    6 if wi + 3 < words.len() => {
                        // NOT_TRAIT_BOUND
                        let b_subj = TermId(words[wi + 1]);
                        let b_trait = DeclId(words[wi + 2]);
                        let n = words[wi + 3] as usize;
                        if wi + 4 + n > words.len() {
                            constraints_ok = false;
                            break;
                        }
                        let subj_b = EnvBinding::InEnv(b_subj, &subst_slice);
                        if env_binding_is_symbolic(&self.pool, subj_b, 0) {
                            constraints_ok = false;
                            break;
                        }
                        let mut b_args =
                            smallvec::SmallVec::<[EnvBinding<'_>; 2]>::with_capacity(n);
                        for k in 0..n {
                            b_args.push(EnvBinding::InEnv(TermId(words[wi + 4 + k]), &subst_slice));
                        }
                        if self.satisfies_trait_rec(
                            b_trait,
                            subj_b,
                            &b_args,
                            proven_copy,
                            proven_linear,
                            proven_bounds,
                            depth + 1,
                            visited,
                        ) {
                            constraints_ok = false;
                            break;
                        }
                        wi += 4 + n;
                    }
                    7 if wi + 2 < words.len() => {
                        // COMPTIME_PRED
                        let raw_pred = TermId(words[wi + 1]);
                        let expr_b = resolve_env_binding(
                            &self.pool,
                            EnvBinding::InEnv(raw_pred, &subst_slice),
                        );
                        let want = words[wi + 2] != 0;
                        let pred_ok = match self.pool.view(expr_b.term()) {
                            semantic_pool::TermData::ValBool(b) => b == want,
                            _ => {
                                if let Some(ground_subst) =
                                    ground_env_bindings(&self.pool, &subst_slice)
                                    && let Some(actual) = self.lookup_comptime_pred(
                                        impl_decl,
                                        raw_pred,
                                        &ground_subst,
                                    )
                                {
                                    actual == want
                                } else {
                                    false
                                }
                            }
                        };
                        if !pred_ok {
                            constraints_ok = false;
                            break;
                        }
                        wi += 3;
                    }
                    8 if wi + 3 < words.len() => {
                        // TYPE_PRED: [8, pred_sym_id, subject_term_id, expected_bool]
                        let pred_sym = semantic_pool::SymId(words[wi + 1]);
                        let raw_subj = TermId(words[wi + 2]);
                        let want = words[wi + 3] != 0;
                        let subj_b = resolve_env_binding(
                            &self.pool,
                            EnvBinding::InEnv(raw_subj, &subst_slice),
                        );
                        let pred_name = self.pool.sym_str(pred_sym);
                        let pred_ok =
                            match self.eval_builtin_type_predicate(pred_name, subj_b.term()) {
                                Some(actual) => actual == want,
                                None => false,
                            };
                        if !pred_ok {
                            constraints_ok = false;
                            break;
                        }
                        wi += 4;
                    }
                    _ => {
                        constraints_ok = false;
                        break;
                    }
                }
            }
            visited.pop();
            if constraints_ok {
                return Some((impl_decl, subst));
            }
        }
        None
    }

    #[inline]
    pub fn is_target_unix(&self) -> bool {
        matches!(
            self.target_os.as_str(),
            "linux" | "macos" | "freebsd" | "openbsd" | "netbsd" | "unix"
        )
    }

    #[inline]
    pub fn thread_scratch(&self, tid: ThreadId) -> &ThreadScratch {
        &self.thread_scratches[tid.index()]
    }

    /// Create a `PerThread<'_>` execution handle bound to `tid`.
    #[inline]
    pub fn per_thread(&self, tid: ThreadId) -> PerThread<'_> {
        PerThread::new(self, tid)
    }

    /// Execute a batch of `WeightedUnit` roots across `self.num_threads()` workers in LPT
    /// descending weight order using the **exact same single-flight code path** for
    /// `threads = 1` and `threads = N` (zero divergence!).
    ///
    /// Returns per-thread telemetry stats indexed by `ThreadId(0..num_threads)`.
    pub fn run_units<E: UnitExecutor>(
        &self,
        roots: Vec<WeightedUnit>,
        exec: &E,
    ) -> Vec<ThreadStats> {
        let num_threads = self.num_threads();
        self.scheduler.enqueue_lpt(roots);

        let term = TerminationState {
            mu: Mutex::new((0usize, false)),
            cv: Condvar::new(),
            num_threads,
        };

        if num_threads == 1 {
            let stats = self.run_worker_loop(ThreadId::MAIN, exec, &term);
            return vec![stats];
        }

        let mut all_stats = vec![ThreadStats::default(); num_threads];
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(num_threads);
            for tid_raw in 0..num_threads {
                let tid = ThreadId(tid_raw as u16);
                let term_ref = &term;
                let h = std::thread::Builder::new()
                    .name(format!("fcu-worker-{tid_raw}"))
                    .stack_size(16 * 1024 * 1024)
                    .spawn_scoped(s, move || self.run_worker_loop(tid, exec, term_ref))
                    .expect("spawn FCU worker thread");
                handles.push(h);
            }
            for (i, h) in handles.into_iter().enumerate() {
                all_stats[i] = h.join().expect("FCU worker thread panicked");
            }
        });
        all_stats
    }

    fn run_worker_loop<E: UnitExecutor>(
        &self,
        tid: ThreadId,
        exec: &E,
        term: &TerminationState,
    ) -> ThreadStats {
        let mut pt = self.per_thread(tid);

        loop {
            if let Some(unit) = self.scheduler.next_work(tid) {
                let _ = pt.drive_unit(unit, exec);
                continue;
            }

            // Slow-path termination check: only reached when local deque, global LPT queue,
            // and peer steals all appear empty.
            let mut guard = term.mu.lock();
            if guard.1 {
                break;
            }
            if let Some(unit) = self.scheduler.next_work(tid) {
                drop(guard);
                let _ = pt.drive_unit(unit, exec);
                continue;
            }

            guard.0 += 1;
            if guard.0 == term.num_threads && self.scheduler.is_empty() {
                guard.1 = true;
                term.cv.notify_all();
                break;
            }

            let _ = term.cv.wait_for(&mut guard, Duration::from_micros(200));
            if guard.1 {
                break;
            }
            guard.0 -= 1;
        }

        pt.stats
    }
}

/// Resolved `builtin.OptionCase` implementation methods for a concrete type `T`,
/// authorizing zero-overhead `?T` niche representation (`size_of(?T) == size_of(T)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionCaseResolution {
    pub impl_decl: DeclId,
    pub is_some_decl: DeclId,
    pub null_decl: DeclId,
    pub type_args: smallvec::SmallVec<[TermId; 4]>,
}

fn term_has_symbolic_binder_shallow(pool: &SemanticPool, ty: TermId, depth: usize) -> bool {
    if depth > 12 {
        return false;
    }
    match pool.view(ty) {
        semantic_pool::TermData::Bound { .. }
        | semantic_pool::TermData::Rigid { .. }
        | semantic_pool::TermData::Hole {
            sort: semantic_pool::Sort::Type | semantic_pool::Sort::ComptimeValue,
            ..
        }
        | semantic_pool::TermData::DomainMarker(_) => true,
        semantic_pool::TermData::Nominal { args, .. }
        | semantic_pool::TermData::NormalForm { args, .. } => args
            .into_iter()
            .any(|a| term_has_symbolic_binder_shallow(pool, a, depth + 1)),
        semantic_pool::TermData::Pointer(i)
        | semantic_pool::TermData::Optional(i)
        | semantic_pool::TermData::Lift(i) => term_has_symbolic_binder_shallow(pool, i, depth + 1),
        semantic_pool::TermData::Tuple(es) => es
            .into_iter()
            .any(|e| term_has_symbolic_binder_shallow(pool, e, depth + 1)),
        _ => false,
    }
}

#[derive(Clone, Copy)]
enum EnvBinding<'a> {
    Closed(TermId),
    InEnv(TermId, &'a [EnvBinding<'a>]),
    /// Non-negative concrete `BitVec<w>` width extracted during lock-free trait matching
    /// without needing to intern a `ValInt` into `SemanticPool`.
    BitVecWidth(u32),
}

impl<'a> EnvBinding<'a> {
    #[inline]
    fn with_env(term: TermId, env: &'a [EnvBinding<'a>]) -> Self {
        if env.is_empty() {
            Self::Closed(term)
        } else {
            Self::InEnv(term, env)
        }
    }

    #[inline]
    fn term(self) -> TermId {
        match self {
            Self::Closed(t) | Self::InEnv(t, _) => t,
            Self::BitVecWidth(_) => TermId::ANY_TYPE,
        }
    }

    #[inline]
    fn env(self) -> &'a [EnvBinding<'a>] {
        match self {
            Self::Closed(_) | Self::BitVecWidth(_) => &[],
            Self::InEnv(_, e) => e,
        }
    }
}

fn resolve_env_binding<'a>(pool: &SemanticPool, mut b: EnvBinding<'a>) -> EnvBinding<'a> {
    for _ in 0..16 {
        let EnvBinding::InEnv(t, env) = b else {
            return b;
        };
        if env.is_empty() {
            return EnvBinding::Closed(t);
        }
        if let semantic_pool::TermData::Bound { index, .. } = pool.view(t)
            && let Some(&next) = env.get(index as usize)
        {
            b = next;
        } else {
            return b;
        }
    }
    b
}

fn materialize_env_binding(
    pool: &SemanticPool,
    tid: ThreadId,
    raw: EnvBinding<'_>,
    depth: usize,
) -> TermId {
    if depth > 16 {
        return raw.term();
    }
    let b = resolve_env_binding(pool, raw);
    match b {
        EnvBinding::Closed(t) => t,
        EnvBinding::BitVecWidth(w) => {
            if let Ok(small) = i32::try_from(w) {
                pool.intern_term(tid, &semantic_pool::TermKey::ValIntI32(small))
            } else {
                pool.intern_term(
                    tid,
                    &semantic_pool::TermKey::ValIntBig {
                        negative: false,
                        limbs: &[w],
                    },
                )
            }
        }
        EnvBinding::InEnv(t, env) => {
            let concrete_args: smallvec::SmallVec<[TermId; 8]> = env
                .iter()
                .map(|&arg| materialize_env_binding(pool, tid, arg, depth + 1))
                .collect();
            semantic_pool::subst_term(pool, tid, t, 0, &concrete_args)
        }
    }
}

fn ground_env_bindings(
    pool: &SemanticPool,
    subst: &[EnvBinding<'_>],
) -> Option<smallvec::SmallVec<[TermId; 4]>> {
    let mut out = smallvec::SmallVec::<[TermId; 4]>::with_capacity(subst.len());
    for &b in subst {
        let rb = resolve_env_binding(pool, b);
        if matches!(rb, EnvBinding::BitVecWidth(_)) {
            return None;
        }
        if rb.env().is_empty() || !term_has_symbolic_binder_shallow(pool, rb.term(), 0) {
            out.push(rb.term());
        } else {
            return None;
        }
    }
    Some(out)
}

fn env_binding_is_symbolic(pool: &SemanticPool, raw: EnvBinding<'_>, depth: usize) -> bool {
    if depth > 12 {
        return false;
    }
    let b = resolve_env_binding(pool, raw);
    if matches!(b, EnvBinding::BitVecWidth(_)) {
        return false;
    }
    let env = b.env();
    match pool.view(b.term()) {
        semantic_pool::TermData::Bound { .. }
        | semantic_pool::TermData::Rigid { .. }
        | semantic_pool::TermData::Hole {
            sort: semantic_pool::Sort::Type | semantic_pool::Sort::ComptimeValue,
            ..
        }
        | semantic_pool::TermData::DomainMarker(_) => true,
        semantic_pool::TermData::Nominal { args, .. }
        | semantic_pool::TermData::NormalForm { args, .. } => args
            .into_iter()
            .any(|a| env_binding_is_symbolic(pool, EnvBinding::with_env(a, env), depth + 1)),
        semantic_pool::TermData::Pointer(i)
        | semantic_pool::TermData::Optional(i)
        | semantic_pool::TermData::Lift(i) => {
            env_binding_is_symbolic(pool, EnvBinding::with_env(i, env), depth + 1)
        }
        semantic_pool::TermData::Tuple(es) => es
            .into_iter()
            .any(|e| env_binding_is_symbolic(pool, EnvBinding::with_env(e, env), depth + 1)),
        semantic_pool::TermData::ErrorResult { errors, result } => {
            env_binding_is_symbolic(pool, EnvBinding::with_env(result, env), depth + 1)
                || errors
                    .into_iter()
                    .any(|e| env_binding_is_symbolic(pool, EnvBinding::with_env(e, env), depth + 1))
        }
        _ => false,
    }
}

fn env_binding_eq(
    pool: &SemanticPool,
    raw_a: EnvBinding<'_>,
    raw_b: EnvBinding<'_>,
    depth: usize,
) -> bool {
    if depth > 16 {
        return false;
    }
    let a = resolve_env_binding(pool, raw_a);
    let b = resolve_env_binding(pool, raw_b);
    match (a, b) {
        (EnvBinding::BitVecWidth(w1), EnvBinding::BitVecWidth(w2)) => return w1 == w2,
        (EnvBinding::BitVecWidth(w), other) | (other, EnvBinding::BitVecWidth(w)) => {
            return matches!(
                pool.view(other.term()),
                semantic_pool::TermData::ValInt(big) if big.to_u64() == Some(u64::from(w))
            );
        }
        _ => {}
    }
    let (at, ae) = (a.term(), a.env());
    let (bt, be) = (b.term(), b.env());
    if at == bt && ae.is_empty() && be.is_empty() {
        return true;
    }
    match (pool.view(at), pool.view(bt)) {
        (
            semantic_pool::TermData::Nominal { decl: d1, args: a1 },
            semantic_pool::TermData::Nominal { decl: d2, args: a2 },
        ) => {
            if d1 != d2 {
                return false;
            }
            let v1: smallvec::SmallVec<[TermId; 4]> = a1.into_iter().collect();
            let v2: smallvec::SmallVec<[TermId; 4]> = a2.into_iter().collect();
            v1.len() == v2.len()
                && v1.iter().zip(v2.iter()).all(|(&x, &y)| {
                    env_binding_eq(
                        pool,
                        EnvBinding::with_env(x, ae),
                        EnvBinding::with_env(y, be),
                        depth + 1,
                    )
                })
        }
        (
            semantic_pool::TermData::NormalForm {
                head: h1, args: a1, ..
            },
            semantic_pool::TermData::NormalForm {
                head: h2, args: a2, ..
            },
        ) => {
            if h1 != h2 {
                return false;
            }
            let v1: smallvec::SmallVec<[TermId; 4]> = a1.into_iter().collect();
            let v2: smallvec::SmallVec<[TermId; 4]> = a2.into_iter().collect();
            v1.len() == v2.len()
                && v1.iter().zip(v2.iter()).all(|(&x, &y)| {
                    env_binding_eq(
                        pool,
                        EnvBinding::with_env(x, ae),
                        EnvBinding::with_env(y, be),
                        depth + 1,
                    )
                })
        }
        (semantic_pool::TermData::Pointer(x), semantic_pool::TermData::Pointer(y))
        | (semantic_pool::TermData::Optional(x), semantic_pool::TermData::Optional(y))
        | (semantic_pool::TermData::Lift(x), semantic_pool::TermData::Lift(y)) => env_binding_eq(
            pool,
            EnvBinding::with_env(x, ae),
            EnvBinding::with_env(y, be),
            depth + 1,
        ),
        (semantic_pool::TermData::Tuple(x), semantic_pool::TermData::Tuple(y)) => {
            let v1: smallvec::SmallVec<[TermId; 4]> = x.into_iter().collect();
            let v2: smallvec::SmallVec<[TermId; 4]> = y.into_iter().collect();
            v1.len() == v2.len()
                && v1.iter().zip(v2.iter()).all(|(&p, &q)| {
                    env_binding_eq(
                        pool,
                        EnvBinding::with_env(p, ae),
                        EnvBinding::with_env(q, be),
                        depth + 1,
                    )
                })
        }
        (
            semantic_pool::TermData::ErrorResult {
                errors: e1,
                result: r1,
            },
            semantic_pool::TermData::ErrorResult {
                errors: e2,
                result: r2,
            },
        ) => {
            let v1: smallvec::SmallVec<[TermId; 4]> = e1.into_iter().collect();
            let v2: smallvec::SmallVec<[TermId; 4]> = e2.into_iter().collect();
            env_binding_eq(
                pool,
                EnvBinding::with_env(r1, ae),
                EnvBinding::with_env(r2, be),
                depth + 1,
            ) && v1.len() == v2.len()
                && v1.iter().zip(v2.iter()).all(|(&p, &q)| {
                    env_binding_eq(
                        pool,
                        EnvBinding::with_env(p, ae),
                        EnvBinding::with_env(q, be),
                        depth + 1,
                    )
                })
        }
        _ => at == bt,
    }
}

fn type_head_of_binding(
    pool: &SemanticPool,
    decls: &DenseDeclTable,
    raw: EnvBinding<'_>,
) -> Option<TypeHeadKey> {
    let b = resolve_env_binding(pool, raw);
    if matches!(b, EnvBinding::BitVecWidth(_)) {
        return None;
    }
    match pool.view(pool.callback_base(b.term())) {
        semantic_pool::TermData::Nominal { decl, .. } => Some(TypeHeadKey::nominal(decl)),
        semantic_pool::TermData::NormalForm { head, .. } => {
            if decls.is_builtin_bitvec(head) {
                Some(TypeHeadKey::new(
                    crate::handles::TypeHeadKind::PrimitiveBitVec,
                    0,
                ))
            } else {
                Some(TypeHeadKey::normal_form(head))
            }
        }
        semantic_pool::TermData::TraitObject { interface, .. } => {
            Some(TypeHeadKey::trait_object(interface))
        }
        semantic_pool::TermData::Primitive(semantic_pool::Primitive::BitVec(_)) => Some(
            TypeHeadKey::new(crate::handles::TypeHeadKind::PrimitiveBitVec, 0),
        ),
        semantic_pool::TermData::Primitive(p) => p.fixed_id().map(TypeHeadKey::primitive),
        semantic_pool::TermData::Pointer(_) => Some(TypeHeadKey::pointer()),
        semantic_pool::TermData::Optional(_) => Some(TypeHeadKey::optional()),
        semantic_pool::TermData::ErrorResult { .. }
        | semantic_pool::TermData::DeferredErrorResult { .. } => Some(TypeHeadKey::new(
            crate::handles::TypeHeadKind::ErrorResult,
            0,
        )),
        semantic_pool::TermData::Computation { .. } => Some(TypeHeadKey::new(
            crate::handles::TypeHeadKind::Computation,
            0,
        )),
        semantic_pool::TermData::Tuple(_) => {
            Some(TypeHeadKey::new(crate::handles::TypeHeadKind::Tuple, 0))
        }
        semantic_pool::TermData::Record(_) => {
            Some(TypeHeadKey::new(crate::handles::TypeHeadKind::Record, 0))
        }
        semantic_pool::TermData::Function { .. }
        | semantic_pool::TermData::PureFunction(_)
        | semantic_pool::TermData::UnsafeFunction(_)
        | semantic_pool::TermData::ComptimeFunction(_)
        | semantic_pool::TermData::NormalFormFunction { .. }
        | semantic_pool::TermData::AbiFunction { .. } => {
            Some(TypeHeadKey::new(crate::handles::TypeHeadKind::Function, 0))
        }
        semantic_pool::TermData::Closure { .. }
        | semantic_pool::TermData::ContextualClosure { .. } => {
            Some(TypeHeadKey::new(crate::handles::TypeHeadKind::Closure, 0))
        }
        _ => None,
    }
}

fn match_pattern_against_binding<'a>(
    pool: &SemanticPool,
    decls: &DenseDeclTable,
    pattern: TermId,
    raw_target: EnvBinding<'a>,
    subst: &mut smallvec::SmallVec<[Option<EnvBinding<'a>>; 4]>,
    depth: usize,
) -> bool {
    if depth > 16 {
        return false;
    }
    let target = resolve_env_binding(pool, raw_target);
    if let semantic_pool::TermData::Bound { index, .. } = pool.view(pattern) {
        let idx = index as usize;
        if subst.len() <= idx {
            subst.resize(idx + 1, None);
        }
        return match subst[idx] {
            None => {
                subst[idx] = Some(target);
                true
            }
            Some(prev) => env_binding_eq(pool, prev, target, 0),
        };
    }
    if let EnvBinding::BitVecWidth(w) = target {
        return matches!(
            pool.view(pattern),
            semantic_pool::TermData::ValInt(big) if big.to_u64() == Some(u64::from(w))
        );
    }
    let (ct, ce) = (target.term(), target.env());
    if pattern == ct && ce.is_empty() && !term_has_symbolic_binder_shallow(pool, pattern, 0) {
        return true;
    }
    match (pool.view(pattern), pool.view(ct)) {
        (
            semantic_pool::TermData::Nominal {
                decl: pd,
                args: pargs,
            },
            semantic_pool::TermData::Nominal {
                decl: cd,
                args: cargs,
            },
        ) => {
            if pd != cd {
                return false;
            }
            let pv: smallvec::SmallVec<[TermId; 4]> = pargs.into_iter().collect();
            let cv: smallvec::SmallVec<[TermId; 4]> = cargs.into_iter().collect();
            pv.len() == cv.len()
                && pv.iter().zip(cv.iter()).all(|(&p, &c)| {
                    match_pattern_against_binding(
                        pool,
                        decls,
                        p,
                        EnvBinding::with_env(c, ce),
                        subst,
                        depth + 1,
                    )
                })
        }
        (
            semantic_pool::TermData::NormalForm {
                head: ph,
                args: pargs,
                ..
            },
            semantic_pool::TermData::NormalForm {
                head: ch,
                args: cargs,
                ..
            },
        ) => {
            if ph != ch {
                return false;
            }
            let pv: smallvec::SmallVec<[TermId; 4]> = pargs.into_iter().collect();
            let cv: smallvec::SmallVec<[TermId; 4]> = cargs.into_iter().collect();
            pv.len() == cv.len()
                && pv.iter().zip(cv.iter()).all(|(&p, &c)| {
                    match_pattern_against_binding(
                        pool,
                        decls,
                        p,
                        EnvBinding::with_env(c, ce),
                        subst,
                        depth + 1,
                    )
                })
        }
        (
            semantic_pool::TermData::NormalForm {
                head: ph,
                args: pargs,
                ..
            },
            semantic_pool::TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
        ) if decls.is_builtin_bitvec(ph) && pargs.len() == 1 => {
            let pat_w = pargs.into_iter().next().unwrap();
            match_pattern_against_binding(
                pool,
                decls,
                pat_w,
                EnvBinding::BitVecWidth(w),
                subst,
                depth + 1,
            )
        }
        (
            semantic_pool::TermData::Primitive(semantic_pool::Primitive::BitVec(w)),
            semantic_pool::TermData::NormalForm {
                head: ch,
                args: cargs,
                ..
            },
        ) if decls.is_builtin_bitvec(ch) && cargs.len() == 1 => {
            let arg_w = cargs.into_iter().next().unwrap();
            env_binding_eq(
                pool,
                EnvBinding::BitVecWidth(w),
                EnvBinding::with_env(arg_w, ce),
                depth + 1,
            )
        }
        (semantic_pool::TermData::Pointer(p), semantic_pool::TermData::Pointer(c))
        | (semantic_pool::TermData::Optional(p), semantic_pool::TermData::Optional(c))
        | (semantic_pool::TermData::Lift(p), semantic_pool::TermData::Lift(c)) => {
            match_pattern_against_binding(
                pool,
                decls,
                p,
                EnvBinding::with_env(c, ce),
                subst,
                depth + 1,
            )
        }
        (semantic_pool::TermData::Tuple(ps), semantic_pool::TermData::Tuple(cs)) => {
            let pv: smallvec::SmallVec<[TermId; 4]> = ps.into_iter().collect();
            let cv: smallvec::SmallVec<[TermId; 4]> = cs.into_iter().collect();
            pv.len() == cv.len()
                && pv.iter().zip(cv.iter()).all(|(&p, &c)| {
                    match_pattern_against_binding(
                        pool,
                        decls,
                        p,
                        EnvBinding::with_env(c, ce),
                        subst,
                        depth + 1,
                    )
                })
        }
        (
            semantic_pool::TermData::ErrorResult {
                errors: pe,
                result: pr,
            },
            semantic_pool::TermData::ErrorResult {
                errors: ce_errs,
                result: cr,
            },
        ) => {
            let pv: smallvec::SmallVec<[TermId; 4]> = pe.into_iter().collect();
            let cv: smallvec::SmallVec<[TermId; 4]> = ce_errs.into_iter().collect();
            match_pattern_against_binding(
                pool,
                decls,
                pr,
                EnvBinding::with_env(cr, ce),
                subst,
                depth + 1,
            ) && pv.len() == cv.len()
                && pv.iter().zip(cv.iter()).all(|(&p, &c)| {
                    match_pattern_against_binding(
                        pool,
                        decls,
                        p,
                        EnvBinding::with_env(c, ce),
                        subst,
                        depth + 1,
                    )
                })
        }
        (semantic_pool::TermData::Primitive(p), semantic_pool::TermData::Primitive(c)) => p == c,
        _ => pattern == ct && !term_has_symbolic_binder_shallow(pool, pattern, 0),
    }
}

struct TerminationState {
    /// `(idle_workers, all_done)`
    mu: Mutex<(usize, bool)>,
    cv: Condvar,
    num_threads: usize,
}

impl fmt::Display for Fcu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(fcu (threads {}) (packages {}) (decls {}) (units {}) (summaries {}) (open-instances {}) (live-bodies {}) (dropped-bodies {}) (diagnostics {}))",
            self.num_threads(),
            self.packages.len(),
            self.decls.decl_count(),
            self.units.len(),
            self.summaries.len(),
            self.open_instances.len(),
            self.body_store.live_count(),
            self.body_store.dropped_count(),
            self.diags.sorted_diagnostics().len(),
        )
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Fcu>();
};

#[cfg(test)]
mod pattern_enum_tests {
    use super::*;

    fn mask_var(bit_width: u32, fixed_mask: u128, fixed_value: u128) -> PatternEnumVariantSpec {
        PatternEnumVariantSpec {
            bit_width,
            fixed_mask,
            fixed_value,
            ranges: Vec::new(),
            fields: Vec::new(),
        }
    }

    fn range_var(bit_width: u32, ranges: Vec<(u128, u128)>) -> PatternEnumVariantSpec {
        PatternEnumVariantSpec {
            bit_width,
            fixed_mask: 0,
            fixed_value: 0,
            ranges,
            fields: Vec::new(),
        }
    }

    #[test]
    fn min_ge_matching_mask_exhaustive_8bit() {
        for mask in [0x00u128, 0xFF, 0xF0, 0x0F, 0xAA, 0x55, 0x81, 0x3C] {
            for val_bits in [0x00u128, 0xFF, 0xA0, 0x55, 0x80, 0x14, 0x01] {
                let val = val_bits & mask;
                for lo in 0..=255u128 {
                    let expected = (lo..=255u128).find(|&x| (x & mask) == val);
                    assert_eq!(
                        min_ge_matching_mask(lo, mask, val, 8),
                        expected,
                        "mismatch for lo={lo:#x} mask={mask:#x} val={val:#x}"
                    );
                }
            }
        }
    }

    #[test]
    fn term_id_range_niche_and_exhaustiveness() {
        // enum TermId { a: 1, b: 2, other: 3 .. <u32.MAX> }
        let layout = PatternEnumLayout {
            bit_width: 32,
            is_dst: false,
            variants: vec![
                mask_var(32, u32::MAX as u128, 1),
                mask_var(32, u32::MAX as u128, 2),
                range_var(32, vec![(3, (u32::MAX - 1) as u128)]),
            ],
        };
        assert!(!layout.is_exhaustive());
        assert_eq!(layout.niche_sentinel(), Some(u32::MAX as u128));

        // Exhaustive u32: 0..=u32::MAX
        let full = PatternEnumLayout {
            bit_width: 32,
            is_dst: false,
            variants: vec![
                mask_var(32, u32::MAX as u128, 0),
                range_var(32, vec![(1, u32::MAX as u128)]),
            ],
        };
        assert!(full.is_exhaustive());
        assert_eq!(full.niche_sentinel(), None);
    }

    #[test]
    fn mixed_mask_and_range_overlap_detection() {
        // High nibble 0xA_ (0xA0..=0xAF) vs range [0x90..=0x9F] (disjoint) and [0x90..=0xA0] (overlaps at 0xA0)
        let m = mask_var(8, 0xF0, 0xA0);
        assert!(!m.overlaps_with(&range_var(8, vec![(0x90, 0x9F)]), 8, false));
        assert!(m.overlaps_with(&range_var(8, vec![(0x90, 0xA0)]), 8, false));
        // Odd numbers (mask=1, val=1) vs [4..=4] (disjoint) and [4..=5] (overlaps at 5)
        let odd = mask_var(8, 0x01, 0x01);
        assert!(!odd.overlaps_with(&range_var(8, vec![(4, 4)]), 8, false));
        assert!(odd.overlaps_with(&range_var(8, vec![(4, 5)]), 8, false));
    }

    #[test]
    fn normalize_and_complement_ranges_u128_boundary() {
        let norm = normalize_bit_ranges(vec![(10, 20), (5, 9), (25, 30), (30, 25)], u128::MAX);
        assert_eq!(norm, vec![(5, 20), (25, 30)]);
        let comp = complement_bit_ranges(&norm, u128::MAX);
        assert_eq!(comp, vec![(0, 4), (21, 24), (31, u128::MAX)]);
    }
}
