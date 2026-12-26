//! Target-aware C ABI aggregate classification (`docs/ffi/`, Issue 0042 / 0009, `SND-06-02`).
//!
//! Dispatches foreign C ABI classification by `(target_triple, CallConv)` across:
//! - **System V AMD64** (`x86_64` Unix/ELF/Mach-O, or explicit `CallConv::Sysv64`):
//!   naturally aligned `<= 16`-byte aggregates coerced into 1–2 eightbyte (`INTEGER`/`SSE`)
//!   register values; `> 16`-byte or unaligned aggregates passed via `ptr byval(T)` and
//!   returned via hidden param 0 `ptr sret(T)`.
//! - **ARM64 AAPCS64** (`aarch64`/`arm64`):
//!   Homogeneous Floating-point Aggregates (HFAs) of 1–4 identical float elements (`f16`/
//!   `bf16`/`f32`/`f64`) passed/returned as `[N x F]` in FP/SIMD registers (`s0..s3` /
//!   `d0..d3`); other `<= 16`-byte composites coerced to 1–2 GP integer registers; `> 16`-byte
//!   non-HFA composites passed by hidden pointer in GP register (no `byval`) and returned via
//!   hidden `ptr sret(T)`.
//! - **Microsoft x64** (`x86_64` Windows/MSVC/MinGW, or explicit `CallConv::Win64`):
//!   aggregates of size 1, 2, 4, or 8 bytes coerced to a single GP integer register (`i8`/
//!   `i16`/`i32`/`i64`), even for float fields; all other sizes (3, 5, 6, 7, `> 8` bytes)
//!   passed by hidden pointer in GP register (no `byval`) and returned via hidden `ptr sret(T)`.
//! - **32-bit C ABI** (`i386`/`i686`/`arm`/`wasm32`/`riscv32`, or `CallConv::Stdcall`):
//!   32-bit pointer sizing; aggregates passed via `ptr byval(T)` and returned via `ptr sret(T)`.

use fcu::{DeclFlags, DeclKind, Fcu};
use semantic_pool::{DeclId, PackedMode, Primitive, TermData, TermId};
use smallvec::{SmallVec, smallvec};

use crate::llvm_emit::{
    PhysicalLlvmType, SubstTerm, collect_list_or_tuple_elems, fcu_target_data,
    lower_term_to_physical_type, lower_term_with_subst, physical_type_size_align,
    physical_type_size_align_for_target, resolve_in_env,
};
use crate::unit::CallConv;

/// Resolved C ABI classification rule set derived from `(target_triple, CallConv)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CAbiTarget {
    /// System V AMD64 ABI (`x86_64` Linux/macOS/BSD/ELF or explicit `CallConv::Sysv64`).
    SysVAmd64,
    /// ARM64 AAPCS64 (`aarch64` / `arm64`).
    Aapcs64,
    /// Microsoft x64 ABI (`x86_64` Windows/MSVC/MinGW or explicit `CallConv::Win64`).
    Win64,
    /// 32-bit C ABI (`i386`/`i686`/`arm`/`wasm32`/`riscv32` or `CallConv::Stdcall`).
    Generic32,
}

impl CAbiTarget {
    /// Pointer width in bits for this C ABI target.
    #[inline]
    pub const fn pointer_bits(self) -> u32 {
        match self {
            Self::SysVAmd64 | Self::Aapcs64 | Self::Win64 => 64,
            Self::Generic32 => 32,
        }
    }
}

/// Resolve the active [`CAbiTarget`] from an explicit LLVM target triple (if non-empty),
/// the declaration/callsite [`CallConv`], and fallback target metadata on [`Fcu`].
pub fn resolve_c_abi_target(target_triple: &str, call_conv: CallConv, fcu: &Fcu) -> CAbiTarget {
    match call_conv {
        CallConv::Sysv64 => return CAbiTarget::SysVAmd64,
        CallConv::Win64 => return CAbiTarget::Win64,
        _ => {}
    }

    let triple_lower = target_triple.trim().to_ascii_lowercase();
    let arch_lower = if !triple_lower.is_empty() {
        triple_lower
            .split('-')
            .next()
            .unwrap_or_default()
            .to_string()
    } else {
        fcu.target_arch.trim().to_ascii_lowercase()
    };
    let is_windows = if !triple_lower.is_empty() {
        triple_lower.contains("windows")
            || triple_lower.contains("msvc")
            || triple_lower.contains("mingw")
            || triple_lower.contains("cygwin")
    } else {
        let os = fcu.target_os.trim().to_ascii_lowercase();
        os == "windows" || os.contains("win")
    };

    let is_aarch64 = arch_lower == "aarch64"
        || arch_lower == "arm64"
        || arch_lower.starts_with("aarch64_")
        || arch_lower.starts_with("arm64e");
    let is_x86_64 = arch_lower == "x86_64" || arch_lower == "amd64" || arch_lower == "x86_64h";
    let is_32bit_arch = matches!(
        arch_lower.as_str(),
        "i386" | "i486" | "i586" | "i686" | "x86" | "arm" | "wasm32" | "riscv32"
    ) || arch_lower.starts_with("armv");

    if call_conv == CallConv::Stdcall {
        return if is_x86_64 && is_windows {
            CAbiTarget::Win64
        } else {
            CAbiTarget::Generic32
        };
    }

    if is_aarch64 {
        CAbiTarget::Aapcs64
    } else if is_x86_64 {
        if is_windows {
            CAbiTarget::Win64
        } else {
            CAbiTarget::SysVAmd64
        }
    } else if is_32bit_arch || (triple_lower.is_empty() && fcu.target_pointer_bits <= 32) {
        CAbiTarget::Generic32
    } else {
        CAbiTarget::SysVAmd64
    }
}

/// Lowering strategy for a C ABI parameter or return value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CAbiClass {
    /// Pass/return the lowered LLVM type directly with no coercion or indirection.
    Direct,
    /// Pack/unpack an aggregate into 1 or 2 coerced register types (or an AAPCS64 HFA `[N x F]`),
    /// each paired with its byte offset in the original aggregate (`part_offsets`).
    Coerced {
        parts: SmallVec<[PhysicalLlvmType; 2]>,
        part_offsets: SmallVec<[u64; 2]>,
        size: u64,
        align: u64,
    },
    /// Pass by pointer (with `byval(T)` when `byval` is true) / return via hidden param 0 `ptr sret(T)`.
    Indirect {
        size: u64,
        align: u64,
        /// `true` for SysV AMD64 / 32-bit stack `byval(T)`; `false` for AAPCS64 / Win64
        /// hidden GP-register pointer to a caller-allocated copy.
        byval: bool,
    },
}

/// Compatibility alias preserving existing imports of `SysVClass`.
pub type SysVClass = CAbiClass;

impl CAbiClass {
    /// Return the physical LLVM return type for a C ABI function returning this class,
    /// or `None` when the return uses hidden `sret` (`void` LLVM return type) or `Direct`.
    pub fn coerced_ret_type(&self) -> Option<PhysicalLlvmType> {
        match self {
            Self::Direct => None,
            Self::Coerced { parts, .. } => {
                if parts.len() == 1 {
                    Some(parts[0].clone())
                } else {
                    Some(PhysicalLlvmType::Struct {
                        fields: parts.to_vec(),
                        packed: false,
                    })
                }
            }
            Self::Indirect { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EightbyteClass {
    NoClass,
    Sse,
    Integer,
}

impl EightbyteClass {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::NoClass, x) | (x, Self::NoClass) => x,
            (Self::Integer, _) | (_, Self::Integer) => Self::Integer,
            (Self::Sse, Self::Sse) => Self::Sse,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeafKind {
    Integer,
    Float16,
    BFloat16,
    Float32,
    Float64,
    Vector,
}

impl LeafKind {
    const fn eightbyte_class(self) -> EightbyteClass {
        match self {
            Self::Integer => EightbyteClass::Integer,
            Self::Float16 | Self::BFloat16 | Self::Float32 | Self::Float64 | Self::Vector => {
                EightbyteClass::Sse
            }
        }
    }

    const fn hfa_float_phys(self) -> Option<(PhysicalLlvmType, u64)> {
        match self {
            Self::Float16 => Some((PhysicalLlvmType::Float16, 2)),
            Self::BFloat16 => Some((PhysicalLlvmType::BFloat16, 2)),
            Self::Float32 => Some((PhysicalLlvmType::Float32, 4)),
            Self::Float64 => Some((PhysicalLlvmType::Float64, 8)),
            Self::Integer | Self::Vector => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LeafAtom {
    offset: u64,
    size: u64,
    kind: LeafKind,
}

fn align_up(offset: u64, align: u64) -> u64 {
    let a = align.max(1);
    (offset + a - 1) & !(a - 1)
}

/// Flatten a `PhysicalLlvmType` into leaf scalar atoms with exact C byte offsets for `ptr_bits`.
#[derive(Clone, Copy, Debug)]
struct FlattenInfo {
    size: u64,
    align: u64,
    unaligned: bool,
    truncated: bool,
}

/// Flatten a [`PhysicalLlvmType`] into scalar leaves for register classification.
fn flatten_physical_type(
    ty: &PhysicalLlvmType,
    base_offset: u64,
    ptr_bits: u32,
    out: &mut Vec<LeafAtom>,
) -> FlattenInfo {
    let target = semantic_pool::TargetData::new(ptr_bits)
        .unwrap_or_else(|_| semantic_pool::TargetData::x86_64());
    flatten_physical_type_for_target(ty, base_offset, target, out)
}

fn flatten_physical_type_for_target(
    ty: &PhysicalLlvmType,
    base_offset: u64,
    target: semantic_pool::TargetData,
    out: &mut Vec<LeafAtom>,
) -> FlattenInfo {
    let ptr_bytes = target.pointer_bytes().max(1);
    match ty {
        PhysicalLlvmType::Void | PhysicalLlvmType::Alignment(_) => FlattenInfo {
            size: 0,
            align: 1,
            unaligned: false,
            truncated: false,
        },
        PhysicalLlvmType::Int(bits) => {
            let (bytes, align) = physical_type_size_align_for_target(ty, target);
            if *bits > 64 && bytes == 16 {
                // `i128` / `u128` occupies two `INTEGER` eightbytes on 64-bit targets.
                out.push(LeafAtom {
                    offset: base_offset,
                    size: 8,
                    kind: LeafKind::Integer,
                });
                out.push(LeafAtom {
                    offset: base_offset + 8,
                    size: 8,
                    kind: LeafKind::Integer,
                });
                FlattenInfo {
                    size: 16,
                    align,
                    unaligned: base_offset % align != 0,
                    truncated: false,
                }
            } else {
                out.push(LeafAtom {
                    offset: base_offset,
                    size: bytes,
                    kind: LeafKind::Integer,
                });
                FlattenInfo {
                    size: bytes,
                    align,
                    unaligned: base_offset % align != 0,
                    truncated: false,
                }
            }
        }
        PhysicalLlvmType::Ptr | PhysicalLlvmType::FnPtr => {
            out.push(LeafAtom {
                offset: base_offset,
                size: ptr_bytes,
                kind: LeafKind::Integer,
            });
            FlattenInfo {
                size: ptr_bytes,
                align: ptr_bytes,
                unaligned: base_offset % ptr_bytes != 0,
                truncated: false,
            }
        }
        PhysicalLlvmType::Float16 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 2,
                kind: LeafKind::Float16,
            });
            FlattenInfo {
                size: 2,
                align: 2,
                unaligned: base_offset % 2 != 0,
                truncated: false,
            }
        }
        PhysicalLlvmType::BFloat16 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 2,
                kind: LeafKind::BFloat16,
            });
            FlattenInfo {
                size: 2,
                align: 2,
                unaligned: base_offset % 2 != 0,
                truncated: false,
            }
        }
        PhysicalLlvmType::Float32 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 4,
                kind: LeafKind::Float32,
            });
            FlattenInfo {
                size: 4,
                align: 4,
                unaligned: base_offset % 4 != 0,
                truncated: false,
            }
        }
        PhysicalLlvmType::Float64 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 8,
                kind: LeafKind::Float64,
            });
            let align = target.f64_align();
            FlattenInfo {
                size: 8,
                align,
                unaligned: base_offset % align != 0,
                truncated: false,
            }
        }
        PhysicalLlvmType::Array { elem, len } => {
            let (elem_sz, elem_al) = physical_type_size_align_for_target(elem, target);
            let elem_stride = align_up(elem_sz, elem_al);
            let align = elem_al.max(1);
            let total_size = elem_stride.saturating_mul(*len);
            let mut unaligned = false;
            let mut truncated = false;
            if *len == 0 || elem_sz == 0 {
                // Zero-sized arrays contribute no scalar leaves and are not truncated.
            } else if *len <= 32 {
                for i in 0..*len {
                    let info = flatten_physical_type_for_target(
                        elem,
                        base_offset + i * elem_stride,
                        target,
                        out,
                    );
                    unaligned |= info.unaligned;
                    truncated |= info.truncated;
                }
            } else {
                unaligned = base_offset % align != 0;
                truncated = true;
            }
            FlattenInfo {
                size: total_size,
                align,
                unaligned,
                truncated,
            }
        }
        PhysicalLlvmType::Vector { elem, len } => {
            let (elem_sz, elem_al) = physical_type_size_align_for_target(elem, target);
            let total = elem_sz.saturating_mul(*len as u64);
            let align = if total == 0 {
                elem_al.max(1)
            } else {
                total
                    .checked_next_power_of_two()
                    .unwrap_or(64)
                    .clamp(elem_al.max(1), 64)
            };
            let size = align_up(total, align);
            let truncated = if total == 0 {
                false
            } else if total <= 16 {
                let n8 = total.div_ceil(8);
                for i in 0..n8 {
                    out.push(LeafAtom {
                        offset: base_offset + i * 8,
                        size: 8.min(total - i * 8),
                        kind: LeafKind::Vector,
                    });
                }
                false
            } else {
                true
            };
            FlattenInfo {
                size,
                align,
                unaligned: base_offset % align != 0,
                truncated,
            }
        }
        PhysicalLlvmType::Struct { fields, packed } => {
            let mut offset = 0u64;
            let mut max_align = 1u64;
            let mut unaligned = false;
            let mut truncated = false;
            for f in fields {
                if let PhysicalLlvmType::Alignment(a) = f {
                    if !*packed {
                        offset = align_up(offset, *a as u64);
                        max_align = max_align.max(*a as u64);
                    }
                    continue;
                }
                let (fsz, fal) = physical_type_size_align_for_target(f, target);
                if !*packed {
                    offset = align_up(offset, fal);
                    max_align = max_align.max(fal);
                }
                let info = flatten_physical_type_for_target(f, base_offset + offset, target, out);
                unaligned |= info.unaligned;
                truncated |= info.truncated;
                offset += fsz;
            }
            let total_size = if *packed {
                offset
            } else {
                align_up(offset, max_align)
            };
            let total_align = if *packed { 1 } else { max_align };
            FlattenInfo {
                size: total_size,
                align: total_align,
                unaligned,
                truncated,
            }
        }
    }
}

/// Detect an AAPCS64 Homogeneous Floating-point Aggregate (HFA): 1..=4 contiguous naturally
/// aligned leaves of the exact same floating-point fundamental type (`f16`/`bf16`/`f32`/`f64`).
fn detect_aapcs64_hfa(
    leaves: &[LeafAtom],
    total_size: u64,
    unaligned: bool,
) -> Option<(PhysicalLlvmType, u64)> {
    if unaligned || leaves.is_empty() || leaves.len() > 4 {
        return None;
    }
    let first_kind = leaves[0].kind;
    let (elem_phys, elem_size) = first_kind.hfa_float_phys()?;
    let count = leaves.len() as u64;
    if total_size != count * elem_size {
        return None;
    }
    for (idx, leaf) in leaves.iter().enumerate() {
        if leaf.kind != first_kind
            || leaf.size != elem_size
            || leaf.offset != (idx as u64) * elem_size
        {
            return None;
        }
    }
    Some((elem_phys, count))
}

/// Alternatives share offset zero. Each nonempty member must independently
/// form an HFA with the same base type. Only the largest count contributes
/// to the enclosing aggregate. Never invent elements for tail padding.
pub(crate) fn union_hfa_view(
    members: &[PhysicalLlvmType],
    storage: &PhysicalLlvmType,
) -> Option<PhysicalLlvmType> {
    let mut base = None;
    let mut count = 0;
    let mut leaves = Vec::new();
    for member in members {
        leaves.clear();
        let info = flatten_physical_type(member, 0, 64, &mut leaves);
        if info.truncated {
            return None;
        }
        let (elem, len) = detect_aapcs64_hfa(&leaves, info.size, info.unaligned)?;
        if base.get_or_insert(elem.clone()) != &elem {
            return None;
        }
        count = count.max(len);
    }
    let array = PhysicalLlvmType::Array {
        elem: Box::new(base?),
        len: count,
    };
    let (size, align) = physical_type_size_align(storage, 64);
    let (bytes, natural) = physical_type_size_align(&array, 64);
    if size != bytes {
        return None;
    }
    // Keep the original field offsets and stride when this union is nested.
    Some(if align == natural {
        array
    } else {
        PhysicalLlvmType::Struct {
            fields: vec![
                PhysicalLlvmType::Struct {
                    fields: vec![array],
                    packed: true,
                },
                PhysicalLlvmType::Alignment(align as u32),
            ],
            packed: false,
        }
    })
}

/// Classify a lowered physical aggregate type under a resolved [`CAbiTarget`].
pub fn classify_physical_aggregate(
    phys: &PhysicalLlvmType,
    target: CAbiTarget,
    single_field_nominal: bool,
) -> CAbiClass {
    let ptr_bits = target.pointer_bits();
    let mut leaves = Vec::new();
    let info = flatten_physical_type(phys, 0, ptr_bits, &mut leaves);
    classify_leaves_aggregate(
        &leaves,
        info.size,
        info.align,
        info.unaligned,
        info.truncated,
        target,
        single_field_nominal,
    )
}

fn classify_leaves_aggregate(
    leaves: &[LeafAtom],
    total_size: u64,
    total_align: u64,
    unaligned: bool,
    truncated: bool,
    target: CAbiTarget,
    single_field_nominal: bool,
) -> CAbiClass {
    if total_size == 0 || (leaves.is_empty() && !truncated) {
        return CAbiClass::Direct;
    }

    // Oversized arrays (`len > 32` non-empty elements) and oversized SIMD vectors (`> 16B`)
    // truncate leaf flattening; they always exceed register-passing limits across all C ABI
    // targets and MUST pass/return indirectly rather than falling into `Direct`.
    if truncated {
        return CAbiClass::Indirect {
            size: total_size,
            align: total_align.max(1),
            byval: matches!(target, CAbiTarget::SysVAmd64 | CAbiTarget::Generic32),
        };
    }

    match target {
        CAbiTarget::SysVAmd64 => {
            // Single-scalar transparent wrapper (`struct Handle { raw: *u8 }`) with no added
            // padding keeps direct ABI.
            if leaves.len() == 1
                && total_size <= 8
                && total_size == leaves[0].size
                && !unaligned
                && single_field_nominal
            {
                return CAbiClass::Direct;
            }

            // System V AMD64 §3.2.3: aggregates > 16 bytes or containing unaligned fields -> MEMORY.
            if total_size > 16 || unaligned {
                return CAbiClass::Indirect {
                    size: total_size,
                    align: total_align.max(1),
                    byval: true,
                };
            }

            // Classify into 1 or 2 eightbytes (`[0..8)` and `[8..16)`).
            let num_eb = if total_size > 8 { 2usize } else { 1usize };
            let mut eb_classes = [EightbyteClass::NoClass; 2];
            let mut eb_end = [0u64; 2];
            for leaf in leaves {
                let start_eb = (leaf.offset / 8) as usize;
                let end_eb = ((leaf.offset + leaf.size.saturating_sub(1)) / 8) as usize;
                let eb_class = leaf.kind.eightbyte_class();
                for eb in start_eb..=end_eb.min(1) {
                    eb_classes[eb] = eb_classes[eb].merge(eb_class);
                    let eb_base = (eb as u64) * 8;
                    let leaf_end_in_eb = (leaf.offset + leaf.size)
                        .min(eb_base + 8)
                        .saturating_sub(eb_base);
                    eb_end[eb] = eb_end[eb].max(leaf_end_in_eb);
                }
            }

            let mut parts: SmallVec<[PhysicalLlvmType; 2]> = SmallVec::new();
            let mut part_offsets: SmallVec<[u64; 2]> = SmallVec::new();
            for eb in 0..num_eb {
                let rem = (total_size - (eb as u64) * 8).min(8);
                let part_ty = match eb_classes[eb] {
                    // System V AMD64 §3.2.3: `NO_CLASS` eightbytes consume 0 registers/return slots.
                    EightbyteClass::NoClass => continue,
                    EightbyteClass::Sse => {
                        let live_bytes = if eb_end[eb] > 0 { eb_end[eb] } else { rem };
                        if live_bytes <= 4 {
                            PhysicalLlvmType::Float32
                        } else {
                            PhysicalLlvmType::Float64
                        }
                    }
                    EightbyteClass::Integer => {
                        let live_bytes = if eb_end[eb] > 0 { eb_end[eb] } else { rem };
                        PhysicalLlvmType::Int((live_bytes * 8) as u32)
                    }
                };
                parts.push(part_ty);
                part_offsets.push((eb as u64) * 8);
            }
            if parts.is_empty() {
                return CAbiClass::Direct;
            }

            CAbiClass::Coerced {
                parts,
                part_offsets,
                size: total_size,
                align: total_align.max(1),
            }
        }
        CAbiTarget::Aapcs64 => {
            // AAPCS64 §5.4.2 B.2: Homogeneous Floating-point Aggregate (1..=4 floats, up to 32B).
            if let Some((elem_phys, count)) = detect_aapcs64_hfa(leaves, total_size, unaligned) {
                if count == 1 && single_field_nominal {
                    return CAbiClass::Direct;
                }
                return CAbiClass::Coerced {
                    parts: smallvec![PhysicalLlvmType::Array {
                        elem: Box::new(elem_phys),
                        len: count,
                    }],
                    part_offsets: smallvec![0],
                    size: total_size,
                    align: total_align.max(1),
                };
            }

            // Single-scalar transparent wrapper passes directly.
            if leaves.len() == 1
                && total_size <= 8
                && total_size == leaves[0].size
                && !unaligned
                && single_field_nominal
            {
                return CAbiClass::Direct;
            }

            // AAPCS64 §5.4.2 B.3: Non-HFA composite > 16 bytes -> caller-allocated copy passed
            // via hidden GP pointer (`x0..x7`, no `byval`), returned via `sret` (`x8`).
            if total_size > 16 {
                return CAbiClass::Indirect {
                    size: total_size,
                    align: total_align.max(1),
                    byval: false,
                };
            }

            // AAPCS64 C.11–C.14: keep both words in one LLVM operand.
            // Splitting them permits x7 and the stack to share an argument.
            // i128 also conveys the even-register constraint for 16-byte alignment.
            let carrier = if total_size <= 8 {
                PhysicalLlvmType::Int((total_size.next_power_of_two() * 8) as u32)
            } else if total_align >= 16 {
                PhysicalLlvmType::Int(128)
            } else {
                PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Int(64)),
                    len: 2,
                }
            };
            CAbiClass::Coerced {
                parts: smallvec![carrier],
                part_offsets: smallvec![0],
                size: total_size,
                align: total_align.max(1),
            }
        }
        CAbiTarget::Win64 => {
            // Win64 x64: single-scalar non-float wrapper keeps direct GP-register passing;
            // float-containing structs MUST coerce to integer GP registers (never XMM!).
            if leaves.len() == 1
                && matches!(total_size, 1 | 2 | 4 | 8)
                && total_size == leaves[0].size
                && !unaligned
                && single_field_nominal
                && leaves[0].kind == LeafKind::Integer
            {
                return CAbiClass::Direct;
            }

            // Win64 x64: aggregates of size 1, 2, 4, or 8 bytes pass/return in a GP register.
            if matches!(total_size, 1 | 2 | 4 | 8) {
                return CAbiClass::Coerced {
                    parts: smallvec![PhysicalLlvmType::Int((total_size * 8) as u32)],
                    part_offsets: smallvec![0],
                    size: total_size,
                    align: total_align.max(1),
                };
            }

            // Win64 x64: all other sizes (3, 5, 6, 7, or > 8 bytes) pass by hidden GP pointer
            // (`rcx`/`rdx`/`r8`/`r9`, no `byval`) and return via hidden `sret` (`rcx`).
            CAbiClass::Indirect {
                size: total_size,
                align: total_align.max(1),
                byval: false,
            }
        }
        CAbiTarget::Generic32 => {
            // System V i386 / 32-bit C ABI: all non-empty aggregate structs pass via `byval`
            // and return via hidden `sret` pointer (including single-field `<= 4B` structs).
            CAbiClass::Indirect {
                size: total_size,
                align: total_align.max(1),
                byval: true,
            }
        }
    }
}

/// Returns `true` if `decl` is an aggregate nominal annotated with `^attrs.abi(.c)`.
pub fn is_c_abi_nominal_struct(fcu: &Fcu, decl: DeclId) -> bool {
    let Some(meta) = fcu.decls.meta(decl) else {
        return false;
    };
    if !meta.flags.contains(DeclFlags::C_ABI) {
        return false;
    }
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return false;
    };
    hdr.packed_mode != PackedMode::Bit as u8
        && matches!(
            hdr.kind,
            DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Union | DeclKind::Newtype
        )
}

/// Recursively flatten a semantic [`TermId`] into C ABI scalar leaves, preserving field types
/// across arbitrarily nested `struct`, `union`, `newtype`, tuple, record, and fixed-array types
/// (rather than letting `union` storage erasure turn float unions into `INTEGER`).
#[allow(clippy::too_many_arguments)]
fn flatten_term_for_c_abi(
    fcu: &Fcu,
    raw_term: TermId,
    subst: &[SubstTerm],
    base_offset: u64,
    ptr_bits: u32,
    out: &mut Vec<LeafAtom>,
    contains_union: &mut bool,
    depth: u32,
) -> FlattenInfo {
    let target = fcu_target_data(fcu);
    if depth > 24 {
        let phys = lower_term_with_subst(fcu, raw_term, subst, depth);
        return flatten_physical_type_for_target(&phys, base_offset, target, out);
    }
    let resolved = resolve_in_env(fcu, raw_term, subst);
    let term = resolved.term;
    let cur_env = &resolved.env;
    match fcu.pool.view(term) {
        TermData::Lift(inner)
        | TermData::DeferredErrorResult { result: inner, .. }
        | TermData::Computation { result: inner, .. } => flatten_term_for_c_abi(
            fcu,
            inner,
            cur_env,
            base_offset,
            ptr_bits,
            out,
            contains_union,
            depth + 1,
        ),
        TermData::ErrorResult { errors, result } if errors.is_empty() => flatten_term_for_c_abi(
            fcu,
            result,
            cur_env,
            base_offset,
            ptr_bits,
            out,
            contains_union,
            depth + 1,
        ),
        TermData::Nominal { decl, args } => {
            let resolved_args: Vec<SubstTerm> = args
                .into_iter()
                .map(|a| resolve_in_env(fcu, a, cur_env))
                .collect();
            let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
                let phys = lower_term_with_subst(fcu, term, cur_env, depth);
                return flatten_physical_type_for_target(&phys, base_offset, target, out);
            };
            match hdr.kind {
                DeclKind::Struct | DeclKind::SyntheticStruct
                    if hdr.packed_mode != PackedMode::Bit as u8 =>
                {
                    let packed = hdr.packed_mode != 0;
                    let words = fcu.pool.extra_slice(hdr.fields);
                    let mut offset = 0u64;
                    let mut max_align = if !packed && hdr.align_override > 1 {
                        u64::from(hdr.align_override)
                    } else {
                        1
                    };
                    let mut unaligned = false;
                    let mut truncated = false;
                    for (fi, w) in words.chunks_exact(2).enumerate() {
                        let fty = TermId(w[1]);
                        let fphys = lower_term_with_subst(fcu, fty, &resolved_args, depth + 1);
                        let (fsz, natural_fal) =
                            physical_type_size_align_for_target(&fphys, target);
                        let fal = if packed {
                            natural_fal
                        } else {
                            natural_fal.max(
                                fcu.decls
                                    .field_alignment(&fcu.pool, decl, fi as u32)
                                    .unwrap_or(1),
                            )
                        };
                        if !packed {
                            offset = align_up(offset, fal);
                            max_align = max_align.max(fal);
                        }
                        let info = flatten_term_for_c_abi(
                            fcu,
                            fty,
                            &resolved_args,
                            base_offset + offset,
                            ptr_bits,
                            out,
                            contains_union,
                            depth + 1,
                        );
                        unaligned |= info.unaligned;
                        truncated |= info.truncated;
                        offset += fsz;
                    }
                    let total_size = if packed {
                        offset
                    } else {
                        align_up(offset, max_align)
                    };
                    let total_align = if packed { 1 } else { max_align };
                    unaligned |= base_offset % total_align != 0;
                    FlattenInfo {
                        size: total_size,
                        align: total_align,
                        unaligned,
                        truncated,
                    }
                }
                DeclKind::Union => {
                    *contains_union = true;
                    let words = fcu.pool.extra_slice(hdr.fields);
                    let mut max_bytes = 0u64;
                    let mut max_align = u64::from(hdr.align_override).max(1);
                    let mut unaligned = false;
                    let mut truncated = false;
                    for (fi, w) in words.chunks_exact(2).enumerate() {
                        let fty = TermId(w[1]);
                        let info = flatten_term_for_c_abi(
                            fcu,
                            fty,
                            &resolved_args,
                            base_offset,
                            ptr_bits,
                            out,
                            contains_union,
                            depth + 1,
                        );
                        max_bytes = max_bytes.max(info.size);
                        let fal = info.align.max(
                            fcu.decls
                                .field_alignment(&fcu.pool, decl, fi as u32)
                                .unwrap_or(1),
                        );
                        max_align = max_align.max(fal);
                        unaligned |= info.unaligned;
                        truncated |= info.truncated;
                    }
                    let total_size = align_up(max_bytes, max_align);
                    unaligned |= base_offset % max_align != 0;
                    FlattenInfo {
                        size: total_size,
                        align: max_align,
                        unaligned,
                        truncated,
                    }
                }
                DeclKind::Newtype => {
                    let words = fcu.pool.extra_slice(hdr.fields);
                    let mut info = if let Some(w) = words.chunks_exact(2).next() {
                        flatten_term_for_c_abi(
                            fcu,
                            TermId(w[1]),
                            &resolved_args,
                            base_offset,
                            ptr_bits,
                            out,
                            contains_union,
                            depth + 1,
                        )
                    } else {
                        FlattenInfo {
                            size: 0,
                            align: 1,
                            unaligned: false,
                            truncated: false,
                        }
                    };
                    if hdr.align_override > 1 && u64::from(hdr.align_override) > info.align {
                        info.align = u64::from(hdr.align_override);
                        info.size = align_up(info.size, info.align);
                    }
                    info
                }
                _ => {
                    let phys = lower_term_with_subst(fcu, term, cur_env, depth);
                    flatten_physical_type_for_target(&phys, base_offset, target, out)
                }
            }
        }
        TermData::Tuple(elems) => {
            let mut offset = 0u64;
            let mut max_align = 1u64;
            let mut unaligned = false;
            let mut truncated = false;
            for elem in elems {
                let fphys = lower_term_with_subst(fcu, elem, cur_env, depth + 1);
                let (fsz, fal) = physical_type_size_align_for_target(&fphys, target);
                offset = align_up(offset, fal);
                max_align = max_align.max(fal);
                let info = flatten_term_for_c_abi(
                    fcu,
                    elem,
                    cur_env,
                    base_offset + offset,
                    ptr_bits,
                    out,
                    contains_union,
                    depth + 1,
                );
                unaligned |= info.unaligned;
                truncated |= info.truncated;
                offset += fsz;
            }
            FlattenInfo {
                size: align_up(offset, max_align),
                align: max_align,
                unaligned: unaligned || base_offset % max_align != 0,
                truncated,
            }
        }
        TermData::Record(fields) => {
            let mut offset = 0u64;
            let mut max_align = 1u64;
            let mut unaligned = false;
            let mut truncated = false;
            for (_, fty) in fields {
                let fphys = lower_term_with_subst(fcu, fty, cur_env, depth + 1);
                let (fsz, fal) = physical_type_size_align_for_target(&fphys, target);
                offset = align_up(offset, fal);
                max_align = max_align.max(fal);
                let info = flatten_term_for_c_abi(
                    fcu,
                    fty,
                    cur_env,
                    base_offset + offset,
                    ptr_bits,
                    out,
                    contains_union,
                    depth + 1,
                );
                unaligned |= info.unaligned;
                truncated |= info.truncated;
                offset += fsz;
            }
            FlattenInfo {
                size: align_up(offset, max_align),
                align: max_align,
                unaligned: unaligned || base_offset % max_align != 0,
                truncated,
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let resolved_args: Vec<SubstTerm> = args
                .into_iter()
                .map(|a| resolve_in_env(fcu, a, cur_env))
                .collect();
            match crate::lower::classify_builtin_nf_head(fcu, head) {
                Some(crate::lower::BuiltinNfLayoutKind::Array) => {
                    let len = resolved_args
                        .get(1)
                        .and_then(|st| match fcu.pool.view(st.term) {
                            TermData::ValInt(bi) => bi.to_u64(),
                            _ => None,
                        })
                        .unwrap_or(0);
                    let Some(elem_st) = resolved_args.first() else {
                        let phys = lower_term_with_subst(fcu, term, cur_env, depth);
                        return flatten_physical_type_for_target(&phys, base_offset, target, out);
                    };
                    let elem_phys =
                        lower_term_with_subst(fcu, elem_st.term, &elem_st.env, depth + 1);
                    let (elem_sz, elem_al) =
                        physical_type_size_align_for_target(&elem_phys, target);
                    let elem_stride = align_up(elem_sz, elem_al);
                    let align = elem_al.max(1);
                    let total_size = elem_stride.saturating_mul(len);
                    let mut unaligned = false;
                    let mut truncated = false;
                    if len == 0 || elem_sz == 0 {
                        // Zero-sized arrays contribute no scalar leaves and are not truncated.
                    } else if len <= 32 {
                        for i in 0..len {
                            let info = flatten_term_for_c_abi(
                                fcu,
                                elem_st.term,
                                &elem_st.env,
                                base_offset + i * elem_stride,
                                ptr_bits,
                                out,
                                contains_union,
                                depth + 1,
                            );
                            unaligned |= info.unaligned;
                            truncated |= info.truncated;
                        }
                    } else {
                        unaligned = base_offset % align != 0;
                        truncated = true;
                    }
                    FlattenInfo {
                        size: total_size,
                        align,
                        unaligned,
                        truncated,
                    }
                }
                Some(
                    crate::lower::BuiltinNfLayoutKind::MaybeUninitStorage
                    | crate::lower::BuiltinNfLayoutKind::ManuallyDropStorage,
                ) => {
                    if let Some(inner_st) = resolved_args.first() {
                        flatten_term_for_c_abi(
                            fcu,
                            inner_st.term,
                            &inner_st.env,
                            base_offset,
                            ptr_bits,
                            out,
                            contains_union,
                            depth + 1,
                        )
                    } else {
                        FlattenInfo {
                            size: 0,
                            align: 1,
                            unaligned: false,
                            truncated: false,
                        }
                    }
                }
                Some(crate::lower::BuiltinNfLayoutKind::Tuple) => {
                    let mut elems: Vec<SubstTerm> = Vec::new();
                    if resolved_args.len() == 1 {
                        let arg0 = &resolved_args[0];
                        match fcu.pool.view(arg0.term) {
                            TermData::ValListConcat { .. }
                            | TermData::ValTuple(_)
                            | TermData::Tuple(_)
                            | TermData::ValNominal { .. } => {
                                collect_list_or_tuple_elems(
                                    fcu, arg0.term, &arg0.env, &mut elems, 0,
                                );
                            }
                            _ if arg0.term != TermId::ANY_TYPE => elems.push(arg0.clone()),
                            _ => {}
                        }
                    } else {
                        for arg in &resolved_args {
                            match fcu.pool.view(arg.term) {
                                TermData::ValListConcat { .. } | TermData::ValNominal { .. } => {
                                    collect_list_or_tuple_elems(
                                        fcu, arg.term, &arg.env, &mut elems, 0,
                                    );
                                }
                                _ if arg.term != TermId::ANY_TYPE => elems.push(arg.clone()),
                                _ => {}
                            }
                        }
                    }
                    let mut offset = 0u64;
                    let mut max_align = 1u64;
                    let mut unaligned = false;
                    let mut truncated = false;
                    for st in elems {
                        let fphys = lower_term_with_subst(fcu, st.term, &st.env, depth + 1);
                        let (fsz, fal) = physical_type_size_align_for_target(&fphys, target);
                        offset = align_up(offset, fal);
                        max_align = max_align.max(fal);
                        let info = flatten_term_for_c_abi(
                            fcu,
                            st.term,
                            &st.env,
                            base_offset + offset,
                            ptr_bits,
                            out,
                            contains_union,
                            depth + 1,
                        );
                        unaligned |= info.unaligned;
                        truncated |= info.truncated;
                        offset += fsz;
                    }
                    FlattenInfo {
                        size: align_up(offset, max_align),
                        align: max_align,
                        unaligned: unaligned || base_offset % max_align != 0,
                        truncated,
                    }
                }
                _ => {
                    let phys = lower_term_with_subst(fcu, term, cur_env, depth);
                    flatten_physical_type_for_target(&phys, base_offset, target, out)
                }
            }
        }
        _ => {
            let phys = lower_term_with_subst(fcu, term, cur_env, depth);
            flatten_physical_type_for_target(&phys, base_offset, target, out)
        }
    }
}

/// Classify a Flurry type for C ABI parameter/return passing under a resolved [`CAbiTarget`].
pub fn classify_c_abi_type(fcu: &Fcu, raw_ty: TermId, target: CAbiTarget) -> CAbiClass {
    let ty = match fcu.pool.view(raw_ty) {
        TermData::ErrorResult { errors, result } if errors.is_empty() => result,
        TermData::Computation { effects, result } if effects.is_empty() => result,
        _ => raw_ty,
    };

    // Only nominal struct/union/newtype aggregates require C ABI aggregate classification;
    // primitives, pointers, C fn pointers, and nullable-pointer optionals pass directly.
    let TermData::Nominal { decl, .. } = fcu.pool.view(ty) else {
        return CAbiClass::Direct;
    };
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return CAbiClass::Direct;
    };
    if !matches!(
        hdr.kind,
        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype | DeclKind::Union
    ) {
        return CAbiClass::Direct;
    }
    if target == CAbiTarget::Aapcs64 {
        let view = crate::llvm_emit::aapcs64_classification_layout(fcu, ty);
        // Direct exposes the actual storage type. A wrapper around a float
        // union must still coerce the integer payload into FP registers.
        let transparent = hdr.kind != DeclKind::Union
            && fcu.pool.extra_slice(hdr.fields).len() == 2
            && view == lower_term_to_physical_type(fcu, ty);
        return classify_physical_aggregate(&view, target, transparent);
    }

    let ptr_bits = target.pointer_bits();
    let mut leaves = Vec::new();
    let mut contains_union = false;
    let info = flatten_term_for_c_abi(
        fcu,
        ty,
        &[],
        0,
        ptr_bits,
        &mut leaves,
        &mut contains_union,
        0,
    );
    // Direct exposes the raw storage type (which lowers `union` fields to `[N x i64]`).
    // Any wrapper containing a union must coerce so float unions pass/return in SSE registers.
    let transparent = hdr.kind != DeclKind::Union
        && !contains_union
        && fcu.pool.extra_slice(hdr.fields).len() == 2;
    classify_leaves_aggregate(
        &leaves,
        info.size,
        info.align,
        info.unaligned,
        info.truncated,
        target,
        transparent,
    )
}

/// Classify a Flurry type by dispatching on `(target_triple, call_conv)` (`SND-06-02`).
pub fn classify_c_abi_type_for_target(
    fcu: &Fcu,
    target_triple: &str,
    call_conv: CallConv,
    raw_ty: TermId,
) -> CAbiClass {
    let target = resolve_c_abi_target(target_triple, call_conv, fcu);
    classify_c_abi_type(fcu, raw_ty, target)
}

/// Classify a Flurry type specifically for System V AMD64 C ABI parameter/return passing.
pub fn classify_sysv_amd64_type(fcu: &Fcu, raw_ty: TermId) -> CAbiClass {
    classify_c_abi_type(fcu, raw_ty, CAbiTarget::SysVAmd64)
}

fn phys_scalar_reg_cost(phys: &PhysicalLlvmType, target: CAbiTarget) -> (usize, usize) {
    match phys {
        PhysicalLlvmType::Void | PhysicalLlvmType::Alignment(_) => (0, 0),
        PhysicalLlvmType::Float16
        | PhysicalLlvmType::BFloat16
        | PhysicalLlvmType::Float32
        | PhysicalLlvmType::Float64
        | PhysicalLlvmType::Vector { .. } => (0, 1),
        PhysicalLlvmType::Int(bits) => {
            if *bits > 64 {
                (2, 0)
            } else {
                (1, 0)
            }
        }
        PhysicalLlvmType::Ptr | PhysicalLlvmType::FnPtr => (1, 0),
        PhysicalLlvmType::Array { elem, len } => {
            let (g, s) = phys_scalar_reg_cost(elem, target);
            (g * (*len as usize), s * (*len as usize))
        }
        PhysicalLlvmType::Struct { .. } => {
            let mut leaves = Vec::new();
            let info = flatten_physical_type(phys, 0, target.pointer_bits(), &mut leaves);
            if info.size == 0 {
                return (0, 0);
            }
            if leaves.len() == 1 {
                let leaf = leaves[0];
                return match leaf.kind.eightbyte_class() {
                    EightbyteClass::Sse => (0, 1),
                    EightbyteClass::Integer | EightbyteClass::NoClass => {
                        if leaf.size > 8 {
                            (2, 0)
                        } else {
                            (1, 0)
                        }
                    }
                };
            }
            (info.size.div_ceil(8) as usize, 0)
        }
    }
}

fn coerced_parts_reg_cost(parts: &[PhysicalLlvmType], target: CAbiTarget) -> (usize, usize) {
    let mut gp = 0usize;
    let mut fp = 0usize;
    for part in parts {
        let (pg, pf) = phys_scalar_reg_cost(part, target);
        gp += pg;
        fp += pf;
    }
    (gp, fp)
}

/// Apply stateful target register-budget spilling across a full C ABI parameter list
/// SysV splits aggregates into scalar operands and needs explicit spill decisions.
pub fn classify_physical_signature(
    target: CAbiTarget,
    ret_class: CAbiClass,
    param_inputs: &[(PhysicalLlvmType, CAbiClass)],
) -> (CAbiClass, Vec<CAbiClass>) {
    let mut out = Vec::with_capacity(param_inputs.len());
    match target {
        CAbiTarget::SysVAmd64 => {
            let mut gp_rem: usize = if matches!(ret_class, CAbiClass::Indirect { .. }) {
                5
            } else {
                6
            };
            let mut sse_rem: usize = 8;
            for (phys, base_cls) in param_inputs {
                match base_cls {
                    CAbiClass::Direct => {
                        let (need_gp, need_sse) = phys_scalar_reg_cost(phys, target);
                        if need_gp <= gp_rem && need_sse <= sse_rem {
                            gp_rem -= need_gp;
                            sse_rem -= need_sse;
                        }
                        out.push(CAbiClass::Direct);
                    }
                    CAbiClass::Coerced {
                        parts, size, align, ..
                    } => {
                        let (need_gp, need_sse) = coerced_parts_reg_cost(parts, target);
                        if need_gp <= gp_rem && need_sse <= sse_rem {
                            gp_rem -= need_gp;
                            sse_rem -= need_sse;
                            out.push(base_cls.clone());
                        } else {
                            // System V AMD64 §3.2.3: insufficient registers for any eightbyte ->
                            // spill the ENTIRE aggregate to stack (`byval`) without consuming any
                            // remaining GP or SSE registers.
                            out.push(CAbiClass::Indirect {
                                size: *size,
                                align: *align,
                                byval: true,
                            });
                        }
                    }
                    CAbiClass::Indirect { byval, .. } => {
                        if !byval {
                            gp_rem = gp_rem.saturating_sub(1);
                        }
                        out.push(base_cls.clone());
                    }
                }
            }
        }
        // AAPCS64 carriers are single operands, including HFAs. LLVM
        // allocates or spills each one atomically and advances the correct
        // register bank. A byval rewrite would leave x7 available after a
        // two-word argument failed to fit in the last GP register.
        CAbiTarget::Aapcs64 | CAbiTarget::Win64 | CAbiTarget::Generic32 => {
            for (_, base_cls) in param_inputs {
                out.push(base_cls.clone());
            }
        }
    }
    (ret_class, out)
}

fn is_void_c_abi_term(fcu: &Fcu, raw_ty: TermId) -> bool {
    match fcu.pool.view(raw_ty) {
        TermData::Primitive(Primitive::Void | Primitive::Unit | Primitive::Never) => true,
        TermData::ErrorResult { errors, result } if errors.is_empty() => {
            is_void_c_abi_term(fcu, result)
        }
        TermData::DeferredErrorResult { result, .. } | TermData::Computation { result, .. } => {
            is_void_c_abi_term(fcu, result)
        }
        _ => false,
    }
}

/// Aggregates larger than this threshold (in bytes) are passed and returned indirectly
/// via pointer / `sret` under `CallConv::FlurryFast` so LLVM never scalarizes multi-kilobyte
/// arrays or structs into thousands of byte-by-byte loads, stores, and stack spills.
pub const FLURRY_FAST_INDIRECT_THRESHOLD_BYTES: u64 = 64;

/// Classify a lowered physical type for `CallConv::FlurryFast` parameter/return passing.
pub fn classify_flurry_fast_physical(fcu: &Fcu, phys: &PhysicalLlvmType) -> CAbiClass {
    if !matches!(
        phys,
        PhysicalLlvmType::Struct { .. } | PhysicalLlvmType::Array { .. }
    ) {
        return CAbiClass::Direct;
    }
    let (size, align) = physical_type_size_align_for_target(phys, fcu_target_data(fcu));
    if size > FLURRY_FAST_INDIRECT_THRESHOLD_BYTES {
        CAbiClass::Indirect {
            size,
            align: align.max(1),
            byval: false,
        }
    } else {
        CAbiClass::Direct
    }
}

/// Classify a Flurry `TermId` for `CallConv::FlurryFast` parameter/return passing.
pub fn classify_flurry_fast_type(fcu: &Fcu, raw_ty: TermId) -> CAbiClass {
    if is_void_c_abi_term(fcu, raw_ty) {
        return CAbiClass::Direct;
    }
    let phys = lower_term_to_physical_type(fcu, raw_ty);
    classify_flurry_fast_physical(fcu, &phys)
}

/// Statefully classify an entire function signature `(ret_class, param_classes)` under
/// `(target_triple, call_conv)`, enforcing target GP/SSE/FP register-exhaustion spilling rules
/// for C ABI (Issue 0168) and indirect `sret`/pointer passing for large `FlurryFast` aggregates.
pub fn classify_c_abi_signature(
    fcu: &Fcu,
    target_triple: &str,
    call_conv: CallConv,
    param_terms: &[TermId],
    ret_term: TermId,
) -> (CAbiClass, Vec<CAbiClass>) {
    if call_conv == CallConv::FlurryFast {
        let ret_class = if is_void_c_abi_term(fcu, ret_term) {
            CAbiClass::Direct
        } else {
            classify_flurry_fast_type(fcu, ret_term)
        };
        let param_classes = param_terms
            .iter()
            .map(|&pt| classify_flurry_fast_type(fcu, pt))
            .collect();
        return (ret_class, param_classes);
    }
    let target = resolve_c_abi_target(target_triple, call_conv, fcu);
    let ret_class = if is_void_c_abi_term(fcu, ret_term) {
        CAbiClass::Direct
    } else {
        classify_c_abi_type(fcu, ret_term, target)
    };
    let param_inputs: Vec<(PhysicalLlvmType, CAbiClass)> = param_terms
        .iter()
        .map(|&pt| {
            let phys = lower_term_to_physical_type(fcu, pt);
            let cls = classify_c_abi_type(fcu, pt, target);
            (phys, cls)
        })
        .collect();
    classify_physical_signature(target, ret_class, &param_inputs)
}

/// Returns `true` if `ty` is a primitive scalar compatible with C ABI.
pub fn is_c_abi_primitive(p: Primitive, is_return: bool) -> bool {
    match p {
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
        | Primitive::F32
        | Primitive::F64
        | Primitive::Bool => true,
        Primitive::Void | Primitive::Unit | Primitive::Never => is_return,
        Primitive::SizedInt {
            width: 8 | 16 | 32 | 64 | 128,
            ..
        } => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysv_eightbyte_merge_rules() {
        assert_eq!(
            EightbyteClass::NoClass.merge(EightbyteClass::Sse),
            EightbyteClass::Sse
        );
        assert_eq!(
            EightbyteClass::Integer.merge(EightbyteClass::Sse),
            EightbyteClass::Integer
        );
        assert_eq!(
            EightbyteClass::Sse.merge(EightbyteClass::Integer),
            EightbyteClass::Integer
        );
        assert_eq!(
            EightbyteClass::Sse.merge(EightbyteClass::Sse),
            EightbyteClass::Sse
        );
    }

    #[test]
    fn flatten_packed_unaligned_sets_flag() {
        let packed_9 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(8), PhysicalLlvmType::Int(64)],
            packed: true,
        };
        let mut leaves = Vec::new();
        let info = flatten_physical_type(&packed_9, 0, 64, &mut leaves);
        assert_eq!(info.size, 9);
        assert_eq!(info.align, 1);
        assert!(info.unaligned);
        assert!(!info.truncated);
    }

    #[test]
    fn resolve_c_abi_target_dispatches_triple_and_call_conv() {
        let fcu = Fcu::new(1);
        assert_eq!(
            resolve_c_abi_target("x86_64-unknown-linux-gnu", CallConv::C, &fcu),
            CAbiTarget::SysVAmd64
        );
        assert_eq!(
            resolve_c_abi_target("aarch64-unknown-linux-gnu", CallConv::C, &fcu),
            CAbiTarget::Aapcs64
        );
        assert_eq!(
            resolve_c_abi_target("arm64-apple-darwin", CallConv::C, &fcu),
            CAbiTarget::Aapcs64
        );
        assert_eq!(
            resolve_c_abi_target("x86_64-pc-windows-msvc", CallConv::C, &fcu),
            CAbiTarget::Win64
        );
        assert_eq!(
            resolve_c_abi_target("x86_64-pc-windows-gnu", CallConv::System, &fcu),
            CAbiTarget::Win64
        );
        assert_eq!(
            resolve_c_abi_target("i686-unknown-linux-gnu", CallConv::C, &fcu),
            CAbiTarget::Generic32
        );
        // Explicit Win64 / Sysv64 calling conventions override OS default.
        assert_eq!(
            resolve_c_abi_target("x86_64-unknown-linux-gnu", CallConv::Win64, &fcu),
            CAbiTarget::Win64
        );
        assert_eq!(
            resolve_c_abi_target("x86_64-pc-windows-msvc", CallConv::Sysv64, &fcu),
            CAbiTarget::SysVAmd64
        );
    }

    #[test]
    fn c_abi_classification_differs_across_sysv_aapcs64_win64_and_32bit() {
        // 1. 4x f64 (32 bytes):
        //    - SysV AMD64: Indirect (byval=true) because > 16B
        //    - AAPCS64: Coerced HFA [4 x double] in d0..d3!
        //    - Win64: Indirect (byval=false, hidden GP ptr) because > 8B
        let hfa4_f64 = PhysicalLlvmType::Struct {
            fields: vec![
                PhysicalLlvmType::Float64,
                PhysicalLlvmType::Float64,
                PhysicalLlvmType::Float64,
                PhysicalLlvmType::Float64,
            ],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&hfa4_f64, CAbiTarget::SysVAmd64, false),
            CAbiClass::Indirect {
                size: 32,
                align: 8,
                byval: true,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&hfa4_f64, CAbiTarget::Aapcs64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Float64),
                    len: 4,
                }],
                part_offsets: smallvec![0],
                size: 32,
                align: 8,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&hfa4_f64, CAbiTarget::Win64, false),
            CAbiClass::Indirect {
                size: 32,
                align: 8,
                byval: false,
            }
        );

        // 2. 2x f32 (8 bytes):
        //    - SysV AMD64: Coerced([Float64]) in xmm0
        //    - AAPCS64: Coerced([Array(Float32, 2)]) HFA in s0, s1
        //    - Win64: Coerced([Int(64)]) in GP register rcx/rax!
        let pair_f32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float32, PhysicalLlvmType::Float32],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&pair_f32, CAbiTarget::SysVAmd64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Float64],
                part_offsets: smallvec![0],
                size: 8,
                align: 4,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&pair_f32, CAbiTarget::Aapcs64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Float32),
                    len: 2,
                }],
                part_offsets: smallvec![0],
                size: 8,
                align: 4,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&pair_f32, CAbiTarget::Win64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(64)],
                part_offsets: smallvec![0],
                size: 8,
                align: 4,
            }
        );

        // 3. 3-byte struct { u8, u8, u8 } (non-power-of-two <= 8B):
        //    - SysV AMD64: Coerced([Int(24)])
        //    - AAPCS64: Coerced([Int(32)])
        //    - Win64: Indirect (byval=false) because size 3 is not in {1, 2, 4, 8}!
        let rgb3 = PhysicalLlvmType::Struct {
            fields: vec![
                PhysicalLlvmType::Int(8),
                PhysicalLlvmType::Int(8),
                PhysicalLlvmType::Int(8),
            ],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&rgb3, CAbiTarget::SysVAmd64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(24)],
                part_offsets: smallvec![0],
                size: 3,
                align: 1,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&rgb3, CAbiTarget::Aapcs64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(32)],
                part_offsets: smallvec![0],
                size: 3,
                align: 1,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&rgb3, CAbiTarget::Win64, false),
            CAbiClass::Indirect {
                size: 3,
                align: 1,
                byval: false,
            }
        );

        // 4. 16-byte integer pair { i64, i64 }:
        //    - SysV AMD64: Coerced([Int(64), Int(64)])
        //    - AAPCS64: one [2 x i64] operand
        //    - Win64: Indirect (byval=false) because > 8B
        let pair_i64 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(64)],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&pair_i64, CAbiTarget::SysVAmd64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(64)],
                part_offsets: smallvec![0, 8],
                size: 16,
                align: 8,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&pair_i64, CAbiTarget::Aapcs64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Int(64)),
                    len: 2
                }],
                part_offsets: smallvec![0],
                size: 16,
                align: 8,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&pair_i64, CAbiTarget::Win64, false),
            CAbiClass::Indirect {
                size: 16,
                align: 8,
                byval: false,
            }
        );

        // 5. Packed 9-byte struct { i8, i64 }:
        //    - SysV AMD64: Indirect (byval=true) because unaligned field!
        //    - AAPCS64: one [2 x i64] operand even when packed
        //    - Win64: Indirect (byval=false) because > 8B
        let packed_9 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(8), PhysicalLlvmType::Int(64)],
            packed: true,
        };
        assert_eq!(
            classify_physical_aggregate(&packed_9, CAbiTarget::SysVAmd64, false),
            CAbiClass::Indirect {
                size: 9,
                align: 1,
                byval: true,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&packed_9, CAbiTarget::Aapcs64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Int(64)),
                    len: 2
                }],
                part_offsets: smallvec![0],
                size: 9,
                align: 1,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&packed_9, CAbiTarget::Win64, false),
            CAbiClass::Indirect {
                size: 9,
                align: 1,
                byval: false,
            }
        );

        // 6. 32-bit pointer sizing: { ptr, ptr } is 8B on 32-bit (Indirect byval=true),
        //    16B on 64-bit SysV (Coerced [i64, i64]).
        let ptr_pair = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Ptr, PhysicalLlvmType::Ptr],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&ptr_pair, CAbiTarget::Generic32, false),
            CAbiClass::Indirect {
                size: 8,
                align: 4,
                byval: true,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&ptr_pair, CAbiTarget::SysVAmd64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(64)],
                part_offsets: smallvec![0, 8],
                size: 16,
                align: 8,
            }
        );

        // 7. Single-field float wrapper { f64 } on Win64 must coerce to Int(64) (GP reg),
        //    NOT Direct (XMM reg).
        let wrap_f64 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float64],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&wrap_f64, CAbiTarget::Win64, true),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(64)],
                part_offsets: smallvec![0],
                size: 8,
                align: 8,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&wrap_f64, CAbiTarget::SysVAmd64, true),
            CAbiClass::Direct
        );
        assert_eq!(
            classify_physical_aggregate(&wrap_f64, CAbiTarget::Aapcs64, true),
            CAbiClass::Direct
        );
    }

    #[test]
    fn issue_0065_oversized_array_and_simd_vector_classify_indirect() {
        let targets = [
            (CAbiTarget::SysVAmd64, true),
            (CAbiTarget::Win64, false),
            (CAbiTarget::Aapcs64, false),
            (CAbiTarget::Generic32, true),
        ];

        // 1. 64-byte fixed array struct `{ [64 x i8] }` (len > 32) -> Indirect on all 4 targets.
        let buf64 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Array {
                elem: Box::new(PhysicalLlvmType::Int(8)),
                len: 64,
            }],
            packed: false,
        };
        for (target, expected_byval) in targets {
            assert_eq!(
                classify_physical_aggregate(&buf64, target, true),
                CAbiClass::Indirect {
                    size: 64,
                    align: 1,
                    byval: expected_byval,
                },
                "buf64 must be Indirect on {target:?}"
            );
        }

        // 2. Boundary 33-byte fixed array struct `{ [33 x i8] }` -> Indirect on all 4 targets.
        let buf33 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Array {
                elem: Box::new(PhysicalLlvmType::Int(8)),
                len: 33,
            }],
            packed: false,
        };
        for (target, expected_byval) in targets {
            assert_eq!(
                classify_physical_aggregate(&buf33, target, true),
                CAbiClass::Indirect {
                    size: 33,
                    align: 1,
                    byval: expected_byval,
                },
                "buf33 must be Indirect on {target:?}"
            );
        }

        // 3. Mixed `{ [64 x i8], i8 }` (65B) must NOT misclassify from the single trailing leaf.
        let buf64_plus_u8 = PhysicalLlvmType::Struct {
            fields: vec![
                PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Int(8)),
                    len: 64,
                },
                PhysicalLlvmType::Int(8),
            ],
            packed: false,
        };
        for (target, expected_byval) in targets {
            assert_eq!(
                classify_physical_aggregate(&buf64_plus_u8, target, false),
                CAbiClass::Indirect {
                    size: 65,
                    align: 1,
                    byval: expected_byval,
                },
                "buf64_plus_u8 must be Indirect on {target:?}"
            );
        }

        // 4. 32-byte AVX vector struct `{ <4 x f64> }` (> 16B) -> Indirect on all 4 targets.
        let vec32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Vector {
                elem: Box::new(PhysicalLlvmType::Float64),
                len: 4,
            }],
            packed: false,
        };
        for (target, expected_byval) in targets {
            assert_eq!(
                classify_physical_aggregate(&vec32, target, true),
                CAbiClass::Indirect {
                    size: 32,
                    align: 32,
                    byval: expected_byval,
                },
                "vec32 must be Indirect on {target:?}"
            );
        }

        // 5. 64-byte AVX-512 vector struct `{ <64 x i8> }` (> 16B) -> Indirect on all 4 targets.
        let vec64 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Vector {
                elem: Box::new(PhysicalLlvmType::Int(8)),
                len: 64,
            }],
            packed: false,
        };
        for (target, expected_byval) in targets {
            assert_eq!(
                classify_physical_aggregate(&vec64, target, true),
                CAbiClass::Indirect {
                    size: 64,
                    align: 64,
                    byval: expected_byval,
                },
                "vec64 must be Indirect on {target:?}"
            );
        }

        // 6. Genuine zero-sized structs (empty struct & zero-sized element array) stay Direct.
        let empty = PhysicalLlvmType::Struct {
            fields: vec![],
            packed: false,
        };
        let zst_arr = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Array {
                elem: Box::new(PhysicalLlvmType::Void),
                len: 64,
            }],
            packed: false,
        };
        for (target, _) in targets {
            assert_eq!(
                classify_physical_aggregate(&empty, target, false),
                CAbiClass::Direct
            );
            assert_eq!(
                classify_physical_aggregate(&zst_arr, target, true),
                CAbiClass::Direct
            );
        }

        // 7. Small non-truncated 16B array `{ [4 x f32] }` keeps HFA on AAPCS64 and Coerced on SysV.
        let arr4_f32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Array {
                elem: Box::new(PhysicalLlvmType::Float32),
                len: 4,
            }],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&arr4_f32, CAbiTarget::SysVAmd64, true),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Float64, PhysicalLlvmType::Float64],
                part_offsets: smallvec![0, 8],
                size: 16,
                align: 4,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&arr4_f32, CAbiTarget::Aapcs64, true),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Array {
                    elem: Box::new(PhysicalLlvmType::Float32),
                    len: 4,
                }],
                part_offsets: smallvec![0],
                size: 16,
                align: 4,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&arr4_f32, CAbiTarget::Win64, true),
            CAbiClass::Indirect {
                size: 16,
                align: 4,
                byval: false,
            }
        );
    }

    #[test]
    fn issue_0168_stateful_register_exhaustion_spilling_and_f32f64_width() {
        let i64_ty = PhysicalLlvmType::Int(64);
        let f64_ty = PhysicalLlvmType::Float64;
        let two_i64 = PhysicalLlvmType::Struct {
            fields: vec![i64_ty.clone(), i64_ty.clone()],
            packed: false,
        };
        let two_f64 = PhysicalLlvmType::Struct {
            fields: vec![f64_ty.clone(), f64_ty.clone()],
            packed: false,
        };
        let mixed_i64_f64 = PhysicalLlvmType::Struct {
            fields: vec![i64_ty.clone(), f64_ty.clone()],
            packed: false,
        };
        let f32_f64 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float32, f64_ty.clone()],
            packed: false,
        };
        let big24 = PhysicalLlvmType::Struct {
            fields: vec![i64_ty.clone(), i64_ty.clone(), i64_ty.clone()],
            packed: false,
        };

        // 0. Secondary fix: `{ f32, f64 }` eightbyte 0 has only 4 live bytes -> `Float32`, `Float64`.
        assert_eq!(
            classify_physical_aggregate(&f32_f64, CAbiTarget::SysVAmd64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Float32, PhysicalLlvmType::Float64],
                part_offsets: smallvec![0, 8],
                size: 16,
                align: 8,
            }
        );

        let two_i64_cls = classify_physical_aggregate(&two_i64, CAbiTarget::SysVAmd64, false);
        let two_f64_cls = classify_physical_aggregate(&two_f64, CAbiTarget::SysVAmd64, false);
        let mixed_cls = classify_physical_aggregate(&mixed_i64_f64, CAbiTarget::SysVAmd64, false);
        let big24_cls = classify_physical_aggregate(&big24, CAbiTarget::SysVAmd64, false);

        // 1. GP exhaustion (`fl_gp_split`): 5 GP scalars leave 1 GP reg (`%r9`) -> `TwoI64` (2 GP)
        //    MUST spill to `byval`, leaving `%r9` free for trailing `p6: i64` (and a 1-GP struct)!
        let one_i64_struct = PhysicalLlvmType::Struct {
            fields: vec![i64_ty.clone(), PhysicalLlvmType::Int(32)],
            packed: false,
        };
        // Actually use `{ i32, i32 }` (8B, 1 GP reg) after spilled `TwoI64`:
        let pair_i32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(32), PhysicalLlvmType::Int(32)],
            packed: false,
        };
        let pair_i32_cls = classify_physical_aggregate(&pair_i32, CAbiTarget::SysVAmd64, false);
        let _ = one_i64_struct;
        let (_, gp_params) = classify_physical_signature(
            CAbiTarget::SysVAmd64,
            CAbiClass::Direct,
            &[
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (two_i64.clone(), two_i64_cls.clone()),
                (pair_i32.clone(), pair_i32_cls.clone()),
            ],
        );
        assert_eq!(
            gp_params[5],
            CAbiClass::Indirect {
                size: 16,
                align: 8,
                byval: true,
            }
        );
        // `%r9` was NOT consumed by the spilled `TwoI64`, so the 1-GP `{ i32, i32 }` fits!
        assert_eq!(gp_params[6], pair_i32_cls);

        // 2. SSE exhaustion (`fl_sse_split`): 7 `f64`s leave 1 SSE reg (`%xmm7`) -> `TwoF64` spills!
        let (_, sse_params) = classify_physical_signature(
            CAbiTarget::SysVAmd64,
            CAbiClass::Direct,
            &[
                (f64_ty.clone(), CAbiClass::Direct),
                (f64_ty.clone(), CAbiClass::Direct),
                (f64_ty.clone(), CAbiClass::Direct),
                (f64_ty.clone(), CAbiClass::Direct),
                (f64_ty.clone(), CAbiClass::Direct),
                (f64_ty.clone(), CAbiClass::Direct),
                (f64_ty.clone(), CAbiClass::Direct),
                (two_f64.clone(), two_f64_cls.clone()),
            ],
        );
        assert_eq!(
            sse_params[7],
            CAbiClass::Indirect {
                size: 16,
                align: 8,
                byval: true,
            }
        );

        // 3. Hidden `sret` GP exhaustion (`fl_sret_gp_split`): `sret` takes `%rdi` (gp_rem = 5),
        //    4 `i64` params leave 1 GP reg -> `TwoI64` MUST spill to `byval`!
        let (ret_cls, sret_params) = classify_physical_signature(
            CAbiTarget::SysVAmd64,
            big24_cls.clone(),
            &[
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (two_i64.clone(), two_i64_cls.clone()),
            ],
        );
        assert_eq!(ret_cls, big24_cls);
        assert_eq!(
            sret_params[4],
            CAbiClass::Indirect {
                size: 16,
                align: 8,
                byval: true,
            }
        );

        // 4. Mixed `{ i64, f64 }`: 6 GP regs exhausted (gp_rem = 0, sse_rem = 8) -> MUST spill!
        let (_, mixed_params) = classify_physical_signature(
            CAbiTarget::SysVAmd64,
            CAbiClass::Direct,
            &[
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (i64_ty.clone(), CAbiClass::Direct),
                (mixed_i64_f64.clone(), mixed_cls.clone()),
            ],
        );
        assert_eq!(
            mixed_params[6],
            CAbiClass::Indirect {
                size: 16,
                align: 8,
                byval: true,
            }
        );

        // 5. The same indivisible operand must reach LLVM before, at
        // and beyond the register boundary, including a following scalar.
        let aapcs = CAbiTarget::Aapcs64;
        for (aggregate, carrier) in [
            (
                two_i64,
                PhysicalLlvmType::Array {
                    elem: Box::new(i64_ty.clone()),
                    len: 2,
                },
            ),
            (
                PhysicalLlvmType::Struct {
                    fields: vec![PhysicalLlvmType::Int(128)],
                    packed: false,
                },
                PhysicalLlvmType::Int(128),
            ),
        ] {
            let class = classify_physical_aggregate(&aggregate, aapcs, false);
            assert_eq!(class.coerced_ret_type(), Some(carrier));
            for preceding in 5..=8 {
                let mut params = vec![(i64_ty.clone(), CAbiClass::Direct); preceding];
                params.push((aggregate.clone(), class.clone()));
                params.push((i64_ty.clone(), CAbiClass::Direct));
                let (_, classified) =
                    classify_physical_signature(aapcs, CAbiClass::Direct, &params);
                assert_eq!(classified[preceding], class);
                assert_eq!(classified[preceding + 1], CAbiClass::Direct);
            }
        }
    }

    #[test]
    fn issue_0224_sysv_noclass_generic32_indirect_and_aapcs64_i128() {
        // 1. SysV AMD64: `^align(16)` single-field structs (`AlignedI32`, `AlignedF32`, `AlignedF64`)
        //    have `NO_CLASS` in eightbyte 1; that eightbyte MUST be omitted (1 coerced part only).
        let aligned_i32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(32), PhysicalLlvmType::Alignment(16)],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&aligned_i32, CAbiTarget::SysVAmd64, true),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(32)],
                part_offsets: smallvec![0],
                size: 16,
                align: 16,
            }
        );

        let aligned_f32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float32, PhysicalLlvmType::Alignment(16)],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&aligned_f32, CAbiTarget::SysVAmd64, true),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Float32],
                part_offsets: smallvec![0],
                size: 16,
                align: 16,
            }
        );

        let aligned_f64 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float64, PhysicalLlvmType::Alignment(16)],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&aligned_f64, CAbiTarget::SysVAmd64, true),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Float64],
                part_offsets: smallvec![0],
                size: 16,
                align: 16,
            }
        );

        // Two-eightbyte struct with 4-byte live prefix in both eightbytes:
        // `part_offsets` preserves `[0, 8]` even though part 0 is 4 bytes (`Float32`).
        let aligned8_f32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float32, PhysicalLlvmType::Alignment(8)],
            packed: false,
        };
        let two_padded_f32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float32, aligned8_f32],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&two_padded_f32, CAbiTarget::SysVAmd64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Float32, PhysicalLlvmType::Float32],
                part_offsets: smallvec![0, 8],
                size: 16,
                align: 8,
            }
        );

        // 2. Generic32 (`i686` Linux): single-field `<= 4B` structs MUST pass/return indirectly
        //    (`byval`/`sret`), never `Direct`.
        let wrap_i32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(32)],
            packed: false,
        };
        let wrap_f32 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Float32],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&wrap_i32, CAbiTarget::Generic32, true),
            CAbiClass::Indirect {
                size: 4,
                align: 4,
                byval: true,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&wrap_f32, CAbiTarget::Generic32, true),
            CAbiClass::Indirect {
                size: 4,
                align: 4,
                byval: true,
            }
        );

        // 3. AAPCS64: `WrapI128 { x: i128 }` coerces to `Int(128)` for even-register alignment.
        let wrap_i128 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(128)],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&wrap_i128, CAbiTarget::Aapcs64, true),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(128)],
                part_offsets: smallvec![0],
                size: 16,
                align: 16,
            }
        );
    }

    #[test]
    fn issue_0286_sysv_nested_float_unions_classify_as_sse() {
        use fcu::{ContractBoundary, DeclMeta, NominalHeaderData, OptTermId, StableDefHash128};
        use semantic_pool::{
            ExtraSlice, FileId, ModuleId, OptDeclId, PackageId, Sort, TermKey, ThreadId,
        };

        let fcu = Fcu::new(1);
        let tid = ThreadId::MAIN;
        let mut seq = 1u64;
        let mut reg_nominal =
            |name: &str, kind: DeclKind, fields: &[TermId], args: &[TermId]| -> TermId {
                let sym = fcu.pool.intern_sym(tid, name);
                let mut stable = [0u8; 16];
                stable[..8].copy_from_slice(&seq.to_le_bytes());
                seq += 1;
                let decl = fcu.decls.alloc_static_decl(DeclMeta {
                    pkg: PackageId(0),
                    kind,
                    boundary: ContractBoundary::Public,
                    file: FileId(0),
                    module: ModuleId(0),
                    flags: DeclFlags::IS_PUBLIC | DeclFlags::C_ABI,
                    hir_item: 0,
                    name: sym,
                    parent: OptDeclId::NONE,
                    stable_hash: StableDefHash128(stable),
                });
                let mut words = Vec::with_capacity(fields.len() * 2);
                for (i, &ft) in fields.iter().enumerate() {
                    let fsym = fcu.pool.intern_sym(tid, &format!("f{i}"));
                    words.push(fsym.0);
                    words.push(ft.0);
                }
                fcu.decls.nominals.publish(
                    decl.0,
                    NominalHeaderData {
                        kind,
                        packed_mode: 0,
                        is_sized: true,
                        is_comptime_only: false,
                        align_override: 0,
                        type_params: ExtraSlice::EMPTY,
                        fields: fcu.pool.alloc_extra(tid, &words),
                        variants: ExtraSlice::EMPTY,
                        nf_result_ty: OptTermId::NONE,
                    },
                );
                fcu.pool.intern_term(tid, &TermKey::Nominal { decl, args })
            };

        let float_union = reg_nominal(
            "FloatUnion",
            DeclKind::Union,
            &[TermId::F64, TermId::F32],
            &[],
        );
        let wrap_union = reg_nominal("WrapUnion", DeclKind::Struct, &[float_union], &[]);
        let outer_union = reg_nominal(
            "OuterUnion",
            DeclKind::Union,
            &[float_union, TermId::F32],
            &[],
        );
        let single_f64_union = reg_nominal("SingleF64Union", DeclKind::Union, &[TermId::F64], &[]);
        let wrap_single = reg_nominal(
            "WrapSingleF64Union",
            DeclKind::Struct,
            &[single_f64_union],
            &[],
        );
        let pair_union = reg_nominal(
            "PairUnion",
            DeclKind::Struct,
            &[float_union, TermId::I64],
            &[],
        );

        // Generic nested union: `WrapGeneric<T> { u: T }` instantiated with `FloatUnion`.
        let bound0 = fcu.pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            },
        );
        let generic_wrap_float_union =
            reg_nominal("WrapGeneric", DeclKind::Struct, &[bound0], &[float_union]);

        let expected_f64 = CAbiClass::Coerced {
            parts: smallvec![PhysicalLlvmType::Float64],
            part_offsets: smallvec![0],
            size: 8,
            align: 8,
        };
        for ty in [
            float_union,
            wrap_union,
            outer_union,
            single_f64_union,
            wrap_single,
            generic_wrap_float_union,
        ] {
            assert_eq!(
                classify_c_abi_type(&fcu, ty, CAbiTarget::SysVAmd64),
                expected_f64
            );
        }
        assert_eq!(
            classify_c_abi_type(&fcu, pair_union, CAbiTarget::SysVAmd64),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Float64, PhysicalLlvmType::Int(64)],
                part_offsets: smallvec![0, 8],
                size: 16,
                align: 8,
            }
        );
    }

    #[test]
    fn gc_footprint_flurry_fast_indirect_threshold() {
        let arr64 = PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(8)),
            len: 64,
        };
        let arr1024 = PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(8)),
            len: 1024,
        };
        let arr8192 = PhysicalLlvmType::Array {
            elem: Box::new(PhysicalLlvmType::Int(8)),
            len: 8192,
        };
        let struct_small = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(64)],
            packed: false,
        };
        let struct_large = PhysicalLlvmType::Struct {
            fields: vec![arr8192.clone(), PhysicalLlvmType::Int(64)],
            packed: false,
        };
        let vec64 = PhysicalLlvmType::Vector {
            elem: Box::new(PhysicalLlvmType::Int(8)),
            len: 64,
        };

        let fcu = Fcu::new(1);
        let tid = fcu::ThreadId::MAIN;

        // Scalars, vectors, and aggregates <= 64B stay Direct; aggregates > 64B become Indirect.
        assert_eq!(
            classify_flurry_fast_physical(&fcu, &PhysicalLlvmType::Int(64)),
            CAbiClass::Direct
        );
        assert_eq!(
            classify_flurry_fast_physical(&fcu, &vec64),
            CAbiClass::Direct
        );
        assert_eq!(
            classify_flurry_fast_physical(&fcu, &arr64),
            CAbiClass::Direct
        );
        assert_eq!(
            classify_flurry_fast_physical(&fcu, &struct_small),
            CAbiClass::Direct
        );
        assert_eq!(
            classify_flurry_fast_physical(&fcu, &arr1024),
            CAbiClass::Indirect {
                size: 1024,
                align: 1,
                byval: false,
            }
        );
        assert_eq!(
            classify_flurry_fast_physical(&fcu, &arr8192),
            CAbiClass::Indirect {
                size: 8192,
                align: 1,
                byval: false,
            }
        );
        assert_eq!(
            classify_flurry_fast_physical(&fcu, &struct_large),
            CAbiClass::Indirect {
                size: 8200,
                align: 8,
                byval: false,
            }
        );

        // End-to-end Fcu TermId + CallConv::FlurryFast signature classification.
        let big_decl = {
            let sym = fcu.pool.intern_sym(tid, "BigArrayWrap");
            let d = fcu.decls.alloc_static_decl(fcu::DeclMeta {
                pkg: fcu::PackageId(0),
                kind: fcu::DeclKind::Struct,
                boundary: fcu::ContractBoundary::Public,
                file: fcu::FileId(0),
                module: fcu::ModuleId(0),
                flags: fcu::DeclFlags::IS_PUBLIC,
                hir_item: 0,
                name: sym,
                parent: fcu::OptDeclId::NONE,
                stable_hash: fcu::StableDefHash128([9u8; 16]),
            });
            let mut words = Vec::with_capacity(18);
            for i in 0..9 {
                let fsym = fcu.pool.intern_sym(tid, &format!("f{i}"));
                words.push(fsym.0);
                words.push(TermId::U64.0);
            }
            fcu.decls.nominals.publish(
                d.0,
                fcu::NominalHeaderData {
                    kind: fcu::DeclKind::Struct,
                    packed_mode: 0,
                    is_sized: true,
                    is_comptime_only: false,
                    align_override: 0,
                    type_params: fcu::ExtraSlice::EMPTY,
                    fields: fcu.pool.alloc_extra(tid, &words),
                    variants: fcu::ExtraSlice::EMPTY,
                    nf_result_ty: fcu::OptTermId::NONE,
                },
            );
            fcu.pool
                .intern_term(tid, &semantic_pool::TermKey::Nominal { decl: d, args: &[] })
        };
        let (ret_cls, param_cls) = classify_c_abi_signature(
            &fcu,
            "x86_64-unknown-linux-gnu",
            CallConv::FlurryFast,
            &[TermId::U64, big_decl],
            big_decl,
        );
        assert_eq!(
            ret_cls,
            CAbiClass::Indirect {
                size: 72,
                align: 8,
                byval: false,
            }
        );
        assert_eq!(param_cls[0], CAbiClass::Direct);
        assert_eq!(
            param_cls[1],
            CAbiClass::Indirect {
                size: 72,
                align: 8,
                byval: false,
            }
        );
    }
}
