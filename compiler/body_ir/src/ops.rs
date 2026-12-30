//! Lossless flat-SoA encoding and zero-allocation typed decode views for all 166
//! `ExprKind` operations plus first-class CMTT `quote`/`splice` boundaries.
//!
//! Strictly adheres to `03-body-ir-and-comptime.md` §二.4 and `AGENTS.md` §5:
//! - `RawOp(u8)` keeps all 256 bit patterns valid (zero `mmap` enum-discriminant UB).
//! - Zero special-casing for `Tuple` or `meta.List<Type>` — normal forms are completely generic.
//! - Runtime pointer ops (`0x64..=0x6A`, `0x63`, `0x9D..=0x9E`) are tagged via [`RawOp::is_runtime_pointer_op`]
//!   so `ComptimeVm` deterministically rejects them (`PhaseMismatch`).

use crate::handles::{
    DeclId, ExprId, ExtraIdx, ExtraSlice, FragmentIdx, LocalIdx, MatchPlanIdx, OptDeclId, OptSymId,
    OptTermId, PatId, RawOp, RuntimeEnvId, SENTINEL_U32, SourceRange, SymId, TermId, TypeRef,
    pack_flags24, pack_sub, pack2, unpack_flags24, unpack_sub, unpack2,
};
use std::fmt;

// ============================================================================
// RawOp constants (0x00..=0x9E)
// ============================================================================

impl RawOp {
    // --- A. Literals, locals, functions, frozen/staged values ---
    pub const UNIT: Self = Self(0x00);

    pub const LIT_BOOL: Self = Self(0x01);

    pub const LIT_CHAR: Self = Self(0x02);

    pub const LIT_F16: Self = Self(0x03);

    pub const LIT_BF16: Self = Self(0x04);

    pub const LIT_F32: Self = Self(0x05);

    pub const LIT_F64: Self = Self(0x06);

    pub const LIT_I64: Self = Self(0x07);

    pub const LIT_U64: Self = Self(0x08);

    pub const LIT_STR: Self = Self(0x09);

    pub const LIT_SYM: Self = Self(0x0A);

    pub const LIT_TERM: Self = Self(0x0B);

    pub const LIT_PENDING_NUM: Self = Self(0x0C);

    pub const LOCAL: Self = Self(0x0D);

    pub const FUNCTION: Self = Self(0x0E);

    pub const TYPE_VALUE: Self = Self(0x0F);

    pub const COMPTIME_VALUE: Self = Self(0x10);

    pub const STAGED_VALUE: Self = Self(0x11);

    // --- B. Optional, error results & algebraic effects ---
    pub const OPTIONAL_PRESENT: Self = Self(0x12);

    pub const OPTIONAL_ABSENT: Self = Self(0x13);

    pub const ERROR_CONVERT: Self = Self(0x14);

    pub const EFFECT_RESUME: Self = Self(0x15);

    pub const EFFECT_COMPUTATION: Self = Self(0x16);

    pub const EFFECT_RUN: Self = Self(0x17);

    pub const EFFECT_REQUEST: Self = Self(0x18);

    pub const EFFECT_HANDLE: Self = Self(0x19);

    // --- C. Bindings, assignment, control flow, pattern matching & calls ---
    pub const BLOCK: Self = Self(0x1A);

    pub const CALL_PREP: Self = Self(0x1B);

    pub const LET: Self = Self(0x1C);

    pub const LET_PATTERN: Self = Self(0x1D);

    pub const ASSIGN_LOCAL: Self = Self(0x1E);

    pub const ASSIGN_PLACE: Self = Self(0x1F);

    pub const IF: Self = Self(0x20);

    pub const MATCH: Self = Self(0x21);

    pub const LOOP: Self = Self(0x22);

    pub const BREAK: Self = Self(0x23);

    pub const CONTINUE: Self = Self(0x24);

    pub const RETURN: Self = Self(0x25);

    pub const DISCARD: Self = Self(0x26);

    pub const UNSAFE_SCOPE: Self = Self(0x27);

    pub const CALL: Self = Self(0x28);

    pub const CALL_SIMPLE: Self = Self(0x29);

    pub const INTRINSIC: Self = Self(0x2A);

    pub const DYN_CAST: Self = Self(0x2B);

    pub const DYN_CALL: Self = Self(0x2C);

    // --- D. Aggregates, field projection, closures & callable instances ---
    pub const TUPLE: Self = Self(0x2D);

    pub const ARRAY: Self = Self(0x2E);

    pub const TYPE_LIST: Self = Self(0x2F);

    pub const RECORD: Self = Self(0x30);

    pub const ANON_RECORD: Self = Self(0x31);

    pub const OBJECT: Self = Self(0x32);

    pub const VARIANT_UNIT: Self = Self(0x33);

    pub const VARIANT: Self = Self(0x34);

    pub const FIELD: Self = Self(0x35);

    pub const ANON_FIELD: Self = Self(0x36);

    pub const NAMED_FIELD: Self = Self(0x37);

    pub const CLOSURE: Self = Self(0x38);

    pub const FUNCTION_INSTANCE: Self = Self(0x39);

    pub const TRAIT_METHOD: Self = Self(0x3A);

    pub const ASSOCIATED_VALUE: Self = Self(0x3B);

    pub const COMPTIME_FN_INSTANCE: Self = Self(0x3C);

    pub const PLANNED_FN_INSTANCE: Self = Self(0x3D);

    pub const BUILD_METADATA: Self = Self(0x3E);

    // --- E. Scalar arithmetic, comparisons, logic & bit-vector operations ---
    pub const INT_NEG: Self = Self(0x3F);

    pub const INT_ADD: Self = Self(0x40);

    pub const INT_SUB: Self = Self(0x41);

    pub const INT_MUL: Self = Self(0x42);

    pub const INT_DIV_TRUNC: Self = Self(0x43);

    pub const INT_REM_TRUNC: Self = Self(0x44);

    pub const INT_EQ: Self = Self(0x45);

    pub const INT_NE: Self = Self(0x46);

    pub const INT_LT: Self = Self(0x47);

    pub const INT_LE: Self = Self(0x48);

    pub const INT_GT: Self = Self(0x49);

    pub const INT_GE: Self = Self(0x4A);

    pub const FLOAT_NEG: Self = Self(0x4B);

    pub const FLOAT_ADD: Self = Self(0x4C);

    pub const FLOAT_SUB: Self = Self(0x4D);

    pub const FLOAT_MUL: Self = Self(0x4E);

    pub const FLOAT_DIV: Self = Self(0x4F);

    pub const FLOAT_REM: Self = Self(0x50);

    pub const SCALAR_EQ: Self = Self(0x51);

    pub const TEMPLATE_EQ: Self = Self(0x52);

    pub const SCALAR_LE: Self = Self(0x53);

    pub const SCALAR_LT: Self = Self(0x54);

    pub const SCALAR_GT: Self = Self(0x55);

    pub const SCALAR_GE: Self = Self(0x56);

    pub const BIT_EQ: Self = Self(0x57);

    pub const NOT: Self = Self(0x58);

    pub const AND: Self = Self(0x59);

    pub const OR: Self = Self(0x5A);

    pub const UNARY_CONV: Self = Self(0x5B);

    pub const BIT_INDEX: Self = Self(0x5C);

    pub const BIT_CONCAT: Self = Self(0x5D);

    pub const BIT_SLICE: Self = Self(0x5E);

    pub const BIT_SLICE_WIDE: Self = Self(0x5F);

    pub const BIT_WINDOW: Self = Self(0x60);

    pub const BIT_ASSIGN: Self = Self(0x61);

    pub const BIT_UPDATE: Self = Self(0x62);

    pub const BIT_WRITE_PTR: Self = Self(0x63);

    // --- F. Runtime pointer operations (strictly illegal in ComptimeVm) ---
    pub const ADDRESS_OF: Self = Self(0x64);

    pub const CONST_ADDRESS: Self = Self(0x65);

    pub const STATIC_ADDRESS: Self = Self(0x66);

    pub const READ_PTR: Self = Self(0x67);

    pub const WRITE_PTR: Self = Self(0x68);

    pub const PTR_FIELD: Self = Self(0x69);

    pub const PTR_ANON_FIELD: Self = Self(0x6A);

    // --- G. Type constructors, normal-form applications & staged inline ---
    pub const TYPE_UNARY: Self = Self(0x6B);

    pub const TRAIT_OBJECT_TYPE: Self = Self(0x6C);

    pub const CLOSURE_TYPE: Self = Self(0x6D);

    pub const FUNCTION_TYPE: Self = Self(0x6E);

    pub const FUNCTION_RESULT_TYPE: Self = Self(0x6F);

    pub const NOMINAL_TYPE: Self = Self(0x70);

    pub const WITH_TYPE_INPUTS: Self = Self(0x71);

    pub const CHECK_TYPE_ALIAS: Self = Self(0x72);

    pub const NORMAL_FORM_TYPE: Self = Self(0x73);

    pub const APPLY_NORMAL_FORM: Self = Self(0x74);

    pub const TYPE_EQUAL: Self = Self(0x75);

    // --- H. Reflection, diagnostics, comptime construction & list/object/text ---
    pub const REFLECT_UNARY: Self = Self(0x76);

    pub const IMPLICIT_QUERY: Self = Self(0x77);

    pub const ENUM_STRUCTURE: Self = Self(0x78);

    pub const TYPE_KIND: Self = Self(0x79);

    pub const TYPE_QUALIFIED: Self = Self(0x7A);

    pub const TYPE_LAYOUT: Self = Self(0x7B);

    pub const OBJECT_EDIT: Self = Self(0x7C);

    pub const OBJECT_QUERY: Self = Self(0x7D);

    pub const TEXT_QUERY: Self = Self(0x7E);

    pub const TYPE_LIST_INDEX: Self = Self(0x7F);

    pub const LIST_CONCAT: Self = Self(0x80);

    pub const TYPE_HAS_FIELD: Self = Self(0x82);

    pub const TYPE_FIELD_TYPE: Self = Self(0x83);

    pub const STRUCT_FIELD_TYPE: Self = Self(0x84);

    pub const FIELD_PTR: Self = Self(0x85);

    pub const FIELD_VALUE: Self = Self(0x86);

    pub const CONSTRUCT_STRUCT: Self = Self(0x87);

    pub const CONSTRUCT_ENUM: Self = Self(0x88);

    pub const VARIANT_FIELD_TYPE: Self = Self(0x89);

    pub const COMPTIME_FIELD_ENTRY: Self = Self(0x8A);

    pub const ENUM_VARIANT_FIELD_PTR: Self = Self(0x8B);

    pub const COMPILE_ERROR: Self = Self(0x8C);

    pub const EMIT_DIAGNOSTIC: Self = Self(0x8D);

    pub const BUILD_NOMINAL: Self = Self(0x8E);

    pub const PUBLISH_LOCAL_DEF: Self = Self(0x8F);

    // --- I. Verification predicates, memory spec views/effects & CMTT boundaries ---
    pub const PREDICATE: Self = Self(0x90);

    pub const MEM_SPEC_NULLARY: Self = Self(0x91);

    pub const MEM_SPEC_UNARY: Self = Self(0x92);

    pub const MEM_REF_CELL_VIEW: Self = Self(0x93);

    pub const MEM_VIEW_UNION: Self = Self(0x94);

    pub const MEM_EFFECT_ATOMIC: Self = Self(0x95);

    pub const MEM_EFFECT_JOIN: Self = Self(0x96);

    pub const MEM_SEPARATED: Self = Self(0x97);

    pub const ASSERT_REACHABILITY: Self = Self(0x98);

    pub const QUOTE_EXPR: Self = Self(0x99);

    pub const SPLICE_EXPR: Self = Self(0x9A);

    // --- Explicit-metadata variants for lossless round-trip when decl/name is attached ---
    pub const FIELD_EXPLICIT: Self = Self(0x9B);

    pub const ANON_FIELD_EXPLICIT: Self = Self(0x9C);

    pub const PTR_FIELD_EXPLICIT: Self = Self(0x9D);

    pub const PTR_ANON_FIELD_EXPLICIT: Self = Self(0x9E);

    // --- Wrapping integer arithmetic (fixed-width two's-complement modulo 2^N) ---
    pub const INT_WRAPPING_ADD: Self = Self(0x9F);

    pub const INT_WRAPPING_SUB: Self = Self(0xA0);

    pub const INT_WRAPPING_MUL: Self = Self(0xA1);

    pub const INT_WRAPPING_DIV: Self = Self(0xA2);

    /// HO-DOSL view containment relation `sub_view(a, b)` (`a ⊆ b`).
    pub const MEM_SUB_VIEW: Self = Self(0xA3);

    /// A template member lookup that must resolve on re-elaboration. The
    /// operands have CALL_SIMPLE layout, so independent checks still see them.
    pub const PENDING_MEMBER_CALL: Self = Self(0xA4);

    /// Highest defined opcode tag.
    pub const MAX_DEFINED: u8 = 0xA4;

    /// Returns `true` if `self` is a valid defined opcode tag.
    #[inline]
    pub const fn is_known(self) -> bool {
        self.0 <= Self::MAX_DEFINED
    }

    /// Returns `true` if this opcode performs a runtime pointer operation
    /// (unconditionally forbidden in `ComptimeVm`, per `AGENTS.md` §5).
    #[inline]
    pub const fn is_runtime_pointer_op(self) -> bool {
        matches!(self.0, 0x63..=0x6A | 0x9D | 0x9E)
    }

    /// Returns `true` if this opcode is a specification-layer memory view / effect op.
    #[inline]
    pub const fn is_spec_op(self) -> bool {
        matches!(self.0, 0x90..=0x98 | 0xA3)
    }

    /// Returns `true` if this opcode is an algebraic effect op.
    #[inline]
    pub const fn is_effect_op(self) -> bool {
        matches!(self.0, 0x15..=0x19)
    }

    /// Canonical S-expression opcode mnemonic.
    pub const fn mnemonic(self) -> &'static str {
        match self {
            Self::UNIT => "unit",
            Self::LIT_BOOL => "lit-bool",
            Self::LIT_CHAR => "lit-char",
            Self::LIT_F16 => "lit-f16",
            Self::LIT_BF16 => "lit-bf16",
            Self::LIT_F32 => "lit-f32",
            Self::LIT_F64 => "lit-f64",
            Self::LIT_I64 => "lit-i64",
            Self::LIT_U64 => "lit-u64",
            Self::LIT_STR => "lit-str",
            Self::LIT_SYM => "lit-sym",
            Self::LIT_TERM => "lit-term",
            Self::LIT_PENDING_NUM => "lit-pending-num",
            Self::LOCAL => "local",
            Self::FUNCTION => "function",
            Self::TYPE_VALUE => "type-value",
            Self::COMPTIME_VALUE => "comptime-value",
            Self::STAGED_VALUE => "staged-value",
            Self::OPTIONAL_PRESENT => "optional-present",
            Self::OPTIONAL_ABSENT => "optional-absent",
            Self::ERROR_CONVERT => "error-convert",
            Self::EFFECT_RESUME => "effect-resume",
            Self::EFFECT_COMPUTATION => "effect-computation",
            Self::EFFECT_RUN => "effect-run",
            Self::EFFECT_REQUEST => "effect-request",
            Self::EFFECT_HANDLE => "effect-handle",
            Self::BLOCK => "block",
            Self::CALL_PREP => "call-prep",
            Self::LET => "let",
            Self::LET_PATTERN => "let-pattern",
            Self::ASSIGN_LOCAL => "assign-local",
            Self::ASSIGN_PLACE => "assign-place",
            Self::IF => "if",
            Self::MATCH => "match",
            Self::LOOP => "loop",
            Self::BREAK => "break",
            Self::CONTINUE => "continue",
            Self::RETURN => "return",
            Self::DISCARD => "discard",
            Self::UNSAFE_SCOPE => "unsafe-scope",
            Self::CALL => "call",
            Self::CALL_SIMPLE => "call-simple",
            Self::PENDING_MEMBER_CALL => "pending-member-call",
            Self::INTRINSIC => "intrinsic",
            Self::DYN_CAST => "dyn-cast",
            Self::DYN_CALL => "dyn-call",
            Self::TUPLE => "tuple",
            Self::ARRAY => "array",
            Self::TYPE_LIST => "type-list",
            Self::RECORD => "record",
            Self::ANON_RECORD => "anon-record",
            Self::OBJECT => "object",
            Self::VARIANT_UNIT => "variant-unit",
            Self::VARIANT => "variant",
            Self::FIELD | Self::FIELD_EXPLICIT => "field",
            Self::ANON_FIELD | Self::ANON_FIELD_EXPLICIT => "anon-field",
            Self::NAMED_FIELD => "named-field",
            Self::CLOSURE => "closure",
            Self::FUNCTION_INSTANCE => "function-instance",
            Self::TRAIT_METHOD => "trait-method",
            Self::ASSOCIATED_VALUE => "associated-value",
            Self::COMPTIME_FN_INSTANCE => "comptime-fn-instance",
            Self::PLANNED_FN_INSTANCE => "planned-fn-instance",
            Self::BUILD_METADATA => "build-metadata",
            Self::INT_NEG => "int-neg",
            Self::INT_ADD => "int-add",
            Self::INT_SUB => "int-sub",
            Self::INT_MUL => "int-mul",
            Self::INT_DIV_TRUNC => "int-div-trunc",
            Self::INT_REM_TRUNC => "int-rem-trunc",
            Self::INT_EQ => "int-eq",
            Self::INT_NE => "int-ne",
            Self::INT_LT => "int-lt",
            Self::INT_LE => "int-le",
            Self::INT_GT => "int-gt",
            Self::INT_GE => "int-ge",
            Self::FLOAT_NEG => "float-neg",
            Self::FLOAT_ADD => "float-add",
            Self::FLOAT_SUB => "float-sub",
            Self::FLOAT_MUL => "float-mul",
            Self::FLOAT_DIV => "float-div",
            Self::FLOAT_REM => "float-rem",
            Self::SCALAR_EQ => "scalar-eq",
            Self::TEMPLATE_EQ => "template-eq",
            Self::SCALAR_LE => "scalar-le",
            Self::SCALAR_LT => "scalar-lt",
            Self::SCALAR_GT => "scalar-gt",
            Self::SCALAR_GE => "scalar-ge",
            Self::BIT_EQ => "bit-eq",
            Self::NOT => "not",
            Self::AND => "and",
            Self::OR => "or",
            Self::UNARY_CONV => "unary-conv",
            Self::BIT_INDEX => "bit-index",
            Self::BIT_CONCAT => "bit-concat",
            Self::BIT_SLICE | Self::BIT_SLICE_WIDE => "bit-slice",
            Self::BIT_WINDOW => "bit-window",
            Self::BIT_ASSIGN => "bit-assign",
            Self::BIT_UPDATE => "bit-update",
            Self::BIT_WRITE_PTR => "bit-write-ptr",
            Self::ADDRESS_OF => "address-of",
            Self::CONST_ADDRESS => "const-address",
            Self::STATIC_ADDRESS => "static-address",
            Self::READ_PTR => "read-ptr",
            Self::WRITE_PTR => "write-ptr",
            Self::PTR_FIELD | Self::PTR_FIELD_EXPLICIT => "ptr-field",
            Self::PTR_ANON_FIELD | Self::PTR_ANON_FIELD_EXPLICIT => "ptr-anon-field",
            Self::TYPE_UNARY => "type-unary",
            Self::TRAIT_OBJECT_TYPE => "trait-object-type",
            Self::CLOSURE_TYPE => "closure-type",
            Self::FUNCTION_TYPE => "function-type",
            Self::FUNCTION_RESULT_TYPE => "function-result-type",
            Self::NOMINAL_TYPE => "nominal-type",
            Self::WITH_TYPE_INPUTS => "with-type-inputs",
            Self::CHECK_TYPE_ALIAS => "check-type-alias",
            Self::NORMAL_FORM_TYPE => "normal-form-type",
            Self::APPLY_NORMAL_FORM => "apply-normal-form",
            Self::TYPE_EQUAL => "type-equal",
            Self::REFLECT_UNARY => "reflect-unary",
            Self::IMPLICIT_QUERY => "implicit-query",
            Self::ENUM_STRUCTURE => "enum-structure",
            Self::TYPE_KIND => "type-kind",
            Self::TYPE_QUALIFIED => "type-qualified",
            Self::TYPE_LAYOUT => "type-layout",
            Self::OBJECT_EDIT => "object-edit",
            Self::OBJECT_QUERY => "object-query",
            Self::TEXT_QUERY => "text-query",
            Self::TYPE_LIST_INDEX => "type-list-index",
            Self::LIST_CONCAT => "list-concat",
            Self::TYPE_HAS_FIELD => "type-has-field",
            Self::TYPE_FIELD_TYPE => "type-field-type",
            Self::STRUCT_FIELD_TYPE => "struct-field-type",
            Self::FIELD_PTR => "field-ptr",
            Self::FIELD_VALUE => "field-value",
            Self::CONSTRUCT_STRUCT => "construct-struct",
            Self::CONSTRUCT_ENUM => "construct-enum",
            Self::VARIANT_FIELD_TYPE => "variant-field-type",
            Self::COMPTIME_FIELD_ENTRY => "comptime-field-entry",
            Self::ENUM_VARIANT_FIELD_PTR => "enum-variant-field-ptr",
            Self::COMPILE_ERROR => "compile-error",
            Self::EMIT_DIAGNOSTIC => "emit-diagnostic",
            Self::BUILD_NOMINAL => "build-nominal",
            Self::PUBLISH_LOCAL_DEF => "publish-local-def",
            Self::PREDICATE => "predicate",
            Self::MEM_SPEC_NULLARY => "mem-spec-nullary",
            Self::MEM_SPEC_UNARY => "mem-spec-unary",
            Self::MEM_REF_CELL_VIEW => "mem-ref-cell-view",
            Self::MEM_VIEW_UNION => "mem-view-union",
            Self::MEM_EFFECT_ATOMIC => "mem-effect-atomic",
            Self::MEM_EFFECT_JOIN => "mem-effect-join",
            Self::MEM_SEPARATED => "mem-separated",
            Self::MEM_SUB_VIEW => "mem-sub-view",
            Self::ASSERT_REACHABILITY => "assert-reachability",
            Self::QUOTE_EXPR => "quote-expr",
            Self::SPLICE_EXPR => "splice-expr",
            Self::INT_WRAPPING_ADD => "int-wrapping-add",
            Self::INT_WRAPPING_SUB => "int-wrapping-sub",
            Self::INT_WRAPPING_MUL => "int-wrapping-mul",
            Self::INT_WRAPPING_DIV => "int-wrapping-div",
            _ => "unknown-op",
        }
    }
}

// ============================================================================
// Sub-opcodes and domain enums (all #[repr(u8)] with lossless from_u8)
// ============================================================================

/// Error-result conversion mode (`0x14 ERROR_CONVERT`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorConversion {
    Success = 0,
    Failure = 1,
    Embed = 2,
    Product = 3,
}

impl ErrorConversion {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Success),
            1 => Some(Self::Failure),
            2 => Some(Self::Embed),
            3 => Some(Self::Product),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Embed => "embed",
            Self::Product => "product",
        }
    }
}

impl fmt::Display for ErrorConversion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Algebraic effect delivery ABI (`0x18`, `0x19`). Strictly independent from error results.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectAbi {
    Direct = 0,
    DirectPassing = 1,
    Capturing = 2,
    Async = 3,
}

impl EffectAbi {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Direct),
            1 => Some(Self::DirectPassing),
            2 => Some(Self::Capturing),
            3 => Some(Self::Async),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::DirectPassing => "direct-passing",
            Self::Capturing => "capturing",
            Self::Async => "async",
        }
    }
}

impl fmt::Display for EffectAbi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Argument transport discipline for calls. Comptime references use value-reference
/// semantics (`ComptimeSlots`), never comptime pointers.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArgumentPassing {
    #[default]
    Value = 0,
    ComptimeReference = 1,
    ComptimeReferenceNoRebind = 2,
}

impl ArgumentPassing {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Value),
            1 => Some(Self::ComptimeReference),
            2 => Some(Self::ComptimeReferenceNoRebind),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Value => "value",
            Self::ComptimeReference => "comptime-reference",
            Self::ComptimeReferenceNoRebind => "comptime-reference-no-rebind",
        }
    }
}

impl fmt::Display for ArgumentPassing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Exact comptime/runtime `Integer` binary operations (`0x40..=0x4A`, `0x9F..=0xA2`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntegerOp {
    Add = 0,
    Subtract = 1,
    Multiply = 2,
    DivideTrunc = 3,
    RemainderTrunc = 4,
    Equal = 5,
    NotEqual = 6,
    Less = 7,
    LessEqual = 8,
    Greater = 9,
    GreaterEqual = 10,
    WrappingAdd = 11,
    WrappingSubtract = 12,
    WrappingMultiply = 13,
    WrappingDivideTrunc = 14,
}

impl IntegerOp {
    #[inline]
    pub const fn to_raw_op(self) -> RawOp {
        match self {
            Self::WrappingAdd => RawOp::INT_WRAPPING_ADD,
            Self::WrappingSubtract => RawOp::INT_WRAPPING_SUB,
            Self::WrappingMultiply => RawOp::INT_WRAPPING_MUL,
            Self::WrappingDivideTrunc => RawOp::INT_WRAPPING_DIV,
            other => RawOp(RawOp::INT_ADD.0 + other as u8),
        }
    }

    #[inline]
    pub const fn from_raw_op(op: RawOp) -> Option<Self> {
        match op.0 {
            0x40 => Some(Self::Add),
            0x41 => Some(Self::Subtract),
            0x42 => Some(Self::Multiply),
            0x43 => Some(Self::DivideTrunc),
            0x44 => Some(Self::RemainderTrunc),
            0x45 => Some(Self::Equal),
            0x46 => Some(Self::NotEqual),
            0x47 => Some(Self::Less),
            0x48 => Some(Self::LessEqual),
            0x49 => Some(Self::Greater),
            0x4A => Some(Self::GreaterEqual),
            0x9F => Some(Self::WrappingAdd),
            0xA0 => Some(Self::WrappingSubtract),
            0xA1 => Some(Self::WrappingMultiply),
            0xA2 => Some(Self::WrappingDivideTrunc),
            _ => None,
        }
    }

    #[inline]
    pub const fn from_discriminant(sub: u8) -> Option<Self> {
        match sub {
            0 => Some(Self::Add),
            1 => Some(Self::Subtract),
            2 => Some(Self::Multiply),
            3 => Some(Self::DivideTrunc),
            4 => Some(Self::RemainderTrunc),
            5 => Some(Self::Equal),
            6 => Some(Self::NotEqual),
            7 => Some(Self::Less),
            8 => Some(Self::LessEqual),
            9 => Some(Self::Greater),
            10 => Some(Self::GreaterEqual),
            11 => Some(Self::WrappingAdd),
            12 => Some(Self::WrappingSubtract),
            13 => Some(Self::WrappingMultiply),
            14 => Some(Self::WrappingDivideTrunc),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Equal
                | Self::NotEqual
                | Self::Less
                | Self::LessEqual
                | Self::Greater
                | Self::GreaterEqual
        )
    }

    #[inline]
    pub const fn is_wrapping(self) -> bool {
        matches!(
            self,
            Self::WrappingAdd
                | Self::WrappingSubtract
                | Self::WrappingMultiply
                | Self::WrappingDivideTrunc
        )
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Subtract => "subtract",
            Self::Multiply => "multiply",
            Self::DivideTrunc => "divide-trunc",
            Self::RemainderTrunc => "remainder-trunc",
            Self::Equal => "equal",
            Self::NotEqual => "not-equal",
            Self::Less => "less",
            Self::LessEqual => "less-equal",
            Self::Greater => "greater",
            Self::GreaterEqual => "greater-equal",
            Self::WrappingAdd => "wrapping-add",
            Self::WrappingSubtract => "wrapping-sub",
            Self::WrappingMultiply => "wrapping-mul",
            Self::WrappingDivideTrunc => "wrapping-div-trunc",
        }
    }
}

impl fmt::Display for IntegerOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// IEEE binary float arithmetic operations (`0x4C..=0x50`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatOp {
    Add = 0,
    Subtract = 1,
    Multiply = 2,
    Divide = 3,
    Remainder = 4,
}

impl FloatOp {
    #[inline]
    pub const fn to_raw_op(self) -> RawOp {
        RawOp(RawOp::FLOAT_ADD.0 + self as u8)
    }

    #[inline]
    pub const fn from_raw_op(op: RawOp) -> Option<Self> {
        match op.0 {
            0x4C => Some(Self::Add),
            0x4D => Some(Self::Subtract),
            0x4E => Some(Self::Multiply),
            0x4F => Some(Self::Divide),
            0x50 => Some(Self::Remainder),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Subtract => "subtract",
            Self::Multiply => "multiply",
            Self::Divide => "divide",
            Self::Remainder => "remainder",
        }
    }
}

impl fmt::Display for FloatOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 9 unary conversion / representation operations (`0x5B UNARY_CONV`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryConvOp {
    BitConvert = 0,
    NewtypeConvert = 1,
    Snapshot = 2,
    TakeBits = 3,
    IntegerRepresentation = 4,
    TryIntegerConvert = 5,
    PrimitiveConvert = 6,
    ComptimeIntegerConvert = 7,
    ComptimeFloatConvert = 8,
}

impl UnaryConvOp {
    pub const ALL: &'static [Self] = &[
        Self::BitConvert,
        Self::NewtypeConvert,
        Self::Snapshot,
        Self::TakeBits,
        Self::IntegerRepresentation,
        Self::TryIntegerConvert,
        Self::PrimitiveConvert,
        Self::ComptimeIntegerConvert,
        Self::ComptimeFloatConvert,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::BitConvert),
            1 => Some(Self::NewtypeConvert),
            2 => Some(Self::Snapshot),
            3 => Some(Self::TakeBits),
            4 => Some(Self::IntegerRepresentation),
            5 => Some(Self::TryIntegerConvert),
            6 => Some(Self::PrimitiveConvert),
            7 => Some(Self::ComptimeIntegerConvert),
            8 => Some(Self::ComptimeFloatConvert),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BitConvert => "bit-convert",
            Self::NewtypeConvert => "newtype-convert",
            Self::Snapshot => "snapshot",
            Self::TakeBits => "take-bits",
            Self::IntegerRepresentation => "integer-representation",
            Self::TryIntegerConvert => "try-integer-convert",
            Self::PrimitiveConvert => "primitive-convert",
            Self::ComptimeIntegerConvert => "comptime-integer-convert",
            Self::ComptimeFloatConvert => "comptime-float-convert",
        }
    }
}

impl fmt::Display for UnaryConvOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 3 unary type constructor operations (`0x6B TYPE_UNARY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeUnaryOp {
    OptionalType = 0,
    PointerType = 1,
    BitVecType = 2,
}

impl TypeUnaryOp {
    pub const ALL: &'static [Self] = &[Self::OptionalType, Self::PointerType, Self::BitVecType];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::OptionalType),
            1 => Some(Self::PointerType),
            2 => Some(Self::BitVecType),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OptionalType => "optional-type",
            Self::PointerType => "pointer-type",
            Self::BitVecType => "bitvec-type",
        }
    }
}

impl fmt::Display for TypeUnaryOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Component projection step inside `WithTypeInputs` (`0x71`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeComponent {
    OptionalPayload = 0,
    Pointee = 1,
}

impl TypeComponent {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::OptionalPayload),
            1 => Some(Self::Pointee),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OptionalPayload => "optional-payload",
            Self::Pointee => "pointee",
        }
    }
}

impl fmt::Display for TypeComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// All 26 1-operand reflection & metadata queries (`0x76 REFLECT_UNARY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReflectUnaryOp {
    ListLength = 0,
    TupleLen = 1,
    TupleElem = 2,
    BoundedStackBytes = 3,
    NewtypeRepresentation = 4,
    DefinitionAttributes = 5,
    StructFieldTypes = 6,
    StructFieldNames = 7,
    RecordFieldTypes = 8,
    RecordFieldNames = 9,
    ReflectCallable = 10,
    TypeId = 11,
    TypeName = 12,
    EnumVariantIndex = 13,
    StructFieldSpans = 14,
    StructFieldAttributes = 15,
    RecordFieldSpans = 16,
    DeclarationSpan = 17,
    EnumVariantSpans = 18,
    EnumVariantAttributes = 19,
    EnumVariantFieldSpans = 20,
    ComptimeEnumVariantIndex = 21,
    ComptimeEnumVariantFieldValues = 22,
    TypeNotSized = 23,
    SymbolName = 24,
    EnumName = 25,
}

impl ReflectUnaryOp {
    pub const ALL: &'static [Self] = &[
        Self::ListLength,
        Self::TupleLen,
        Self::TupleElem,
        Self::BoundedStackBytes,
        Self::NewtypeRepresentation,
        Self::DefinitionAttributes,
        Self::StructFieldTypes,
        Self::StructFieldNames,
        Self::RecordFieldTypes,
        Self::RecordFieldNames,
        Self::ReflectCallable,
        Self::TypeId,
        Self::TypeName,
        Self::EnumVariantIndex,
        Self::StructFieldSpans,
        Self::StructFieldAttributes,
        Self::RecordFieldSpans,
        Self::DeclarationSpan,
        Self::EnumVariantSpans,
        Self::EnumVariantAttributes,
        Self::EnumVariantFieldSpans,
        Self::ComptimeEnumVariantIndex,
        Self::ComptimeEnumVariantFieldValues,
        Self::TypeNotSized,
        Self::SymbolName,
        Self::EnumName,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::ListLength),
            1 => Some(Self::TupleLen),
            2 => Some(Self::TupleElem),
            3 => Some(Self::BoundedStackBytes),
            4 => Some(Self::NewtypeRepresentation),
            5 => Some(Self::DefinitionAttributes),
            6 => Some(Self::StructFieldTypes),
            7 => Some(Self::StructFieldNames),
            8 => Some(Self::RecordFieldTypes),
            9 => Some(Self::RecordFieldNames),
            10 => Some(Self::ReflectCallable),
            11 => Some(Self::TypeId),
            12 => Some(Self::TypeName),
            13 => Some(Self::EnumVariantIndex),
            14 => Some(Self::StructFieldSpans),
            15 => Some(Self::StructFieldAttributes),
            16 => Some(Self::RecordFieldSpans),
            17 => Some(Self::DeclarationSpan),
            18 => Some(Self::EnumVariantSpans),
            19 => Some(Self::EnumVariantAttributes),
            20 => Some(Self::EnumVariantFieldSpans),
            21 => Some(Self::ComptimeEnumVariantIndex),
            22 => Some(Self::ComptimeEnumVariantFieldValues),
            23 => Some(Self::TypeNotSized),
            24 => Some(Self::SymbolName),
            25 => Some(Self::EnumName),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ListLength => "list-length",
            Self::TupleLen => "tuple-len",
            Self::TupleElem => "tuple-elem",
            Self::BoundedStackBytes => "bounded-stack-bytes",
            Self::NewtypeRepresentation => "newtype-representation",
            Self::DefinitionAttributes => "definition-attributes",
            Self::StructFieldTypes => "struct-field-types",
            Self::StructFieldNames => "struct-field-names",
            Self::RecordFieldTypes => "record-field-types",
            Self::RecordFieldNames => "record-field-names",
            Self::ReflectCallable => "reflect-callable",
            Self::TypeId => "type-id",
            Self::TypeName => "type-name",
            Self::EnumVariantIndex => "enum-variant-index",
            Self::StructFieldSpans => "struct-field-spans",
            Self::StructFieldAttributes => "struct-field-attributes",
            Self::RecordFieldSpans => "record-field-spans",
            Self::DeclarationSpan => "declaration-span",
            Self::EnumVariantSpans => "enum-variant-spans",
            Self::EnumVariantAttributes => "enum-variant-attributes",
            Self::EnumVariantFieldSpans => "enum-variant-field-spans",
            Self::ComptimeEnumVariantIndex => "comptime-enum-variant-index",
            Self::ComptimeEnumVariantFieldValues => "comptime-enum-variant-field-values",
            Self::TypeNotSized => "type-not-sized",
            Self::SymbolName => "symbol-name",
            Self::EnumName => "enum-name",
        }
    }
}

impl fmt::Display for ReflectUnaryOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Implicit call-site queries (`0x77 IMPLICIT_QUERY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImplicitQueryKind {
    Caller = 0,
    Module = 1,
    Package = 2,
    File = 3,
    Line = 4,
    SourceSpan = 5,
}

impl ImplicitQueryKind {
    pub const ALL: &'static [Self] = &[
        Self::Caller,
        Self::Module,
        Self::Package,
        Self::File,
        Self::Line,
        Self::SourceSpan,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Caller),
            1 => Some(Self::Module),
            2 => Some(Self::Package),
            3 => Some(Self::File),
            4 => Some(Self::Line),
            5 => Some(Self::SourceSpan),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::Module => "module",
            Self::Package => "package",
            Self::File => "file",
            Self::Line => "line",
            Self::SourceSpan => "source-span",
        }
    }
}

impl fmt::Display for ImplicitQueryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Enum structure & explicit bit-encoding queries (`0x78 ENUM_STRUCTURE`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnumStructureQuery {
    GroupPaths = 0,
    VariantPaths = 1,
    Shapes = 2,
    FieldNames = 3,
    FieldTypes = 4,
    SymbolValues = 5,
    BitWidth = 6,
    BitBaseType = 7,
    BitMasks = 8,
    BitValues = 9,
    BitOffsets = 10,
}

impl EnumStructureQuery {
    pub const ALL: &'static [Self] = &[
        Self::GroupPaths,
        Self::VariantPaths,
        Self::Shapes,
        Self::FieldNames,
        Self::FieldTypes,
        Self::SymbolValues,
        Self::BitWidth,
        Self::BitBaseType,
        Self::BitMasks,
        Self::BitValues,
        Self::BitOffsets,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::GroupPaths),
            1 => Some(Self::VariantPaths),
            2 => Some(Self::Shapes),
            3 => Some(Self::FieldNames),
            4 => Some(Self::FieldTypes),
            5 => Some(Self::SymbolValues),
            6 => Some(Self::BitWidth),
            7 => Some(Self::BitBaseType),
            8 => Some(Self::BitMasks),
            9 => Some(Self::BitValues),
            10 => Some(Self::BitOffsets),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GroupPaths => "group-paths",
            Self::VariantPaths => "variant-paths",
            Self::Shapes => "shapes",
            Self::FieldNames => "field-names",
            Self::FieldTypes => "field-types",
            Self::SymbolValues => "symbol-values",
            Self::BitWidth => "bit-encoding-width",
            Self::BitBaseType => "bit-encoding-base-type",
            Self::BitMasks => "bit-encoding-masks",
            Self::BitValues => "bit-encoding-values",
            Self::BitOffsets => "bit-encoding-offsets",
        }
    }
}

impl fmt::Display for EnumStructureQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Closed type-kind classification axes (`0x79 TYPE_KIND`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeKindQuery {
    Boolean = 0,
    Char = 1,
    Symbol = 2,
    Integer = 3,
    SignedInteger = 4,
    UnsignedInteger = 5,
    FloatingPoint = 6,
    NominalStruct = 7,
    NominalEnum = 8,
    NominalNewtype = 9,
    Record = 10,
    Union = 11,
    Module = 12,
    Tuple = 13,
    Pointer = 14,
    Function = 15,
}

impl TypeKindQuery {
    pub const ALL: &'static [Self] = &[
        Self::Boolean,
        Self::Char,
        Self::Symbol,
        Self::Integer,
        Self::SignedInteger,
        Self::UnsignedInteger,
        Self::FloatingPoint,
        Self::NominalStruct,
        Self::NominalEnum,
        Self::NominalNewtype,
        Self::Record,
        Self::Union,
        Self::Module,
        Self::Tuple,
        Self::Pointer,
        Self::Function,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Boolean),
            1 => Some(Self::Char),
            2 => Some(Self::Symbol),
            3 => Some(Self::Integer),
            4 => Some(Self::SignedInteger),
            5 => Some(Self::UnsignedInteger),
            6 => Some(Self::FloatingPoint),
            7 => Some(Self::NominalStruct),
            8 => Some(Self::NominalEnum),
            9 => Some(Self::NominalNewtype),
            10 => Some(Self::Record),
            11 => Some(Self::Union),
            12 => Some(Self::Module),
            13 => Some(Self::Tuple),
            14 => Some(Self::Pointer),
            15 => Some(Self::Function),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Char => "char",
            Self::Symbol => "symbol",
            Self::Integer => "integer",
            Self::SignedInteger => "signed-integer",
            Self::UnsignedInteger => "unsigned-integer",
            Self::FloatingPoint => "floating-point",
            Self::NominalStruct => "nominal-struct",
            Self::NominalEnum => "nominal-enum",
            Self::NominalNewtype => "nominal-newtype",
            Self::Record => "record",
            Self::Union => "union",
            Self::Module => "module",
            Self::Tuple => "tuple",
            Self::Pointer => "pointer",
            Self::Function => "function",
        }
    }
}

impl fmt::Display for TypeKindQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Outer type qualification axes (`0x7A TYPE_QUALIFIED`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeQualifier {
    Optional = 0,
    ErrorResult = 1,
    Effectful = 2,
    Closure = 3,
    Lifted = 4,
}

impl TypeQualifier {
    pub const ALL: &'static [Self] = &[
        Self::Optional,
        Self::ErrorResult,
        Self::Effectful,
        Self::Closure,
        Self::Lifted,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Optional),
            1 => Some(Self::ErrorResult),
            2 => Some(Self::Effectful),
            3 => Some(Self::Closure),
            4 => Some(Self::Lifted),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Optional => "optional",
            Self::ErrorResult => "error-result",
            Self::Effectful => "effectful",
            Self::Closure => "closure",
            Self::Lifted => "lifted",
        }
    }
}

impl fmt::Display for TypeQualifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Target-aware physical layout queries (`0x7B TYPE_LAYOUT`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeLayoutQuery {
    SizeOf = 0,
    AlignOf = 1,
    StrideOf = 2,
    BitWidthOf = 3,
    FieldOffset = 4,
    VariantTagOffset = 5,
    HasNiche = 6,
    NeedsDrop = 7,
}

impl TypeLayoutQuery {
    pub const ALL: &'static [Self] = &[
        Self::SizeOf,
        Self::AlignOf,
        Self::StrideOf,
        Self::BitWidthOf,
        Self::FieldOffset,
        Self::VariantTagOffset,
        Self::HasNiche,
        Self::NeedsDrop,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::SizeOf),
            1 => Some(Self::AlignOf),
            2 => Some(Self::StrideOf),
            3 => Some(Self::BitWidthOf),
            4 => Some(Self::FieldOffset),
            5 => Some(Self::VariantTagOffset),
            6 => Some(Self::HasNiche),
            7 => Some(Self::NeedsDrop),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SizeOf => "size-of",
            Self::AlignOf => "align-of",
            Self::StrideOf => "stride-of",
            Self::BitWidthOf => "bit-width-of",
            Self::FieldOffset => "field-offset",
            Self::VariantTagOffset => "variant-tag-offset",
            Self::HasNiche => "has-niche",
            Self::NeedsDrop => "needs-drop",
        }
    }
}

impl fmt::Display for TypeLayoutQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Functional editing operations on heterogeneous compile-time `Object`s (`0x7C OBJECT_EDIT`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectEditKind {
    Slice = 0,
    Concat = 1,
    Append = 2,
    Replace = 3,
    Remove = 4,
}

impl ObjectEditKind {
    pub const ALL: &'static [Self] = &[
        Self::Slice,
        Self::Concat,
        Self::Append,
        Self::Replace,
        Self::Remove,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Slice),
            1 => Some(Self::Concat),
            2 => Some(Self::Append),
            3 => Some(Self::Replace),
            4 => Some(Self::Remove),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slice => "slice",
            Self::Concat => "concat",
            Self::Append => "append",
            Self::Replace => "replace",
            Self::Remove => "remove",
        }
    }
}

impl fmt::Display for ObjectEditKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ordered `Object` observation queries (`0x7D OBJECT_QUERY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectQueryKind {
    Length = 0,
    Key = 1,
    EntryType = 2,
    Value = 3,
    NamedValue = 4,
}

impl ObjectQueryKind {
    pub const ALL: &'static [Self] = &[
        Self::Length,
        Self::Key,
        Self::EntryType,
        Self::Value,
        Self::NamedValue,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Length),
            1 => Some(Self::Key),
            2 => Some(Self::EntryType),
            3 => Some(Self::Value),
            4 => Some(Self::NamedValue),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Length => "length",
            Self::Key => "key",
            Self::EntryType => "entry-type",
            Self::Value => "value",
            Self::NamedValue => "named-value",
        }
    }
}

impl fmt::Display for ObjectQueryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// UTF-8 byte & text observations (`0x7E TEXT_QUERY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextQueryKind {
    ByteLength = 0,
    Byte = 1,
    SymbolByteLength = 2,
    SymbolByte = 3,
    Slice = 4,
    Concat = 5,
    FromChar = 6,
}

impl TextQueryKind {
    pub const ALL: &'static [Self] = &[
        Self::ByteLength,
        Self::Byte,
        Self::SymbolByteLength,
        Self::SymbolByte,
        Self::Slice,
        Self::Concat,
        Self::FromChar,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::ByteLength),
            1 => Some(Self::Byte),
            2 => Some(Self::SymbolByteLength),
            3 => Some(Self::SymbolByte),
            4 => Some(Self::Slice),
            5 => Some(Self::Concat),
            6 => Some(Self::FromChar),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ByteLength => "byte-length",
            Self::Byte => "byte",
            Self::SymbolByteLength => "symbol-byte-length",
            Self::SymbolByte => "symbol-byte",
            Self::Slice => "slice",
            Self::Concat => "concat",
            Self::FromChar => "from-char",
        }
    }
}

impl fmt::Display for TextQueryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Comptime nominal type synthesis kind (`0x8E BUILD_NOMINAL`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuildNominalKind {
    Struct = 0,
    Newtype = 1,
    Enum = 2,
}

impl BuildNominalKind {
    pub const ALL: &'static [Self] = &[Self::Struct, Self::Newtype, Self::Enum];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Struct),
            1 => Some(Self::Newtype),
            2 => Some(Self::Enum),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Struct => "build-struct",
            Self::Newtype => "build-newtype",
            Self::Enum => "build-enum",
        }
    }
}

impl fmt::Display for BuildNominalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Verification predicate obligation kind (`0x90 PREDICATE`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PredicateKind {
    Require = 0,
    Ensure = 1,
    Check = 2,
}

impl PredicateKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Require),
            1 => Some(Self::Ensure),
            2 => Some(Self::Check),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Require => "require",
            Self::Ensure => "ensure",
            Self::Check => "check",
        }
    }
}

impl fmt::Display for PredicateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Optional statement-level predicate role packed directly into `0x90 PREDICATE`,
/// eliminating package-wide `BTreeMap<SourceRange, PredicateRole>`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PredicateRole {
    Assume = 1,
    Assert = 2,
    Invariant = 3,
    LoopDecreases = 4,
}

impl PredicateRole {
    #[inline]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Assume),
            2 => Some(Self::Assert),
            3 => Some(Self::Invariant),
            4 => Some(Self::LoopDecreases),
            _ => None,
        }
    }

    #[inline]
    pub const fn to_code(opt: Option<Self>) -> u8 {
        match opt {
            None => 0,
            Some(role) => role as u8,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assume => "assume",
            Self::Assert => "assert",
            Self::Invariant => "invariant",
            Self::LoopDecreases => "loop-decreases",
        }
    }
}

impl fmt::Display for PredicateRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Named specification-layer abstract memory root regions (`0x91 MEM_SPEC_NULLARY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MemoryRootKind {
    Constant = 0,
    Heap = 1,
    Local = 2,
    Global = 3,
    Tls = 4,
    External = 5,
    Immortal = 6,
}

impl MemoryRootKind {
    pub fn from_symbol(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|root| root.as_str() == name)
    }

    pub const ALL: &'static [Self] = &[
        Self::Constant,
        Self::Heap,
        Self::Local,
        Self::Global,
        Self::Tls,
        Self::External,
        Self::Immortal,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Constant),
            1 => Some(Self::Heap),
            2 => Some(Self::Local),
            3 => Some(Self::Global),
            4 => Some(Self::Tls),
            5 => Some(Self::External),
            6 => Some(Self::Immortal),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Constant => "constant",
            Self::Heap => "heap",
            Self::Local => "local",
            Self::Global => "global",
            Self::Tls => "tls",
            Self::External => "external",
            Self::Immortal => "immortal",
        }
    }
}

impl fmt::Display for MemoryRootKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 7 unary memory-specification view/effect operations (`0x92 MEM_SPEC_UNARY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemSpecUnaryOp {
    CellView = 0,
    StrView = 1,
    AddrPtr = 2,
    ReachView = 3,
    CallOutcomes = 4,
    CallView = 5,
    DropOutcomes = 6,
}

impl MemSpecUnaryOp {
    pub const ALL: &'static [Self] = &[
        Self::CellView,
        Self::StrView,
        Self::AddrPtr,
        Self::ReachView,
        Self::CallOutcomes,
        Self::CallView,
        Self::DropOutcomes,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::CellView),
            1 => Some(Self::StrView),
            2 => Some(Self::AddrPtr),
            3 => Some(Self::ReachView),
            4 => Some(Self::CallOutcomes),
            5 => Some(Self::CallView),
            6 => Some(Self::DropOutcomes),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CellView => "mem-cell-view",
            Self::StrView => "mem-str-view",
            Self::AddrPtr => "mem-addr-ptr",
            Self::ReachView => "mem-reach-view",
            Self::CallOutcomes => "mem-call-outcomes",
            Self::CallView => "mem-call-view",
            Self::DropOutcomes => "mem-drop-outcomes",
        }
    }
}

impl fmt::Display for MemSpecUnaryOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Seven orthogonal atomic memory effect kinds (`0x95 MEM_EFFECT_ATOMIC`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AtomicMemoryEffectKind {
    Read = 0,
    Write = 1,
    Kill = 2,
    Move = 3,
    Connect = 4,
    System = 5,
    Empty = 6,
}

impl AtomicMemoryEffectKind {
    pub const ALL: &'static [Self] = &[
        Self::Read,
        Self::Write,
        Self::Kill,
        Self::Move,
        Self::Connect,
        Self::System,
        Self::Empty,
    ];

    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Read),
            1 => Some(Self::Write),
            2 => Some(Self::Kill),
            3 => Some(Self::Move),
            4 => Some(Self::Connect),
            5 => Some(Self::System),
            6 => Some(Self::Empty),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Kill => "kill",
            Self::Move => "move",
            Self::Connect => "connect",
            Self::System => "system",
            Self::Empty => "empty",
        }
    }
}

impl fmt::Display for AtomicMemoryEffectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Signature form attached to a checked intrinsic binding (`0x2A INTRINSIC`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntrinsicSigKind {
    Concrete = 0,
    Pending = 1,
    Payload = 2,
    /// Open `'intrinsic` tag application carrying nominal `family: DeclId` + leaf variant.
    TargetTag = 3,
}

impl IntrinsicSigKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Concrete),
            1 => Some(Self::Pending),
            2 => Some(Self::Payload),
            3 => Some(Self::TargetTag),
            _ => None,
        }
    }
}

/// Checked intrinsic binding metadata stored compactly in `0x2A INTRINSIC`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IntrinsicBinding {
    pub comptime: bool,
    /// Stable numeric ID of the target intrinsic operation (`<= 0xFF_FFFE`).
    pub operation_id: u32,
    pub sig_kind: IntrinsicSigKind,
    /// Concrete primitive / pending type / payload type term in `SemanticPool`.
    pub sig_term: TermId,
}

/// Field layout family in an assignable place (`AssignPlace`, `BitAssign`, `BitUpdate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldOwner {
    Nominal(DeclId),
    Anonymous,
}

impl FieldOwner {
    #[inline]
    pub const fn to_raw(self) -> u32 {
        match self {
            Self::Nominal(d) => d.0,
            Self::Anonymous => SENTINEL_U32,
        }
    }

    #[inline]
    pub const fn from_raw(raw: u32) -> Self {
        if raw == SENTINEL_U32 {
            Self::Anonymous
        } else {
            Self::Nominal(DeclId(raw))
        }
    }
}

/// Single field projection step in a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlaceField {
    pub owner: FieldOwner,
    pub index: u32,
}

/// Decoded call argument (`8 B` in `extra`: 2 `u32` words).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallArgument {
    pub passing: ArgumentPassing,
    pub is_default: bool,
    pub parameter: u32,
    pub value: ExprId,
}

impl CallArgument {
    #[inline]
    pub const fn value_arg(parameter: u32, value: ExprId) -> Self {
        Self {
            passing: ArgumentPassing::Value,
            is_default: false,
            parameter,
            value,
        }
    }

    #[inline]
    pub fn encode(self) -> [u32; 2] {
        debug_assert!(self.parameter <= 0x00FF_FFFF);
        let word0 = (self.passing as u32 & 0x3)
            | ((self.is_default as u32) << 2)
            | ((self.parameter & 0x00FF_FFFF) << 8);
        [word0, self.value.0]
    }

    #[inline]
    pub fn decode(word0: u32, word1: u32) -> Self {
        let passing =
            ArgumentPassing::from_u8((word0 & 0x3) as u8).unwrap_or(ArgumentPassing::Value);
        let is_default = ((word0 >> 2) & 1) != 0;
        let parameter = word0 >> 8;
        Self {
            passing,
            is_default,
            parameter,
            value: ExprId(word1),
        }
    }
}

/// One algebraic effect operation identity (`declaration` + interned `SemanticPool` arg slice).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EffectOp {
    pub declaration: DeclId,
    pub arguments: ExtraSlice,
}

/// One match arm (`pattern`, optional `guard`, `body`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MatchArmRef {
    pub pattern: PatId,
    pub guard: ExprId,
    pub body: ExprId,
}

/// Input structure for constructing an algebraic effect handler (`0x19 EFFECT_HANDLE`).
/// The signature describes requester arguments. Capturing arms have one
/// additional trailing pattern for the control-supplied continuation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectHandlerInput<'a> {
    pub operation: EffectOp,
    pub abi: EffectAbi,
    pub is_inline: bool,
    pub fallback: Option<u32>,
    pub signature: TypeRef,
    pub arms: &'a [MatchArmRef],
}

/// Zero-allocation decoded view of an algebraic effect handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectHandlerView<'a> {
    pub operation: EffectOp,
    pub abi: EffectAbi,
    pub is_inline: bool,
    pub fallback: Option<u32>,
    pub signature: TypeRef,
    arms_raw: &'a [u32],
}

impl<'a> EffectHandlerView<'a> {
    #[inline]
    pub fn arm_count(&self) -> usize {
        self.arms_raw.len() / 3
    }

    #[inline]
    pub fn arm(&self, index: usize) -> MatchArmRef {
        let base = index * 3;
        MatchArmRef {
            pattern: PatId(self.arms_raw[base]),
            guard: ExprId(self.arms_raw[base + 1]),
            body: ExprId(self.arms_raw[base + 2]),
        }
    }

    #[inline]
    pub fn arms(&self) -> MatchArmsIter<'a> {
        MatchArmsIter {
            raw: self.arms_raw,
            idx: 0,
        }
    }
}

/// Relative bit-view selection (`BitUpdate`, `BitWritePointer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitSelection {
    Static {
        start: u32,
        end: u32,
    },
    Index(ExprId),
    Window {
        start: ExprId,
        end: ExprId,
        width: u32,
    },
}

/// Closure capture descriptor (`0x38 CLOSURE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CaptureSpec {
    pub binding: LocalIdx,
    pub ty: TypeRef,
    /// `ExprId::NONE` reads the lexical binding; otherwise evaluates initializer in enclosing scope.
    pub initializer: ExprId,
}

/// Object field entry (`0x32 OBJECT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjectEntry {
    pub name: OptSymId,
    pub value: ExprId,
}

/// Origin-bound host build metadata entry (`0x3E BUILD_METADATA`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BuildMetadataEntry {
    pub key: SymId,
    pub id: u64,
    pub term: OptTermId,
}

/// Contextual literal embedded inside a `NormalFormArgument`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContextualLiteral {
    Null,
    Unit,
    Symbol(SymId),
    Integer { spelling: SymId, negative: bool },
    Float { spelling: SymId, negative: bool },
}

/// Owned input builder representation for a recursive `NormalFormArgument`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NormalFormArgumentInput {
    Value(ExprId),
    ListSpread(ExprId),
    Literal {
        source: SourceRange,
        value: ContextualLiteral,
    },
    List {
        source: SourceRange,
        items: Vec<Self>,
    },
    Tuple {
        source: SourceRange,
        items: Vec<Self>,
    },
    If {
        source: SourceRange,
        condition: ExprId,
        then_input: Box<Self>,
        else_input: Box<Self>,
    },
    Block {
        source: SourceRange,
        statements: Vec<ExprId>,
        result: Option<Box<Self>>,
    },
    Match {
        source: SourceRange,
        value: ExprId,
        arms: Vec<NormalMatchArmInput>,
    },
}

/// Match arm inside [`NormalFormArgumentInput::Match`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalMatchArmInput {
    pub pattern: PatId,
    pub guard: ExprId,
    pub body: NormalFormArgumentInput,
}

/// Preparation step in a normal-form / nominal input schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NormalFormPreparation {
    pub before: u32,
    pub expression: ExprId,
}

/// Invocation-local evaluation schedule for normal-form / planned callable inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NormalFormInputPlanInput {
    pub order: Vec<u32>,
    pub bindings: Vec<LocalIdx>,
    pub preparations: Vec<NormalFormPreparation>,
}

/// Type projection entry `(slot, path)` inside `WithTypeInputs` (`0x71`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeProjectionInput {
    pub slot: u32,
    pub path: Vec<TypeComponent>,
}

/// Clause operands input for `ComptimeFunctionInstance` (`0x3C`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClauseOperandsInput {
    pub statements: Vec<ExprId>,
    pub arguments: Vec<ExprId>,
    pub observations: Vec<(u32, TermId)>,
}

/// Quote/splice port binding pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PortBinding {
    pub port: SymId,
    pub local: LocalIdx,
}

// ============================================================================
// Extra-pool encoding helpers (used by BodyIrBuilder)
// ============================================================================

/// Encode a recursive [`NormalFormArgumentInput`] into `extra` in bottom-up post-order,
/// returning its root [`ExtraIdx`].
pub fn encode_nf_arg(extra: &mut Vec<u32>, arg: &NormalFormArgumentInput) -> ExtraIdx {
    match arg {
        NormalFormArgumentInput::Value(expr) => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(0);
            extra.push(expr.0);
            idx
        }
        NormalFormArgumentInput::ListSpread(expr) => {
            let idx = ExtraIdx::from_usize(extra.len());
            extra.push(1);
            extra.push(expr.0);
            idx
        }
        NormalFormArgumentInput::Literal { source, value } => {
            let idx = ExtraIdx::from_usize(extra.len());
            let (tag, payload) = match *value {
                ContextualLiteral::Null => (0u32, 0u32),
                ContextualLiteral::Unit => (1u32, 0u32),
                ContextualLiteral::Symbol(sym) => (2u32, sym.0),
                ContextualLiteral::Integer { spelling, negative } => {
                    (if negative { 4 } else { 3 }, spelling.0)
                }
                ContextualLiteral::Float { spelling, negative } => {
                    (if negative { 6 } else { 5 }, spelling.0)
                }
            };
            extra.extend_from_slice(&[2, source.start, source.end, tag, payload]);
            idx
        }
        NormalFormArgumentInput::List { source, items } => {
            let child_offs: Vec<u32> = items.iter().map(|it| encode_nf_arg(extra, it).0).collect();
            let idx = ExtraIdx::from_usize(extra.len());
            extra.extend_from_slice(&[3, source.start, source.end, child_offs.len() as u32]);
            extra.extend_from_slice(&child_offs);
            idx
        }
        NormalFormArgumentInput::Tuple { source, items } => {
            let child_offs: Vec<u32> = items.iter().map(|it| encode_nf_arg(extra, it).0).collect();
            let idx = ExtraIdx::from_usize(extra.len());
            extra.extend_from_slice(&[4, source.start, source.end, child_offs.len() as u32]);
            extra.extend_from_slice(&child_offs);
            idx
        }
        NormalFormArgumentInput::If {
            source,
            condition,
            then_input,
            else_input,
        } => {
            let then_off = encode_nf_arg(extra, then_input);
            let else_off = encode_nf_arg(extra, else_input);
            let idx = ExtraIdx::from_usize(extra.len());
            extra.extend_from_slice(&[
                5,
                source.start,
                source.end,
                condition.0,
                then_off.0,
                else_off.0,
            ]);
            idx
        }
        NormalFormArgumentInput::Block {
            source,
            statements,
            result,
        } => {
            let res_off = result
                .as_deref()
                .map_or(ExtraIdx::NONE, |r| encode_nf_arg(extra, r));
            let idx = ExtraIdx::from_usize(extra.len());
            extra.extend_from_slice(&[6, source.start, source.end, statements.len() as u32]);
            for s in statements {
                extra.push(s.0);
            }
            extra.push(res_off.0);
            idx
        }
        NormalFormArgumentInput::Match {
            source,
            value,
            arms,
        } => {
            let body_offs: Vec<u32> = arms
                .iter()
                .map(|a| encode_nf_arg(extra, &a.body).0)
                .collect();
            let idx = ExtraIdx::from_usize(extra.len());
            extra.extend_from_slice(&[7, source.start, source.end, value.0, arms.len() as u32]);
            for (arm, body_off) in arms.iter().zip(body_offs) {
                extra.extend_from_slice(&[arm.pattern.0, arm.guard.0, body_off]);
            }
            idx
        }
    }
}

/// Encode a [`NormalFormInputPlanInput`] into `extra`, returning its [`ExtraIdx`].
pub fn encode_nf_plan(extra: &mut Vec<u32>, plan: &NormalFormInputPlanInput) -> ExtraIdx {
    let idx = ExtraIdx::from_usize(extra.len());
    extra.push(plan.order.len() as u32);
    extra.push(plan.bindings.len() as u32);
    extra.push(plan.preparations.len() as u32);
    extra.extend_from_slice(&plan.order);
    for b in &plan.bindings {
        extra.push(b.0);
    }
    for p in &plan.preparations {
        extra.push(p.before);
        extra.push(p.expression.0);
    }
    idx
}

/// Encode a slice of [`BitSelection`]s into `extra` (without leading length; caller writes `sel_len`).
pub fn encode_bit_selections(extra: &mut Vec<u32>, selections: &[BitSelection]) {
    for sel in selections {
        match *sel {
            BitSelection::Static { start, end } => extra.extend_from_slice(&[0, start, end]),
            BitSelection::Index(index) => extra.extend_from_slice(&[1, index.0]),
            BitSelection::Window { start, end, width } => {
                extra.extend_from_slice(&[2, start.0, end.0, width])
            }
        }
    }
}

/// Encode an [`EffectHandlerInput`] into `extra`, returning its [`ExtraIdx`].
pub fn encode_effect_handler(extra: &mut Vec<u32>, handler: &EffectHandlerInput<'_>) -> ExtraIdx {
    let idx = ExtraIdx::from_usize(extra.len());
    let abi_word = (handler.abi as u32) | ((handler.is_inline as u32) << 8);
    extra.extend_from_slice(&[
        handler.operation.declaration.0,
        handler.operation.arguments.start,
        handler.operation.arguments.len,
        abi_word,
        handler.fallback.unwrap_or(SENTINEL_U32),
        handler.signature.core.0,
        handler.signature.env.0,
        handler.arms.len() as u32,
    ]);
    for arm in handler.arms {
        extra.extend_from_slice(&[arm.pattern.0, arm.guard.0, arm.body.0]);
    }
    idx
}

// ============================================================================
// Zero-allocation iterators & slice views over `BodyIr.extra`
// ============================================================================

/// Zero-allocation iterator over `ExprId`s encoded consecutively in `extra`.
#[derive(Clone, Copy, Debug)]
pub struct ExprSlice<'a> {
    raw: &'a [u32],
}

impl<'a> ExprSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    #[inline]
    pub const fn get(&self, index: usize) -> Option<ExprId> {
        if index < self.raw.len() {
            Some(ExprId(self.raw[index]))
        } else {
            None
        }
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = ExprId> + DoubleEndedIterator + 'a {
        self.raw.iter().copied().map(ExprId)
    }
}

/// Zero-allocation slice view over `LocalIdx`s encoded in `extra`.
#[derive(Clone, Copy, Debug)]
pub struct LocalSlice<'a> {
    raw: &'a [u32],
}

impl<'a> LocalSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = LocalIdx> + DoubleEndedIterator + 'a {
        self.raw.iter().copied().map(LocalIdx)
    }
}

/// Zero-allocation slice view over `DeclId`s encoded in `extra`.
#[derive(Clone, Copy, Debug)]
pub struct DeclSlice<'a> {
    raw: &'a [u32],
}

impl<'a> DeclSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = DeclId> + DoubleEndedIterator + 'a {
        self.raw.iter().copied().map(DeclId)
    }
}

/// Zero-allocation iterator over [`MatchArmRef`] encoded as 3-word triples.
#[derive(Clone, Debug)]
pub struct MatchArmsIter<'a> {
    raw: &'a [u32],
    idx: usize,
}

impl<'a> MatchArmsIter<'a> {
    #[inline]
    pub fn new(raw: &'a [u32]) -> Self {
        Self { raw, idx: 0 }
    }
}

impl Iterator for MatchArmsIter<'_> {
    type Item = MatchArmRef;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.idx + 3 <= self.raw.len() {
            let arm = MatchArmRef {
                pattern: PatId(self.raw[self.idx]),
                guard: ExprId(self.raw[self.idx + 1]),
                body: ExprId(self.raw[self.idx + 2]),
            };
            self.idx += 3;
            Some(arm)
        } else {
            None
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = (self.raw.len() - self.idx) / 3;
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for MatchArmsIter<'_> {}

/// Zero-allocation view over [`CallArgument`]s encoded as 2-word pairs.
#[derive(Clone, Copy, Debug)]
pub struct CallArgsSlice<'a> {
    raw: &'a [u32],
}

impl<'a> CallArgsSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 2
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 2
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<CallArgument> {
        let base = index * 2;
        if base + 2 <= self.raw.len() {
            Some(CallArgument::decode(self.raw[base], self.raw[base + 1]))
        } else {
            None
        }
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = CallArgument> + 'a {
        self.raw
            .chunks_exact(2)
            .map(|pair| CallArgument::decode(pair[0], pair[1]))
    }
}

/// Zero-allocation view over [`EffectOp`]s encoded as 3-word triples.
#[derive(Clone, Copy, Debug)]
pub struct EffectOpsSlice<'a> {
    raw: &'a [u32],
}

impl<'a> EffectOpsSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 3
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 3
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EffectOp> + 'a {
        self.raw.chunks_exact(3).map(|w| EffectOp {
            declaration: DeclId(w[0]),
            arguments: ExtraSlice {
                start: w[1],
                len: w[2],
            },
        })
    }
}

/// Zero-allocation view over a place's root local + field projection chain.
#[derive(Clone, Copy, Debug)]
pub struct PlaceView<'a> {
    pub root: LocalIdx,
    fields_raw: &'a [u32],
}

impl<'a> PlaceView<'a> {
    #[inline]
    pub const fn new(root: LocalIdx, fields_raw: &'a [u32]) -> Self {
        Self { root, fields_raw }
    }

    #[inline]
    pub const fn field_count(&self) -> usize {
        self.fields_raw.len() / 2
    }

    #[inline]
    pub fn fields(&self) -> impl ExactSizeIterator<Item = PlaceField> + 'a {
        self.fields_raw.chunks_exact(2).map(|w| PlaceField {
            owner: FieldOwner::from_raw(w[0]),
            index: w[1],
        })
    }
}

/// Zero-allocation iterator over [`BitSelection`]s encoded in `extra`.
#[derive(Clone, Debug)]
pub struct BitSelectionsIter<'a> {
    extra: &'a [u32],
    cursor: usize,
    remaining: usize,
}

impl<'a> BitSelectionsIter<'a> {
    /// Runtime operands in evaluation order, excluding static ranges.
    pub fn operands(self) -> impl Iterator<Item = ExprId> + 'a {
        self.flat_map(|selection| match selection {
            BitSelection::Static { .. } => [None, None],
            BitSelection::Index(index) => [Some(index), None],
            BitSelection::Window { start, end, .. } => [Some(start), Some(end)],
        })
        .flatten()
    }

    #[inline]
    pub const fn new(extra: &'a [u32], start: usize, count: usize) -> Self {
        Self {
            extra,
            cursor: start,
            remaining: count,
        }
    }
}

impl Iterator for BitSelectionsIter<'_> {
    type Item = BitSelection;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 || self.cursor >= self.extra.len() {
            return None;
        }
        self.remaining -= 1;
        let tag = self.extra[self.cursor];
        match tag {
            0 => {
                let start = self.extra[self.cursor + 1];
                let end = self.extra[self.cursor + 2];
                self.cursor += 3;
                Some(BitSelection::Static { start, end })
            }
            1 => {
                let index = ExprId(self.extra[self.cursor + 1]);
                self.cursor += 2;
                Some(BitSelection::Index(index))
            }
            2 => {
                let start = ExprId(self.extra[self.cursor + 1]);
                let end = ExprId(self.extra[self.cursor + 2]);
                let width = self.extra[self.cursor + 3];
                self.cursor += 4;
                Some(BitSelection::Window { start, end, width })
            }
            _ => {
                self.remaining = 0;
                None
            }
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for BitSelectionsIter<'_> {}

/// Zero-allocation view over closure captures (`4` words per capture).
#[derive(Clone, Copy, Debug)]
pub struct CapturesSlice<'a> {
    raw: &'a [u32],
}

impl<'a> CapturesSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 4
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 4
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = CaptureSpec> + 'a {
        self.raw.chunks_exact(4).map(|w| CaptureSpec {
            binding: LocalIdx(w[0]),
            ty: TypeRef {
                core: TermId(w[1]),
                env: RuntimeEnvId(w[2]),
            },
            initializer: ExprId(w[3]),
        })
    }
}

/// Zero-allocation view over `Object` entries (`2` words per entry).
#[derive(Clone, Copy, Debug)]
pub struct ObjectEntriesSlice<'a> {
    raw: &'a [u32],
}

impl<'a> ObjectEntriesSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 2
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 2
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = ObjectEntry> + 'a {
        self.raw.chunks_exact(2).map(|w| ObjectEntry {
            name: OptSymId(w[0]),
            value: ExprId(w[1]),
        })
    }
}

/// Zero-allocation view over `BuildMetadata` entries (`4` words per entry).
#[derive(Clone, Copy, Debug)]
pub struct BuildMetadataEntriesSlice<'a> {
    raw: &'a [u32],
}

impl<'a> BuildMetadataEntriesSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 4
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 4
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = BuildMetadataEntry> + 'a {
        self.raw.chunks_exact(4).map(|w| BuildMetadataEntry {
            key: SymId(w[0]),
            id: pack2(w[1], w[2]),
            term: OptTermId(w[3]),
        })
    }
}

/// Zero-allocation view over `ClauseOperands` (`0x3C COMPTIME_FN_INSTANCE`).
#[derive(Clone, Copy, Debug)]
pub struct ClauseOperandsView<'a> {
    pub statements: ExprSlice<'a>,
    pub arguments: ExprSlice<'a>,
    obs_raw: &'a [u32],
}

impl<'a> ClauseOperandsView<'a> {
    #[inline]
    pub const fn observation_count(&self) -> usize {
        self.obs_raw.len() / 2
    }

    #[inline]
    pub fn observations(&self) -> impl ExactSizeIterator<Item = (u32, TermId)> + 'a {
        self.obs_raw.chunks_exact(2).map(|w| (w[0], TermId(w[1])))
    }
}

/// Zero-allocation view over [`NormalFormPreparation`]s (`2` words each).
#[derive(Clone, Copy, Debug)]
pub struct NfPrepsSlice<'a> {
    raw: &'a [u32],
}

impl<'a> NfPrepsSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 2
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 2
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = NormalFormPreparation> + 'a {
        self.raw.chunks_exact(2).map(|w| NormalFormPreparation {
            before: w[0],
            expression: ExprId(w[1]),
        })
    }
}

/// Zero-allocation view over a [`NormalFormInputPlanInput`] in `extra`.
#[derive(Clone, Copy, Debug)]
pub struct NfPlanView<'a> {
    pub order: &'a [u32],
    pub bindings: LocalSlice<'a>,
    pub preparations: NfPrepsSlice<'a>,
}

impl<'a> NfPlanView<'a> {
    pub fn decode(extra: &'a [u32], idx: ExtraIdx) -> Self {
        let base = idx.index();
        let order_len = extra[base] as usize;
        let bind_len = extra[base + 1] as usize;
        let prep_len = extra[base + 2] as usize;
        let o_start = base + 3;
        let b_start = o_start + order_len;
        let p_start = b_start + bind_len;
        Self {
            order: &extra[o_start..b_start],
            bindings: LocalSlice::new(&extra[b_start..p_start]),
            preparations: NfPrepsSlice::new(&extra[p_start..p_start + prep_len * 2]),
        }
    }
}

/// Zero-allocation view over an encoded `NormalFormArgument` offset list.
#[derive(Clone, Copy, Debug)]
pub struct NfArgsSlice<'a> {
    extra: &'a [u32],
    offsets: &'a [u32],
}

impl<'a> NfArgsSlice<'a> {
    #[inline]
    pub const fn new(extra: &'a [u32], offsets: &'a [u32]) -> Self {
        Self { extra, offsets }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.offsets.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<NfArgView<'a>> {
        self.offsets
            .get(index)
            .map(|&off| decode_nf_arg(self.extra, ExtraIdx(off)))
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = NfArgView<'a>> + 'a {
        let extra = self.extra;
        self.offsets
            .iter()
            .copied()
            .map(move |off| decode_nf_arg(extra, ExtraIdx(off)))
    }
}

/// Zero-allocation view over a single match arm inside `NfArgView::Match`.
#[derive(Clone, Copy, Debug)]
pub struct NfMatchArmView<'a> {
    pub pattern: PatId,
    pub guard: ExprId,
    pub body: NfArgView<'a>,
}

/// Zero-allocation decoded view of a recursive `NormalFormArgument`.
#[derive(Clone, Copy, Debug)]
pub enum NfArgView<'a> {
    Value(ExprId),
    ListSpread(ExprId),
    Literal {
        source: SourceRange,
        value: ContextualLiteral,
    },
    List {
        source: SourceRange,
        items: NfArgsSlice<'a>,
    },
    Tuple {
        source: SourceRange,
        items: NfArgsSlice<'a>,
    },
    If {
        source: SourceRange,
        condition: ExprId,
        then_off: ExtraIdx,
        else_off: ExtraIdx,
        extra: &'a [u32],
    },
    Block {
        source: SourceRange,
        statements: ExprSlice<'a>,
        result_off: ExtraIdx,
        extra: &'a [u32],
    },
    Match {
        source: SourceRange,
        value: ExprId,
        arms_raw: &'a [u32],
        extra: &'a [u32],
    },
    Invalid,
}

impl<'a> NfArgView<'a> {
    /// Decode the `then` branch when `self` is [`NfArgView::If`].
    #[inline]
    pub fn if_branches(&self) -> Option<(NfArgView<'a>, NfArgView<'a>)> {
        match *self {
            Self::If {
                then_off,
                else_off,
                extra,
                ..
            } => Some((
                decode_nf_arg(extra, then_off),
                decode_nf_arg(extra, else_off),
            )),
            _ => None,
        }
    }

    /// Decode the optional tail result when `self` is [`NfArgView::Block`].
    #[inline]
    pub fn block_result(&self) -> Option<NfArgView<'a>> {
        match *self {
            Self::Block {
                result_off, extra, ..
            } if result_off.is_some() => Some(decode_nf_arg(extra, result_off)),
            _ => None,
        }
    }

    /// Iterate arms when `self` is [`NfArgView::Match`].
    #[inline]
    pub fn match_arms(&self) -> Option<impl ExactSizeIterator<Item = NfMatchArmView<'a>> + 'a> {
        match *self {
            Self::Match {
                arms_raw, extra, ..
            } => Some(arms_raw.chunks_exact(3).map(move |w| NfMatchArmView {
                pattern: PatId(w[0]),
                guard: ExprId(w[1]),
                body: decode_nf_arg(extra, ExtraIdx(w[2])),
            })),
            _ => None,
        }
    }
}

/// Decode a single `NormalFormArgument` at `idx` inside `extra`.
pub fn decode_nf_arg<'a>(extra: &'a [u32], idx: ExtraIdx) -> NfArgView<'a> {
    let base = idx.index();
    let Some(&tag) = extra.get(base) else {
        return NfArgView::Invalid;
    };
    match tag {
        0 => NfArgView::Value(ExprId(extra[base + 1])),
        1 => NfArgView::ListSpread(ExprId(extra[base + 1])),
        2 => {
            let source = SourceRange {
                start: extra[base + 1],
                end: extra[base + 2],
            };
            let lit_tag = extra[base + 3];
            let payload = extra[base + 4];
            let value = match lit_tag {
                0 => ContextualLiteral::Null,
                1 => ContextualLiteral::Unit,
                2 => ContextualLiteral::Symbol(SymId(payload)),
                3 => ContextualLiteral::Integer {
                    spelling: SymId(payload),
                    negative: false,
                },
                4 => ContextualLiteral::Integer {
                    spelling: SymId(payload),
                    negative: true,
                },
                5 => ContextualLiteral::Float {
                    spelling: SymId(payload),
                    negative: false,
                },
                6 => ContextualLiteral::Float {
                    spelling: SymId(payload),
                    negative: true,
                },
                _ => return NfArgView::Invalid,
            };
            NfArgView::Literal { source, value }
        }
        3 => {
            let source = SourceRange {
                start: extra[base + 1],
                end: extra[base + 2],
            };
            let len = extra[base + 3] as usize;
            NfArgView::List {
                source,
                items: NfArgsSlice::new(extra, &extra[base + 4..base + 4 + len]),
            }
        }
        4 => {
            let source = SourceRange {
                start: extra[base + 1],
                end: extra[base + 2],
            };
            let len = extra[base + 3] as usize;
            NfArgView::Tuple {
                source,
                items: NfArgsSlice::new(extra, &extra[base + 4..base + 4 + len]),
            }
        }
        5 => NfArgView::If {
            source: SourceRange {
                start: extra[base + 1],
                end: extra[base + 2],
            },
            condition: ExprId(extra[base + 3]),
            then_off: ExtraIdx(extra[base + 4]),
            else_off: ExtraIdx(extra[base + 5]),
            extra,
        },
        6 => {
            let source = SourceRange {
                start: extra[base + 1],
                end: extra[base + 2],
            };
            let stmts_len = extra[base + 3] as usize;
            let stmts_start = base + 4;
            let res_off = ExtraIdx(extra[stmts_start + stmts_len]);
            NfArgView::Block {
                source,
                statements: ExprSlice::new(&extra[stmts_start..stmts_start + stmts_len]),
                result_off: res_off,
                extra,
            }
        }
        7 => {
            let source = SourceRange {
                start: extra[base + 1],
                end: extra[base + 2],
            };
            let value = ExprId(extra[base + 3]);
            let arms_len = extra[base + 4] as usize;
            NfArgView::Match {
                source,
                value,
                arms_raw: &extra[base + 5..base + 5 + arms_len * 3],
                extra,
            }
        }
        _ => NfArgView::Invalid,
    }
}

/// Zero-allocation iterator over `TypeProjections` inside `0x71 WITH_TYPE_INPUTS`.
#[derive(Clone, Copy, Debug)]
pub struct TypeProjectionsView<'a> {
    raw: &'a [u32],
    count: usize,
}

impl<'a> TypeProjectionsView<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32], count: usize) -> Self {
        Self { raw, count }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub fn iter(&self) -> TypeProjectionsIter<'a> {
        TypeProjectionsIter {
            raw: self.raw,
            cursor: 0,
            remaining: self.count,
        }
    }
}

/// Iterator yielding `(slot, component_raw_slice)` for `WithTypeInputs`.
#[derive(Clone, Debug)]
pub struct TypeProjectionsIter<'a> {
    raw: &'a [u32],
    cursor: usize,
    remaining: usize,
}

impl<'a> Iterator for TypeProjectionsIter<'a> {
    type Item = (u32, &'a [u32]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 || self.cursor + 2 > self.raw.len() {
            return None;
        }
        self.remaining -= 1;
        let slot = self.raw[self.cursor];
        let path_len = self.raw[self.cursor + 1] as usize;
        let path = &self.raw[self.cursor + 2..self.cursor + 2 + path_len];
        self.cursor += 2 + path_len;
        Some((slot, path))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for TypeProjectionsIter<'_> {}

/// Zero-allocation view over `EffectHandlerView`s inside `0x19 EFFECT_HANDLE`.
#[derive(Clone, Copy, Debug)]
pub struct EffectHandlersSlice<'a> {
    extra: &'a [u32],
    offsets: &'a [u32],
}

impl<'a> EffectHandlersSlice<'a> {
    #[inline]
    pub const fn new(extra: &'a [u32], offsets: &'a [u32]) -> Self {
        Self { extra, offsets }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.offsets.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<EffectHandlerView<'a>> {
        let &off = self.offsets.get(index)?;
        Some(decode_effect_handler(self.extra, ExtraIdx(off)))
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EffectHandlerView<'a>> + 'a {
        let extra = self.extra;
        self.offsets
            .iter()
            .copied()
            .map(move |off| decode_effect_handler(extra, ExtraIdx(off)))
    }
}

fn decode_effect_handler<'a>(extra: &'a [u32], idx: ExtraIdx) -> EffectHandlerView<'a> {
    let base = idx.index();
    let arms_len = extra[base + 7] as usize;
    let abi_word = extra[base + 3];
    EffectHandlerView {
        operation: EffectOp {
            declaration: DeclId(extra[base]),
            arguments: ExtraSlice {
                start: extra[base + 1],
                len: extra[base + 2],
            },
        },
        abi: EffectAbi::from_u8((abi_word & 0xFF) as u8).unwrap_or(EffectAbi::Direct),
        is_inline: (abi_word & (1 << 8)) != 0,
        fallback: (extra[base + 4] != SENTINEL_U32).then_some(extra[base + 4]),
        signature: TypeRef {
            core: TermId(extra[base + 5]),
            env: RuntimeEnvId(extra[base + 6]),
        },
        arms_raw: &extra[base + 8..base + 8 + arms_len * 3],
    }
}

/// Zero-allocation view over `(LocalIdx, ExprId)` captures in `0x8F PUBLISH_LOCAL_DEF`.
#[derive(Clone, Copy, Debug)]
pub struct PublishCapturesSlice<'a> {
    raw: &'a [u32],
}

impl<'a> PublishCapturesSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 2
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 2
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (LocalIdx, ExprId)> + 'a {
        self.raw
            .chunks_exact(2)
            .map(|w| (LocalIdx(w[0]), ExprId(w[1])))
    }
}

/// Zero-allocation view over [`PortBinding`] pairs in `0x99 QUOTE_EXPR` / `0x9A SPLICE_EXPR`.
#[derive(Clone, Copy, Debug)]
pub struct PortBindingsSlice<'a> {
    raw: &'a [u32],
}

impl<'a> PortBindingsSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 2
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 2
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = PortBinding> + 'a {
        self.raw.chunks_exact(2).map(|w| PortBinding {
            port: SymId(w[0]),
            local: LocalIdx(w[1]),
        })
    }
}

/// Zero-allocation view over `TypeRef` pairs (`2` words each) in `extra`.
#[derive(Clone, Copy, Debug)]
pub struct TypeRefSlice<'a> {
    raw: &'a [u32],
}

impl<'a> TypeRefSlice<'a> {
    #[inline]
    pub const fn new(raw: &'a [u32]) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.len() / 2
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.len() < 2
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = TypeRef> + 'a {
        self.raw.chunks_exact(2).map(|w| TypeRef {
            core: TermId(w[0]),
            env: RuntimeEnvId(w[1]),
        })
    }
}

/// Zero-allocation view over packed `comptime_parameters` bitset in `0x6E FUNCTION_TYPE`.
#[derive(Clone, Copy, Debug)]
pub struct BitsetView<'a> {
    words: &'a [u32],
    bit_len: usize,
}

impl<'a> BitsetView<'a> {
    #[inline]
    pub const fn new(words: &'a [u32], bit_len: usize) -> Self {
        Self { words, bit_len }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.bit_len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.bit_len == 0
    }

    #[inline]
    pub fn get(&self, index: usize) -> bool {
        if index >= self.bit_len {
            return false;
        }
        ((self.words[index / 32] >> (index % 32)) & 1) != 0
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = bool> + 'a {
        let words = self.words;
        (0..self.bit_len).map(move |i| ((words[i / 32] >> (i % 32)) & 1) != 0)
    }
}

// ============================================================================
// Ergonomic zero-allocation `ExprView<'a>` covering ALL 166+ ops
// ============================================================================

/// Zero-allocation typed decode view of any expression node in a `BodyIr` / `BodyIrRef`.
#[derive(Clone, Debug)]
pub enum ExprView<'a> {
    // --- A. Literals, locals, functions, frozen/staged values ---
    Unit,
    LitBool(bool),
    LitChar(char),
    LitF16(u16),
    LitBf16(u16),
    LitF32(u32),
    LitF64(u64),
    LitI64(i64),
    LitU64(u64),
    LitStr(SymId),
    LitSym(SymId),
    LitTerm(TermId),
    LitPendingNum {
        is_float: bool,
        negative: bool,
        spelling: SymId,
    },
    Local(LocalIdx),
    Function(DeclId),
    TypeValue(TypeRef),
    ComptimeValue(TypeRef),
    StagedValue(TypeRef),

    // --- B. Optional, error results & algebraic effects ---
    OptionalPresent(ExprId),
    OptionalAbsent,
    ErrorConvert {
        conversion: ErrorConversion,
        value: ExprId,
    },
    EffectResume(ExprId),
    EffectComputation {
        body: ExprId,
        effects: EffectOpsSlice<'a>,
    },
    EffectRun {
        computation: ExprId,
        slots: &'a [u32],
    },
    EffectRequest {
        operation: EffectOp,
        abi: EffectAbi,
        allowed_index: u32,
        signature: TypeRef,
        arguments: ExprSlice<'a>,
    },
    EffectHandle {
        computation: ExprId,
        handlers: EffectHandlersSlice<'a>,
        outer: EffectOpsSlice<'a>,
    },

    // --- C. Bindings, assignment, control flow, match & calls ---
    Block {
        statements: ExprSlice<'a>,
        result: ExprId,
    },
    CallPrep {
        statements: ExprSlice<'a>,
        result: ExprId,
    },
    Let {
        binding: LocalIdx,
        value: ExprId,
    },
    LetPattern {
        pattern: PatId,
        value: ExprId,
        guard: ExprId,
        otherwise: ExprId,
    },
    AssignLocal {
        root: LocalIdx,
        value: ExprId,
    },
    AssignPlace {
        place: PlaceView<'a>,
        value: ExprId,
    },
    If {
        condition: ExprId,
        then_branch: ExprId,
        else_branch: ExprId,
    },
    Match {
        value: ExprId,
        match_plan: MatchPlanIdx,
        arms_raw: &'a [u32],
    },
    Loop {
        identity: LocalIdx,
        body: ExprId,
    },
    Break(LocalIdx),
    Continue(LocalIdx),
    Return(ExprId),
    Discard(ExprId),
    UnsafeScope(ExprId),
    Call {
        callee: ExprId,
        arguments: CallArgsSlice<'a>,
        env_arguments: ExprSlice<'a>,
        parameter_bindings: LocalSlice<'a>,
    },
    CallSimple {
        callee: ExprId,
        arguments: ExprSlice<'a>,
    },
    Intrinsic {
        family: DeclId,
        variant: u32,
        binding: Option<IntrinsicBinding>,
        inputs: ExprSlice<'a>,
    },
    DynCast {
        value: ExprId,
        interface: DeclId,
        interface_arguments: ExtraSlice,
        subject: TypeRef,
        by_pointer: bool,
        env_arguments: ExprSlice<'a>,
        env_identities: TypeRefSlice<'a>,
    },
    DynCall {
        receiver: ExprId,
        interface: DeclId,
        interface_arguments: ExtraSlice,
        member: DeclId,
        by_value_receiver: bool,
        arguments: CallArgsSlice<'a>,
        parameter_bindings: LocalSlice<'a>,
    },

    // --- D. Aggregates, field projection, closures & callable instances ---
    Tuple(ExprSlice<'a>),
    Array(ExprSlice<'a>),
    TypeList(ExprSlice<'a>),
    Record {
        declaration: DeclId,
        fields: ExprSlice<'a>,
    },
    AnonRecord(ExprSlice<'a>),
    Object(ObjectEntriesSlice<'a>),
    VariantUnit {
        declaration: DeclId,
        index: u32,
    },
    Variant {
        declaration: DeclId,
        index: u32,
        fields: ExprSlice<'a>,
    },
    Field {
        value: ExprId,
        declaration: OptDeclId,
        index: u32,
    },
    AnonField {
        value: ExprId,
        name: OptSymId,
        index: u32,
    },
    NamedField {
        value: ExprId,
        name: SymId,
    },
    Closure {
        body: ExprId,
        parameters: LocalSlice<'a>,
        captures: CapturesSlice<'a>,
    },
    FunctionInstance {
        declaration: DeclId,
        arguments: ExtraSlice,
    },
    TraitMethod {
        interface: DeclId,
        member: DeclId,
        interface_arguments: ExtraSlice,
        method_arguments: ExtraSlice,
        subject: TypeRef,
    },
    AssociatedValue {
        interface: DeclId,
        member: DeclId,
        interface_arguments: ExtraSlice,
        subject: TypeRef,
    },
    ComptimeFnInstance {
        declaration: DeclId,
        inputs: ClauseOperandsView<'a>,
    },
    PlannedFnInstance {
        declaration: DeclId,
        arguments: NfArgsSlice<'a>,
        plan: Option<NfPlanView<'a>>,
    },
    BuildMetadata {
        owner: u64,
        selector: ExprId,
        entries: BuildMetadataEntriesSlice<'a>,
    },

    // --- E. Scalar arithmetic, comparisons, logic & bit vectors ---
    IntNeg(ExprId),
    IntBinary {
        op: IntegerOp,
        left: ExprId,
        right: ExprId,
    },
    FloatNeg(ExprId),
    FloatBinary {
        op: FloatOp,
        left: ExprId,
        right: ExprId,
    },
    ScalarEq(ExprId, ExprId),
    TemplateEq(ExprId, ExprId),
    ScalarLe(ExprId, ExprId),
    ScalarLt(ExprId, ExprId),
    ScalarGt(ExprId, ExprId),
    ScalarGe(ExprId, ExprId),
    BitEq(ExprId, ExprId),
    Not(ExprId),
    And(ExprId, ExprId),
    Or(ExprId, ExprId),
    UnaryConv {
        op: UnaryConvOp,
        operand: ExprId,
    },
    BitIndex(ExprId, ExprId),
    BitConcat(ExprId, ExprId),
    BitSlice {
        value: ExprId,
        start: u32,
        end: u32,
    },
    BitWindow {
        value: ExprId,
        start: ExprId,
        end: ExprId,
    },
    BitAssign {
        place: PlaceView<'a>,
        storage_type: TypeRef,
        start: u32,
        end: u32,
        value: ExprId,
    },
    BitUpdate {
        place: PlaceView<'a>,
        storage_type: TypeRef,
        selections: BitSelectionsIter<'a>,
        value: ExprId,
    },
    BitWritePtr {
        pointer: ExprId,
        selections: BitSelectionsIter<'a>,
        value: ExprId,
    },

    // --- F. Runtime pointers (illegal in ComptimeVm) ---
    AddressOf(ExprId),
    ConstAddress {
        declaration: DeclId,
        value: ExprId,
    },
    StaticAddress(DeclId),
    ReadPtr(ExprId),
    WritePtr {
        pointer: ExprId,
        value: ExprId,
    },
    PtrField {
        pointer: ExprId,
        declaration: OptDeclId,
        index: u32,
    },
    PtrAnonField {
        pointer: ExprId,
        name: OptSymId,
        index: u32,
    },

    // --- G. Type constructors, normal forms & staged inline ---
    TypeUnary {
        op: TypeUnaryOp,
        operand: ExprId,
    },
    TraitObjectType {
        interface: DeclId,
        arguments: ExprSlice<'a>,
    },
    ClosureType {
        environment: ExprSlice<'a>,
        signature: ExprId,
    },
    FunctionType {
        comptime: bool,
        comptime_parameters: BitsetView<'a>,
        parameters: ExprSlice<'a>,
    },
    FunctionResultType {
        signature: ExprId,
        result: ExprId,
    },
    NominalType {
        declaration: DeclId,
        preparations: NfPrepsSlice<'a>,
        bindings: Option<LocalSlice<'a>>,
        /// Formal slot of each explicit input in evaluation order. Omitted
        /// slots receive their declaration defaults after the last input.
        order: Option<&'a [u32]>,
        arguments: NfArgsSlice<'a>,
    },
    WithTypeInputs {
        projections: TypeProjectionsView<'a>,
        preparations: NfPrepsSlice<'a>,
        parameters: DeclSlice<'a>,
        arguments: NfArgsSlice<'a>,
        body: ExprId,
    },
    CheckTypeAlias {
        declaration: DeclId,
        preparations: NfPrepsSlice<'a>,
        bindings: Option<LocalSlice<'a>>,
        order: Option<&'a [u32]>,
        arguments: NfArgsSlice<'a>,
        body: ExprId,
    },
    NormalFormType {
        head: DeclId,
        arguments: NfArgsSlice<'a>,
        plan: Option<NfPlanView<'a>>,
    },
    ApplyNormalForm {
        callee: ExprId,
        input_ids: DeclSlice<'a>,
        arguments: NfArgsSlice<'a>,
        plan: Option<NfPlanView<'a>>,
    },
    TypeEqual(ExprId, ExprId),

    // --- H. Reflection, diagnostics, comptime construction & list/object/text ---
    ReflectUnary {
        op: ReflectUnaryOp,
        operand: ExprId,
    },
    ImplicitQuery {
        kind: ImplicitQueryKind,
        operand: ExprId,
    },
    EnumStructure {
        subject: ExprId,
        query: EnumStructureQuery,
    },
    TypeKind {
        kind: TypeKindQuery,
        operand: ExprId,
    },
    TypeQualified {
        qualifier: TypeQualifier,
        operand: ExprId,
    },
    TypeLayout {
        query: TypeLayoutQuery,
        operand: ExprId,
    },
    ObjectEdit {
        subject: ExprId,
        operation: ObjectEditKind,
    },
    ObjectQuery {
        subject: ExprId,
        query: ObjectQueryKind,
    },
    TextQuery {
        subject: ExprId,
        query: TextQueryKind,
    },
    TypeListIndex(ExprId, ExprId),
    ListConcat(ExprId, ExprId),
    TypeHasField {
        subject: ExprId,
        field: ExprId,
    },
    TypeFieldType {
        subject: ExprId,
        field: ExprId,
    },
    StructFieldType {
        subject: ExprId,
        field: ExprId,
    },
    FieldPtr {
        pointer: ExprId,
        field: ExprId,
    },
    FieldValue {
        value: ExprId,
        field: ExprId,
    },
    ConstructStruct {
        fields: ExprId,
    },
    ConstructEnum {
        variant: ExprId,
        fields: ExprId,
    },
    VariantFieldType {
        subject: ExprId,
        variant: ExprId,
        field: ExprId,
    },
    ComptimeFieldEntry {
        value: ExprId,
        field: ExprId,
        ty: ExprId,
    },
    EnumVariantFieldPtr {
        pointer: ExprId,
        variant: ExprId,
        field: ExprId,
    },
    CompileError(ExprId),
    EmitDiagnostic(ExprId),
    BuildNominal {
        kind: BuildNominalKind,
        packet: ExprId,
    },
    PublishLocalDef {
        template: DeclId,
        captures: PublishCapturesSlice<'a>,
    },

    // --- I. Verification predicates, memory spec views/effects & CMTT ---
    Predicate {
        kind: PredicateKind,
        role: Option<PredicateRole>,
        condition: ExprId,
    },
    MemoryViewRoot(MemoryRootKind),
    MemoryViewEmpty,
    MemSpecUnary {
        op: MemSpecUnaryOp,
        operand: ExprId,
    },
    MemRefCellView {
        target: ExprId,
        range: ExprId,
    },
    MemViewUnion(ExprSlice<'a>),
    MemEffectAtomic {
        kind: AtomicMemoryEffectKind,
        view: ExprId,
        target: ExprId,
    },
    MemEffectJoin(ExprId, ExprId),
    MemSeparated(ExprId, ExprId),
    MemSubView(ExprId, ExprId),
    AssertReachability {
        value: ExprId,
        targets: ExprSlice<'a>,
    },
    QuoteExpr {
        fragment: FragmentIdx,
        ports: PortBindingsSlice<'a>,
    },
    SpliceExpr {
        code: ExprId,
        ports: PortBindingsSlice<'a>,
    },

    /// Unknown/corrupted opcode or sub-opcode (safe fallback for malformed disk input).
    Unknown(RawOp, u64),
}

impl<'a> ExprView<'a> {
    /// Helper for `ExprView::Match`: returns a zero-allocation iterator over match arms.
    #[inline]
    pub fn match_arms(arms_raw: &'a [u32]) -> MatchArmsIter<'a> {
        MatchArmsIter::new(arms_raw)
    }
}

/// Decode a single expression node `(op, data)` against `extra` with zero allocation.
pub fn decode_expr<'a>(op: RawOp, data: u64, extra: &'a [u32]) -> ExprView<'a> {
    match op {
        // --- A ---
        RawOp::UNIT => ExprView::Unit,
        RawOp::LIT_BOOL => ExprView::LitBool(data != 0),
        RawOp::LIT_CHAR => {
            let Some(ch) = char::from_u32(data as u32) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::LitChar(ch)
        }
        RawOp::LIT_F16 => ExprView::LitF16(data as u16),
        RawOp::LIT_BF16 => ExprView::LitBf16(data as u16),
        RawOp::LIT_F32 => ExprView::LitF32(data as u32),
        RawOp::LIT_F64 => ExprView::LitF64(data),
        RawOp::LIT_I64 => ExprView::LitI64(data as i64),
        RawOp::LIT_U64 => ExprView::LitU64(data),
        RawOp::LIT_STR => ExprView::LitStr(SymId(data as u32)),
        RawOp::LIT_SYM => ExprView::LitSym(SymId(data as u32)),
        RawOp::LIT_TERM => ExprView::LitTerm(TermId(data as u32)),
        RawOp::LIT_PENDING_NUM => {
            let (flags, sym) = unpack_sub(data);
            ExprView::LitPendingNum {
                is_float: (flags & 0b10) != 0,
                negative: (flags & 0b01) != 0,
                spelling: SymId(sym),
            }
        }
        RawOp::LOCAL => ExprView::Local(LocalIdx(data as u32)),
        RawOp::FUNCTION => ExprView::Function(DeclId(data as u32)),
        RawOp::TYPE_VALUE => {
            let (core, env) = unpack2(data);
            ExprView::TypeValue(TypeRef {
                core: TermId(core),
                env: RuntimeEnvId(env),
            })
        }
        RawOp::COMPTIME_VALUE => {
            let (core, env) = unpack2(data);
            ExprView::ComptimeValue(TypeRef {
                core: TermId(core),
                env: RuntimeEnvId(env),
            })
        }
        RawOp::STAGED_VALUE => {
            let (core, env) = unpack2(data);
            ExprView::StagedValue(TypeRef {
                core: TermId(core),
                env: RuntimeEnvId(env),
            })
        }

        // --- B ---
        RawOp::OPTIONAL_PRESENT => ExprView::OptionalPresent(ExprId(data as u32)),
        RawOp::OPTIONAL_ABSENT => ExprView::OptionalAbsent,
        RawOp::ERROR_CONVERT => {
            let (sub, value) = unpack_sub(data);
            let Some(conversion) = ErrorConversion::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::ErrorConvert {
                conversion,
                value: ExprId(value),
            }
        }
        RawOp::EFFECT_RESUME => ExprView::EffectResume(ExprId(data as u32)),
        RawOp::EFFECT_COMPUTATION => {
            let (body, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::EffectComputation {
                body: ExprId(body),
                effects: EffectOpsSlice::new(&extra[base + 1..base + 1 + len * 3]),
            }
        }
        RawOp::EFFECT_RUN => {
            let (computation, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::EffectRun {
                computation: ExprId(computation),
                slots: &extra[base + 1..base + 1 + len],
            }
        }
        RawOp::EFFECT_REQUEST => {
            let (abi_raw, allowed_index, idx) = unpack_flags24(data);
            let Some(abi) = EffectAbi::from_u8(abi_raw) else {
                return ExprView::Unknown(op, data);
            };
            let base = idx as usize;
            let args_len = extra[base + 5] as usize;
            ExprView::EffectRequest {
                operation: EffectOp {
                    declaration: DeclId(extra[base]),
                    arguments: ExtraSlice {
                        start: extra[base + 1],
                        len: extra[base + 2],
                    },
                },
                abi,
                allowed_index,
                signature: TypeRef {
                    core: TermId(extra[base + 3]),
                    env: RuntimeEnvId(extra[base + 4]),
                },
                arguments: ExprSlice::new(&extra[base + 6..base + 6 + args_len]),
            }
        }
        RawOp::EFFECT_HANDLE => {
            let (computation, idx) = unpack2(data);
            let base = idx as usize;
            let handlers_len = extra[base] as usize;
            let outer_len = extra[base + 1] as usize;
            let h_start = base + 2;
            let o_start = h_start + handlers_len;
            ExprView::EffectHandle {
                computation: ExprId(computation),
                handlers: EffectHandlersSlice::new(extra, &extra[h_start..o_start]),
                outer: EffectOpsSlice::new(&extra[o_start..o_start + outer_len * 3]),
            }
        }

        // --- C ---
        RawOp::BLOCK => {
            let (result, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::Block {
                statements: ExprSlice::new(&extra[base + 1..base + 1 + len]),
                result: ExprId(result),
            }
        }
        RawOp::CALL_PREP => {
            let (result, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::CallPrep {
                statements: ExprSlice::new(&extra[base + 1..base + 1 + len]),
                result: ExprId(result),
            }
        }
        RawOp::LET => {
            let (binding, value) = unpack2(data);
            ExprView::Let {
                binding: LocalIdx(binding),
                value: ExprId(value),
            }
        }
        RawOp::LET_PATTERN => {
            let (pat, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::LetPattern {
                pattern: PatId(pat),
                value: ExprId(extra[base]),
                guard: ExprId(extra[base + 1]),
                otherwise: ExprId(extra[base + 2]),
            }
        }
        RawOp::ASSIGN_LOCAL => {
            let (root, value) = unpack2(data);
            ExprView::AssignLocal {
                root: LocalIdx(root),
                value: ExprId(value),
            }
        }
        RawOp::ASSIGN_PLACE => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            let root = LocalIdx(extra[base]);
            let fields_len = extra[base + 1] as usize;
            ExprView::AssignPlace {
                place: PlaceView::new(root, &extra[base + 2..base + 2 + fields_len * 2]),
                value: ExprId(value),
            }
        }
        RawOp::IF => {
            let (condition, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::If {
                condition: ExprId(condition),
                then_branch: ExprId(extra[base]),
                else_branch: ExprId(extra[base + 1]),
            }
        }
        RawOp::MATCH => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            let plan = MatchPlanIdx(extra[base]);
            let arms_len = extra[base + 1] as usize;
            ExprView::Match {
                value: ExprId(value),
                match_plan: plan,
                arms_raw: &extra[base + 2..base + 2 + arms_len * 3],
            }
        }
        RawOp::LOOP => {
            let (identity, body) = unpack2(data);
            ExprView::Loop {
                identity: LocalIdx(identity),
                body: ExprId(body),
            }
        }
        RawOp::BREAK => ExprView::Break(LocalIdx(data as u32)),
        RawOp::CONTINUE => ExprView::Continue(LocalIdx(data as u32)),
        RawOp::RETURN => ExprView::Return(ExprId(data as u32)),
        RawOp::DISCARD => ExprView::Discard(ExprId(data as u32)),
        RawOp::UNSAFE_SCOPE => ExprView::UnsafeScope(ExprId(data as u32)),
        RawOp::CALL => {
            let (callee, idx) = unpack2(data);
            let base = idx as usize;
            let args_len = extra[base] as usize;
            let env_len = extra[base + 1] as usize;
            let bind_len = extra[base + 2] as usize;
            let a_start = base + 3;
            let e_start = a_start + args_len * 2;
            let b_start = e_start + env_len;
            ExprView::Call {
                callee: ExprId(callee),
                arguments: CallArgsSlice::new(&extra[a_start..e_start]),
                env_arguments: ExprSlice::new(&extra[e_start..b_start]),
                parameter_bindings: LocalSlice::new(&extra[b_start..b_start + bind_len]),
            }
        }
        RawOp::CALL_SIMPLE | RawOp::PENDING_MEMBER_CALL => {
            let (callee, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::CallSimple {
                callee: ExprId(callee),
                arguments: ExprSlice::new(&extra[base + 1..base + 1 + len]),
            }
        }
        RawOp::INTRINSIC => {
            let (flags, op_id, idx) = unpack_flags24(data);
            let base = idx as usize;
            let family = DeclId(extra[base]);
            let variant = extra[base + 1];
            let sig_term_raw = extra[base + 2];
            let inputs_len = extra[base + 3] as usize;
            let binding = if (flags & 1) != 0 {
                let Some(sig_kind) = IntrinsicSigKind::from_u8((flags >> 2) & 0x3) else {
                    return ExprView::Unknown(op, data);
                };
                Some(IntrinsicBinding {
                    comptime: (flags & 2) != 0,
                    operation_id: op_id,
                    sig_kind,
                    sig_term: TermId(sig_term_raw),
                })
            } else {
                None
            };
            ExprView::Intrinsic {
                family,
                variant,
                binding,
                inputs: ExprSlice::new(&extra[base + 4..base + 4 + inputs_len]),
            }
        }
        RawOp::DYN_CAST => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            let interface = DeclId(extra[base]);
            let interface_arguments = ExtraSlice {
                start: extra[base + 1],
                len: extra[base + 2],
            };
            let subject = TypeRef {
                core: TermId(extra[base + 3]),
                env: RuntimeEnvId(extra[base + 4]),
            };
            let by_pointer = extra[base + 5] != 0;
            let env_len = extra[base + 6] as usize;
            let ea_start = base + 7;
            let ei_start = ea_start + env_len;
            ExprView::DynCast {
                value: ExprId(value),
                interface,
                interface_arguments,
                subject,
                by_pointer,
                env_arguments: ExprSlice::new(&extra[ea_start..ei_start]),
                env_identities: TypeRefSlice::new(&extra[ei_start..ei_start + env_len * 2]),
            }
        }
        RawOp::DYN_CALL => {
            let (receiver, idx) = unpack2(data);
            let base = idx as usize;
            let interface = DeclId(extra[base]);
            let interface_arguments = ExtraSlice {
                start: extra[base + 1],
                len: extra[base + 2],
            };
            let member = DeclId(extra[base + 3]);
            let by_value_receiver = extra[base + 4] != 0;
            let args_len = extra[base + 5] as usize;
            let bind_len = extra[base + 6] as usize;
            let a_start = base + 7;
            let b_start = a_start + args_len * 2;
            ExprView::DynCall {
                receiver: ExprId(receiver),
                interface,
                interface_arguments,
                member,
                by_value_receiver,
                arguments: CallArgsSlice::new(&extra[a_start..b_start]),
                parameter_bindings: LocalSlice::new(&extra[b_start..b_start + bind_len]),
            }
        }

        // --- D ---
        RawOp::TUPLE => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            ExprView::Tuple(ExprSlice::new(&extra[s..s + len as usize]))
        }
        RawOp::ARRAY => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            ExprView::Array(ExprSlice::new(&extra[s..s + len as usize]))
        }
        RawOp::TYPE_LIST => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            ExprView::TypeList(ExprSlice::new(&extra[s..s + len as usize]))
        }
        RawOp::RECORD => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::Record {
                declaration: DeclId(decl),
                fields: ExprSlice::new(&extra[base + 1..base + 1 + len]),
            }
        }
        RawOp::ANON_RECORD => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            ExprView::AnonRecord(ExprSlice::new(&extra[s..s + len as usize]))
        }
        RawOp::OBJECT => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            ExprView::Object(ObjectEntriesSlice::new(&extra[s..s + (len as usize) * 2]))
        }
        RawOp::VARIANT_UNIT => {
            let (decl, index) = unpack2(data);
            ExprView::VariantUnit {
                declaration: DeclId(decl),
                index,
            }
        }
        RawOp::VARIANT => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let index = extra[base];
            let len = extra[base + 1] as usize;
            ExprView::Variant {
                declaration: DeclId(decl),
                index,
                fields: ExprSlice::new(&extra[base + 2..base + 2 + len]),
            }
        }
        RawOp::FIELD => {
            let (value, index) = unpack2(data);
            ExprView::Field {
                value: ExprId(value),
                declaration: OptDeclId(SENTINEL_U32),
                index,
            }
        }
        RawOp::FIELD_EXPLICIT => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::Field {
                value: ExprId(value),
                declaration: OptDeclId(extra[base]),
                index: extra[base + 1],
            }
        }
        RawOp::ANON_FIELD => {
            let (value, index) = unpack2(data);
            ExprView::AnonField {
                value: ExprId(value),
                name: OptSymId(SENTINEL_U32),
                index,
            }
        }
        RawOp::ANON_FIELD_EXPLICIT => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::AnonField {
                value: ExprId(value),
                name: OptSymId(extra[base]),
                index: extra[base + 1],
            }
        }
        RawOp::NAMED_FIELD => {
            let (value, name) = unpack2(data);
            ExprView::NamedField {
                value: ExprId(value),
                name: SymId(name),
            }
        }
        RawOp::CLOSURE => {
            let (body, idx) = unpack2(data);
            let base = idx as usize;
            let params_len = extra[base] as usize;
            let caps_len = extra[base + 1] as usize;
            let p_start = base + 2;
            let c_start = p_start + params_len;
            ExprView::Closure {
                body: ExprId(body),
                parameters: LocalSlice::new(&extra[p_start..c_start]),
                captures: CapturesSlice::new(&extra[c_start..c_start + caps_len * 4]),
            }
        }
        RawOp::FUNCTION_INSTANCE => {
            let (decl, idx) = unpack2(data);
            let arguments = if idx == SENTINEL_U32 {
                ExtraSlice { start: 0, len: 0 }
            } else {
                let base = idx as usize;
                ExtraSlice {
                    start: extra[base],
                    len: extra[base + 1],
                }
            };
            ExprView::FunctionInstance {
                declaration: DeclId(decl),
                arguments,
            }
        }
        RawOp::TRAIT_METHOD => {
            let (member, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::TraitMethod {
                interface: DeclId(extra[base]),
                member: DeclId(member),
                interface_arguments: ExtraSlice {
                    start: extra[base + 1],
                    len: extra[base + 2],
                },
                method_arguments: ExtraSlice {
                    start: extra[base + 3],
                    len: extra[base + 4],
                },
                subject: TypeRef {
                    core: TermId(extra[base + 5]),
                    env: RuntimeEnvId(extra[base + 6]),
                },
            }
        }
        RawOp::ASSOCIATED_VALUE => {
            let (member, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::AssociatedValue {
                interface: DeclId(extra[base]),
                member: DeclId(member),
                interface_arguments: ExtraSlice {
                    start: extra[base + 1],
                    len: extra[base + 2],
                },
                subject: TypeRef {
                    core: TermId(extra[base + 3]),
                    env: RuntimeEnvId(extra[base + 4]),
                },
            }
        }
        RawOp::COMPTIME_FN_INSTANCE => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let stmts_len = extra[base] as usize;
            let args_len = extra[base + 1] as usize;
            let obs_len = extra[base + 2] as usize;
            let s_start = base + 3;
            let a_start = s_start + stmts_len;
            let o_start = a_start + args_len;
            ExprView::ComptimeFnInstance {
                declaration: DeclId(decl),
                inputs: ClauseOperandsView {
                    statements: ExprSlice::new(&extra[s_start..a_start]),
                    arguments: ExprSlice::new(&extra[a_start..o_start]),
                    obs_raw: &extra[o_start..o_start + obs_len * 2],
                },
            }
        }
        RawOp::PLANNED_FN_INSTANCE => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let plan_off = ExtraIdx(extra[base]);
            let args_len = extra[base + 1] as usize;
            let offsets = &extra[base + 2..base + 2 + args_len];
            ExprView::PlannedFnInstance {
                declaration: DeclId(decl),
                arguments: NfArgsSlice::new(extra, offsets),
                plan: plan_off
                    .is_some()
                    .then(|| NfPlanView::decode(extra, plan_off)),
            }
        }
        RawOp::BUILD_METADATA => {
            let (selector, idx) = unpack2(data);
            let base = idx as usize;
            let owner = pack2(extra[base], extra[base + 1]);
            let len = extra[base + 2] as usize;
            ExprView::BuildMetadata {
                owner,
                selector: ExprId(selector),
                entries: BuildMetadataEntriesSlice::new(&extra[base + 3..base + 3 + len * 4]),
            }
        }

        // --- E ---
        RawOp::INT_NEG => ExprView::IntNeg(ExprId(data as u32)),
        op if IntegerOp::from_raw_op(op).is_some() => {
            let (l, r) = unpack2(data);
            ExprView::IntBinary {
                op: IntegerOp::from_raw_op(op).unwrap(),
                left: ExprId(l),
                right: ExprId(r),
            }
        }
        RawOp::FLOAT_NEG => ExprView::FloatNeg(ExprId(data as u32)),
        op if FloatOp::from_raw_op(op).is_some() => {
            let (l, r) = unpack2(data);
            ExprView::FloatBinary {
                op: FloatOp::from_raw_op(op).unwrap(),
                left: ExprId(l),
                right: ExprId(r),
            }
        }
        RawOp::SCALAR_EQ => {
            let (l, r) = unpack2(data);
            ExprView::ScalarEq(ExprId(l), ExprId(r))
        }
        RawOp::TEMPLATE_EQ => {
            let (l, r) = unpack2(data);
            ExprView::TemplateEq(ExprId(l), ExprId(r))
        }
        RawOp::SCALAR_LE => {
            let (l, r) = unpack2(data);
            ExprView::ScalarLe(ExprId(l), ExprId(r))
        }
        RawOp::SCALAR_LT => {
            let (l, r) = unpack2(data);
            ExprView::ScalarLt(ExprId(l), ExprId(r))
        }
        RawOp::SCALAR_GT => {
            let (l, r) = unpack2(data);
            ExprView::ScalarGt(ExprId(l), ExprId(r))
        }
        RawOp::SCALAR_GE => {
            let (l, r) = unpack2(data);
            ExprView::ScalarGe(ExprId(l), ExprId(r))
        }
        RawOp::BIT_EQ => {
            let (l, r) = unpack2(data);
            ExprView::BitEq(ExprId(l), ExprId(r))
        }
        RawOp::NOT => ExprView::Not(ExprId(data as u32)),
        RawOp::AND => {
            let (l, r) = unpack2(data);
            ExprView::And(ExprId(l), ExprId(r))
        }
        RawOp::OR => {
            let (l, r) = unpack2(data);
            ExprView::Or(ExprId(l), ExprId(r))
        }
        RawOp::UNARY_CONV => {
            let (sub, operand) = unpack_sub(data);
            let Some(conv) = UnaryConvOp::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::UnaryConv {
                op: conv,
                operand: ExprId(operand),
            }
        }
        RawOp::BIT_INDEX => {
            let (v, i) = unpack2(data);
            ExprView::BitIndex(ExprId(v), ExprId(i))
        }
        RawOp::BIT_CONCAT => {
            let (l, r) = unpack2(data);
            ExprView::BitConcat(ExprId(l), ExprId(r))
        }
        RawOp::BIT_SLICE => {
            let (value, packed) = unpack2(data);
            ExprView::BitSlice {
                value: ExprId(value),
                start: packed & 0xFFFF,
                end: packed >> 16,
            }
        }
        RawOp::BIT_SLICE_WIDE => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::BitSlice {
                value: ExprId(value),
                start: extra[base],
                end: extra[base + 1],
            }
        }
        RawOp::BIT_WINDOW => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::BitWindow {
                value: ExprId(value),
                start: ExprId(extra[base]),
                end: ExprId(extra[base + 1]),
            }
        }
        RawOp::BIT_ASSIGN => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            let storage_type = TypeRef {
                core: TermId(extra[base]),
                env: RuntimeEnvId(extra[base + 1]),
            };
            let start = extra[base + 2];
            let end = extra[base + 3];
            let root = LocalIdx(extra[base + 4]);
            let fields_len = extra[base + 5] as usize;
            ExprView::BitAssign {
                place: PlaceView::new(root, &extra[base + 6..base + 6 + fields_len * 2]),
                storage_type,
                start,
                end,
                value: ExprId(value),
            }
        }
        RawOp::BIT_UPDATE => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            let storage_type = TypeRef {
                core: TermId(extra[base]),
                env: RuntimeEnvId(extra[base + 1]),
            };
            let root = LocalIdx(extra[base + 2]);
            let fields_len = extra[base + 3] as usize;
            let sel_len = extra[base + 4] as usize;
            let f_start = base + 5;
            let s_start = f_start + fields_len * 2;
            ExprView::BitUpdate {
                place: PlaceView::new(root, &extra[f_start..s_start]),
                storage_type,
                selections: BitSelectionsIter::new(extra, s_start, sel_len),
                value: ExprId(value),
            }
        }
        RawOp::BIT_WRITE_PTR => {
            let (pointer, idx) = unpack2(data);
            let base = idx as usize;
            let value = ExprId(extra[base]);
            let sel_len = extra[base + 1] as usize;
            ExprView::BitWritePtr {
                pointer: ExprId(pointer),
                selections: BitSelectionsIter::new(extra, base + 2, sel_len),
                value,
            }
        }

        // --- F ---
        RawOp::ADDRESS_OF => ExprView::AddressOf(ExprId(data as u32)),
        RawOp::CONST_ADDRESS => {
            let (decl, value) = unpack2(data);
            ExprView::ConstAddress {
                declaration: DeclId(decl),
                value: ExprId(value),
            }
        }
        RawOp::STATIC_ADDRESS => ExprView::StaticAddress(DeclId(data as u32)),
        RawOp::READ_PTR => ExprView::ReadPtr(ExprId(data as u32)),
        RawOp::WRITE_PTR => {
            let (pointer, value) = unpack2(data);
            ExprView::WritePtr {
                pointer: ExprId(pointer),
                value: ExprId(value),
            }
        }
        RawOp::PTR_FIELD => {
            let (pointer, index) = unpack2(data);
            ExprView::PtrField {
                pointer: ExprId(pointer),
                declaration: OptDeclId(SENTINEL_U32),
                index,
            }
        }
        RawOp::PTR_FIELD_EXPLICIT => {
            let (pointer, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::PtrField {
                pointer: ExprId(pointer),
                declaration: OptDeclId(extra[base]),
                index: extra[base + 1],
            }
        }
        RawOp::PTR_ANON_FIELD => {
            let (pointer, index) = unpack2(data);
            ExprView::PtrAnonField {
                pointer: ExprId(pointer),
                name: OptSymId(SENTINEL_U32),
                index,
            }
        }
        RawOp::PTR_ANON_FIELD_EXPLICIT => {
            let (pointer, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::PtrAnonField {
                pointer: ExprId(pointer),
                name: OptSymId(extra[base]),
                index: extra[base + 1],
            }
        }

        // --- G ---
        RawOp::TYPE_UNARY => {
            let (sub, operand) = unpack_sub(data);
            let Some(ty_op) = TypeUnaryOp::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::TypeUnary {
                op: ty_op,
                operand: ExprId(operand),
            }
        }
        RawOp::TRAIT_OBJECT_TYPE => {
            let (iface, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::TraitObjectType {
                interface: DeclId(iface),
                arguments: ExprSlice::new(&extra[base + 1..base + 1 + len]),
            }
        }
        RawOp::CLOSURE_TYPE => {
            let (sig, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::ClosureType {
                environment: ExprSlice::new(&extra[base + 1..base + 1 + len]),
                signature: ExprId(sig),
            }
        }
        RawOp::FUNCTION_TYPE => {
            let (flags, params_len, idx) = unpack_flags24(data);
            let plen = params_len as usize;
            let bitset_words = plen.div_ceil(32);
            let base = idx as usize;
            let p_start = base + bitset_words;
            ExprView::FunctionType {
                comptime: (flags & 1) != 0,
                comptime_parameters: BitsetView::new(&extra[base..p_start], plen),
                parameters: ExprSlice::new(&extra[p_start..p_start + plen]),
            }
        }
        RawOp::FUNCTION_RESULT_TYPE => {
            let (sig, res) = unpack2(data);
            ExprView::FunctionResultType {
                signature: ExprId(sig),
                result: ExprId(res),
            }
        }
        RawOp::NOMINAL_TYPE => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let flags = extra[base];
            let prep_len = extra[base + 1] as usize;
            let bind_len = extra[base + 2] as usize;
            let ord_len = extra[base + 3] as usize;
            let args_len = extra[base + 4] as usize;
            let p_start = base + 5;
            let b_start = p_start + prep_len * 2;
            let o_start = b_start + bind_len;
            let a_start = o_start + ord_len;
            ExprView::NominalType {
                declaration: DeclId(decl),
                preparations: NfPrepsSlice::new(&extra[p_start..b_start]),
                bindings: ((flags & 1) != 0).then(|| LocalSlice::new(&extra[b_start..o_start])),
                order: ((flags & 2) != 0).then(|| &extra[o_start..a_start]),
                arguments: NfArgsSlice::new(extra, &extra[a_start..a_start + args_len]),
            }
        }
        RawOp::WITH_TYPE_INPUTS => {
            let (body, idx) = unpack2(data);
            let base = idx as usize;
            let proj_count = extra[base] as usize;
            let proj_words = extra[base + 1] as usize;
            let prep_len = extra[base + 2] as usize;
            let params_len = extra[base + 3] as usize;
            let args_len = extra[base + 4] as usize;
            let prj_start = base + 5;
            let prep_start = prj_start + proj_words;
            let param_start = prep_start + prep_len * 2;
            let arg_start = param_start + params_len;
            ExprView::WithTypeInputs {
                projections: TypeProjectionsView::new(&extra[prj_start..prep_start], proj_count),
                preparations: NfPrepsSlice::new(&extra[prep_start..param_start]),
                parameters: DeclSlice::new(&extra[param_start..arg_start]),
                arguments: NfArgsSlice::new(extra, &extra[arg_start..arg_start + args_len]),
                body: ExprId(body),
            }
        }
        RawOp::CHECK_TYPE_ALIAS => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let body = ExprId(extra[base]);
            let flags = extra[base + 1];
            let prep_len = extra[base + 2] as usize;
            let bind_len = extra[base + 3] as usize;
            let ord_len = extra[base + 4] as usize;
            let args_len = extra[base + 5] as usize;
            let p_start = base + 6;
            let b_start = p_start + prep_len * 2;
            let o_start = b_start + bind_len;
            let a_start = o_start + ord_len;
            ExprView::CheckTypeAlias {
                declaration: DeclId(decl),
                preparations: NfPrepsSlice::new(&extra[p_start..b_start]),
                bindings: ((flags & 1) != 0).then(|| LocalSlice::new(&extra[b_start..o_start])),
                order: ((flags & 2) != 0).then(|| &extra[o_start..a_start]),
                arguments: NfArgsSlice::new(extra, &extra[a_start..a_start + args_len]),
                body,
            }
        }
        RawOp::NORMAL_FORM_TYPE => {
            let (head, idx) = unpack2(data);
            let base = idx as usize;
            let plan_off = ExtraIdx(extra[base]);
            let args_len = extra[base + 1] as usize;
            let offsets = &extra[base + 2..base + 2 + args_len];
            ExprView::NormalFormType {
                head: DeclId(head),
                arguments: NfArgsSlice::new(extra, offsets),
                plan: plan_off
                    .is_some()
                    .then(|| NfPlanView::decode(extra, plan_off)),
            }
        }
        RawOp::APPLY_NORMAL_FORM => {
            let (callee, idx) = unpack2(data);
            let base = idx as usize;
            let plan_off = ExtraIdx(extra[base]);
            let inputs_len = extra[base + 1] as usize;
            let args_len = extra[base + 2] as usize;
            let i_start = base + 3;
            let a_start = i_start + inputs_len;
            ExprView::ApplyNormalForm {
                callee: ExprId(callee),
                input_ids: DeclSlice::new(&extra[i_start..a_start]),
                arguments: NfArgsSlice::new(extra, &extra[a_start..a_start + args_len]),
                plan: plan_off
                    .is_some()
                    .then(|| NfPlanView::decode(extra, plan_off)),
            }
        }
        RawOp::TYPE_EQUAL => {
            let (l, r) = unpack2(data);
            ExprView::TypeEqual(ExprId(l), ExprId(r))
        }

        // --- H ---
        RawOp::REFLECT_UNARY => {
            let (sub, operand) = unpack_sub(data);
            let Some(ref_op) = ReflectUnaryOp::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::ReflectUnary {
                op: ref_op,
                operand: ExprId(operand),
            }
        }
        RawOp::IMPLICIT_QUERY => {
            let (sub, operand) = unpack_sub(data);
            let Some(kind) = ImplicitQueryKind::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::ImplicitQuery {
                kind,
                operand: ExprId(operand),
            }
        }
        RawOp::ENUM_STRUCTURE => {
            let (sub, subject) = unpack_sub(data);
            let Some(query) = EnumStructureQuery::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::EnumStructure {
                subject: ExprId(subject),
                query,
            }
        }
        RawOp::TYPE_KIND => {
            let (sub, operand) = unpack_sub(data);
            let Some(kind) = TypeKindQuery::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::TypeKind {
                kind,
                operand: ExprId(operand),
            }
        }
        RawOp::TYPE_QUALIFIED => {
            let (sub, operand) = unpack_sub(data);
            let Some(qualifier) = TypeQualifier::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::TypeQualified {
                qualifier,
                operand: ExprId(operand),
            }
        }
        RawOp::TYPE_LAYOUT => {
            let (sub, operand) = unpack_sub(data);
            let Some(query) = TypeLayoutQuery::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::TypeLayout {
                query,
                operand: ExprId(operand),
            }
        }
        RawOp::OBJECT_EDIT => {
            let (sub, subject) = unpack_sub(data);
            let Some(operation) = ObjectEditKind::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::ObjectEdit {
                subject: ExprId(subject),
                operation,
            }
        }
        RawOp::OBJECT_QUERY => {
            let (sub, subject) = unpack_sub(data);
            let Some(query) = ObjectQueryKind::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::ObjectQuery {
                subject: ExprId(subject),
                query,
            }
        }
        RawOp::TEXT_QUERY => {
            let (sub, subject) = unpack_sub(data);
            let Some(query) = TextQueryKind::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::TextQuery {
                subject: ExprId(subject),
                query,
            }
        }
        RawOp::TYPE_LIST_INDEX => {
            let (list, index) = unpack2(data);
            ExprView::TypeListIndex(ExprId(list), ExprId(index))
        }
        RawOp::LIST_CONCAT => {
            let (l, r) = unpack2(data);
            ExprView::ListConcat(ExprId(l), ExprId(r))
        }
        RawOp::TYPE_HAS_FIELD => {
            let (subject, field) = unpack2(data);
            ExprView::TypeHasField {
                subject: ExprId(subject),
                field: ExprId(field),
            }
        }
        RawOp::TYPE_FIELD_TYPE => {
            let (subject, field) = unpack2(data);
            ExprView::TypeFieldType {
                subject: ExprId(subject),
                field: ExprId(field),
            }
        }
        RawOp::STRUCT_FIELD_TYPE => {
            let (subject, field) = unpack2(data);
            ExprView::StructFieldType {
                subject: ExprId(subject),
                field: ExprId(field),
            }
        }
        RawOp::FIELD_PTR => {
            let (pointer, field) = unpack2(data);
            ExprView::FieldPtr {
                pointer: ExprId(pointer),
                field: ExprId(field),
            }
        }
        RawOp::FIELD_VALUE => {
            let (value, field) = unpack2(data);
            ExprView::FieldValue {
                value: ExprId(value),
                field: ExprId(field),
            }
        }
        RawOp::CONSTRUCT_STRUCT => ExprView::ConstructStruct {
            fields: ExprId(data as u32),
        },
        RawOp::CONSTRUCT_ENUM => {
            let (variant, fields) = unpack2(data);
            ExprView::ConstructEnum {
                variant: ExprId(variant),
                fields: ExprId(fields),
            }
        }
        RawOp::VARIANT_FIELD_TYPE => {
            let (subject, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::VariantFieldType {
                subject: ExprId(subject),
                variant: ExprId(extra[base]),
                field: ExprId(extra[base + 1]),
            }
        }
        RawOp::COMPTIME_FIELD_ENTRY => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::ComptimeFieldEntry {
                value: ExprId(value),
                field: ExprId(extra[base]),
                ty: ExprId(extra[base + 1]),
            }
        }
        RawOp::ENUM_VARIANT_FIELD_PTR => {
            let (pointer, idx) = unpack2(data);
            let base = idx as usize;
            ExprView::EnumVariantFieldPtr {
                pointer: ExprId(pointer),
                variant: ExprId(extra[base]),
                field: ExprId(extra[base + 1]),
            }
        }
        RawOp::COMPILE_ERROR => ExprView::CompileError(ExprId(data as u32)),
        RawOp::EMIT_DIAGNOSTIC => ExprView::EmitDiagnostic(ExprId(data as u32)),
        RawOp::BUILD_NOMINAL => {
            let (sub, packet) = unpack_sub(data);
            let Some(kind) = BuildNominalKind::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::BuildNominal {
                kind,
                packet: ExprId(packet),
            }
        }
        RawOp::PUBLISH_LOCAL_DEF => {
            let (template, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::PublishLocalDef {
                template: DeclId(template),
                captures: PublishCapturesSlice::new(&extra[base + 1..base + 1 + len * 2]),
            }
        }

        // --- I ---
        RawOp::PREDICATE => {
            let (packed, condition) = unpack_sub(data);
            let Some(kind) = PredicateKind::from_u8(packed >> 3) else {
                return ExprView::Unknown(op, data);
            };
            let role = PredicateRole::from_code(packed & 0x7);
            ExprView::Predicate {
                kind,
                role,
                condition: ExprId(condition),
            }
        }
        RawOp::MEM_SPEC_NULLARY => {
            let (is_empty, root_raw) = unpack_sub(data);
            if is_empty != 0 {
                ExprView::MemoryViewEmpty
            } else {
                let Some(root) = MemoryRootKind::from_u8(root_raw as u8) else {
                    return ExprView::Unknown(op, data);
                };
                ExprView::MemoryViewRoot(root)
            }
        }
        RawOp::MEM_SPEC_UNARY => {
            let (sub, operand) = unpack_sub(data);
            let Some(mem_op) = MemSpecUnaryOp::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            ExprView::MemSpecUnary {
                op: mem_op,
                operand: ExprId(operand),
            }
        }
        RawOp::MEM_REF_CELL_VIEW => {
            let (target, range) = unpack2(data);
            ExprView::MemRefCellView {
                target: ExprId(target),
                range: ExprId(range),
            }
        }
        RawOp::MEM_VIEW_UNION => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            ExprView::MemViewUnion(ExprSlice::new(&extra[s..s + len as usize]))
        }
        RawOp::MEM_EFFECT_ATOMIC => {
            let (sub, idx) = unpack_sub(data);
            let Some(kind) = AtomicMemoryEffectKind::from_u8(sub) else {
                return ExprView::Unknown(op, data);
            };
            let base = idx as usize;
            ExprView::MemEffectAtomic {
                kind,
                view: ExprId(extra[base]),
                target: ExprId(extra[base + 1]),
            }
        }
        RawOp::MEM_EFFECT_JOIN => {
            let (l, r) = unpack2(data);
            ExprView::MemEffectJoin(ExprId(l), ExprId(r))
        }
        RawOp::MEM_SEPARATED => {
            let (l, r) = unpack2(data);
            ExprView::MemSeparated(ExprId(l), ExprId(r))
        }
        RawOp::MEM_SUB_VIEW => {
            let (l, r) = unpack2(data);
            ExprView::MemSubView(ExprId(l), ExprId(r))
        }
        RawOp::ASSERT_REACHABILITY => {
            let (value, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::AssertReachability {
                value: ExprId(value),
                targets: ExprSlice::new(&extra[base + 1..base + 1 + len]),
            }
        }
        RawOp::QUOTE_EXPR => {
            let (frag, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::QuoteExpr {
                fragment: FragmentIdx(frag),
                ports: PortBindingsSlice::new(&extra[base + 1..base + 1 + len * 2]),
            }
        }
        RawOp::SPLICE_EXPR => {
            let (code, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            ExprView::SpliceExpr {
                code: ExprId(code),
                ports: PortBindingsSlice::new(&extra[base + 1..base + 1 + len * 2]),
            }
        }
        _ => ExprView::Unknown(op, data),
    }
}

/// Pack `PredicateKind` + `Option<PredicateRole>` into a single `u8` sub-opcode.
#[inline(always)]
pub const fn pack_predicate_sub(kind: PredicateKind, role: Option<PredicateRole>) -> u8 {
    ((kind as u8) << 3) | PredicateRole::to_code(role)
}

/// Pack `IntrinsicBinding` flags into `(flags: u8, op_id: u32, sig_term_raw: u32)`.
#[inline(always)]
pub const fn pack_intrinsic_binding(binding: Option<IntrinsicBinding>) -> (u8, u32, u32) {
    match binding {
        None => (0, 0x00FF_FFFF, SENTINEL_U32),
        Some(b) => {
            let flags = 1u8 | ((b.comptime as u8) << 1) | (((b.sig_kind as u8) & 0x3) << 2);
            (flags, b.operation_id & 0x00FF_FFFF, b.sig_term.0)
        }
    }
}

/// Pack `FunctionType` `comptime_parameters: &[bool]` into `u32` bitset words.
pub fn encode_bool_bitset(extra: &mut Vec<u32>, bits: &[bool]) {
    let words = bits.len().div_ceil(32);
    let base = extra.len();
    extra.resize(base + words, 0);
    for (i, &b) in bits.iter().enumerate() {
        if b {
            extra[base + (i / 32)] |= 1u32 << (i % 32);
        }
    }
}

/// Pack a `RawOp::LIT_PENDING_NUM` sub-opcode byte.
#[inline(always)]
pub const fn pack_pending_num_sub(is_float: bool, negative: bool) -> u8 {
    ((is_float as u8) << 1) | (negative as u8)
}

/// Pack `RawOp::EFFECT_REQUEST` `data` word.
#[inline(always)]
pub const fn pack_effect_request_data(
    abi: EffectAbi,
    allowed_index: u32,
    extra_idx: ExtraIdx,
) -> u64 {
    pack_flags24(abi as u8, allowed_index, extra_idx.0)
}

/// Pack `RawOp::FUNCTION_TYPE` `data` word.
#[inline(always)]
pub const fn pack_function_type_data(comptime: bool, param_count: u32, extra_idx: ExtraIdx) -> u64 {
    pack_flags24(comptime as u8, param_count, extra_idx.0)
}

/// Pack `RawOp::BIT_SLICE` inline `data` word (caller checks `start <= 65535 && end <= 65535`).
#[inline(always)]
pub const fn pack_bit_slice_inline(value: ExprId, start: u32, end: u32) -> u64 {
    pack2(value.0, (start & 0xFFFF) | ((end & 0xFFFF) << 16))
}

/// Pack `RawOp::MEM_SPEC_NULLARY` `data` word.
#[inline(always)]
pub const fn pack_mem_spec_nullary(root: Option<MemoryRootKind>) -> u64 {
    match root {
        Some(r) => pack_sub(0, r as u32),
        None => pack_sub(1, 0),
    }
}
