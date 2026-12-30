//! Exact 8-byte `AnalUnit` taxonomy (all kinds), `VerifyKey`, and `ElabError`.
//!
//! Aligned with `02-fcu-and-concurrency.md` §4.1 and `04-downstream-no-package.md` §2.1.

use std::fmt;

use crate::handles::{
    BucketId, CguId, DeclId, DiagId, ModuleId, OpenInstanceId, PackageId, TermId,
};

/// All demand-driven compilation activity kinds in `Fcu`.
#[repr(u16)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum AnalUnitKind {
    // ── Header / Interface / Type-World Units (never depend on opaque FnBody) ─
    PackageAttributes = 0,
    ModuleExports = 1,
    DeclSig = 2,
    NominalHeader = 3,
    NominalLayout = 4,
    AliasDef = 5,
    TraitHeader = 6,
    TraitAssoc = 7,
    ImplHeader = 8,
    ImplBucket = 9,
    ConstVal = 10,
    StaticDecl = 11,
    FnDefault = 12,
    TypeDefault = 13,
    FieldDefault = 14,
    OpenDef = 15,

    // ── Staged / CMTT / Comptime Execution Units ──────────────────────────────
    CodeGenerator = 16,
    PatternGenerator = 17,
    DataConsumer = 18,
    ComptimeBlock = 19,

    // ── Body Elaboration Units (produce flat SoA BodyIr) ──────────────────────
    FnBody = 20,
    OpenInstance = 21,

    // ── Downstream Streaming Verification & Codegen Units (04-downstream) ─────
    FnVerify = 22,
    CodegenUnit = 23,
    DeclAttributes = 24,
}

impl AnalUnitKind {
    pub const COUNT: usize = 25;

    #[inline]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0 => Some(Self::PackageAttributes),
            1 => Some(Self::ModuleExports),
            2 => Some(Self::DeclSig),
            3 => Some(Self::NominalHeader),
            4 => Some(Self::NominalLayout),
            5 => Some(Self::AliasDef),
            6 => Some(Self::TraitHeader),
            7 => Some(Self::TraitAssoc),
            8 => Some(Self::ImplHeader),
            9 => Some(Self::ImplBucket),
            10 => Some(Self::ConstVal),
            11 => Some(Self::StaticDecl),
            12 => Some(Self::FnDefault),
            13 => Some(Self::TypeDefault),
            14 => Some(Self::FieldDefault),
            15 => Some(Self::OpenDef),
            16 => Some(Self::CodeGenerator),
            17 => Some(Self::PatternGenerator),
            18 => Some(Self::DataConsumer),
            19 => Some(Self::ComptimeBlock),
            20 => Some(Self::FnBody),
            21 => Some(Self::OpenInstance),
            22 => Some(Self::FnVerify),
            23 => Some(Self::CodegenUnit),
            24 => Some(Self::DeclAttributes),
            _ => None,
        }
    }

    /// Returns true if this kind is a pure DAG sink (`CodegenUnit`) that NO other unit can
    /// ever depend on — making it safe for cooperative stealing while parked.
    ///
    /// Note: `FnBody` and `FnVerify` are NOT DAG sinks (callers depend on callees' `FnVerify`
    /// summaries and comptime `FnBody`s, and both depend on headers), so stealing them onto a
    /// thread that already owns an `InProgress` unit on its active stack can invert a valid DAG
    /// edge into a false intra-thread cycle (`E9001`).
    #[inline(always)]
    pub const fn is_stealable_root(self) -> bool {
        matches!(self, Self::CodegenUnit)
    }

    /// Returns true if this kind should be skipped by `DepGraph::find_outdated_to_analyze`
    /// when breaking mutually recursive header cycles (per `02-fcu-and-concurrency.md` §5.3).
    #[inline(always)]
    pub const fn is_cycle_breaker_deferred(self) -> bool {
        matches!(self, Self::FnBody | Self::ComptimeBlock)
    }

    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::PackageAttributes => "package-attributes",
            Self::ModuleExports => "module-exports",
            Self::DeclSig => "decl-sig",
            Self::NominalHeader => "nominal-header",
            Self::NominalLayout => "nominal-layout",
            Self::AliasDef => "alias-def",
            Self::TraitHeader => "trait-header",
            Self::TraitAssoc => "trait-assoc",
            Self::ImplHeader => "impl-header",
            Self::ImplBucket => "impl-bucket",
            Self::ConstVal => "const-val",
            Self::StaticDecl => "static-decl",
            Self::FnDefault => "fn-default",
            Self::TypeDefault => "type-default",
            Self::FieldDefault => "field-default",
            Self::OpenDef => "open-def",
            Self::CodeGenerator => "code-generator",
            Self::PatternGenerator => "pattern-generator",
            Self::DataConsumer => "data-consumer",
            Self::ComptimeBlock => "comptime-block",
            Self::FnBody => "fn-body",
            Self::OpenInstance => "open-instance",
            Self::FnVerify => "fn-verify",
            Self::CodegenUnit => "codegen-unit",
            Self::DeclAttributes => "decl-attributes",
        }
    }
}

/// Canonical verification work unit identity inside `Fcu` (`04-downstream-no-package.md` §2.1).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum VerifyKey {
    /// Non-generic runtime function, method, static initializer, or test body.
    Decl(DeclId),
    /// Concrete monomorphized / open-fn / quote-expanded runtime instance.
    Instance(OpenInstanceId),
    /// Per-type Drop obligation & cleanup plan verification (`Drop` for `TermId`).
    DropGlue(TermId),
}

impl VerifyKey {
    const SUB_DECL: u16 = 0;

    const SUB_INSTANCE: u16 = 1;

    const SUB_DROP_GLUE: u16 = 2;

    #[inline(always)]
    pub const fn to_anal_unit(self) -> AnalUnit {
        match self {
            Self::Decl(d) => AnalUnit {
                kind: AnalUnitKind::FnVerify,
                sub: Self::SUB_DECL,
                id: d.0,
            },
            Self::Instance(id) => AnalUnit {
                kind: AnalUnitKind::FnVerify,
                sub: Self::SUB_INSTANCE,
                id: id.0,
            },
            Self::DropGlue(ty) => AnalUnit {
                kind: AnalUnitKind::FnVerify,
                sub: Self::SUB_DROP_GLUE,
                id: ty.0,
            },
        }
    }

    #[inline(always)]
    pub const fn from_anal_unit(unit: AnalUnit) -> Option<Self> {
        if unit.kind as u16 != AnalUnitKind::FnVerify as u16 {
            return None;
        }
        match unit.sub {
            Self::SUB_DECL => Some(Self::Decl(DeclId(unit.id))),
            Self::SUB_INSTANCE => Some(Self::Instance(OpenInstanceId(unit.id))),
            Self::SUB_DROP_GLUE => Some(Self::DropGlue(TermId(unit.id))),
            _ => None,
        }
    }
}

impl fmt::Display for VerifyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decl(d) => write!(f, "(verify-decl {})", d.0),
            Self::Instance(id) => write!(f, "(verify-instance {})", id.0),
            Self::DropGlue(ty) => write!(f, "(verify-drop-glue {})", ty.0),
        }
    }
}

/// Packed 8-byte demand-driven analysis unit identity (`02-fcu-and-concurrency.md` §4.1).
///
/// Packs losslessly into a `u64` for fast `FxHash`, atomic operations, and deterministic `Ord`
/// canonicalization (e.g., rotating detected cycles to `min(AnalUnit)`).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct AnalUnit {
    pub kind: AnalUnitKind,
    pub sub: u16,
    pub id: u32,
}

impl AnalUnit {
    /// Sentinel value representing "no active unit" on `PerThread`.
    pub const NONE: Self = Self {
        kind: AnalUnitKind::PackageAttributes,
        sub: u16::MAX,
        id: u32::MAX,
    };

    #[inline(always)]
    pub const fn new(kind: AnalUnitKind, sub: u16, id: u32) -> Self {
        Self { kind, sub, id }
    }

    #[inline(always)]
    pub const fn is_none(self) -> bool {
        self.sub == u16::MAX && self.id == u32::MAX
    }

    #[inline(always)]
    pub const fn pack_u64(self) -> u64 {
        ((self.kind as u64) << 48) | ((self.sub as u64) << 32) | (self.id as u64)
    }

    #[inline(always)]
    pub const fn unpack_u64(bits: u64) -> Option<Self> {
        let Some(kind) = AnalUnitKind::from_u16((bits >> 48) as u16) else {
            return None;
        };
        let sub = ((bits >> 32) & 0xFFFF) as u16;
        let id = (bits & 0xFFFF_FFFF) as u32;
        Some(Self { kind, sub, id })
    }

    #[inline(always)]
    pub const fn package_attributes(pkg: PackageId) -> Self {
        Self::new(AnalUnitKind::PackageAttributes, 0, pkg.0 as u32)
    }

    #[inline(always)]
    pub const fn module_exports(module: ModuleId) -> Self {
        Self::new(AnalUnitKind::ModuleExports, 0, module.0)
    }

    #[inline(always)]
    pub const fn decl_attributes(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::DeclAttributes, 0, decl.0)
    }

    #[inline]
    pub const fn decl_sig(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::DeclSig, 0, decl.0)
    }

    #[inline(always)]
    pub const fn nominal_header(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::NominalHeader, 0, decl.0)
    }

    #[inline(always)]
    pub const fn nominal_layout(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::NominalLayout, 0, decl.0)
    }

    #[inline(always)]
    pub const fn alias_def(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::AliasDef, 0, decl.0)
    }

    #[inline(always)]
    pub const fn trait_header(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::TraitHeader, 0, decl.0)
    }

    #[inline(always)]
    pub const fn trait_assoc(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::TraitAssoc, 0, decl.0)
    }

    #[inline(always)]
    pub const fn impl_header(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::ImplHeader, 0, decl.0)
    }

    #[inline(always)]
    pub const fn impl_bucket(bucket: BucketId) -> Self {
        Self::new(AnalUnitKind::ImplBucket, 0, bucket.0)
    }

    #[inline(always)]
    pub const fn const_val(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::ConstVal, 0, decl.0)
    }

    #[inline(always)]
    pub const fn static_decl(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::StaticDecl, 0, decl.0)
    }

    #[inline(always)]
    pub const fn fn_default(decl: DeclId, param_index: u16) -> Self {
        Self::new(AnalUnitKind::FnDefault, param_index, decl.0)
    }

    #[inline(always)]
    pub const fn type_default(decl: DeclId, param_index: u16) -> Self {
        Self::new(AnalUnitKind::TypeDefault, param_index, decl.0)
    }

    #[inline(always)]
    pub const fn field_default(decl: DeclId, field_index: u16) -> Self {
        Self::new(AnalUnitKind::FieldDefault, field_index, decl.0)
    }

    #[inline(always)]
    pub const fn open_def(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::OpenDef, 0, decl.0)
    }

    #[inline(always)]
    pub const fn code_generator(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::CodeGenerator, 0, decl.0)
    }

    #[inline(always)]
    pub const fn pattern_generator(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::PatternGenerator, 0, decl.0)
    }

    #[inline(always)]
    pub const fn data_consumer(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::DataConsumer, 0, decl.0)
    }

    #[inline(always)]
    pub const fn comptime_block(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::ComptimeBlock, 0, decl.0)
    }

    #[inline(always)]
    pub const fn fn_body(decl: DeclId) -> Self {
        Self::new(AnalUnitKind::FnBody, 0, decl.0)
    }

    #[inline(always)]
    pub const fn open_instance(id: OpenInstanceId) -> Self {
        Self::new(AnalUnitKind::OpenInstance, 0, id.0)
    }

    #[inline(always)]
    pub const fn fn_verify(key: VerifyKey) -> Self {
        key.to_anal_unit()
    }

    #[inline(always)]
    pub const fn codegen_unit(cgu: CguId) -> Self {
        Self::new(AnalUnitKind::CodegenUnit, 0, cgu.0)
    }
}

impl fmt::Display for AnalUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            return f.write_str("(anal-unit none)");
        }
        if self.sub == 0 {
            write!(f, "({} {})", self.kind.sexpr_name(), self.id)
        } else {
            write!(
                f,
                "({} {} :sub {})",
                self.kind.sexpr_name(),
                self.id,
                self.sub
            )
        }
    }
}

/// Result error returned by `PerThread::drive_unit` and `ensure_*` queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElabError {
    /// Root failure with diagnostic recorded in `DiagnosticStore`.
    Failed(DiagId),
    /// Upstream dependency failed; no duplicate diagnostic emitted.
    TransitiveFail,
    /// Deterministic semantic dependency cycle detected (rotated so `min(cycle)` is first).
    Cycle(Vec<AnalUnit>),
    /// Owning worker thread panicked while computing the unit; waiters woken safely.
    Poisoned,
    /// Slot data was not published by provider even though unit transitioned to `Done`.
    MissingData(AnalUnit),
}

pub type ElabResult<T> = Result<T, ElabError>;

const _: () = {
    assert!(std::mem::size_of::<AnalUnit>() == 8);
    assert!(std::mem::align_of::<AnalUnit>() == 4);
};
