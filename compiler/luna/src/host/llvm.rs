mod atomics;
mod attributes;
mod bfloat;
mod bits;
mod bitvec_opt_bridge;
mod callables;
mod cleanup;
mod closures;
mod continuations;
mod control;
mod defaults;
mod dyn_interfaces;
mod effects;
mod entry;
mod enums;
mod errors;
mod frames;
mod half_fma;
mod memory;
mod named_calls;
mod optional;
mod platform;

use bits::bit_width;

mod decimal;
mod pattern_dag;
mod patterns;
mod pointers;
mod records;
mod strings;
mod text_queries;
mod x86;

use nir::program::{Expr, ExprKind as K, Function, IntegerOp as Op, Literal, LocalId};
use nir::{Primitive as P, Sort, Term};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
struct ErrorResultLayout {
    branches: Vec<(Option<Term>, Ty)>,
    tag_bits: u32,
    payload_size: u64,
    payload_align: u64,
}

impl ErrorResultLayout {
    fn new(branches: Vec<(Option<Term>, Ty)>, pointer_bits: u32) -> Result<Self, String> {
        let tag_bits = nir::layout::sum_tag_bits(branches.len()).map_err(|e| e.to_string())?;
        let mut fuel = MAX_LAYOUT_NODES;
        let mut branch_layouts = Vec::with_capacity(branches.len());
        for (_, ty) in &branches {
            branch_layouts.push(ty.storage_layout_at(pointer_bits, 0, &mut fuel)?);
        }
        let payload = nir::layout::union_layout(&branch_layouts).map_err(|e| e.to_string())?;
        if !matches!(payload.align, 1 | 2 | 4 | 8 | 16) || payload.size % payload.align != 0 {
            return Err("unsupported host error union payload alignment".into());
        }
        Ok(Self {
            branches,
            tag_bits,
            payload_size: payload.size,
            payload_align: payload.align,
        })
    }
}

fn sum_union_llvm(tag_bits: u32, payload_size: u64, payload_align: u64) -> String {
    if payload_size == 0 {
        format!("{{ i{tag_bits}, {{}} }}")
    } else {
        let count = payload_size / payload_align;
        let element_bits = payload_align * 8;
        format!("{{ i{tag_bits}, [{count} x i{element_bits}] }}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NicheEncoding {
    llvm_path: Vec<usize>,
    scalar: nir::layout::NicheScalar,
    start: u64,
    widened_bool: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OptionalLayout {
    payload: Ty,
    niche: Option<NicheEncoding>,
    carrier: Ty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BitPackedField {
    bit_offset: u32,
    bit_width: u32,
    ty: Ty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BitPackedLayout {
    total_bits: u32,
    fields: Vec<BitPackedField>,
}

struct BitPackedPointerChain<'a> {
    base_pointer: &'a Expr,
    base_pointee_ty: &'a Term,
    bit_offset: u32,
    bit_width: u32,
    field_ty: Ty,
    unaligned: bool,
    volatile: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AlignedRecordLayout {
    fields: Vec<Ty>,
    llvm_members: Vec<String>,
    field_llvm_indices: Vec<usize>,
    size: u64,
    align: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ty {
    Unit,
    Optional(std::sync::Arc<OptionalLayout>),
    ErrorResult(std::sync::Arc<ErrorResultLayout>),
    Bool,
    String,
    Symbol,
    Int(u32, bool),
    Float16,
    BFloat16,
    Float32,
    Float64,
    // A target representation only: IIR validation retains full function types.
    // Capturing environments and foreign ABIs do not use this representation.
    FunctionPointer,
    Closure(std::sync::Arc<Vec<Ty>>),
    TraitObject,
    TraitObjectClosure(std::sync::Arc<Vec<Ty>>),
    // Table-local identity tags are not callable machine addresses.
    TemplateIdentity(std::sync::Arc<Term>),
    Enum(std::sync::Arc<enums::EnumLayout>),
    // Data addresses have no recursive physical pointee. Each access obtains
    // its layout from the checked logical IIR type, preserving nominal identity.
    Pointer,
    Record(std::sync::Arc<Vec<Ty>>),
    AlignedRecord(std::sync::Arc<AlignedRecordLayout>),
    PackedRecord(std::sync::Arc<Vec<Ty>>),
    BitPackedRecord(std::sync::Arc<BitPackedLayout>),
    RawStorage {
        size: u64,
        align: u64,
    },
    Array {
        elem: Box<Ty>,
        len: usize,
        elem_size: u64,
        align: u64,
    },
    Aligned {
        inner: Box<Ty>,
        size: u64,
        align: u64,
        pad_bytes: u64,
    },
}

impl Ty {
    fn llvm(&self) -> String {
        match self {
            Self::Optional(opt) => {
                if opt.niche.is_some() {
                    opt.carrier.llvm()
                } else {
                    format!(
                        "{{ i1, {} }}",
                        if opt.payload == Ty::Unit {
                            "{}".into()
                        } else {
                            opt.payload.llvm()
                        }
                    )
                }
            }
            Self::ErrorResult(layout) => {
                sum_union_llvm(layout.tag_bits, layout.payload_size, layout.payload_align)
            }
            Self::Enum(layout) => match &layout.repr {
                enums::EnumRepr::Symbol(_) => Self::String.llvm(),
                enums::EnumRepr::FixedBits { width, .. } => format!("i{width}"),
                enums::EnumRepr::Unit { width } => {
                    if *width == 0 {
                        "{}".into()
                    } else {
                        format!("i{width}")
                    }
                }
                enums::EnumRepr::SingleVariant { carrier, .. } => {
                    if *carrier == Ty::Unit {
                        "{}".into()
                    } else {
                        carrier.llvm()
                    }
                }
                enums::EnumRepr::Niche { carrier, .. } => carrier.llvm(),
                enums::EnumRepr::TaggedUnion {
                    tag_bits,
                    payload_size,
                    payload_align,
                    ..
                } => sum_union_llvm(*tag_bits, *payload_size, *payload_align),
            },
            Self::Closure(fields) => format!(
                "{{ ptr, {}, [{} x i1] }}",
                Self::Record(fields.clone()).llvm(),
                closures::state_count(fields)
            ),
            Self::TraitObject => "{ ptr, ptr }".into(),
            Self::TraitObjectClosure(fields) => format!(
                "{{ {{ ptr, ptr }}, {}, [{} x i1] }}",
                Self::Record(fields.clone()).llvm(),
                closures::state_count(fields)
            ),
            Self::Record(fields) | Self::PackedRecord(fields) => {
                let inner = fields
                    .iter()
                    .map(|ty| {
                        if *ty == Ty::Unit {
                            "{}".into()
                        } else {
                            ty.llvm()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                if matches!(self, Self::PackedRecord(_)) {
                    if fields.is_empty() {
                        "<{}>".into()
                    } else {
                        format!("<{{ {inner} }}>")
                    }
                } else {
                    format!("{{ {inner} }}")
                }
            }
            Self::AlignedRecord(layout) => {
                if layout.llvm_members.is_empty() {
                    "{}".into()
                } else {
                    format!("{{ {} }}", layout.llvm_members.join(", "))
                }
            }
            Self::RawStorage { size, .. } => {
                if *size == 0 {
                    "{}".into()
                } else {
                    format!("[{size} x i8]")
                }
            }
            Self::Array { elem, len, .. } => {
                let inner = if **elem == Ty::Unit {
                    "{}".into()
                } else {
                    elem.llvm()
                };
                format!("[{len} x {inner}]")
            }
            Self::Aligned {
                inner, pad_bytes, ..
            } => {
                let base = if **inner == Ty::Unit {
                    "{}".into()
                } else {
                    inner.llvm()
                };
                if *pad_bytes == 0 {
                    base
                } else {
                    format!("{{ {base}, [{pad_bytes} x i8] }}")
                }
            }
            Self::BitPackedRecord(layout) => {
                if layout.total_bits == 0 {
                    "{}".into()
                } else {
                    format!("i{}", layout.total_bits)
                }
            }
            Self::Pointer | Self::FunctionPointer => "ptr".into(),
            Self::TemplateIdentity(_) => "i64".into(),
            Self::Float16 => "half".into(),
            // Keep bf16 transport bit-exact across LLVM target legalization.
            Self::BFloat16 => "i16".into(),
            Self::Float32 => "float".into(),
            Self::Float64 => "double".into(),
            Self::Unit => "void".into(),
            Self::Bool => "i1".into(),
            Self::String | Self::Symbol => "{ ptr, i64 }".into(),
            Self::Int(0, _) => "{}".into(),
            Self::Int(bits, _) => format!("i{bits}"),
        }
    }

    fn signed(&self) -> bool {
        matches!(self, Self::Int(_, true))
    }

    fn explicit_align(&self) -> Option<u64> {
        match self {
            Self::PackedRecord(_) => Some(1),
            Self::RawStorage { align, .. }
            | Self::Array { align, .. }
            | Self::Aligned { align, .. }
                if *align > 1 =>
            {
                Some(*align)
            }
            Self::AlignedRecord(layout) if layout.align > 1 => Some(layout.align),
            _ => None,
        }
    }

    fn natural_llvm_align(&self, pointer_bits: u32) -> u64 {
        match self {
            Self::Unit | Self::Bool => 1,
            Self::Float16 | Self::BFloat16 => 2,
            Self::Float32 => 4,
            Self::Float64 | Self::TemplateIdentity(_) | Self::String | Self::Symbol => 8,
            Self::Int(bits, _) => nir::layout::integer_layout(*bits).map_or(1, |l| l.align),
            Self::Pointer | Self::FunctionPointer | Self::TraitObject => {
                nir::layout::integer_layout(pointer_bits).map_or(8, |l| l.align)
            }
            Self::RawStorage { .. } | Self::PackedRecord(_) => 1,
            Self::Array { elem, .. } => elem.natural_llvm_align(pointer_bits),
            Self::Aligned { inner, .. } => inner.natural_llvm_align(pointer_bits),
            Self::AlignedRecord(layout) => layout
                .fields
                .iter()
                .map(|f| f.natural_llvm_align(pointer_bits))
                .max()
                .unwrap_or(1),
            Self::Record(fields) => fields
                .iter()
                .map(|f| f.natural_llvm_align(pointer_bits))
                .max()
                .unwrap_or(1),
            Self::BitPackedRecord(layout) => {
                nir::layout::integer_layout(layout.total_bits).map_or(1, |l| l.align)
            }
            Self::Optional(opt) => {
                if opt.niche.is_some() {
                    opt.carrier.natural_llvm_align(pointer_bits)
                } else {
                    opt.payload.natural_llvm_align(pointer_bits)
                }
            }
            _ => {
                let mut fuel = 1024;
                self.storage_layout_at(pointer_bits, 0, &mut fuel)
                    .map_or(1, |l| l.align)
            }
        }
    }

    fn storage_layout_at(
        &self,
        pointer_bits: u32,
        depth: usize,
        fuel: &mut usize,
    ) -> Result<nir::TypeLayout, String> {
        *fuel = fuel
            .checked_sub(1)
            .ok_or("host layout computation budget exhausted")?;
        if depth >= 128 {
            return Err("host layout computation nesting budget exhausted".into());
        }
        match self {
            Self::Unit => Ok(nir::TypeLayout { size: 0, align: 1 }),
            Self::Bool => Ok(nir::TypeLayout { size: 1, align: 1 }),
            Self::Float16 | Self::BFloat16 => Ok(nir::TypeLayout { size: 2, align: 2 }),
            Self::Float32 => Ok(nir::TypeLayout { size: 4, align: 4 }),
            Self::Float64 | Self::TemplateIdentity(_) => Ok(nir::TypeLayout { size: 8, align: 8 }),
            Self::Int(bits, _) => nir::layout::integer_layout(*bits).map_err(|e| e.to_string()),
            Self::Pointer | Self::FunctionPointer => {
                nir::layout::integer_layout(pointer_bits).map_err(|e| e.to_string())
            }
            Self::String | Self::Symbol => {
                let ptr = nir::layout::integer_layout(pointer_bits).map_err(|e| e.to_string())?;
                nir::layout::struct_layout(&[ptr, nir::TypeLayout { size: 8, align: 8 }])
                    .map_err(|e| e.to_string())
            }
            Self::Optional(opt) => {
                if opt.niche.is_some() {
                    opt.carrier.storage_layout_at(pointer_bits, depth + 1, fuel)
                } else {
                    let payload_layout =
                        opt.payload
                            .storage_layout_at(pointer_bits, depth + 1, fuel)?;
                    nir::layout::struct_layout(&[
                        nir::TypeLayout { size: 1, align: 1 },
                        payload_layout,
                    ])
                    .map_err(|e| e.to_string())
                }
            }
            Self::ErrorResult(layout) => {
                let tag =
                    nir::layout::integer_layout(layout.tag_bits).map_err(|e| e.to_string())?;
                let payload = nir::TypeLayout {
                    size: layout.payload_size,
                    align: layout.payload_align,
                };
                nir::layout::struct_layout(&[tag, payload]).map_err(|e| e.to_string())
            }
            Self::Record(fields) => {
                let mut layouts = Vec::with_capacity(fields.len());
                for field in fields.iter() {
                    layouts.push(field.storage_layout_at(pointer_bits, depth + 1, fuel)?);
                }
                nir::layout::struct_layout(&layouts).map_err(|e| e.to_string())
            }
            Self::AlignedRecord(layout) => Ok(nir::TypeLayout {
                size: layout.size,
                align: layout.align,
            }),
            Self::RawStorage { size, align } => Ok(nir::TypeLayout {
                size: *size,
                align: *align,
            }),
            Self::Array {
                elem_size,
                len,
                align,
                ..
            } => Ok(nir::TypeLayout {
                size: elem_size
                    .checked_mul(*len as u64)
                    .ok_or("host array size overflow")?,
                align: *align,
            }),
            Self::Aligned { size, align, .. } => Ok(nir::TypeLayout {
                size: *size,
                align: *align,
            }),
            Self::PackedRecord(fields) => {
                let mut layouts = Vec::with_capacity(fields.len());
                for field in fields.iter() {
                    layouts.push(field.storage_layout_at(pointer_bits, depth + 1, fuel)?);
                }
                nir::layout::packed_struct_layout(&layouts).map_err(|e| e.to_string())
            }
            Self::BitPackedRecord(layout) => {
                nir::layout::integer_layout(layout.total_bits).map_err(|e| e.to_string())
            }
            Self::Enum(layout) => match &layout.repr {
                enums::EnumRepr::Symbol(_) => {
                    let ptr =
                        nir::layout::integer_layout(pointer_bits).map_err(|e| e.to_string())?;
                    nir::layout::struct_layout(&[ptr, nir::TypeLayout { size: 8, align: 8 }])
                        .map_err(|e| e.to_string())
                }
                enums::EnumRepr::FixedBits { width, .. } | enums::EnumRepr::Unit { width } => {
                    nir::layout::integer_layout(*width).map_err(|e| e.to_string())
                }
                enums::EnumRepr::SingleVariant { carrier, .. }
                | enums::EnumRepr::Niche { carrier, .. } => {
                    carrier.storage_layout_at(pointer_bits, depth + 1, fuel)
                }
                enums::EnumRepr::TaggedUnion {
                    tag_bits,
                    payload_size,
                    payload_align,
                    ..
                } => {
                    let tag = nir::layout::integer_layout(*tag_bits).map_err(|e| e.to_string())?;
                    let payload = nir::TypeLayout {
                        size: *payload_size,
                        align: *payload_align,
                    };
                    nir::layout::struct_layout(&[tag, payload]).map_err(|e| e.to_string())
                }
            },
            Self::Closure(fields) => {
                let ptr = nir::layout::integer_layout(pointer_bits).map_err(|e| e.to_string())?;
                let mut env_layouts = Vec::with_capacity(fields.len());
                for field in fields.iter() {
                    env_layouts.push(field.storage_layout_at(pointer_bits, depth + 1, fuel)?);
                }
                let env = nir::layout::struct_layout(&env_layouts).map_err(|e| e.to_string())?;
                let state_count = u64::try_from(closures::state_count(fields))
                    .map_err(|_| "closure state count overflow".to_string())?;
                nir::layout::struct_layout(&[
                    ptr,
                    env,
                    nir::TypeLayout {
                        size: state_count,
                        align: 1,
                    },
                ])
                .map_err(|e| e.to_string())
            }
            Self::TraitObject => {
                let ptr = nir::layout::integer_layout(pointer_bits).map_err(|e| e.to_string())?;
                nir::layout::struct_layout(&[ptr, ptr]).map_err(|e| e.to_string())
            }
            Self::TraitObjectClosure(fields) => {
                let ptr = nir::layout::integer_layout(pointer_bits).map_err(|e| e.to_string())?;
                let fat_ptr = nir::layout::struct_layout(&[ptr, ptr]).map_err(|e| e.to_string())?;
                let mut env_layouts = Vec::with_capacity(fields.len());
                for field in fields.iter() {
                    env_layouts.push(field.storage_layout_at(pointer_bits, depth + 1, fuel)?);
                }
                let env = nir::layout::struct_layout(&env_layouts).map_err(|e| e.to_string())?;
                let state_count = u64::try_from(closures::state_count(fields))
                    .map_err(|_| "closure state count overflow".to_string())?;
                nir::layout::struct_layout(&[
                    fat_ptr,
                    env,
                    nir::TypeLayout {
                        size: state_count,
                        align: 1,
                    },
                ])
                .map_err(|e| e.to_string())
            }
        }
    }
}

struct HostLayoutWorld<'a> {
    graph: &'a iir::Package,
    pointer_fallback: Option<nir::target::TargetData>,
}

impl nir::LayoutWorld for HostLayoutWorld<'_> {
    fn target(&self) -> Option<nir::target::TargetData> {
        self.graph.target.or(self.pointer_fallback)
    }

    fn is_tuple_head(&self, head: nir::DeclarationId) -> bool {
        self.graph
            .normal_forms
            .iter()
            .any(|nf| nf.declaration == head && nf.role == nir::normal_forms::Role::Tuple)
    }

    fn is_list_head(&self, head: nir::DeclarationId) -> bool {
        self.graph
            .normal_forms
            .iter()
            .any(|nf| nf.declaration == head && nf.role == nir::normal_forms::Role::TypeList)
    }

    fn is_array_head(&self, head: nir::DeclarationId) -> bool {
        self.graph
            .normal_forms
            .iter()
            .any(|nf| nf.declaration == head && nf.role == nir::normal_forms::Role::Array)
    }

    fn is_maybe_uninit_storage_head(&self, head: nir::DeclarationId) -> bool {
        self.graph.normal_forms.iter().any(|nf| {
            nf.declaration == head && nf.role == nir::normal_forms::Role::MaybeUninitStorage
        })
    }

    fn is_manually_drop_storage_head(&self, head: nir::DeclarationId) -> bool {
        self.graph.normal_forms.iter().any(|nf| {
            nf.declaration == head && nf.role == nir::normal_forms::Role::ManuallyDropStorage
        })
    }

    fn declaration_alignment(&self, declaration: nir::DeclarationId) -> Option<u64> {
        self.graph.layout_alignments.declaration_align(declaration)
    }

    fn field_alignment(&self, declaration: nir::DeclarationId, index: usize) -> Option<u64> {
        self.graph.layout_alignments.field_align(declaration, index)
    }

    fn nominal_implements_drop(
        &self,
        ty: &Term,
        fuel: &mut usize,
    ) -> Result<Option<bool>, nir::LayoutError> {
        *fuel = fuel
            .checked_sub(1)
            .ok_or(nir::LayoutError::BudgetExhausted)?;
        let found = self.graph.interfaces.iter().any(|t| {
            t.subject == *ty
                && t.interface.arguments.is_empty()
                && t.methods.len() == 1
                && t.methods[0].name == "drop"
        });
        Ok(Some(found))
    }

    fn nominal_kind(&self, ty: &Term) -> Option<nir::NominalKind> {
        let instance = self.graph.nominals.iter().find(|entry| entry.ty == *ty)?;
        Some(match &instance.definition {
            iir::NominalDefinition::Struct(_) => nir::NominalKind::Struct,
            iir::NominalDefinition::Enum(_) => nir::NominalKind::Enum,
            iir::NominalDefinition::Newtype(_) => nir::NominalKind::Newtype,
        })
    }

    fn is_template_identity(&self, ty: &Term) -> bool {
        self.graph
            .templates
            .iter()
            .any(|table| table.logical_type() == ty)
    }

    fn nominal_layout(
        &self,
        ty: &Term,
        _fuel: &mut usize,
    ) -> Result<Option<nir::NominalLayout>, nir::LayoutError> {
        let Some(instance) = self
            .graph
            .nominals
            .iter()
            .find(|instance| instance.ty == *ty)
        else {
            return Ok(None);
        };
        Ok(Some(match &instance.definition {
            iir::NominalDefinition::Struct(def) => {
                let fields = def.fields.iter().map(|(_, t)| t.clone()).collect();
                match def.packed {
                    nir::program::PackedMode::None => nir::NominalLayout::Struct(fields),
                    nir::program::PackedMode::Byte => nir::NominalLayout::PackedStruct(fields),
                    nir::program::PackedMode::Bit => nir::NominalLayout::BitPackedStruct(fields),
                }
            }
            iir::NominalDefinition::Newtype(def) => {
                nir::NominalLayout::Newtype(def.representation.clone())
            }
            iir::NominalDefinition::Enum(def) => {
                if def.symbol_encoding.is_some() {
                    nir::NominalLayout::EnumSymbol
                } else if let Some(encoding) = &def.encoding {
                    let bits = u32::try_from(encoding.width())
                        .map_err(|_| nir::LayoutError::Unsupported(ty.clone()))?;
                    nir::NominalLayout::EnumFixedBits {
                        width: bits,
                        niche: encoding.layout.contiguous_niche(),
                        exhaustive: encoding.layout.is_exhaustive(),
                    }
                } else if def.variants.iter().all(|v| v.fields.is_empty()) {
                    nir::NominalLayout::EnumUnit(def.variants.len())
                } else {
                    nir::NominalLayout::EnumAggregate(
                        def.variants.iter().map(|v| v.fields.clone()).collect(),
                    )
                }
            }
        }))
    }

    fn nominal_field_index(
        &self,
        ty: &Term,
        field: &str,
        _fuel: &mut usize,
    ) -> Result<nir::FieldLookup, nir::LayoutError> {
        let Some(instance) = self
            .graph
            .nominals
            .iter()
            .find(|instance| instance.ty == *ty)
        else {
            return Ok(nir::FieldLookup::NotFound);
        };
        Ok(match &instance.definition {
            iir::NominalDefinition::Struct(def) => def
                .fields
                .iter()
                .position(|(name, _)| name == field)
                .map_or(nir::FieldLookup::NotFound, nir::FieldLookup::Index),
            _ => nir::FieldLookup::NotFound,
        })
    }
}

fn query_niche_layout(
    graph: &iir::Package,
    ty: &Term,
    remaining: &mut usize,
) -> Result<nir::layout::LayoutWithNiche, String> {
    let world = HostLayoutWorld {
        graph,
        pointer_fallback: Some(nir::target::TargetData::new(64).map_err(|e| e.to_string())?),
    };
    let mut fuel = (*remaining).min(MAX_LAYOUT_NODES).max(64);
    let before = fuel;
    let res =
        nir::layout::compute_layout_and_niche(&world, ty, &mut fuel).map_err(|e| e.to_string())?;
    let spent = before - fuel;
    if spent > *remaining {
        *remaining = 0;
    } else {
        *remaining -= spent;
    }
    Ok(res)
}

fn widen_bool_ty(ty: &Ty, path: &[usize]) -> Result<Ty, String> {
    match (ty, path) {
        (Ty::Bool, []) => Ok(Ty::Int(8, false)),
        (Ty::Record(fields), [idx, rest @ ..]) => {
            let mut cloned = (**fields).clone();
            let target = cloned
                .get_mut(*idx)
                .ok_or("host niche bool-widen record field out of range")?;
            *target = widen_bool_ty(target, rest)?;
            Ok(Ty::Record(std::sync::Arc::new(cloned)))
        }
        (Ty::Optional(opt), [0]) if opt.niche.is_none() => {
            Ok(Ty::Record(std::sync::Arc::new(vec![
                Ty::Int(8, false),
                opt.payload.clone(),
            ])))
        }
        (Ty::Enum(layout), _) => match &layout.repr {
            enums::EnumRepr::SingleVariant {
                unwrapped, carrier, ..
            } => {
                if *unwrapped || !path.is_empty() {
                    widen_bool_ty(carrier, path)
                } else {
                    Err("host niche bool-widen requires path into single-variant record".into())
                }
            }
            _ => Err("host niche bool-widen encountered unsupported enum layout".into()),
        },
        _ => Err("host niche bool-widen path mismatch".into()),
    }
}

fn step_aggregate_field(ty: &Ty, idx: usize) -> Result<Ty, String> {
    match ty {
        Ty::Record(fields) => fields
            .get(idx)
            .cloned()
            .ok_or_else(|| "host niche record field out of range".into()),
        Ty::Optional(opt) => {
            if opt.niche.is_some() {
                step_aggregate_field(&opt.carrier, idx)
            } else if idx == 0 {
                Ok(Ty::Bool)
            } else if idx == 1 {
                Ok(opt.payload.clone())
            } else {
                Err("host niche optional field out of range".into())
            }
        }
        Ty::Enum(layout) => match &layout.repr {
            enums::EnumRepr::SingleVariant { carrier, .. }
            | enums::EnumRepr::Niche { carrier, .. } => step_aggregate_field(carrier, idx),
            enums::EnumRepr::TaggedUnion { tag_bits, .. } if idx == 0 => {
                Ok(Ty::Int(*tag_bits, false))
            }
            _ => Err("host niche step unsupported enum layout".into()),
        },
        _ => Err("host niche step requires aggregate type".into()),
    }
}

fn niche_leaf_ty(carrier: &Ty, path: &[usize]) -> Result<Ty, String> {
    let mut current = carrier.clone();
    for &idx in path {
        current = step_aggregate_field(&current, idx)?;
    }
    Ok(current)
}

// Never has no value representation. Only the machine return channel uses
// void; checked failures may return through that channel before propagation.
fn return_repr(graph: &iir::Package, ty: &Term, checked: bool) -> Result<Ty, String> {
    let ty = effects::row_result(ty).1;
    if *ty == Term::Primitive(P::Never) {
        Ok(Ty::Unit)
    } else {
        repr(graph, ty, checked)
    }
}

// Bound expansion as well as depth: a small DAG of nominal declarations can
// describe an exponentially large by-value physical tree.
const MAX_LAYOUT_NODES: usize = 65_536;

fn repr(graph: &iir::Package, ty: &Term, checked: bool) -> Result<Ty, String> {
    let mut remaining = MAX_LAYOUT_NODES;
    repr_at(graph, ty, 0, checked, &mut remaining)
}

fn repr_at(
    graph: &iir::Package,
    ty: &Term,
    depth: usize,
    checked: bool,
    remaining: &mut usize,
) -> Result<Ty, String> {
    *remaining = remaining
        .checked_sub(1)
        .ok_or("host representation node budget exhausted")?;
    if depth >= 128 {
        return Err("host representation nesting budget exhausted".into());
    }
    if graph
        .templates
        .iter()
        .any(|table| table.logical_type() == ty)
    {
        return Ok(Ty::TemplateIdentity(std::sync::Arc::new(ty.clone())));
    }
    match ty {
        Term::Optional(payload_term) => {
            if **payload_term == Term::Primitive(P::Never) {
                return Ok(Ty::Optional(std::sync::Arc::new(OptionalLayout {
                    payload: Ty::Unit,
                    niche: None,
                    carrier: Ty::Unit,
                })));
            }
            let payload = repr_at(graph, payload_term, depth + 1, checked, remaining)?;
            let computed = query_niche_layout(graph, payload_term, remaining)?;
            if let Some(niche) = computed.niche
                && niche.count >= 1
            {
                let carrier = if niche.needs_bool_widen {
                    widen_bool_ty(&payload, &niche.path)?
                } else {
                    payload.clone()
                };
                Ok(Ty::Optional(std::sync::Arc::new(OptionalLayout {
                    payload,
                    niche: Some(NicheEncoding {
                        llvm_path: niche.path,
                        scalar: niche.scalar,
                        start: niche.start,
                        widened_bool: niche.needs_bool_widen,
                    }),
                    carrier,
                })))
            } else {
                Ok(Ty::Optional(std::sync::Arc::new(OptionalLayout {
                    payload: payload.clone(),
                    niche: None,
                    carrier: payload,
                })))
            }
        }
        Term::ErrorResult { errors, result } => {
            let success = if **result == Term::Primitive(P::Never) {
                Ty::Unit
            } else {
                repr_at(graph, result, depth + 1, checked, remaining)?
            };
            let mut fields = vec![(None, success)];
            for error in errors {
                fields.push((
                    Some(error.clone()),
                    repr_at(graph, error, depth + 1, checked, remaining)?,
                ));
            }
            let pointer_bits = graph.target.map_or(64, |t| t.pointer_bits());
            Ok(Ty::ErrorResult(std::sync::Arc::new(
                ErrorResultLayout::new(fields, pointer_bits)?,
            )))
        }
        Term::Record(fields) => {
            let tys = fields
                .iter()
                .map(|(_, ty)| repr_at(graph, ty, depth + 1, checked, remaining))
                .collect::<Result<Vec<_>, _>>()?;
            build_record_ty(graph, None, tys)
        }
        Term::Pointer(_) => {
            if !checked {
                return Err(
                    "host data pointers require paired Copy/Drop resource verification".into(),
                );
            }
            Ok(Ty::Pointer)
        }
        Term::Lift(_) => Err("comptime-only lift type has no runtime representation".into()),
        Term::Nominal { .. } => {
            if !checked {
                return Err(
                    "host nominal storage requires paired Copy/Drop resource verification".into(),
                );
            }
            let instance = graph
                .nominals
                .iter()
                .find(|instance| instance.ty == *ty)
                .ok_or("host nominal layout is not materialized")?;
            let definition = match &instance.definition {
                iir::NominalDefinition::Struct(definition) => definition,
                iir::NominalDefinition::Newtype(definition) => {
                    let inner = repr_at(
                        graph,
                        &definition.representation,
                        depth + 1,
                        checked,
                        remaining,
                    )?;
                    let decl_align = graph
                        .layout_alignments
                        .declaration_align(definition.declaration);
                    if let Some(d) = decl_align {
                        let pointer_bits = graph.target.map_or(64, |t| t.pointer_bits());
                        let mut layout_fuel = MAX_LAYOUT_NODES;
                        let layout = inner.storage_layout_at(pointer_bits, 0, &mut layout_fuel)?;
                        let target_align = layout.align.max(d);
                        let target_size = nir::layout::align_up(layout.size, target_align)
                            .map_err(|e| e.to_string())?;
                        if target_align > inner.natural_llvm_align(pointer_bits)
                            || target_size > layout.size
                        {
                            let pad_bytes = target_size.saturating_sub(layout.size);
                            return Ok(Ty::Aligned {
                                inner: Box::new(inner),
                                size: target_size,
                                align: target_align,
                                pad_bytes,
                            });
                        }
                    }
                    return Ok(inner);
                }
                iir::NominalDefinition::Enum(definition) => {
                    let enum_ty = Ty::Enum(std::sync::Arc::new(enums::EnumLayout::build(
                        graph, definition, depth, checked, remaining,
                    )?));
                    if let Some(d) = graph
                        .layout_alignments
                        .declaration_align(definition.declaration)
                    {
                        let pointer_bits = graph.target.map_or(64, |t| t.pointer_bits());
                        let mut layout_fuel = MAX_LAYOUT_NODES;
                        let layout =
                            enum_ty.storage_layout_at(pointer_bits, 0, &mut layout_fuel)?;
                        let target_align = layout.align.max(d);
                        let target_size = nir::layout::align_up(layout.size, target_align)
                            .map_err(|e| e.to_string())?;
                        if target_align > enum_ty.natural_llvm_align(pointer_bits)
                            || target_size > layout.size
                        {
                            let pad_bytes = target_size.saturating_sub(layout.size);
                            return Ok(Ty::Aligned {
                                inner: Box::new(enum_ty),
                                size: target_size,
                                align: target_align,
                                pad_bytes,
                            });
                        }
                    }
                    return Ok(enum_ty);
                }
            };
            let fields = definition
                .fields
                .iter()
                .map(|(_, ty)| repr_at(graph, ty, depth + 1, checked, remaining))
                .collect::<Result<Vec<_>, _>>()?;
            match definition.packed {
                nir::program::PackedMode::None => {
                    build_record_ty(graph, Some(definition.declaration), fields)
                }
                nir::program::PackedMode::Byte => Ok(Ty::PackedRecord(std::sync::Arc::new(fields))),
                nir::program::PackedMode::Bit => {
                    let field_terms: Vec<Term> =
                        definition.fields.iter().map(|(_, t)| t.clone()).collect();
                    let world = HostLayoutWorld {
                        graph,
                        pointer_fallback: None,
                    };
                    let bp = nir::bit_packed_struct_layout(&world, &field_terms, remaining)
                        .map_err(|e| e.to_string())?;
                    if bp.total_bits > bits::MAX_BIT_WIDTH {
                        return Err(
                            "host attrs.packed.bit struct exceeds the host width budget".into()
                        );
                    }
                    if bp.fields.len() != fields.len() {
                        return Err("host attrs.packed.bit field count mismatch".into());
                    }
                    let packed_fields = bp
                        .fields
                        .into_iter()
                        .zip(fields)
                        .map(|(layout, ty)| BitPackedField {
                            bit_offset: layout.bit_offset,
                            bit_width: layout.bit_width,
                            ty,
                        })
                        .collect();
                    Ok(Ty::BitPackedRecord(std::sync::Arc::new(BitPackedLayout {
                        total_bits: bp.total_bits,
                        fields: packed_fields,
                    })))
                }
            }
        }
        Term::TraitObject { .. } => Ok(Ty::TraitObject),
        Term::Closure {
            environment,
            signature,
        } => {
            let fields = std::sync::Arc::new(
                environment
                    .iter()
                    .map(|ty| repr_at(graph, ty, depth + 1, checked, remaining))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            match repr_at(graph, signature, depth + 1, checked, remaining)? {
                Ty::FunctionPointer => Ok(Ty::Closure(fields)),
                Ty::TraitObject => Ok(Ty::TraitObjectClosure(fields)),
                _ => Err("host captured closure requires a runtime signature".into()),
            }
        }
        Term::UnsafeFunction(signature) | Term::PureFunction(signature) => {
            repr_at(graph, signature, depth + 1, checked, remaining)
        }
        Term::Function { parameters, .. } => {
            if parameters
                .iter()
                .any(|parameter| parameter.sort != Sort::Runtime)
            {
                return Err("host staged callable lacks an identity storage table".into());
            }
            Ok(Ty::FunctionPointer)
        }
        Term::Primitive(P::BitVec(width)) if *width <= bits::MAX_BIT_WIDTH as usize => {
            Ok(Ty::Int(*width as u32, false))
        }
        Term::Primitive(P::Void) => Ok(Ty::Unit),
        Term::Primitive(P::Continuation) => {
            if !checked {
                return Err(
                    "host Continuation requires paired Copy/Drop resource verification".into(),
                );
            }
            Ok(Ty::Pointer)
        }
        Term::Primitive(P::Bool) => Ok(Ty::Bool),
        Term::Primitive(P::Str) => Ok(Ty::String),
        Term::Primitive(P::Symbol) => Ok(Ty::Symbol),
        Term::Primitive(P::F16) => Ok(Ty::Float16),
        Term::Primitive(P::Bf16) => Ok(Ty::BFloat16),
        Term::Primitive(P::F32) => Ok(Ty::Float32),
        Term::Primitive(P::F64) => Ok(Ty::Float64),
        Term::Primitive(P::Char) => Ok(Ty::Int(32, false)),
        Term::Primitive(p) => graph
            .target
            .map_or_else(
                || p.fixed_integer_layout(),
                |target| target.integer_layout(*p),
            )
            .map(|(signed, bits)| Ty::Int(bits, signed))
            .ok_or_else(|| format!("host LLVM representation is not implemented for {ty}")),
        Term::Tuple(fields) => tuple_layout(graph, fields, depth, checked, remaining),
        Term::NormalForm { .. } => {
            if let Some(fields) = graph
                .normal_forms
                .iter()
                .find_map(|head| head.tuple_elements(ty))
            {
                return tuple_layout(graph, fields, depth, checked, remaining);
            }
            let nf_has_role = |id, role| {
                graph
                    .normal_forms
                    .iter()
                    .find(|head| head.declaration == id)
                    .is_some_and(|head| head.role == role)
            };
            if let Some((element, len)) = nir::normal_forms::array_element_and_len_with(ty, &|id| {
                nf_has_role(id, nir::normal_forms::Role::Array)
            }) {
                nir::type_computations::charge_term(ty, remaining).map_err(|e| e.to_string())?;
                let elem_ty = repr_at(graph, element, depth + 1, checked, remaining)?;
                let pointer_bits = graph.target.map_or(64, |t| t.pointer_bits());
                let mut layout_fuel = MAX_LAYOUT_NODES;
                let elem_layout = elem_ty.storage_layout_at(pointer_bits, 0, &mut layout_fuel)?;
                return Ok(Ty::Array {
                    elem: Box::new(elem_ty),
                    len,
                    elem_size: elem_layout.size,
                    align: elem_layout.align,
                });
            }
            if let Some(inner) = nir::normal_forms::storage_inner_type_with(ty, &|id| {
                nf_has_role(id, nir::normal_forms::Role::MaybeUninitStorage)
            }) {
                let inner_ty = repr_at(graph, inner, depth + 1, checked, remaining)?;
                let pointer_bits = graph.target.map_or(64, |t| t.pointer_bits());
                let mut layout_fuel = MAX_LAYOUT_NODES;
                let layout = inner_ty.storage_layout_at(pointer_bits, 0, &mut layout_fuel)?;
                return Ok(Ty::RawStorage {
                    size: layout.size,
                    align: layout.align,
                });
            }
            if let Some(inner) = nir::normal_forms::storage_inner_type_with(ty, &|id| {
                nf_has_role(id, nir::normal_forms::Role::ManuallyDropStorage)
            }) {
                return repr_at(graph, inner, depth + 1, checked, remaining);
            }
            Err(format!("host has no trusted representation for {ty}"))
        }
        _ => Err(format!(
            "host LLVM representation is not implemented for {ty}"
        )),
    }
}

fn build_record_ty(
    graph: &iir::Package,
    declaration: Option<nir::DeclarationId>,
    fields: Vec<Ty>,
) -> Result<Ty, String> {
    let pointer_bits = graph.target.map_or(64, |t| t.pointer_bits());
    let decl_align = declaration.and_then(|d| graph.layout_alignments.declaration_align(d));
    let mut needs_aligned_record = decl_align.is_some();
    if !needs_aligned_record {
        for (i, field) in fields.iter().enumerate() {
            if declaration
                .and_then(|d| graph.layout_alignments.field_align(d, i))
                .is_some()
            {
                needs_aligned_record = true;
                break;
            }
            let mut layout_fuel = MAX_LAYOUT_NODES;
            let layout = field.storage_layout_at(pointer_bits, 0, &mut layout_fuel)?;
            if layout.align > field.natural_llvm_align(pointer_bits) {
                needs_aligned_record = true;
                break;
            }
        }
    }
    if !needs_aligned_record {
        return Ok(Ty::Record(std::sync::Arc::new(fields)));
    }
    let mut llvm_members = Vec::new();
    let mut field_llvm_indices = Vec::with_capacity(fields.len());
    let mut offset = 0u64;
    let mut max_align = decl_align.unwrap_or(1);
    for (i, field) in fields.iter().enumerate() {
        let mut layout_fuel = MAX_LAYOUT_NODES;
        let layout = field.storage_layout_at(pointer_bits, 0, &mut layout_fuel)?;
        let field_align = declaration
            .and_then(|d| graph.layout_alignments.field_align(d, i))
            .map_or(layout.align, |a| layout.align.max(a));
        max_align = max_align.max(field_align);
        let aligned = nir::layout::align_up(offset, field_align).map_err(|e| e.to_string())?;
        if aligned > offset {
            llvm_members.push(format!("[{} x i8]", aligned - offset));
        }
        field_llvm_indices.push(llvm_members.len());
        llvm_members.push(if *field == Ty::Unit {
            "{}".into()
        } else {
            field.llvm()
        });
        offset = aligned
            .checked_add(layout.size)
            .ok_or("host aligned record offset overflow")?;
    }
    let total_size = nir::layout::align_up(offset, max_align).map_err(|e| e.to_string())?;
    if total_size > offset {
        llvm_members.push(format!("[{} x i8]", total_size - offset));
    }
    Ok(Ty::AlignedRecord(std::sync::Arc::new(
        AlignedRecordLayout {
            fields,
            llvm_members,
            field_llvm_indices,
            size: total_size,
            align: max_align,
        },
    )))
}

fn tuple_layout(
    graph: &iir::Package,
    fields: &[Term],
    depth: usize,
    checked: bool,
    remaining: &mut usize,
) -> Result<Ty, String> {
    if fields.is_empty() {
        return Ok(Ty::Unit);
    }
    let tys = fields
        .iter()
        .map(|ty| repr_at(graph, ty, depth + 1, checked, remaining))
        .collect::<Result<Vec<_>, _>>()?;
    build_record_ty(graph, None, tys)
}

#[derive(Clone)]
struct Value {
    ty: Ty,
    text: String,
}

impl Value {
    fn unit() -> Self {
        Self {
            ty: Ty::Unit,
            text: String::new(),
        }
    }
}

#[derive(Clone)]
struct Slot {
    ty: Ty,
    pointer: String,
    align: Option<u64>,
    pub(super) volatile: bool,
}

impl Slot {
    pub(super) fn new(ty: Ty, pointer: String, align: Option<u64>) -> Self {
        Self {
            ty,
            pointer,
            align,
            volatile: false,
        }
    }
}

struct Emitter<'a> {
    graph: &'a iir::Package,
    cleanup: Option<&'a iir::cleanup::FunctionSchedule>,
    schedules: Option<&'a iir::cleanup::Schedule>,
    resource_unwinds: Vec<frames::UnwindFrame<'a>>,
    checked: bool,
    function: Option<&'a Function>,
    function_instance: Option<&'a iir::FunctionInstance>,
    symbol_prefix: &'a str,
    closure_body: Option<nir::program::SourceRange>,
    failure_result: Option<Ty>,
    effects: Vec<std::sync::Arc<effects::DirectHandler>>,
    effect_resume: Option<(Slot, String, bool)>,
    capturing_resume: Option<effects::CapturingResume>,
    native_return: Option<effects::ReturnStorage>,
    loop_destinations: BTreeSet<LocalId>,
    outlined_return: Option<effects::ReturnStorage>,
    outlined_loops: BTreeMap<LocalId, (String, String)>,
    outlined_outer_locals: BTreeSet<LocalId>,
    lambdas: &'a BTreeMap<usize, usize>,
    template_identities: &'a callables::TemplateIdentities<'a>,
    locals: BTreeMap<LocalId, Slot>,
    ssa_eligible: BTreeSet<LocalId>,
    ssa_locals: BTreeMap<LocalId, Value>,
    nan_oblivious_locals: BTreeSet<LocalId>,
    unnormalized_float_node: Option<usize>,
    live: BTreeMap<(LocalId, Vec<usize>), Slot>,
    temporaries: BTreeMap<(u32, u32), Slot>,
    temporary_live: BTreeMap<(u32, u32), Slot>,
    prepared: BTreeMap<(u32, u32, usize), cleanup::PreparedSlot>,
    receipt_paths: Vec<Vec<usize>>,
    pattern_orders: BTreeMap<(u32, u32), Slot>,
    temporary_fields: BTreeMap<((u32, u32), Vec<usize>), Slot>,
    loops: BTreeMap<LocalId, frames::LoopTarget>,
    prologue: String,
    body: String,
    emitted_effects: attributes::EmittedBodyEffects,
    has_control_escape: bool,
    has_normal_return: bool,
    unified_return: Option<control::UnifiedReturn>,
    use_fastcc_scalar: bool,
    scalar_promoted: Option<&'a BTreeSet<usize>>,
    target_triple: Option<Option<String>>,
    declarations: &'a mut BTreeSet<String>,
    text_constants: &'a mut strings::TextConstants,
    attr_table: Option<&'a mut attributes::AttributeTable>,
    bitvec_cache: Option<&'a mut bitvec_opt::SynthesisCache>,
    safety_contracts: Option<&'a nir::program::SafetyContracts>,
    emit_assumes: bool,
    serial: usize,
    terminated: bool,
    fuel: &'a mut usize,
}

impl<'a> Emitter<'a> {
    fn predicate_role(
        &self,
        source: nir::program::SourceRange,
    ) -> Option<nir::program::PredicateRole> {
        let contracts = self.safety_contracts?;
        contracts.role(source).or_else(|| {
            source
                .original(&self.graph.expansion_sources)
                .and_then(|original| contracts.role(original))
        })
    }

    fn should_elide_assumes(&self, source: nir::program::SourceRange) -> bool {
        !self.emit_assumes
            && self.predicate_role(source) == Some(nir::program::PredicateRole::Assume)
    }

    fn is_elided_assumes_short_circuit_if(
        &self,
        expr: &Expr,
        then_branch: &Expr,
        else_branch: Option<&Expr>,
    ) -> bool {
        if !self.should_elide_assumes(expr.source) {
            return false;
        }
        if !matches!(then_branch.kind, K::Unit) {
            return false;
        }
        matches!(
            else_branch,
            Some(else_expr)
                if matches!(
                    &else_expr.kind,
                    K::CheckPredicate(inner)
                        if matches!(inner.kind, K::Literal(Literal::Bool(false)))
                )
        )
    }

    pub(super) fn current_instance(&self) -> Option<&'a iir::FunctionInstance> {
        if let Some(instance) = self.function_instance {
            return Some(instance);
        }
        let function = self.function?;
        self.graph
            .functions
            .iter()
            .find(|instance| std::ptr::eq(&instance.function, function))
    }

    pub(super) fn callsite_behavior(
        &self,
        source: nir::program::SourceRange,
    ) -> Option<&'a iir::CallsiteBehavior> {
        self.current_instance().and_then(|inst| {
            inst.callsite_behaviors
                .iter()
                .find(|cs| cs.source == source)
        })
    }

    pub(super) fn fn_symbol(&self, index: usize) -> String {
        format!("@flurry_{}{index}", self.symbol_prefix)
    }

    pub(super) fn fn_scope_symbol(&self, index: usize, scope: usize) -> String {
        format!("@flurry_{}{index}_scope_{scope}", self.symbol_prefix)
    }

    pub(super) fn lambda_symbol(&self, index: usize) -> String {
        format!("@flurry_{}lambda_{index}", self.symbol_prefix)
    }

    pub(super) fn lambda_scope_symbol(&self, index: usize, scope: usize) -> String {
        format!("@flurry_{}lambda_{index}_scope_{scope}", self.symbol_prefix)
    }

    pub(super) fn dyn_vtable_symbol(&self, index: usize) -> String {
        format!("@flurry_{}dyn_vtable_{index}", self.symbol_prefix)
    }

    fn direct_instance_index(&self, symbol: &str) -> Option<usize> {
        let rest = symbol.strip_prefix("@flurry_")?;
        let rest = rest.strip_prefix(self.symbol_prefix)?;
        let head = rest.split("_scope_").next()?;
        head.parse::<usize>().ok()
    }
}

impl Emitter<'_> {
    fn fresh(&mut self) -> String {
        self.serial += 1;
        format!("v{}", self.serial)
    }

    fn line(&mut self, s: impl AsRef<str>) {
        self.body.push_str("  ");
        self.body.push_str(s.as_ref());
        self.body.push('\n');
    }

    pub(super) fn resolved_target_triple(&mut self) -> Option<&str> {
        if self.target_triple.is_none() {
            self.target_triple = Some(crate::host::Toolchain::default().host_target_triple().ok());
        }
        self.target_triple.as_ref().and_then(|t| t.as_deref())
    }

    pub(super) fn emit_trap(&mut self) {
        self.emitted_effects.has_trap_or_unwind = true;
        self.line("call void @llvm.trap()");
    }

    fn instruction(&mut self, ty: Ty, rhs: String) -> Value {
        use std::fmt::Write;
        self.serial += 1;
        let serial = self.serial;
        let _ = writeln!(&mut self.body, "  %v{serial} = {rhs}");
        Value {
            ty,
            text: format!("%v{serial}"),
        }
    }

    fn slot(&mut self, ty: Ty) -> Slot {
        use std::fmt::Write;
        self.serial += 1;
        let serial = self.serial;
        let align = ty.explicit_align();
        let llvm_ty = if ty == Ty::Unit {
            std::borrow::Cow::Borrowed("{}")
        } else {
            std::borrow::Cow::Owned(ty.llvm())
        };
        if let Some(a) = align {
            let _ = writeln!(
                &mut self.prologue,
                "  %v{serial} = alloca {llvm_ty}, align {a}"
            );
        } else {
            let _ = writeln!(&mut self.prologue, "  %v{serial} = alloca {llvm_ty}");
        }
        Slot {
            ty,
            pointer: format!("%v{serial}"),
            align,
            volatile: false,
        }
    }

    fn store(&mut self, slot: &Slot, value: &Value) -> Result<(), String> {
        if slot.ty != value.ty {
            return Err("host LLVM store representation mismatch".into());
        }
        if value.ty != Ty::Unit {
            let align = slot.align.or_else(|| value.ty.explicit_align());
            let align_suffix = align.map_or(String::new(), |a| format!(", align {a}"));
            let op = if slot.volatile {
                self.emitted_effects.has_volatile = true;
                "store volatile"
            } else {
                "store"
            };
            self.line(format!(
                "{op} {} {}, ptr {}{align_suffix}",
                value.ty.llvm(),
                value.text,
                slot.pointer
            ));
        }
        Ok(())
    }

    fn load(&mut self, slot: &Slot) -> Value {
        if slot.ty == Ty::Unit {
            Value::unit()
        } else {
            let align = slot.align.or_else(|| slot.ty.explicit_align());
            let align_suffix = align.map_or(String::new(), |a| format!(", align {a}"));
            let op = if slot.volatile {
                self.emitted_effects.has_volatile = true;
                "load volatile"
            } else {
                "load"
            };
            self.instruction(
                slot.ty.clone(),
                format!(
                    "{op} {}, ptr {}{align_suffix}",
                    slot.ty.llvm(),
                    slot.pointer
                ),
            )
        }
    }

    pub(super) fn is_volatile_type(&mut self, ty: &Term) -> bool {
        self.graph.type_is_volatile(ty, self.fuel)
    }

    pub(super) fn is_volatile_pointer_field(&mut self, expr: &Expr, pointee_ty: &Term) -> bool {
        if self.is_volatile_type(pointee_ty) {
            return true;
        }
        let mut cursor = expr;
        let mut remaining = 64usize;
        while remaining > 0 {
            remaining -= 1;
            match &cursor.kind {
                K::PointerField {
                    pointer,
                    declaration,
                    index,
                } => {
                    if self
                        .graph
                        .volatile_storage
                        .is_field_volatile(*declaration, *index)
                    {
                        return true;
                    }
                    cursor = pointer;
                }
                K::PointerAnonymousField { pointer, .. } => cursor = pointer,
                _ => break,
            }
        }
        false
    }

    fn is_packed_type(&self, ty: &Term) -> bool {
        matches!(ty, Term::Nominal { declaration, .. } if self.graph.nominals.iter().any(|instance| {
            matches!(
                &instance.definition,
                iir::NominalDefinition::Struct(def)
                    if def.declaration == *declaration && def.packed.is_byte()
            )
        }))
    }

    pub(super) fn is_bit_packed_type(&self, ty: &Term) -> bool {
        matches!(ty, Term::Nominal { declaration, .. } if self.graph.nominals.iter().any(|instance| {
            matches!(
                &instance.definition,
                iir::NominalDefinition::Struct(def)
                    if def.declaration == *declaration && def.packed.is_bit()
            )
        }))
    }

    fn is_packed_pointer_field(&self, expr: &Expr) -> bool {
        match &expr.kind {
            K::PointerField {
                pointer,
                declaration,
                ..
            } => {
                let packed = self.graph.nominals.iter().any(|instance| {
                    matches!(
                        &instance.definition,
                        iir::NominalDefinition::Struct(def)
                            if def.declaration == *declaration && def.packed.is_byte()
                    )
                });
                packed || self.is_packed_pointer_field(pointer)
            }
            K::PointerAnonymousField { pointer, .. } => self.is_packed_pointer_field(pointer),
            _ => false,
        }
    }

    fn resolve_bit_packed_pointer_chain<'b>(
        &mut self,
        pointer: &'b Expr,
        target_pointee_ty: &Term,
    ) -> Result<Option<BitPackedPointerChain<'b>>, String> {
        let mut cursor = pointer;
        let mut steps = Vec::new();
        loop {
            let (inner, index) = match &cursor.kind {
                K::PointerField {
                    pointer: inner,
                    index,
                    ..
                }
                | K::PointerAnonymousField {
                    pointer: inner,
                    index,
                    ..
                } => (inner.as_ref(), *index),
                _ => break,
            };
            let inner_pointee = pointers::pointee(&inner.ty)?;
            if let Ty::BitPackedRecord(layout) = repr(self.graph, inner_pointee, self.checked)? {
                steps.push((layout, index));
                cursor = inner;
            } else {
                break;
            }
        }
        if steps.is_empty() {
            return Ok(None);
        }
        let base_pointee_ty = pointers::pointee(&cursor.ty)?;
        let mut bit_offset = 0u32;
        let mut bit_width = 0u32;
        let mut field_ty = Ty::Unit;
        for (layout, index) in steps.into_iter().rev() {
            let field = layout
                .fields
                .get(index)
                .ok_or("host bit-packed pointer field index out of range")?;
            bit_offset = bit_offset
                .checked_add(field.bit_offset)
                .ok_or("host bit-packed pointer offset overflow")?;
            bit_width = field.bit_width;
            field_ty = field.ty.clone();
        }
        let unaligned = self.is_packed_pointer_field(cursor);
        let volatile = self.is_volatile_pointer_field(pointer, target_pointee_ty)
            || self.is_volatile_type(base_pointee_ty);
        Ok(Some(BitPackedPointerChain {
            base_pointer: cursor,
            base_pointee_ty,
            bit_offset,
            bit_width,
            field_ty,
            unaligned,
            volatile,
        }))
    }

    fn bind(&mut self, id: LocalId, value: &Value) -> Result<(), String> {
        if self.ssa_eligible.contains(&id) {
            self.ssa_locals.insert(id, value.clone());
            return Ok(());
        }
        let slot = self.slot(value.ty.clone());
        self.store(&slot, value)?;
        self.locals.insert(id, slot);
        self.set_live(id, &[], true)?;
        Ok(())
    }

    fn branch(&mut self, label: &str) {
        self.body.push_str("  br label %");
        self.body.push_str(label);
        self.body.push('\n');
        self.terminated = true;
    }

    fn label(&mut self, label: &str) {
        self.body.push_str(label);
        self.body.push_str(":\n");
        self.terminated = false;
    }

    fn guard(&mut self, condition: &Value) -> Result<(), String> {
        self.guard_at(condition, None)
    }

    fn guard_at(
        &mut self,
        condition: &Value,
        predicate_source: Option<nir::program::SourceRange>,
    ) -> Result<(), String> {
        self.guard_with_cleanup(
            condition,
            predicate_source.map(|source| (source, iir::cleanup::Boundary::PredicateFailure)),
        )
    }

    fn guard_with_cleanup(
        &mut self,
        condition: &Value,
        cleanup: Option<(nir::program::SourceRange, iir::cleanup::Boundary)>,
    ) -> Result<(), String> {
        self.guard_with_diagnostic(condition, cleanup, None)
    }

    fn guard_with_diagnostic(
        &mut self,
        condition: &Value,
        cleanup: Option<(nir::program::SourceRange, iir::cleanup::Boundary)>,
        predicate: Option<nir::program::SourceRange>,
    ) -> Result<(), String> {
        if condition.ty != Ty::Bool {
            return Err("host predicate is not bool".into());
        }
        let good = self.fresh();
        let bad = self.fresh();
        self.line(format!(
            "br i1 {}, label %{good}, label %{bad}, {}",
            condition.text,
            control::LIKELY
        ));
        self.label(&bad);
        if let Some(source) = predicate {
            self.report_predicate_failure(source)?;
        }
        if let Some((source, boundary)) = cleanup {
            self.cleanup_boundary(source, boundary)?;
            self.unwind_resources()?;
        }
        if cleanup.is_some() && self.checked {
            self.control_return(control::FAILURE);
        } else {
            self.emit_trap();
            self.line("unreachable");
        }
        self.label(&good);
        Ok(())
    }

    fn report_predicate_failure(
        &mut self,
        source: nir::program::SourceRange,
    ) -> Result<(), String> {
        let source = source
            .original(&self.graph.expansion_sources)
            .ok_or("host predicate diagnostic has invalid source provenance")?;
        let owner = self
            .function
            .map(|function| function.declaration.to_string())
            .unwrap_or_else(|| "(closure)".into());
        let message = format!(
            "(runtime-check-failure (predicate {} {}) (owner {owner}))\n",
            source.start, source.end
        );
        *self.fuel = self
            .fuel
            .checked_sub(message.len().saturating_add(1))
            .ok_or("host predicate diagnostic budget exhausted")?;
        // dprintf writes to stderr without relying on stdio flush before trap.
        // Escape '%' even if future declaration displays introduce it.
        let format = message.replace('%', "%%");
        let bytes = format.as_bytes();
        let encoded = bytes
            .iter()
            .map(|byte| format!("\\{byte:02X}"))
            .collect::<String>();
        self.declarations
            .insert("declare i32 @dprintf(i32, ptr, ...)".into());
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let name = format!(
            "flurry_{}predicate_message_{hash:016x}_{}",
            self.symbol_prefix,
            bytes.len()
        );
        self.declarations.insert(format!(
            "@{name} = private unnamed_addr constant [{} x i8] c\"{encoded}\\00\"",
            bytes.len() + 1
        ));
        self.emitted_effects.has_external_or_indirect_call = true;
        self.line(format!(
            "call i32 (i32, ptr, ...) @dprintf(i32 2, ptr @{name})"
        ));
        Ok(())
    }

    fn ret(
        &mut self,
        value: &Value,
        return_source: Option<nir::program::SourceRange>,
    ) -> Result<(), String> {
        if let (Some(storage), Some(source)) = (self.outlined_return.clone(), return_source) {
            self.cleanup_boundary(source, iir::cleanup::Boundary::TemporaryEnd)?;
            self.store(&storage.value, value)?;
            self.cleanup_boundary(source, iir::cleanup::Boundary::Return)?;
            self.unwind_effect_frames()?;
            self.control_return(&storage.token);
            return Ok(());
        }
        if let Some(source) = return_source {
            if self.cleanup.is_some_and(|scope| {
                matches!(
                    scope.context.last(),
                    Some(iir::cleanup::ContextKey::EffectHandler { .. })
                )
            }) {
                return self.return_from_handler(value, source);
            }
            self.cleanup_boundary(source, iir::cleanup::Boundary::TemporaryEnd)?;
        }
        self.emit_return(value, return_source, iir::cleanup::Boundary::Return)
    }

    fn emit_return(
        &mut self,
        value: &Value,
        return_source: Option<nir::program::SourceRange>,
        boundary: iir::cleanup::Boundary,
    ) -> Result<(), String> {
        if let Some(function) = self.function {
            let origin = return_source.unwrap_or(function.body.source);
            let has_runtime_postconditions = function.postconditions.iter().any(|condition| {
                !nir::program::is_spec_only_predicate(condition, &mut 100_000).unwrap_or(false)
            });
            if let Some(binding) = function.result_binding {
                self.bind(binding, value)?;
            } else if has_runtime_postconditions {
                self.retain_prepared_field(origin, 0, origin, value)?;
            }
            for condition in &function.postconditions {
                if nir::program::is_spec_only_predicate(condition, &mut 100_000).unwrap_or(false) {
                    continue;
                }
                let checked = self.expr(condition, 0)?;
                let origin = return_source.unwrap_or(function.body.source);
                self.guard_with_diagnostic(
                    &checked,
                    Some((
                        condition.source,
                        iir::cleanup::Boundary::PostconditionFailure(origin),
                    )),
                    Some(condition.source),
                )?;
            }
            if function.result_binding.is_none() && has_runtime_postconditions {
                self.finish_prepared_construction(origin)?;
            }
        }
        if let Some(source) = return_source {
            self.cleanup_boundary(source, boundary)?;
        } else if let Some(function) = self.function {
            self.cleanup_boundary(function.body.source, iir::cleanup::Boundary::FunctionEnd)?;
        } else if let Some(source) = self.closure_body {
            self.cleanup_boundary(source, iir::cleanup::Boundary::FunctionEnd)?;
        }
        self.machine_return(value, "null");
        Ok(())
    }

    fn choice(
        &mut self,
        condition: &Value,
        yes: &Expr,
        no: Option<&Expr>,
        ty: Ty,
        depth: usize,
    ) -> Result<Value, String> {
        self.choice_with_effects(condition, yes, no, ty, depth, None)
    }

    fn choice_with_effects(
        &mut self,
        condition: &Value,
        yes: &Expr,
        no: Option<&Expr>,
        ty: Ty,
        depth: usize,
        selected: Option<&effects::Environment>,
    ) -> Result<Value, String> {
        if condition.ty != Ty::Bool {
            return Err("host branch condition is not bool".into());
        }
        let left = self.fresh();
        let right = self.fresh();
        let end = self.fresh();
        let result = self.slot(ty.clone());
        self.line(format!(
            "br i1 {}, label %{left}, label %{right}",
            condition.text
        ));
        let outer = self.locals.clone();
        let outer_ssa = self.ssa_locals.clone();
        self.label(&left);
        let v = self.expr_with_effects(yes, depth, selected)?;
        let a = !self.terminated;
        if a {
            self.store(&result, &v)?;
            self.branch(&end);
        }
        self.locals = outer.clone();
        self.ssa_locals = outer_ssa.clone();
        self.label(&right);
        let v = if let Some(no) = no {
            self.expr_with_effects(no, depth, selected)?
        } else {
            Value::unit()
        };
        let b = !self.terminated;
        if b {
            self.store(&result, &v)?;
            self.branch(&end);
        }
        self.locals = outer;
        self.ssa_locals = outer_ssa;
        if !a && !b {
            return Ok(Value::unit());
        }
        self.label(&end);
        Ok(self.load(&result))
    }

    fn compare(&mut self, op: &str, a: Value, b: Value) -> Result<Value, String> {
        if a.ty == b.ty && matches!(a.ty, Ty::String | Ty::Symbol) {
            if !matches!(op, "eq" | "ne") {
                return Err("host strings and symbols only support equality".into());
            }
            let equal = self.string_equal(&a, &b);
            return Ok(if op == "eq" {
                equal
            } else {
                self.instruction(Ty::Bool, format!("xor i1 {}, true", equal.text))
            });
        }
        if a.ty != b.ty || !matches!(a.ty, Ty::Bool | Ty::Int(..) | Ty::FunctionPointer) {
            return Err("host scalar comparison representation mismatch".into());
        }
        if a.ty == Ty::Int(0, false) {
            return match op {
                "eq" | "ne" => Ok(Value {
                    ty: Ty::Bool,
                    text: (op == "eq").to_string(),
                }),
                _ => Err("host empty bit comparison only supports equality".into()),
            };
        }
        Ok(self.instruction(
            Ty::Bool,
            format!("icmp {op} {} {}, {}", a.ty.llvm(), a.text, b.text),
        ))
    }

    fn integer(&mut self, op: Op, a: Value, b: Value) -> Result<Value, String> {
        if a.ty != b.ty {
            return Err("host integer operand representation mismatch".into());
        }
        let Ty::Int(bits, signed) = a.ty else {
            return Err("host arithmetic requires a fixed integer".into());
        };
        let tag = if signed { "s" } else { "u" };
        match op {
            Op::Add | Op::Subtract | Op::Multiply => {
                let op = match op {
                    Op::Add => "add",
                    Op::Subtract => "sub",
                    _ => "mul",
                };
                let intrinsic = format!("llvm.{tag}{op}.with.overflow.i{bits}");
                let pair = format!("{{ i{bits}, i1 }}");
                self.declarations
                    .insert(format!("declare {pair} @{intrinsic}(i{bits}, i{bits})"));
                let raw = self.instruction(
                    a.ty.clone(),
                    format!(
                        "call {pair} @{intrinsic}(i{bits} {}, i{bits} {})",
                        a.text, b.text
                    ),
                );
                let overflow =
                    self.instruction(Ty::Bool, format!("extractvalue {pair} {}, 1", raw.text));
                let safe = self.instruction(Ty::Bool, format!("xor i1 {}, true", overflow.text));
                self.guard(&safe)?;
                Ok(self.instruction(a.ty.clone(), format!("extractvalue {pair} {}, 0", raw.text)))
            }
            Op::DivideTrunc | Op::RemainderTrunc => {
                let nonzero = self.compare(
                    "ne",
                    b.clone(),
                    Value {
                        ty: b.ty.clone(),
                        text: "0".into(),
                    },
                )?;
                self.guard(&nonzero)?;
                if signed {
                    let min = if bits == 128 {
                        i128::MIN.to_string()
                    } else {
                        (-(1i128 << (bits - 1))).to_string()
                    };
                    let is_min = self.compare(
                        "eq",
                        a.clone(),
                        Value {
                            ty: a.ty.clone(),
                            text: min,
                        },
                    )?;
                    let is_neg = self.compare(
                        "eq",
                        b.clone(),
                        Value {
                            ty: b.ty.clone(),
                            text: "-1".into(),
                        },
                    )?;
                    let bad = self
                        .instruction(Ty::Bool, format!("and i1 {}, {}", is_min.text, is_neg.text));
                    let good = self.instruction(Ty::Bool, format!("xor i1 {}, true", bad.text));
                    self.guard(&good)?;
                }
                let op = if op == Op::DivideTrunc { "div" } else { "rem" };
                Ok(self.instruction(
                    a.ty.clone(),
                    format!("{tag}{op} i{bits} {}, {}", a.text, b.text),
                ))
            }
            _ => {
                let predicate = match op {
                    Op::Equal => "eq".into(),
                    Op::NotEqual => "ne".into(),
                    Op::Less => format!("{tag}lt"),
                    Op::LessEqual => format!("{tag}le"),
                    Op::Greater => format!("{tag}gt"),
                    Op::GreaterEqual => format!("{tag}ge"),
                    _ => unreachable!(),
                };
                self.compare(&predicate, a, b)
            }
        }
    }

    fn expr(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        self.expr_with_effects(expr, depth, None)
    }

    fn expr_with_effects(
        &mut self,
        expr: &Expr,
        depth: usize,
        selected: Option<&effects::Environment>,
    ) -> Result<Value, String> {
        if self.terminated {
            return Ok(Value::unit());
        }
        if depth >= 128 || *self.fuel == 0 {
            return Err("host LLVM lowering budget exhausted".into());
        }
        *self.fuel -= 1;
        let result = self.inner(expr, depth + 1, selected);
        if result.is_ok() && !self.terminated {
            let transfers = self
                .cleanup
                .map(|s| {
                    s.transfers
                        .iter()
                        .filter(|t| t.source == expr.source)
                        .map(|t| (t.binding, t.fields.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for (binding, fields) in transfers {
                self.set_live(binding, &fields, false)?;
            }
        }
        if result.is_ok()
            && !self.terminated
            && !matches!(
                expr.kind,
                K::Block { .. } | K::CallPreparation { .. } | K::Return(_)
            )
            && !expr.shares_discard_temporary_boundary()
        {
            self.cleanup_boundary(expr.source, iir::cleanup::Boundary::TemporaryEnd)?;
        }
        result.map_err(|e| format!("{}..{}: {e}", expr.source.start, expr.source.end))
    }

    #[inline(never)]
    fn inner(
        &mut self,
        expr: &Expr,
        depth: usize,
        selected: Option<&effects::Environment>,
    ) -> Result<Value, String> {
        if selected.is_some()
            && !matches!(
                expr.kind,
                K::Call { .. }
                    | K::Block { .. }
                    | K::CallPreparation { .. }
                    | K::If { .. }
                    | K::Match { .. }
                    | K::EffectComputation { .. }
            )
        {
            return Err("host mapped computation requires an explicit execution boundary".into());
        }
        match &expr.kind {
            K::UnsafeScope(body)
            | K::Snapshot(body)
            | K::AssertReachability { value: body, .. } => self.expr(body, depth),
            K::EffectComputation { .. } if selected.is_some() => {
                self.inner_selected_effect(expr, depth, selected.unwrap())
            }
            K::EffectResume(_)
            | K::EffectComputation { .. }
            | K::EffectRun { .. }
            | K::EffectHandle { .. }
            | K::EffectRequest { .. } => self.effect(expr, depth),
            K::Closure { .. } => self.closure(expr, depth),
            K::TraitObjectType { .. } => {
                Err("host cannot emit symbolic dyn Trait type at runtime".into())
            }
            K::DynCast(cast) => self.dyn_cast(expr, cast, depth),
            K::DynCall(call) => self.dyn_call(expr, call, depth),
            K::Function(_) | K::FunctionInstance { .. } | K::TraitMethod { .. } => {
                self.callable(expr)
            }
            K::OptionalAbsent | K::OptionalPresent(_) => self.optional(expr, depth),
            K::Variant { index, fields, .. } => {
                self.variant(expr.source, *index, fields, &expr.ty, depth)
            }
            K::Array(fields) => self.array(expr.source, fields, &expr.ty, depth),
            K::Tuple(fields) | K::AnonymousRecord { fields } | K::Record { fields, .. } => {
                if matches!(expr.kind, K::Record { .. })
                    && self.is_bit_packed_type(&expr.ty)
                    && let Some(value) = self.try_lower_bitvec_expr(expr, depth)?
                {
                    return Ok(value);
                }
                self.record(expr.source, fields, &expr.ty, depth)
            }
            K::AddressOf(place) => self.address(place, depth),
            K::ConstAddress { declaration, value } => self.const_address(*declaration, value),
            K::StaticAddress(declaration) => self.static_address(*declaration),
            K::Unit => Ok(Value::unit()),
            K::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => self.let_pattern(
                expr.source,
                pattern,
                value,
                guard.as_deref(),
                otherwise.as_deref(),
                depth,
            ),
            K::EnumName(value) => self.enum_name(value, depth),
            K::TextQuery { subject, query } => self.text_query(expr, subject, *query, depth),
            K::Block { .. } | K::CallPreparation { .. } => self.inner_block(expr, depth, selected),
            K::Let { binding, value } => self.inner_let(*binding, value, depth),
            K::Discard(inner) => self.inner_discard(expr, inner, depth),
            K::Match { .. } => self.inner_match(expr, depth, selected),
            K::If { .. } => self.inner_if(expr, depth, selected),
            K::Loop { .. } => self.inner_loop(expr, depth),
            K::Call { .. } => self.inner_call(expr, depth, selected),
            K::Intrinsic { inputs, .. } => self.inner_intrinsic(expr, inputs, depth),
            K::Literal(_)
            | K::Local(_)
            | K::ReadPointer(_)
            | K::PointerAnonymousField { .. }
            | K::PointerField { .. }
            | K::FieldPtr { .. }
            | K::WritePointer { .. }
            | K::AnonymousField { .. }
            | K::Field { .. }
            | K::NamedField { .. }
            | K::Assign { .. } => self.inner_access(expr, depth),
            K::ConstructStruct { fields } => self.construct_struct(fields, &expr.ty, depth),
            K::ConstructEnum { variant, fields } => {
                self.construct_enum(expr.source, variant, fields, &expr.ty, depth)
            }
            K::EnumVariantIndex(pointer) => self.enum_variant_index(pointer, &expr.ty, depth),
            K::EnumVariantFieldPtr {
                pointer,
                variant,
                field,
            } => self.enum_variant_field_ptr(pointer, variant, field, &expr.ty, depth),
            K::TupleAppend { tuple, element } => self.tuple_append(tuple, element, &expr.ty, depth),
            K::Break(_)
            | K::Continue(_)
            | K::Return(_)
            | K::RequirePredicate(_)
            | K::EnsurePredicate(_)
            | K::CheckPredicate(_) => self.inner_control(expr, depth),
            K::And(..) | K::Or(..) | K::Not(_) => self.inner_logic(expr, depth),
            K::FloatBinary { op, left, right } => {
                self.inner_float_binary(expr as *const Expr as usize, *op, left, right, depth)
            }
            K::IntegerBinary { .. }
            | K::FloatNegate(_)
            | K::IntegerNegate(_)
            | K::TemplateEqual(..)
            | K::SymbolName(_)
            | K::ScalarEqual(..)
            | K::ScalarLess(..)
            | K::ScalarLessEqual(..)
            | K::ScalarGreater(..)
            | K::ScalarGreaterEqual(..) => self.inner_arithmetic(expr, depth),
            K::ErrorConvert { .. }
            | K::BitAssign { .. }
            | K::BitUpdate { .. }
            | K::BitWritePointer { .. }
            | K::ComptimeIntegerConvert(_)
            | K::ComptimeFloatConvert(_)
            | K::TypeLayout { .. }
            | K::TypeKind { .. }
            | K::TypeQualified { .. }
            | K::TypeNotSized { .. }
            | K::TypeHasField { .. }
            | K::IntegerRepresentation(_)
            | K::TryIntegerConvert(_)
            | K::PrimitiveConvert(_)
            | K::TakeBits(_)
            | K::BitEqual(..)
            | K::BitConcat(..)
            | K::BitSlice { .. }
            | K::BitIndex(..)
            | K::BitWindow { .. }
            | K::BitConvert(_)
            | K::NewtypeConvert(_) => self.inner_conversions_and_bits(expr, depth),
            _ => self.inner_unimplemented(expr),
        }
    }

    fn resolve_field_name(&self, mut field: &Expr) -> Result<String, String> {
        loop {
            match &field.kind {
                K::TypeValue(Term::Symbol(name)) | K::ComptimeValue(Term::Symbol(name)) => {
                    return Ok(name.to_string());
                }
                K::Literal(nir::program::Literal::Symbol(name)) => return Ok(name.clone()),
                K::Block {
                    statements,
                    result: Some(res),
                }
                | K::CallPreparation {
                    statements,
                    result: Some(res),
                } if statements.is_empty() => field = res,
                K::UnsafeScope(inner)
                | K::Snapshot(inner)
                | K::AssertReachability { value: inner, .. } => field = inner,
                _ => return Err("host field access requires a resolved Symbol field name".into()),
            }
        }
    }

    fn resolve_named_field(&self, subject_ty: &Term, name: &str) -> Result<usize, String> {
        match subject_ty {
            Term::Record(fields) => fields
                .iter()
                .position(|(field_name, _)| field_name == name)
                .ok_or_else(|| format!("host record has no field '{name}'")),
            Term::Nominal { .. } => {
                let instance = self
                    .graph
                    .nominals
                    .iter()
                    .find(|entry| entry.ty == *subject_ty)
                    .ok_or_else(|| format!("host nominal layout missing for {subject_ty}"))?;
                let iir::NominalDefinition::Struct(def) = &instance.definition else {
                    return Err(format!("host type {subject_ty} is not a struct"));
                };
                def.fields
                    .iter()
                    .position(|(field_name, _)| field_name == name)
                    .ok_or_else(|| format!("host struct has no field '{name}'"))
            }
            _ => Err(format!(
                "host field lookup requires a struct or record, got {subject_ty}"
            )),
        }
    }

    #[inline(never)]
    fn inner_selected_effect(
        &mut self,
        expr: &Expr,
        depth: usize,
        selected: &effects::Environment,
    ) -> Result<Value, String> {
        *self.fuel = self
            .fuel
            .checked_sub(selected.len())
            .ok_or("host mapped environment budget exhausted")?;
        let previous = std::mem::replace(&mut self.effects, selected.to_vec());
        let result = self.effect(expr, depth);
        self.effects = previous;
        result
    }

    #[inline(never)]
    fn inner_block(
        &mut self,
        expr: &Expr,
        depth: usize,
        selected: Option<&effects::Environment>,
    ) -> Result<Value, String> {
        let (K::Block { statements, result } | K::CallPreparation { statements, result }) =
            &expr.kind
        else {
            unreachable!()
        };
        let saved = self.locals.clone();
        let saved_ssa = self.ssa_locals.clone();
        for statement in statements {
            self.expr(statement, depth)?;
        }
        let value = if let Some(result) = result {
            self.expr_with_effects(result, depth, selected)?
        } else {
            Value::unit()
        };
        if !self.terminated && matches!(expr.kind, K::Block { .. } | K::CallPreparation { .. }) {
            self.cleanup_boundary(expr.source, iir::cleanup::Boundary::ScopeEnd)?;
        }
        self.locals = saved;
        self.ssa_locals = saved_ssa;
        Ok(value)
    }

    #[inline(never)]
    pub(super) fn expr_for_nan_oblivious_consumer(
        &mut self,
        expr: &Expr,
        depth: usize,
    ) -> Result<Value, String> {
        let prev = self.unnormalized_float_node;
        if matches!(expr.kind, K::FloatBinary { .. })
            && matches!(expr.ty, Term::Primitive(P::F16 | P::F32 | P::F64))
        {
            self.unnormalized_float_node = Some(expr as *const Expr as usize);
        } else {
            self.unnormalized_float_node = None;
        }
        let result = self.expr(expr, depth);
        self.unnormalized_float_node = prev;
        result
    }

    #[inline(never)]
    fn inner_let(&mut self, binding: LocalId, value: &Expr, depth: usize) -> Result<Value, String> {
        let value = if self.nan_oblivious_locals.contains(&binding) {
            self.expr_for_nan_oblivious_consumer(value, depth)?
        } else {
            self.expr(value, depth)?
        };
        if !self.terminated {
            self.bind(binding, &value)?;
        }
        Ok(Value::unit())
    }

    #[inline(never)]
    fn inner_discard(&mut self, expr: &Expr, inner: &Expr, depth: usize) -> Result<Value, String> {
        let value = self.expr(inner, depth)?;
        if !self.terminated {
            self.cleanup_discard(expr.source, inner.source, &value)?;
        }
        Ok(Value::unit())
    }

    #[inline(never)]
    fn inner_match(
        &mut self,
        expr: &Expr,
        depth: usize,
        selected: Option<&effects::Environment>,
    ) -> Result<Value, String> {
        let K::Match { value, arms } = &expr.kind else {
            unreachable!()
        };
        let value_ty = value.ty.clone();
        let value = self.expr(value, depth)?;
        if self.terminated {
            Ok(Value::unit())
        } else if let Some(result) = self.try_lower_match_dag(
            expr.source,
            &value,
            &value_ty,
            arms,
            &expr.ty,
            depth,
            selected,
        )? {
            Ok(result)
        } else {
            self.match_with_fallback(value, arms, &expr.ty, depth, None, None, selected)
        }
    }

    #[inline(never)]
    fn inner_if(
        &mut self,
        expr: &Expr,
        depth: usize,
        selected: Option<&effects::Environment>,
    ) -> Result<Value, String> {
        let K::If {
            condition,
            then_branch,
            else_branch,
        } = &expr.kind
        else {
            unreachable!()
        };
        if self.is_elided_assumes_short_circuit_if(expr, then_branch, else_branch.as_deref()) {
            return Ok(Value::unit());
        }
        let condition = self.expr(condition, depth)?;
        if self.terminated {
            Ok(Value::unit())
        } else {
            self.choice_with_effects(
                &condition,
                then_branch,
                else_branch.as_deref(),
                if expr.ty == Term::Primitive(P::Never) {
                    Ty::Unit
                } else {
                    return_repr(self.graph, &expr.ty, self.checked)?
                },
                depth,
                selected,
            )
        }
    }

    #[inline(never)]
    fn inner_loop(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        let K::Loop { identity, body } = &expr.kind else {
            unreachable!()
        };
        let head = self.fresh();
        let end = self.fresh();
        self.branch(&head);
        self.label(&head);
        let control = if self.checked && self.loop_destinations.contains(identity) {
            Some((self.control_token(), self.control_token()))
        } else {
            None
        };
        self.loops.insert(
            *identity,
            frames::LoopTarget {
                control,
                head: head.clone(),
                end: end.clone(),
                owner: self
                    .cleanup
                    .map(|scope| (scope.instance.clone(), scope.context.clone())),
            },
        );
        self.expr(body, depth)?;
        if !self.terminated {
            self.branch(&head);
        }
        self.loops.remove(identity);
        self.label(&end);
        if expr.ty == Term::Primitive(P::Never) {
            self.line("unreachable");
            self.terminated = true;
        }
        Ok(Value::unit())
    }

    #[inline(never)]
    fn inner_call(
        &mut self,
        expr: &Expr,
        depth: usize,
        selected: Option<&effects::Environment>,
    ) -> Result<Value, String> {
        let K::Call {
            callee,
            arguments,
            parameter_bindings,
            env_arguments,
        } = &expr.kind
        else {
            unreachable!()
        };
        // The target expression runs once, before any argument effects.
        let function = self.expr(callee, depth)?;
        if self.terminated {
            return Ok(Value::unit());
        }
        if matches!(function.ty, Ty::Closure(_)) {
            if self.checked && !self.has_checked_closure_call(expr.source)? {
                // This invocation has no acquired resource frame within
                // an otherwise checked parent. Keep the syntactic arm,
                // but never execute its callback without that evidence.
                // In particular, do not borrow another call's frame or
                // fall back to the canonical unchecked lambda body.
                self.emit_trap();
                self.line("unreachable");
                self.terminated = true;
                return Ok(Value::unit());
            }
            self.check_closure_receiver(callee, arguments)?;
        }
        let (function, environment) = self.closure_callee(callee, function)?;
        let function = self.specialize_closure_call(expr.source, function)?;
        let specialized_named = self.specialize_named_call(expr.source, function.clone())?;
        let ext_closure_envs = self.call_external_cleanup_env_slots(expr.source)?;
        if !ext_closure_envs.is_empty()
            && (matches!(
                callee.kind,
                K::Function(_) | K::FunctionInstance { .. } | K::TraitMethod { .. }
            ) || specialized_named.text != function.text)
        {
            return Err(
                "host mixed named and closure dispatch with external cleanup environments is not supported"
                    .into(),
            );
        }
        let function = specialized_named;
        let Term::Function { parameters, result } = callee.ty.callable_signature() else {
            return Err("host callee has no concrete function signature".into());
        };
        let mut values = vec![None; parameters.len()];
        let has_defaults = arguments.iter().any(|argument| argument.is_default);
        let caller = has_defaults.then(|| self.locals.clone());
        let caller_ssa = has_defaults.then(|| self.ssa_locals.clone());
        let mut frame = BTreeMap::new();
        for argument in arguments {
            if let Some(caller_locals) = caller.as_ref() {
                self.locals = caller_locals.clone();
                if argument.is_default {
                    self.locals.extend(frame.clone());
                    self.ssa_locals.clear();
                } else if let Some(saved_ssa) = caller_ssa.as_ref() {
                    self.ssa_locals = saved_ssa.clone();
                }
            }
            let value = if argument.is_default {
                self.eval_default(
                    expr.source,
                    argument,
                    frame.clone(),
                    caller.clone().unwrap_or_default(),
                    depth,
                )?
            } else {
                self.expr(&argument.value, depth)?
            };
            if self.terminated {
                if let Some(caller_locals) = caller {
                    self.locals = caller_locals;
                }
                if let Some(saved_ssa) = caller_ssa {
                    self.ssa_locals = saved_ssa;
                }
                return Ok(Value::unit());
            }
            self.retain_prepared_field(
                expr.source,
                argument.parameter,
                argument.value.source,
                &value,
            )?;
            let cell = values
                .get_mut(argument.parameter)
                .ok_or("host call slot out of range")?;
            if cell.is_some() {
                return Err("host duplicate call slot".into());
            }
            if has_defaults
                && let Some(binding) = parameter_bindings.get(argument.parameter)
            {
                let slot = self.slot(value.ty.clone());
                self.store(&slot, &value)?;
                frame.insert(*binding, slot);
            }
            *cell = Some(value);
        }
        if let Some(caller_locals) = caller {
            self.locals = caller_locals;
        }
        if let Some(saved_ssa) = caller_ssa {
            self.ssa_locals = saved_ssa;
        }
        let mut env_values = Vec::with_capacity(env_arguments.len());
        for env_arg in env_arguments {
            let value = self.expr(env_arg, depth)?;
            if self.terminated {
                return Ok(Value::unit());
            }
            if value.ty != repr(self.graph, &env_arg.ty, self.checked)? {
                return Err("host call runtime environment representation mismatch".into());
            }
            env_values.push(value);
        }
        let method_frame = self.method_entry(callee, &values, expr.source, depth)?;
        let mut args = environment
            .into_iter()
            .map(|slot| format!("ptr {}", slot.pointer))
            .collect::<Vec<_>>();
        for (value, parameter) in values.into_iter().zip(parameters) {
            let value = value.ok_or("host missing call slot")?;
            if parameter.sort != Sort::Runtime
                || value.ty != repr(self.graph, &parameter.ty, self.checked)?
            {
                return Err("host call input representation mismatch".into());
            }
            if value.ty != Ty::Unit {
                args.push(format!("{} {}", value.ty.llvm(), value.text));
            }
        }
        for value in env_values {
            if value.ty != Ty::Unit {
                args.push(format!("{} {}", value.ty.llvm(), value.text));
            }
        }
        for (binding, term) in ext_closure_envs {
            let slot = self
                .locals
                .get(&binding)
                .cloned()
                .ok_or("host closure call missing external cleanup environment slot")?;
            if slot.ty != repr(self.graph, &term, self.checked)? {
                return Err(
                    "host closure call external cleanup environment representation mismatch".into(),
                );
            }
            args.push(format!("ptr {}", slot.pointer));
        }
        let (row, logical_result) = effects::row_result(result);
        args.extend(self.effect_arguments(row, selected)?);
        let ty = return_repr(self.graph, result, self.checked)?;
        let mut call_attr_suffix = String::new();
        if !function.text.starts_with('@')
            && let Some(cs) = self.callsite_behavior(expr.source)
            && let Some(table) = self.attr_table.as_deref_mut()
            && let Some(group) = table.intern_callsite(&cs.behavior)
        {
            call_attr_suffix = format!(" #{group}");
        }
        self.finish_prepared_construction(expr.source)?;
        let (value, ctrl) = self.machine_call(&function.text, &args, ty, &call_attr_suffix);
        if let Some(ctrl) = ctrl {
            self.accept_control(&ctrl, expr.source, !row.is_empty())?;
        }
        if *logical_result == Term::Primitive(P::Never) {
            self.line("unreachable");
            self.terminated = true;
        } else {
            self.method_exit(method_frame, &value, depth)?;
        }
        Ok(value)
    }

    #[inline(never)]
    fn inner_intrinsic(
        &mut self,
        expr: &Expr,
        inputs: &[Expr],
        depth: usize,
    ) -> Result<Value, String> {
        let checked = nir::intrinsics::checked(expr).map_err(str::to_owned)?;
        let mut values = Vec::new();
        for input in inputs {
            values.push(self.expr(input, depth)?);
            if self.terminated {
                return Ok(Value::unit());
            }
        }
        if checked.operation().is_platform() {
            return self.platform_intrinsic(checked.operation(), &values);
        }
        if checked.operation().is_memory() {
            let result_ty = repr(self.graph, &expr.ty, self.checked)?;
            return self.memory_intrinsic(checked.operation(), &values, result_ty);
        }
        if checked.operation().is_atomic() {
            let result_ty = repr(self.graph, &expr.ty, self.checked)?;
            return self.atomic_intrinsic(checked.operation(), &values, result_ty);
        }
        if checked.operation().is_control_runtime() {
            return self.control_runtime_intrinsic(checked.operation(), &values, expr.source);
        }
        if checked.operation().is_continuation() {
            let result_ty = repr(self.graph, &expr.ty, self.checked)?;
            return self.continuation_intrinsic(checked.operation(), &values, result_ty);
        }
        if checked.operation().is_x86() {
            let result_ty = repr(self.graph, &expr.ty, self.checked)?;
            return self.x86_intrinsic(checked.operation(), &values, result_ty);
        }
        let width = checked
            .validate_target_layout(self.graph.target)
            .map_err(str::to_owned)?
            .ok_or("host intrinsic requires concrete width (platform integers need an explicit pointer-width)")?;
        let ty = repr(self.graph, &expr.ty, self.checked)?;
        if checked.operation().is_float_predicate() {
            let input = &values[0];
            if ty != Ty::Bool
                || !matches!(
                    input.ty,
                    Ty::Float16 | Ty::BFloat16 | Ty::Float32 | Ty::Float64
                )
            {
                return Err("host float predicate representation mismatch".into());
            }
            if checked.operation() == nir::intrinsics::Operation::SignBit {
                let bits = self.to_bits(input.clone())?;
                let width = bits::bit_width(&bits.ty).ok_or("float sign has no bit width")?;
                return Ok(
                    self.instruction(Ty::Bool, format!("icmp slt i{width} {}, 0", bits.text))
                );
            }
            if matches!(input.ty, Ty::Float16 | Ty::BFloat16) {
                return self.half_float_predicate(input.clone(), checked.operation());
            }
            let mask = match checked.operation() {
                nir::intrinsics::Operation::IsNan => 3,
                nir::intrinsics::Operation::IsInfinite => 516,
                nir::intrinsics::Operation::IsFinite => 504,
                nir::intrinsics::Operation::IsNormal => 264,
                nir::intrinsics::Operation::IsSubnormal => 144,
                _ => unreachable!(),
            };
            let symbol = format!("llvm.is.fpclass.f{width}");
            self.declarations.insert(format!(
                "declare i1 @{symbol}({}, i32 immarg)",
                input.ty.llvm()
            ));
            return Ok(self.instruction(
                Ty::Bool,
                format!(
                    "call i1 @{symbol}({} {}, i32 {mask})",
                    input.ty.llvm(),
                    input.text
                ),
            ));
        }
        let op = checked.operation();
        if matches!(
            op,
            nir::intrinsics::Operation::AddOverflow
                | nir::intrinsics::Operation::SubOverflow
                | nir::intrinsics::Operation::MulOverflow
        ) {
            let a = &values[0];
            let b = &values[1];
            let Ty::Int(bits, signed) = a.ty else {
                return Err("host overflow predicate requires integer operands".into());
            };
            if ty != Ty::Bool || b.ty != a.ty || bits != width {
                return Err("host overflow predicate representation mismatch".into());
            }
            let prefix = if signed { "s" } else { "u" };
            let stem = match op {
                nir::intrinsics::Operation::AddOverflow => "add",
                nir::intrinsics::Operation::SubOverflow => "sub",
                nir::intrinsics::Operation::MulOverflow => "mul",
                _ => unreachable!(),
            };
            let symbol = format!("llvm.{prefix}{stem}.with.overflow.i{width}");
            self.declarations.insert(format!(
                "declare {{ i{width}, i1 }} @{symbol}(i{width}, i{width})"
            ));
            let pair_name = self.fresh();
            self.line(format!(
                "%{pair_name} = call {{ i{width}, i1 }} @{symbol}(i{width} {}, i{width} {})",
                a.text, b.text
            ));
            return Ok(self.instruction(
                Ty::Bool,
                format!("extractvalue {{ i{width}, i1 }} %{pair_name}, 1"),
            ));
        }
        if op.has_u32_shift() {
            let a = &values[0];
            let rhs = &values[1];
            let Ty::Int(bits, signed) = ty else {
                return Err("host wrapping shift requires integer type".into());
            };
            if a.ty != ty || rhs.ty != Ty::Int(32, false) || bits != width {
                return Err("host wrapping shift representation mismatch".into());
            }
            let mask = width - 1;
            let masked =
                self.instruction(Ty::Int(32, false), format!("and i32 {}, {mask}", rhs.text));
            let amt = if width == 32 {
                masked.text
            } else if width < 32 {
                self.instruction(
                    Ty::Int(width, false),
                    format!("trunc i32 {} to i{width}", masked.text),
                )
                .text
            } else {
                self.instruction(
                    Ty::Int(width, false),
                    format!("zext i32 {} to i{width}", masked.text),
                )
                .text
            };
            let inst = match op {
                nir::intrinsics::Operation::WrappingShl => "shl",
                nir::intrinsics::Operation::WrappingShr => {
                    if signed {
                        "ashr"
                    } else {
                        "lshr"
                    }
                }
                _ => unreachable!(),
            };
            return Ok(self.instruction(ty, format!("{inst} i{width} {}, {amt}", a.text)));
        }
        if op.has_integer_exponent() {
            if !matches!(ty, Ty::Float16 | Ty::BFloat16 | Ty::Float32 | Ty::Float64)
                || values[0].ty != ty
                || values[1].ty != Ty::Int(32, true)
            {
                return Err("host integer-exponent operand representation mismatch".into());
            }
            if op == nir::intrinsics::Operation::IntegerPower
                && matches!(ty, Ty::Float16 | Ty::BFloat16)
            {
                let wide = if ty == Ty::BFloat16 {
                    self.widen_bfloat(&values[0])
                } else {
                    self.instruction(
                        Ty::Float32,
                        format!("fpext half {} to float", values[0].text),
                    )
                };
                self.declarations
                    .insert("declare float @llvm.powi.f32.i32(float, i32)".into());
                let res = self.instruction(
                    Ty::Float32,
                    format!(
                        "call float @llvm.powi.f32.i32(float {}, i32 {})",
                        wide.text, values[1].text
                    ),
                );
                return Ok(if ty == Ty::BFloat16 {
                    self.round_bfloat(&res)
                } else {
                    self.instruction(Ty::Float16, format!("fptrunc float {} to half", res.text))
                });
            }
            if ty == Ty::BFloat16 {
                return self.bfloat_intrinsic(op, &values);
            }
            let scalar = ty.llvm();
            let symbol = format!("llvm.{}.f{width}.i32", op.name());
            self.declarations
                .insert(format!("declare {scalar} @{symbol}({scalar}, i32)"));
            return Ok(self.instruction(
                ty,
                format!(
                    "call {scalar} @{symbol}({scalar} {}, i32 {})",
                    values[0].text, values[1].text
                ),
            ));
        }
        if op.returns_i32()
            || matches!(
                op,
                nir::intrinsics::Operation::Tan
                    | nir::intrinsics::Operation::Asin
                    | nir::intrinsics::Operation::Acos
                    | nir::intrinsics::Operation::Atan
                    | nir::intrinsics::Operation::Atan2
                    | nir::intrinsics::Operation::Sinh
                    | nir::intrinsics::Operation::Cosh
                    | nir::intrinsics::Operation::Tanh
                    | nir::intrinsics::Operation::Asinh
                    | nir::intrinsics::Operation::Acosh
                    | nir::intrinsics::Operation::Atanh
                    | nir::intrinsics::Operation::Cbrt
                    | nir::intrinsics::Operation::Hypot
                    | nir::intrinsics::Operation::Expm1
                    | nir::intrinsics::Operation::Log1p
                    | nir::intrinsics::Operation::Fdim
                    | nir::intrinsics::Operation::NextAfter
                    | nir::intrinsics::Operation::Erf
                    | nir::intrinsics::Operation::Erfc
                    | nir::intrinsics::Operation::Tgamma
                    | nir::intrinsics::Operation::Lgamma
                    | nir::intrinsics::Operation::RemQuoRem
            )
            || (matches!(
                op,
                nir::intrinsics::Operation::Sine
                    | nir::intrinsics::Operation::Cosine
                    | nir::intrinsics::Operation::Exponential
                    | nir::intrinsics::Operation::Exponential2
                    | nir::intrinsics::Operation::NaturalLog
                    | nir::intrinsics::Operation::Log2
                    | nir::intrinsics::Operation::Log10
                    | nir::intrinsics::Operation::Power
            ) && matches!(values[0].ty, Ty::Float16 | Ty::BFloat16))
        {
            return self.float_libm_or_half_intrinsic(op, &values, ty);
        }
        if values.iter().any(|value| value.ty != ty) {
            return Err("host intrinsic operand representation mismatch".into());
        }
        if matches!(
            op,
            nir::intrinsics::Operation::WrappingAdd
                | nir::intrinsics::Operation::WrappingSub
                | nir::intrinsics::Operation::WrappingMul
        ) {
            let inst = match op {
                nir::intrinsics::Operation::WrappingAdd => "add",
                nir::intrinsics::Operation::WrappingSub => "sub",
                nir::intrinsics::Operation::WrappingMul => "mul",
                _ => unreachable!(),
            };
            return Ok(self.instruction(
                ty.clone(),
                format!(
                    "{inst} {} {}, {}",
                    ty.llvm(),
                    values[0].text,
                    values[1].text
                ),
            ));
        }
        if op == nir::intrinsics::Operation::MulHigh {
            let Ty::Int(bits, signed) = ty else {
                return Err("host mul_high requires integer operands".into());
            };
            let wide = bits * 2;
            let ext = if signed { "sext" } else { "zext" };
            let ea = self.instruction(
                Ty::Int(wide, signed),
                format!("{ext} i{bits} {} to i{wide}", values[0].text),
            );
            let eb = self.instruction(
                Ty::Int(wide, signed),
                format!("{ext} i{bits} {} to i{wide}", values[1].text),
            );
            let prod = self.instruction(
                Ty::Int(wide, signed),
                format!("mul i{wide} {}, {}", ea.text, eb.text),
            );
            let shifted = self.instruction(
                Ty::Int(wide, false),
                format!("lshr i{wide} {}, {bits}", prod.text),
            );
            return Ok(self.instruction(ty, format!("trunc i{wide} {} to i{bits}", shifted.text)));
        }
        if checked.operation() == nir::intrinsics::Operation::FusedMultiplyAdd
            && matches!(ty, Ty::Float16 | Ty::BFloat16)
        {
            return Ok(self.half_fma(&values));
        }
        if ty == Ty::BFloat16 {
            return self.bfloat_intrinsic(checked.operation(), &values);
        }
        // These target operations lower to LLVM instructions, not to
        // fictitious llvm.bit_* functions. Both inputs above are
        // evaluated once in source order, even for zero/all-one masks.
        let bit_operation = match checked.operation() {
            nir::intrinsics::Operation::BitAnd => Some("and"),
            nir::intrinsics::Operation::BitOr => Some("or"),
            nir::intrinsics::Operation::BitXor => Some("xor"),
            _ => None,
        };
        if let Some(operation) = bit_operation {
            return Ok(self.instruction(
                ty.clone(),
                format!(
                    "{operation} {} {}, {}",
                    ty.llvm(),
                    values[0].text,
                    values[1].text
                ),
            ));
        }
        // LLVM 21's native minimumNumber lowering can lose signed-zero
        // ordering. Use the propagating intrinsic plus explicit single-NaN
        // selection; both inputs above are still evaluated exactly once.
        let number_operation = matches!(
            checked.operation(),
            nir::intrinsics::Operation::MinimumNumber | nir::intrinsics::Operation::MaximumNumber
        );
        let operation = match checked.operation() {
            nir::intrinsics::Operation::SaturatingAdd => {
                if matches!(ty, Ty::Int(_, true)) {
                    "sadd.sat"
                } else {
                    "uadd.sat"
                }
            }
            nir::intrinsics::Operation::SaturatingSubtract => {
                if matches!(ty, Ty::Int(_, true)) {
                    "ssub.sat"
                } else {
                    "usub.sat"
                }
            }
            nir::intrinsics::Operation::IntegerMinimum => {
                if matches!(ty, Ty::Int(_, true)) {
                    "smin"
                } else {
                    "umin"
                }
            }
            nir::intrinsics::Operation::IntegerMaximum => {
                if matches!(ty, Ty::Int(_, true)) {
                    "smax"
                } else {
                    "umax"
                }
            }
            nir::intrinsics::Operation::MinimumNumber => "minimum",
            nir::intrinsics::Operation::MaximumNumber => "maximum",
            operation => operation.name(),
        };
        let suffix = match &ty {
            Ty::Float16 | Ty::Float32 | Ty::Float64 => format!("f{width}"),
            Ty::Int(bits, _) if *bits == width => format!("i{width}"),
            _ => return Err("host intrinsic scalar representation mismatch".into()),
        };
        let symbol = format!("llvm.{operation}.{suffix}");
        let total_integer = matches!(
            checked.operation(),
            nir::intrinsics::Operation::LeadingZeros
                | nir::intrinsics::Operation::TrailingZeros
                | nir::intrinsics::Operation::WrappingAbsoluteValue
        );
        let mut parameters = vec![ty.llvm(); checked.operation().operand_count()].join(", ");
        if total_integer {
            parameters.push_str(", i1 immarg");
        }
        self.declarations
            .insert(format!("declare {} @{symbol}({parameters})", ty.llvm()));
        let mut arguments = values
            .iter()
            .map(|v| format!("{} {}", ty.llvm(), v.text))
            .collect::<Vec<_>>()
            .join(", ");
        // Zero counts and wrapping absolute value are total, including
        // zero and INT_MIN. The poison flag is a lowering constant,
        // never an extra source argument.
        if total_integer {
            arguments.push_str(", i1 false");
        }
        let reduced = self.instruction(
            ty.clone(),
            format!("call {} @{symbol}({arguments})", ty.llvm()),
        );
        if number_operation {
            let a = &values[0];
            let b = &values[1];
            let a_nan = self.instruction(
                Ty::Bool,
                format!("fcmp uno {} {}, {}", ty.llvm(), a.text, a.text),
            );
            let b_nan = self.instruction(
                Ty::Bool,
                format!("fcmp uno {} {}, {}", ty.llvm(), b.text, b.text),
            );
            let single_nan =
                self.instruction(Ty::Bool, format!("xor i1 {}, {}", a_nan.text, b_nan.text));
            let numeric = self.instruction(
                ty.clone(),
                format!(
                    "select i1 {}, {} {}, {} {}",
                    a_nan.text,
                    ty.llvm(),
                    b.text,
                    ty.llvm(),
                    a.text
                ),
            );
            Ok(self.instruction(
                ty.clone(),
                format!(
                    "select i1 {}, {} {}, {} {}",
                    single_nan.text,
                    ty.llvm(),
                    numeric.text,
                    ty.llvm(),
                    reduced.text
                ),
            ))
        } else {
            Ok(reduced)
        }
    }

    fn float_libm_or_half_intrinsic(
        &mut self,
        op: nir::intrinsics::Operation,
        values: &[Value],
        result_ty: Ty,
    ) -> Result<Value, String> {
        use nir::intrinsics::Operation as Op;
        let input_ty = values
            .first()
            .ok_or("host float intrinsic requires operand")?
            .ty
            .clone();
        if !matches!(
            input_ty,
            Ty::Float16 | Ty::BFloat16 | Ty::Float32 | Ty::Float64
        ) || values.iter().any(|v| v.ty != input_ty)
        {
            return Err("host float intrinsic operand representation mismatch".into());
        }
        if op == Op::NextAfter && matches!(input_ty, Ty::Float16 | Ty::BFloat16) {
            return self.half_nextafter(input_ty, &values[0], &values[1]);
        }
        if matches!(input_ty, Ty::Float16 | Ty::BFloat16) {
            let mut wide = Vec::with_capacity(values.len());
            for v in values {
                wide.push(if input_ty == Ty::BFloat16 {
                    self.widen_bfloat(v)
                } else {
                    self.instruction(Ty::Float32, format!("fpext half {} to float", v.text))
                });
            }
            let wide_res_ty = if op.returns_i32() {
                Ty::Int(32, true)
            } else {
                Ty::Float32
            };
            let res = self.float_libm_or_half_intrinsic(op, &wide, wide_res_ty)?;
            return Ok(if op.returns_i32() {
                res
            } else if input_ty == Ty::BFloat16 {
                self.round_bfloat(&res)
            } else {
                self.instruction(Ty::Float16, format!("fptrunc float {} to half", res.text))
            });
        }
        let is_f32 = input_ty == Ty::Float32;
        let scalar = input_ty.llvm();
        let f_suffix = if is_f32 { "f" } else { "" };
        if matches!(
            op,
            Op::Sine
                | Op::Cosine
                | Op::Exponential
                | Op::Exponential2
                | Op::NaturalLog
                | Op::Log2
                | Op::Log10
                | Op::Power
        ) {
            let bits = if is_f32 { 32 } else { 64 };
            let symbol = format!("llvm.{}.f{bits}", op.name());
            let params = vec![scalar.as_str(); values.len()].join(", ");
            self.declarations
                .insert(format!("declare {scalar} @{symbol}({params})"));
            let args = values
                .iter()
                .map(|v| format!("{scalar} {}", v.text))
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(self.instruction(result_ty, format!("call {scalar} @{symbol}({args})")));
        }
        if matches!(op, Op::Lgamma | Op::LgammaSign) {
            let sym = if is_f32 { "lgammaf_r" } else { "lgamma_r" };
            self.declarations
                .insert(format!("declare {scalar} @{sym}({scalar}, ptr)"));
            let sign_slot = self.slot(Ty::Int(32, true));
            let val = self.instruction(
                input_ty,
                format!(
                    "call {scalar} @{sym}({scalar} {}, ptr {})",
                    values[0].text, sign_slot.pointer
                ),
            );
            return Ok(if op == Op::Lgamma {
                val
            } else {
                self.load(&sign_slot)
            });
        }
        if matches!(op, Op::RemQuoRem | Op::RemQuoQuo) {
            let sym = if is_f32 { "remquof" } else { "remquo" };
            self.declarations
                .insert(format!("declare {scalar} @{sym}({scalar}, {scalar}, ptr)"));
            let quo_slot = self.slot(Ty::Int(32, true));
            let rem = self.instruction(
                input_ty,
                format!(
                    "call {scalar} @{sym}({scalar} {}, {scalar} {}, ptr {})",
                    values[0].text, values[1].text, quo_slot.pointer
                ),
            );
            return Ok(if op == Op::RemQuoRem {
                rem
            } else {
                self.load(&quo_slot)
            });
        }
        let stem = match op {
            Op::Tan => "tan",
            Op::Asin => "asin",
            Op::Acos => "acos",
            Op::Atan => "atan",
            Op::Atan2 => "atan2",
            Op::Sinh => "sinh",
            Op::Cosh => "cosh",
            Op::Tanh => "tanh",
            Op::Asinh => "asinh",
            Op::Acosh => "acosh",
            Op::Atanh => "atanh",
            Op::Cbrt => "cbrt",
            Op::Hypot => "hypot",
            Op::Expm1 => "expm1",
            Op::Log1p => "log1p",
            Op::Fdim => "fdim",
            Op::NextAfter => "nextafter",
            Op::Erf => "erf",
            Op::Erfc => "erfc",
            Op::Tgamma => "tgamma",
            _ => return Err(format!("unsupported host float intrinsic `{}`", op.name())),
        };
        let sym = format!("{stem}{f_suffix}");
        let params = vec![scalar.as_str(); values.len()].join(", ");
        self.declarations
            .insert(format!("declare {scalar} @{sym}({params})"));
        let args = values
            .iter()
            .map(|v| format!("{scalar} {}", v.text))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(self.instruction(result_ty, format!("call {scalar} @{sym}({args})")))
    }

    #[inline(never)]
    fn inner_access(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        match &expr.kind {
            K::Literal(literal) => {
                let ty = repr(self.graph, &expr.ty, self.checked)?;
                self.literal(literal, ty)
            }
            K::Local(id) => {
                if let Some(value) = self.ssa_locals.get(id).cloned()
                    && !self.is_volatile_type(&expr.ty)
                {
                    return Ok(value);
                }
                let mut slot = self
                    .locals
                    .get(id)
                    .cloned()
                    .ok_or("host local binding is unavailable")?;
                slot.volatile |= self.is_volatile_type(&expr.ty);
                Ok(self.load(&slot))
            }
            K::ReadPointer(pointer) => {
                if let Some(chain) = self.resolve_bit_packed_pointer_chain(pointer, &expr.ty)? {
                    let base = self.expr(chain.base_pointer, depth)?;
                    return if self.terminated {
                        Ok(Value::unit())
                    } else if chain.field_ty == Ty::Unit {
                        let mut slot = self.pointer_slot(&base, chain.base_pointee_ty)?;
                        if chain.unaligned {
                            slot.align = Some(1);
                        }
                        slot.volatile = chain.volatile;
                        if slot.volatile {
                            let _ = self.load(&slot);
                        }
                        Ok(Value::unit())
                    } else {
                        let mut slot = self.pointer_slot(&base, chain.base_pointee_ty)?;
                        if chain.unaligned {
                            slot.align = Some(1);
                        }
                        slot.volatile = chain.volatile;
                        let whole = self.load(&slot);
                        if chain.bit_width == 0 {
                            return self.from_bits(
                                Value {
                                    ty: Ty::Int(0, false),
                                    text: "zeroinitializer".into(),
                                },
                                chain.field_ty,
                            );
                        }
                        let raw = self.to_bits(whole)?;
                        let sliced = self.bit_slice(
                            raw,
                            chain.bit_offset as usize,
                            (chain.bit_offset + chain.bit_width) as usize,
                        )?;
                        self.from_bits(sliced, chain.field_ty)
                    };
                }
                let unaligned = self.is_packed_pointer_field(pointer);
                let volatile = self.is_volatile_pointer_field(pointer, &expr.ty);
                let pointer = self.expr(pointer, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    let mut slot = self.pointer_slot(&pointer, &expr.ty)?;
                    if unaligned {
                        slot.align = Some(1);
                    } else if slot.align.is_none() {
                        slot.align = slot.ty.explicit_align();
                    }
                    slot.volatile = volatile;
                    Ok(self.load(&slot))
                }
            }
            K::PointerAnonymousField { pointer, index, .. }
            | K::PointerField { pointer, index, .. } => {
                let pointer_type = &pointer.ty;
                let pointer = self.expr(pointer, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.project_pointer(pointer, *index, pointers::pointee(pointer_type)?)
                }
            }
            K::FieldPtr { pointer, field } => {
                let pointee = pointers::pointee(&pointer.ty)?;
                let name = self.resolve_field_name(field)?;
                let index = self.resolve_named_field(pointee, &name)?;
                let pointer = self.expr(pointer, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.project_pointer(pointer, index, pointee)
                }
            }
            K::WritePointer { pointer, value } => {
                let pointee_ty = pointers::pointee(&pointer.ty)?;
                if let Some(chain) = self.resolve_bit_packed_pointer_chain(pointer, pointee_ty)? {
                    let base = self.expr(chain.base_pointer, depth)?;
                    let value = self.expr(value, depth)?;
                    if !self.terminated {
                        if value.ty != chain.field_ty {
                            return Err(
                                "host bit-packed pointer write representation mismatch".into()
                            );
                        }
                        let mut slot = self.pointer_slot(&base, chain.base_pointee_ty)?;
                        if chain.unaligned {
                            slot.align = Some(1);
                        }
                        slot.volatile = chain.volatile;
                        let new_bits = self.to_bits(value)?;
                        self.bit_rmw_static(&slot, chain.bit_offset, chain.bit_width, new_bits)?;
                    }
                    return Ok(Value::unit());
                }
                let unaligned = self.is_packed_pointer_field(pointer);
                let volatile = self.is_volatile_pointer_field(pointer, pointee_ty);
                let pointer = self.expr(pointer, depth)?;
                let value = self.expr(value, depth)?;
                if !self.terminated {
                    let mut slot = self.pointer_slot(&pointer, pointee_ty)?;
                    if unaligned {
                        slot.align = Some(1);
                    } else if slot.align.is_none() {
                        slot.align = slot.ty.explicit_align();
                    }
                    slot.volatile = volatile;
                    self.store(&slot, &value)?;
                }
                Ok(Value::unit())
            }
            K::AnonymousField { value, index, .. } | K::Field { value, index, .. } => {
                let declaration = match &expr.kind {
                    K::Field { declaration, .. } => Some(*declaration),
                    _ => None,
                };
                let volatile_field = declaration.is_some_and(|decl| {
                    self.graph.volatile_storage.is_field_volatile(decl, *index)
                }) || self.is_volatile_type(&expr.ty);
                if (volatile_field || self.is_volatile_type(&value.ty))
                    && self.checked
                    && !self.is_bit_packed_type(&value.ty)
                    && matches!(
                        &value.kind,
                        K::Local(_)
                            | K::ReadPointer(_)
                            | K::Field { .. }
                            | K::AnonymousField { .. }
                    )
                {
                    let base = self.address(value, depth)?;
                    if self.terminated {
                        return Ok(Value::unit());
                    }
                    let field_ptr = self.project_pointer(base, *index, &value.ty)?;
                    let mut slot = self.pointer_slot(&field_ptr, &expr.ty)?;
                    if self.is_packed_pointer_field(value) || self.is_packed_type(&value.ty) {
                        slot.align = Some(1);
                    }
                    slot.volatile = volatile_field;
                    return Ok(self.load(&slot));
                }
                if matches!(expr.kind, K::Field { .. })
                    && self.is_bit_packed_type(&value.ty)
                    && !volatile_field
                    && !self.is_volatile_type(&value.ty)
                    && let Some(projected) = self.try_lower_bitvec_expr(expr, depth)?
                {
                    return Ok(projected);
                }
                let value = self.expr(value, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.record_field(&value, *index)
                }
            }
            K::NamedField { value, name } => {
                let index = self.resolve_named_field(&value.ty, name)?;
                let value = self.expr(value, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.record_field(&value, index)
                }
            }
            K::Assign { place, value } => {
                let assigned_ty = &value.ty;
                let value = self.expr(value, depth)?;
                if !self.terminated {
                    self.cleanup_boundary(expr.source, iir::cleanup::Boundary::Replacement)?;
                    match self.resolve_assignment_target(place)? {
                        records::AssignmentTarget::Direct(mut slot) => {
                            slot.volatile |= self.is_volatile_type(assigned_ty);
                            self.store(&slot, &value)?;
                            self.set_live(
                                place.root,
                                &place
                                    .fields
                                    .iter()
                                    .map(|(_, index)| *index)
                                    .collect::<Vec<_>>(),
                                true,
                            )?;
                        }
                        records::AssignmentTarget::BitField {
                            mut slot,
                            bit_offset,
                            bit_width,
                            field_ty,
                        } => {
                            if value.ty != field_ty {
                                return Err(
                                    "host bit-packed field assignment representation mismatch"
                                        .into(),
                                );
                            }
                            slot.volatile |= self.is_volatile_type(assigned_ty);
                            let new_bits = self.to_bits(value)?;
                            self.bit_rmw_static(&slot, bit_offset, bit_width, new_bits)?;
                            self.set_live(
                                place.root,
                                &place
                                    .fields
                                    .iter()
                                    .map(|(_, index)| *index)
                                    .collect::<Vec<_>>(),
                                true,
                            )?;
                        }
                    }
                }
                Ok(Value::unit())
            }
            _ => unreachable!(),
        }
    }

    #[inline(never)]
    fn inner_control(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        match &expr.kind {
            K::Break(id) | K::Continue(id) => {
                if !self.loops.contains_key(id) {
                    if let Some((exit, again)) = self.outlined_loops.get(id).cloned() {
                        let is_break = matches!(expr.kind, K::Break(_));
                        self.cleanup_boundary(
                            expr.source,
                            if is_break {
                                iir::cleanup::Boundary::Break
                            } else {
                                iir::cleanup::Boundary::Continue
                            },
                        )?;
                        self.unwind_effect_frames()?;
                        self.control_return(if is_break { &exit } else { &again });
                        return Ok(Value::unit());
                    }
                }
                let target = self
                    .loops
                    .get(id)
                    .cloned()
                    .ok_or("host loop target is unavailable")?;
                if !target.belongs_to(self.cleanup) {
                    self.loop_from_handler(
                        *id,
                        &target,
                        expr.source,
                        matches!(expr.kind, K::Break(_)),
                    )?;
                    return Ok(Value::unit());
                }
                let boundary = if matches!(expr.kind, K::Break(_)) {
                    iir::cleanup::Boundary::Break
                } else {
                    iir::cleanup::Boundary::Continue
                };
                self.cleanup_boundary(expr.source, boundary)?;
                self.branch(if matches!(expr.kind, K::Break(_)) {
                    &target.end
                } else {
                    &target.head
                });
                Ok(Value::unit())
            }
            K::Return(value) => {
                let value = if let Some(value) = value {
                    self.expr(value, depth)?
                } else {
                    Value::unit()
                };
                if !self.terminated {
                    self.ret(&value, Some(expr.source))?;
                }
                Ok(Value::unit())
            }
            K::RequirePredicate(e) | K::EnsurePredicate(e) | K::CheckPredicate(e) => {
                if nir::program::is_spec_only_predicate(e, &mut 100_000).unwrap_or(false) {
                    return Ok(Value::unit());
                }
                if matches!(&expr.kind, K::CheckPredicate(_))
                    && self.should_elide_assumes(expr.source)
                {
                    return Ok(Value::unit());
                }
                let condition = self.expr(e, depth)?;
                if !self.terminated {
                    self.guard_with_diagnostic(
                        &condition,
                        Some((e.source, iir::cleanup::Boundary::PredicateFailure)),
                        Some(e.source),
                    )?;
                }
                Ok(Value::unit())
            }
            _ => unreachable!(),
        }
    }

    fn eval_bitvec_operand(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        if !self.checked
            && matches!(expr.ty, Term::Primitive(P::BitVec(_)))
            && let K::ReadPointer(pointer) = &expr.kind
            && let K::AddressOf(place) = &pointer.kind
            && !self.has_cleanup_hook(expr.source)
            && !self.has_cleanup_hook(pointer.source)
            && let Some(value) = self.eval_bitvec_place(place, depth + 1)?
        {
            return Ok(value);
        }
        self.expr(expr, depth)
    }

    fn eval_bitvec_place(&mut self, place: &Expr, depth: usize) -> Result<Option<Value>, String> {
        if depth >= 128 || *self.fuel == 0 {
            return Err("host bitvec path budget exhausted".into());
        }
        *self.fuel -= 1;
        if self.has_cleanup_hook(place.source)
            || self.is_volatile_type(&place.ty)
            || self.is_bit_packed_type(&place.ty)
        {
            return Ok(None);
        }
        if let K::Field {
            declaration, index, ..
        } = &place.kind
            && self
                .graph
                .volatile_storage
                .is_field_volatile(*declaration, *index)
        {
            return Ok(None);
        }
        match &place.kind {
            K::Local(binding) => {
                if let Some(value) = self.ssa_locals.get(binding) {
                    return Ok(Some(value.clone()));
                }
                let Some(slot) = self.locals.get(binding).cloned() else {
                    return Ok(None);
                };
                if slot.volatile {
                    return Ok(None);
                }
                Ok(Some(self.load(&slot)))
            }
            K::AnonymousField { value, index, .. } | K::Field { value, index, .. } => {
                if self.is_volatile_type(&value.ty) || self.is_bit_packed_type(&value.ty) {
                    return Ok(None);
                }
                let Some(base) = self.eval_bitvec_place(value, depth + 1)? else {
                    return Ok(None);
                };
                if self.terminated {
                    Ok(Some(Value::unit()))
                } else {
                    self.record_field(&base, *index).map(Some)
                }
            }
            _ => Ok(None),
        }
    }

    #[inline(never)]
    fn inner_logic(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        if matches!(expr.ty, Term::Primitive(P::BitVec(_)))
            && let Some(value) = self.try_lower_bitvec_expr(expr, depth)?
        {
            return Ok(value);
        }
        match &expr.kind {
            K::And(left, right) | K::Or(left, right) => {
                let left = self.eval_bitvec_operand(left, depth)?;
                if self.terminated {
                    return Ok(Value::unit());
                }
                if matches!(left.ty, Ty::Int(_, _)) {
                    let right = self.eval_bitvec_operand(right, depth)?;
                    if self.terminated {
                        return Ok(Value::unit());
                    }
                    let op = if matches!(expr.kind, K::And(..)) {
                        "and"
                    } else {
                        "or"
                    };
                    return self.bit_binary(op, left, right);
                }
                let constant = Expr {
                    source: expr.source,
                    ty: Term::Primitive(P::Bool),
                    kind: K::Literal(Literal::Bool(matches!(expr.kind, K::Or(..)))),
                };
                if matches!(expr.kind, K::And(..)) {
                    self.choice(&left, right, Some(&constant), Ty::Bool, depth)
                } else {
                    self.choice(&left, &constant, Some(right), Ty::Bool, depth)
                }
            }
            K::Not(value) => {
                let value = self.eval_bitvec_operand(value, depth)?;
                if self.terminated {
                    return Ok(Value::unit());
                }
                if value.ty == Ty::Int(0, false) {
                    return Ok(value);
                }
                let mask = if value.ty == Ty::Bool { "true" } else { "-1" };
                Ok(self.instruction(
                    value.ty.clone(),
                    format!("xor {} {}, {mask}", value.ty.llvm(), value.text),
                ))
            }
            _ => unreachable!(),
        }
    }

    #[inline(never)]
    fn inner_float_binary(
        &mut self,
        expr_ptr: usize,
        op: nir::program::FloatOp,
        left: &Expr,
        right: &Expr,
        depth: usize,
    ) -> Result<Value, String> {
        let canonicalize = self.unnormalized_float_node != Some(expr_ptr);
        self.unnormalized_float_node = None;
        let a = self.expr_for_nan_oblivious_consumer(left, depth)?;
        let b = self.expr_for_nan_oblivious_consumer(right, depth)?;
        if self.terminated {
            return Ok(Value::unit());
        }
        if a.ty != b.ty
            || !matches!(
                a.ty.clone(),
                Ty::Float16 | Ty::BFloat16 | Ty::Float32 | Ty::Float64
            )
        {
            return Err("host floating operand mismatch".into());
        }
        let operation = match op {
            nir::program::FloatOp::Add => "fadd",
            nir::program::FloatOp::Subtract => "fsub",
            nir::program::FloatOp::Multiply => "fmul",
            nir::program::FloatOp::Divide => "fdiv",
            nir::program::FloatOp::Remainder => "frem",
        };
        if a.ty == Ty::BFloat16 {
            return Ok(self.bfloat_arithmetic(operation, &a, &b));
        }
        let value = self.instruction(
            a.ty.clone(),
            format!("{operation} {} {}, {}", a.ty.llvm(), a.text, b.text),
        );
        if !canonicalize {
            return Ok(value);
        }
        // Match the reference evaluator's deterministic arithmetic NaN;
        // literal bits and unary sign changes retain their payloads.
        let nan = self.instruction(
            Ty::Bool,
            format!(
                "fcmp uno {} {}, {}",
                value.ty.llvm(),
                value.text,
                value.text
            ),
        );
        let canonical = match a.ty {
            Ty::Float16 => "bitcast (i16 32256 to half)",
            Ty::Float32 => "bitcast (i32 2143289344 to float)",
            _ => "bitcast (i64 9221120237041090560 to double)",
        };
        Ok(self.instruction(
            a.ty.clone(),
            format!(
                "select i1 {}, {} {canonical}, {} {}",
                nan.text,
                a.ty.llvm(),
                a.ty.llvm(),
                value.text
            ),
        ))
    }

    #[inline(never)]
    fn inner_arithmetic(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        match &expr.kind {
            K::IntegerBinary { op, left, right } => {
                let left = self.expr(left, depth)?;
                let right = self.expr(right, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.integer(*op, left, right)
                }
            }
            K::FloatNegate(value) => {
                let value = self.expr(value, depth)?;
                if self.terminated {
                    return Ok(Value::unit());
                }
                if value.ty == Ty::BFloat16 {
                    Ok(self.instruction(Ty::BFloat16, format!("xor i16 {}, 32768", value.text)))
                } else {
                    Ok(self.instruction(
                        value.ty.clone(),
                        format!("fneg {} {}", value.ty.llvm(), value.text),
                    ))
                }
            }
            K::IntegerNegate(value) => {
                let value = self.expr(value, depth)?;
                if self.terminated {
                    return Ok(Value::unit());
                }
                self.integer(
                    Op::Subtract,
                    Value {
                        ty: value.ty.clone(),
                        text: "0".into(),
                    },
                    value,
                )
            }
            K::TemplateEqual(a, b) => {
                let a = self.expr(a, depth)?;
                let b = self.expr(b, depth)?;
                if self.terminated {
                    return Ok(Value::unit());
                }
                if a.ty != b.ty || !matches!(a.ty, Ty::TemplateIdentity(_)) {
                    return Err(
                        "host template comparison requires matching identity domains".into(),
                    );
                }
                Ok(self.instruction(Ty::Bool, format!("icmp eq i64 {}, {}", a.text, b.text)))
            }
            K::SymbolName(operand) => {
                let mut value = self.expr(operand, depth)?;
                if self.terminated {
                    return Ok(Value::unit());
                }
                if value.ty != Ty::Symbol {
                    return Err("host symbol name requires a Symbol".into());
                }
                value.ty = Ty::String;
                Ok(value)
            }
            K::ScalarEqual(a, b)
            | K::ScalarLess(a, b)
            | K::ScalarLessEqual(a, b)
            | K::ScalarGreater(a, b)
            | K::ScalarGreaterEqual(a, b) => {
                let is_ieee_float = matches!(a.ty, Term::Primitive(P::F16 | P::F32 | P::F64));
                let a = if is_ieee_float {
                    self.expr_for_nan_oblivious_consumer(a, depth)?
                } else {
                    self.expr(a, depth)?
                };
                let b = if is_ieee_float {
                    self.expr_for_nan_oblivious_consumer(b, depth)?
                } else {
                    self.expr(b, depth)?
                };
                if self.terminated {
                    return Ok(Value::unit());
                }
                if matches!(
                    a.ty.clone(),
                    Ty::Float16 | Ty::BFloat16 | Ty::Float32 | Ty::Float64
                ) {
                    if a.ty != b.ty {
                        return Err("host floating comparison mismatch".into());
                    }
                    let predicate = match expr.kind {
                        K::ScalarEqual(..) => "oeq",
                        K::ScalarLess(..) => "olt",
                        K::ScalarLessEqual(..) => "ole",
                        K::ScalarGreater(..) => "ogt",
                        _ => "oge",
                    };
                    return Ok(self.float_compare(predicate, &a, &b));
                }
                let tag = if a.ty.signed() { "s" } else { "u" };
                let op = match expr.kind {
                    K::ScalarEqual(..) => "eq".into(),
                    K::ScalarLess(..) => format!("{tag}lt"),
                    K::ScalarLessEqual(..) => format!("{tag}le"),
                    K::ScalarGreater(..) => format!("{tag}gt"),
                    _ => format!("{tag}ge"),
                };
                self.compare(&op, a, b)
            }
            _ => unreachable!(),
        }
    }

    #[inline(never)]
    fn inner_conversions_and_bits(&mut self, expr: &Expr, depth: usize) -> Result<Value, String> {
        match &expr.kind {
            K::ErrorConvert { conversion, value } => {
                let source_type = &value.ty;
                let value = self.expr(value, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.error_convert(*conversion, value, source_type, &expr.ty)
                }
            }
            K::BitAssign {
                place,
                start,
                end,
                value,
                ..
            } => match self.resolve_assignment_target(place)? {
                records::AssignmentTarget::Direct(slot) => self.bit_write(
                    slot,
                    &[nir::program::BitSelection::Static {
                        start: *start,
                        end: *end,
                    }],
                    value,
                    depth,
                ),
                records::AssignmentTarget::BitField {
                    slot,
                    bit_offset,
                    bit_width,
                    ..
                } => self.bit_write(
                    slot,
                    &[
                        nir::program::BitSelection::Static {
                            start: bit_offset as usize,
                            end: (bit_offset + bit_width) as usize,
                        },
                        nir::program::BitSelection::Static {
                            start: *start,
                            end: *end,
                        },
                    ],
                    value,
                    depth,
                ),
            },
            K::BitUpdate {
                place,
                selections,
                value,
                ..
            } => match self.resolve_assignment_target(place)? {
                records::AssignmentTarget::Direct(slot) => {
                    self.bit_write(slot, selections, value, depth)
                }
                records::AssignmentTarget::BitField {
                    slot,
                    bit_offset,
                    bit_width,
                    ..
                } => {
                    let mut combined = Vec::with_capacity(1 + selections.len());
                    combined.push(nir::program::BitSelection::Static {
                        start: bit_offset as usize,
                        end: (bit_offset + bit_width) as usize,
                    });
                    combined.extend(selections.iter().cloned());
                    self.bit_write(slot, &combined, value, depth)
                }
            },
            K::BitWritePointer {
                pointer,
                selections,
                value,
            } => {
                let pointee_ty = pointers::pointee(&pointer.ty)?;
                if let Some(chain) = self.resolve_bit_packed_pointer_chain(pointer, pointee_ty)? {
                    let base = self.expr(chain.base_pointer, depth)?;
                    if self.terminated {
                        return Ok(Value::unit());
                    }
                    let mut slot = self.pointer_slot(&base, chain.base_pointee_ty)?;
                    if chain.unaligned {
                        slot.align = Some(1);
                    }
                    slot.volatile = chain.volatile;
                    let mut combined = Vec::with_capacity(1 + selections.len());
                    combined.push(nir::program::BitSelection::Static {
                        start: chain.bit_offset as usize,
                        end: (chain.bit_offset + chain.bit_width) as usize,
                    });
                    combined.extend(selections.iter().cloned());
                    return self.bit_write(slot, &combined, value, depth);
                }
                let unaligned = self.is_packed_pointer_field(pointer);
                let volatile = self.is_volatile_pointer_field(pointer, pointee_ty);
                let pointer = self.expr(pointer, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    let mut slot = self.pointer_slot(&pointer, pointee_ty)?;
                    if unaligned {
                        slot.align = Some(1);
                    } else if slot.align.is_none() {
                        slot.align = slot.ty.explicit_align();
                    }
                    slot.volatile = volatile;
                    self.bit_write(slot, selections, value, depth)
                }
            }
            K::ComptimeIntegerConvert(_) => {
                Err("comptime integer conversion must complete before LLVM lowering".into())
            }
            K::ComptimeFloatConvert(_) => {
                Err("comptime float conversion must complete before LLVM lowering".into())
            }
            K::TypeLayout { query, operand } => {
                let (ty, field_name) = if *query == nir::TypeLayoutQuery::FieldOffset {
                    let K::Tuple(items) = &operand.kind else {
                        return Err(
                            "host field_offset_of query requires a resolved (Type, Symbol) tuple"
                                .into(),
                        );
                    };
                    let [subject_expr, field_expr] = items.as_slice() else {
                        return Err(
                            "host field_offset_of query requires exactly two arguments".into()
                        );
                    };
                    let K::TypeValue(ty) = &subject_expr.kind else {
                        return Err("host layout query requires a resolved Type value".into());
                    };
                    let K::Literal(nir::program::Literal::Symbol(field)) = &field_expr.kind else {
                        return Err(
                            "host field_offset_of query requires a constant Symbol field name"
                                .into(),
                        );
                    };
                    (ty, Some(field.as_str()))
                } else {
                    let K::TypeValue(ty) = &operand.kind else {
                        return Err("host layout query requires a resolved Type value".into());
                    };
                    (ty, None)
                };
                let world = HostLayoutWorld {
                    graph: self.graph,
                    pointer_fallback: None,
                };
                let computed = nir::compute_type_layout_query_value(
                    &world,
                    *query,
                    ty,
                    field_name,
                    self.fuel,
                )
                .map_err(|err| err.to_string())?;
                match computed {
                    nir::TypeLayoutResult::Usize(raw) => {
                        let target = self
                            .graph
                            .target
                            .ok_or("host layout query requires target pointer width")?;
                        let bits = target.pointer_bits();
                        let val = u128::from(raw);
                        if bits < 128
                            && let Some(limit) = 1u128.checked_shl(bits)
                            && val >= limit
                        {
                            return Err("host layout query overflows target usize".into());
                        }
                        Ok(Value {
                            ty: Ty::Int(bits, false),
                            text: val.to_string(),
                        })
                    }
                    nir::TypeLayoutResult::Bool(flag) => Ok(Value {
                        ty: Ty::Bool,
                        text: if flag { "true" } else { "false" }.into(),
                    }),
                    nir::TypeLayoutResult::OptionalUsize(opt) => {
                        let opt_ty = repr(self.graph, &expr.ty, self.checked)?;
                        match opt {
                            None => self.optional_absent_value(&opt_ty),
                            Some(raw) => {
                                let target = self
                                    .graph
                                    .target
                                    .ok_or("host layout query requires target pointer width")?;
                                let bits = target.pointer_bits();
                                let val = u128::from(raw);
                                if bits < 128
                                    && let Some(limit) = 1u128.checked_shl(bits)
                                    && val >= limit
                                {
                                    return Err("host layout query overflows target usize".into());
                                }
                                let payload = Value {
                                    ty: Ty::Int(bits, false),
                                    text: val.to_string(),
                                };
                                self.optional_present_value(&opt_ty, payload)
                            }
                        }
                    }
                }
            }
            K::TypeKind { kind, operand } => {
                let K::TypeValue(ty) = &operand.kind else {
                    return Err("host type predicate requires a resolved Type value".into());
                };
                let world = HostLayoutWorld {
                    graph: self.graph,
                    pointer_fallback: None,
                };
                let result = nir::layout::evaluate_kind(&world, *kind, ty)
                    .ok_or("host type predicate evaluation is unresolved")?;
                Ok(Value {
                    ty: Ty::Bool,
                    text: if result { "true" } else { "false" }.into(),
                })
            }
            K::TypeQualified { qualifier, operand } => {
                let K::TypeValue(ty) = &operand.kind else {
                    return Err("host type predicate requires a resolved Type value".into());
                };
                let result = qualifier
                    .evaluate_term(ty)
                    .ok_or("host type qualifier predicate evaluation is unresolved")?;
                Ok(Value {
                    ty: Ty::Bool,
                    text: if result { "true" } else { "false" }.into(),
                })
            }
            K::TypeNotSized { operand } => {
                let K::TypeValue(ty) = &operand.kind else {
                    return Err("host type predicate requires a resolved Type value".into());
                };
                let world = HostLayoutWorld {
                    graph: self.graph,
                    pointer_fallback: None,
                };
                let result = nir::layout::evaluate_not_sized(&world, ty, self.fuel)
                    .map_err(|err| err.to_string())?
                    .ok_or("host type is_not_sized evaluation is unresolved")?;
                Ok(Value {
                    ty: Ty::Bool,
                    text: if result { "true" } else { "false" }.into(),
                })
            }
            K::TypeHasField { subject, field } => {
                let K::TypeValue(ty) = &subject.kind else {
                    return Err("host type predicate requires a resolved Type value".into());
                };
                let name = self.resolve_field_name(field)?;
                let result = self.resolve_named_field(ty, &name).is_ok();
                Ok(Value {
                    ty: Ty::Bool,
                    text: if result { "true" } else { "false" }.into(),
                })
            }
            K::IntegerRepresentation(e) => {
                if !nir::program::integer_representation_valid(&e.ty, &expr.ty) {
                    return Err("host integer representation domain mismatch".into());
                }
                let value = self.expr(e, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    let Ty::Int(width, _) = value.ty else {
                        return Err("host integer representation requires an integer".into());
                    };
                    if width == 128 {
                        Ok(Value {
                            ty: Ty::Int(128, false),
                            text: value.text,
                        })
                    } else {
                        Ok(self.instruction(
                            Ty::Int(128, false),
                            format!("zext {} {} to i128", value.ty.llvm(), value.text),
                        ))
                    }
                }
            }
            K::TryIntegerConvert(e) => {
                if !nir::program::try_integer_convert_valid(&e.ty, &expr.ty) {
                    return Err("host try integer convert domain mismatch".into());
                }
                let value = self.expr(e, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.emit_try_integer_convert(&value, &expr.ty)
                }
            }
            K::PrimitiveConvert(e) => {
                if !nir::program::primitive_convert_valid(&e.ty, &expr.ty, self.graph.target) {
                    return Err("host primitive convert domain mismatch".into());
                }
                let value = self.expr(e, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.emit_primitive_convert(&value, &e.ty, &expr.ty)
                }
            }
            K::TakeBits(e) => {
                if let Some(value) = self.try_lower_bitvec_expr(expr, depth)? {
                    return Ok(value);
                }
                let value = self.eval_bitvec_operand(e, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.to_bits(value)
                }
            }
            K::BitEqual(a, b) | K::BitConcat(a, b) => {
                if let Some(value) = self.try_lower_bitvec_expr(expr, depth)? {
                    return Ok(value);
                }
                let a = self.eval_bitvec_operand(a, depth)?;
                let b = self.eval_bitvec_operand(b, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else if matches!(expr.kind, K::BitEqual(..)) {
                    self.bit_binary("icmp eq", a, b)
                } else {
                    self.bit_concat(a, b)
                }
            }
            K::BitSlice { value, start, end } => {
                if let Some(result) = self.try_lower_bitvec_expr(expr, depth)? {
                    return Ok(result);
                }
                let value = self.eval_bitvec_operand(value, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.bit_slice(value, *start, *end)
                }
            }
            K::BitIndex(value, index) => {
                let value = self.eval_bitvec_operand(value, depth)?;
                let index = self.expr(index, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.bit_window(value, index, None, 1)
                }
            }
            K::BitWindow { value, start, end } => {
                let value = self.eval_bitvec_operand(value, depth)?;
                let start = self.expr(start, depth)?;
                let end = self.expr(end, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    let target = repr(self.graph, &expr.ty, self.checked)?;
                    let width = bit_width(&target).ok_or("host bit window result has no width")?;
                    self.bit_window(value, start, Some(end), width)
                }
            }
            K::BitConvert(e) => {
                if let Some(value) = self.try_lower_bitvec_expr(expr, depth)? {
                    return Ok(value);
                }
                let value = self.eval_bitvec_operand(e, depth)?;
                if self.terminated {
                    Ok(Value::unit())
                } else {
                    self.bit_convert(value, repr(self.graph, &expr.ty, self.checked)?)
                }
            }
            K::NewtypeConvert(value) => {
                let value = self.expr(value, depth)?;
                if self.terminated {
                    return Ok(Value::unit());
                }
                // IIR has validated exactly one declared representation edge.
                // Equal LLVM layouts do not authorize any other conversion.
                let target = repr(self.graph, &expr.ty, self.checked)?;
                if value.ty == target {
                    return Ok(value);
                }
                if let Ty::Aligned {
                    inner, pad_bytes, ..
                } = &target
                    && **inner == value.ty
                {
                    let pad_bytes = *pad_bytes;
                    if pad_bytes == 0 || value.ty == Ty::Unit {
                        let target_ty = target.clone();
                        return Ok(Value {
                            ty: target_ty,
                            text: if pad_bytes == 0 {
                                value.text
                            } else {
                                "zeroinitializer".into()
                            },
                        });
                    }
                    return Ok(self.instruction(
                        target.clone(),
                        format!(
                            "insertvalue {} zeroinitializer, {} {}, 0",
                            target.llvm(),
                            value.ty.llvm(),
                            value.text
                        ),
                    ));
                }
                if let Ty::Aligned {
                    inner, pad_bytes, ..
                } = &value.ty
                    && **inner == target
                {
                    if target == Ty::Unit {
                        return Ok(Value::unit());
                    }
                    if *pad_bytes == 0 {
                        return Ok(Value {
                            ty: target,
                            text: value.text,
                        });
                    }
                    return Ok(self.instruction(
                        target.clone(),
                        format!("extractvalue {} {}, 0", value.ty.llvm(), value.text),
                    ));
                }
                Err("host newtype representation edge changes its layout".into())
            }
            _ => unreachable!(),
        }
    }

    #[inline(never)]
    fn inner_unimplemented(&self, expr: &Expr) -> Result<Value, String> {
        Err(format!(
            "host LLVM lowering is not implemented at {}..{} for {}",
            expr.source.start, expr.source.end, expr.kind
        ))
    }

    fn emit_primitive_convert(
        &mut self,
        value: &Value,
        src_ty: &Term,
        dst_ty: &Term,
    ) -> Result<Value, String> {
        if src_ty == dst_ty {
            return Ok(value.clone());
        }
        let dst = repr(self.graph, dst_ty, self.checked)?;
        if value.ty == dst {
            return Ok(Value {
                ty: dst,
                text: value.text.clone(),
            });
        }
        match (&value.ty, &dst) {
            (Ty::Bool, Ty::Int(_, _)) => Ok(self.instruction(
                dst.clone(),
                format!("zext i1 {} to {}", value.text, dst.llvm()),
            )),
            (Ty::Int(src_bits, src_signed), Ty::Int(dst_bits, _)) => {
                if src_bits == dst_bits {
                    Ok(Value {
                        ty: dst,
                        text: value.text.clone(),
                    })
                } else if src_bits < dst_bits {
                    let op = if *src_signed { "sext" } else { "zext" };
                    Ok(self.instruction(
                        dst.clone(),
                        format!("{op} {} {} to {}", value.ty.llvm(), value.text, dst.llvm()),
                    ))
                } else {
                    Err("host primitive convert cannot narrow integer width".into())
                }
            }
            (Ty::BFloat16, Ty::Float32) => Ok(self.widen_bfloat(value)),
            (Ty::BFloat16, Ty::Float64) => {
                let f32_val = self.widen_bfloat(value);
                Ok(self.instruction(
                    Ty::Float64,
                    format!("fpext float {} to double", f32_val.text),
                ))
            }
            (Ty::Float16, Ty::Float32 | Ty::Float64) | (Ty::Float32, Ty::Float64) => Ok(self
                .instruction(
                    dst.clone(),
                    format!("fpext {} {} to {}", value.ty.llvm(), value.text, dst.llvm()),
                )),
            (Ty::Int(_, src_signed), Ty::Float32 | Ty::Float64) => {
                let op = if *src_signed { "sitofp" } else { "uitofp" };
                Ok(self.instruction(
                    dst.clone(),
                    format!("{op} {} {} to {}", value.ty.llvm(), value.text, dst.llvm()),
                ))
            }
            _ => Err(format!(
                "host primitive convert unsupported from {src_ty} to {dst_ty}"
            )),
        }
    }

    fn emit_try_integer_convert(
        &mut self,
        value: &Value,
        result_ty: &Term,
    ) -> Result<Value, String> {
        let Ty::Int(src_bits, src_signed) = value.ty else {
            return Err("host try integer convert requires an integer input".into());
        };
        let opt_ty = repr(self.graph, result_ty, self.checked)?;
        let Ty::Optional(opt_layout) = &opt_ty else {
            return Err("host try integer convert requires an optional result".into());
        };
        let dst_ty = opt_layout.payload.clone();
        let Ty::Int(dst_bits, dst_signed) = dst_ty else {
            return Err("host try integer convert requires an integer destination".into());
        };
        let is_char_target =
            matches!(result_ty, Term::Optional(inner) if **inner == Term::Primitive(P::Char));
        let mask_u128 = |bits: u32| -> u128 {
            if bits == 128 {
                u128::MAX
            } else {
                (1u128 << bits) - 1
            }
        };
        let signed_min = |bits: u32| -> i128 {
            if bits == 128 {
                i128::MIN
            } else {
                -(1i128 << (bits - 1))
            }
        };
        let signed_max = |bits: u32| -> i128 {
            if bits == 128 {
                i128::MAX
            } else {
                (1i128 << (bits - 1)) - 1
            }
        };
        let src_llvm = value.ty.llvm();
        let in_range: Option<Value> = if is_char_target {
            if src_bits != 32 || src_signed || dst_bits != 32 || dst_signed {
                return Err("host u32-to-char convert representation mismatch".into());
            }
            let le_max = self.instruction(
                Ty::Bool,
                format!("icmp ule {src_llvm} {}, 1114111", value.text),
            );
            let lt_surr = self.instruction(
                Ty::Bool,
                format!("icmp ult {src_llvm} {}, 55296", value.text),
            );
            let gt_surr = self.instruction(
                Ty::Bool,
                format!("icmp ugt {src_llvm} {}, 57343", value.text),
            );
            let not_surr = self.instruction(
                Ty::Bool,
                format!("or i1 {}, {}", lt_surr.text, gt_surr.text),
            );
            Some(self.instruction(
                Ty::Bool,
                format!("and i1 {}, {}", le_max.text, not_surr.text),
            ))
        } else {
            match (src_signed, dst_signed) {
                (false, false) => {
                    if src_bits <= dst_bits {
                        None
                    } else {
                        let dst_max = mask_u128(dst_bits);
                        Some(self.instruction(
                            Ty::Bool,
                            format!("icmp ule {src_llvm} {}, {dst_max}", value.text),
                        ))
                    }
                }
                (false, true) => {
                    if src_bits < dst_bits {
                        None
                    } else {
                        let dst_max = signed_max(dst_bits) as u128;
                        Some(self.instruction(
                            Ty::Bool,
                            format!("icmp ule {src_llvm} {}, {dst_max}", value.text),
                        ))
                    }
                }
                (true, false) => {
                    let dst_max = mask_u128(dst_bits);
                    let src_max = signed_max(src_bits) as u128;
                    if src_max <= dst_max {
                        Some(self.instruction(
                            Ty::Bool,
                            format!("icmp sge {src_llvm} {}, 0", value.text),
                        ))
                    } else {
                        Some(self.instruction(
                            Ty::Bool,
                            format!("icmp ule {src_llvm} {}, {dst_max}", value.text),
                        ))
                    }
                }
                (true, true) => {
                    if src_bits <= dst_bits {
                        None
                    } else {
                        let lo = self.instruction(
                            Ty::Bool,
                            format!(
                                "icmp sge {src_llvm} {}, {}",
                                value.text,
                                signed_min(dst_bits)
                            ),
                        );
                        let hi = self.instruction(
                            Ty::Bool,
                            format!(
                                "icmp sle {src_llvm} {}, {}",
                                value.text,
                                signed_max(dst_bits)
                            ),
                        );
                        Some(self.instruction(Ty::Bool, format!("and i1 {}, {}", lo.text, hi.text)))
                    }
                }
            }
        };
        let dst_llvm = dst_ty.llvm();
        let converted = if src_bits == dst_bits {
            Value {
                ty: dst_ty.clone(),
                text: value.text.clone(),
            }
        } else if src_bits > dst_bits {
            self.instruction(
                dst_ty.clone(),
                format!("trunc {src_llvm} {} to {dst_llvm}", value.text),
            )
        } else if src_signed {
            self.instruction(
                dst_ty.clone(),
                format!("sext {src_llvm} {} to {dst_llvm}", value.text),
            )
        } else {
            self.instruction(
                dst_ty.clone(),
                format!("zext {src_llvm} {} to {dst_llvm}", value.text),
            )
        };
        let present = self.optional_present_value(&opt_ty, converted)?;
        Ok(if let Some(cond) = in_range {
            let absent = self.optional_absent_value(&opt_ty)?;
            let opt_llvm = opt_ty.llvm();
            self.instruction(
                opt_ty,
                format!(
                    "select i1 {}, {opt_llvm} {}, {opt_llvm} {}",
                    cond.text, present.text, absent.text
                ),
            )
        } else {
            present
        })
    }
}

/// Map a Flurry `__flurry_abi` calling convention to its LLVM IR calling-convention
/// prefix (`""` denotes the default C calling convention `ccc`).
pub(super) fn abi_calling_convention(
    convention: nir::program::CallingConvention,
    target: Option<nir::target::TargetData>,
) -> &'static str {
    abi_calling_convention_for_triple(convention, target, None)
}

pub(super) fn abi_calling_convention_for_triple(
    convention: nir::program::CallingConvention,
    target: Option<nir::target::TargetData>,
    target_triple: Option<&str>,
) -> &'static str {
    use nir::program::CallingConvention;
    match convention {
        CallingConvention::C => "",
        CallingConvention::System => {
            let is_windows = target_triple.is_some_and(|triple| {
                crate::host::tools::TargetTripleInfo::parse(triple).is_windows
            });
            if is_windows && target.is_some_and(|t| t.pointer_bits() == 32) {
                "x86_stdcallcc "
            } else {
                ""
            }
        }
        CallingConvention::Stdcall => "x86_stdcallcc ",
        CallingConvention::Win64 => "win64cc ",
        CallingConvention::Sysv64 => "x86_64_sysvcc ",
    }
}

pub(super) enum EntryMode {
    Display,
    Silent,
    TestVoid,
    TestErrorTag { error_descriptions: Vec<String> },
}

#[cfg(test)]
pub(super) fn emit(
    graph: &iir::Package,
    fuel: usize,
    checked: bool,
    schedule: Option<&iir::cleanup::Schedule>,
    entry: Option<&iir::InstanceKey>,
) -> Result<String, String> {
    emit_with_entry_mode(
        graph,
        fuel,
        checked,
        schedule,
        entry,
        &[],
        EntryMode::Display,
        &Default::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_with_entry_mode(
    graph: &iir::Package,
    fuel: usize,
    checked: bool,
    schedule: Option<&iir::cleanup::Schedule>,
    entry: Option<&iir::InstanceKey>,
    dyn_cleanups: &[crate::cleanup::DynCleanup],
    mode: EntryMode,
    attributes: &nir::program::DefinitionAttributes,
) -> Result<String, String> {
    emit_with_entry_mode_and_contracts(
        graph,
        fuel,
        checked,
        schedule,
        entry,
        dyn_cleanups,
        mode,
        attributes,
        None,
        &crate::host::HostEmitOptions::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_with_entry_mode_and_contracts(
    graph: &iir::Package,
    fuel: usize,
    checked: bool,
    schedule: Option<&iir::cleanup::Schedule>,
    entry: Option<&iir::InstanceKey>,
    dyn_cleanups: &[crate::cleanup::DynCleanup],
    mode: EntryMode,
    attributes: &nir::program::DefinitionAttributes,
    safety_contracts: Option<&nir::program::SafetyContracts>,
    emit_options: &crate::host::HostEmitOptions,
) -> Result<String, String> {
    emit_with_entry_mode_for_target_and_contracts(
        graph,
        fuel,
        checked,
        schedule,
        entry,
        dyn_cleanups,
        mode,
        attributes,
        None,
        safety_contracts,
        emit_options,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_with_entry_mode_for_target(
    graph: &iir::Package,
    fuel: usize,
    checked: bool,
    schedule: Option<&iir::cleanup::Schedule>,
    entry: Option<&iir::InstanceKey>,
    dyn_cleanups: &[crate::cleanup::DynCleanup],
    mode: EntryMode,
    attributes: &nir::program::DefinitionAttributes,
    target_triple: Option<&str>,
) -> Result<String, String> {
    emit_with_entry_mode_for_target_and_contracts(
        graph,
        fuel,
        checked,
        schedule,
        entry,
        dyn_cleanups,
        mode,
        attributes,
        target_triple,
        None,
        &crate::host::HostEmitOptions::default(),
    )
}

struct EmittedGraphUnit {
    root: usize,
    functions: String,
    declarations: BTreeSet<String>,
    result: Ty,
    logical_result: Term,
    never_returns: bool,
}

#[allow(clippy::too_many_arguments)]
fn emit_graph_unit(
    graph: &iir::Package,
    fuel: &mut usize,
    checked: bool,
    schedule: Option<&iir::cleanup::Schedule>,
    entry: Option<&iir::InstanceKey>,
    dyn_cleanups: &[crate::cleanup::DynCleanup],
    symbol_prefix: &str,
    resolved_target_triple: &mut Option<Option<String>>,
    attr_table: &mut attributes::AttributeTable,
    bitvec_cache: &mut bitvec_opt::SynthesisCache,
    definition_attributes: &nir::program::DefinitionAttributes,
    safety_contracts: Option<&nir::program::SafetyContracts>,
    emit_options: &crate::host::HostEmitOptions,
) -> Result<EmittedGraphUnit, String> {
    use std::fmt::Write;
    if graph.roots.is_empty() {
        return Err("host pipeline requires one entry".into());
    }
    let root = graph
        .functions
        .iter()
        .position(|f| &f.key == entry.unwrap_or(&graph.roots[0]))
        .ok_or("host entry missing")?;
    let contracts = iir::effects::Contracts::acquire(graph, fuel)?;
    let mut declarations = BTreeSet::new();
    let mut text_constants = strings::TextConstants::with_prefix(symbol_prefix);
    let mut functions = String::with_capacity(graph.functions.len().saturating_mul(512));
    let mut lambdas = BTreeMap::new();
    let mut closure_nodes = Vec::new();
    let mut template_identities = callables::TemplateIdentities::new(graph.templates.len());
    for instance in &graph.functions {
        let owner_package = instance.function.declaration.package;
        nir::visit::expressions(&instance.function, fuel, |expr, fuel| {
            template_identities.observe(graph, expr, fuel)?;
            if let K::Closure { .. } = &expr.kind {
                let address = expr as *const Expr as usize;
                if !lambdas.contains_key(&address) {
                    lambdas.insert(address, closure_nodes.len());
                    closure_nodes.push((expr, owner_package));
                }
            }
            Ok(())
        })?;
    }
    // Addresses are only lookup keys during this invocation. Symbol numbers follow
    // deterministic traversal order, never pointer ordering or allocation addresses.
    let optimize_inlining = emit_options.optimization != crate::host::OptimizationLevel::O0;
    let use_fastcc_scalar = optimize_inlining;

    // Compute bottom-up Tarjan SCCs over `graph.functions` when optimizing so
    // leaf/callee functions (including trait methods and `Drop` cleanups) are
    // emitted and promoted to control-free scalar ABI before their callers, and
    // self-/mutually-recursive control-free SCCs can be promoted together.
    let (fn_sccs, recursive_fn_indices): (Vec<Vec<usize>>, BTreeSet<usize>) =
        if optimize_inlining && graph.functions.len() > 1 {
        let mut decl_to_indices: BTreeMap<nir::DeclarationId, Vec<usize>> = BTreeMap::new();
        let mut exact_key_to_index: std::collections::HashMap<
            (nir::DeclarationId, &[Term]),
            usize,
        > = std::collections::HashMap::with_capacity(graph.functions.len());
        for (idx, inst) in graph.functions.iter().enumerate() {
            decl_to_indices
                .entry(inst.function.declaration)
                .or_default()
                .push(idx);
            exact_key_to_index.insert((inst.key.declaration, inst.key.arguments.as_ref()), idx);
        }
        let mut trait_member_bodies: BTreeMap<nir::DeclarationId, Vec<nir::DeclarationId>> =
            BTreeMap::new();
        for dispatch in &graph.dispatch {
            for method in &dispatch.methods {
                let bodies = trait_member_bodies.entry(method.member).or_default();
                if !bodies.contains(&method.body) {
                    bodies.push(method.body);
                }
            }
        }
        fn collect_cleanup_invokes(
            steps: &[iir::cleanup::Step],
            exact_key_to_index: &std::collections::HashMap<(nir::DeclarationId, &[Term]), usize>,
            decl_to_indices: &BTreeMap<nir::DeclarationId, Vec<usize>>,
            out: &mut Vec<usize>,
        ) {
            for step in steps {
                match step {
                    iir::cleanup::Step::Invoke { method, .. } => {
                        if let Some(&target) = exact_key_to_index
                            .get(&(method.declaration, method.arguments.as_ref()))
                        {
                            out.push(target);
                        } else if let Some(targets) = decl_to_indices.get(&method.declaration) {
                            out.extend(targets.iter().copied());
                        }
                    }
                    iir::cleanup::Step::IfConstructed { steps, .. } => {
                        collect_cleanup_invokes(steps, exact_key_to_index, decl_to_indices, out);
                    }
                    iir::cleanup::Step::Switch { branches, .. } => {
                        for branch in branches {
                            collect_cleanup_invokes(
                                branch,
                                exact_key_to_index,
                                decl_to_indices,
                                out,
                            );
                        }
                    }
                    iir::cleanup::Step::Select { cases } => {
                        for case in cases {
                            collect_cleanup_invokes(
                                &case.steps,
                                exact_key_to_index,
                                decl_to_indices,
                                out,
                            );
                        }
                    }
                    iir::cleanup::Step::Release { .. }
                    | iir::cleanup::Step::DropTraitObject { .. } => {}
                }
            }
        }
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); graph.functions.len()];
        for (idx, inst) in graph.functions.iter().enumerate() {
            let mut walk_fuel = 100_000usize;
            let _ = nir::visit::expressions(&inst.function, &mut walk_fuel, |node, _| {
                match &node.kind {
                    K::Function(decl) => {
                        if let Some(&target) = exact_key_to_index.get(&(*decl, &[][..])) {
                            edges[idx].push(target);
                        } else if let Some(targets) = decl_to_indices.get(decl) {
                            edges[idx].extend(targets.iter().copied());
                        }
                    }
                    K::FunctionInstance {
                        declaration: decl,
                        arguments,
                    } => {
                        if let Some(&target) =
                            exact_key_to_index.get(&(*decl, arguments.as_slice()))
                        {
                            edges[idx].push(target);
                        } else if let Some(targets) = decl_to_indices.get(decl) {
                            edges[idx].extend(targets.iter().copied());
                        }
                    }
                    K::TraitMethod { member, .. } => {
                        if let Some(targets) = decl_to_indices.get(member) {
                            edges[idx].extend(targets.iter().copied());
                        }
                        if let Some(body_decls) = trait_member_bodies.get(member) {
                            for body_decl in body_decls {
                                if let Some(targets) = decl_to_indices.get(body_decl) {
                                    edges[idx].extend(targets.iter().copied());
                                }
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            });
            if let Some(schedule) = schedule {
                if let Ok(scopes) = cleanup::schedules_for(schedule, &inst.key, fuel) {
                    for (_, scope) in scopes {
                        for site in &scope.sites {
                            for action in &site.actions {
                                collect_cleanup_invokes(
                                    &action.program.steps,
                                    &exact_key_to_index,
                                    &decl_to_indices,
                                    &mut edges[idx],
                                );
                            }
                        }
                        for discard in &scope.discards {
                            collect_cleanup_invokes(
                                &discard.program.steps,
                                &exact_key_to_index,
                                &decl_to_indices,
                                &mut edges[idx],
                            );
                        }
                    }
                }
            }
            edges[idx].sort_unstable();
            edges[idx].dedup();
        }
        // Iterative Tarjan's SCC algorithm yields SCCs in strict reverse
        // topological order (every callee SCC precedes every caller SCC).
        let n = graph.functions.len();
        let mut index_of = vec![usize::MAX; n];
        let mut lowlink = vec![0usize; n];
        let mut on_stack = vec![false; n];
        let mut tarjan_stack: Vec<usize> = Vec::with_capacity(n);
        let mut next_index = 0usize;
        let mut sccs: Vec<Vec<usize>> = Vec::with_capacity(n);
        for start in 0..n {
            if index_of[start] != usize::MAX {
                continue;
            }
            let mut dfs: Vec<(usize, usize)> = vec![(start, 0)];
            index_of[start] = next_index;
            lowlink[start] = next_index;
            next_index += 1;
            tarjan_stack.push(start);
            on_stack[start] = true;
            while let Some((v, ei)) = dfs.last_mut() {
                let v = *v;
                if *ei < edges[v].len() {
                    let w = edges[v][*ei];
                    *ei += 1;
                    if index_of[w] == usize::MAX {
                        index_of[w] = next_index;
                        lowlink[w] = next_index;
                        next_index += 1;
                        tarjan_stack.push(w);
                        on_stack[w] = true;
                        dfs.push((w, 0));
                    } else if on_stack[w] {
                        lowlink[v] = lowlink[v].min(index_of[w]);
                    }
                } else {
                    dfs.pop();
                    if let Some(&(parent, _)) = dfs.last() {
                        lowlink[parent] = lowlink[parent].min(lowlink[v]);
                    }
                    if lowlink[v] == index_of[v] {
                        let mut comp = Vec::new();
                        while let Some(w) = tarjan_stack.pop() {
                            on_stack[w] = false;
                            comp.push(w);
                            if w == v {
                                break;
                            }
                        }
                        sccs.push(comp);
                    }
                }
            }
        }
        let mut recursive = BTreeSet::new();
        for scc in &sccs {
            if scc.len() > 1 || scc.first().is_some_and(|&v| edges[v].contains(&v)) {
                recursive.extend(scc.iter().copied());
            }
        }
        (sccs, recursive)
    } else {
        ((0..graph.functions.len()).map(|i| vec![i]).collect(), BTreeSet::new())
    };

    type BodyItem<'b> = (
        String,
        Option<usize>,
        &'b Term,
        &'b [LocalId],
        &'b Expr,
        Option<&'b iir::FunctionInstance>,
        Option<&'b Expr>,
        Option<&'b iir::cleanup::FunctionSchedule>,
        u64,
    );
    enum EmissionGroup<'b> {
        PrimaryScc(Vec<BodyItem<'b>>),
        Single(BodyItem<'b>),
    }
    let mut emission_groups: Vec<EmissionGroup<'_>> =
        Vec::with_capacity(fn_sccs.len() + closure_nodes.len());
    for scc in fn_sccs {
        let mut primary_items = Vec::with_capacity(scc.len());
        let mut secondary_items = Vec::new();
        for index in scc {
            let instance = &graph.functions[index];
            let f = &instance.function;
            let owner_package = f.declaration.package;
            primary_items.push((
                format!("flurry_{symbol_prefix}{index}"),
                Some(index),
                &f.signature,
                f.parameters.as_slice(),
                &f.body,
                Some(instance),
                None,
                None,
                owner_package,
            ));
            if let Some(schedule) = schedule {
                let scopes = cleanup::schedules_for(schedule, &instance.key, fuel)?;
                let canonical = cleanup::canonical_scope(&scopes).map(|(index, _)| index);
                for (scope_index, scope) in scopes {
                    if Some(scope_index) == canonical {
                        continue;
                    }
                    secondary_items.push((
                        format!("flurry_{symbol_prefix}{index}_scope_{scope_index}"),
                        None,
                        &f.signature,
                        f.parameters.as_slice(),
                        &f.body,
                        Some(instance),
                        None,
                        Some(scope),
                        owner_package,
                    ));
                }
            }
        }
        emission_groups.push(EmissionGroup::PrimaryScc(primary_items));
        for item in secondary_items {
            emission_groups.push(EmissionGroup::Single(item));
        }
    }
    for (index, (node, owner_package)) in closure_nodes.into_iter().enumerate() {
        let K::Closure {
            parameters, body, ..
        } = &node.kind
        else {
            unreachable!()
        };
        emission_groups.push(EmissionGroup::Single((
            format!("flurry_{symbol_prefix}lambda_{index}"),
            None,
            node.ty.callable_signature(),
            parameters.as_slice(),
            body.as_ref(),
            None,
            Some(node),
            None,
            owner_package,
        )));
        if let Some(schedule) = schedule {
            for (scope_index, scope) in closures::schedules_for(graph, schedule, node, fuel)? {
                emission_groups.push(EmissionGroup::Single((
                    format!("flurry_{symbol_prefix}lambda_{index}_scope_{scope_index}"),
                    None,
                    node.ty.callable_signature(),
                    parameters.as_slice(),
                    body.as_ref(),
                    None,
                    Some(node),
                    Some(scope),
                    owner_package,
                )));
            }
        }
    }
    struct EmittedBody {
        symbol: String,
        result_llvm: String,
        inputs: Vec<(String, Option<usize>, Option<attributes::PointerLayoutHint>)>,
        prologue: String,
        body: String,
        behavior: Option<iir::BehaviorAttributes>,
        effects: attributes::EmittedBodyEffects,
        has_simd_array_abi: bool,
        is_scalar: bool,
        never_returns: bool,
        has_normal_return: bool,
        compilation_hints: attributes::CompilationHints,
    }
    struct DeferredScalarWrapper {
        symbol: String,
        wrapper_result: String,
        result_ty: Ty,
        arguments: String,
        thunk_inline: &'static str,
    }
    fn compute_ssa_eligible(
        graph: &iir::Package,
        body: &Expr,
        metadata: Option<&Function>,
        bindings: &[LocalId],
        parameters: &[nir::Parameter],
        cleanup: Option<&iir::cleanup::FunctionSchedule>,
        allow_params: bool,
        fuel: &mut usize,
    ) -> BTreeSet<LocalId> {
        let mut bound_once: BTreeSet<LocalId> = BTreeSet::new();
        let mut bound_multi: BTreeSet<LocalId> = BTreeSet::new();
        let mut needs_slot: BTreeSet<LocalId> = BTreeSet::new();

        for (id, param) in bindings.iter().zip(parameters) {
            if !bound_once.insert(*id) {
                bound_multi.insert(*id);
            }
            if !allow_params || graph.type_is_volatile(&param.ty, fuel) {
                needs_slot.insert(*id);
            }
        }
        if let Some(f) = metadata {
            for env in &f.env_parameters {
                if !bound_once.insert(env.binding) {
                    bound_multi.insert(env.binding);
                }
                if !allow_params || graph.type_is_volatile(&env.ty, fuel) {
                    needs_slot.insert(env.binding);
                }
            }
            for snap in &f.entry_snapshots {
                needs_slot.insert(snap.parameter);
                needs_slot.insert(snap.binding);
            }
        }

        fn mark_all_locals_in_expr(expr: &Expr, needs_slot: &mut BTreeSet<LocalId>) {
            let mut b = 100_000usize;
            let _ = nir::visit::expression(expr, &mut b, |n, _| {
                if let K::Local(id) = n.kind {
                    needs_slot.insert(id);
                }
                Ok(())
            });
        }

        if let Some(sched) = cleanup {
            // Note: `sched.copies` is static verification proof metadata, and `sched.transfers`
            // only calls `set_live` which is a no-op unless the binding is in `sched.sites`
            // (`Target::Local`). Only `pattern_transfers`, `pattern_orders`, and `sites`
            // actually require stack slots in `self.locals`.
            for t in &sched.pattern_transfers {
                needs_slot.insert(t.binding);
            }
            for order in &sched.pattern_orders {
                for alt in &order.alternatives {
                    for &id in alt {
                        needs_slot.insert(id);
                    }
                }
            }
            fn mark_step_envs(
                steps: &[iir::cleanup::Step],
                needs_slot: &mut BTreeSet<LocalId>,
            ) {
                for step in steps {
                    match step {
                        iir::cleanup::Step::Select { cases } => {
                            for case in cases {
                                mark_step_envs(&case.steps, needs_slot);
                            }
                        }
                        iir::cleanup::Step::IfConstructed { steps, .. } => {
                            mark_step_envs(steps, needs_slot);
                        }
                        iir::cleanup::Step::Switch { branches, .. } => {
                            for b in branches {
                                mark_step_envs(b, needs_slot);
                            }
                        }
                        iir::cleanup::Step::Invoke { env_arguments, .. } => {
                            for env_arg in env_arguments {
                                mark_all_locals_in_expr(env_arg, needs_slot);
                            }
                        }
                        iir::cleanup::Step::Release { .. }
                        | iir::cleanup::Step::DropTraitObject { .. } => {}
                    }
                }
            }
            fn steps_have_drop(steps: &[iir::cleanup::Step]) -> bool {
                steps.iter().any(|step| match step {
                    iir::cleanup::Step::Invoke { .. }
                    | iir::cleanup::Step::DropTraitObject { .. } => true,
                    iir::cleanup::Step::IfConstructed { steps, .. } => steps_have_drop(steps),
                    iir::cleanup::Step::Switch { branches, .. } => {
                        branches.iter().any(|b| steps_have_drop(b))
                    }
                    iir::cleanup::Step::Select { cases } => {
                        cases.iter().any(|c| steps_have_drop(&c.steps))
                    }
                    iir::cleanup::Step::Release { .. } => false,
                })
            }
            for site in &sched.sites {
                for action in &site.actions {
                    if let iir::cleanup::Target::Local { binding, .. } = &action.target
                        && steps_have_drop(&action.program.steps)
                    {
                        needs_slot.insert(*binding);
                    }
                    mark_step_envs(&action.program.steps, &mut needs_slot);
                }
            }
            for discard in &sched.discards {
                mark_step_envs(&discard.program.steps, &mut needs_slot);
            }
        }

        fn mark_pattern(pat: &nir::program::Pattern, needs_slot: &mut BTreeSet<LocalId>) {
            use nir::program::Pattern as Pat;
            match pat {
                Pat::Binding { binding, inner } | Pat::Observe { binding, inner } => {
                    needs_slot.insert(*binding);
                    mark_pattern(inner, needs_slot);
                }
                Pat::CodeEvidence { outputs } => {
                    for (id, _) in outputs {
                        needs_slot.insert(*id);
                    }
                }
                Pat::Tuple(items)
                | Pat::TypeTuple(items)
                | Pat::Or(items)
                | Pat::NominalType { fields: items, .. }
                | Pat::AnonymousRecord { fields: items, .. }
                | Pat::Record { fields: items, .. }
                | Pat::Variant { fields: items, .. }
                | Pat::NormalForm {
                    arguments: items, ..
                } => {
                    for p in items {
                        mark_pattern(p, needs_slot);
                    }
                }
                Pat::OptionalPresent(inner) | Pat::ErrorResult { inner, .. } => {
                    mark_pattern(inner, needs_slot);
                }
                Pat::Then { first, next, .. } => {
                    mark_pattern(first, needs_slot);
                    mark_pattern(next, needs_slot);
                }
                Pat::Guard { pattern, .. } => mark_pattern(pattern, needs_slot),
                Pat::Remap { pattern, bindings } => {
                    for (from, to) in bindings {
                        needs_slot.insert(*from);
                        needs_slot.insert(*to);
                    }
                    mark_pattern(pattern, needs_slot);
                }
                Pat::Wild | Pat::Unit | Pat::Literal(_) | Pat::OptionalAbsent => {}
            }
        }

        let mut bail = false;
        let mut walk_root = |root_expr: &Expr| {
            let mut walk_fuel = 200_000usize;
            if nir::visit::expression(root_expr, &mut walk_fuel, |node, _| {
                match &node.kind {
                    K::Closure { .. }
                    | K::EffectHandle { .. }
                    | K::EffectComputation { .. }
                    | K::EffectRun { .. }
                    | K::EffectRequest { .. }
                    | K::EffectResume(_) => {
                        bail = true;
                    }
                    K::Local(id) => {
                        if graph.type_is_volatile(&node.ty, fuel) {
                            needs_slot.insert(*id);
                        }
                    }
                    K::Let { binding, value } => {
                        if !bound_once.insert(*binding) {
                            bound_multi.insert(*binding);
                        }
                        if graph.type_is_volatile(&value.ty, fuel) {
                            needs_slot.insert(*binding);
                        }
                    }
                    K::AddressOf(place) => {
                        mark_all_locals_in_expr(place, &mut needs_slot);
                    }
                    K::Assign { place, .. } | K::BitAssign { place, .. } => {
                        needs_slot.insert(place.root);
                    }
                    K::Field {
                        value,
                        declaration,
                        index,
                    } => {
                        if graph.type_is_volatile(&node.ty, fuel)
                            || graph.type_is_volatile(&value.ty, fuel)
                            || graph
                                .volatile_storage
                                .is_field_volatile(*declaration, *index)
                        {
                            mark_all_locals_in_expr(value, &mut needs_slot);
                        }
                    }
                    K::AnonymousField { value, .. } => {
                        if graph.type_is_volatile(&node.ty, fuel)
                            || graph.type_is_volatile(&value.ty, fuel)
                        {
                            mark_all_locals_in_expr(value, &mut needs_slot);
                        }
                    }
                    K::Call {
                        arguments,
                        parameter_bindings,
                        ..
                    } => {
                        if arguments.iter().any(|a| a.is_default) {
                            for &b in parameter_bindings {
                                needs_slot.insert(b);
                            }
                            for arg in arguments {
                                if arg.is_default {
                                    mark_all_locals_in_expr(&arg.value, &mut needs_slot);
                                }
                            }
                        }
                    }
                    K::LetPattern {
                        pattern,
                        value,
                        guard,
                        otherwise,
                    } => {
                        if guard.is_none()
                            && otherwise.is_none()
                            && let nir::program::Pattern::Binding { binding, inner } = pattern
                            && matches!(
                                **inner,
                                nir::program::Pattern::Wild | nir::program::Pattern::Unit
                            )
                        {
                            if !bound_once.insert(*binding) {
                                bound_multi.insert(*binding);
                            }
                            if graph.type_is_volatile(&value.ty, fuel) {
                                needs_slot.insert(*binding);
                            }
                        } else {
                            mark_pattern(pattern, &mut needs_slot);
                        }
                    }
                    K::Match { arms, .. } => {
                        for arm in arms {
                            mark_pattern(&arm.pattern, &mut needs_slot);
                        }
                    }
                    _ => {}
                }
                Ok(())
            })
            .is_err()
            {
                bail = true;
            }
        };
        if let Some(f) = metadata {
            for pre in &f.preconditions {
                walk_root(pre);
            }
        }
        walk_root(body);
        if bail {
            return BTreeSet::new();
        }
        bound_once
            .into_iter()
            .filter(|id| !bound_multi.contains(id) && !needs_slot.contains(id))
            .collect()
    }
    fn is_simd_scalar_elem(ty: &Ty) -> bool {
        matches!(
            ty,
            Ty::Int(8 | 16 | 32 | 64, _) | Ty::Float16 | Ty::BFloat16 | Ty::Float32 | Ty::Float64
        )
    }
    fn ty_contains_simd_array(ty: &Ty) -> bool {
        match ty {
            Ty::Array { elem, len, .. } => *len >= 2 && is_simd_scalar_elem(elem),
            Ty::Record(fields) | Ty::PackedRecord(fields) => {
                fields.iter().any(ty_contains_simd_array)
            }
            Ty::AlignedRecord(layout) => layout.fields.iter().any(ty_contains_simd_array),
            Ty::Aligned { inner, .. } => ty_contains_simd_array(inner),
            Ty::Optional(opt) => ty_contains_simd_array(&opt.payload),
            _ => false,
        }
    }
    fn body_has_x86_or_vector_ir(prologue: &str, body: &str) -> bool {
        let has_vec = |s: &str| {
            s.contains("@llvm.x86.")
                || s.contains("asm sideeffect")
                || s.contains("@llvm.prefetch")
                || s.contains("@llvm.cttz.")
                || s.contains("<16 x ")
                || s.contains("<32 x ")
                || s.contains("<64 x ")
                || s.contains("<2 x ")
                || s.contains("<4 x ")
                || s.contains("<8 x ")
        };
        has_vec(prologue) || has_vec(body)
    }
    fn recursive_function_mask(callees: &[Vec<usize>]) -> Vec<bool> {
        let n = callees.len();
        let mut recursive = vec![false; n];
        let mut index = vec![usize::MAX; n];
        let mut lowlink = vec![0usize; n];
        let mut on_stack = vec![false; n];
        let mut tarjan_stack: Vec<usize> = Vec::new();
        let mut next_index = 0usize;
        for start in 0..n {
            if index[start] != usize::MAX {
                continue;
            }
            let mut dfs: Vec<(usize, usize)> = vec![(start, 0)];
            index[start] = next_index;
            lowlink[start] = next_index;
            next_index += 1;
            tarjan_stack.push(start);
            on_stack[start] = true;
            while let Some((v, edge_idx)) = dfs.last_mut() {
                let v = *v;
                if *edge_idx < callees[v].len() {
                    let w = callees[v][*edge_idx];
                    *edge_idx += 1;
                    if w == v {
                        recursive[v] = true;
                    }
                    if index[w] == usize::MAX {
                        index[w] = next_index;
                        lowlink[w] = next_index;
                        next_index += 1;
                        tarjan_stack.push(w);
                        on_stack[w] = true;
                        dfs.push((w, 0));
                    } else if on_stack[w] {
                        lowlink[v] = lowlink[v].min(index[w]);
                    }
                } else {
                    dfs.pop();
                    if let Some(&(parent, _)) = dfs.last() {
                        lowlink[parent] = lowlink[parent].min(lowlink[v]);
                    }
                    if lowlink[v] == index[v] {
                        let mut comp = Vec::new();
                        while let Some(w) = tarjan_stack.pop() {
                            on_stack[w] = false;
                            comp.push(w);
                            if w == v {
                                break;
                            }
                        }
                        if comp.len() > 1 {
                            for node in comp {
                                recursive[node] = true;
                            }
                        }
                    }
                }
            }
        }
        recursive
    }
    fn compute_nan_oblivious_locals(
        body: &Expr,
        metadata: Option<&Function>,
        ssa_eligible: &BTreeSet<LocalId>,
    ) -> BTreeSet<LocalId> {
        if ssa_eligible.is_empty() {
            return BTreeSet::new();
        }
        let is_ieee_float = |ty: &Term| matches!(ty, Term::Primitive(P::F16 | P::F32 | P::F64));
        let mut candidates: BTreeSet<LocalId> = BTreeSet::new();
        let mut total_uses: BTreeMap<LocalId, usize> = BTreeMap::new();
        let mut safe_uses: BTreeMap<LocalId, usize> = BTreeMap::new();
        let mut bail = false;
        let mut walk = |root: &Expr| {
            let mut walk_fuel = 200_000usize;
            if nir::visit::expression(root, &mut walk_fuel, |node, _| {
                match &node.kind {
                    K::Local(id) => {
                        *total_uses.entry(*id).or_insert(0) += 1;
                    }
                    K::Let { binding, value } => {
                        if ssa_eligible.contains(binding)
                            && matches!(value.kind, K::FloatBinary { .. })
                            && is_ieee_float(&value.ty)
                        {
                            candidates.insert(*binding);
                        }
                    }
                    K::LetPattern {
                        pattern: nir::program::Pattern::Binding { binding, inner },
                        value,
                        guard: None,
                        otherwise: None,
                    } if matches!(**inner, nir::program::Pattern::Wild) => {
                        if ssa_eligible.contains(binding)
                            && matches!(value.kind, K::FloatBinary { .. })
                            && is_ieee_float(&value.ty)
                        {
                            candidates.insert(*binding);
                        }
                    }
                    K::FloatBinary { left, right, .. }
                    | K::ScalarEqual(left, right)
                    | K::ScalarLess(left, right)
                    | K::ScalarLessEqual(left, right)
                    | K::ScalarGreater(left, right)
                    | K::ScalarGreaterEqual(left, right) => {
                        if let K::Local(id) = left.kind
                            && is_ieee_float(&left.ty)
                        {
                            *safe_uses.entry(id).or_insert(0) += 1;
                        }
                        if let K::Local(id) = right.kind
                            && is_ieee_float(&right.ty)
                        {
                            *safe_uses.entry(id).or_insert(0) += 1;
                        }
                    }
                    _ => {}
                }
                Ok(())
            })
            .is_err()
            {
                bail = true;
            }
        };
        if let Some(f) = metadata {
            for pre in &f.preconditions {
                walk(pre);
            }
            for post in &f.postconditions {
                walk(post);
            }
            for (_, def) in &f.defaults {
                walk(def);
            }
        }
        walk(body);
        if bail || candidates.is_empty() {
            return BTreeSet::new();
        }
        candidates
            .into_iter()
            .filter(|id| {
                let total = total_uses.get(id).copied().unwrap_or(0);
                let safe = safe_uses.get(id).copied().unwrap_or(0);
                total == safe
            })
            .collect()
    }
    let pointer_bits = graph.target.map_or(64, |t| t.pointer_bits());
    let mut emitted_bodies = Vec::with_capacity(graph.functions.len() + emission_groups.len());
    let mut deferred_wrappers: Vec<DeferredScalarWrapper> = Vec::new();
    let mut scalar_promoted: BTreeSet<usize> = BTreeSet::new();

    struct EmittedAttempt {
        symbol: String,
        result: Ty,
        raw_inputs: Vec<(String, Option<usize>, Option<attributes::PointerLayoutHint>)>,
        prologue: String,
        body_ir: String,
        emitted_effects: attributes::EmittedBodyEffects,
        has_control_escape: bool,
        has_normal_return: bool,
        has_simd_array_abi: bool,
        emitted_target_triple: Option<Option<String>>,
        base_behavior: Option<iir::BehaviorAttributes>,
        never_returns: bool,
        compilation_hints: attributes::CompilationHints,
        fast: bool,
    }

    let mut emit_body_item = |item: &BodyItem<'_>,
                              fast_mode: bool,
                              promoted: &BTreeSet<usize>,
                              resolved_target: &Option<Option<String>>|
     -> Result<EmittedAttempt, String> {
        let (
            symbol,
            primary_fn_index,
            signature,
            bindings,
            body,
            instance_opt,
            closure,
            closure_scope,
            owner_package,
        ) = item;
        let metadata = instance_opt.map(|inst| &inst.function);
        let Term::Function { parameters, result } = *signature else {
            return Err("host function signature is not concrete".into());
        };
        let (effect_row, logical_result) = effects::row_result(result);
        let never_returns = *logical_result == Term::Primitive(P::Never);
        let result = return_repr(graph, result, checked)?;
        if bindings.len() != parameters.len() {
            return Err("host parameter frame mismatch".into());
        }
        let compilation_hints = if let Some(inst) = *instance_opt {
            attributes::query_compilation_hints(
                definition_attributes,
                inst.function.declaration,
                fuel,
            )?
        } else {
            attributes::CompilationHints::default()
        };
        let cleanup_scope = if let (Some(instance), Some(schedule)) = (*instance_opt, schedule) {
            if let Some(scope) = *closure_scope {
                Some(scope)
            } else {
                let scopes = cleanup::schedules_for(schedule, &instance.key, fuel)?;
                cleanup::canonical_scope(&scopes).map(|(_, scope)| scope)
            }
        } else if let (Some(node), Some(schedule)) = (*closure, schedule) {
            if let Some(scope) = *closure_scope {
                Some(scope)
            } else {
                closures::schedules_for(graph, schedule, node, fuel)?
                    .first()
                    .map(|(_, scope)| *scope)
            }
        } else {
            None
        };
        if checked && metadata.is_some() && cleanup_scope.is_none() {
            return Err(format!(
                "host checked body {symbol} has no acquired cleanup schedule"
            ));
        }
        let ssa_eligible = if optimize_inlining && closure.is_none() && effect_row.is_empty() {
            compute_ssa_eligible(
                graph,
                body,
                metadata,
                bindings,
                parameters,
                cleanup_scope,
                optimize_inlining,
                fuel,
            )
        } else {
            BTreeSet::new()
        };
        let nan_oblivious_locals = if optimize_inlining {
            compute_nan_oblivious_locals(body, metadata, &ssa_eligible)
        } else {
            BTreeSet::new()
        };

        let machine_ret_ty = if checked && !fast_mode {
            control::packet(&result)
        } else {
            result.clone()
        };
        let is_recursive_fn = primary_fn_index
            .is_some_and(|idx| recursive_fn_indices.contains(&idx));
        let unified_return = if optimize_inlining
            && !never_returns
            && !is_recursive_fn
            && control::is_aggregate_llvm_ty(&machine_ret_ty)
        {
            Some(control::UnifiedReturn::new(machine_ret_ty))
        } else {
            None
        };

        let mut e = Emitter {
            graph,
            cleanup: cleanup_scope,
            schedules: schedule,
            resource_unwinds: vec![],
            checked,
            function: metadata,
            function_instance: *instance_opt,
            symbol_prefix,
            closure_body: closure.map(|_| body.source),
            failure_result: (checked && !fast_mode).then(|| result.clone()),
            effects: vec![],
            effect_resume: None,
            capturing_resume: None,
            native_return: None,
            loop_destinations: Default::default(),
            outlined_return: None,
            outlined_loops: BTreeMap::new(),
            outlined_outer_locals: BTreeSet::new(),
            lambdas: &lambdas,
            template_identities: &template_identities,
            locals: BTreeMap::new(),
            ssa_eligible,
            ssa_locals: BTreeMap::new(),
            nan_oblivious_locals,
            unnormalized_float_node: None,
            live: BTreeMap::new(),
            temporaries: BTreeMap::new(),
            temporary_live: BTreeMap::new(),
            prepared: BTreeMap::new(),
            receipt_paths: vec![],
            pattern_orders: BTreeMap::new(),
            temporary_fields: BTreeMap::new(),
            loops: BTreeMap::new(),
            prologue: String::with_capacity(128),
            body: String::with_capacity(512),
            emitted_effects: attributes::EmittedBodyEffects::default(),
            has_control_escape: false,
            has_normal_return: false,
            unified_return,
            use_fastcc_scalar,
            scalar_promoted: if optimize_inlining {
                Some(promoted)
            } else {
                None
            },
            target_triple: resolved_target.clone(),
            declarations: &mut declarations,
            text_constants: &mut text_constants,
            attr_table: Some(attr_table),
            bitvec_cache: if emit_options.optimization == crate::host::OptimizationLevel::O0 {
                None
            } else {
                Some(bitvec_cache)
            },
            safety_contracts,
            emit_assumes: emit_options.emit_assumes_for_package(*owner_package),
            serial: 0,
            terminated: false,
            fuel,
        };
        if checked {
            let destinations = effects::control_destinations(body, e.fuel)?;
            e.loop_destinations = destinations.loops;
            if destinations.returns {
                let token = e.control_token();
                let value = e.slot(result.clone());
                e.native_return = Some(effects::ReturnStorage { token, value });
            }
        }
        let mut has_simd_array_abi = ty_contains_simd_array(&result);
        let mut raw_inputs: Vec<(String, Option<usize>, Option<attributes::PointerLayoutHint>)> =
            Vec::new();
        let mut extra_inputs = Vec::new();
        if let Some(node) = *closure {
            e.bind_environment(node, &mut extra_inputs)?;
            for item in extra_inputs.drain(..) {
                raw_inputs.push((item, None, None));
            }
        }
        for (i, (id, p)) in bindings.iter().zip(parameters).enumerate() {
            if p.sort != Sort::Runtime {
                return Err("host function retains staged inputs".into());
            }
            let ty = repr(graph, &p.ty, checked)?;
            has_simd_array_abi |= ty_contains_simd_array(&ty);
            if ty != Ty::Unit {
                raw_inputs.push((
                    format!("{} %arg{i}", ty.llvm()),
                    (metadata.is_some() && ty == Ty::Pointer).then_some(i),
                    None,
                ));
            }
            e.bind(
                *id,
                &Value {
                    ty,
                    text: format!("%arg{i}"),
                },
            )?;
        }
        let env_layout_hint = |env_ty: &Term, fuel: &mut usize| -> Option<attributes::PointerLayoutHint> {
            let Term::Pointer(inner) = env_ty else {
                return None;
            };
            let inner_ty = repr(graph, inner, checked).ok()?;
            let layout = inner_ty.storage_layout_at(pointer_bits, 0, fuel).ok()?;
            Some(attributes::PointerLayoutHint {
                guaranteed_nonnull: true,
                align: (layout.align > 1).then_some(layout.align),
                deref_bytes: (layout.size > 0).then_some(layout.size),
            })
        };
        if let Some(f) = metadata {
            for (i, env) in f.env_parameters.iter().enumerate() {
                let ty = repr(graph, &env.ty, checked)?;
                has_simd_array_abi |= ty_contains_simd_array(&ty);
                if ty != Ty::Unit {
                    let hint = if optimize_inlining && ty == Ty::Pointer {
                        env_layout_hint(&env.ty, e.fuel)
                    } else {
                        None
                    };
                    raw_inputs.push((
                        format!("{} %env{i}", ty.llvm()),
                        (ty == Ty::Pointer).then_some(parameters.len() + i),
                        hint,
                    ));
                }
                e.bind(
                    env.binding,
                    &Value {
                        ty,
                        text: format!("%env{i}"),
                    },
                )?;
            }
        } else if let Some(node) = *closure {
            let closure_envs = graph.closure_runtime_env_parameters(&node.ty)?;
            for (i, env) in closure_envs.iter().enumerate() {
                let ty = repr(graph, &env.ty, checked)?;
                has_simd_array_abi |= ty_contains_simd_array(&ty);
                if ty != Ty::Unit {
                    let hint = if optimize_inlining && ty == Ty::Pointer {
                        env_layout_hint(&env.ty, e.fuel)
                    } else {
                        None
                    };
                    raw_inputs.push((format!("{} %env{i}", ty.llvm()), None, hint));
                }
                e.bind(
                    env.binding,
                    &Value {
                        ty,
                        text: format!("%env{i}"),
                    },
                )?;
            }
        }
        if let (Some(_), Some(scope), Some(schedule)) = (*closure, *closure_scope, schedule) {
            let ext_envs =
                closures::scope_external_cleanup_env_slots(graph, schedule, scope, e.fuel)?;
            for (i, (binding, term)) in ext_envs.into_iter().enumerate() {
                let ty = repr(graph, &term, checked)?;
                let align = matches!(ty, Ty::PackedRecord(_)).then_some(1);
                raw_inputs.push((format!("ptr %ext_env{i}"), None, None));
                e.locals
                    .insert(binding, Slot::new(ty, format!("%ext_env{i}"), align));
            }
        }
        e.bind_effect_parameters(&contracts, effect_row, &mut extra_inputs)?;
        for item in extra_inputs {
            raw_inputs.push((item, None, None));
        }
        if let Some(f) = metadata {
            for snapshot in &f.entry_snapshots {
                let slot = e
                    .locals
                    .get(&snapshot.parameter)
                    .cloned()
                    .ok_or("host entry snapshot target missing")?;
                let value = e.load(&slot);
                e.bind(snapshot.binding, &value)?;
            }
            for predicate in &f.preconditions {
                if nir::program::is_spec_only_predicate(predicate, &mut 100_000).unwrap_or(false) {
                    continue;
                }
                let value = e.expr(predicate, 0)?;
                e.guard_with_diagnostic(
                    &value,
                    Some((predicate.source, iir::cleanup::Boundary::PredicateFailure)),
                    Some(predicate.source),
                )?;
            }
        }
        let trap_unscoped_closure = checked
            && closure_scope.is_none()
            && matches!(
                (*closure, schedule),
                (Some(node), Some(schedule))
                    if closures::lambda_requires_external_cleanup_envs(
                        graph, schedule, node, e.fuel
                    )?
            );
        if trap_unscoped_closure {
            e.emit_trap();
            e.line("unreachable");
            e.terminated = true;
        } else {
            let value = e.expr(body, 0)?;
            if !e.terminated {
                if never_returns {
                    return Err("host Never function has a normal completion path".into());
                }
                if value.ty != result {
                    return Err("host return representation mismatch".into());
                }
                e.ret(&value, None)?;
            }
        }
        e.emit_unified_return_epilogue();
        if let Some(inst) = *instance_opt {
            match definition_attributes
                .effect_stack_strategy(inst.function.declaration, e.fuel)
                .map_err(str::to_owned)?
            {
                Some(nir::program::EffectStackStrategy::InlineFrame) => {
                    if e.body.contains("@flurry_cap_run_with_handlers(")
                        || e.body.contains("@flurry_cap_run(")
                    {
                        return Err(format!(
                            "function `{}` annotated with ^attrs.effects.stack_strategy(.inline_frame) cannot allocate a pooled capturing continuation stack",
                            inst.function.name
                        ));
                    }
                }
                Some(nir::program::EffectStackStrategy::BoundedPool) => {
                    if e.body.contains("@flurry_cap_run_with_handlers(") {
                        e.body = e.body.replace(
                            "@flurry_cap_run_with_handlers(",
                            "@flurry_cap_run_bounded_with_handlers(",
                        );
                    }
                }
                Some(nir::program::EffectStackStrategy::GuardedPool) | None => {}
            }
        }
        Ok(EmittedAttempt {
            symbol: symbol.clone(),
            result,
            raw_inputs,
            prologue: e.prologue,
            body_ir: e.body,
            emitted_effects: e.emitted_effects,
            has_control_escape: e.has_control_escape,
            has_normal_return: e.has_normal_return,
            has_simd_array_abi,
            emitted_target_triple: e.target_triple,
            base_behavior: instance_opt.and_then(|inst| inst.behavior.clone()),
            never_returns,
            compilation_hints,
            fast: fast_mode,
        })
    };

    let commit_attempt = |mut attempt: EmittedAttempt,
                          resolved_target_triple: &mut Option<Option<String>>,
                          deferred_wrappers: &mut Vec<DeferredScalarWrapper>,
                          emitted_bodies: &mut Vec<EmittedBody>| {
        if resolved_target_triple.is_none() && attempt.emitted_target_triple.is_some() {
            *resolved_target_triple = attempt.emitted_target_triple;
        }
        if checked {
            attempt.raw_inputs.push(("ptr %task".into(), None, None));
        }
        if attempt.fast {
            let inputs: Vec<_> = attempt
                .raw_inputs
                .iter()
                .map(|(input, _, _)| input.as_str())
                .collect();
            let arguments = inputs.join(", ");
            let wrapper_result = control::packet(&attempt.result).llvm();
            let thunk_inline = if optimize_inlining {
                " alwaysinline"
            } else {
                ""
            };
            deferred_wrappers.push(DeferredScalarWrapper {
                symbol: attempt.symbol.clone(),
                wrapper_result,
                result_ty: attempt.result.clone(),
                arguments,
                thunk_inline,
            });
        }
        emitted_bodies.push(EmittedBody {
            symbol: if attempt.fast {
                format!("{}_scalar", attempt.symbol)
            } else {
                attempt.symbol
            },
            result_llvm: if checked && !attempt.fast {
                control::packet(&attempt.result).llvm()
            } else {
                attempt.result.llvm()
            },
            inputs: attempt.raw_inputs,
            prologue: attempt.prologue,
            body: attempt.body_ir,
            behavior: attempt.base_behavior,
            effects: attempt.emitted_effects,
            has_simd_array_abi: attempt.has_simd_array_abi,
            is_scalar: attempt.fast,
            never_returns: attempt.never_returns,
            has_normal_return: attempt.has_normal_return,
            compilation_hints: attempt.compilation_hints,
        });
    };

    let is_attempt_control_free = |a: &EmittedAttempt| -> bool {
        !a.has_control_escape
            && !a.body_ir.contains("@flurry_task_")
            && !a.body_ir.contains("@flurry_cont_")
            && !a.body_ir.contains("@flurry_cap_")
    };

    for group in emission_groups {
        match group {
            EmissionGroup::Single(item) => {
                let fast = checked && item.5.is_some_and(control::scalar);
                let attempt =
                    emit_body_item(&item, fast, &scalar_promoted, resolved_target_triple)?;
                commit_attempt(
                    attempt,
                    resolved_target_triple,
                    &mut deferred_wrappers,
                    &mut emitted_bodies,
                );
            }
            EmissionGroup::PrimaryScc(items) => {
                let can_try_scc_scalar = optimize_inlining
                    && checked
                    && items.iter().all(|item| {
                        let Term::Function { result, .. } = item.2 else {
                            return false;
                        };
                        let (effect_row, logical_result) = effects::row_result(result);
                        effect_row.is_empty() && *logical_result != Term::Primitive(P::Never)
                    });
                let tentative: Vec<usize> = if can_try_scc_scalar {
                    items
                        .iter()
                        .filter_map(|item| {
                            let fn_idx = item.1?;
                            let already_scalar = item.5.is_some_and(control::scalar)
                                || scalar_promoted.contains(&fn_idx);
                            (!already_scalar).then_some(fn_idx)
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                if !tentative.is_empty() {
                    for &fn_idx in &tentative {
                        scalar_promoted.insert(fn_idx);
                    }
                    let mut attempts = Vec::with_capacity(items.len());
                    let mut all_control_free = true;
                    for item in &items {
                        let attempt =
                            emit_body_item(item, true, &scalar_promoted, resolved_target_triple)?;
                        if !is_attempt_control_free(&attempt) {
                            all_control_free = false;
                            break;
                        }
                        attempts.push(attempt);
                    }
                    if all_control_free {
                        for attempt in attempts {
                            commit_attempt(
                                attempt,
                                resolved_target_triple,
                                &mut deferred_wrappers,
                                &mut emitted_bodies,
                            );
                        }
                    } else {
                        for &fn_idx in &tentative {
                            scalar_promoted.remove(&fn_idx);
                        }
                        for item in &items {
                            let fast = checked && item.5.is_some_and(control::scalar);
                            let attempt = emit_body_item(
                                item,
                                fast,
                                &scalar_promoted,
                                resolved_target_triple,
                            )?;
                            commit_attempt(
                                attempt,
                                resolved_target_triple,
                                &mut deferred_wrappers,
                                &mut emitted_bodies,
                            );
                        }
                    }
                } else {
                    for item in &items {
                        let fast = checked
                            && (item.5.is_some_and(control::scalar)
                                || item.1.is_some_and(|idx| scalar_promoted.contains(&idx)));
                        let attempt =
                            emit_body_item(item, fast, &scalar_promoted, resolved_target_triple)?;
                        commit_attempt(
                            attempt,
                            resolved_target_triple,
                            &mut deferred_wrappers,
                            &mut emitted_bodies,
                        );
                    }
                }
            }
        }
    }
    // Layer 2 machine-IR soundness pass: strip unsafe attrs on any body or transitive
    // callee that emitted a trap or accessed volatile memory.
    let extract_direct_callees = |text: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(pos) = rest.find("@flurry_") {
            rest = &rest[pos + 1..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            if rest[end..].starts_with('(') {
                out.push(rest[..end].to_string());
            }
        }
        out
    };
    let sym_index: BTreeMap<String, usize> = emitted_bodies
        .iter()
        .enumerate()
        .map(|(i, b)| (b.symbol.clone(), i))
        .collect();
    let all_direct_callees: Vec<Vec<usize>> = emitted_bodies
        .iter()
        .map(|b| {
            extract_direct_callees(&b.body)
                .into_iter()
                .filter_map(|name| {
                    sym_index
                        .get(&name)
                        .copied()
                        .or_else(|| sym_index.get(&format!("{name}_scalar")).copied())
                })
                .collect()
        })
        .collect();
    let direct_callees: Vec<Vec<usize>> = all_direct_callees
        .iter()
        .enumerate()
        .map(|(self_idx, callees)| callees.iter().copied().filter(|&j| j != self_idx).collect())
        .collect();
    let is_recursive = recursive_function_mask(&all_direct_callees);
    for b in &mut emitted_bodies {
        if let Some(attrs) = &mut b.behavior {
            attributes::sanitize_for_emitted_body(attrs, b.effects);
        }
    }
    loop {
        let mut changed = false;
        for i in 0..emitted_bodies.len() {
            let Some(mut caller_attrs) = emitted_bodies[i].behavior.clone() else {
                continue;
            };
            let before = caller_attrs.clone();
            for &j in &direct_callees[i] {
                if let Some(callee_attrs) = &emitted_bodies[j].behavior {
                    caller_attrs.no_trap_or_unwind &= callee_attrs.no_trap_or_unwind;
                    caller_attrs.terminates &= callee_attrs.terminates;
                    caller_attrs.no_free &= callee_attrs.no_free;
                    caller_attrs.no_sync &= callee_attrs.no_sync;
                    if !caller_attrs.no_trap_or_unwind {
                        caller_attrs.degrade_for_runtime_failure_access();
                    } else if callee_attrs.memory == iir::MemoryEffect::Unknown {
                        caller_attrs.memory = iir::MemoryEffect::Unknown;
                    }
                } else {
                    caller_attrs.degrade_for_runtime_failure_access();
                    caller_attrs.terminates = false;
                    caller_attrs.no_free = false;
                    caller_attrs.no_sync = false;
                }
            }
            if caller_attrs != before {
                emitted_bodies[i].behavior = Some(caller_attrs);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (i, b) in emitted_bodies.into_iter().enumerate() {
        let rendered_inputs: Vec<String> = b
            .inputs
            .iter()
            .map(|(decl, slot_opt, layout_hint)| {
                if let Some(rest) = decl.strip_prefix("ptr ") {
                    let param_attrs = slot_opt
                        .and_then(|slot| b.behavior.as_ref()?.pointer_params.get(slot));
                    if param_attrs.is_some() || layout_hint.is_some() {
                        return format!(
                            "{} {rest}",
                            attributes::format_pointer_param_with_layout(param_attrs, *layout_hint)
                        );
                    }
                }
                decl.clone()
            })
            .collect();
        let auto_cold = optimize_inlining
            && !b.compilation_hints.inline_always
            && (b.never_returns
                || (!b.has_normal_return
                    && (b.body.contains("@llvm.trap()")
                        || b.body.contains("inttoptr (i32 1 to ptr)")
                        || b.body.contains("inttoptr (i32 2 to ptr)")
                        || b.body.contains("@flurry_panic_format"))));
        let explicit_hints = b.compilation_hints.format_inline_and_cold(auto_cold);
        let inline_attr = if !explicit_hints.is_empty() {
            explicit_hints
        } else if optimize_inlining && !is_recursive[i] {
            let effective_lines = b
                .body
                .lines()
                .filter(|line| {
                    let t = line.trim();
                    !t.is_empty() && !t.ends_with(':')
                })
                .count();
            let is_leaf =
                all_direct_callees[i].is_empty() && !b.effects.has_external_or_indirect_call;
            let has_x86_vec = body_has_x86_or_vector_ir(&b.prologue, &b.body);
            if (has_x86_vec && effective_lines <= 80)
                || (b.has_simd_array_abi && effective_lines <= 80)
                || (is_leaf && effective_lines <= 24)
            {
                " alwaysinline".to_string()
            } else if ((b.is_scalar && effective_lines <= 64) || effective_lines <= 32)
                && !b.effects.has_external_or_indirect_call
            {
                " inlinehint".to_string()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let attr_suffix = b
            .behavior
            .as_ref()
            .and_then(|attrs| attr_table.intern(attrs))
            .map_or(String::new(), |id| format!(" #{id}"));
        let cc = if b.is_scalar && use_fastcc_scalar {
            "fastcc "
        } else {
            ""
        };
        let _ = write!(
            &mut functions,
            "define internal {cc}{} @{}({}){inline_attr}{attr_suffix} {{\nentry:\n{}{}}}\n\n",
            b.result_llvm,
            b.symbol,
            rendered_inputs.join(", "),
            b.prologue,
            b.body
        );
    }
    dyn_interfaces::emit_dyn_vtables(
        graph,
        dyn_cleanups,
        checked,
        symbol_prefix,
        &mut functions,
        &mut declarations,
        &lambdas,
        &template_identities,
        &mut text_constants,
        attr_table,
        if emit_options.optimization == crate::host::OptimizationLevel::O0 {
            None
        } else {
            Some(bitvec_cache)
        },
        schedule,
        resolved_target_triple,
        safety_contracts,
        emit_options,
        &scalar_promoted,
        fuel,
    )?;
    // Emit only the `_scalar` uniform-ABI wrapper thunks that are actually referenced
    // (root entry, foreign C exports, function pointers, indirect calls, or dyn vtables).
    if !deferred_wrappers.is_empty() {
        let mut referenced_symbols: BTreeSet<String> = BTreeSet::new();
        referenced_symbols.insert(format!("flurry_{symbol_prefix}{root}"));
        if !definition_attributes.is_empty() {
            for (index, instance) in graph.functions.iter().enumerate() {
                if definition_attributes
                    .calling_convention(instance.function.declaration, fuel)
                    .map_err(str::to_owned)?
                    .is_some()
                {
                    referenced_symbols.insert(format!("flurry_{symbol_prefix}{index}"));
                }
            }
        }
        let mut rest = functions.as_str();
        while let Some(pos) = rest.find("@flurry_") {
            rest = &rest[pos + 1..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let sym = &rest[..end];
            if !sym.ends_with("_scalar") {
                referenced_symbols.insert(sym.to_string());
            }
        }
        let cc = if use_fastcc_scalar { "fastcc " } else { "" };
        let elide_unused_wrappers =
            emit_options.optimization != crate::host::OptimizationLevel::O0;
        for w in deferred_wrappers {
            if elide_unused_wrappers && !referenced_symbols.contains(&w.symbol) {
                continue;
            }
            if w.result_ty == Ty::Unit {
                let _ = write!(
                    &mut functions,
                    "define internal {} @{}({}){} {{\nentry:\n  call {cc}void @{}_scalar({})\n  ret {} zeroinitializer\n}}\n\n",
                    w.wrapper_result,
                    w.symbol,
                    w.arguments,
                    w.thunk_inline,
                    w.symbol,
                    w.arguments,
                    w.wrapper_result,
                );
            } else {
                let ty = w.result_ty.llvm();
                let _ = write!(
                    &mut functions,
                    "define internal {} @{}({}){} {{\nentry:\n  %value = call {cc}{ty} @{}_scalar({})\n  %result = insertvalue {} zeroinitializer, {ty} %value, 0\n  ret {} %result\n}}\n\n",
                    w.wrapper_result,
                    w.symbol,
                    w.arguments,
                    w.thunk_inline,
                    w.symbol,
                    w.arguments,
                    w.wrapper_result,
                    w.wrapper_result,
                );
            }
        }
    }
    let Term::Function { parameters, result } = &graph.functions[root].function.signature else {
        unreachable!()
    };
    if !parameters.is_empty()
        || !graph.functions[root].function.env_parameters.is_empty()
        || !effects::row_result(result).0.is_empty()
    {
        return Err("host entry requires a no-argument, effect-free wrapper".into());
    }
    let never_returns = **result == Term::Primitive(P::Never);
    let logical_result = (**result).clone();
    let result = return_repr(graph, result, checked)?;
    // A transparent machine layout does not erase a nominal result's
    // ownership. In particular, newtypes can lower to scalar, string or unit
    // storage and otherwise bypass the structural printer's admission check.
    if matches!(logical_result, Term::Nominal { .. }) {
        return Err("owned nominal values need an entry cleanup adapter; use --discard-result with Copy/Drop protocols".into());
    }
    Ok(EmittedGraphUnit {
        root,
        functions,
        declarations,
        result,
        logical_result,
        never_returns,
    })
}

pub(super) struct BatchedTestInput<'a> {
    pub(super) index: usize,
    pub(super) graph: &'a iir::Package,
    pub(super) schedule: Option<&'a iir::cleanup::Schedule>,
    pub(super) entry: Option<&'a iir::InstanceKey>,
    pub(super) dyn_cleanups: &'a [crate::cleanup::DynCleanup],
    pub(super) error_descriptions: Option<&'a [String]>,
}

pub(super) struct BatchedTestEmission {
    pub(super) ir: Option<String>,
    pub(super) included: Vec<(usize, usize)>,
    pub(super) errors: Vec<(usize, String)>,
    pub(super) standalone: Vec<usize>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_batched_tests(
    inputs: &[BatchedTestInput<'_>],
    fuel: u64,
    checked: bool,
    attributes: &nir::program::DefinitionAttributes,
    safety_contracts: Option<&nir::program::SafetyContracts>,
    emit_options: &crate::host::HostEmitOptions,
) -> Result<BatchedTestEmission, String> {
    let mut resolved_target_triple: Option<Option<String>> = None;
    let mut attr_table = attributes::AttributeTable::default();
    let mut bitvec_cache = bitvec_opt::SynthesisCache::new();
    let mut errors = Vec::new();
    let mut standalone = Vec::new();

    struct PendingUnit<'a> {
        slot: usize,
        input: &'a BatchedTestInput<'a>,
        prefix: String,
        unit: EmittedGraphUnit,
        runner: String,
        fuel: usize,
    }

    let mut pending: Vec<PendingUnit<'_>> = Vec::with_capacity(inputs.len());
    let mut expected_target: Option<Option<nir::target::TargetData>> = None;

    for input in inputs {
        let mut unit_fuel = crate::host::host_budget(fuel)?;
        let slot = pending.len();
        let prefix = format!("t{slot}_");
        let mut unit = match emit_graph_unit(
            input.graph,
            &mut unit_fuel,
            checked,
            input.schedule,
            input.entry,
            input.dyn_cleanups,
            &prefix,
            &mut resolved_target_triple,
            &mut attr_table,
            &mut bitvec_cache,
            attributes,
            safety_contracts,
            emit_options,
        ) {
            Ok(unit) => unit,
            Err(err) => {
                errors.push((input.index, err));
                continue;
            }
        };
        if unit.never_returns {
            errors.push((input.index, "host test entry cannot return Never".into()));
            continue;
        }
        let runner = match entry::batched_test_unit(
            slot,
            unit.root,
            &prefix,
            &unit.result,
            checked,
            input.error_descriptions,
            &mut unit_fuel,
        ) {
            Ok(runner) => runner,
            Err(err) => {
                errors.push((input.index, err));
                continue;
            }
        };
        if checked || input.error_descriptions.is_some() {
            unit.declarations
                .insert("declare i32 @dprintf(i32, ptr, ...)".into());
        }
        if let Some(target) = expected_target {
            if target != input.graph.target {
                standalone.push(input.index);
                continue;
            }
        } else {
            expected_target = Some(input.graph.target);
        }
        pending.push(PendingUnit {
            slot,
            input,
            prefix,
            unit,
            runner,
            fuel: unit_fuel,
        });
    }

    if pending.is_empty() {
        return Ok(BatchedTestEmission {
            ir: None,
            included: Vec::new(),
            errors,
            standalone,
        });
    }

    // Filter out any units that fail foreign C ABI admission before assembling
    // the shared module, isolating cross-test symbol conflicts to standalone runs.
    let mut active_indices: Vec<usize> = (0..pending.len()).collect();
    let mut c_exports = String::new();
    if !attributes.is_empty() {
        let has_c_frame_depth = pending.iter().any(|p| {
            p.unit
                .declarations
                .iter()
                .any(|d| d.contains("@flurry_c_frame_depth"))
        });
        let mut base_published = BTreeSet::new();
        for p in &pending {
            for decl in &p.unit.declarations {
                for line in decl.lines() {
                    if (line.starts_with("define ")
                        || line.starts_with("declare ")
                        || line.starts_with('@'))
                        && let Some((_, tail)) = line.split_once('@')
                    {
                        base_published
                            .insert(tail.split(['(', ' ', '=']).next().unwrap().to_owned());
                    }
                }
            }
        }
        for sym in [
            "llvm.trap",
            "printf",
            "putchar",
            "fflush",
            "main",
            "flurry_output_failed",
            "flurry_output_record",
            "flurry_output_char",
            "flurry_output_prefix",
            "flurry_output_finish",
            "flurry_task_init",
            "flurry_task_cancel",
            "flurry_task_poll",
            "flurry_task_pool",
        ] {
            base_published.insert(sym.to_owned());
        }
        let mut exported_decls = BTreeSet::new();
        let mut published_names = base_published;
        let mut kept = Vec::with_capacity(pending.len());
        for (idx, p) in pending.iter_mut().enumerate() {
            let mut trial_exported = exported_decls.clone();
            let mut trial_names = published_names.clone();
            let mut trial_buf = if has_c_frame_depth {
                String::from("; @flurry_c_frame_depth\n")
            } else {
                String::new()
            };
            match control::export_c_entries_prefixed(
                p.input.graph,
                attributes,
                &mut trial_buf,
                checked,
                &p.prefix,
                &mut resolved_target_triple,
                Some(&mut trial_exported),
                Some(&mut trial_names),
                &mut p.fuel,
            ) {
                Ok(()) => {
                    if has_c_frame_depth {
                        if let Some(rest) = trial_buf.strip_prefix("; @flurry_c_frame_depth\n") {
                            c_exports.push_str(rest);
                        }
                    } else {
                        c_exports.push_str(&trial_buf);
                    }
                    exported_decls = trial_exported;
                    published_names = trial_names;
                    kept.push(idx);
                }
                Err(err) if err.starts_with("conflicting host foreign ABI symbol ") => {
                    standalone.push(p.input.index);
                }
                Err(err) => {
                    errors.push((p.input.index, err));
                }
            }
        }
        active_indices = kept;
    }

    if active_indices.is_empty() {
        return Ok(BatchedTestEmission {
            ir: None,
            included: Vec::new(),
            errors,
            standalone,
        });
    }

    let mut shared_declarations = BTreeSet::new();
    let mut unit_local_declarations: Vec<Vec<String>> = Vec::with_capacity(active_indices.len());
    let mut est_functions_len = 0usize;
    let mut active_slots = Vec::with_capacity(active_indices.len());
    let mut included = Vec::with_capacity(active_indices.len());
    for (arg_idx, &p_idx) in active_indices.iter().enumerate() {
        let p = &pending[p_idx];
        let mut local_decls = Vec::new();
        for decl in &p.unit.declarations {
            // Declarations mentioning this unit's `t{slot}_` prefix (e.g. outlined
            // effect handlers/closures or predicate diagnostics) belong only to this
            // unit so parallel CGU splitting does not leak cross-unit symbols into
            // sibling units or the dispatch module.
            if decl.contains(&p.prefix) {
                est_functions_len += decl.len() + 1;
                local_decls.push(decl.clone());
            } else {
                shared_declarations.insert(decl.clone());
            }
        }
        unit_local_declarations.push(local_decls);
        est_functions_len += p.unit.functions.len() + p.runner.len();
        active_slots.push(p.slot);
        included.push((arg_idx, p.input.index));
    }

    let mut shared_fuel = crate::host::host_budget(fuel)?;
    let shared_test_consts = entry::batched_test_shared_constants(checked, &mut shared_fuel)?;
    let dispatch_main = entry::batched_test_dispatch_main(&active_slots);
    let attr_defs = attr_table.render_declarations();
    let est_decl_len: usize = shared_declarations.iter().map(|d| d.len() + 1).sum();

    let mut module = String::with_capacity(
        est_functions_len
            + est_decl_len
            + shared_test_consts.len()
            + dispatch_main.len()
            + c_exports.len()
            + attr_defs.len()
            + 4096,
    );
    module.push_str(
        "; Flurry native host module\nsource_filename = \"flurry-host\"\ndeclare void @llvm.trap()\ndeclare i32 @printf(ptr, ...)\n",
    );
    module.push_str(include_str!("output.ll"));
    if let Some(Some(target)) = expected_target {
        use std::fmt::Write;
        let _ = writeln!(
            &mut module,
            "!flurry.target = !{{!0}}\n!0 = !{{i32 {}}}",
            target.pointer_bits()
        );
    }
    if checked {
        module.push_str(include_str!("llvm/task_context.ll"));
    }
    for declaration in shared_declarations {
        module.push_str(&declaration);
        module.push('\n');
    }
    let emit_cgu_markers = active_indices.len() >= 2 && c_exports.is_empty();
    module.push_str(&shared_test_consts);
    if emit_cgu_markers {
        module.push_str("; flurry-cgu:header-end\n");
    }
    for (&p_idx, local_decls) in active_indices.iter().zip(&unit_local_declarations) {
        let p = &pending[p_idx];
        if emit_cgu_markers {
            use std::fmt::Write;
            let _ = writeln!(&mut module, "; flurry-cgu:unit {}", p.slot);
        }
        for decl in local_decls {
            module.push_str(decl);
            module.push('\n');
        }
        module.push_str(&p.unit.functions);
        module.push_str(&p.runner);
    }
    if emit_cgu_markers {
        module.push_str("; flurry-cgu:dispatch\n");
    }
    module.push_str(&dispatch_main);
    module.push_str(&c_exports);
    if emit_cgu_markers {
        module.push_str("; flurry-cgu:attrs\n");
    }
    module.push_str(&attr_defs);

    Ok(BatchedTestEmission {
        ir: Some(module),
        included,
        errors,
        standalone,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_with_entry_mode_for_target_and_contracts(
    graph: &iir::Package,
    mut fuel: usize,
    checked: bool,
    schedule: Option<&iir::cleanup::Schedule>,
    entry: Option<&iir::InstanceKey>,
    dyn_cleanups: &[crate::cleanup::DynCleanup],
    mode: EntryMode,
    attributes: &nir::program::DefinitionAttributes,
    target_triple: Option<&str>,
    safety_contracts: Option<&nir::program::SafetyContracts>,
    emit_options: &crate::host::HostEmitOptions,
) -> Result<String, String> {
    let _timing = crate::timings::phase("llvm_emit_ir");
    let mut resolved_target_triple = target_triple.map(|t| Some(t.to_owned()));
    let mut attr_table = attributes::AttributeTable::default();
    let mut bitvec_cache = bitvec_opt::SynthesisCache::new();
    let EmittedGraphUnit {
        root,
        functions,
        mut declarations,
        result,
        logical_result,
        never_returns,
    } = emit_graph_unit(
        graph,
        &mut fuel,
        checked,
        schedule,
        entry,
        dyn_cleanups,
        "",
        &mut resolved_target_triple,
        &mut attr_table,
        &mut bitvec_cache,
        attributes,
        safety_contracts,
        emit_options,
    )?;
    let logical_result = &logical_result;
    let attr_defs = attr_table.render_declarations();
    let mut finish_module = |mut module: String, fuel: &mut usize| -> Result<String, String> {
        control::export_c_entries(
            graph,
            attributes,
            &mut module,
            checked,
            &mut resolved_target_triple,
            fuel,
        )?;
        module.push_str(&attr_defs);
        Ok(module)
    };
    if matches!(mode, EntryMode::TestErrorTag { .. })
        || (checked && matches!(mode, EntryMode::TestVoid))
    {
        declarations.insert("declare i32 @dprintf(i32, ptr, ...)".into());
    }
    let decl_len: usize = declarations.iter().map(|d| d.len() + 1).sum();
    let mut module = String::with_capacity(functions.len() + decl_len + attr_defs.len() + 4096);
    module.push_str(
        "; Flurry native host module\nsource_filename = \"flurry-host\"\ndeclare void @llvm.trap()\ndeclare i32 @printf(ptr, ...)\n",
    );
    module.push_str(include_str!("output.ll"));
    if let Some(target) = graph.target {
        use std::fmt::Write;
        let _ = writeln!(
            &mut module,
            "!flurry.target = !{{!0}}\n!0 = !{{i32 {}}}",
            target.pointer_bits()
        );
    }
    if checked {
        module.push_str(include_str!("llvm/task_context.ll"));
        let packet = control::packet(&result).llvm();
        // Scheduling is a cancellation point before the root owns arguments or locals.
        use std::fmt::Write;
        let _ = write!(
            &mut module,
            "define {packet} @flurry_task_entry(ptr nonnull %task) {{\nentry:\n  %ctrl = call ptr @flurry_task_poll(ptr %task)\n  %ready = icmp eq ptr %ctrl, null\n  br i1 %ready, label %start, label %cancel, {}\ncancel:\n  %stopped = insertvalue {packet} zeroinitializer, ptr %ctrl, 1\n  ret {packet} %stopped\nstart:\n  %result = call {packet} @flurry_{root}(ptr %task)\n  ret {packet} %result\n}}\n\n",
            control::LIKELY
        );
        if matches!(mode, EntryMode::Display | EntryMode::Silent) {
            let ret = if never_returns {
                "unreachable".into()
            } else if result == Ty::Unit {
                "ret void".into()
            } else {
                format!(
                    "%value = extractvalue {packet} %result, 0\n  ret {} %value",
                    result.llvm()
                )
            };
            let _ = write!(
                &mut module,
                "define internal {} @flurry_entry() {{\nentry:\n  %task = alloca %flurry.task\n  call void @flurry_task_init(ptr %task, ptr null)\n  %result = call {packet} @flurry_task_entry(ptr %task)\n  %ctrl = extractvalue {packet} %result, 1\n  %ok = icmp eq ptr %ctrl, null\n  br i1 %ok, label %complete, label %unhandled, {}\nunhandled:\n  call void @llvm.trap()\n  unreachable\ncomplete:\n  {ret}\n}}\n\n",
                result.llvm(),
                control::LIKELY
            );
        }
    }
    for declaration in declarations {
        module.push_str(&declaration);
        module.push('\n');
    }
    if never_returns && matches!(mode, EntryMode::TestVoid | EntryMode::TestErrorTag { .. }) {
        return Err("host test entry cannot return Never".into());
    }
    if never_returns {
        module.push_str(&functions);
        let target = if checked {
            "flurry_entry".to_string()
        } else {
            format!("flurry_{root}")
        };
        module.push_str(&format!(
            "define i32 @main() {{\nentry:\n  call void @{target}()\n  unreachable\n}}\n"
        ));
        return finish_module(module, &mut fuel);
    }
    match mode {
        EntryMode::TestVoid => {
            module.push_str(&functions);
            module.push_str(&entry::test_main(root, &result, checked, None, &mut fuel)?);
            return finish_module(module, &mut fuel);
        }
        EntryMode::TestErrorTag { error_descriptions } => {
            module.push_str(&functions);
            module.push_str(&entry::test_main(
                root,
                &result,
                checked,
                Some(&error_descriptions),
                &mut fuel,
            )?);
            return finish_module(module, &mut fuel);
        }
        EntryMode::Silent => {
            if !checked || result != Ty::Unit {
                return Err("silent host entry requires a checked void adapter".into());
            }
            module.push_str(&functions);
            module.push_str(
                "define i32 @main() {\nentry:\n  call void @flurry_entry()\n  ret i32 0\n}\n",
            );
            return finish_module(module, &mut fuel);
        }
        EntryMode::Display => {}
    }
    if matches!(
        result,
        Ty::Record(_) | Ty::PackedRecord(_) | Ty::ErrorResult(_)
    ) || matches!(logical_result, Term::Tuple(_))
        || graph
            .normal_forms
            .iter()
            .any(|head| head.tuple_elements(logical_result).is_some())
    {
        module.push_str(&functions);
        let target = if checked {
            "flurry_entry".to_string()
        } else {
            format!("flurry_{root}")
        };
        module.push_str(&entry::product_main(
            graph,
            logical_result,
            &result,
            &target,
            checked,
            &mut fuel,
        )?);
        return finish_module(module, &mut fuel);
    }
    if matches!(result, Ty::String | Ty::Symbol) {
        let printer = if result == Ty::Symbol {
            "flurry_print_symbol"
        } else {
            "flurry_print_string"
        };
        module.push_str(&functions);
        module.push_str(include_str!("print_string.ll"));
        let target = if checked {
            "flurry_entry".to_string()
        } else {
            format!("flurry_{root}")
        };
        module.push_str(&format!("define i32 @main() {{\nentry:\n  %value = call {{ ptr, i64 }} @{target}()\n  call void @{printer}({{ ptr, i64 }} %value)\n  call i32 @flurry_output_char(i32 10)\n  %status = call i32 @flurry_output_finish()\n  ret i32 %status\n}}\n"));
        return finish_module(module, &mut fuel);
    }
    let (format, body) = match result {
        Ty::Unit => (
            "(unit)\n",
            format!(
                "  call void @flurry_{root}()\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format)\n"
            ),
        ),
        Ty::Bool => {
            module.push_str("@bool_true = private constant [5 x i8] c\"true\\00\"\n@bool_false = private constant [6 x i8] c\"false\\00\"\n");
            (
                "(bool %s)\n",
                format!(
                    "  %value = call i1 @flurry_{root}()\n  %text = select i1 %value, ptr @bool_true, ptr @bool_false\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format, ptr %text)\n"
                ),
            )
        }
        Ty::Float16 | Ty::BFloat16 => {
            let format = if result == Ty::Float16 {
                "(float16 (bits %04x))\n"
            } else {
                "(bfloat16 (bits %04x))\n"
            };
            (
                format,
                format!(
                    "  %value = call {} @flurry_{root}()\n  %bits = {}\n  %wide = zext i16 %bits to i32\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format, i32 %wide)\n",
                    result.llvm(),
                    if result == Ty::BFloat16 {
                        "or i16 %value, 0".to_owned()
                    } else {
                        format!("bitcast {} %value to i16", result.llvm())
                    }
                ),
            )
        }
        Ty::Float32 | Ty::Float64 => {
            let (bits, format) = if result == Ty::Float32 {
                (32, "(float32 (bits %08x))\n")
            } else {
                (64, "(float64 (bits %016llx))\n")
            };
            (
                format,
                format!(
                    "  %value = call {} @flurry_{root}()\n  %bits = bitcast {} %value to i{bits}\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format, i{bits} %bits)\n",
                    result.llvm(),
                    result.llvm()
                ),
            )
        }
        Ty::Int(32, false) if *logical_result == Term::Primitive(P::Char) => (
            "(char %u)\n",
            format!(
                "  %value = call i32 @flurry_{root}()\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format, i32 %value)\n"
            ),
        ),
        Ty::Int(0, false) => (
            "(unsigned-integer 0)\n",
            format!(
                "  call {{}} @flurry_{root}()\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format)\n"
            ),
        ),
        Ty::Int(128, signed) => {
            module.push_str(include_str!("print_i128.ll"));
            (
                if signed {
                    "(signed-integer %s)\n"
                } else {
                    "(unsigned-integer %s)\n"
                },
                format!(
                    "  %buffer = alloca [41 x i8]\n  %value = call i128 @flurry_{root}()\n  %text = call ptr @flurry_decimal_i128(i128 %value, i1 {signed}, ptr %buffer)\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format, ptr %text)\n"
                ),
            )
        }
        Ty::Int(bits, signed) if bits > 64 && bits <= bits::MAX_BIT_WIDTH => {
            module.push_str(include_str!("print_big_integer.ll"));
            module.push_str(&decimal::definition(bits, &mut fuel)?);
            (
                if signed {
                    "(signed-integer %s)\n"
                } else {
                    "(unsigned-integer %s)\n"
                },
                format!(
                    "  %buffer = alloca [{} x i8]\n  %value = call i{bits} @flurry_{root}()\n  %text = call ptr @flurry_decimal_i{bits}(i{bits} %value, i1 {signed}, ptr %buffer)\n  %output_write = call i32 (ptr, ...) @printf(ptr @result_format, ptr %text)\n",
                    decimal::buffer_size(bits)
                ),
            )
        }
        Ty::Int(bits, signed) if bits <= 64 => {
            let extension = if bits < 64 {
                format!(
                    "  %wide = {} i{bits} %value to i64\n",
                    if signed { "sext" } else { "zext" }
                )
            } else {
                String::new()
            };
            (
                if signed {
                    "(signed-integer %lld)\n"
                } else {
                    "(unsigned-integer %llu)\n"
                },
                format!(
                    "  %value = call i{bits} @flurry_{root}()\n{extension}  %output_write = call i32 (ptr, ...) @printf(ptr @result_format, i64 %{})\n",
                    if bits < 64 { "wide" } else { "value" }
                ),
            )
        }
        _ => {
            return Err("host entry result printer does not support this representation".into());
        }
    };
    let escaped = format
        .bytes()
        .map(|b| {
            if b == b'\n' {
                "\\0A".into()
            } else {
                (b as char).to_string()
            }
        })
        .collect::<String>();
    module.push_str(&format!(
        "@result_format = private constant [{} x i8] c\"{escaped}\\00\"\n\n",
        format.len() + 1
    ));
    module.push_str(&functions);
    let body = if checked {
        body.replace(&format!("@flurry_{root}()"), "@flurry_entry()")
    } else {
        body
    };
    module.push_str(&format!(
        "define i32 @main() {{\nentry:\n{body}  call void @flurry_output_record(i32 %output_write)\n  %status = call i32 @flurry_output_finish()\n  ret i32 %status\n}}\n"
    ));
    finish_module(module, &mut fuel)
}

fn literal_value(literal: &Literal, ty: Ty) -> Result<Value, String> {
    let text = match literal {
        Literal::Float16(bits) => format!("bitcast (i16 {bits} to half)"),
        Literal::BFloat16(bits) => bits.to_string(),
        Literal::Float32(bits) => format!("bitcast (i32 {bits} to float)"),
        Literal::Float64(bits) => format!("bitcast (i64 {bits} to double)"),
        Literal::BitVec { width: 0, .. } => "zeroinitializer".into(),
        Literal::BitVec { width, words } if *width <= bits::MAX_BIT_WIDTH as usize => {
            bits::decimal_words(words)
        }
        Literal::Bool(b) => b.to_string(),
        Literal::SignedInteger(n) => n.to_string(),
        Literal::UnsignedInteger(n) => n.to_string(),
        Literal::Char(c) => (*c as u32).to_string(),
        _ => return Err("host literal is not implemented".into()),
    };

    Ok(Value { ty, text })
}

/// Admit only cleanup programs whose Invoke responsibilities are lowered at
/// supported sites. Release-only storage may live until the LLVM function ends;
/// ownership verification has already ruled out use after transfer/release.
pub(super) fn validate_cleanup(
    graph: &iir::Package,
    schedule: &iir::cleanup::Schedule,
    fuel: &mut usize,
) -> Result<(), String> {
    use iir::cleanup::Step;
    for alias in &schedule.aliases {
        cleanup::validate_alias(schedule, alias, fuel)?;
        if let Some(iir::cleanup::ContextKey::Function { callee, .. }) = alias.context.last() {
            *fuel = fuel
                .checked_sub(graph.functions.len())
                .ok_or("host cleanup alias graph budget exhausted")?;
            if graph.function(callee).is_none() {
                return Err("host cleanup alias callee is absent from the graph".into());
            }
        }
    }
    let mut representations = Vec::new();
    for function in &schedule.functions {
        for (program, source, boundary) in function
            .sites
            .iter()
            .flat_map(|site| {
                site.actions
                    .iter()
                    .map(move |action| (&action.program, site.source, Some(site.boundary)))
            })
            .chain(
                function
                    .discards
                    .iter()
                    .map(|discard| (&discard.program, discard.source, None)),
            )
        {
            let direct = cleanup::has_invoke(&program.steps)
                && cleanup::admitted_direct_program(graph, schedule, function, program, fuel);
            let mut pending: Vec<_> = program.steps.iter().collect();
            while let Some(step) = pending.pop() {
                *fuel = fuel
                    .checked_sub(1)
                    .ok_or("host cleanup admission budget exhausted")?;
                match step {
                    Step::Release { ty, .. } => {
                        // An error-only result retains its impossible success
                        // alternative in the logical cleanup tree. Releasing
                        // that Never leaf is bookkeeping, not materializing a
                        // Never value. Actual program/owner storage still goes
                        // through repr below, and Invoke is checked separately.
                        if *ty != Term::Primitive(P::Never) {
                            representations.push(ty);
                        }
                    }
                    Step::IfConstructed { steps, .. } => pending.extend(steps),
                    Step::Switch { branches, .. } => pending.extend(branches.iter().flatten()),
                    Step::Select { cases } => {
                        pending.extend(cases.iter().flat_map(|case| &case.steps))
                    }
                    Step::Invoke { method, .. } if !direct => {
                        // Preserve the actual closure scheduling failure instead
                        // of disguising it as missing destructor lowering.
                        if let Some(index) = function.context.iter().rposition(|context| {
                            matches!(context, iir::cleanup::ContextKey::Closure { .. })
                        }) {
                            let node = closures::definition(
                                graph,
                                schedule,
                                function,
                                &function.context[..=index],
                                fuel,
                            )?;
                            closures::schedules_for(graph, schedule, node, fuel)?;
                        }
                        return Err(format!(
                            "host destructor invocation is not implemented: {method}; cleanup cannot be discarded; at {}..{} ({}) in {}",
                            source.start,
                            source.end,
                            boundary
                                .map_or_else(|| "discard".into(), |boundary| boundary.to_string()),
                            function.instance
                        ));
                    }
                    Step::Invoke { env_arguments, .. } => {
                        for env_arg in env_arguments {
                            representations.push(&env_arg.ty);
                        }
                    }
                    Step::DropTraitObject { .. } => {}
                }
            }
            representations.push(&program.ty);
        }
    }
    for ty in representations {
        repr(graph, ty, true)?;
    }
    Ok(())
}

#[cfg(test)]
mod output_status_tests {
    use crate::host::{OptimizationLevel, Toolchain};

    #[test]
    fn native_output_status_retains_early_errors_after_later_success() {
        for optimization in [OptimizationLevel::O0, OptimizationLevel::O3] {
            for (character, prefix, flush, expected) in [
                (65, 3, 0, 0),
                (-1, 3, 0, 1),
                (65, -1, 0, 1),
                (65, 3, -1, 1),
                (-1, -1, -1, 1),
            ] {
                // Inject independent stdio outcomes, including a successful
                // later write and flush after an immediate failure.
                let runtime = include_str!("output.ll")
                    .replace(
                        "declare i32 @putchar(i32)",
                        "define i32 @putchar(i32 %value) { ret i32 %value }",
                    )
                    .replace(
                        "declare i32 @fflush(ptr)",
                        &format!("define i32 @fflush(ptr %stream) {{ ret i32 {flush} }}"),
                    );
                let ir = format!(
                    r#"
                    define i32 @printf(ptr %format, ...) {{ ret i32 {prefix} }}
                    {runtime}
                    define i32 @main() {{
                      call i32 @flurry_output_char(i32 {character})
                      call void @flurry_output_prefix(ptr null)
                      call i32 @flurry_output_char(i32 66)
                      %status = call i32 @flurry_output_finish()
                      %correct = icmp eq i32 %status, {expected}
                      %exit = select i1 %correct, i32 0, i32 1
                      ret i32 %exit
                    }}
                "#
                );
                let output = Toolchain {
                    optimization,
                    ..Toolchain::default()
                }
                .execute_test_ir(&ir)
                .unwrap();
                assert!(
                    output.status.success(),
                    "{character}/{prefix}/{flush}: {output:?}"
                );
                assert!(output.stdout.is_empty());
                assert!(output.stderr.is_empty());
            }
        }
    }
}

#[cfg(test)]
mod recursive_layout_tests {
    use super::*;

    #[test]
    fn pointer_edges_break_layout_recursion_but_value_edges_do_not() {
        let declaration = nir::DeclarationId {
            package: 0,
            local: 1,
        };
        let node = Term::Nominal {
            declaration,
            arguments: vec![],
        };
        let make_graph = |field| iir::Package {
            nominals: vec![iir::NominalInstance {
                ty: node.clone(),
                definition: iir::NominalDefinition::Struct(nir::program::Struct {
                    declaration,
                    name: "Node".into(),
                    parameter_types: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    fields: vec![("next".into(), field)],
                    packed: nir::program::PackedMode::None,
                }),
            }],
            ..Default::default()
        };
        let pointer = Term::Pointer(Box::new(node.clone()));
        let graph = make_graph(pointer.clone());
        assert_eq!(repr(&graph, &node, true).unwrap().llvm(), "{ ptr }");
        assert_eq!(repr(&graph, &pointer, true).unwrap().llvm(), "ptr");
        assert!(
            repr(&graph, &pointer, false)
                .unwrap_err()
                .contains("resource verification")
        );
        let graph = make_graph(node.clone());
        assert!(
            repr(&graph, &node, true)
                .unwrap_err()
                .contains("nesting budget")
        );
    }
}

#[cfg(test)]
mod layout_budget_tests {
    use super::*;

    fn doubling_graph(depth: u32) -> (iir::Package, Term) {
        let mut graph = iir::Package::default();
        let mut ty = Term::Primitive(P::Bool);
        for local in 0..depth {
            let declaration = nir::DeclarationId { package: 0, local };
            let next = Term::Nominal {
                declaration,
                arguments: vec![],
            };
            graph.nominals.push(iir::NominalInstance {
                ty: next.clone(),
                definition: iir::NominalDefinition::Struct(nir::program::Struct {
                    declaration,
                    name: format!("Level{local}"),
                    parameter_types: vec![],
                    capabilities: vec![],
                    requirements: vec![],
                    type_parameters: vec![],
                    fields: vec![("left".into(), ty.clone()), ("right".into(), ty)],
                    packed: nir::program::PackedMode::None,
                }),
            });
            ty = next;
        }
        (graph, ty)
    }

    #[test]
    fn shallow_nominal_dag_cannot_expand_without_a_node_limit() {
        let (graph, ty) = doubling_graph(20);
        assert_eq!(graph.nominals.len(), 20);
        assert!(repr(&graph, &ty, true).unwrap_err().contains("node budget"));
        // Opaque pointer representation must not expand the large pointee.
        assert_eq!(
            repr(&graph, &Term::Pointer(Box::new(ty)), true).unwrap(),
            Ty::Pointer
        );
        let (graph, ty) = doubling_graph(8);
        assert!(
            repr_at(&graph, &ty, 0, true, &mut 510)
                .unwrap_err()
                .contains("node budget")
        );
        let mut remaining = 511;
        let layout = repr_at(&graph, &ty, 0, true, &mut remaining).unwrap();
        assert_eq!(remaining, 0);
        assert_eq!(layout.llvm().matches("i1").count(), 256);
    }

    #[test]
    fn sibling_layouts_share_budget_in_products_closures_and_sums() {
        let graph = iir::Package::default();
        let boolean = Term::Primitive(P::Bool);
        let signature = Term::Function {
            parameters: vec![],
            result: Box::new(boolean.clone()),
        };
        for (ty, cost) in [
            (Term::Tuple(vec![boolean.clone(), boolean.clone()]), 3),
            (
                Term::Record(vec![
                    ("a".into(), boolean.clone()),
                    ("b".into(), boolean.clone()),
                ]),
                3,
            ),
            (
                Term::Closure {
                    environment: vec![boolean.clone(), boolean.clone()],
                    signature: Box::new(signature),
                },
                4,
            ),
            (
                Term::ErrorResult {
                    errors: vec![boolean.clone()],
                    result: Box::new(boolean.clone()),
                },
                3,
            ),
        ] {
            assert!(
                repr_at(&graph, &ty, 0, true, &mut { cost - 1 })
                    .unwrap_err()
                    .contains("node budget")
            );
            let mut remaining = cost;
            repr_at(&graph, &ty, 0, true, &mut remaining).unwrap();
            assert_eq!(remaining, 0);
        }
        let definition = nir::program::Enum {
            is_intrinsic: false,
            parameter_types: vec![],
            capabilities: vec![],
            requirements: vec![],
            type_parameters: vec![],
            declaration: nir::DeclarationId {
                package: 0,
                local: 0,
            },
            name: "Choice".into(),
            groups: vec![],
            encoding: None,
            symbol_encoding: None,
            variants: vec![
                nir::program::Variant {
                    name: "none".into(),
                    shape: nir::program::VariantShape::Unit,
                    fields: vec![],
                },
                nir::program::Variant {
                    name: "some".into(),
                    shape: nir::program::VariantShape::Tuple,
                    fields: vec![boolean],
                },
            ],
        };
        assert!(
            enums::EnumLayout::build(&graph, &definition, 0, true, &mut 2)
                .unwrap_err()
                .contains("node budget")
        );
        let mut remaining = 3;
        enums::EnumLayout::build(&graph, &definition, 0, true, &mut remaining).unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn abi_calling_convention_maps_standard_platform_conventions() {
        use nir::program::CallingConvention;
        let t64 = nir::target::TargetData::new(64).ok();
        let t32 = nir::target::TargetData::new(32).ok();
        assert_eq!(abi_calling_convention(CallingConvention::C, t64), "");
        assert_eq!(
            abi_calling_convention(CallingConvention::Stdcall, t32),
            "x86_stdcallcc "
        );
        assert_eq!(
            abi_calling_convention(CallingConvention::Win64, t64),
            "win64cc "
        );
        assert_eq!(
            abi_calling_convention(CallingConvention::Sysv64, t64),
            "x86_64_sysvcc "
        );
        assert_eq!(abi_calling_convention(CallingConvention::System, t64), "");
        assert_eq!(
            abi_calling_convention_for_triple(
                CallingConvention::System,
                t32,
                Some("i686-pc-windows-msvc"),
            ),
            "x86_stdcallcc "
        );
        assert_eq!(
            abi_calling_convention_for_triple(
                CallingConvention::System,
                t32,
                Some("i686-pc-linux-gnu"),
            ),
            ""
        );
    }

    #[test]
    fn structured_emitted_effects_ignore_trap_and_volatile_in_string_literals() {
        use iir::{BehaviorAttributes, FunctionInstance, InstanceKey, MemoryEffect};
        let source = nir::program::SourceRange { start: 1, end: 10 };
        let decl = nir::DeclarationId {
            package: 1,
            local: 0,
        };
        let str_ty = Term::Primitive(P::Str);
        let sig = Term::Function {
            parameters: vec![],
            result: Box::new(str_ty.clone()),
        };
        let func = Function {
            interface: nir::program::FunctionDeclaration {
                source,
                declaration: decl,
                name: "literal_only".into(),
                phase: nir::program::FunctionPhase::Runtime,
                inline: false,
                pure: true,
                is_unsafe: false,
                type_parameters: vec![],
                parameters: vec![],
                env_parameters: vec![],
                defaults: vec![],
                requirements: vec![],
                capabilities: vec![],
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                entry_snapshots: vec![],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                signature: sig,
            },
            body: Expr {
                source,
                ty: str_ty,
                kind: K::Literal(Literal::String(
                    "call void @llvm.trap() load volatile".into(),
                )),
            },
            runtime_deliveries: Default::default(),
        };
        let graph = iir::Package {
            roots: vec![InstanceKey {
                declaration: decl,
                arguments: vec![].into(),
            }],
            functions: vec![FunctionInstance {
                key: InstanceKey {
                    declaration: decl,
                    arguments: vec![].into(),
                },
                function: func,
                behavior: Some(BehaviorAttributes {
                    memory: MemoryEffect::None,
                    terminates: true,
                    no_trap_or_unwind: true,
                    no_free: true,
                    no_sync: true,
                    pointer_params: vec![],
                }),
                callsite_behaviors: vec![],
                separated_params: vec![],
            }],
            ..Default::default()
        };
        let ir = emit(&graph, 100_000, false, None, None).unwrap();
        assert!(
            ir.contains("nounwind willreturn nosync nofree memory(none) speculatable"),
            "string literal content must not falsely downgrade emitted behavior attributes:\n{ir}"
        );
    }

    #[test]
    fn layer2_emitted_effects_strip_pure_attrs_for_opaque_calls_and_control_returns() {
        use iir::{BehaviorAttributes, MemoryEffect};

        let make_p5 = || BehaviorAttributes {
            memory: MemoryEffect::None,
            terminates: true,
            no_trap_or_unwind: true,
            no_free: true,
            no_sync: true,
            pointer_params: vec![],
        };

        let assert_stripped = |attrs: &BehaviorAttributes, label: &str| {
            let rendered = attributes::format_tokens(attrs);
            assert!(
                !rendered.contains("memory(none)")
                    && !rendered.contains("speculatable")
                    && !rendered.contains("nounwind"),
                "{label} must strip memory(none)/speculatable/nounwind, got `{rendered}`"
            );
        };

        let graph = iir::Package {
            target: Some(nir::target::TargetData::new(64).unwrap()),
            ..Default::default()
        };
        let lambdas = BTreeMap::new();
        let template_identities = callables::TemplateIdentities::default();
        let mut text_constants = strings::TextConstants::default();
        let mut fuel = 100_000usize;
        fn make_emitter<'a>(
            graph: &'a iir::Package,
            lambdas: &'a BTreeMap<usize, usize>,
            template_identities: &'a callables::TemplateIdentities<'a>,
            declarations: &'a mut BTreeSet<String>,
            text_constants: &'a mut strings::TextConstants,
            fuel: &'a mut usize,
            triple: Option<&str>,
        ) -> Emitter<'a> {
            Emitter {
                graph,
                cleanup: None,
                schedules: None,
                resource_unwinds: vec![],
                checked: true,
                function: None,
                function_instance: None,
                symbol_prefix: "",
                closure_body: None,
                failure_result: Some(Ty::Unit),
                effects: vec![],
                effect_resume: None,
                capturing_resume: None,
                native_return: None,
                loop_destinations: Default::default(),
                outlined_return: None,
                outlined_loops: BTreeMap::new(),
                outlined_outer_locals: BTreeSet::new(),
                lambdas,
                template_identities,
                locals: BTreeMap::new(),
                ssa_eligible: BTreeSet::new(),
                ssa_locals: BTreeMap::new(),
                nan_oblivious_locals: BTreeSet::new(),
                unnormalized_float_node: None,
                live: BTreeMap::new(),
                temporaries: BTreeMap::new(),
                temporary_live: BTreeMap::new(),
                prepared: BTreeMap::new(),
                receipt_paths: vec![],
                pattern_orders: BTreeMap::new(),
                temporary_fields: BTreeMap::new(),
                loops: BTreeMap::new(),
                prologue: String::new(),
                body: String::new(),
                emitted_effects: attributes::EmittedBodyEffects::default(),
                has_control_escape: false,
                has_normal_return: false,
                unified_return: None,
                use_fastcc_scalar: false,
                scalar_promoted: None,
                target_triple: triple.map(|t| Some(t.to_owned())),
                declarations,
                text_constants,
                attr_table: None,
                bitvec_cache: None,
                safety_contracts: None,
                emit_assumes: true,
                serial: 0,
                terminated: false,
                fuel,
            }
        }

        // 1. @dprintf call via report_predicate_failure
        {
            let mut declarations = BTreeSet::new();
            let mut e = make_emitter(
                &graph,
                &lambdas,
                &template_identities,
                &mut declarations,
                &mut text_constants,
                &mut fuel,
                Some("x86_64-pc-linux-gnu"),
            );
            e.report_predicate_failure(nir::program::SourceRange { start: 0, end: 1 })
                .unwrap();
            let mut attrs = make_p5();
            attributes::sanitize_for_emitted_body(&mut attrs, e.emitted_effects);
            assert_stripped(&attrs, "@dprintf");
        }

        // 2. @flurry_linux_* call via platform_intrinsic (including cross-target aarch64 Linux)
        {
            let mut declarations = BTreeSet::new();
            let mut e = make_emitter(
                &graph,
                &lambdas,
                &template_identities,
                &mut declarations,
                &mut text_constants,
                &mut fuel,
                Some("aarch64-unknown-linux-gnu"),
            );
            e.platform_intrinsic(nir::intrinsics::Operation::LinuxGetPid, &[])
                .unwrap();
            let mut attrs = make_p5();
            attributes::sanitize_for_emitted_body(&mut attrs, e.emitted_effects);
            assert_stripped(&attrs, "@flurry_linux_getpid");
        }

        // 2b. Non-Linux triple rejects Linux platform intrinsics without host cfg! lock.
        {
            let mut declarations = BTreeSet::new();
            let mut e = make_emitter(
                &graph,
                &lambdas,
                &template_identities,
                &mut declarations,
                &mut text_constants,
                &mut fuel,
                Some("x86_64-pc-windows-msvc"),
            );
            let Err(err) = e.platform_intrinsic(nir::intrinsics::Operation::LinuxGetPid, &[])
            else {
                panic!("expected non-Linux triple to fail");
            };
            assert!(err.contains("Linux target triple"), "{err}");
        }

        // 3. @flurry_task_* call via machine_call
        {
            let mut declarations = BTreeSet::new();
            let mut e = make_emitter(
                &graph,
                &lambdas,
                &template_identities,
                &mut declarations,
                &mut text_constants,
                &mut fuel,
                Some("x86_64-pc-linux-gnu"),
            );
            let _ = e.machine_call("@flurry_task_poll", &[], Ty::Pointer, "");
            let mut attrs = make_p5();
            attributes::sanitize_for_emitted_body(&mut attrs, e.emitted_effects);
            assert_stripped(&attrs, "@flurry_task_poll");
        }

        // 4. Indirect call via machine_call
        {
            let mut declarations = BTreeSet::new();
            let mut e = make_emitter(
                &graph,
                &lambdas,
                &template_identities,
                &mut declarations,
                &mut text_constants,
                &mut fuel,
                Some("x86_64-pc-linux-gnu"),
            );
            let _ = e.machine_call("%fn_ptr", &[], Ty::Unit, "");
            let mut attrs = make_p5();
            attributes::sanitize_for_emitted_body(&mut attrs, e.emitted_effects);
            assert_stripped(&attrs, "indirect call");
        }

        // 5. Non-null ControlWord failure return
        {
            let mut declarations = BTreeSet::new();
            let mut e = make_emitter(
                &graph,
                &lambdas,
                &template_identities,
                &mut declarations,
                &mut text_constants,
                &mut fuel,
                Some("x86_64-pc-linux-gnu"),
            );
            e.control_return(control::FAILURE);
            let mut attrs = make_p5();
            attributes::sanitize_for_emitted_body(&mut attrs, e.emitted_effects);
            assert_stripped(&attrs, "non-null ControlWord");
        }
    }
}
