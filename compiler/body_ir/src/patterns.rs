//! Flat SoA [`PatternStore`] covering all 20 `Pattern` variants with zero `Box`/`Vec` recursion.
//!
//! Strictly adheres to `03-body-ir-and-comptime.md` §二.5:
//! - `RawPatOp(u8)` keeps all 256 bit patterns valid (zero `mmap` enum UB).
//! - Both owned (`PatternStore`) and zero-copy borrowed (`PatternStoreRef<'a>`) views expose the
//!   same zero-allocation [`PatView<'a>`] decoder.

use crate::handles::{
    DeclId, ExprId, ExtraIdx, LocalIdx, OptTermId, PatId, RawPatOp, RuntimeEnvId, SymId, TermId,
    TypeRef, pack_sub, pack2, unpack_sub, unpack2,
};

// ============================================================================
// RawPatOp constants (0x00..=0x16 — all 20 Pattern variants)
// ============================================================================

impl RawPatOp {
    pub const WILD: Self = Self(0x00);

    pub const UNIT: Self = Self(0x01);

    pub const OPTIONAL_ABSENT: Self = Self(0x02);

    pub const OPTIONAL_PRESENT: Self = Self(0x03);

    pub const BINDING: Self = Self(0x04);

    pub const OBSERVE: Self = Self(0x05);

    pub const ERROR_RESULT: Self = Self(0x06);

    pub const LIT_INLINE: Self = Self(0x07);

    pub const LIT_TERM: Self = Self(0x08);

    pub const LIT_PENDING: Self = Self(0x09);

    pub const VARIANT_UNIT: Self = Self(0x0A);

    pub const VARIANT: Self = Self(0x0B);

    pub const RECORD: Self = Self(0x0C);

    pub const ANON_RECORD: Self = Self(0x0D);

    pub const TUPLE: Self = Self(0x0E);

    pub const TYPE_TUPLE: Self = Self(0x0F);

    pub const NOMINAL_TYPE: Self = Self(0x10);

    pub const NORMAL_FORM: Self = Self(0x11);

    pub const OR: Self = Self(0x12);

    pub const GUARD: Self = Self(0x13);

    pub const THEN: Self = Self(0x14);

    pub const REMAP: Self = Self(0x15);

    pub const CODE_EVIDENCE: Self = Self(0x16);

    pub const MAX_DEFINED: u8 = 0x16;

    #[inline]
    pub const fn is_known(self) -> bool {
        self.0 <= Self::MAX_DEFINED
    }

    pub const fn mnemonic(self) -> &'static str {
        match self {
            Self::WILD => "wild",
            Self::UNIT => "unit-pat",
            Self::OPTIONAL_ABSENT => "opt-absent-pat",
            Self::OPTIONAL_PRESENT => "opt-present-pat",
            Self::BINDING => "binding-pat",
            Self::OBSERVE => "observe-pat",
            Self::ERROR_RESULT => "error-result-pat",
            Self::LIT_INLINE => "lit-inline-pat",
            Self::LIT_TERM => "lit-term-pat",
            Self::LIT_PENDING => "lit-pending-pat",
            Self::VARIANT_UNIT => "variant-unit-pat",
            Self::VARIANT => "variant-pat",
            Self::RECORD => "record-pat",
            Self::ANON_RECORD => "anon-record-pat",
            Self::TUPLE => "tuple-pat",
            Self::TYPE_TUPLE => "type-tuple-pat",
            Self::NOMINAL_TYPE => "nominal-type-pat",
            Self::NORMAL_FORM => "normal-form-pat",
            Self::OR => "or-pat",
            Self::GUARD => "guard-pat",
            Self::THEN => "then-pat",
            Self::REMAP => "remap-pat",
            Self::CODE_EVIDENCE => "code-evidence-pat",
            _ => "unknown-pat",
        }
    }
}

/// Inline scalar literal kind packed into `RawPatOp::LIT_INLINE` (`0x07`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PatInlineLitKind {
    Bool = 0,
    Char = 1,
    Float16 = 2,
    BFloat16 = 3,
    Float32 = 4,
    I32 = 5,
    U32 = 6,
}

impl PatInlineLitKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Bool),
            1 => Some(Self::Char),
            2 => Some(Self::Float16),
            3 => Some(Self::BFloat16),
            4 => Some(Self::Float32),
            5 => Some(Self::I32),
            6 => Some(Self::U32),
            _ => None,
        }
    }
}

/// Inline scalar pattern literal decoded from `RawPatOp::LIT_INLINE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PatInlineLit {
    Bool(bool),
    Char(char),
    Float16(u16),
    BFloat16(u16),
    Float32(u32),
    I32(i32),
    U32(u32),
}

impl PatInlineLit {
    #[inline]
    pub const fn encode(self) -> u64 {
        match self {
            Self::Bool(b) => pack_sub(PatInlineLitKind::Bool as u8, b as u32),
            Self::Char(c) => pack_sub(PatInlineLitKind::Char as u8, c as u32),
            Self::Float16(bits) => pack_sub(PatInlineLitKind::Float16 as u8, bits as u32),
            Self::BFloat16(bits) => pack_sub(PatInlineLitKind::BFloat16 as u8, bits as u32),
            Self::Float32(bits) => pack_sub(PatInlineLitKind::Float32 as u8, bits),
            Self::I32(v) => pack_sub(PatInlineLitKind::I32 as u8, v as u32),
            Self::U32(v) => pack_sub(PatInlineLitKind::U32 as u8, v),
        }
    }

    #[inline]
    pub fn decode(word: u64) -> Option<Self> {
        let (sub, val) = unpack_sub(word);
        match PatInlineLitKind::from_u8(sub)? {
            PatInlineLitKind::Bool => Some(Self::Bool(val != 0)),
            PatInlineLitKind::Char => Some(Self::Char(char::from_u32(val)?)),
            PatInlineLitKind::Float16 => Some(Self::Float16(val as u16)),
            PatInlineLitKind::BFloat16 => Some(Self::BFloat16(val as u16)),
            PatInlineLitKind::Float32 => Some(Self::Float32(val)),
            PatInlineLitKind::I32 => Some(Self::I32(val as i32)),
            PatInlineLitKind::U32 => Some(Self::U32(val)),
        }
    }
}

// ============================================================================
// Zero-allocation pattern slice views
// ============================================================================

/// Zero-allocation slice view over `PatId`s encoded consecutively in `PatternStore.extra`.
#[derive(Clone, Copy, Debug)]
pub struct PatSlice<'a> {
    raw: &'a [u32],
}

impl<'a> PatSlice<'a> {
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
    pub const fn get(&self, index: usize) -> Option<PatId> {
        if index < self.raw.len() {
            Some(PatId(self.raw[index]))
        } else {
            None
        }
    }

    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = PatId> + DoubleEndedIterator + 'a {
        self.raw.iter().copied().map(PatId)
    }
}

/// Zero-allocation view over `(SymId, PatId)` anonymous-record pattern fields.
#[derive(Clone, Copy, Debug)]
pub struct AnonRecordPatFields<'a> {
    raw: &'a [u32],
}

impl<'a> AnonRecordPatFields<'a> {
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
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (SymId, PatId)> + 'a {
        self.raw.chunks_exact(2).map(|w| (SymId(w[0]), PatId(w[1])))
    }
}

/// Zero-allocation view over `(from_local, to_local)` bindings in `Pattern::Remap`.
#[derive(Clone, Copy, Debug)]
pub struct RemapBindingsSlice<'a> {
    raw: &'a [u32],
}

impl<'a> RemapBindingsSlice<'a> {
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
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (LocalIdx, LocalIdx)> + 'a {
        self.raw
            .chunks_exact(2)
            .map(|w| (LocalIdx(w[0]), LocalIdx(w[1])))
    }
}

/// Zero-allocation view over `(LocalIdx, TypeRef)` outputs in `Pattern::CodeEvidence`.
#[derive(Clone, Copy, Debug)]
pub struct CodeEvidenceOutputs<'a> {
    raw: &'a [u32],
}

impl<'a> CodeEvidenceOutputs<'a> {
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
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (LocalIdx, TypeRef)> + 'a {
        self.raw.chunks_exact(3).map(|w| {
            (
                LocalIdx(w[0]),
                TypeRef {
                    core: TermId(w[1]),
                    env: RuntimeEnvId(w[2]),
                },
            )
        })
    }
}

// ============================================================================
// Typed zero-allocation `PatView<'a>`
// ============================================================================

/// Zero-allocation decoded view of any pattern node in [`PatternStore`] / [`PatternStoreRef`].
#[derive(Clone, Debug)]
pub enum PatView<'a> {
    Wild,
    Unit,
    OptionalAbsent,
    OptionalPresent(PatId),
    Binding {
        local: LocalIdx,
        inner: PatId,
    },
    Observe {
        local: LocalIdx,
        inner: PatId,
    },
    ErrorResult {
        /// `OptTermId(u32::MAX)` (`is_none`) selects the success branch; otherwise exact error label.
        label: OptTermId,
        inner: PatId,
    },
    LitInline(PatInlineLit),
    LitTerm(TermId),
    LitPending {
        is_float: bool,
        negative: bool,
        spelling: SymId,
    },
    VariantUnit {
        declaration: DeclId,
        index: u32,
    },
    Variant {
        declaration: DeclId,
        index: u32,
        fields: PatSlice<'a>,
    },
    Record {
        declaration: DeclId,
        fields: PatSlice<'a>,
    },
    AnonRecord(AnonRecordPatFields<'a>),
    Tuple(PatSlice<'a>),
    TypeTuple(PatSlice<'a>),
    NominalType {
        declaration: DeclId,
        fields: PatSlice<'a>,
    },
    NormalForm {
        head: DeclId,
        arguments: PatSlice<'a>,
    },
    Or(PatSlice<'a>),
    Guard {
        pattern: PatId,
        condition: ExprId,
    },
    Then {
        first: PatId,
        value: ExprId,
        next: PatId,
    },
    Remap {
        pattern: PatId,
        bindings: RemapBindingsSlice<'a>,
    },
    CodeEvidence(CodeEvidenceOutputs<'a>),
    Unknown(RawPatOp, u64),
}

/// Decode a single pattern `(op, data)` against `extra` with zero allocation.
pub fn decode_pat<'a>(op: RawPatOp, data: u64, extra: &'a [u32]) -> PatView<'a> {
    match op {
        RawPatOp::WILD => PatView::Wild,
        RawPatOp::UNIT => PatView::Unit,
        RawPatOp::OPTIONAL_ABSENT => PatView::OptionalAbsent,
        RawPatOp::OPTIONAL_PRESENT => PatView::OptionalPresent(PatId(data as u32)),
        RawPatOp::BINDING => {
            let (local, inner) = unpack2(data);
            PatView::Binding {
                local: LocalIdx(local),
                inner: PatId(inner),
            }
        }
        RawPatOp::OBSERVE => {
            let (local, inner) = unpack2(data);
            PatView::Observe {
                local: LocalIdx(local),
                inner: PatId(inner),
            }
        }
        RawPatOp::ERROR_RESULT => {
            let (inner, label) = unpack2(data);
            PatView::ErrorResult {
                label: OptTermId(label),
                inner: PatId(inner),
            }
        }
        RawPatOp::LIT_INLINE => match PatInlineLit::decode(data) {
            Some(lit) => PatView::LitInline(lit),
            None => PatView::Unknown(op, data),
        },
        RawPatOp::LIT_TERM => PatView::LitTerm(TermId(data as u32)),
        RawPatOp::LIT_PENDING => {
            let (flags, sym) = unpack_sub(data);
            PatView::LitPending {
                is_float: (flags & 0b10) != 0,
                negative: (flags & 0b01) != 0,
                spelling: SymId(sym),
            }
        }
        RawPatOp::VARIANT_UNIT => {
            let (decl, index) = unpack2(data);
            PatView::VariantUnit {
                declaration: DeclId(decl),
                index,
            }
        }
        RawPatOp::VARIANT => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let index = extra[base];
            let len = extra[base + 1] as usize;
            PatView::Variant {
                declaration: DeclId(decl),
                index,
                fields: PatSlice::new(&extra[base + 2..base + 2 + len]),
            }
        }
        RawPatOp::RECORD => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            PatView::Record {
                declaration: DeclId(decl),
                fields: PatSlice::new(&extra[base + 1..base + 1 + len]),
            }
        }
        RawPatOp::ANON_RECORD => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            PatView::AnonRecord(AnonRecordPatFields::new(&extra[s..s + (len as usize) * 2]))
        }
        RawPatOp::TUPLE => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            PatView::Tuple(PatSlice::new(&extra[s..s + len as usize]))
        }
        RawPatOp::TYPE_TUPLE => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            PatView::TypeTuple(PatSlice::new(&extra[s..s + len as usize]))
        }
        RawPatOp::NOMINAL_TYPE => {
            let (decl, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            PatView::NominalType {
                declaration: DeclId(decl),
                fields: PatSlice::new(&extra[base + 1..base + 1 + len]),
            }
        }
        RawPatOp::NORMAL_FORM => {
            let (head, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            PatView::NormalForm {
                head: DeclId(head),
                arguments: PatSlice::new(&extra[base + 1..base + 1 + len]),
            }
        }
        RawPatOp::OR => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            PatView::Or(PatSlice::new(&extra[s..s + len as usize]))
        }
        RawPatOp::GUARD => {
            let (pat, cond) = unpack2(data);
            PatView::Guard {
                pattern: PatId(pat),
                condition: ExprId(cond),
            }
        }
        RawPatOp::THEN => {
            let (first, idx) = unpack2(data);
            let base = idx as usize;
            PatView::Then {
                first: PatId(first),
                value: ExprId(extra[base]),
                next: PatId(extra[base + 1]),
            }
        }
        RawPatOp::REMAP => {
            let (pat, idx) = unpack2(data);
            let base = idx as usize;
            let len = extra[base] as usize;
            PatView::Remap {
                pattern: PatId(pat),
                bindings: RemapBindingsSlice::new(&extra[base + 1..base + 1 + len * 2]),
            }
        }
        RawPatOp::CODE_EVIDENCE => {
            let (len, idx) = unpack2(data);
            let s = idx as usize;
            PatView::CodeEvidence(CodeEvidenceOutputs::new(&extra[s..s + (len as usize) * 3]))
        }
        _ => PatView::Unknown(op, data),
    }
}

// ============================================================================
// Owned `PatternStore` and zero-copy `PatternStoreRef<'a>`
// ============================================================================

/// Owned flat SoA pattern pool (`1 B` op + `8 B` data per pattern + shared `extra`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatternStore {
    pub ops: Vec<RawPatOp>,
    pub data: Vec<u64>,
    pub extra: Vec<u32>,
}

/// Zero-copy borrowed view over a [`PatternStore`] (either in-memory or `.flimg` `mmap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatternStoreRef<'a> {
    pub ops: &'a [RawPatOp],
    pub data: &'a [u64],
    pub extra: &'a [u32],
}

impl<'a> PatternStoreRef<'a> {
    #[inline]
    pub const fn len(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    #[inline]
    pub fn op(&self, id: PatId) -> RawPatOp {
        self.ops[id.index()]
    }

    #[inline]
    pub fn raw_data(&self, id: PatId) -> u64 {
        self.data[id.index()]
    }

    #[inline]
    pub fn view(&self, id: PatId) -> PatView<'a> {
        decode_pat(self.ops[id.index()], self.data[id.index()], self.extra)
    }

    /// A capturing arm is normalized to (requester arguments..., catch).
    /// A wildcard has no local, even when other parameters are continuations.
    pub fn handler_continuation(&self, pattern: PatId) -> Option<LocalIdx> {
        if pattern.index() >= self.len() {
            return None;
        }
        let catch = match self.view(pattern) {
            PatView::Tuple(parts) => parts.iter().next_back()?,
            _ => pattern,
        };
        if catch.index() >= self.len() {
            return None;
        }
        match self.view(catch) {
            PatView::Binding { local, .. } => Some(local),
            _ => None,
        }
    }

    pub fn to_owned(&self) -> PatternStore {
        PatternStore {
            ops: self.ops.to_vec(),
            data: self.data.to_vec(),
            extra: self.extra.to_vec(),
        }
    }
}

impl PatternStore {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn as_ref(&self) -> PatternStoreRef<'_> {
        PatternStoreRef {
            ops: &self.ops,
            data: &self.data,
            extra: &self.extra,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    #[inline]
    pub fn view(&self, id: PatId) -> PatView<'_> {
        self.as_ref().view(id)
    }

    pub fn approx_bytes(&self) -> usize {
        self.ops.len() * std::mem::size_of::<RawPatOp>()
            + self.data.len() * std::mem::size_of::<u64>()
            + self.extra.len() * std::mem::size_of::<u32>()
    }

    /// Truncate back to a saved checkpoint `(ops_len, extra_len)` for O(1) rollback.
    #[inline]
    pub fn truncate(&mut self, ops_len: usize, extra_len: usize) {
        self.ops.truncate(ops_len);
        self.data.truncate(ops_len);
        self.extra.truncate(extra_len);
    }

    #[inline]
    fn push_raw(&mut self, op: RawPatOp, data: u64) -> PatId {
        let id = PatId::from_usize(self.ops.len());
        self.ops.push(op);
        self.data.push(data);
        id
    }

    pub fn push_wild(&mut self) -> PatId {
        self.push_raw(RawPatOp::WILD, 0)
    }

    pub fn push_unit(&mut self) -> PatId {
        self.push_raw(RawPatOp::UNIT, 0)
    }

    pub fn push_optional_absent(&mut self) -> PatId {
        self.push_raw(RawPatOp::OPTIONAL_ABSENT, 0)
    }

    pub fn push_optional_present(&mut self, inner: PatId) -> PatId {
        self.push_raw(RawPatOp::OPTIONAL_PRESENT, inner.0 as u64)
    }

    pub fn push_binding(&mut self, local: LocalIdx, inner: PatId) -> PatId {
        self.push_raw(RawPatOp::BINDING, pack2(local.0, inner.0))
    }

    pub fn push_observe(&mut self, local: LocalIdx, inner: PatId) -> PatId {
        self.push_raw(RawPatOp::OBSERVE, pack2(local.0, inner.0))
    }

    pub fn push_error_result(&mut self, label: OptTermId, inner: PatId) -> PatId {
        self.push_raw(RawPatOp::ERROR_RESULT, pack2(inner.0, label.0))
    }

    pub fn push_lit_inline(&mut self, lit: PatInlineLit) -> PatId {
        self.push_raw(RawPatOp::LIT_INLINE, lit.encode())
    }

    pub fn push_lit_term(&mut self, term: TermId) -> PatId {
        self.push_raw(RawPatOp::LIT_TERM, term.0 as u64)
    }

    pub fn push_lit_pending(&mut self, is_float: bool, negative: bool, spelling: SymId) -> PatId {
        let flags = ((is_float as u8) << 1) | (negative as u8);
        self.push_raw(RawPatOp::LIT_PENDING, pack_sub(flags, spelling.0))
    }

    pub fn push_variant(&mut self, declaration: DeclId, index: u32, fields: &[PatId]) -> PatId {
        if fields.is_empty() {
            self.push_raw(RawPatOp::VARIANT_UNIT, pack2(declaration.0, index))
        } else {
            let idx = ExtraIdx::from_usize(self.extra.len());
            self.extra.push(index);
            self.extra.push(fields.len() as u32);
            for f in fields {
                self.extra.push(f.0);
            }
            self.push_raw(RawPatOp::VARIANT, pack2(declaration.0, idx.0))
        }
    }

    pub fn push_record(&mut self, declaration: DeclId, fields: &[PatId]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(fields.len() as u32);
        for f in fields {
            self.extra.push(f.0);
        }
        self.push_raw(RawPatOp::RECORD, pack2(declaration.0, idx.0))
    }

    pub fn push_anon_record(&mut self, fields: &[(SymId, PatId)]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for &(name, pat) in fields {
            self.extra.push(name.0);
            self.extra.push(pat.0);
        }
        self.push_raw(RawPatOp::ANON_RECORD, pack2(fields.len() as u32, idx.0))
    }

    pub fn push_tuple(&mut self, fields: &[PatId]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for f in fields {
            self.extra.push(f.0);
        }
        self.push_raw(RawPatOp::TUPLE, pack2(fields.len() as u32, idx.0))
    }

    pub fn push_type_tuple(&mut self, fields: &[PatId]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for f in fields {
            self.extra.push(f.0);
        }
        self.push_raw(RawPatOp::TYPE_TUPLE, pack2(fields.len() as u32, idx.0))
    }

    pub fn push_nominal_type(&mut self, declaration: DeclId, fields: &[PatId]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(fields.len() as u32);
        for f in fields {
            self.extra.push(f.0);
        }
        self.push_raw(RawPatOp::NOMINAL_TYPE, pack2(declaration.0, idx.0))
    }

    pub fn push_normal_form(&mut self, head: DeclId, arguments: &[PatId]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(arguments.len() as u32);
        for a in arguments {
            self.extra.push(a.0);
        }
        self.push_raw(RawPatOp::NORMAL_FORM, pack2(head.0, idx.0))
    }

    pub fn push_or(&mut self, patterns: &[PatId]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for p in patterns {
            self.extra.push(p.0);
        }
        self.push_raw(RawPatOp::OR, pack2(patterns.len() as u32, idx.0))
    }

    pub fn push_guard(&mut self, pattern: PatId, condition: ExprId) -> PatId {
        self.push_raw(RawPatOp::GUARD, pack2(pattern.0, condition.0))
    }

    pub fn push_then(&mut self, first: PatId, value: ExprId, next: PatId) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(value.0);
        self.extra.push(next.0);
        self.push_raw(RawPatOp::THEN, pack2(first.0, idx.0))
    }

    pub fn push_remap(&mut self, pattern: PatId, bindings: &[(LocalIdx, LocalIdx)]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        self.extra.push(bindings.len() as u32);
        for &(from, to) in bindings {
            self.extra.push(from.0);
            self.extra.push(to.0);
        }
        self.push_raw(RawPatOp::REMAP, pack2(pattern.0, idx.0))
    }

    pub fn push_code_evidence(&mut self, outputs: &[(LocalIdx, TypeRef)]) -> PatId {
        let idx = ExtraIdx::from_usize(self.extra.len());
        for &(local, ty) in outputs {
            self.extra.push(local.0);
            self.extra.push(ty.core.0);
            self.extra.push(ty.env.0);
        }
        self.push_raw(RawPatOp::CODE_EVIDENCE, pack2(outputs.len() as u32, idx.0))
    }
}
