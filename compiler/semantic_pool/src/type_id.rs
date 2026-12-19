//! Deterministic 128-bit Merkle ABI `type_id` computation kernel directly on
//! [`SemanticPool`] + [`TypeIdWorld`] (`TypeRef` input, zero `nir::Package`).
//!
//! Enforces `01-semantic-pool.md` §7.3:
//! - Global origins and projections can fill runtime holes. Local or abstract
//!   origins are rejected with [`TypeIdError::NonGlobalRuntimeOrigin`].
//! - Canonical global singletons (`RawTag::RUNTIME_GLOBAL`, e.g.
//!   `std.mem.DefaultAllocator.default`) mix `global_runtime_origin_digest` into
//!   the SHA-256 stream so default-allocator containers have stable cross-unit ABI IDs.
//! - Recursive pointer graphs terminate deterministically via preorder recursion markers.
//! - Raw `0u128` digests map deterministically to `1u128` (`NonZeroU128`).

use crate::handles::{DeclId, GlobalRuntimeId, RuntimeEnvId, Sort, SymId, TermId, TypeRef};
use crate::hash::Sha256;
use crate::layout::{LayoutError, NicheScalar, compute_layout_and_niche};
use crate::runtime_env::RuntimeAtomKind;
use crate::term::{Primitive, TermData};
use crate::worlds::{PackedMode, TypeIdWorld, VariantShape};
use smallvec::SmallVec;
use std::fmt;
use std::num::NonZeroU128;

const TYPE_ID_DOMAIN: &[u8] = b"flurry:type_id:v1\0";

const MAX_TYPE_ID_DEPTH: usize = 256;

/// Domain-separated canonical SHA-256 stream writer backing each Merkle ABI node digest.
#[derive(Clone, Debug)]
pub struct CanonicalDigest {
    sha: Sha256,
}

impl CanonicalDigest {
    pub fn new(node_tag: &[u8]) -> Self {
        let mut sha = Sha256::new();
        sha.update(TYPE_ID_DOMAIN);
        let mut d = Self { sha };
        d.bytes(node_tag);
        d
    }

    #[inline]
    pub fn tag(&mut self, tag: &[u8]) {
        self.bytes(tag);
    }

    #[inline]
    pub fn u8(&mut self, value: u8) {
        self.sha.update_u8(value);
    }

    #[inline]
    pub fn bool(&mut self, value: bool) {
        self.sha.update_bool(value);
    }

    #[inline]
    pub fn u16(&mut self, value: u16) {
        self.sha.update(&value.to_le_bytes());
    }

    #[inline]
    pub fn u32(&mut self, value: u32) {
        self.sha.update_u32(value);
    }

    #[inline]
    pub fn u64(&mut self, value: u64) {
        self.sha.update_u64(value);
    }

    #[inline]
    pub fn u128(&mut self, value: u128) {
        self.sha.update(&value.to_le_bytes());
    }

    #[inline]
    pub fn usize(&mut self, value: usize) {
        self.u64(value as u64);
    }

    #[inline]
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.usize(bytes.len());
        self.sha.update(bytes);
    }

    #[inline]
    pub fn str(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    #[inline]
    pub fn digest32(&mut self, digest: &[u8; 32]) {
        self.sha.update(digest);
    }

    #[inline]
    pub fn finish(self) -> [u8; 32] {
        self.sha.finalize()
    }
}

/// Deterministically map a 256-bit digest to a guaranteed non-zero 128-bit `type_id`.
#[inline]
pub fn digest_to_non_zero_u128(digest: [u8; 32]) -> NonZeroU128 {
    let mut head = [0u8; 16];
    head.copy_from_slice(&digest[..16]);
    let raw = u128::from_be_bytes(head);
    NonZeroU128::new(if raw == 0 { 1 } else { raw }).expect("non-zero u128")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConcreteStructInfoIds {
    pub packed: PackedMode,
    pub fields: SmallVec<[(SymId, TermId); 8]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConcreteVariantInfoIds {
    pub name: SymId,
    pub shape: VariantShape,
    pub fields: SmallVec<[TermId; 4]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EnumEncodingSpec {
    pub width: u32,
    pub exhaustive: bool,
    pub discriminants: Vec<u128>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SymbolEncodingSpec {
    pub symbols: Vec<SymId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConcreteEnumInfoIds {
    pub variants: Vec<ConcreteVariantInfoIds>,
    pub encoding: Option<EnumEncodingSpec>,
    pub symbol_encoding: Option<SymbolEncodingSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeIdError {
    MissingTarget,
    BudgetExhausted,
    NotAType(TermId),
    OpenGeneric(TermId),
    Unresolved(TermId),
    ComptimeOnly(TermId),
    NonGlobalRuntimeOrigin(RuntimeEnvId),
    MissingGlobalRuntimeDigest(GlobalRuntimeId),
    InvalidStableSince {
        decl: Option<DeclId>,
        detail: String,
    },
    Layout(LayoutError),
    Unsupported(TermId),
}

impl fmt::Display for TypeIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingTarget => f.write_str("(type-id-error missing-target)"),
            Self::BudgetExhausted => f.write_str("(type-id-error budget-exhausted)"),
            Self::NotAType(t) => write!(f, "(type-id-error (not-a-type {t:?}))"),
            Self::OpenGeneric(t) => write!(f, "(type-id-error (open-generic {t:?}))"),
            Self::Unresolved(t) => write!(f, "(type-id-error (unresolved {t:?}))"),
            Self::ComptimeOnly(t) => write!(f, "(type-id-error (comptime-only {t:?}))"),
            Self::NonGlobalRuntimeOrigin(env) => {
                write!(f, "(type-id-error (non-global-runtime-origin {env:?}))")
            }
            Self::MissingGlobalRuntimeDigest(g) => {
                write!(f, "(type-id-error (missing-global-runtime-digest {g:?}))")
            }
            Self::InvalidStableSince { decl, detail } => {
                write!(
                    f,
                    "(type-id-error (invalid-stable-since {decl:?} {detail:?}))"
                )
            }
            Self::Layout(e) => write!(f, "(type-id-error (layout {e}))"),
            Self::Unsupported(t) => write!(f, "(type-id-error (unsupported {t:?}))"),
        }
    }
}

impl std::error::Error for TypeIdError {}

impl From<LayoutError> for TypeIdError {
    fn from(err: LayoutError) -> Self {
        match err {
            LayoutError::BudgetExhausted => Self::BudgetExhausted,
            LayoutError::ComptimeOnly(t) => Self::ComptimeOnly(t),
            LayoutError::Unresolved(t) => Self::Unresolved(t),
            other => Self::Layout(other),
        }
    }
}

/// Compute the deterministic 128-bit Merkle ABI `type_id` for `ty_ref`.
///
/// Rejects non-global bindings (`NonGlobalRuntimeOrigin`) so call-site local
/// runtime-dependent types can never falsely receive a cross-unit ABI fingerprint.
pub fn compute_type_id(
    world: &mut impl TypeIdWorld,
    ty_ref: TypeRef,
    fuel: &mut usize,
) -> Result<NonZeroU128, TypeIdError> {
    if world.target().is_none() {
        return Err(TypeIdError::MissingTarget);
    }
    if world.pool().sort(ty_ref.core) != Sort::Type {
        return Err(TypeIdError::NotAType(ty_ref.core));
    }
    let mut engine = MerkleEngine {
        world,
        fuel,
        visiting: SmallVec::new(),
        runtime_args: SmallVec::new(),
    };
    // Resolve binding identities in dependency order. Neither an environment
    // index nor its local numbering can contribute to a public fingerprint.
    for atom in engine.world.pool().env_atoms(ty_ref.env) {
        engine.charge(1)?;
        let digest = match atom.as_entry() {
            RuntimeAtomKind::Global(origin) => engine.global_digest(origin)?,
            RuntimeAtomKind::Field {
                base_index,
                field_index,
            } => {
                let base = engine
                    .runtime_args
                    .get(base_index as usize)
                    .ok_or(TypeIdError::NonGlobalRuntimeOrigin(ty_ref.env))?;
                field_digest(base, field_index)
            }
            _ => return Err(TypeIdError::NonGlobalRuntimeOrigin(ty_ref.env)),
        };
        engine.runtime_args.push(digest);
    }
    let digest = engine.type_digest(ty_ref.core, 0)?;
    Ok(digest_to_non_zero_u128(digest))
}

fn field_digest(base: &[u8; 32], index: u32) -> [u8; 32] {
    let mut d = CanonicalDigest::new(b"runtime-field");
    d.digest32(base);
    d.u32(index);
    d.finish()
}

struct MerkleEngine<'a, W: TypeIdWorld> {
    world: &'a mut W,
    fuel: &'a mut usize,
    runtime_args: SmallVec<[[u8; 32]; 4]>,
    visiting: SmallVec<[TermId; 16]>,
}

impl<W: TypeIdWorld> MerkleEngine<'_, W> {
    fn charge(&mut self, amount: usize) -> Result<(), TypeIdError> {
        *self.fuel = self
            .fuel
            .checked_sub(amount)
            .ok_or(TypeIdError::BudgetExhausted)?;
        Ok(())
    }

    fn hash_decl_identity(
        &mut self,
        decl: DeclId,
        out: &mut CanonicalDigest,
    ) -> Result<(), TypeIdError> {
        if let Some(path) = self.world.declaration_path(decl) {
            let pkg_id = path.package;
            let segs: SmallVec<[SymId; 8]> = SmallVec::from_slice(path.segments);
            let pkg_meta = self.world.package_metadata(pkg_id).cloned();
            if let Some(meta) = pkg_meta {
                out.tag(b"pkg");
                out.str(&meta.name);
                let version = match self.world.stable_since_attr(decl)? {
                    Some(sym) => self.world.pool().sym_str(sym).to_owned(),
                    None => meta.version,
                };
                out.str(&version);
            } else {
                out.tag(b"pkg-id");
                out.u16(pkg_id.0);
            }
            out.usize(segs.len());
            for seg in segs {
                out.str(self.world.pool().sym_str(seg));
            }
        } else {
            out.tag(b"decl-raw");
            out.u32(decl.0);
        }
        Ok(())
    }

    fn hash_layout_and_niche(
        &mut self,
        ty: TermId,
        out: &mut CanonicalDigest,
    ) -> Result<(), TypeIdError> {
        let ln = compute_layout_and_niche(self.world, ty, self.fuel)?;
        out.tag(b"layout");
        out.u64(ln.layout.size);
        out.u64(ln.layout.align);
        match ln.niche {
            Some(n) => {
                out.bool(true);
                out.usize(n.path.len());
                for &idx in &n.path {
                    out.usize(idx);
                }
                match n.scalar {
                    NicheScalar::Pointer => out.u8(0),
                    NicheScalar::Int { bits } => {
                        out.u8(1);
                        out.u32(bits);
                    }
                }
                out.u64(n.start);
                out.u64(n.count);
                out.bool(n.needs_bool_widen);
            }
            None => out.bool(false),
        }
        Ok(())
    }

    fn type_digest(&mut self, ty: TermId, depth: usize) -> Result<[u8; 32], TypeIdError> {
        self.charge(1)?;
        if depth >= MAX_TYPE_ID_DEPTH {
            return Err(TypeIdError::BudgetExhausted);
        }
        if let Some(pos) = self.visiting.iter().position(|&t| t == ty) {
            let mut d = CanonicalDigest::new(b"back-edge");
            d.usize(self.visiting.len() - pos);
            return Ok(d.finish());
        }

        let target_bits = self
            .world
            .target()
            .ok_or(TypeIdError::MissingTarget)?
            .pointer_bits();
        let data = self.world.pool().view(ty);

        match data {
            TermData::Primitive(p) if p.is_comptime_only() => Err(TypeIdError::ComptimeOnly(ty)),
            TermData::Primitive(Primitive::BitVec(w)) => {
                let mut d = CanonicalDigest::new(b"prim-bitvec");
                d.u32(w);
                self.hash_layout_and_niche(ty, &mut d)?;
                Ok(d.finish())
            }
            TermData::Primitive(p) => {
                let mut d = CanonicalDigest::new(b"prim");
                d.str(&p.sexpr_name());
                if matches!(
                    p,
                    Primitive::Isize | Primitive::Usize | Primitive::Str | Primitive::Symbol
                ) {
                    d.u32(target_bits);
                }
                self.hash_layout_and_niche(ty, &mut d)?;
                Ok(d.finish())
            }
            TermData::DomainMarker(_)
            | TermData::ComptimeFunction(_)
            | TermData::NormalFormFunction { .. }
            | TermData::Lift(_)
            | TermData::CodeExpr { .. }
            | TermData::CodePattern { .. } => Err(TypeIdError::ComptimeOnly(ty)),

            TermData::Hole { .. } | TermData::Bound { .. } | TermData::Rigid { .. } => {
                Err(TypeIdError::OpenGeneric(ty))
            }
            TermData::AssociatedType { .. }
            | TermData::AssociatedTypeCall { .. }
            | TermData::ComptimeCall { .. }
            | TermData::DeferredErrorResult { .. }
            | TermData::FieldType { .. }
            | TermData::VariantFieldType { .. }
            | TermData::TupleAppend { .. } => Err(TypeIdError::Unresolved(ty)),

            TermData::Pointer(inner) => {
                let mut d = CanonicalDigest::new(b"pointer");
                d.u32(target_bits);
                self.visiting.push(ty);
                let inner_digest = self.type_digest(inner, depth + 1);
                self.visiting.pop();
                d.digest32(&inner_digest?);
                Ok(d.finish())
            }
            TermData::Optional(inner) => {
                let mut d = CanonicalDigest::new(b"optional");
                self.hash_layout_and_niche(ty, &mut d)?;
                let inner_digest = self.type_digest(inner, depth + 1)?;
                d.digest32(&inner_digest);
                Ok(d.finish())
            }
            TermData::ErrorResult { errors, result } => {
                let mut d = CanonicalDigest::new(b"error-result");
                self.hash_layout_and_niche(ty, &mut d)?;
                let res_d = self.type_digest(result, depth + 1)?;
                d.digest32(&res_d);
                // The pool already removes equal labels, but its ordering can depend on
                // session-local declaration numbers. Order the complete Merkle children
                // for the ABI, without using digest equality to merge semantic labels.
                let mut labels = SmallVec::<[[u8; 32]; 4]>::with_capacity(errors.len());
                for error in errors {
                    labels.push(self.type_digest(error, depth + 1)?);
                }
                labels.sort_unstable();
                d.usize(labels.len());
                for label in &labels {
                    d.digest32(label);
                }
                Ok(d.finish())
            }
            TermData::Computation { effects, result } => {
                let mut flat: SmallVec<[crate::term::EffectOp; 8]> = SmallVec::new();
                flat.extend(effects);
                let mut cur_res = result;
                while let TermData::Computation {
                    effects: inner_effects,
                    result: inner_res,
                } = self.world.pool().view(cur_res)
                {
                    flat.extend(inner_effects);
                    cur_res = inner_res;
                }
                if flat.is_empty() {
                    return self.type_digest(cur_res, depth + 1);
                }
                let mut op_digests: SmallVec<[[u8; 32]; 8]> = SmallVec::with_capacity(flat.len());
                for op in &flat {
                    let mut od = CanonicalDigest::new(b"effect-op");
                    self.hash_decl_identity(op.decl, &mut od)?;
                    od.usize(op.args.len());
                    for &arg in &op.args {
                        let ad = self.arg_digest(arg, depth + 1)?;
                        od.digest32(&ad);
                    }
                    op_digests.push(od.finish());
                }
                let n = flat.len();
                let mut in_degree: SmallVec<[u32; 8]> = smallvec::smallvec![0; n];
                let mut adj: Vec<SmallVec<[u32; 4]>> = vec![SmallVec::new(); n];
                let pool = self.world.pool();
                for i in 0..n {
                    for j in (i + 1)..n {
                        if !pool.effect_ops_provably_distinct(&flat[i], &flat[j]) {
                            adj[i].push(j as u32);
                            in_degree[j] += 1;
                        }
                    }
                }
                let mut picked: SmallVec<[bool; 8]> = smallvec::smallvec![false; n];
                let mut d = CanonicalDigest::new(b"computation");
                let res_d = self.type_digest(cur_res, depth + 1)?;
                d.digest32(&res_d);
                d.usize(n);
                for _ in 0..n {
                    let mut best: Option<usize> = None;
                    for i in 0..n {
                        if picked[i] || in_degree[i] != 0 {
                            continue;
                        }
                        if best.is_none_or(|b| op_digests[i] < op_digests[b]) {
                            best = Some(i);
                        }
                    }
                    let idx = best.expect("effect dependence graph is a strict DAG");
                    picked[idx] = true;
                    d.digest32(&op_digests[idx]);
                    for &nxt in &adj[idx] {
                        in_degree[nxt as usize] -= 1;
                    }
                }
                Ok(d.finish())
            }
            TermData::Function { params, result } => {
                if params.iter().any(|p| p.sort != Sort::Runtime) {
                    return Err(TypeIdError::ComptimeOnly(ty));
                }
                let mut d = CanonicalDigest::new(b"function");
                d.u32(target_bits);
                d.usize(params.len());
                for p in params {
                    d.u8(p.sort as u8);
                    let pd = self.type_digest(p.ty, depth + 1)?;
                    d.digest32(&pd);
                }
                let rd = self.type_digest(result, depth + 1)?;
                d.digest32(&rd);
                Ok(d.finish())
            }
            TermData::UnsafeFunction(inner) => {
                let mut d = CanonicalDigest::new(b"unsafe-fn");
                let id = self.type_digest(inner, depth + 1)?;
                d.digest32(&id);
                Ok(d.finish())
            }
            TermData::PureFunction(inner) => {
                let mut d = CanonicalDigest::new(b"pure-fn");
                let id = self.type_digest(inner, depth + 1)?;
                d.digest32(&id);
                Ok(d.finish())
            }
            TermData::AbiFunction {
                abi,
                variadic,
                inner,
            } => {
                let mut d = CanonicalDigest::new(b"abi-fn");
                d.u8(abi as u8);
                d.u8(u8::from(variadic));
                let id = self.type_digest(inner, depth + 1)?;
                d.digest32(&id);
                Ok(d.finish())
            }
            TermData::Closure {
                environment,
                signature,
            } => {
                let mut d = CanonicalDigest::new(b"closure");
                self.hash_layout_and_niche(ty, &mut d)?;
                let sd = self.type_digest(signature, depth + 1)?;
                d.digest32(&sd);
                d.usize(environment.len());
                for &cap in &environment {
                    let cd = self.type_digest(cap, depth + 1)?;
                    d.digest32(&cd);
                }
                Ok(d.finish())
            }
            TermData::Tuple(items) => {
                let mut d = CanonicalDigest::new(b"tuple");
                self.hash_layout_and_niche(ty, &mut d)?;
                d.usize(items.len());
                for &item in &items {
                    let id = self.type_digest(item, depth + 1)?;
                    d.digest32(&id);
                }
                Ok(d.finish())
            }
            TermData::Record(fields) => {
                let mut d = CanonicalDigest::new(b"record");
                self.hash_layout_and_niche(ty, &mut d)?;
                d.usize(fields.len());
                for &(name, fty) in &fields {
                    d.str(self.world.pool().sym_str(name));
                    let fd = self.type_digest(fty, depth + 1)?;
                    d.digest32(&fd);
                }
                Ok(d.finish())
            }
            TermData::TraitObject { interface, args } => {
                let mut d = CanonicalDigest::new(b"trait-object");
                d.u32(target_bits);
                self.hash_decl_identity(interface, &mut d)?;
                d.usize(args.len());
                for &arg in &args {
                    let ad = self.arg_digest(arg, depth + 1)?;
                    d.digest32(&ad);
                }
                Ok(d.finish())
            }
            TermData::RefinedTrait {
                base,
                interface,
                args,
            } => {
                let mut d = CanonicalDigest::new(b"refined-trait");
                d.u32(target_bits);
                let bd = self.arg_digest(base, depth + 1)?;
                d.digest32(&bd);
                self.hash_decl_identity(interface, &mut d)?;
                d.usize(args.len());
                for &arg in &args {
                    let ad = self.arg_digest(arg, depth + 1)?;
                    d.digest32(&ad);
                }
                Ok(d.finish())
            }
            TermData::RefinedCallback { base, guarantees } => {
                let mut d = CanonicalDigest::new(b"refined-callback");
                d.u32(target_bits);
                let bd = self.arg_digest(base, depth + 1)?;
                d.digest32(&bd);
                d.u8(guarantees);
                Ok(d.finish())
            }
            TermData::NormalForm {
                head,
                sort: Sort::Type,
                args,
            } => {
                let mut d = CanonicalDigest::new(b"normal-form");
                self.hash_decl_identity(head, &mut d)?;
                self.hash_layout_and_niche(ty, &mut d)?;
                d.usize(args.len());
                for &arg in &args {
                    let ad = self.arg_digest(arg, depth + 1)?;
                    d.digest32(&ad);
                }
                Ok(d.finish())
            }
            TermData::Nominal { decl, args } => {
                let mut d = CanonicalDigest::new(b"nominal");
                self.hash_decl_identity(decl, &mut d)?;
                self.hash_layout_and_niche(ty, &mut d)?;
                d.usize(args.len());
                for &arg in &args {
                    let ad = self.arg_digest(arg, depth + 1)?;
                    d.digest32(&ad);
                }

                self.visiting.push(ty);
                let body_res: Result<(), TypeIdError> = (|| {
                    if let Some(st) = self.world.concrete_struct_info(ty, self.fuel)? {
                        d.tag(b"struct");
                        d.u8(st.packed as u8);
                        d.usize(st.fields.len());
                        for (name, fty) in st.fields {
                            d.str(self.world.pool().sym_str(name));
                            let fd = self.type_digest(fty, depth + 1)?;
                            d.digest32(&fd);
                        }
                    } else if let Some(en) = self.world.concrete_enum_info(ty, self.fuel)? {
                        d.tag(b"enum");
                        d.usize(en.variants.len());
                        for v in en.variants {
                            d.str(self.world.pool().sym_str(v.name));
                            d.u8(v.shape as u8);
                            d.usize(v.fields.len());
                            for fty in v.fields {
                                let fd = self.type_digest(fty, depth + 1)?;
                                d.digest32(&fd);
                            }
                        }
                        if let Some(enc) = en.encoding {
                            d.tag(b"enum-enc");
                            d.u32(enc.width);
                            d.bool(enc.exhaustive);
                            d.usize(enc.discriminants.len());
                            for disc in enc.discriminants {
                                d.u128(disc);
                            }
                        }
                        if let Some(senc) = en.symbol_encoding {
                            d.tag(b"enum-sym-enc");
                            d.usize(senc.symbols.len());
                            for sym in senc.symbols {
                                d.str(self.world.pool().sym_str(sym));
                            }
                        }
                    }
                    Ok(())
                })();
                self.visiting.pop();
                body_res?;

                Ok(d.finish())
            }
            _ => Err(TypeIdError::Unsupported(ty)),
        }
    }

    fn arg_digest(&mut self, term: TermId, depth: usize) -> Result<[u8; 32], TypeIdError> {
        self.charge(1)?;
        if depth >= MAX_TYPE_ID_DEPTH {
            return Err(TypeIdError::BudgetExhausted);
        }
        match self.world.pool().sort(term) {
            Sort::Type => self.type_digest(term, depth + 1),
            Sort::Runtime => self.runtime_arg_digest(term, depth + 1),
            Sort::ComptimeValue => self.value_arg_digest(term, depth + 1),
        }
    }

    fn global_digest(&mut self, origin: GlobalRuntimeId) -> Result<[u8; 32], TypeIdError> {
        let origin_digest = self
            .world
            .global_runtime_origin_digest(origin)
            .ok_or(TypeIdError::MissingGlobalRuntimeDigest(origin))?;
        let mut d = CanonicalDigest::new(b"runtime-global");
        d.digest32(&origin_digest);
        Ok(d.finish())
    }

    fn runtime_arg_digest(&mut self, term: TermId, depth: usize) -> Result<[u8; 32], TypeIdError> {
        if depth >= MAX_TYPE_ID_DEPTH {
            return Err(TypeIdError::BudgetExhausted);
        }
        match self.world.pool().view(term) {
            TermData::RuntimeGlobal(origin) => self.global_digest(origin),
            TermData::RuntimeField { base, field_index } => {
                self.charge(1)?;
                Ok(field_digest(
                    &self.runtime_arg_digest(base, depth + 1)?,
                    field_index,
                ))
            }
            TermData::Hole {
                index,
                sort: Sort::Runtime,
            } => self
                .runtime_args
                .get(index as usize)
                .copied()
                .ok_or(TypeIdError::OpenGeneric(term)),
            TermData::Hole { .. } | TermData::Bound { .. } | TermData::Rigid { .. } => {
                Err(TypeIdError::OpenGeneric(term))
            }
            _ => Err(TypeIdError::Unsupported(term)),
        }
    }

    fn value_arg_digest(&mut self, term: TermId, depth: usize) -> Result<[u8; 32], TypeIdError> {
        let mut d = CanonicalDigest::new(b"comptime-val");
        match self.world.pool().view(term) {
            TermData::ValUnit => d.tag(b"unit"),
            TermData::ValBool(b) => {
                d.tag(b"bool");
                d.bool(b);
            }
            TermData::ValChar(c) => {
                d.tag(b"char");
                d.u32(c as u32);
            }
            TermData::ValFloat16(b) => {
                d.tag(b"f16");
                d.u16(b);
            }
            TermData::ValBFloat16(b) => {
                d.tag(b"bf16");
                d.u16(b);
            }
            TermData::ValFloat32(b) => {
                d.tag(b"f32");
                d.u32(b);
            }
            TermData::ValFloat64(b) => {
                d.tag(b"f64");
                d.u64(b);
            }
            TermData::ValInt(big) => {
                d.tag(b"int");
                d.bool(big.negative);
                d.usize(big.limbs.len());
                for limb in big.limbs {
                    d.u32(limb);
                }
            }
            TermData::ValDecimal(dec) => {
                d.tag(b"decimal");
                d.bool(dec.negative);
                d.str(self.world.pool().sym_str(dec.digits));
                d.bool(dec.exp_negative);
                d.usize(dec.exp_limbs.len());
                for limb in dec.exp_limbs {
                    d.u32(limb);
                }
            }
            TermData::ValBitVec(bv) => {
                d.tag(b"bitvec");
                d.u32(bv.width);
                d.usize(bv.words.len());
                for w in bv.words {
                    d.u32(w);
                }
            }
            TermData::ValString(s) => {
                d.tag(b"str");
                d.str(self.world.pool().sym_str(s));
            }
            TermData::ValSymbol(s) => {
                d.tag(b"sym");
                d.str(self.world.pool().sym_str(s));
            }
            TermData::ValTuple(items) => {
                d.tag(b"tuple-val");
                d.usize(items.len());
                for item in items {
                    let id = self.arg_digest(item, depth + 1)?;
                    d.digest32(&id);
                }
            }
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => {
                d.tag(b"nom-val");
                // `ty` here might be comptime-only (e.g. `meta.List<Type>`), so hash structurally.
                d.u64(self.world.pool().stable_hash(ty));
                d.u32(variant.unwrap_or(u32::MAX));
                d.usize(fields.len());
                for f in fields {
                    let fd = self.arg_digest(f, depth + 1)?;
                    d.digest32(&fd);
                }
            }
            TermData::ValListConcat { ty, parts } => {
                d.tag(b"list-val");
                // `ty` here is typically comptime-only (e.g. `meta.List<Type>`), so hash structurally
                // alongside each element's canonical digest.
                d.u64(self.world.pool().stable_hash(ty));
                d.usize(parts.len());
                for p in parts {
                    let pd = self.arg_digest(p, depth + 1)?;
                    d.digest32(&pd);
                }
            }
            TermData::Hole { .. } | TermData::Bound { .. } | TermData::Rigid { .. } => {
                return Err(TypeIdError::OpenGeneric(term));
            }
            _ => {
                d.tag(b"fallback");
                d.u64(self.world.pool().stable_hash(term));
            }
        }
        Ok(d.finish())
    }
}
