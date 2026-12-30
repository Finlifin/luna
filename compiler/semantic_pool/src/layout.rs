//! Target-aware physical storage layout and niche computation kernel directly on
//! [`SemanticPool`] + [`LayoutWorld`] (zero dependency on `nir::Package`).
//!
//! Operates on `core: TermId`, decoupling storage layout from call-site runtime
//! environments so `Vec<u8, Arena, a1.ref>` and `Vec<u8, Arena, a2.ref>` share one
//! cached layout key.

use crate::handles::{Sort, SymId, TermId};
use crate::pool::SemanticPool;
use crate::term::{Primitive, TermData};
use crate::worlds::{LayoutWorld, NormalFormRole, TargetData};
use smallvec::SmallVec;
use std::fmt;

pub const MAX_LAYOUT_DEPTH: usize = 128;

pub const MAX_BIT_WIDTH: u32 = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeLayoutQuery {
    SizeOf,
    AlignOf,
    StrideOf,
    BitWidthOf,
    FieldOffset,
    VariantTagOffset,
    HasNiche,
    NeedsDrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeLayoutResult {
    Usize(u64),
    Bool(bool),
    OptionalUsize(Option<u64>),
}

impl TypeLayoutQuery {
    #[inline]
    pub const fn return_type_id(self) -> TermId {
        match self {
            Self::SizeOf
            | Self::AlignOf
            | Self::StrideOf
            | Self::BitWidthOf
            | Self::FieldOffset => TermId::USIZE,
            Self::HasNiche | Self::NeedsDrop => TermId::BOOL,
            Self::VariantTagOffset => TermId::TY_OPT_USIZE,
        }
    }

    pub fn select(self, layout: TypeLayout) -> Result<u64, LayoutError> {
        match self {
            Self::SizeOf => Ok(layout.size),
            Self::AlignOf => Ok(layout.align),
            Self::StrideOf => align_up(layout.size, layout.align),
            Self::BitWidthOf => layout.size.checked_mul(8).ok_or(LayoutError::Overflow),
            Self::FieldOffset | Self::VariantTagOffset | Self::HasNiche | Self::NeedsDrop => {
                Err(LayoutError::Overflow)
            }
        }
    }
}

impl fmt::Display for TypeLayoutQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SizeOf => "size-of",
            Self::AlignOf => "align-of",
            Self::StrideOf => "stride-of",
            Self::BitWidthOf => "bit-width-of",
            Self::FieldOffset => "field-offset",
            Self::VariantTagOffset => "variant-tag-offset",
            Self::HasNiche => "has-niche",
            Self::NeedsDrop => "needs-drop",
        })
    }
}

/// Physical size and alignment in bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TypeLayout {
    pub size: u64,
    pub align: u64,
}

impl fmt::Display for TypeLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(type-layout (size {}) (align {}))",
            self.size, self.align
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    TargetRequired,
    ComptimeOnly(TermId),
    Unresolved(TermId),
    Cycle(TermId),
    Unsupported(TermId),
    UnknownField {
        ty: TermId,
        field: SymId,
    },
    UnalignedBitField {
        ty: TermId,
        field: SymId,
        bit_offset: u32,
    },
    Overflow,
    BudgetExhausted,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TargetRequired => {
                f.write_str("target-dependent layout query requires target pointer width")
            }
            Self::ComptimeOnly(ty) => {
                write!(f, "comptime-only type {ty:?} has no runtime storage layout")
            }
            Self::Unresolved(ty) => {
                write!(f, "cannot compute layout of unresolved type {ty:?}")
            }
            Self::Cycle(ty) => {
                write!(f, "type {ty:?} has infinite size due to a by-value cycle")
            }
            Self::Unsupported(ty) => {
                write!(f, "type {ty:?} has no concrete runtime storage layout")
            }
            Self::UnknownField { ty, field } => {
                write!(f, "type {ty:?} has no runtime field {field:?}")
            }
            Self::UnalignedBitField {
                ty,
                field,
                bit_offset,
            } => write!(
                f,
                "bit-packed field {field:?} of {ty:?} starts at non-byte-aligned bit offset {bit_offset}"
            ),
            Self::Overflow => f.write_str("type layout size computation overflowed"),
            Self::BudgetExhausted => f.write_str("type layout computation budget exhausted"),
        }
    }
}

impl std::error::Error for LayoutError {}

/// Concrete instantiated field/variant layout description for a nominal type (in `TermId`s).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum NominalLayoutIds {
    Struct(SmallVec<[TermId; 8]>),
    PackedStruct(SmallVec<[TermId; 8]>),
    BitPackedStruct(SmallVec<[TermId; 8]>),
    Union(SmallVec<[TermId; 8]>),
    Newtype(TermId),
    EnumUnit(usize),
    EnumSymbol,
    EnumFixedBits {
        width: u32,
        niche: Option<(u64, u64)>,
        exhaustive: bool,
    },
    EnumAggregate(Vec<SmallVec<[TermId; 4]>>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BitPackedFieldLayout {
    pub bit_offset: u32,
    pub bit_width: u32,
    pub restricted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BitPackedStructLayout {
    pub total_bits: u32,
    pub fields: Vec<BitPackedFieldLayout>,
    pub restricted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BitPackedError {
    Layout(LayoutError),
    UnsupportedField {
        field_index: usize,
        ty: TermId,
        reason: &'static str,
    },
    WidthOverflow,
}

impl From<LayoutError> for BitPackedError {
    fn from(err: LayoutError) -> Self {
        Self::Layout(err)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NicheScalar {
    Pointer,
    Int { bits: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Niche {
    pub path: SmallVec<[usize; 4]>,
    pub scalar: NicheScalar,
    pub start: u64,
    pub count: u64,
    pub needs_bool_widen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LayoutWithNiche {
    pub layout: TypeLayout,
    pub niche: Option<Niche>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TypeRepr {
    Standard,
    CAbi,
    BytePacked,
    BitPacked(u32),
    Transparent(TermId),
    TaglessEnum,
    TaggedEnum { tag_bits: u32, tag_offset: u64 },
    NicheEnum { niche_bits: u32 },
    CustomAligned(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldLookup {
    Index(usize),
    NotFound,
    Unavailable,
}

// ── Primitive Arithmetic Helpers ─────────────────────────────────────────────

#[inline]
fn charge(fuel: &mut usize, amount: usize) -> Result<(), LayoutError> {
    *fuel = fuel
        .checked_sub(amount)
        .ok_or(LayoutError::BudgetExhausted)?;
    Ok(())
}

#[inline]
pub fn align_up(value: u64, align: u64) -> Result<u64, LayoutError> {
    debug_assert!(align >= 1 && align.is_power_of_two());
    let rem = value % align;
    if rem == 0 {
        Ok(value)
    } else {
        value.checked_add(align - rem).ok_or(LayoutError::Overflow)
    }
}

pub fn integer_layout(bits: u32) -> Result<TypeLayout, LayoutError> {
    integer_layout_for_target(bits, None)
}

pub fn integer_layout_for_target(
    bits: u32,
    target: Option<TargetData>,
) -> Result<TypeLayout, LayoutError> {
    if bits == 0 {
        return Ok(TypeLayout { size: 0, align: 1 });
    }
    let raw_bytes = u64::from(bits).div_ceil(8);
    let align = if raw_bytes <= 4 {
        raw_bytes.checked_next_power_of_two().unwrap_or(4).max(1)
    } else if raw_bytes <= 8 {
        target.map_or(8, TargetData::i64_align)
    } else {
        target.map_or(16, TargetData::i128_align)
    };
    let size = align_up(raw_bytes, align)?;
    Ok(TypeLayout { size, align })
}

/// The storage alignment of a fixed LLVM vector follows the next power
/// of two of its byte width. Register width limits affect legalization,
/// not the offset of a vector inside a record or an optional payload.
pub fn fixed_vector_layout(element: TypeLayout, lanes: u64) -> Result<TypeLayout, LayoutError> {
    let width = element
        .size
        .checked_mul(lanes)
        .ok_or(LayoutError::Overflow)?;
    let align = width
        .checked_next_power_of_two()
        .ok_or(LayoutError::Overflow)?
        .max(element.align);
    Ok(TypeLayout {
        size: align_up(width, align)?,
        align,
    })
}

pub fn struct_layout(fields: &[TypeLayout]) -> Result<TypeLayout, LayoutError> {
    let mut offset = 0u64;
    let mut max_align = 1u64;
    for field in fields {
        offset = align_up(offset, field.align)?;
        offset = offset
            .checked_add(field.size)
            .ok_or(LayoutError::Overflow)?;
        max_align = max_align.max(field.align);
    }
    let size = align_up(offset, max_align)?;
    Ok(TypeLayout {
        size,
        align: max_align,
    })
}

pub fn union_layout(branches: &[TypeLayout]) -> Result<TypeLayout, LayoutError> {
    let mut max_size = 0u64;
    let mut max_align = 1u64;
    for branch in branches {
        max_size = max_size.max(branch.size);
        max_align = max_align.max(branch.align);
    }
    let size = align_up(max_size, max_align)?;
    Ok(TypeLayout {
        size,
        align: max_align,
    })
}

pub fn sum_tag_bits(branch_count: usize) -> Result<u32, LayoutError> {
    if branch_count <= 256 {
        Ok(8)
    } else if branch_count <= 65_536 {
        Ok(16)
    } else if u32::try_from(branch_count.saturating_sub(1)).is_ok() {
        Ok(32)
    } else {
        Err(LayoutError::Overflow)
    }
}

/// Discriminant representation for an `ErrorResult` row.
///
/// - **Closed error rows** (all error types statically known): compact local integer tag
///   (`u8` for `<= 255` errors, `u16` for `<= 65_535`, `u32` otherwise) for zero-bloat enum ABI.
/// - **Open / erased error rows** (`dyn` / `AnyError` / dynamic boundary): globally unique
///   128-bit `TypeId` tag stored as **8-byte aligned `2×u64`** (`size = 16, align = 8`), never
///   16-byte aligned `u128`, avoiding 24B -> 32B padding bloat with 8B-aligned payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorTagRepr {
    /// Compact local integer tag (`8`, `16`, or `32` bits; `0` = Ok, `1..=N` = error index).
    LocalCompact { bits: u32 },
    /// 128-bit global `TypeId` tag with 8-byte alignment (`[2 x u64]`; `(0, 0)` = Ok).
    OpenTypeId128Align8,
}

/// Physical layout of the 128-bit open/erased error `TypeId` tag: `2×u64` (`size = 16, align = 8`).
pub const OPEN_ERROR_TYPE_ID_TAG_LAYOUT: TypeLayout = TypeLayout { size: 16, align: 8 };

/// Returns `true` when an error-row member represents an open or type-erased boundary
/// (e.g. `dyn Error` / `AnyError` / wildcard domain marker) requiring a 128-bit global `TypeId` tag.
#[inline]
pub fn is_open_or_erased_error_member(pool: &crate::SemanticPool, err: TermId) -> bool {
    matches!(
        pool.view(err),
        TermData::TraitObject { .. } | TermData::DomainMarker(_)
    )
}

/// Classify the tag representation for a non-empty `ErrorResult` error row.
pub fn error_row_tag_repr(
    pool: &crate::SemanticPool,
    errors: &[TermId],
) -> Result<ErrorTagRepr, LayoutError> {
    if errors
        .iter()
        .any(|&e| is_open_or_erased_error_member(pool, e))
    {
        return Ok(ErrorTagRepr::OpenTypeId128Align8);
    }
    let branch_count = errors.len().checked_add(1).ok_or(LayoutError::Overflow)?;
    let bits = sum_tag_bits(branch_count)?;
    Ok(ErrorTagRepr::LocalCompact { bits })
}

/// Compute the layout and niche of an `ErrorResult` given its tag representation and branch layouts.
pub fn error_result_layout_with_tag(
    tag_repr: ErrorTagRepr,
    branch_count: usize,
    branches: &[TypeLayout],
) -> Result<LayoutWithNiche, LayoutError> {
    error_result_layout_with_tag_for_target(tag_repr, branch_count, branches, None)
}

pub fn error_result_layout_with_tag_for_target(
    tag_repr: ErrorTagRepr,
    branch_count: usize,
    branches: &[TypeLayout],
    target: Option<TargetData>,
) -> Result<LayoutWithNiche, LayoutError> {
    let (tag, niche) = match tag_repr {
        ErrorTagRepr::LocalCompact { bits } => (
            integer_layout_for_target(bits, target)?,
            tag_niche(branch_count, bits),
        ),
        ErrorTagRepr::OpenTypeId128Align8 => (
            TypeLayout {
                size: 16,
                align: target.map_or(8, TargetData::i64_align),
            },
            None,
        ),
    };
    let payload = union_layout(branches)?;
    let layout = struct_layout(&[tag, payload])?;
    Ok(LayoutWithNiche { layout, niche })
}

pub fn unit_enum_tag_bits(variant_count: usize) -> Result<u32, LayoutError> {
    if variant_count <= 1 {
        Ok(0)
    } else if variant_count <= 256 {
        Ok(8)
    } else if variant_count <= 65_536 {
        Ok(16)
    } else if u32::try_from(variant_count - 1).is_ok() {
        Ok(32)
    } else {
        Err(LayoutError::Overflow)
    }
}

fn no_niche(layout: TypeLayout) -> LayoutWithNiche {
    LayoutWithNiche {
        layout,
        niche: None,
    }
}

fn tag_niche(branch_count: usize, tag_bits: u32) -> Option<Niche> {
    if tag_bits == 0 || tag_bits >= 64 {
        return None;
    }
    let space = 1u64 << tag_bits;
    let used = branch_count as u64;
    (used < space).then(|| {
        let mut path = SmallVec::new();
        path.push(0);
        Niche {
            path,
            scalar: NicheScalar::Int { bits: tag_bits },
            start: used,
            count: space - used,
            needs_bool_widen: false,
        }
    })
}

fn pointer_layout(world: &impl LayoutWorld, ty: TermId) -> Result<TypeLayout, LayoutError> {
    let target = world.target().ok_or(LayoutError::TargetRequired)?;
    if target.pointer_bits() > MAX_BIT_WIDTH {
        return Err(LayoutError::Unsupported(ty));
    }
    integer_layout(target.pointer_bits())
}

// ── Normal-Form Structural Extractors (Role-Based, Zero Hardcoded Names) ─────

fn is_unresolved_layout_term(pool: &SemanticPool, t: TermId) -> bool {
    t == TermId::ANY_TYPE
        || matches!(
            pool.view(t),
            TermData::Bound { .. } | TermData::Rigid { .. } | TermData::Hole { .. }
        )
}

fn is_type_list_ty(world: &mut impl LayoutWorld, ty: TermId) -> bool {
    if ty == TermId::ANY_TYPE || ty == TermId::TYPE {
        return true;
    }
    let TermData::NormalForm {
        head,
        sort: Sort::Type,
        args: list_ty_args,
    } = world.pool().view(ty)
    else {
        return false;
    };
    world.normal_form_role(head) == Some(NormalFormRole::List)
        && list_ty_args.len() == 1
        && list_ty_args[0] == TermId::TYPE
}

/// Flatten a `meta.List<Type>` comptime value (`ValListConcat` or `ValNominal`
/// with `NormalFormRole::List`) into concrete element `TermId`s. Returns `false`
/// when `term` is not a list value. Elements may still be symbolic.
fn flatten_tuple_list_value(
    world: &mut impl LayoutWorld,
    term: TermId,
    out: &mut SmallVec<[TermId; 8]>,
    depth: u32,
) -> bool {
    if depth > 16 {
        return false;
    }
    match world.pool().view(term) {
        TermData::ValListConcat { ty, parts } => {
            if !is_type_list_ty(world, ty) {
                return false;
            }
            let part_vec: SmallVec<[TermId; 8]> = parts.into_iter().collect();
            for p in part_vec {
                match world.pool().view(p) {
                    TermData::ValListConcat { .. } | TermData::ValNominal { variant: None, .. } => {
                        if !flatten_tuple_list_value(world, p, out, depth + 1) {
                            return false;
                        }
                    }
                    _ => out.push(p),
                }
            }
            true
        }
        TermData::ValNominal {
            ty,
            variant: None,
            fields,
        } => {
            let TermData::NormalForm {
                head,
                sort: Sort::Type,
                args: list_ty_args,
            } = world.pool().view(ty)
            else {
                return false;
            };
            if world.normal_form_role(head) != Some(NormalFormRole::List) {
                return false;
            }
            if list_ty_args.len() != 1 || list_ty_args[0] != TermId::TYPE {
                return false;
            }
            for f in fields {
                out.push(f);
            }
            true
        }
        _ => false,
    }
}

/// Extract element types from `Tuple<...Es: meta.List<Type>>` via `NormalFormRole::List`.
///
/// Accepts the canonical single-slot `meta.List<Type>` value (`ValListConcat` or
/// `ValNominal` with `NormalFormRole::List`), as well as flattened positional
/// type arguments when the collector argument was not yet wrapped in a list term.
/// Rejects unresolved placeholders (`ANY_TYPE`, `Bound`, `Rigid`, `Hole`) with `None`.
pub(crate) fn extract_tuple_nf_elements(
    world: &mut impl LayoutWorld,
    args: &[TermId],
) -> Option<SmallVec<[TermId; 8]>> {
    let fields = tuple_storage_fields(world, args)?;
    fields
        .iter()
        .all(|&field| !is_unresolved_layout_term(world.pool(), field))
        .then_some(fields)
}

/// Project storage fields from the registered tuple representation without
/// requiring closed element layouts. Cleanup analysis also needs fields
/// containing generic parameters. This does not normalize the type head.
pub fn tuple_storage_fields(
    world: &mut impl LayoutWorld,
    args: &[TermId],
) -> Option<SmallVec<[TermId; 8]>> {
    let mut out = SmallVec::new();
    for &arg in args {
        if matches!(
            world.pool().view(arg),
            TermData::ValListConcat { .. } | TermData::ValNominal { variant: None, .. }
        ) {
            if !flatten_tuple_list_value(world, arg, &mut out, 0) {
                return None;
            }
        } else {
            out.push(arg);
        }
    }
    Some(out)
}

/// Extract `(elem_ty, len)` from `Array<T, N>` via `NormalFormRole::Array`.
pub fn extract_array_nf(pool: &SemanticPool, args: &[TermId]) -> Option<(TermId, u64)> {
    if args.len() != 2 {
        return None;
    }
    let elem = args[0];
    let len = match pool.view(args[1]) {
        TermData::ValInt(big) => big.to_u64()?,
        _ => return None,
    };
    Some((elem, len))
}

// ── Public Layout Entry Points ───────────────────────────────────────────────

pub fn compute_layout(
    world: &mut impl LayoutWorld,
    ty: TermId,
    fuel: &mut usize,
) -> Result<TypeLayout, LayoutError> {
    compute_layout_and_niche(world, ty, fuel).map(|r| r.layout)
}

pub fn compute_stride(
    world: &mut impl LayoutWorld,
    ty: TermId,
    fuel: &mut usize,
) -> Result<u64, LayoutError> {
    let layout = compute_layout(world, ty, fuel)?;
    align_up(layout.size, layout.align)
}

pub fn compute_has_niche(
    world: &mut impl LayoutWorld,
    ty: TermId,
    fuel: &mut usize,
) -> Result<bool, LayoutError> {
    let _ = compute_layout(world, ty, fuel)?;
    Ok(world.has_option_case_impl(ty))
}

pub fn compute_is_zst(
    world: &mut impl LayoutWorld,
    ty: TermId,
    fuel: &mut usize,
) -> Result<bool, LayoutError> {
    Ok(compute_layout(world, ty, fuel)?.size == 0)
}

pub fn compute_layout_and_niche(
    world: &mut impl LayoutWorld,
    ty: TermId,
    fuel: &mut usize,
) -> Result<LayoutWithNiche, LayoutError> {
    let mut visiting = SmallVec::<[TermId; 16]>::new();
    layout_with_niche_at(world, ty, 0, &mut visiting, fuel)
}

pub fn compute_bit_width(
    world: &mut impl LayoutWorld,
    ty: TermId,
    fuel: &mut usize,
) -> Result<u64, LayoutError> {
    let mut visiting = SmallVec::<[TermId; 16]>::new();
    bit_width_at(world, ty, 0, &mut visiting, fuel)
}

pub fn compute_field_offset(
    world: &mut impl LayoutWorld,
    ty: TermId,
    field: SymId,
    fuel: &mut usize,
) -> Result<u64, LayoutError> {
    compute_layout(world, ty, fuel)?;
    let data = world.pool().view(ty);
    match data {
        TermData::Record(fields) => {
            let Some(index) = fields.iter().position(|(name, _)| *name == field) else {
                return Err(LayoutError::UnknownField { ty, field });
            };
            let mut offset = 0u64;
            for (i, &(_, field_ty)) in fields.iter().enumerate() {
                let fl = compute_layout(world, field_ty, fuel)?;
                offset = align_up(offset, fl.align)?;
                if i == index {
                    return Ok(offset);
                }
                offset = offset.checked_add(fl.size).ok_or(LayoutError::Overflow)?;
            }
            Err(LayoutError::UnknownField { ty, field })
        }
        TermData::Nominal { decl, .. } => {
            let Some(def) = world.nominal_layout(ty, fuel)? else {
                return Err(LayoutError::Unresolved(ty));
            };
            let index = match world.nominal_field_index(ty, field, fuel)? {
                FieldLookup::Index(idx) => idx,
                FieldLookup::NotFound => return Err(LayoutError::UnknownField { ty, field }),
                FieldLookup::Unavailable => return Err(LayoutError::Unresolved(ty)),
            };
            match def {
                NominalLayoutIds::Struct(fields) => {
                    let mut offset = 0u64;
                    for (i, &field_ty) in fields.iter().enumerate() {
                        let fl = compute_layout(world, field_ty, fuel)?;
                        let field_align = fl
                            .align
                            .max(world.field_alignment(decl, i as u32).unwrap_or(1));
                        offset = align_up(offset, field_align)?;
                        if i == index {
                            return Ok(offset);
                        }
                        offset = offset.checked_add(fl.size).ok_or(LayoutError::Overflow)?;
                    }
                    Err(LayoutError::UnknownField { ty, field })
                }
                NominalLayoutIds::PackedStruct(fields) => {
                    let mut offset = 0u64;
                    for (i, &field_ty) in fields.iter().enumerate() {
                        let fl = compute_layout(world, field_ty, fuel)?;
                        if i == index {
                            return Ok(offset);
                        }
                        offset = offset.checked_add(fl.size).ok_or(LayoutError::Overflow)?;
                    }
                    Err(LayoutError::UnknownField { ty, field })
                }
                NominalLayoutIds::Union(fields) => {
                    if index < fields.len() {
                        // All fields of a union begin at byte offset 0.
                        Ok(0)
                    } else {
                        Err(LayoutError::UnknownField { ty, field })
                    }
                }
                NominalLayoutIds::BitPackedStruct(fields) => {
                    let bp =
                        bit_packed_struct_layout(world, &fields, fuel).map_err(|e| match e {
                            BitPackedError::Layout(le) => le,
                            BitPackedError::UnsupportedField { .. } => LayoutError::Unsupported(ty),
                            BitPackedError::WidthOverflow => LayoutError::Overflow,
                        })?;
                    let Some(bf) = bp.fields.get(index) else {
                        return Err(LayoutError::UnknownField { ty, field });
                    };
                    if bf.bit_offset % 8 != 0 {
                        return Err(LayoutError::UnalignedBitField {
                            ty,
                            field,
                            bit_offset: bf.bit_offset,
                        });
                    }
                    Ok(u64::from(bf.bit_offset / 8))
                }
                _ => Err(LayoutError::UnknownField { ty, field }),
            }
        }
        _ => Err(LayoutError::UnknownField { ty, field }),
    }
}

pub fn compute_needs_drop(
    world: &mut impl LayoutWorld,
    ty: TermId,
    fuel: &mut usize,
) -> Result<bool, LayoutError> {
    compute_layout(world, ty, fuel)?;
    let mut visiting = SmallVec::<[TermId; 16]>::new();
    needs_drop_at(world, ty, 0, &mut visiting, fuel)
}

pub fn bit_packed_struct_layout(
    world: &mut impl LayoutWorld,
    fields: &[TermId],
    fuel: &mut usize,
) -> Result<BitPackedStructLayout, BitPackedError> {
    let mut visiting = SmallVec::<[TermId; 16]>::new();
    bit_packed_struct_layout_at(world, fields, 0, &mut visiting, fuel)
}

// ── Internal Recursive Kernel ────────────────────────────────────────────────

fn fields_layout_with_niche(
    world: &mut impl LayoutWorld,
    fields: &[TermId],
    field_align_override: Option<crate::handles::DeclId>,
    depth: usize,
    visiting: &mut SmallVec<[TermId; 16]>,
    fuel: &mut usize,
) -> Result<LayoutWithNiche, LayoutError> {
    charge(fuel, fields.len())?;
    let mut offset = 0u64;
    let mut max_align = 1u64;
    let mut best: Option<(usize, Niche)> = None;
    for (index, &field_ty) in fields.iter().enumerate() {
        let fw = layout_with_niche_at(world, field_ty, depth, visiting, fuel)?;
        let fa = match field_align_override {
            Some(decl) => fw
                .layout
                .align
                .max(world.field_alignment(decl, index as u32).unwrap_or(1)),
            None => fw.layout.align,
        };
        offset = align_up(offset, fa)?;
        offset = offset
            .checked_add(fw.layout.size)
            .ok_or(LayoutError::Overflow)?;
        max_align = max_align.max(fa);
        if let Some(niche) = fw.niche
            && best
                .as_ref()
                .is_none_or(|(_, prev)| niche.count > prev.count)
        {
            best = Some((index, niche));
        }
    }
    let size = align_up(offset, max_align)?;
    let niche = best.map(|(index, mut n)| {
        n.path.insert(0, index);
        n
    });
    Ok(LayoutWithNiche {
        layout: TypeLayout {
            size,
            align: max_align,
        },
        niche,
    })
}

fn variant_payload_layout_with_niche(
    world: &mut impl LayoutWorld,
    fields: &[TermId],
    depth: usize,
    visiting: &mut SmallVec<[TermId; 16]>,
    fuel: &mut usize,
) -> Result<LayoutWithNiche, LayoutError> {
    if fields.len() == 1 {
        charge(fuel, 1)?;
        layout_with_niche_at(world, fields[0], depth, visiting, fuel)
    } else {
        fields_layout_with_niche(world, fields, None, depth, visiting, fuel)
    }
}

fn layout_with_niche_at(
    world: &mut impl LayoutWorld,
    ty: TermId,
    depth: usize,
    visiting: &mut SmallVec<[TermId; 16]>,
    fuel: &mut usize,
) -> Result<LayoutWithNiche, LayoutError> {
    charge(fuel, 1)?;
    if depth >= MAX_LAYOUT_DEPTH {
        return Err(LayoutError::BudgetExhausted);
    }
    if world.is_template_identity(ty) {
        return Ok(no_niche(TypeLayout { size: 8, align: 8 }));
    }

    let data = world.pool().view(ty);
    match data {
        TermData::Primitive(Primitive::Void | Primitive::Unit) => {
            Ok(no_niche(TypeLayout { size: 0, align: 1 }))
        }
        TermData::Primitive(Primitive::Never) => Ok(no_niche(TypeLayout { size: 0, align: 1 })),
        TermData::Primitive(Primitive::Bool) => Ok(LayoutWithNiche {
            layout: TypeLayout { size: 1, align: 1 },
            niche: Some(Niche {
                path: SmallVec::new(),
                scalar: NicheScalar::Int { bits: 8 },
                start: 2,
                count: 254,
                needs_bool_widen: true,
            }),
        }),
        TermData::Primitive(Primitive::Char) => Ok(LayoutWithNiche {
            layout: TypeLayout { size: 4, align: 4 },
            niche: Some(Niche {
                path: SmallVec::new(),
                scalar: NicheScalar::Int { bits: 32 },
                start: 0x11_0000,
                count: u64::from(u32::MAX) - 0x11_0000 + 1,
                needs_bool_widen: false,
            }),
        }),
        TermData::Primitive(Primitive::SizedInt { width, .. }) => Ok(no_niche(
            integer_layout_for_target(width.into(), world.target())?,
        )),
        TermData::Primitive(Primitive::I8 | Primitive::U8) => {
            Ok(no_niche(TypeLayout { size: 1, align: 1 }))
        }
        TermData::Primitive(Primitive::I16 | Primitive::U16 | Primitive::F16 | Primitive::Bf16) => {
            Ok(no_niche(TypeLayout { size: 2, align: 2 }))
        }
        TermData::Primitive(Primitive::I32 | Primitive::U32 | Primitive::F32) => {
            Ok(no_niche(TypeLayout { size: 4, align: 4 }))
        }
        TermData::Primitive(Primitive::I64 | Primitive::U64) => Ok(no_niche(TypeLayout {
            size: 8,
            align: world.target().map_or(8, TargetData::i64_align),
        })),
        TermData::Primitive(Primitive::F64) => Ok(no_niche(TypeLayout {
            size: 8,
            align: world.target().map_or(8, TargetData::f64_align),
        })),
        TermData::Primitive(Primitive::I128 | Primitive::U128) => Ok(no_niche(TypeLayout {
            size: 16,
            align: world.target().map_or(16, TargetData::i128_align),
        })),
        TermData::Primitive(Primitive::Isize | Primitive::Usize | Primitive::Continuation) => {
            Ok(no_niche(pointer_layout(world, ty)?))
        }
        TermData::Primitive(Primitive::Str | Primitive::Symbol) => {
            let ptr = pointer_layout(world, ty)?;
            let layout = struct_layout(&[ptr, ptr])?;
            let mut path = SmallVec::new();
            path.push(0);
            Ok(LayoutWithNiche {
                layout,
                niche: Some(Niche {
                    path,
                    scalar: NicheScalar::Pointer,
                    start: 0,
                    count: 1,
                    needs_bool_widen: false,
                }),
            })
        }
        TermData::Primitive(Primitive::BitVec(width)) => {
            if width > MAX_BIT_WIDTH {
                return Err(LayoutError::Unsupported(ty));
            }
            let layout = integer_layout_for_target(width, world.target())?;
            let storage_bits = layout.size * 8;
            let niche = if width > 0 && u64::from(width) < storage_bits && storage_bits <= 64 {
                let valid = 1u64 << width;
                let total = if storage_bits == 64 {
                    u64::MAX
                } else {
                    (1u64 << storage_bits) - 1
                };
                let count = total - valid + 1;
                Some(Niche {
                    path: SmallVec::new(),
                    scalar: NicheScalar::Int {
                        bits: storage_bits as u32,
                    },
                    start: valid,
                    count,
                    needs_bool_widen: false,
                })
            } else {
                None
            };
            Ok(LayoutWithNiche { layout, niche })
        }
        TermData::Primitive(p) if p.is_comptime_only() => Err(LayoutError::ComptimeOnly(ty)),
        TermData::DomainMarker(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::Lift(_)
        | TermData::CodeExpr { .. }
        | TermData::CodePattern { .. } => Err(LayoutError::ComptimeOnly(ty)),

        TermData::Pointer(_) | TermData::TraitObject { .. } => {
            let ptr = pointer_layout(world, ty)?;
            let wide = matches!(world.pool().view(ty), TermData::TraitObject { .. })
                || world.pool().borrowed_dyn_target(ty).is_some();
            let (layout, path) = if wide {
                (struct_layout(&[ptr, ptr])?, smallvec::smallvec![0])
            } else {
                (ptr, SmallVec::new())
            };
            Ok(LayoutWithNiche {
                layout,
                niche: Some(Niche {
                    path,
                    scalar: NicheScalar::Pointer,
                    start: 0,
                    count: 1,
                    needs_bool_widen: false,
                }),
            })
        }
        TermData::UnsafeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::AbiFunction { inner, .. } => {
            layout_with_niche_at(world, inner, depth + 1, visiting, fuel)
        }
        TermData::Function { params, .. } => {
            if params.iter().any(|p| p.sort != Sort::Runtime) {
                return Err(LayoutError::ComptimeOnly(ty));
            }
            let layout = pointer_layout(world, ty)?;
            Ok(LayoutWithNiche {
                layout,
                niche: Some(Niche {
                    path: SmallVec::new(),
                    scalar: NicheScalar::Pointer,
                    start: 0,
                    count: 1,
                    needs_bool_widen: false,
                }),
            })
        }
        TermData::Optional(inner) => {
            if inner == TermId::NEVER {
                return Ok(no_niche(TypeLayout { size: 0, align: 1 }));
            }
            let inner_l = layout_with_niche_at(world, inner, depth + 1, visiting, fuel)?;
            if world.has_option_case_impl(inner) {
                return Ok(no_niche(inner_l.layout));
            }
            let tag = TypeLayout { size: 1, align: 1 };
            let layout = struct_layout(&[tag, inner_l.layout])?;
            Ok(no_niche(layout))
        }
        TermData::ErrorResult { errors, result } => {
            if errors.is_empty() {
                return layout_with_niche_at(world, result, depth + 1, visiting, fuel);
            }
            let branch_count = errors.len() + 1;
            let tag_repr = error_row_tag_repr(world.pool(), &errors)?;
            let mut branches = SmallVec::<[TypeLayout; 8]>::with_capacity(branch_count);
            if result != TermId::NEVER {
                branches
                    .push(layout_with_niche_at(world, result, depth + 1, visiting, fuel)?.layout);
            }
            for &err in &errors {
                branches.push(layout_with_niche_at(world, err, depth + 1, visiting, fuel)?.layout);
            }
            error_result_layout_with_tag_for_target(
                tag_repr,
                branch_count,
                &branches,
                world.target(),
            )
        }
        TermData::Tuple(items) => {
            fields_layout_with_niche(world, &items, None, depth + 1, visiting, fuel)
        }
        TermData::Record(fields) => {
            let tys: SmallVec<[TermId; 8]> = fields.iter().map(|&(_, t)| t).collect();
            fields_layout_with_niche(world, &tys, None, depth + 1, visiting, fuel)
        }
        TermData::Closure { environment, .. } => {
            let ptr = pointer_layout(world, ty)?;
            let mut layouts = SmallVec::<[TypeLayout; 8]>::with_capacity(1 + environment.len());
            layouts.push(ptr);
            for &cap in &environment {
                layouts.push(layout_with_niche_at(world, cap, depth + 1, visiting, fuel)?.layout);
            }
            let layout = struct_layout(&layouts)?;
            let mut path = SmallVec::new();
            path.push(0);
            Ok(LayoutWithNiche {
                layout,
                niche: Some(Niche {
                    path,
                    scalar: NicheScalar::Pointer,
                    start: 0,
                    count: 1,
                    needs_bool_widen: false,
                }),
            })
        }
        TermData::RefinedCallback { base, .. } => {
            layout_with_niche_at(world, base, depth + 1, visiting, fuel)
        }
        TermData::ContextualClosure { context, signature } => {
            let ptr = pointer_layout(world, ty)?;
            let mut layouts = SmallVec::<[TypeLayout; 8]>::new();
            layouts.push(ptr);
            if world.pool().borrowed_dyn_target(signature).is_some() {
                layouts.push(ptr);
            }
            if let TermData::ClosureContextValue(env) | TermData::Tuple(env) =
                world.pool().view(context)
            {
                let caps: SmallVec<[TermId; 8]> = env.into_iter().collect();
                for cap in caps {
                    layouts
                        .push(layout_with_niche_at(world, cap, depth + 1, visiting, fuel)?.layout);
                }
            }
            let layout = struct_layout(&layouts)?;
            Ok(no_niche(layout))
        }
        TermData::NormalForm {
            head,
            sort: Sort::Type,
            args,
        } => match world.normal_form_role(head) {
            Some(NormalFormRole::List) => Err(LayoutError::ComptimeOnly(ty)),
            Some(NormalFormRole::Tuple) => {
                if let Some(elems) = extract_tuple_nf_elements(world, &args) {
                    fields_layout_with_niche(world, &elems, None, depth + 1, visiting, fuel)
                } else {
                    Err(LayoutError::Unresolved(ty))
                }
            }
            Some(NormalFormRole::Array) => {
                let Some((elem, len)) = extract_array_nf(world.pool(), &args) else {
                    return Err(LayoutError::Unresolved(ty));
                };
                let elem_l = layout_with_niche_at(world, elem, depth + 1, visiting, fuel)?;
                let stride = align_up(elem_l.layout.size, elem_l.layout.align)?;
                let total = stride.checked_mul(len).ok_or(LayoutError::Overflow)?;
                let niche = if len > 0 {
                    elem_l.niche.map(|mut n| {
                        n.path.insert(0, 0);
                        n
                    })
                } else {
                    None
                };
                Ok(LayoutWithNiche {
                    layout: TypeLayout {
                        size: total,
                        align: elem_l.layout.align,
                    },
                    niche,
                })
            }
            Some(NormalFormRole::MaybeUninitStorage) => {
                if args.len() != 1 {
                    return Err(LayoutError::Unsupported(ty));
                }
                let inner = layout_with_niche_at(world, args[0], depth + 1, visiting, fuel)?;
                // MaybeUninit may hold uninitialized bits -> never exposes a niche!
                Ok(no_niche(inner.layout))
            }
            Some(NormalFormRole::ManuallyDropStorage) => {
                if args.len() != 1 {
                    return Err(LayoutError::Unsupported(ty));
                }
                layout_with_niche_at(world, args[0], depth + 1, visiting, fuel)
            }
            Some(NormalFormRole::SimdVector) => {
                let Some((elem, len)) = extract_array_nf(world.pool(), &args) else {
                    return Err(LayoutError::Unresolved(ty));
                };
                let elem_l = layout_with_niche_at(world, elem, depth + 1, visiting, fuel)?;
                Ok(no_niche(fixed_vector_layout(elem_l.layout, len)?))
            }
            _ => Err(LayoutError::Unsupported(ty)),
        },
        TermData::Nominal { decl, .. } => {
            if visiting.contains(&ty) {
                return Err(LayoutError::Cycle(ty));
            }
            let Some(def) = world.nominal_layout(ty, fuel)? else {
                return Err(LayoutError::Unresolved(ty));
            };
            visiting.push(ty);
            let decl_align = world.declaration_alignment(decl);
            let res = match def {
                NominalLayoutIds::Struct(fields) => {
                    let mut out = fields_layout_with_niche(
                        world,
                        &fields,
                        Some(decl),
                        depth + 1,
                        visiting,
                        fuel,
                    )?;
                    if let Some(explicit) = decl_align
                        && explicit > out.layout.align
                    {
                        out.layout.align = explicit;
                        out.layout.size = align_up(out.layout.size, explicit)?;
                    }
                    Ok(out)
                }
                NominalLayoutIds::PackedStruct(fields) => {
                    let mut total = 0u64;
                    for &f in &fields {
                        let fl = layout_with_niche_at(world, f, depth + 1, visiting, fuel)?.layout;
                        total = total.checked_add(fl.size).ok_or(LayoutError::Overflow)?;
                    }
                    Ok(no_niche(TypeLayout {
                        size: total,
                        align: 1,
                    }))
                }
                NominalLayoutIds::BitPackedStruct(fields) => {
                    let bp = bit_packed_struct_layout_at(world, &fields, depth + 1, visiting, fuel)
                        .map_err(|e| match e {
                            BitPackedError::Layout(le) => le,
                            BitPackedError::UnsupportedField { .. } => LayoutError::Unsupported(ty),
                            BitPackedError::WidthOverflow => LayoutError::Overflow,
                        })?;
                    let layout = integer_layout_for_target(bp.total_bits, world.target())?;
                    Ok(no_niche(layout))
                }
                NominalLayoutIds::Union(fields) => {
                    let mut max_size = 0u64;
                    let mut max_align = 1u64;
                    for (i, &f) in fields.iter().enumerate() {
                        let fl = layout_with_niche_at(world, f, depth + 1, visiting, fuel)?.layout;
                        let field_align = fl
                            .align
                            .max(world.field_alignment(decl, i as u32).unwrap_or(1));
                        max_size = max_size.max(fl.size);
                        max_align = max_align.max(field_align);
                    }
                    if let Some(explicit) = decl_align
                        && explicit > max_align
                    {
                        max_align = explicit;
                    }
                    let size = align_up(max_size, max_align)?;
                    // Untagged unions have unknown active fields and never expose a niche.
                    Ok(no_niche(TypeLayout {
                        size,
                        align: max_align,
                    }))
                }
                NominalLayoutIds::Newtype(repr) => {
                    let mut out = layout_with_niche_at(world, repr, depth + 1, visiting, fuel)?;
                    if let Some(explicit) = decl_align
                        && explicit > out.layout.align
                    {
                        out.layout.align = explicit;
                        out.layout.size = align_up(out.layout.size, explicit)?;
                    }
                    Ok(out)
                }
                NominalLayoutIds::EnumUnit(count) => {
                    let bits = unit_enum_tag_bits(count)?;
                    let mut layout = integer_layout_for_target(bits, world.target())?;
                    if let Some(explicit) = decl_align
                        && explicit > layout.align
                    {
                        layout.align = explicit;
                        layout.size = align_up(layout.size, explicit)?;
                    }
                    let niche = if bits > 0 {
                        tag_niche(count, bits).map(|mut n| {
                            n.path.clear();
                            n
                        })
                    } else {
                        None
                    };
                    Ok(LayoutWithNiche { layout, niche })
                }
                NominalLayoutIds::EnumSymbol => {
                    let mut out =
                        layout_with_niche_at(world, TermId::SYMBOL, depth + 1, visiting, fuel)?;
                    if let Some(explicit) = decl_align
                        && explicit > out.layout.align
                    {
                        out.layout.align = explicit;
                        out.layout.size = align_up(out.layout.size, explicit)?;
                    }
                    Ok(out)
                }
                NominalLayoutIds::EnumFixedBits { width, niche, .. } => {
                    if width > MAX_BIT_WIDTH {
                        Err(LayoutError::Unsupported(ty))
                    } else {
                        let mut layout = integer_layout_for_target(width, world.target())?;
                        let niche_bits = (layout.size * 8) as u32;
                        if let Some(explicit) = decl_align
                            && explicit > layout.align
                        {
                            layout.align = explicit;
                            layout.size = align_up(layout.size, explicit)?;
                        }
                        let niche = niche.map(|(start, count)| Niche {
                            path: SmallVec::new(),
                            scalar: NicheScalar::Int { bits: niche_bits },
                            start,
                            count,
                            needs_bool_widen: false,
                        });
                        Ok(LayoutWithNiche { layout, niche })
                    }
                }
                NominalLayoutIds::EnumAggregate(variants) => {
                    let mut layout = if variants.is_empty() {
                        TypeLayout { size: 0, align: 1 }
                    } else if variants.len() == 1 {
                        variant_payload_layout_with_niche(
                            world,
                            &variants[0],
                            depth + 1,
                            visiting,
                            fuel,
                        )?
                        .layout
                    } else {
                        let tag_bits = sum_tag_bits(variants.len())?;
                        let tag = integer_layout_for_target(tag_bits, world.target())?;
                        let mut payloads =
                            SmallVec::<[TypeLayout; 8]>::with_capacity(variants.len());
                        for v in &variants {
                            payloads.push(
                                variant_payload_layout_with_niche(
                                    world,
                                    v,
                                    depth + 1,
                                    visiting,
                                    fuel,
                                )?
                                .layout,
                            );
                        }
                        let payload = union_layout(&payloads)?;
                        struct_layout(&[tag, payload])?
                    };
                    if let Some(explicit) = decl_align
                        && explicit > layout.align
                    {
                        layout.align = explicit;
                        layout.size = align_up(layout.size, explicit)?;
                    }
                    Ok(no_niche(layout))
                }
            };
            visiting.pop();
            res
        }
        _ => Err(LayoutError::Unresolved(ty)),
    }
}

fn bit_width_at(
    world: &mut impl LayoutWorld,
    ty: TermId,
    depth: usize,
    visiting: &mut SmallVec<[TermId; 16]>,
    fuel: &mut usize,
) -> Result<u64, LayoutError> {
    charge(fuel, 1)?;
    if depth >= MAX_LAYOUT_DEPTH {
        return Err(LayoutError::BudgetExhausted);
    }
    if world.is_template_identity(ty) {
        return Ok(64);
    }
    match world.pool().view(ty) {
        TermData::Primitive(Primitive::Void | Primitive::Unit) => Ok(0),
        TermData::Primitive(Primitive::Bool) => Ok(1),
        TermData::Primitive(Primitive::Char) => Ok(32),
        TermData::Primitive(Primitive::SizedInt { width, .. }) => Ok(width.into()),
        TermData::Primitive(Primitive::I8 | Primitive::U8) => Ok(8),
        TermData::Primitive(Primitive::I16 | Primitive::U16 | Primitive::F16 | Primitive::Bf16) => {
            Ok(16)
        }
        TermData::Primitive(Primitive::I32 | Primitive::U32 | Primitive::F32) => Ok(32),
        TermData::Primitive(Primitive::I64 | Primitive::U64 | Primitive::F64) => Ok(64),
        TermData::Primitive(Primitive::I128 | Primitive::U128) => Ok(128),
        TermData::Primitive(Primitive::Isize | Primitive::Usize) => Ok(u64::from(
            world
                .target()
                .ok_or(LayoutError::TargetRequired)?
                .pointer_bits(),
        )),
        TermData::Primitive(Primitive::BitVec(w)) => {
            if w > MAX_BIT_WIDTH {
                Err(LayoutError::Unsupported(ty))
            } else {
                Ok(u64::from(w))
            }
        }
        TermData::Primitive(Primitive::Never) => Err(LayoutError::Unsupported(ty)),
        TermData::Primitive(p) if p.is_comptime_only() => Err(LayoutError::ComptimeOnly(ty)),
        TermData::DomainMarker(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::Lift(_) => Err(LayoutError::ComptimeOnly(ty)),
        TermData::Pointer(_) if world.pool().borrowed_dyn_target(ty).is_some() => Ok(2
            * u64::from(
                world
                    .target()
                    .ok_or(LayoutError::TargetRequired)?
                    .pointer_bits(),
            )),
        TermData::Pointer(_) => Ok(u64::from(
            world
                .target()
                .ok_or(LayoutError::TargetRequired)?
                .pointer_bits(),
        )),
        TermData::UnsafeFunction(inner)
        | TermData::PureFunction(inner)
        | TermData::AbiFunction { inner, .. } => {
            bit_width_at(world, inner, depth + 1, visiting, fuel)
        }
        TermData::Function { params, .. } => {
            if params.iter().any(|p| p.sort != Sort::Runtime) {
                Err(LayoutError::ComptimeOnly(ty))
            } else {
                Ok(u64::from(
                    world
                        .target()
                        .ok_or(LayoutError::TargetRequired)?
                        .pointer_bits(),
                ))
            }
        }
        TermData::Nominal { .. } => {
            if visiting.contains(&ty) {
                return Err(LayoutError::Cycle(ty));
            }
            let Some(def) = world.nominal_layout(ty, fuel)? else {
                return Err(LayoutError::Unresolved(ty));
            };
            visiting.push(ty);
            let res: Result<Option<u64>, LayoutError> = match def {
                NominalLayoutIds::BitPackedStruct(fields) => {
                    bit_packed_struct_layout_at(world, &fields, depth + 1, visiting, fuel)
                        .map(|bp| Some(u64::from(bp.total_bits)))
                        .map_err(|e| match e {
                            BitPackedError::Layout(le) => le,
                            BitPackedError::UnsupportedField { .. } => LayoutError::Unsupported(ty),
                            BitPackedError::WidthOverflow => LayoutError::Overflow,
                        })
                }
                NominalLayoutIds::EnumFixedBits { width, .. } => {
                    if width > MAX_BIT_WIDTH {
                        Err(LayoutError::Unsupported(ty))
                    } else {
                        Ok(Some(u64::from(width)))
                    }
                }
                NominalLayoutIds::EnumUnit(count) => {
                    Ok(Some(u64::from(unit_enum_tag_bits(count)?)))
                }
                NominalLayoutIds::Newtype(repr) => {
                    bit_width_at(world, repr, depth + 1, visiting, fuel).map(Some)
                }
                _ => Ok(None),
            };
            visiting.pop();
            match res? {
                Some(bits) => Ok(bits),
                None => {
                    let l = layout_with_niche_at(world, ty, depth, visiting, fuel)?.layout;
                    l.size.checked_mul(8).ok_or(LayoutError::Overflow)
                }
            }
        }
        _ => {
            let l = layout_with_niche_at(world, ty, depth, visiting, fuel)?.layout;
            l.size.checked_mul(8).ok_or(LayoutError::Overflow)
        }
    }
}

fn bit_packed_struct_layout_at(
    world: &mut impl LayoutWorld,
    fields: &[TermId],
    depth: usize,
    visiting: &mut SmallVec<[TermId; 16]>,
    fuel: &mut usize,
) -> Result<BitPackedStructLayout, BitPackedError> {
    let mut bit_offset = 0u32;
    let mut out_fields = Vec::with_capacity(fields.len());
    let mut any_restricted = false;

    for (index, &field_ty) in fields.iter().enumerate() {
        let (width, restricted) = match world.pool().view(field_ty) {
            TermData::Primitive(Primitive::Bool) => (1u32, false),
            TermData::Primitive(Primitive::SizedInt { width, .. }) => (width.into(), false),
            TermData::Primitive(Primitive::I8 | Primitive::U8) => (8, false),
            TermData::Primitive(
                Primitive::I16 | Primitive::U16 | Primitive::F16 | Primitive::Bf16,
            ) => (16, false),
            TermData::Primitive(Primitive::I32 | Primitive::U32 | Primitive::F32) => (32, false),
            TermData::Primitive(Primitive::Char) => (32, true),
            TermData::Primitive(Primitive::I64 | Primitive::U64 | Primitive::F64) => (64, false),
            TermData::Primitive(Primitive::I128 | Primitive::U128) => (128, false),
            TermData::Primitive(Primitive::BitVec(w)) if w <= MAX_BIT_WIDTH => (w, false),
            TermData::Nominal { .. } => {
                if visiting.contains(&field_ty) {
                    return Err(BitPackedError::Layout(LayoutError::Cycle(field_ty)));
                }
                if world.nominal_implements_drop(field_ty, fuel)? == Some(true) {
                    return Err(BitPackedError::UnsupportedField {
                        field_index: index,
                        ty: field_ty,
                        reason: "types implementing `Drop` are not allowed in bit-packed structs",
                    });
                }
                let Some(def) = world.nominal_layout(field_ty, fuel)? else {
                    return Err(BitPackedError::Layout(LayoutError::Unresolved(field_ty)));
                };
                match def {
                    NominalLayoutIds::EnumFixedBits {
                        width, exhaustive, ..
                    } => (width, !exhaustive),
                    NominalLayoutIds::Newtype(inner) => {
                        visiting.push(field_ty);
                        let sub_bp =
                            bit_packed_struct_layout_at(world, &[inner], depth + 1, visiting, fuel);
                        visiting.pop();
                        let sub_bp = sub_bp?;
                        (sub_bp.total_bits, sub_bp.restricted)
                    }
                    NominalLayoutIds::BitPackedStruct(sub) => {
                        visiting.push(field_ty);
                        let sub_bp =
                            bit_packed_struct_layout_at(world, &sub, depth + 1, visiting, fuel);
                        visiting.pop();
                        let sub_bp = sub_bp?;
                        (sub_bp.total_bits, sub_bp.restricted)
                    }
                    _ => {
                        return Err(BitPackedError::UnsupportedField {
                            field_index: index,
                            ty: field_ty,
                            reason: "only integers, bool, char, floats, BitVec, POD newtypes, fixed-bit enums, and nested bit-packed structs are allowed",
                        });
                    }
                }
            }
            _ => {
                return Err(BitPackedError::UnsupportedField {
                    field_index: index,
                    ty: field_ty,
                    reason: "unsupported field type in bit-packed struct",
                });
            }
        };
        let next = bit_offset
            .checked_add(width)
            .ok_or(BitPackedError::WidthOverflow)?;
        if next > MAX_BIT_WIDTH {
            return Err(BitPackedError::WidthOverflow);
        }
        out_fields.push(BitPackedFieldLayout {
            bit_offset,
            bit_width: width,
            restricted,
        });
        bit_offset = next;
        any_restricted |= restricted;
    }

    Ok(BitPackedStructLayout {
        total_bits: bit_offset,
        fields: out_fields,
        restricted: any_restricted,
    })
}

fn needs_drop_at(
    world: &mut impl LayoutWorld,
    ty: TermId,
    depth: usize,
    visiting: &mut SmallVec<[TermId; 16]>,
    fuel: &mut usize,
) -> Result<bool, LayoutError> {
    charge(fuel, 1)?;
    if depth >= MAX_LAYOUT_DEPTH {
        return Err(LayoutError::BudgetExhausted);
    }
    match world.pool().view(ty) {
        TermData::Primitive(p) if p.is_comptime_only() => Err(LayoutError::ComptimeOnly(ty)),
        TermData::DomainMarker(_)
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::Lift(_) => Err(LayoutError::ComptimeOnly(ty)),

        TermData::Primitive(Primitive::Continuation) => Ok(true),
        TermData::Primitive(_)
        | TermData::Pointer(_)
        | TermData::Function { .. }
        | TermData::UnsafeFunction(_)
        | TermData::PureFunction(_)
        | TermData::AbiFunction { .. } => Ok(false),

        TermData::TraitObject { .. } => Ok(true),
        TermData::Optional(inner) => {
            if inner == TermId::NEVER {
                Ok(false)
            } else {
                needs_drop_at(world, inner, depth + 1, visiting, fuel)
            }
        }
        TermData::ErrorResult { errors, result } => {
            if result != TermId::NEVER && needs_drop_at(world, result, depth + 1, visiting, fuel)? {
                return Ok(true);
            }
            for &err in &errors {
                if needs_drop_at(world, err, depth + 1, visiting, fuel)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        TermData::Tuple(items) => {
            for &item in &items {
                if needs_drop_at(world, item, depth + 1, visiting, fuel)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        TermData::Record(fields) => {
            for &(_, fty) in &fields {
                if needs_drop_at(world, fty, depth + 1, visiting, fuel)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        TermData::Closure { environment, .. } => {
            for &cap in &environment {
                if needs_drop_at(world, cap, depth + 1, visiting, fuel)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        TermData::NormalForm {
            head,
            sort: Sort::Type,
            args,
        } => match world.normal_form_role(head) {
            Some(NormalFormRole::List) => Err(LayoutError::ComptimeOnly(ty)),
            Some(
                NormalFormRole::MaybeUninitStorage
                | NormalFormRole::ManuallyDropStorage
                | NormalFormRole::SimdVector,
            ) => Ok(false),
            Some(NormalFormRole::Tuple) => {
                if let Some(elems) = extract_tuple_nf_elements(world, &args) {
                    for elem in elems {
                        if needs_drop_at(world, elem, depth + 1, visiting, fuel)? {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                } else {
                    Err(LayoutError::Unresolved(ty))
                }
            }
            Some(NormalFormRole::Array) => {
                if let Some((elem, len)) = extract_array_nf(world.pool(), &args) {
                    if len == 0 {
                        Ok(false)
                    } else {
                        needs_drop_at(world, elem, depth + 1, visiting, fuel)
                    }
                } else {
                    Err(LayoutError::Unresolved(ty))
                }
            }
            _ => Err(LayoutError::Unsupported(ty)),
        },
        TermData::Nominal { .. } => {
            if visiting.contains(&ty) {
                return Err(LayoutError::Cycle(ty));
            }
            if world.nominal_implements_drop(ty, fuel)? == Some(true) {
                return Ok(true);
            }
            let Some(def) = world.nominal_layout(ty, fuel)? else {
                return Err(LayoutError::Unresolved(ty));
            };
            visiting.push(ty);
            let res = match def {
                NominalLayoutIds::Struct(fields)
                | NominalLayoutIds::PackedStruct(fields)
                | NominalLayoutIds::BitPackedStruct(fields) => {
                    let mut needs = false;
                    for &f in &fields {
                        if needs_drop_at(world, f, depth + 1, visiting, fuel)? {
                            needs = true;
                            break;
                        }
                    }
                    Ok(needs)
                }
                NominalLayoutIds::Union(_) => Ok(false),
                NominalLayoutIds::Newtype(repr) => {
                    needs_drop_at(world, repr, depth + 1, visiting, fuel)
                }
                NominalLayoutIds::EnumUnit(_)
                | NominalLayoutIds::EnumSymbol
                | NominalLayoutIds::EnumFixedBits { .. } => Ok(false),
                NominalLayoutIds::EnumAggregate(variants) => {
                    let mut needs = false;
                    'outer: for v in &variants {
                        for &f in v {
                            if needs_drop_at(world, f, depth + 1, visiting, fuel)? {
                                needs = true;
                                break 'outer;
                            }
                        }
                    }
                    Ok(needs)
                }
            };
            visiting.pop();
            res
        }
        _ => Err(LayoutError::Unresolved(ty)),
    }
}

#[cfg(test)]
mod error_row_layout_tests {
    use super::*;
    use crate::handles::{DeclId, ThreadId};
    use crate::pool::SemanticPool;
    use crate::term::TermKey;

    #[test]
    fn closed_error_row_uses_compact_local_tag() {
        let pool = SemanticPool::new();
        let tid = ThreadId(0);
        let err_a = pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: DeclId(100),
                args: &[],
            },
        );
        let err_b = pool.intern_term(
            tid,
            &TermKey::Nominal {
                decl: DeclId(101),
                args: &[],
            },
        );

        assert_eq!(
            error_row_tag_repr(&pool, &[err_a]).unwrap(),
            ErrorTagRepr::LocalCompact { bits: 8 }
        );
        assert_eq!(
            error_row_tag_repr(&pool, &[err_a, err_b]).unwrap(),
            ErrorTagRepr::LocalCompact { bits: 8 }
        );

        // 256 errors + 1 Ok = 257 branches -> 16-bit local tag.
        let many: Vec<TermId> = (0..256)
            .map(|i| {
                pool.intern_term(
                    tid,
                    &TermKey::Nominal {
                        decl: DeclId(1000 + i),
                        args: &[],
                    },
                )
            })
            .collect();
        assert_eq!(
            error_row_tag_repr(&pool, &many).unwrap(),
            ErrorTagRepr::LocalCompact { bits: 16 }
        );

        // Closed `!ErrA u8` (1B payload): `{ i8, [1 x i8] }` = 2B, align 1.
        let l_u8 = error_result_layout_with_tag(
            ErrorTagRepr::LocalCompact { bits: 8 },
            2,
            &[
                TypeLayout { size: 1, align: 1 },
                TypeLayout { size: 1, align: 1 },
            ],
        )
        .unwrap();
        assert_eq!(l_u8.layout, TypeLayout { size: 2, align: 1 });

        // Closed `!ErrA u32` (4B payload): `{ i8, [1 x i32] }` = 8B, align 4.
        let l_u32 = error_result_layout_with_tag(
            ErrorTagRepr::LocalCompact { bits: 8 },
            2,
            &[
                TypeLayout { size: 4, align: 4 },
                TypeLayout { size: 1, align: 1 },
            ],
        )
        .unwrap();
        assert_eq!(l_u32.layout, TypeLayout { size: 8, align: 4 });

        // Closed `!ErrA u64` (8B payload): `{ i8, [1 x i64] }` = 16B, align 8.
        let l_u64 = error_result_layout_with_tag(
            ErrorTagRepr::LocalCompact { bits: 8 },
            2,
            &[
                TypeLayout { size: 8, align: 8 },
                TypeLayout { size: 1, align: 1 },
            ],
        )
        .unwrap();
        assert_eq!(l_u64.layout, TypeLayout { size: 16, align: 8 });
    }

    #[test]
    fn open_erased_error_row_uses_align8_128bit_type_id_tag_without_32b_padding() {
        let pool = SemanticPool::new();
        let tid = ThreadId(0);
        let dyn_err = pool.intern_term(
            tid,
            &TermKey::TraitObject {
                interface: DeclId(200),
                args: &[],
            },
        );
        assert_eq!(
            error_row_tag_repr(&pool, &[dyn_err]).unwrap(),
            ErrorTagRepr::OpenTypeId128Align8
        );

        // 2×u64 tag (16B, align 8) + u64 payload (8B, align 8) => 24B, align 8
        // (avoids 24B -> 32B padding bloat caused by 16B-aligned u128!).
        let l_open_u64 = error_result_layout_with_tag(
            ErrorTagRepr::OpenTypeId128Align8,
            2,
            &[TypeLayout { size: 8, align: 8 }],
        )
        .unwrap();
        assert_eq!(l_open_u64.layout, TypeLayout { size: 24, align: 8 });
        assert!(l_open_u64.niche.is_none());
    }
}
