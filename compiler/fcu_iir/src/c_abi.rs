//! System V AMD64 C ABI aggregate classification (`docs/ffi/`, Issue 0042 / 0009).
//!
//! Classifies `^attrs.abi(.c)` structs passed or returned by value across foreign C ABI
//! boundaries into:
//! - [`SysVClass::Direct`]: single scalar / pointer / nullable-pointer values lowered directly.
//! - [`SysVClass::Coerced`]: naturally aligned aggregates `<= 16` bytes lowered to 1 or 2
//!   eightbyte register values (`INTEGER` -> `iN`, `SSE` -> `float`/`double`).
//! - [`SysVClass::Indirect`]: aggregates `> 16` bytes or with unaligned fields, passed via
//!   `ptr byval(T)` and returned via hidden parameter 0 `ptr sret(T)`.

use fcu::{DeclFlags, DeclKind, Fcu};
use semantic_pool::{DeclId, PackedMode, Primitive, TermData, TermId};
use smallvec::SmallVec;

use crate::llvm_emit::{PhysicalLlvmType, lower_term_to_physical_type, physical_type_size_align};

/// Lowering strategy for a C ABI parameter or return value under System V AMD64.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SysVClass {
    /// Pass/return the lowered LLVM type directly with no coercion or indirection.
    Direct,
    /// Pack/unpack a `<= 16`-byte aggregate into 1 or 2 eightbyte register types.
    Coerced {
        parts: SmallVec<[PhysicalLlvmType; 2]>,
        size: u64,
        align: u64,
    },
    /// Pass by `ptr byval(T)` / return via hidden param 0 `ptr sret(T)`.
    Indirect { size: u64, align: u64 },
}

impl SysVClass {
    /// Return the physical LLVM return type for a C ABI function returning this class,
    /// or `None` when the return uses hidden `sret` (`void` LLVM return type).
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

#[derive(Clone, Copy, Debug)]
struct LeafAtom {
    offset: u64,
    size: u64,
    class: EightbyteClass,
}

fn align_up(offset: u64, align: u64) -> u64 {
    let a = align.max(1);
    (offset + a - 1) & !(a - 1)
}

/// Flatten a `PhysicalLlvmType` into leaf scalar atoms with exact C byte offsets.
/// Returns `(size, align, unaligned_field_found)`.
fn flatten_physical_type(
    ty: &PhysicalLlvmType,
    base_offset: u64,
    out: &mut Vec<LeafAtom>,
) -> (u64, u64, bool) {
    match ty {
        PhysicalLlvmType::Void | PhysicalLlvmType::Alignment(_) => (0, 1, false),
        PhysicalLlvmType::Int(bits) => {
            let bytes = ((*bits as u64).max(8) + 7) / 8;
            let align = bytes.next_power_of_two().min(16);
            if bytes == 16 {
                // `i128` / `u128` occupies two `INTEGER` eightbytes.
                out.push(LeafAtom {
                    offset: base_offset,
                    size: 8,
                    class: EightbyteClass::Integer,
                });
                out.push(LeafAtom {
                    offset: base_offset + 8,
                    size: 8,
                    class: EightbyteClass::Integer,
                });
                (16, 16, base_offset % 16 != 0)
            } else {
                out.push(LeafAtom {
                    offset: base_offset,
                    size: bytes,
                    class: EightbyteClass::Integer,
                });
                (bytes, align, base_offset % align != 0)
            }
        }
        PhysicalLlvmType::Ptr | PhysicalLlvmType::FnPtr => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 8,
                class: EightbyteClass::Integer,
            });
            (8, 8, base_offset % 8 != 0)
        }
        PhysicalLlvmType::Float16 | PhysicalLlvmType::BFloat16 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 2,
                class: EightbyteClass::Sse,
            });
            (2, 2, base_offset % 2 != 0)
        }
        PhysicalLlvmType::Float32 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 4,
                class: EightbyteClass::Sse,
            });
            (4, 4, base_offset % 4 != 0)
        }
        PhysicalLlvmType::Float64 => {
            out.push(LeafAtom {
                offset: base_offset,
                size: 8,
                class: EightbyteClass::Sse,
            });
            (8, 8, base_offset % 8 != 0)
        }
        PhysicalLlvmType::Array { elem, len } => {
            let (elem_sz, elem_al) = physical_type_size_align(elem, 64);
            let elem_stride = align_up(elem_sz, elem_al);
            let mut unaligned = false;
            if *len <= 32 {
                for i in 0..*len {
                    let (_, _, u) = flatten_physical_type(elem, base_offset + i * elem_stride, out);
                    unaligned |= u;
                }
            }
            (elem_stride * len, elem_al.max(1), unaligned)
        }
        PhysicalLlvmType::Vector { elem, len } => {
            let (elem_sz, elem_al) = physical_type_size_align(elem, 64);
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
                        class: EightbyteClass::Sse,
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
                let (fsz, fal) = physical_type_size_align(f, 64);
                if !*packed {
                    offset = align_up(offset, fal);
                    max_align = max_align.max(fal);
                }
                let (_, _, u) = flatten_physical_type(f, base_offset + offset, out);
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
            DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
        )
}

/// Classify a Flurry type for System V AMD64 C ABI parameter/return passing.
pub fn classify_sysv_amd64_type(fcu: &Fcu, raw_ty: TermId) -> SysVClass {
    let ty = match fcu.pool.view(raw_ty) {
        TermData::ErrorResult { errors, result } if errors.is_empty() => result,
        TermData::Computation { effects, result } if effects.is_empty() => result,
        _ => raw_ty,
    };

    // Only nominal struct/newtype aggregates require SysV AMD64 classification;
    // primitives, pointers, C fn pointers, and nullable-pointer optionals pass directly.
    let TermData::Nominal { decl, .. } = fcu.pool.view(ty) else {
        return SysVClass::Direct;
    };
    let Some(hdr) = fcu.decls.nominals.get(decl.0) else {
        return SysVClass::Direct;
    };
    if !matches!(
        hdr.kind,
        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype
    ) {
        return SysVClass::Direct;
    }

    let phys = lower_term_to_physical_type(fcu, ty);
    let mut leaves = Vec::new();
    let (total_size, total_align, unaligned) = flatten_physical_type(&phys, 0, &mut leaves);

    if total_size == 0 || leaves.is_empty() {
        return SysVClass::Direct;
    }

    // Single-scalar transparent wrapper (`struct Handle { raw: *u8 }`) keeps direct ABI.
    if leaves.len() == 1 && total_size <= 8 && !unaligned {
        let single_field = fcu.pool.extra_slice(hdr.fields).len() == 2;
        if single_field {
            return SysVClass::Direct;
        }
    }

    // System V AMD64 §3.2.3: aggregates > 16 bytes or containing unaligned fields -> MEMORY.
    if total_size > 16 || unaligned {
        return SysVClass::Indirect {
            size: total_size,
            align: total_align.max(1),
        };
    }

    // Classify into 1 or 2 eightbytes (`[0..8)` and `[8..16)`).
    let num_eb = if total_size > 8 { 2usize } else { 1usize };
    let mut eb_classes = [EightbyteClass::NoClass; 2];
    for leaf in &leaves {
        let start_eb = (leaf.offset / 8) as usize;
        let end_eb = ((leaf.offset + leaf.size.saturating_sub(1)) / 8) as usize;
        for eb in start_eb..=end_eb.min(1) {
            eb_classes[eb] = eb_classes[eb].merge(leaf.class);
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

    SysVClass::Coerced {
        parts,
        size: total_size,
        align: total_align.max(1),
    }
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
        let (sz, al, unaligned) = flatten_physical_type(&packed_9, 0, &mut leaves);
        assert_eq!(sz, 9);
        assert_eq!(al, 1);
        assert!(unaligned);
    }
}
