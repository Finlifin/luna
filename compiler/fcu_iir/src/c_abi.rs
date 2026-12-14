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

use crate::llvm_emit::{PhysicalLlvmType, lower_term_to_physical_type, physical_type_size_align};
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
    /// Pack/unpack an aggregate into 1 or 2 coerced register types (or an AAPCS64 HFA `[N x F]`).
    Coerced {
        parts: SmallVec<[PhysicalLlvmType; 2]>,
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
/// Returns `(size, align, unaligned_field_found)`.
fn flatten_physical_type(
    ty: &PhysicalLlvmType,
    base_offset: u64,
    ptr_bits: u32,
    out: &mut Vec<LeafAtom>,
) -> (u64, u64, bool) {
    let ptr_bytes = (ptr_bits as u64).div_ceil(8).max(1);
    match ty {
        PhysicalLlvmType::Void | PhysicalLlvmType::Alignment(_) => (0, 1, false),
        PhysicalLlvmType::Int(bits) => {
            let (bytes, align) = physical_type_size_align(ty, ptr_bits);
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
                (16, align, base_offset % align != 0)
            } else {
                out.push(LeafAtom {
                    offset: base_offset,
                    size: bytes,
                    kind: LeafKind::Integer,
                });
                (bytes, align, base_offset % align != 0)
            }
        }
        PhysicalLlvmType::Ptr | PhysicalLlvmType::FnPtr => {
            out.push(LeafAtom {
                offset: base_offset,
                size: ptr_bytes,
                kind: LeafKind::Integer,
            });
            (ptr_bytes, ptr_bytes, base_offset % ptr_bytes != 0)
        }
        PhysicalLlvmType::Float16 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 2,
                kind: LeafKind::Float16,
            });
            (2, 2, base_offset % 2 != 0)
        }
        PhysicalLlvmType::BFloat16 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 2,
                kind: LeafKind::BFloat16,
            });
            (2, 2, base_offset % 2 != 0)
        }
        PhysicalLlvmType::Float32 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 4,
                kind: LeafKind::Float32,
            });
            (4, 4, base_offset % 4 != 0)
        }
        PhysicalLlvmType::Float64 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 8,
                kind: LeafKind::Float64,
            });
            (8, 8, base_offset % 8 != 0)
        }
        PhysicalLlvmType::Array { elem, len } => {
            let (elem_sz, elem_al) = physical_type_size_align(elem, ptr_bits);
            let elem_stride = align_up(elem_sz, elem_al);
            let mut unaligned = false;
            if *len <= 32 {
                for i in 0..*len {
                    let (_, _, u) =
                        flatten_physical_type(elem, base_offset + i * elem_stride, ptr_bits, out);
                    unaligned |= u;
                }
            }
            (elem_stride * len, elem_al.max(1), unaligned)
        }
        PhysicalLlvmType::Vector { elem, len } => {
            let (elem_sz, elem_al) = physical_type_size_align(elem, ptr_bits);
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
            if total <= 16 {
                let n8 = total.div_ceil(8);
                for i in 0..n8 {
                    out.push(LeafAtom {
                        offset: base_offset + i * 8,
                        size: 8.min(total - i * 8),
                        kind: LeafKind::Vector,
                    });
                }
            }
            (size, align, base_offset % align != 0)
        }
        PhysicalLlvmType::Struct { fields, packed } => {
            let mut offset = 0u64;
            let mut max_align = 1u64;
            let mut unaligned = false;
            for f in fields {
                if let PhysicalLlvmType::Alignment(a) = f {
                    max_align = max_align.max(*a as u64);
                    continue;
                }
                let (fsz, fal) = physical_type_size_align(f, ptr_bits);
                if !*packed {
                    offset = align_up(offset, fal);
                    max_align = max_align.max(fal);
                }
                let (_, _, u) = flatten_physical_type(f, base_offset + offset, ptr_bits, out);
                unaligned |= u;
                offset += fsz;
            }
            let total_size = if *packed {
                offset
            } else {
                align_up(offset, max_align)
            };
            let total_align = if *packed { 1 } else { max_align };
            (total_size, total_align, unaligned)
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

/// Classify a lowered physical aggregate type under a resolved [`CAbiTarget`].
pub fn classify_physical_aggregate(
    phys: &PhysicalLlvmType,
    target: CAbiTarget,
    single_field_nominal: bool,
) -> CAbiClass {
    let ptr_bits = target.pointer_bits();
    let mut leaves = Vec::new();
    let (total_size, total_align, unaligned) =
        flatten_physical_type(phys, 0, ptr_bits, &mut leaves);
    classify_leaves_aggregate(
        &leaves,
        total_size,
        total_align,
        unaligned,
        target,
        single_field_nominal,
    )
}

fn classify_leaves_aggregate(
    leaves: &[LeafAtom],
    total_size: u64,
    total_align: u64,
    unaligned: bool,
    target: CAbiTarget,
    single_field_nominal: bool,
) -> CAbiClass {
    if total_size == 0 || leaves.is_empty() {
        return CAbiClass::Direct;
    }

    match target {
        CAbiTarget::SysVAmd64 => {
            // Single-scalar transparent wrapper (`struct Handle { raw: *u8 }`) keeps direct ABI.
            if leaves.len() == 1 && total_size <= 8 && !unaligned && single_field_nominal {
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
            for leaf in leaves {
                let start_eb = (leaf.offset / 8) as usize;
                let end_eb = ((leaf.offset + leaf.size.saturating_sub(1)) / 8) as usize;
                let eb_class = leaf.kind.eightbyte_class();
                for eb in start_eb..=end_eb.min(1) {
                    eb_classes[eb] = eb_classes[eb].merge(eb_class);
                }
            }

            let mut parts: SmallVec<[PhysicalLlvmType; 2]> = SmallVec::new();
            for eb in 0..num_eb {
                let rem = (total_size - (eb as u64) * 8).min(8);
                let part_ty = match eb_classes[eb] {
                    EightbyteClass::Sse => {
                        if rem <= 4 {
                            PhysicalLlvmType::Float32
                        } else {
                            PhysicalLlvmType::Float64
                        }
                    }
                    EightbyteClass::Integer | EightbyteClass::NoClass => {
                        PhysicalLlvmType::Int((rem * 8) as u32)
                    }
                };
                parts.push(part_ty);
            }

            CAbiClass::Coerced {
                parts,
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
                    size: total_size,
                    align: total_align.max(1),
                };
            }

            // Single-scalar transparent wrapper passes directly.
            if leaves.len() == 1 && total_size <= 8 && !unaligned && single_field_nominal {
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

            // AAPCS64 §5.4.2 B.4 / C.11: Non-HFA composite <= 16 bytes (including packed/unaligned)
            // passes/returns in 1 or 2 GP integer registers (`x0`, `x1`).
            let mut parts: SmallVec<[PhysicalLlvmType; 2]> = SmallVec::new();
            if total_size <= 8 {
                let bits = (total_size.next_power_of_two().min(8) * 8) as u32;
                parts.push(PhysicalLlvmType::Int(bits));
            } else {
                parts.push(PhysicalLlvmType::Int(64));
                let rem = total_size - 8;
                let hi_bits = (rem.next_power_of_two().min(8) * 8) as u32;
                parts.push(PhysicalLlvmType::Int(hi_bits));
            }
            CAbiClass::Coerced {
                parts,
                size: total_size,
                align: total_align.max(1),
            }
        }
        CAbiTarget::Win64 => {
            // Win64 x64: single-scalar non-float wrapper keeps direct GP-register passing;
            // float-containing structs MUST coerce to integer GP registers (never XMM!).
            if leaves.len() == 1
                && matches!(total_size, 1 | 2 | 4 | 8)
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
            if leaves.len() == 1 && total_size <= 4 && !unaligned && single_field_nominal {
                return CAbiClass::Direct;
            }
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

/// Classify a Flurry type for C ABI parameter/return passing under a resolved [`CAbiTarget`].
pub fn classify_c_abi_type(fcu: &Fcu, raw_ty: TermId, target: CAbiTarget) -> CAbiClass {
    let ty = match fcu.pool.view(raw_ty) {
        TermData::ErrorResult { errors, result } if errors.is_empty() => result,
        TermData::Computation { effects, result } if effects.is_empty() => result,
        _ => raw_ty,
    };

    // Only nominal struct/union/newtype aggregates require C ABI aggregate classification;
    // primitives, pointers, C fn pointers, and nullable-pointer optionals pass directly.
    let TermData::Nominal { decl, args } = fcu.pool.view(ty) else {
        return CAbiClass::Direct;
    };
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return CAbiClass::Direct;
    };
    if hdr.kind == DeclKind::Union {
        let ptr_bits = target.pointer_bits();
        let phys = lower_term_to_physical_type(fcu, ty);
        let (total_size, total_align) = physical_type_size_align(&phys, ptr_bits);
        let words = fcu.pool.extra_slice(hdr.fields);
        let arg_vec: Vec<TermId> = args.into_iter().collect();
        let mut leaves = Vec::new();
        let mut unaligned = false;
        for w in words.chunks_exact(2) {
            let mut fty = TermId(w[1]);
            if !arg_vec.is_empty() {
                if let TermData::Bound { index, .. } = fcu.pool.view(fty)
                    && let Some(&concrete) = arg_vec.get(index as usize)
                {
                    fty = concrete;
                }
            }
            let fphys = lower_term_to_physical_type(fcu, fty);
            let (_, _, u) = flatten_physical_type(&fphys, 0, ptr_bits, &mut leaves);
            unaligned |= u;
        }
        return classify_leaves_aggregate(
            &leaves,
            total_size,
            total_align,
            unaligned,
            target,
            false,
        );
    }
    if !matches!(
        hdr.kind,
        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
    ) {
        return CAbiClass::Direct;
    }

    let phys = lower_term_to_physical_type(fcu, ty);
    let single_field = fcu.pool.extra_slice(hdr.fields).len() == 2;
    classify_physical_aggregate(&phys, target, single_field)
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
        let (sz, al, unaligned) = flatten_physical_type(&packed_9, 0, 64, &mut leaves);
        assert_eq!(sz, 9);
        assert_eq!(al, 1);
        assert!(unaligned);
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
                size: 8,
                align: 4,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&pair_f32, CAbiTarget::Win64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(64)],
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
                size: 3,
                align: 1,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&rgb3, CAbiTarget::Aapcs64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(32)],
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
        //    - AAPCS64: Coerced([Int(64), Int(64)])
        //    - Win64: Indirect (byval=false) because > 8B
        let pair_i64 = PhysicalLlvmType::Struct {
            fields: vec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(64)],
            packed: false,
        };
        assert_eq!(
            classify_physical_aggregate(&pair_i64, CAbiTarget::SysVAmd64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(64)],
                size: 16,
                align: 8,
            }
        );
        assert_eq!(
            classify_physical_aggregate(&pair_i64, CAbiTarget::Aapcs64, false),
            CAbiClass::Coerced {
                parts: smallvec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(64)],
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
        //    - AAPCS64: Coerced([Int(64), Int(8)]) in GP regs (<= 16B even when packed!)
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
                parts: smallvec![PhysicalLlvmType::Int(64), PhysicalLlvmType::Int(8)],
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
}
