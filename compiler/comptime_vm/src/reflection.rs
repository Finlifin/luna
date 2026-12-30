//! Direct `meta.*` reflection, layout, type-id, bounded-stack-bytes, object, and text
//! queries operating directly on `Fcu` + `SemanticPool` + `StagedSynthDefs`
//! (ZERO `nir::Package`, `03-body-ir-and-comptime.md` §三.6.1).

use body_ir::{
    EnumStructureQuery, ImplicitQueryKind, ObjectEditKind, ObjectQueryKind, ReflectUnaryOp,
    TextQueryKind, TypeKindQuery, TypeLayoutQuery, TypeQualifier,
};
use fcu::{DeclKind, FileId, SourceSpan, StackBoundKind};
use semantic_pool::{
    BigIntData, CanonicalPathRef, ConcreteEnumInfoIds, ConcreteStructInfoIds,
    ConcreteVariantInfoIds, DeclId, EnumEncodingSpec, FieldLookup, GlobalRuntimeId, LayoutError,
    LayoutWorld, NominalKind, NominalLayoutIds, NormalFormRole, PackageId, PackageMetadata,
    PackedMode, Primitive, SemanticPool, Sort, SymId, SymbolEncodingSpec, TargetData, TermData,
    TermDisplay, TermId, TermKey, ThreadId, TypeIdError, TypeIdWorld, TypeRef, VariantShape,
    compute_bit_width, compute_field_offset, compute_has_niche, compute_layout, compute_needs_drop,
    compute_stride, compute_type_id,
};
use smallvec::SmallVec;

use crate::error::{ImplicitCallSite, VmBudget, VmError, VmResult};
use crate::synth::{
    StagedSynthDefs, SynthFieldSpec, SynthVariantSpec, decode_nominal_fields,
    decode_nominal_variants, is_staged_decl,
};
use crate::world::ComptimeHost;

/// Lightweight adapter bridging [`ComptimeHost`] + [`StagedSynthDefs`] to
/// `semantic_pool::{LayoutWorld, TypeIdWorld}` with ZERO `nir::Package`.
pub struct HostLayoutWorld<'a, H: ComptimeHost + ?Sized> {
    pub host: &'a mut H,
    pub staged: &'a StagedSynthDefs,
    pkg_meta_cache: Vec<(PackageId, PackageMetadata)>,
    path_cache: Vec<(DeclId, PackageId, SmallVec<[SymId; 4]>)>,
}

impl<'a, H: ComptimeHost + ?Sized> HostLayoutWorld<'a, H> {
    pub fn new(host: &'a mut H, staged: &'a StagedSynthDefs) -> Self {
        Self {
            host,
            staged,
            pkg_meta_cache: Vec::new(),
            path_cache: Vec::new(),
        }
    }

    /// Pre-populate package metadata and canonical paths for `TypeIdWorld` queries on `ty`,
    /// including all transitively referenced nominal fields, newtype representations, and
    /// enum variant payload types so `declaration_path` never falls back to session-local IDs.
    pub fn prime_type_id_metadata(&mut self, root_ty: TermId) {
        const MAX_PRIME_NODES: usize = 8192;
        let mut stack = vec![root_ty];
        let mut seen = rustc_hash::FxHashSet::default();
        let mut visited = 0usize;
        while let Some(ty) = stack.pop() {
            if visited >= MAX_PRIME_NODES || !seen.insert(ty) {
                continue;
            }
            visited += 1;
            match self.host.pool().view(ty) {
                TermData::Nominal { decl, args } => {
                    self.prime_decl(decl);
                    let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                    stack.extend(arg_vec.iter().copied());
                    match self.nominal_kind(decl) {
                        Some(NominalKind::Struct | NominalKind::Union) => {
                            if let Ok(fields) = self.resolve_nominal_fields(decl) {
                                for f in fields {
                                    let fty = instantiate_term(self.host, f.ty, &arg_vec);
                                    stack.push(fty);
                                }
                            }
                        }
                        Some(NominalKind::Newtype) => {
                            if let Some(rep_ty) = self.resolve_newtype_rep(decl) {
                                let instantiated = instantiate_term(self.host, rep_ty, &arg_vec);
                                stack.push(instantiated);
                            }
                        }
                        Some(NominalKind::Enum) => {
                            if let Ok(variants) = self.resolve_nominal_variants(decl) {
                                for v in variants {
                                    for f in v.fields {
                                        let fty = instantiate_term(self.host, f.ty, &arg_vec);
                                        stack.push(fty);
                                    }
                                }
                            }
                        }
                        None => {}
                    }
                }
                TermData::TraitObject { interface, args } => {
                    self.prime_decl(interface);
                    stack.extend(args);
                }
                TermData::RefinedTrait {
                    base,
                    interface,
                    args,
                } => {
                    self.prime_decl(interface);
                    stack.push(base);
                    stack.extend(args);
                }
                TermData::RefinedCallback { base, .. } => {
                    stack.push(base);
                }
                TermData::NormalForm { head, args, .. } => {
                    self.prime_decl(head);
                    stack.extend(args);
                }
                TermData::Optional(i)
                | TermData::Pointer(i)
                | TermData::Lift(i)
                | TermData::ComptimeFunction(i)
                | TermData::UnsafeFunction(i)
                | TermData::PureFunction(i)
                | TermData::AbiFunction { inner: i, .. } => stack.push(i),
                TermData::Tuple(items) => stack.extend(items),
                TermData::Record(fields) => {
                    for (_, fty) in fields {
                        stack.push(fty);
                    }
                }
                TermData::ErrorResult { errors, result } => {
                    stack.extend(errors);
                    stack.push(result);
                }
                TermData::Computation { effects, result } => {
                    for op in effects {
                        self.prime_decl(op.decl);
                        stack.extend(op.args);
                    }
                    stack.push(result);
                }
                TermData::Closure {
                    environment,
                    signature,
                } => {
                    stack.push(signature);
                    stack.extend(environment);
                }
                TermData::ContextualClosure { context, signature } => {
                    stack.push(signature);
                    stack.push(context);
                }
                TermData::Function { params, result } => {
                    for p in params {
                        stack.push(p.ty);
                    }
                    stack.push(result);
                }
                TermData::ValNominal {
                    ty: nty, fields, ..
                } => {
                    stack.push(nty);
                    stack.extend(fields);
                }
                TermData::ValTuple(items) | TermData::ValListConcat { parts: items, .. } => {
                    stack.extend(items);
                }
                _ => {}
            }
        }
    }

    fn prime_decl(&mut self, decl: DeclId) {
        if self.path_cache.iter().any(|(d, _, _)| *d == decl) {
            return;
        }
        let tid = self.host.tid();
        if is_staged_decl(decl) {
            if let Some(nom) = self.staged.lookup_nominal(decl) {
                let pkg = self.staged.pkg();
                let segs = SmallVec::from_slice(&[nom.name]);
                self.path_cache.push((decl, pkg, segs));
                self.ensure_pkg_meta(pkg, true);
            }
            return;
        }
        if let Ok(meta) = self.host.ensure_decl_meta(decl) {
            let path_str = self
                .host
                .decl_path(decl)
                .unwrap_or_else(|| self.host.pool().sym_str(meta.name).to_string());
            let mut segs: SmallVec<[SymId; 4]> = SmallVec::new();
            for part in path_str.split('.') {
                if !part.is_empty() {
                    segs.push(self.host.pool().intern_sym(tid, part));
                }
            }
            if segs.is_empty() {
                segs.push(meta.name);
            }
            self.path_cache.push((decl, meta.pkg, segs));
            self.ensure_pkg_meta(meta.pkg, false);
        }
    }

    fn ensure_pkg_meta(&mut self, pkg: PackageId, allow_staged_fallback: bool) {
        if self.pkg_meta_cache.iter().any(|(p, _)| *p == pkg) {
            return;
        }
        if let Some((name, version)) = self.host.package_metadata(pkg) {
            self.pkg_meta_cache
                .push((pkg, PackageMetadata { name, version }));
        } else if allow_staged_fallback {
            self.pkg_meta_cache.push((
                pkg,
                PackageMetadata {
                    name: "staged".to_string(),
                    version: "0.0.0".to_string(),
                },
            ));
        }
    }

    fn resolve_newtype_rep(&mut self, decl: DeclId) -> Option<TermId> {
        if is_staged_decl(decl) {
            let nom = self.staged.lookup_nominal(decl)?;
            return nom
                .representation
                .get()
                .or_else(|| nom.fields.first().map(|f| f.ty));
        }
        let hdr = self.host.ensure_nominal_header(decl).ok()?;
        if let Some(rep) = hdr.nf_result_ty.get() {
            return Some(rep);
        }
        decode_nominal_fields(self.host.pool(), hdr.fields)
            .first()
            .map(|f| f.ty)
    }

    fn resolve_nominal_fields(&mut self, decl: DeclId) -> Result<Vec<SynthFieldSpec>, LayoutError> {
        if is_staged_decl(decl) {
            return Ok(self
                .staged
                .lookup_nominal(decl)
                .map(|n| n.fields.clone())
                .unwrap_or_default());
        }
        let hdr = self
            .host
            .ensure_nominal_header(decl)
            .map_err(|_| LayoutError::Unresolved(TermId::NEVER))?;
        Ok(decode_nominal_fields(self.host.pool(), hdr.fields))
    }

    fn resolve_nominal_variants(
        &mut self,
        decl: DeclId,
    ) -> Result<Vec<SynthVariantSpec>, LayoutError> {
        if is_staged_decl(decl) {
            return Ok(self
                .staged
                .lookup_nominal(decl)
                .map(|n| n.variants.clone())
                .unwrap_or_default());
        }
        let hdr = self
            .host
            .ensure_nominal_header(decl)
            .map_err(|_| LayoutError::Unresolved(TermId::NEVER))?;
        Ok(decode_nominal_variants(self.host.pool(), hdr.variants))
    }
}

impl<H: ComptimeHost + ?Sized> LayoutWorld for HostLayoutWorld<'_, H> {
    fn pool(&self) -> &SemanticPool {
        self.host.pool()
    }

    fn target(&self) -> Option<TargetData> {
        Some(self.host.target_data())
    }

    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole> {
        self.host.normal_form_role(head)
    }

    fn has_option_case_impl(&mut self, ty: TermId) -> bool {
        self.host.has_option_case_impl(ty)
    }

    fn is_c_abi_nominal(&mut self, decl: DeclId) -> bool {
        if is_staged_decl(decl) {
            return false;
        }
        self.host
            .checked_decl_flags(decl)
            .is_ok_and(|flags| flags.contains(fcu::DeclFlags::C_ABI))
    }

    fn declaration_alignment(&mut self, decl: DeclId) -> Option<u64> {
        if is_staged_decl(decl) {
            let a = self.staged.lookup_nominal(decl)?.align_override;
            return (a > 0).then_some(u64::from(a));
        }
        let hdr = self.host.ensure_nominal_header(decl).ok()?;
        (hdr.align_override > 0).then_some(u64::from(hdr.align_override))
    }

    fn field_alignment(&mut self, decl: DeclId, index: u32) -> Option<u64> {
        if is_staged_decl(decl) {
            return None;
        }
        let _ = self.host.ensure_nominal_header(decl).ok()?;
        let fcu = self.host.fcu()?;
        fcu.decls.field_alignment(&fcu.pool, decl, index)
    }

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind> {
        if is_staged_decl(decl) {
            let nom = self.staged.lookup_nominal(decl)?;
            return match nom.key.kind {
                crate::synth::SynthDeclKind::Struct => Some(NominalKind::Struct),
                crate::synth::SynthDeclKind::Union => Some(NominalKind::Union),
                crate::synth::SynthDeclKind::Newtype => Some(NominalKind::Newtype),
                crate::synth::SynthDeclKind::Enum => Some(NominalKind::Enum),
                _ => None,
            };
        }
        let hdr = self.host.ensure_nominal_header(decl).ok()?;
        match hdr.kind {
            DeclKind::Struct | DeclKind::SyntheticStruct => Some(NominalKind::Struct),
            DeclKind::Union => Some(NominalKind::Union),
            DeclKind::Enum | DeclKind::SyntheticEnum => Some(NominalKind::Enum),
            DeclKind::Newtype => Some(NominalKind::Newtype),
            _ => None,
        }
    }

    fn nominal_layout(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<NominalLayoutIds>, LayoutError> {
        let TermData::Nominal { decl, args } = self.host.pool().view(ty) else {
            return Ok(None);
        };
        let (kind, packed, is_comptime_only, rep) = if is_staged_decl(decl) {
            let Some(nom) = self.staged.lookup_nominal(decl) else {
                return Ok(None);
            };
            let k = match nom.key.kind {
                crate::synth::SynthDeclKind::Struct => NominalKind::Struct,
                crate::synth::SynthDeclKind::Union => NominalKind::Union,
                crate::synth::SynthDeclKind::Newtype => NominalKind::Newtype,
                crate::synth::SynthDeclKind::Enum => NominalKind::Enum,
                _ => return Ok(None),
            };
            (k, nom.packed_mode, nom.is_comptime_only, nom.representation)
        } else {
            let Ok(hdr) = self.host.ensure_nominal_header(decl) else {
                return Ok(None);
            };
            let k = match hdr.kind {
                DeclKind::Struct | DeclKind::SyntheticStruct => NominalKind::Struct,
                DeclKind::Union => NominalKind::Union,
                DeclKind::Enum | DeclKind::SyntheticEnum => NominalKind::Enum,
                DeclKind::Newtype => NominalKind::Newtype,
                _ => return Ok(None),
            };
            let p = match hdr.packed_mode {
                1 => PackedMode::Byte,
                2 => PackedMode::Bit,
                _ => PackedMode::None,
            };
            (k, p, hdr.is_comptime_only, hdr.nf_result_ty)
        };

        if is_comptime_only {
            return Err(LayoutError::ComptimeOnly(ty));
        }

        // Stored field signatures refer to the nominal's type parameters.
        // Instantiate those signatures without unfolding normal-form heads.
        let instantiate = |host: &H, term| {
            if args.is_empty() {
                term
            } else {
                semantic_pool::subst_term(host.pool(), host.tid(), term, 0, &args)
            }
        };
        match kind {
            NominalKind::Struct => {
                let fields = self.resolve_nominal_fields(decl)?;
                let tys: SmallVec<[TermId; 8]> = fields
                    .into_iter()
                    .map(|f| instantiate(self.host, f.ty))
                    .collect();
                Ok(Some(match packed {
                    PackedMode::None => NominalLayoutIds::Struct(tys),
                    PackedMode::Byte => NominalLayoutIds::PackedStruct(tys),
                    PackedMode::Bit => NominalLayoutIds::BitPackedStruct(tys),
                }))
            }
            NominalKind::Union => {
                let fields = self.resolve_nominal_fields(decl)?;
                let tys: SmallVec<[TermId; 8]> = fields
                    .into_iter()
                    .map(|f| instantiate(self.host, f.ty))
                    .collect();
                Ok(Some(NominalLayoutIds::Union(tys)))
            }
            NominalKind::Newtype => {
                if let Some(r) = rep.get() {
                    return Ok(Some(NominalLayoutIds::Newtype(instantiate(self.host, r))));
                }
                let fields = self.resolve_nominal_fields(decl)?;
                if let Some(first) = fields.first() {
                    Ok(Some(NominalLayoutIds::Newtype(instantiate(
                        self.host, first.ty,
                    ))))
                } else {
                    Ok(Some(NominalLayoutIds::Newtype(TermId::VOID)))
                }
            }
            NominalKind::Enum => {
                if let Some(pe) = self
                    .host
                    .fcu()
                    .and_then(|f| f.pattern_enums.read().get(&decl).cloned())
                {
                    return Ok(Some(NominalLayoutIds::EnumFixedBits {
                        width: pe.bit_width,
                        exhaustive: pe.is_exhaustive(),
                        niche: None,
                    }));
                }
                let variants = self.resolve_nominal_variants(decl)?;
                if variants.iter().all(|v| v.fields.is_empty()) {
                    Ok(Some(NominalLayoutIds::EnumUnit(variants.len())))
                } else {
                    let payloads = variants
                        .into_iter()
                        .map(|v| {
                            v.fields
                                .into_iter()
                                .map(|f| instantiate(self.host, f.ty))
                                .collect()
                        })
                        .collect();
                    Ok(Some(NominalLayoutIds::EnumAggregate(payloads)))
                }
            }
        }
    }

    fn nominal_field_index(
        &mut self,
        ty: TermId,
        field: SymId,
        _fuel: &mut usize,
    ) -> Result<FieldLookup, LayoutError> {
        let TermData::Nominal { decl, .. } = self.host.pool().view(ty) else {
            return Ok(FieldLookup::Unavailable);
        };
        let fields = self.resolve_nominal_fields(decl)?;
        if let Some(idx) = fields.iter().position(|f| f.name == field) {
            Ok(FieldLookup::Index(idx))
        } else {
            Ok(FieldLookup::NotFound)
        }
    }

    fn nominal_implements_drop(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<bool>, LayoutError> {
        let TermData::Nominal { decl, .. } = self.host.pool().view(ty) else {
            return Ok(None);
        };
        if let Some(fcu) = self.host.fcu()
            && let Some(drop_tr) = fcu.protocols.drop_trait
        {
            let hk = fcu::TypeHeadKey::nominal(decl);
            if !fcu.impl_index.lookup_bucket(drop_tr, hk).is_empty() {
                return Ok(Some(true));
            }
        }
        Ok(Some(false))
    }
}

impl<H: ComptimeHost + ?Sized> TypeIdWorld for HostLayoutWorld<'_, H> {
    fn package_metadata(&self, pkg: PackageId) -> Option<&PackageMetadata> {
        self.pkg_meta_cache
            .iter()
            .find(|(p, _)| *p == pkg)
            .map(|(_, m)| m)
    }

    fn declaration_path(&self, decl: DeclId) -> Option<CanonicalPathRef<'_>> {
        self.path_cache
            .iter()
            .find(|(d, _, _)| *d == decl)
            .map(|(_, pkg, segs)| CanonicalPathRef {
                package: *pkg,
                segments: segs.as_slice(),
            })
    }

    fn stable_since_attr(&mut self, decl: DeclId) -> Result<Option<SymId>, TypeIdError> {
        if is_staged_decl(decl) {
            return Ok(None);
        }
        self.host
            .ensure_decl_attrs(decl)
            .map_err(|err| TypeIdError::InvalidStableSince {
                decl: Some(decl),
                detail: format!("cannot evaluate declaration attributes: {err:?}"),
            })?;
        let Some(attr_obj) = self.host.decl_attr_object(decl) else {
            return Ok(None);
        };
        let TermData::ValRecord(entries) = self.host.pool().view(attr_obj) else {
            return Ok(None);
        };
        let found = entries
            .iter()
            .rev()
            .find(|&&(k, _)| self.host.pool().sym_str(k) == "__flurry_stable_since");
        let Some(&(_, val)) = found else {
            return Ok(None);
        };
        match self.host.pool().view(val) {
            TermData::ValString(sym) => {
                let raw = self.host.pool().sym_str(sym);
                if !is_valid_semver(raw) {
                    return Err(TypeIdError::InvalidStableSince {
                        decl: Some(decl),
                        detail: format!(
                            "`__flurry_stable_since` must be valid SemVer, got `{raw}`"
                        ),
                    });
                }
                Ok(Some(sym))
            }
            other => Err(TypeIdError::InvalidStableSince {
                decl: Some(decl),
                detail: format!("`__flurry_stable_since` must be a string, got {other:?}"),
            }),
        }
    }

    fn global_runtime_origin_digest(&mut self, origin: GlobalRuntimeId) -> Option<[u8; 32]> {
        self.host.global_runtime_digest(origin)
    }

    fn concrete_struct_info(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<ConcreteStructInfoIds>, LayoutError> {
        let TermData::Nominal { decl, args } = self.host.pool().view(ty) else {
            return Ok(None);
        };
        let kind = self.nominal_kind(decl);
        match kind {
            Some(NominalKind::Struct | NominalKind::Union) => {
                let packed = if is_staged_decl(decl) {
                    self.staged
                        .lookup_nominal(decl)
                        .map(|n| n.packed_mode)
                        .unwrap_or(PackedMode::None)
                } else {
                    match self.host.ensure_nominal_header(decl).map(|h| h.packed_mode) {
                        Ok(1) => PackedMode::Byte,
                        Ok(2) => PackedMode::Bit,
                        _ => PackedMode::None,
                    }
                };
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                let fields = self.resolve_nominal_fields(decl)?;
                Ok(Some(ConcreteStructInfoIds {
                    packed,
                    fields: fields
                        .into_iter()
                        .map(|f| (f.name, instantiate_term(self.host, f.ty, &arg_vec)))
                        .collect(),
                }))
            }
            Some(NominalKind::Newtype) => {
                // Hash the instantiated underlying representation type as a Merkle child
                // dependency (`docs/type/type_id.md`: newtype keeps its own identity while
                // committing to its underlying type's `type_id`).
                let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
                let rep_ty = self.resolve_newtype_rep(decl).unwrap_or(TermId::VOID);
                let instantiated = instantiate_term(self.host, rep_ty, &arg_vec);
                let rep_name = self.host.pool().intern_sym(self.host.tid(), "0");
                let mut fields = SmallVec::new();
                fields.push((rep_name, instantiated));
                Ok(Some(ConcreteStructInfoIds {
                    packed: PackedMode::None,
                    fields,
                }))
            }
            // Enums must return `None` here so `compute_type_id` dispatches to `concrete_enum_info`.
            Some(NominalKind::Enum) | None => Ok(None),
        }
    }

    fn concrete_enum_info(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<ConcreteEnumInfoIds>, LayoutError> {
        let TermData::Nominal { decl, args } = self.host.pool().view(ty) else {
            return Ok(None);
        };
        if self.nominal_kind(decl) != Some(NominalKind::Enum) {
            return Ok(None);
        }
        let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
        let variants = self.resolve_nominal_variants(decl)?;
        let concrete_variants: Vec<ConcreteVariantInfoIds> = variants
            .iter()
            .map(|v| ConcreteVariantInfoIds {
                name: v.name,
                shape: v.shape,
                fields: v
                    .fields
                    .iter()
                    .map(|f| instantiate_term(self.host, f.ty, &arg_vec))
                    .collect(),
            })
            .collect();

        let encoding = self
            .host
            .fcu()
            .and_then(|f| f.pattern_enums.read().get(&decl).cloned())
            .map(|pe| {
                let mut discriminants = Vec::with_capacity(pe.variants.len() * 3);
                for v in &pe.variants {
                    discriminants.push(v.fixed_value);
                    discriminants.push(v.fixed_mask);
                    discriminants.push(u128::from(v.bit_width));
                }
                EnumEncodingSpec {
                    width: pe.bit_width,
                    exhaustive: pe.is_exhaustive(),
                    discriminants,
                }
            });

        let symbol_encoding = (!is_staged_decl(decl))
            .then(|| self.host.decl_attr_object(decl))
            .flatten()
            .and_then(|attr_obj| {
                let TermData::ValRecord(entries) = self.host.pool().view(attr_obj) else {
                    return None;
                };
                let is_symbol_backed = entries
                    .iter()
                    .rev()
                    .find(|&&(k, _)| self.host.pool().sym_str(k) == "__flurry_enum_base_type")
                    .is_some_and(|&(_, v)| {
                        matches!(
                            self.host.pool().view(v),
                            TermData::Primitive(Primitive::Symbol)
                        )
                    });
                is_symbol_backed.then(|| SymbolEncodingSpec {
                    symbols: variants.iter().map(|v| v.name).collect(),
                })
            });

        Ok(Some(ConcreteEnumInfoIds {
            variants: concrete_variants,
            encoding,
            symbol_encoding,
        }))
    }
}

/// Evaluate any 1-operand reflection query (`0x76 REFLECT_UNARY`).
pub fn eval_reflect_unary<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    op: ReflectUnaryOp,
    operand: TermId,
    result_ty: TermId,
) -> VmResult<TermId> {
    budget.charge(1)?;
    let tid = host.tid();
    match op {
        ReflectUnaryOp::ListLength => {
            let len = list_len_of_term(host.pool(), operand)?;
            Ok(intern_usize_term(host.pool(), tid, len as u64))
        }
        ReflectUnaryOp::TupleLen => {
            let len = match host.pool().view(operand) {
                TermData::Tuple(items) | TermData::ValTuple(items) => items.len(),
                TermData::NormalForm { head, args, .. }
                    if host.normal_form_role(head) == Some(NormalFormRole::Tuple) =>
                {
                    extract_tuple_nf_args(host.pool(), &args).len()
                }
                other => {
                    return Err(VmError::TypeMismatch {
                        expected: "tuple type or value",
                        detail: format!("TupleLen on {other:?}"),
                    });
                }
            };
            Ok(intern_usize_term(host.pool(), tid, len as u64))
        }
        ReflectUnaryOp::TupleElem => {
            // Expects a 2-tuple `(tuple_ty_or_val, index)` or unary tuple head access.
            match host.pool().view(operand) {
                TermData::ValTuple(items) if items.len() == 2 => {
                    let idx = term_to_usize(host.pool(), items[1])?;
                    match host.pool().view(items[0]) {
                        TermData::Tuple(elems) | TermData::ValTuple(elems) => {
                            elems.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                                index: idx as i128,
                                len: elems.len(),
                            })
                        }
                        TermData::NormalForm { head, args, .. }
                            if host.normal_form_role(head) == Some(NormalFormRole::Tuple) =>
                        {
                            let elems = extract_tuple_nf_args(host.pool(), &args);
                            elems.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                                index: idx as i128,
                                len: elems.len(),
                            })
                        }
                        other => Err(VmError::TypeMismatch {
                            expected: "tuple",
                            detail: format!("TupleElem on {other:?}"),
                        }),
                    }
                }
                other => Err(VmError::TypeMismatch {
                    expected: "(tuple, index) pair",
                    detail: format!("TupleElem operand {other:?}"),
                }),
            }
        }
        ReflectUnaryOp::BoundedStackBytes => {
            *target_sensitive = true;
            let target_decl = match host.pool().view(operand) {
                TermData::ValFunction { decl, .. } => decl,
                other => {
                    return Err(VmError::TypeMismatch {
                        expected: "function value",
                        detail: format!("BoundedStackBytes requires function, got {other:?}"),
                    });
                }
            };
            let summary = host.ensure_fn_verify(target_decl)?;
            match summary.stack_bound_kind_enum() {
                StackBoundKind::ExactBounded | StackBoundKind::UpperBounded => {
                    let bytes_val =
                        intern_usize_term(host.pool(), tid, u64::from(summary.stack_bytes));
                    if matches!(host.pool().view(result_ty), TermData::Optional(_)) {
                        Ok(host.pool().intern_term(
                            tid,
                            &TermKey::ValOptional {
                                ty: result_ty,
                                value: Some(bytes_val),
                            },
                        ))
                    } else {
                        Ok(bytes_val)
                    }
                }
                StackBoundKind::Unbounded => {
                    if matches!(host.pool().view(result_ty), TermData::Optional(_)) {
                        Ok(host.pool().intern_term(
                            tid,
                            &TermKey::ValOptional {
                                ty: result_ty,
                                value: None,
                            },
                        ))
                    } else {
                        Err(VmError::InvalidOperation(format!(
                            "function decl {} has unbounded stack usage",
                            target_decl.0
                        )))
                    }
                }
            }
        }
        ReflectUnaryOp::NewtypeRepresentation => {
            let TermData::Nominal { decl, args } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal newtype",
                    detail: format!("NewtypeRepresentation on {:?}", host.pool().view(operand)),
                });
            };
            let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            if is_staged_decl(decl) {
                let nom = staged
                    .lookup_nominal(decl)
                    .ok_or(VmError::UnresolvedDecl(decl))?;
                return nom
                    .representation
                    .get()
                    .map(|r| instantiate_term(host, r, &arg_vec))
                    .ok_or_else(|| VmError::TypeMismatch {
                        expected: "newtype",
                        detail: format!("staged decl {} is not a newtype", decl.0),
                    });
            }
            let hdr = host.ensure_nominal_header(decl)?;
            if let Some(rep) = hdr.nf_result_ty.get() {
                return Ok(instantiate_term(host, rep, &arg_vec));
            }
            let fields = decode_nominal_fields(host.pool(), hdr.fields);
            fields
                .first()
                .map(|f| instantiate_term(host, f.ty, &arg_vec))
                .ok_or_else(|| VmError::TypeMismatch {
                    expected: "newtype with representation",
                    detail: format!("decl {} has no newtype representation", decl.0),
                })
        }
        ReflectUnaryOp::StructFieldTypes => {
            let fields = nominal_or_record_fields(host, staged, operand)?;
            let tys: SmallVec<[TermId; 8]> = fields.into_iter().map(|f| f.ty).collect();
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &tys,
                },
            ))
        }
        ReflectUnaryOp::StructFieldNames => {
            let fields = nominal_or_record_fields(host, staged, operand)?;
            let mut syms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fields.len());
            for f in fields {
                syms.push(host.pool().intern_term(tid, &TermKey::ValSymbol(f.name)));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &syms,
                },
            ))
        }
        ReflectUnaryOp::RecordFieldTypes => {
            let TermData::Record(entries) = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "anonymous record type",
                    detail: format!("RecordFieldTypes on {:?}", host.pool().view(operand)),
                });
            };
            let tys: SmallVec<[TermId; 8]> = entries.into_iter().map(|(_, t)| t).collect();
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &tys,
                },
            ))
        }
        ReflectUnaryOp::RecordFieldNames => {
            let TermData::Record(entries) = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "anonymous record type",
                    detail: format!("RecordFieldNames on {:?}", host.pool().view(operand)),
                });
            };
            let mut syms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(entries.len());
            for (name, _) in entries {
                syms.push(host.pool().intern_term(tid, &TermKey::ValSymbol(name)));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &syms,
                },
            ))
        }
        ReflectUnaryOp::TypeId => {
            *target_sensitive = true;
            let mut fuel = usize::try_from(budget.remaining_steps).unwrap_or(usize::MAX);
            let start_fuel = fuel;
            let mut world = HostLayoutWorld::new(host, staged);
            world.prime_type_id_metadata(operand);
            let res = compute_type_id(&mut world, TypeRef::from_closed(operand), &mut fuel);
            let spent = (start_fuel - fuel) as u64;
            budget.charge(spent)?;
            let id = res.map_err(|e| VmError::TypeIdError(e.to_string()))?;
            let big = BigIntData::from_u128(id.get());
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValIntBig {
                    negative: big.negative,
                    limbs: &big.limbs,
                },
            ))
        }
        ReflectUnaryOp::TypeName => {
            let name = format_type_name(host, staged, operand);
            let sym = host.pool().intern_sym(tid, &name);
            Ok(host.pool().intern_term(tid, &TermKey::ValString(sym)))
        }
        ReflectUnaryOp::EnumName => {
            let TermData::Nominal { decl, .. } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal enum type",
                    detail: format!("EnumName on {:?}", host.pool().view(operand)),
                });
            };
            let name = decl_display_name(host, staged, decl);
            let sym = host.pool().intern_sym(tid, &name);
            Ok(host.pool().intern_term(tid, &TermKey::ValString(sym)))
        }
        ReflectUnaryOp::SymbolName => match host.pool().view(operand) {
            TermData::ValSymbol(s) => Ok(host.pool().intern_term(tid, &TermKey::ValString(s))),
            other => Err(VmError::TypeMismatch {
                expected: "Symbol",
                detail: format!("SymbolName on {other:?}"),
            }),
        },
        ReflectUnaryOp::TypeNotSized => {
            let not_sized = match host.pool().view(operand) {
                TermData::Nominal { decl, .. } => {
                    if is_staged_decl(decl) {
                        staged
                            .lookup_nominal(decl)
                            .map(|n| !n.is_sized)
                            .unwrap_or(false)
                    } else {
                        !host.ensure_nominal_header(decl)?.is_sized
                    }
                }
                TermData::Primitive(p) => p.is_comptime_only(),
                TermData::TraitObject { .. } => true,
                _ => false,
            };
            Ok(if not_sized {
                TermId::VAL_TRUE
            } else {
                TermId::VAL_FALSE
            })
        }
        ReflectUnaryOp::EnumVariantIndex | ReflectUnaryOp::ComptimeEnumVariantIndex => {
            match host.pool().view(operand) {
                TermData::ValNominal {
                    variant: Some(idx), ..
                } => Ok(intern_usize_term(host.pool(), tid, u64::from(idx))),
                other => Err(VmError::TypeMismatch {
                    expected: "enum variant value",
                    detail: format!("EnumVariantIndex on {other:?}"),
                }),
            }
        }
        ReflectUnaryOp::ComptimeEnumVariantFieldValues => match host.pool().view(operand) {
            TermData::ValNominal {
                ty,
                variant: Some(vi),
                fields,
            } => {
                let mut entries: SmallVec<[(SymId, TermId); 8]> =
                    SmallVec::with_capacity(fields.len());
                let field_names_opt: Option<SmallVec<[SymId; 8]>> =
                    if let TermData::Nominal { decl, .. } = host.pool().view(ty)
                        && let Ok(variants) = resolve_enum_variants(host, staged, decl)
                        && let Some(v) = variants.get(vi as usize)
                        && v.shape == VariantShape::Struct
                    {
                        Some(v.fields.iter().map(|f| f.name).collect())
                    } else {
                        None
                    };
                for (fi, fval) in fields.into_iter().enumerate() {
                    let key = field_names_opt
                        .as_ref()
                        .and_then(|ns| ns.get(fi).copied())
                        .unwrap_or(SymId::EMPTY);
                    check_object_write(host.pool().sym_str(key))?;
                    entries.push((key, fval));
                }
                Ok(host.pool().intern_term(tid, &TermKey::ValRecord(&entries)))
            }
            other => Err(VmError::TypeMismatch {
                expected: "enum variant value",
                detail: format!("ComptimeEnumVariantFieldValues on {other:?}"),
            }),
        },
        ReflectUnaryOp::DefinitionAttributes => {
            match host.pool().view(operand) {
                TermData::Nominal { decl, .. }
                | TermData::ValFunction { decl, .. }
                | TermData::NormalForm { head: decl, .. }
                | TermData::TraitObject {
                    interface: decl, ..
                } if !is_staged_decl(decl) => {
                    host.ensure_decl_attrs(decl)?;
                    if let Some(obj) = host.decl_attr_object(decl) {
                        return Ok(obj);
                    }
                }
                _ => {}
            }
            Ok(host.pool().intern_term(tid, &TermKey::ValRecord(&[])))
        }
        ReflectUnaryOp::DeclarationSpan => {
            let (file_path, span) = resolve_decl_span_info(host, operand);
            if matches!(host.pool().view(result_ty), TermData::Nominal { .. }) {
                Ok(make_source_span_term(host, result_ty, &file_path, span))
            } else {
                let a = intern_usize_term(host.pool(), tid, u64::from(span.start));
                let b = intern_usize_term(host.pool(), tid, u64::from(span.end));
                Ok(host.pool().intern_term(tid, &TermKey::ValTuple(&[a, b])))
            }
        }
        ReflectUnaryOp::StructFieldSpans => {
            let TermData::Nominal { decl, .. } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal struct type",
                    detail: format!("StructFieldSpans on {:?}", host.pool().view(operand)),
                });
            };
            if !matches!(
                nominal_kind_of(host, staged, operand),
                Some(NominalKind::Struct | NominalKind::Union)
            ) {
                return Err(VmError::TypeMismatch {
                    expected: "nominal struct or union type",
                    detail: format!("StructFieldSpans on non-struct/union decl {}", decl.0),
                });
            }
            let fields = nominal_or_record_fields(host, staged, operand)?;
            let span_elem_ty = list_elem_type(host.pool(), result_ty);
            let (fallback_file, fallback_span) = resolve_decl_span_info(host, operand);
            let per_member = (!is_staged_decl(decl))
                .then(|| host.member_spans(decl))
                .flatten();
            let mut spans: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fields.len());
            for idx in 0..fields.len() {
                let (file_path, span) = per_member
                    .as_ref()
                    .and_then(|ms| ms.get(idx).copied())
                    .map(|(f, s)| (resolve_span_file_path(host, f, s), s))
                    .unwrap_or_else(|| (fallback_file.clone(), fallback_span));
                spans.push(make_source_span_term(host, span_elem_ty, &file_path, span));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &spans,
                },
            ))
        }
        ReflectUnaryOp::StructFieldAttributes => {
            let TermData::Nominal { decl, .. } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal struct type",
                    detail: format!("StructFieldAttributes on {:?}", host.pool().view(operand)),
                });
            };
            if !matches!(
                nominal_kind_of(host, staged, operand),
                Some(NominalKind::Struct | NominalKind::Union)
            ) {
                return Err(VmError::TypeMismatch {
                    expected: "nominal struct or union type",
                    detail: format!("StructFieldAttributes on non-struct/union decl {}", decl.0),
                });
            }
            let fields = nominal_or_record_fields(host, staged, operand)?;
            if !is_staged_decl(decl) {
                host.ensure_nominal_header(decl)?;
                if let Some(objs) = host.member_attr_objects(decl) {
                    return Ok(host.pool().intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: result_ty,
                            parts: &objs,
                        },
                    ));
                }
            }
            let empty_obj = host.pool().intern_term(tid, &TermKey::ValRecord(&[]));
            let objs: SmallVec<[TermId; 8]> = SmallVec::from_elem(empty_obj, fields.len());
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &objs,
                },
            ))
        }
        ReflectUnaryOp::RecordFieldSpans => {
            let TermData::Record(entries) = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "anonymous record type",
                    detail: format!("RecordFieldSpans on {:?}", host.pool().view(operand)),
                });
            };
            let span_elem_ty = list_elem_type(host.pool(), result_ty);
            let synth =
                make_source_span_term(host, span_elem_ty, "<synthetic>", SourceSpan::new(0, 0));
            let spans: SmallVec<[TermId; 8]> = SmallVec::from_elem(synth, entries.len());
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &spans,
                },
            ))
        }
        ReflectUnaryOp::EnumVariantSpans => {
            let TermData::Nominal { decl, .. } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal enum type",
                    detail: format!("EnumVariantSpans on {:?}", host.pool().view(operand)),
                });
            };
            if nominal_kind_of(host, staged, operand) != Some(NominalKind::Enum) {
                return Err(VmError::TypeMismatch {
                    expected: "nominal enum type",
                    detail: format!("EnumVariantSpans on non-enum decl {}", decl.0),
                });
            }
            let variants = resolve_enum_variants(host, staged, decl)?;
            let span_elem_ty = list_elem_type(host.pool(), result_ty);
            let (fallback_file, fallback_span) = resolve_decl_span_info(host, operand);
            let per_member = (!is_staged_decl(decl))
                .then(|| host.member_spans(decl))
                .flatten();
            let mut spans: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for idx in 0..variants.len() {
                let (file_path, span) = per_member
                    .as_ref()
                    .and_then(|ms| ms.get(idx).copied())
                    .map(|(f, s)| (resolve_span_file_path(host, f, s), s))
                    .unwrap_or_else(|| (fallback_file.clone(), fallback_span));
                spans.push(make_source_span_term(host, span_elem_ty, &file_path, span));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &spans,
                },
            ))
        }
        ReflectUnaryOp::EnumVariantAttributes => {
            let TermData::Nominal { decl, .. } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal enum type",
                    detail: format!("EnumVariantAttributes on {:?}", host.pool().view(operand)),
                });
            };
            if nominal_kind_of(host, staged, operand) != Some(NominalKind::Enum) {
                return Err(VmError::TypeMismatch {
                    expected: "nominal enum type",
                    detail: format!("EnumVariantAttributes on non-enum decl {}", decl.0),
                });
            }
            let variants = resolve_enum_variants(host, staged, decl)?;
            if !is_staged_decl(decl) {
                host.ensure_nominal_header(decl)?;
                if let Some(objs) = host.member_attr_objects(decl) {
                    return Ok(host.pool().intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: result_ty,
                            parts: &objs,
                        },
                    ));
                }
            }
            let empty_obj = host.pool().intern_term(tid, &TermKey::ValRecord(&[]));
            let objs: SmallVec<[TermId; 8]> = SmallVec::from_elem(empty_obj, variants.len());
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &objs,
                },
            ))
        }
        ReflectUnaryOp::EnumVariantFieldSpans => {
            let TermData::Nominal { decl, .. } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal enum type",
                    detail: format!("EnumVariantFieldSpans on {:?}", host.pool().view(operand)),
                });
            };
            if nominal_kind_of(host, staged, operand) != Some(NominalKind::Enum) {
                return Err(VmError::TypeMismatch {
                    expected: "nominal enum type",
                    detail: format!("EnumVariantFieldSpans on non-enum decl {}", decl.0),
                });
            }
            let variants = resolve_enum_variants(host, staged, decl)?;
            let inner_list_ty = list_elem_type(host.pool(), result_ty);
            let span_elem_ty = list_elem_type(host.pool(), inner_list_ty);
            let (fallback_file, fallback_span) = resolve_decl_span_info(host, operand);
            let per_variant = (!is_staged_decl(decl))
                .then(|| host.member_spans(decl))
                .flatten();
            let per_vfields = (!is_staged_decl(decl))
                .then(|| host.enum_variant_field_spans(decl))
                .flatten();
            let mut outer: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for (vi, v) in variants.iter().enumerate() {
                let v_fallback = per_variant
                    .as_ref()
                    .and_then(|ms| ms.get(vi).copied())
                    .map(|(f, s)| (resolve_span_file_path(host, f, s), s))
                    .unwrap_or_else(|| (fallback_file.clone(), fallback_span));
                let mut inner: SmallVec<[TermId; 4]> = SmallVec::with_capacity(v.fields.len());
                for fi in 0..v.fields.len() {
                    let (file_path, span) = per_vfields
                        .as_ref()
                        .and_then(|vfs| vfs.get(vi))
                        .and_then(|fs| fs.get(fi).copied())
                        .map(|(f, s)| (resolve_span_file_path(host, f, s), s))
                        .unwrap_or_else(|| v_fallback.clone());
                    inner.push(make_source_span_term(host, span_elem_ty, &file_path, span));
                }
                outer.push(host.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: inner_list_ty,
                        parts: &inner,
                    },
                ));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &outer,
                },
            ))
        }
        ReflectUnaryOp::ReflectCallable => Ok(eval_reflect_callable(host, operand)),
    }
}

pub(crate) fn eval_nominal_kind<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    expected: NominalKind,
    operand: TermId,
) -> VmResult<TermId> {
    let matched =
        fcu::decl_table::matches_nominal_kind(host.pool().view(operand), expected, |decl| {
            nominal_decl_kind(host, staged, decl)
        })
        .ok_or_else(|| {
            VmError::InvalidOperation(format!(
                "cannot evaluate {expected:?} predicate on a symbolic or unavailable type"
            ))
        })?;
    Ok(if matched {
        TermId::VAL_TRUE
    } else {
        TermId::VAL_FALSE
    })
}

/// Evaluate `0x79 TYPE_KIND` classification queries.
pub fn eval_type_kind<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    kind: TypeKindQuery,
    operand: TermId,
) -> VmResult<TermId> {
    let view = host.pool().view(operand);
    if matches!(
        view,
        TermData::Rigid { .. }
            | TermData::Bound { .. }
            | TermData::Hole { .. }
            | TermData::DomainMarker(_)
            | TermData::ComptimeCall { .. }
            | TermData::AssociatedType { .. }
            | TermData::FieldType { .. }
    ) {
        return Err(VmError::InvalidOperation(format!(
            "cannot evaluate {} predicate on a symbolic type",
            kind.as_str()
        )));
    }
    let matched = match kind {
        TypeKindQuery::Boolean => matches!(view, TermData::Primitive(Primitive::Bool)),
        TypeKindQuery::Char => matches!(view, TermData::Primitive(Primitive::Char)),
        TypeKindQuery::Symbol => matches!(view, TermData::Primitive(Primitive::Symbol)),
        TypeKindQuery::Integer => matches!(
            view,
            TermData::Primitive(
                Primitive::Integer
                    | Primitive::I8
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
                    | Primitive::SizedInt { .. }
                    | Primitive::Usize
            )
        ),
        TypeKindQuery::SignedInteger => matches!(
            view,
            TermData::Primitive(
                Primitive::I8
                    | Primitive::I16
                    | Primitive::I32
                    | Primitive::I64
                    | Primitive::I128
                    | Primitive::SizedInt { signed: true, .. }
                    | Primitive::Isize
            )
        ),
        TypeKindQuery::UnsignedInteger => matches!(
            view,
            TermData::Primitive(
                Primitive::U8
                    | Primitive::U16
                    | Primitive::U32
                    | Primitive::U64
                    | Primitive::U128
                    | Primitive::SizedInt { signed: false, .. }
                    | Primitive::Usize
            )
        ),
        TypeKindQuery::FloatingPoint => matches!(
            view,
            TermData::Primitive(
                Primitive::Float
                    | Primitive::F16
                    | Primitive::Bf16
                    | Primitive::F32
                    | Primitive::F64
            )
        ),
        TypeKindQuery::NominalStruct => {
            return eval_nominal_kind(host, staged, NominalKind::Struct, operand);
        }
        TypeKindQuery::NominalEnum => {
            return eval_nominal_kind(host, staged, NominalKind::Enum, operand);
        }
        TypeKindQuery::NominalNewtype => {
            return eval_nominal_kind(host, staged, NominalKind::Newtype, operand);
        }
        TypeKindQuery::Union => {
            return eval_nominal_kind(host, staged, NominalKind::Union, operand);
        }
        TypeKindQuery::Record => matches!(view, TermData::Record(_)),
        TypeKindQuery::Module => matches!(
            view,
            TermData::Nominal { decl, .. }
                if host.ensure_decl_meta(decl).is_ok_and(|m| m.kind == DeclKind::Module)
        ),
        TypeKindQuery::Tuple => match view {
            TermData::Tuple(_) => true,
            TermData::NormalForm { head, .. } => {
                host.normal_form_role(head) == Some(NormalFormRole::Tuple)
                    || host
                        .fcu()
                        .is_some_and(|f| f.protocols.tuple_nf_decl == Some(head))
            }
            _ => false,
        },
        TypeKindQuery::Pointer => matches!(view, TermData::Pointer(_)),
        TypeKindQuery::Function => matches!(
            view,
            TermData::Function { .. }
                | TermData::ComptimeFunction(_)
                | TermData::UnsafeFunction(_)
                | TermData::PureFunction(_)
                | TermData::AbiFunction { .. }
                | TermData::NormalFormFunction { .. }
        ),
    };
    Ok(if matched {
        TermId::VAL_TRUE
    } else {
        TermId::VAL_FALSE
    })
}

/// Evaluate `0x7A TYPE_QUALIFIED` outer qualification checks.
pub fn eval_type_qualified(
    pool: &SemanticPool,
    qualifier: TypeQualifier,
    operand: TermId,
) -> TermId {
    let matched = match (qualifier, pool.view(operand)) {
        (TypeQualifier::Optional, TermData::Optional(_)) => true,
        (
            TypeQualifier::ErrorResult,
            TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. },
        ) => true,
        (TypeQualifier::Effectful, TermData::Computation { .. }) => true,
        (TypeQualifier::Closure, TermData::Closure { .. } | TermData::ContextualClosure { .. }) => {
            true
        }
        (TypeQualifier::Lifted, TermData::Lift(_)) => true,
        _ => false,
    };
    if matched {
        TermId::VAL_TRUE
    } else {
        TermId::VAL_FALSE
    }
}

/// Evaluate `0x7B TYPE_LAYOUT` queries directly via `semantic_pool::layout`.
///
/// Always marks `*target_sensitive = true` so `MemoizedCall` keys include `target_tag`.
pub fn eval_type_layout<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    query: TypeLayoutQuery,
    operand: TermId,
) -> VmResult<TermId> {
    *target_sensitive = true;
    let tid = host.tid();
    let mut fuel = usize::try_from(budget.remaining_steps).unwrap_or(usize::MAX);
    let start_fuel = fuel;

    let result = match query {
        TypeLayoutQuery::SizeOf => {
            let mut world = HostLayoutWorld::new(host, staged);
            let layout = compute_layout(&mut world, operand, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(intern_usize_term(world.host.pool(), tid, layout.size))
        }
        TypeLayoutQuery::AlignOf => {
            let mut world = HostLayoutWorld::new(host, staged);
            let layout = compute_layout(&mut world, operand, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(intern_usize_term(world.host.pool(), tid, layout.align))
        }
        TypeLayoutQuery::StrideOf => {
            let mut world = HostLayoutWorld::new(host, staged);
            let stride = compute_stride(&mut world, operand, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(intern_usize_term(world.host.pool(), tid, stride))
        }
        TypeLayoutQuery::BitWidthOf => {
            let mut world = HostLayoutWorld::new(host, staged);
            let bits = compute_bit_width(&mut world, operand, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(intern_usize_term(world.host.pool(), tid, bits))
        }
        TypeLayoutQuery::FieldOffset => {
            let (ty, field_sym) = match host.pool().view(operand) {
                TermData::ValTuple(items) if items.len() == 2 => {
                    let sym = match host.pool().view(items[1]) {
                        TermData::ValSymbol(s) | TermData::ValString(s) => s,
                        other => {
                            return Err(VmError::TypeMismatch {
                                expected: "Symbol field name",
                                detail: format!("FieldOffset field {other:?}"),
                            });
                        }
                    };
                    (items[0], sym)
                }
                other => {
                    return Err(VmError::TypeMismatch {
                        expected: "(Type, Symbol) tuple",
                        detail: format!("FieldOffset operand {other:?}"),
                    });
                }
            };
            let mut world = HostLayoutWorld::new(host, staged);
            let off = compute_field_offset(&mut world, ty, field_sym, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(intern_usize_term(world.host.pool(), tid, off))
        }
        TypeLayoutQuery::VariantTagOffset => {
            let mut world = HostLayoutWorld::new(host, staged);
            let _layout = compute_layout(&mut world, operand, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            let has_separate_tag = match world.host.pool().view(operand) {
                TermData::Nominal { decl, .. }
                    if world.nominal_kind(decl) == Some(NominalKind::Enum) =>
                {
                    let is_pattern_enum = world
                        .host
                        .fcu()
                        .is_some_and(|f| f.pattern_enums.read().contains_key(&decl));
                    if is_pattern_enum {
                        false
                    } else {
                        world
                            .resolve_nominal_variants(decl)
                            .is_ok_and(|vs| vs.len() > 1)
                    }
                }
                _ => false,
            };
            let opt_val = has_separate_tag.then(|| intern_usize_term(world.host.pool(), tid, 0));
            Ok(world.host.pool().intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: TermId::TY_OPT_USIZE,
                    value: opt_val,
                },
            ))
        }
        TypeLayoutQuery::HasNiche => {
            let mut world = HostLayoutWorld::new(host, staged);
            let has = compute_has_niche(&mut world, operand, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(if has {
                TermId::VAL_TRUE
            } else {
                TermId::VAL_FALSE
            })
        }
        TypeLayoutQuery::NeedsDrop => {
            let mut world = HostLayoutWorld::new(host, staged);
            let needs = compute_needs_drop(&mut world, operand, &mut fuel)
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(if needs {
                TermId::VAL_TRUE
            } else {
                TermId::VAL_FALSE
            })
        }
    };

    let spent = (start_fuel - fuel) as u64;
    budget.charge(spent)?;
    result
}

/// Evaluate `0x78 ENUM_STRUCTURE` queries directly from `Fcu` / `StagedSynthDefs`.
pub fn eval_enum_structure<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    subject: TermId,
    query: EnumStructureQuery,
    result_ty: TermId,
) -> VmResult<TermId> {
    let TermData::Nominal { decl, args } = host.pool().view(subject) else {
        return Err(VmError::TypeMismatch {
            expected: "nominal enum type",
            detail: format!("EnumStructure on {:?}", host.pool().view(subject)),
        });
    };
    let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
    let variants = resolve_enum_variants(host, staged, decl)?;
    let tid = host.tid();

    match query {
        EnumStructureQuery::VariantPaths | EnumStructureQuery::GroupPaths => {
            let inner_list_ty = list_elem_type(host.pool(), result_ty);
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                let sym_t = host.pool().intern_term(tid, &TermKey::ValSymbol(v.name));
                // Each variant path is a `meta.List<Symbol>` (e.g. `[.SetId]`), so
                // `enum_variant_paths` returns `meta.List<meta.List<Symbol>>`.
                let path_list = host.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: inner_list_ty,
                        parts: &[sym_t],
                    },
                );
                out.push(path_list);
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
        EnumStructureQuery::Shapes => {
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                let s = match v.shape {
                    VariantShape::Unit => host.pool().intern_sym(tid, "unit"),
                    VariantShape::Tuple => host.pool().intern_sym(tid, "tuple"),
                    VariantShape::Struct => host.pool().intern_sym(tid, "struct"),
                };
                out.push(host.pool().intern_term(tid, &TermKey::ValSymbol(s)));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
        EnumStructureQuery::FieldNames => {
            let inner_list_ty = list_elem_type(host.pool(), result_ty);
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                let mut names: SmallVec<[TermId; 4]> = SmallVec::with_capacity(v.fields.len());
                for f in &v.fields {
                    names.push(host.pool().intern_term(tid, &TermKey::ValSymbol(f.name)));
                }
                out.push(host.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: inner_list_ty,
                        parts: &names,
                    },
                ));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
        EnumStructureQuery::FieldTypes => {
            let inner_list_ty = list_elem_type(host.pool(), result_ty);
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                let tys: SmallVec<[TermId; 4]> = v
                    .fields
                    .iter()
                    .map(|f| instantiate_term(host, f.ty, &arg_vec))
                    .collect();
                out.push(host.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: inner_list_ty,
                        parts: &tys,
                    },
                ));
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
        EnumStructureQuery::SymbolValues => {
            let sym_codes = (!is_staged_decl(decl))
                .then(|| {
                    let _ = host.ensure_nominal_header(decl);
                    host.fcu()
                        .and_then(|f| f.symbol_enums.read().get(&decl).cloned())
                })
                .flatten();
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            if let Some(codes) = sym_codes {
                for sym in codes {
                    out.push(host.pool().intern_term(tid, &TermKey::ValSymbol(sym)));
                }
            } else {
                for v in &variants {
                    out.push(host.pool().intern_term(tid, &TermKey::ValSymbol(v.name)));
                }
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
        EnumStructureQuery::BitWidth => {
            let bits = (!is_staged_decl(decl))
                .then(|| {
                    let _ = host.ensure_nominal_header(decl);
                    host.fcu()
                        .and_then(|f| f.pattern_enums.read().get(&decl).map(|pe| pe.bit_width))
                })
                .flatten();
            let bits = match bits {
                Some(bw) => bw,
                None => semantic_pool::unit_enum_tag_bits(variants.len())
                    .map_err(|e| VmError::LayoutError(e.to_string()))?,
            };
            Ok(intern_usize_term(host.pool(), tid, u64::from(bits)))
        }
        EnumStructureQuery::BitBaseType => {
            let mut explicit_base: Option<TermId> = None;
            if is_staged_decl(decl) {
                if let Some(sn) = staged.lookup_nominal(decl) {
                    explicit_base = sn.representation.get();
                }
            } else {
                let _ = host.ensure_nominal_header(decl);
                if let Some(obj) = host.decl_attr_object(decl) {
                    if let TermData::ValRecord(entries) = host.pool().view(obj) {
                        for (k, v) in entries {
                            if matches!(
                                host.pool().sym_str(k),
                                "__flurry_enum_base_type" | "__flurry_base_type"
                            ) && v != TermId::ANY_TYPE
                            {
                                explicit_base = Some(v);
                            }
                        }
                    }
                }
            }
            if matches!(host.pool().view(result_ty), TermData::Optional(_)) {
                Ok(host.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: result_ty,
                        value: explicit_base,
                    },
                ))
            } else if let Some(bt) = explicit_base {
                Ok(bt)
            } else {
                let bits = semantic_pool::unit_enum_tag_bits(variants.len())
                    .map_err(|e| VmError::LayoutError(e.to_string()))?
                    .max(1);
                Ok(host
                    .pool()
                    .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(bits))))
            }
        }
        EnumStructureQuery::BitMasks => {
            let pe_opt = (!is_staged_decl(decl))
                .then(|| {
                    let _ = host.ensure_nominal_header(decl);
                    host.fcu()
                        .and_then(|f| f.pattern_enums.read().get(&decl).cloned())
                })
                .flatten();
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            if let Some(pe) = pe_opt {
                for v in &pe.variants {
                    let big = BigIntData::from_u128(v.fixed_mask);
                    out.push(host.pool().intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative: big.negative,
                            limbs: &big.limbs,
                        },
                    ));
                }
            } else {
                for (i, _) in variants.iter().enumerate() {
                    out.push(intern_usize_term(host.pool(), tid, i as u64));
                }
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
        EnumStructureQuery::BitValues => {
            let pe_opt = (!is_staged_decl(decl))
                .then(|| {
                    let _ = host.ensure_nominal_header(decl);
                    host.fcu()
                        .and_then(|f| f.pattern_enums.read().get(&decl).cloned())
                })
                .flatten();
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            if let Some(pe) = pe_opt {
                for v in &pe.variants {
                    let big = BigIntData::from_u128(v.fixed_value);
                    out.push(host.pool().intern_term(
                        tid,
                        &TermKey::ValIntBig {
                            negative: big.negative,
                            limbs: &big.limbs,
                        },
                    ));
                }
            } else {
                for (i, _) in variants.iter().enumerate() {
                    out.push(intern_usize_term(host.pool(), tid, i as u64));
                }
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
        EnumStructureQuery::BitOffsets => {
            let inner_list_ty = list_elem_type(host.pool(), result_ty);
            let pe_opt = (!is_staged_decl(decl))
                .then(|| {
                    let _ = host.ensure_nominal_header(decl);
                    host.fcu()
                        .and_then(|f| f.pattern_enums.read().get(&decl).cloned())
                })
                .flatten();
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            if let Some(pe) = pe_opt {
                for v in &pe.variants {
                    let mut inner: SmallVec<[TermId; 4]> = SmallVec::with_capacity(v.fields.len());
                    for f in &v.fields {
                        inner.push(intern_usize_term(host.pool(), tid, u64::from(f.bit_start)));
                    }
                    out.push(host.pool().intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: inner_list_ty,
                            parts: &inner,
                        },
                    ));
                }
            } else {
                for _ in &variants {
                    out.push(host.pool().intern_term(
                        tid,
                        &TermKey::ValListConcat {
                            ty: inner_list_ty,
                            parts: &[],
                        },
                    ));
                }
            }
            Ok(host.pool().intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: result_ty,
                    parts: &out,
                },
            ))
        }
    }
}

/// Evaluate `0x77 IMPLICIT_QUERY` (automatically disables pure memoization for the call).
pub fn eval_implicit_query<H: ComptimeHost + ?Sized>(
    host: &mut H,
    site: Option<ImplicitCallSite>,
    kind: ImplicitQueryKind,
) -> VmResult<TermId> {
    let site = site.ok_or_else(|| {
        VmError::InvalidOperation(
            "implicit call-site query without active call-site metadata".into(),
        )
    })?;
    let tid = host.tid();
    match kind {
        ImplicitQueryKind::Caller => Ok(host.pool().intern_term(
            tid,
            &TermKey::ValFunction {
                decl: site.caller,
                args: &[],
            },
        )),
        ImplicitQueryKind::Module => Ok(intern_usize_term(
            host.pool(),
            tid,
            u64::from(site.module.0),
        )),
        ImplicitQueryKind::Package => Ok(intern_usize_term(
            host.pool(),
            tid,
            u64::from(site.package.0),
        )),
        ImplicitQueryKind::File => Ok(intern_usize_term(host.pool(), tid, u64::from(site.file.0))),
        ImplicitQueryKind::Line => Ok(intern_usize_term(host.pool(), tid, u64::from(site.line))),
        ImplicitQueryKind::SourceSpan => {
            let a = intern_usize_term(host.pool(), tid, u64::from(site.span.start));
            let b = intern_usize_term(host.pool(), tid, u64::from(site.span.end));
            Ok(host.pool().intern_term(tid, &TermKey::ValTuple(&[a, b])))
        }
    }
}

/// Evaluate `0x82 TYPE_HAS_FIELD`.
pub fn eval_type_has_field<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    subject: TermId,
    field: TermId,
) -> VmResult<TermId> {
    let sym = extract_sym(host.pool(), field)?;
    let fields = nominal_or_record_fields(host, staged, subject)?;
    let found = fields.iter().any(|f| f.name == sym);
    Ok(if found {
        TermId::VAL_TRUE
    } else {
        TermId::VAL_FALSE
    })
}

/// Compute per-field byte offsets (`List<?usize>`) for a struct or anonymous record.
/// Returns `null` for every field of a `^attrs.packed.bit` struct; otherwise returns
/// `Some(offset)` via `compute_field_offset`.
pub fn eval_struct_field_byte_offsets<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    budget: &mut VmBudget,
    subject: TermId,
    result_ty: TermId,
) -> VmResult<TermId> {
    let tid = host.tid();
    let fields = nominal_or_record_fields(host, staged, subject)?;
    let opt_usize_ty = {
        let elem = list_elem_type(host.pool(), result_ty);
        if matches!(host.pool().view(elem), TermData::Optional(_)) {
            elem
        } else {
            host.pool()
                .intern_term(tid, &TermKey::Optional(TermId::USIZE))
        }
    };
    let is_bit_packed = if let TermData::Nominal { decl, .. } = host.pool().view(subject) {
        if let Some(sn) = staged.lookup_nominal(decl) {
            sn.packed_mode == PackedMode::Bit
        } else if let Ok(hdr) = host.ensure_nominal_header(decl) {
            hdr.packed_mode == PackedMode::Bit as u8
        } else {
            false
        }
    } else {
        false
    };
    let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(fields.len());
    if is_bit_packed {
        let none_term = host.pool().intern_term(
            tid,
            &TermKey::ValOptional {
                ty: opt_usize_ty,
                value: None,
            },
        );
        for _ in &fields {
            out.push(none_term);
        }
    } else {
        let mut fuel = usize::try_from(budget.remaining_steps).unwrap_or(usize::MAX);
        let start_fuel = fuel;
        let mut world = HostLayoutWorld::new(host, staged);
        for f in &fields {
            let off_opt = compute_field_offset(&mut world, subject, f.name, &mut fuel).ok();
            let val_opt = off_opt.map(|off| intern_usize_term(world.host.pool(), tid, off));
            let opt_term = world.host.pool().intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: opt_usize_ty,
                    value: val_opt,
                },
            );
            out.push(opt_term);
        }
        let spent = (start_fuel - fuel) as u64;
        budget.charge(spent)?;
    }
    Ok(host.pool().intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: result_ty,
            parts: &out,
        },
    ))
}

/// Evaluate `0x83 TYPE_FIELD_TYPE` and `0x84 STRUCT_FIELD_TYPE`.
pub fn eval_field_type<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    subject: TermId,
    field: TermId,
) -> VmResult<TermId> {
    let sym = extract_sym(host.pool(), field)?;
    let fields = nominal_or_record_fields(host, staged, subject)?;
    fields
        .into_iter()
        .find(|f| f.name == sym)
        .map(|f| f.ty)
        .ok_or(VmError::UnknownField(sym))
}

/// Evaluate `0x89 VARIANT_FIELD_TYPE`.
pub fn eval_variant_field_type<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    subject: TermId,
    variant: TermId,
    field: TermId,
) -> VmResult<TermId> {
    let TermData::Nominal { decl, args } = host.pool().view(subject) else {
        return Err(VmError::TypeMismatch {
            expected: "nominal enum type",
            detail: format!("VariantFieldType on {:?}", host.pool().view(subject)),
        });
    };
    let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
    let variants = resolve_enum_variants(host, staged, decl)?;
    let var_sym = extract_sym(host.pool(), variant)?;
    let v = variants
        .iter()
        .find(|v| v.name == var_sym)
        .ok_or(VmError::UnknownField(var_sym))?;
    if let Ok(idx) = term_to_usize(host.pool(), field) {
        return v
            .fields
            .get(idx)
            .map(|f| instantiate_term(host, f.ty, &arg_vec))
            .ok_or(VmError::FieldOutOfBounds {
                index: idx as u32,
                len: v.fields.len(),
            });
    }
    let field_sym = extract_sym(host.pool(), field)?;
    v.fields
        .iter()
        .find(|f| f.name == field_sym)
        .map(|f| instantiate_term(host, f.ty, &arg_vec))
        .ok_or(VmError::UnknownField(field_sym))
}

/// The registry is shared by the official-entry primitive and attachment checking.
/// IDs start at one as in Neo. Append new keys without renumbering the old IDs.
/// Exclusive declaration identities are never Object entries.
pub const OFFICIAL_ATTRIBUTE_KEYS: &[&str] = &[
    "__flurry_abi",
    "__flurry_align",
    "__flurry_codegen_max_frame",
    "__flurry_cold",
    "__flurry_deprecated",
    "__flurry_deprecated_reason",
    "__flurry_deprecated_since",
    "__flurry_derivation_default",
    "__flurry_direct_passing",
    "__flurry_effect_strategy",
    "__flurry_enum_base_type",
    "__flurry_enum_discrete_tag",
    "__flurry_enum_dst",
    "__flurry_enum_width",
    "__flurry_experimental",
    "__flurry_inline_always",
    "__flurry_inline_never",
    "__flurry_intrinsic_enum",
    "__flurry_macro_grammar",
    "__flurry_macro_kind",
    "__flurry_macro_variadic",
    "__flurry_metadata",
    "__flurry_naked",
    "__flurry_packed_mode",
    "__flurry_pattern_stable",
    "__flurry_pipeline",
    "__flurry_pipeline_align_section",
    "__flurry_pipeline_hydrate_group",
    "__flurry_pipeline_joint_ra_sched",
    "__flurry_pipeline_multiversion",
    "__flurry_pipeline_profile",
    "__flurry_pipeline_projection",
    "__flurry_pipeline_schedule",
    "__flurry_pipeline_section",
    "__flurry_pipeline_with_pass",
    "__flurry_pipeline_with_rules",
    "__flurry_purity",
    "__flurry_quote_fn_template_allow_non_exhaustive_instance",
    "__flurry_quote_fn_template_for_match_arms",
    "__flurry_stable",
    "__flurry_stable_since",
    "__flurry_target_feature",
    "__flurry_value_receiver",
    "__flurry_volatile",
];

pub fn check_object_write(key: &str) -> VmResult<()> {
    if key.starts_with("__flurry_") {
        return Err(VmError::InvalidOperation(format!(
            "reserved attribute key `{key}` cannot be written directly, use an attrs constructor"
        )));
    }
    Ok(())
}

/// Extract ordered `(key, entry_type, value)` triples from a `ValTypedRecord` or legacy
/// untyped `ValRecord`. The second return value is `true` iff the record carried exact
/// stored entry types (`RawTag::VAL_TYPED_RECORD`).
pub fn extract_object_entries(
    pool: &SemanticPool,
    tid: ThreadId,
    rec_term: TermId,
) -> (Option<Vec<(SymId, TermId, TermId)>>, bool) {
    if let Some(typed) = pool.view_typed_record(rec_term) {
        return (Some(typed.into_iter().collect()), true);
    }
    if let TermData::ValRecord(entries) = pool.view(rec_term) {
        let out = entries
            .into_iter()
            .map(|(k, v)| (k, infer_value_type_basic(pool, tid, v), v))
            .collect();
        return (Some(out), false);
    }
    (None, false)
}

/// Evaluate `0x7D OBJECT_QUERY` on ordered heterogeneous `Object` values (encoded as `ValTypedRecord`
/// or `ValRecord`, where `SymId::EMPTY` marks positional entries).
pub fn eval_object_query(
    pool: &SemanticPool,
    tid: ThreadId,
    subject: TermId,
    query: ObjectQueryKind,
) -> VmResult<TermId> {
    let (obj_term, extra_arg) = match pool.view(subject) {
        TermData::ValRecord(_) => (subject, None),
        TermData::ValTuple(items) if items.len() == 2 => (items[0], Some(items[1])),
        other => {
            return Err(VmError::TypeMismatch {
                expected: "Object or (Object, arg)",
                detail: format!("ObjectQuery on {other:?}"),
            });
        }
    };
    let (Some(entries), _) = extract_object_entries(pool, tid, obj_term) else {
        return Err(VmError::TypeMismatch {
            expected: "Object",
            detail: format!("ObjectQuery subject {:?}", pool.view(obj_term)),
        });
    };

    match query {
        ObjectQueryKind::Length => Ok(intern_usize_term(pool, tid, entries.len() as u64)),
        ObjectQueryKind::Key => {
            let idx = term_to_usize(
                pool,
                extra_arg.ok_or(VmError::InvalidOperation("missing index".into()))?,
            )?;
            let (name, _, _) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                index: idx as i128,
                len: entries.len(),
            })?;
            let opt_val = if name == SymId::EMPTY {
                None
            } else {
                Some(pool.intern_term(tid, &TermKey::ValSymbol(name)))
            };
            let opt_ty = pool.intern_term(tid, &TermKey::Optional(TermId::SYMBOL));
            Ok(pool.intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: opt_ty,
                    value: opt_val,
                },
            ))
        }
        ObjectQueryKind::EntryType => {
            let idx = term_to_usize(
                pool,
                extra_arg.ok_or(VmError::InvalidOperation("missing index".into()))?,
            )?;
            let (_, ety, _) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                index: idx as i128,
                len: entries.len(),
            })?;
            Ok(ety)
        }
        ObjectQueryKind::Value => {
            let idx = term_to_usize(
                pool,
                extra_arg.ok_or(VmError::InvalidOperation("missing index".into()))?,
            )?;
            entries
                .get(idx)
                .map(|&(_, _, v)| v)
                .ok_or(VmError::IndexOutOfBounds {
                    index: idx as i128,
                    len: entries.len(),
                })
        }
        ObjectQueryKind::NamedValue => {
            let key = extract_sym(
                pool,
                extra_arg.ok_or(VmError::InvalidOperation("missing key".into()))?,
            )?;
            // Last-write-wins matching attribute merge precedence.
            entries
                .iter()
                .rev()
                .find(|&&(k, _, _)| k == key)
                .map(|&(_, _, v)| v)
                .ok_or(VmError::UnknownField(key))
        }
    }
}

/// Evaluate `0x7C OBJECT_EDIT` functional updates on ordered `Object` values.
pub fn eval_object_edit(
    pool: &SemanticPool,
    tid: ThreadId,
    subject: TermId,
    op: ObjectEditKind,
) -> VmResult<TermId> {
    let TermData::ValTuple(args) = pool.view(subject) else {
        return Err(VmError::TypeMismatch {
            expected: "ObjectEdit argument tuple",
            detail: format!("ObjectEdit on {:?}", pool.view(subject)),
        });
    };
    let Some(&obj_term) = args.first() else {
        return Err(VmError::InvalidOperation(
            "empty ObjectEdit arguments".into(),
        ));
    };
    let (Some(mut entries), _) = extract_object_entries(pool, tid, obj_term) else {
        return Err(VmError::TypeMismatch {
            expected: "Object",
            detail: format!("ObjectEdit subject {:?}", pool.view(obj_term)),
        });
    };

    match op {
        ObjectEditKind::Slice => {
            if args.len() != 3 {
                return Err(VmError::InvalidOperation(
                    "ObjectEdit::Slice expects (obj, start, end)".into(),
                ));
            }
            let start = term_to_usize(pool, args[1])?;
            let end = term_to_usize(pool, args[2])?;
            if start > end || end > entries.len() {
                return Err(VmError::IndexOutOfBounds {
                    index: end as i128,
                    len: entries.len(),
                });
            }
            Ok(pool.intern_term(tid, &TermKey::ValTypedRecord(&entries[start..end])))
        }
        ObjectEditKind::Concat => {
            if args.len() != 2 {
                return Err(VmError::InvalidOperation(
                    "ObjectEdit::Concat expects (obj1, obj2)".into(),
                ));
            }
            let (Some(rhs), _) = extract_object_entries(pool, tid, args[1]) else {
                return Err(VmError::TypeMismatch {
                    expected: "Object",
                    detail: "ObjectEdit::Concat rhs must be Object".into(),
                });
            };
            entries.extend(rhs);
            Ok(pool.intern_term(tid, &TermKey::ValTypedRecord(&entries)))
        }
        ObjectEditKind::Append => {
            if args.len() == 2 {
                let ety = infer_value_type_basic(pool, tid, args[1]);
                entries.push((SymId::EMPTY, ety, args[1]));
            } else if args.len() == 3 {
                let key = match pool.view(args[1]) {
                    TermData::ValOptional { value: None, .. } => SymId::EMPTY,
                    TermData::ValOptional { value: Some(v), .. } => extract_sym(pool, v)?,
                    _ => extract_sym(pool, args[1])?,
                };
                check_object_write(pool.sym_str(key))?;
                let ety = infer_value_type_basic(pool, tid, args[2]);
                entries.push((key, ety, args[2]));
            } else {
                return Err(VmError::InvalidOperation(
                    "ObjectEdit::Append arity mismatch".into(),
                ));
            }
            Ok(pool.intern_term(tid, &TermKey::ValTypedRecord(&entries)))
        }
        ObjectEditKind::Replace => {
            if args.len() != 3 {
                return Err(VmError::InvalidOperation(
                    "ObjectEdit::Replace expects (obj, idx, val)".into(),
                ));
            }
            let idx = term_to_usize(pool, args[1])?;
            if idx >= entries.len() {
                return Err(VmError::IndexOutOfBounds {
                    index: idx as i128,
                    len: entries.len(),
                });
            }
            check_object_write(pool.sym_str(entries[idx].0))?;
            entries[idx].1 = infer_value_type_basic(pool, tid, args[2]);
            entries[idx].2 = args[2];
            Ok(pool.intern_term(tid, &TermKey::ValTypedRecord(&entries)))
        }
        ObjectEditKind::Remove => {
            if args.len() != 2 {
                return Err(VmError::InvalidOperation(
                    "ObjectEdit::Remove expects (obj, idx)".into(),
                ));
            }
            let idx = term_to_usize(pool, args[1])?;
            if idx >= entries.len() {
                return Err(VmError::IndexOutOfBounds {
                    index: idx as i128,
                    len: entries.len(),
                });
            }
            entries.remove(idx);
            Ok(pool.intern_term(tid, &TermKey::ValTypedRecord(&entries)))
        }
    }
}

/// Evaluate `0x7E TEXT_QUERY` UTF-8 string & symbol byte observations.
pub fn eval_text_query(
    pool: &SemanticPool,
    tid: ThreadId,
    subject: TermId,
    query: TextQueryKind,
) -> VmResult<TermId> {
    match query {
        TextQueryKind::ByteLength => {
            let TermData::ValString(s) = pool.view(subject) else {
                return Err(VmError::TypeMismatch {
                    expected: "str",
                    detail: format!("TextQuery::ByteLength on {:?}", pool.view(subject)),
                });
            };
            Ok(intern_usize_term(pool, tid, pool.sym_str(s).len() as u64))
        }
        TextQueryKind::SymbolByteLength => {
            let TermData::ValSymbol(s) = pool.view(subject) else {
                return Err(VmError::TypeMismatch {
                    expected: "Symbol",
                    detail: format!("TextQuery::SymbolByteLength on {:?}", pool.view(subject)),
                });
            };
            Ok(intern_usize_term(pool, tid, pool.sym_str(s).len() as u64))
        }
        TextQueryKind::Byte | TextQueryKind::SymbolByte => {
            let TermData::ValTuple(items) = pool.view(subject) else {
                return Err(VmError::TypeMismatch {
                    expected: "(str/Symbol, index)",
                    detail: "TextQuery::Byte expects 2-tuple".into(),
                });
            };
            if items.len() != 2 {
                return Err(VmError::InvalidOperation(
                    "TextQuery::Byte expects 2 items".into(),
                ));
            }
            let s = match (query, pool.view(items[0])) {
                (TextQueryKind::Byte, TermData::ValString(s)) => s,
                (TextQueryKind::SymbolByte, TermData::ValSymbol(s)) => s,
                (_, other) => {
                    return Err(VmError::TypeMismatch {
                        expected: "str/Symbol",
                        detail: format!("TextQuery::Byte subject {other:?}"),
                    });
                }
            };
            let idx = term_to_usize(pool, items[1])?;
            let bytes = pool.sym_str(s).as_bytes();
            let b = *bytes.get(idx).ok_or(VmError::IndexOutOfBounds {
                index: idx as i128,
                len: bytes.len(),
            })?;
            Ok(pool.intern_term(tid, &TermKey::ValIntI32(i32::from(b))))
        }
        TextQueryKind::Slice => {
            let TermData::ValTuple(items) = pool.view(subject) else {
                return Err(VmError::TypeMismatch {
                    expected: "(str, start, end)",
                    detail: "TextQuery::Slice expects 3-tuple".into(),
                });
            };
            if items.len() != 3 {
                return Err(VmError::InvalidOperation(
                    "TextQuery::Slice expects 3 items".into(),
                ));
            }
            let TermData::ValString(s) = pool.view(items[0]) else {
                return Err(VmError::TypeMismatch {
                    expected: "str",
                    detail: "TextQuery::Slice subject must be str".into(),
                });
            };
            let start = term_to_usize(pool, items[1])?;
            let end = term_to_usize(pool, items[2])?;
            let text = pool.sym_str(s);
            let sub = text.get(start..end).ok_or(VmError::IndexOutOfBounds {
                index: end as i128,
                len: text.len(),
            })?;
            let sym = pool.intern_sym(tid, sub);
            Ok(pool.intern_term(tid, &TermKey::ValString(sym)))
        }
        TextQueryKind::Concat => {
            let TermData::ValTuple(items) = pool.view(subject) else {
                return Err(VmError::TypeMismatch {
                    expected: "(str, str)",
                    detail: "TextQuery::Concat expects 2-tuple".into(),
                });
            };
            let mut buf = String::new();
            for item in items {
                match pool.view(item) {
                    TermData::ValString(s) => buf.push_str(pool.sym_str(s)),
                    other => {
                        return Err(VmError::TypeMismatch {
                            expected: "str",
                            detail: format!("TextQuery::Concat item {other:?}"),
                        });
                    }
                }
            }
            let sym = pool.intern_sym(tid, &buf);
            Ok(pool.intern_term(tid, &TermKey::ValString(sym)))
        }
        TextQueryKind::FromChar => match pool.view(subject) {
            TermData::ValChar(ch) => {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                let sym = pool.intern_sym(tid, s);
                Ok(pool.intern_term(tid, &TermKey::ValString(sym)))
            }
            other => Err(VmError::TypeMismatch {
                expected: "char",
                detail: format!("TextQuery::FromChar on {other:?}"),
            }),
        },
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────────

#[inline]
fn instantiate_term<H: ComptimeHost + ?Sized>(host: &H, term: TermId, args: &[TermId]) -> TermId {
    if args.is_empty() {
        term
    } else {
        semantic_pool::subst_term(host.pool(), host.tid(), term, 0, args)
    }
}

/// Validate strict SemVer 2.0.0 syntax (`MAJOR.MINOR.PATCH[-prerelease][+build]`).
pub fn is_valid_semver(raw: &str) -> bool {
    if raw.is_empty() || !raw.is_ascii() {
        return false;
    }
    let (before_build, build) = match raw.split_once('+') {
        Some((a, b)) => (a, Some(b)),
        None => (raw, None),
    };
    if let Some(b) = build {
        if b.is_empty()
            || !b.split('.').all(|id| {
                !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
        {
            return false;
        }
    }
    let (core, pre) = match before_build.split_once('-') {
        Some((a, p)) => (a, Some(p)),
        None => (before_build, None),
    };
    if let Some(p) = pre {
        if p.is_empty() {
            return false;
        }
        for id in p.split('.') {
            if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                return false;
            }
            if id.bytes().all(|c| c.is_ascii_digit()) && id.len() > 1 && id.starts_with('0') {
                return false;
            }
        }
    }
    let mut nums = core.split('.');
    for _ in 0..3 {
        let Some(part) = nums.next() else {
            return false;
        };
        if part.is_empty()
            || !part.bytes().all(|c| c.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return false;
        }
    }
    nums.next().is_none()
}

fn list_elem_type(pool: &SemanticPool, list_ty: TermId) -> TermId {
    match pool.view(list_ty) {
        TermData::NormalForm { args, .. } | TermData::Nominal { args, .. } => {
            args.into_iter().next().unwrap_or(TermId::ANY_TYPE)
        }
        _ => TermId::ANY_TYPE,
    }
}

pub(crate) fn resolve_span_file_path<H: ComptimeHost + ?Sized>(
    host: &H,
    file: FileId,
    span: SourceSpan,
) -> String {
    if let Some(p) = host.source_file_path(file) {
        return p;
    }
    if let Some(fcu) = host.fcu()
        && let Some((p, _)) = fcu.cold_meta.lookup_file_and_line(span.start)
    {
        return p;
    }
    format!("file#{}", file.0)
}

pub(crate) fn resolve_decl_span_info<H: ComptimeHost + ?Sized>(
    host: &mut H,
    operand: TermId,
) -> (String, SourceSpan) {
    let decl_opt = match host.pool().view(operand) {
        TermData::Nominal { decl, .. }
        | TermData::ValFunction { decl, .. }
        | TermData::NormalForm { head: decl, .. }
        | TermData::TraitObject {
            interface: decl, ..
        } => Some(decl),
        _ => None,
    };
    if let Some(decl) = decl_opt {
        if is_staged_decl(decl) {
            return ("<synthetic>".to_string(), SourceSpan::new(0, 0));
        }
        if let Some((file, span)) = host.decl_reflection_span(decl) {
            return (resolve_span_file_path(host, file, span), span);
        }
        if let Ok(meta) = host.ensure_decl_meta(decl) {
            let span = SourceSpan::new(0, 0);
            return (resolve_span_file_path(host, meta.file, span), span);
        }
    }
    ("<synthetic>".to_string(), SourceSpan::new(0, 0))
}

pub(crate) fn make_source_span_term<H: ComptimeHost + ?Sized>(
    host: &H,
    span_elem_ty: TermId,
    file_path: &str,
    span: SourceSpan,
) -> TermId {
    let tid = host.tid();
    let pool = host.pool();
    let fsym = pool.intern_sym(tid, file_path);
    let f_t = pool.intern_term(tid, &TermKey::ValString(fsym));
    let start_t = intern_usize_term(pool, tid, u64::from(span.start));
    let end_t = intern_usize_term(pool, tid, u64::from(span.end));
    let exp_t = pool.intern_term(tid, &TermKey::ValIntI32(0));
    pool.intern_term(
        tid,
        &TermKey::ValNominal {
            ty: span_elem_ty,
            variant: None,
            fields: &[f_t, start_t, end_t, exp_t],
        },
    )
}

pub(crate) fn resolve_enum_variants<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    decl: DeclId,
) -> VmResult<Vec<SynthVariantSpec>> {
    if is_staged_decl(decl) {
        staged
            .lookup_nominal(decl)
            .map(|n| n.variants.clone())
            .ok_or(VmError::UnresolvedDecl(decl))
    } else {
        let hdr = host.ensure_nominal_header(decl)?;
        Ok(decode_nominal_variants(host.pool(), hdr.variants))
    }
}

/// Build the structured callable reflection `Object` consumed by both
/// `meta.reflect_callable` (`subject`/`callable`/`signature`/`is_comptime`/`is_unsafe`)
/// and `std.ffi.c` (`is_callable`/`is_pure`/`is_variadic`/`abi`/`param_types`/`return_type`).
pub(crate) fn eval_reflect_callable<H: ComptimeHost + ?Sized>(host: &H, subject: TermId) -> TermId {
    let tid = host.tid();
    let pool = host.pool();
    let mut cur = subject;
    let mut is_comptime = false;
    let mut is_unsafe = false;
    let mut is_pure = false;
    let mut is_variadic = false;
    let mut is_closure = false;
    let mut abi_str = "flurry";
    for _ in 0..8 {
        match pool.view(cur) {
            TermData::AbiFunction {
                abi,
                variadic,
                inner,
            } => {
                abi_str = abi.sym_str();
                is_variadic = variadic;
                cur = inner;
            }
            TermData::UnsafeFunction(inner) => {
                is_unsafe = true;
                cur = inner;
            }
            TermData::PureFunction(inner) => {
                is_pure = true;
                cur = inner;
            }
            TermData::ComptimeFunction(inner) | TermData::NormalFormFunction { inner, .. } => {
                is_comptime = true;
                cur = inner;
            }
            TermData::Closure { signature, .. } | TermData::ContextualClosure { signature, .. } => {
                is_closure = true;
                cur = signature;
            }
            _ => break,
        }
    }
    let (is_callable, signature_ty, param_list, ret_ty) = match pool.view(cur) {
        TermData::Function { params, result } => {
            let pterms: Vec<TermId> = params.into_iter().map(|p| p.ty).collect();
            let list = pool.intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: TermId::ANY_TYPE,
                    parts: &pterms,
                },
            );
            (true, cur, list, result)
        }
        _ => (
            false,
            subject,
            pool.intern_term(
                tid,
                &TermKey::ValListConcat {
                    ty: TermId::ANY_TYPE,
                    parts: &[],
                },
            ),
            TermId::VOID,
        ),
    };
    let k_subject = pool.intern_sym(tid, "subject");
    let k_callable_ty = pool.intern_sym(tid, "callable");
    let k_signature = pool.intern_sym(tid, "signature");
    let k_is_callable = pool.intern_sym(tid, "is_callable");
    let k_is_comptime = pool.intern_sym(tid, "is_comptime");
    let k_is_unsafe = pool.intern_sym(tid, "is_unsafe");
    let k_is_pure = pool.intern_sym(tid, "is_pure");
    let k_is_variadic = pool.intern_sym(tid, "is_variadic");
    let k_is_closure = pool.intern_sym(tid, "is_closure");
    let k_abi = pool.intern_sym(tid, "abi");
    let k_params = pool.intern_sym(tid, "param_types");
    let k_ret = pool.intern_sym(tid, "return_type");
    let abi_sym = pool.intern_sym(tid, abi_str);
    let abi_val = pool.intern_term(tid, &TermKey::ValSymbol(abi_sym));
    let bool_val = |b: bool| {
        if b {
            TermId::VAL_TRUE
        } else {
            TermId::VAL_FALSE
        }
    };
    pool.intern_term(
        tid,
        &TermKey::ValRecord(&[
            (k_subject, subject),
            (k_callable_ty, subject),
            (k_signature, signature_ty),
            (k_is_callable, bool_val(is_callable)),
            (k_is_comptime, bool_val(is_comptime)),
            (k_is_unsafe, bool_val(is_unsafe)),
            (k_is_pure, bool_val(is_pure)),
            (k_is_variadic, bool_val(is_variadic)),
            (k_is_closure, bool_val(is_closure)),
            (k_abi, abi_val),
            (k_params, param_list),
            (k_ret, ret_ty),
        ]),
    )
}

pub(crate) fn nominal_or_record_fields<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    ty: TermId,
) -> VmResult<Vec<SynthFieldSpec>> {
    match host.pool().view(ty) {
        TermData::Nominal { decl, args } => {
            let arg_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            let raw_fields = if is_staged_decl(decl) {
                staged
                    .lookup_nominal(decl)
                    .ok_or(VmError::UnresolvedDecl(decl))?
                    .fields
                    .clone()
            } else {
                let hdr = host.ensure_nominal_header(decl)?;
                decode_nominal_fields(host.pool(), hdr.fields)
            };
            if arg_vec.is_empty() {
                Ok(raw_fields)
            } else {
                Ok(raw_fields
                    .into_iter()
                    .map(|f| SynthFieldSpec {
                        name: f.name,
                        ty: instantiate_term(host, f.ty, &arg_vec),
                    })
                    .collect())
            }
        }
        TermData::Record(entries) => Ok(entries
            .into_iter()
            .map(|(name, fty)| SynthFieldSpec { name, ty: fty })
            .collect()),
        other => Err(VmError::TypeMismatch {
            expected: "struct or record type",
            detail: format!("cannot inspect fields of {other:?}"),
        }),
    }
}

fn nominal_kind_of<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    ty: TermId,
) -> Option<NominalKind> {
    let TermData::Nominal { decl, .. } = host.pool().view(ty) else {
        return None;
    };
    nominal_decl_kind(host, staged, decl)
}

fn nominal_decl_kind<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    decl: DeclId,
) -> Option<NominalKind> {
    if is_staged_decl(decl) {
        let nom = staged.lookup_nominal(decl)?;
        return match nom.key.kind {
            crate::synth::SynthDeclKind::Struct => Some(NominalKind::Struct),
            crate::synth::SynthDeclKind::Union => Some(NominalKind::Union),
            crate::synth::SynthDeclKind::Newtype => Some(NominalKind::Newtype),
            crate::synth::SynthDeclKind::Enum => Some(NominalKind::Enum),
            _ => None,
        };
    }
    let hdr = host.ensure_nominal_header(decl).ok()?;
    hdr.kind.nominal_kind()
}

fn decl_display_name<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    decl: DeclId,
) -> String {
    if is_staged_decl(decl) {
        if let Some(nom) = staged.lookup_nominal(decl) {
            return host.pool().sym_str(nom.name).to_string();
        }
        if let Some(tr) = staged.lookup_trait(decl) {
            return host.pool().sym_str(tr.name).to_string();
        }
        return format!("synth_{}", decl.0 & !crate::synth::STAGED_DECL_BIT);
    }
    if let Some(path) = host.decl_path(decl) {
        return path;
    }
    if let Ok(meta) = host.ensure_decl_meta(decl) {
        return host.pool().sym_str(meta.name).to_string();
    }
    format!("decl_{}", decl.0)
}

fn format_type_name<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    ty: TermId,
) -> String {
    match host.pool().view(ty) {
        TermData::Primitive(Primitive::BitVec(w)) => format!("BitVec<{w}>"),
        TermData::Primitive(Primitive::Type) => "Type".to_string(),
        TermData::Primitive(Primitive::Integer) => "Integer".to_string(),
        TermData::Primitive(Primitive::Float) => "Float".to_string(),
        TermData::Primitive(Primitive::Symbol) => "Symbol".to_string(),
        TermData::Primitive(Primitive::Object) => "Object".to_string(),
        TermData::Primitive(Primitive::Unit) => "()".to_string(),
        TermData::Primitive(Primitive::Never) => "!".to_string(),
        TermData::Primitive(p) => p.sexpr_name().to_string(),
        TermData::Nominal { decl, args } => {
            let base = decl_display_name(host, staged, decl);
            let args_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            if args_vec.is_empty() {
                base
            } else {
                let parts: Vec<String> = args_vec
                    .into_iter()
                    .map(|a| format_type_name(host, staged, a))
                    .collect();
                format!("{base}<{}>", parts.join(", "))
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let base = decl_display_name(host, staged, head);
            let args_vec: SmallVec<[TermId; 4]> = args.into_iter().collect();
            if args_vec.is_empty() {
                base
            } else {
                let parts: Vec<String> = args_vec
                    .into_iter()
                    .map(|a| format_type_name(host, staged, a))
                    .collect();
                format!("{base}<{}>", parts.join(", "))
            }
        }
        TermData::Optional(inner) => format!("?{}", format_type_name(host, staged, inner)),
        TermData::Pointer(inner) => format!("*{}", format_type_name(host, staged, inner)),
        TermData::Tuple(items) => {
            let parts: Vec<String> = items
                .into_iter()
                .map(|t| format_type_name(host, staged, t))
                .collect();
            format!("({})", parts.join(", "))
        }
        TermData::ErrorResult { errors, result } => {
            let errs: Vec<String> = errors
                .into_iter()
                .map(|e| format_type_name(host, staged, e))
                .collect();
            let res = format_type_name(host, staged, result);
            if errs.len() == 1 {
                format!("!{} {res}", errs[0])
            } else {
                format!("![{}] {res}", errs.join(", "))
            }
        }
        _ => format!("{}", TermDisplay(host.pool(), ty)),
    }
}

pub(crate) fn intern_usize_term(
    pool: &SemanticPool,
    tid: semantic_pool::ThreadId,
    v: u64,
) -> TermId {
    if let Ok(i) = i32::try_from(v) {
        pool.intern_term(tid, &TermKey::ValIntI32(i))
    } else {
        let big = BigIntData::from_u128(u128::from(v));
        pool.intern_term(
            tid,
            &TermKey::ValIntBig {
                negative: false,
                limbs: &big.limbs,
            },
        )
    }
}

pub(crate) fn term_to_usize(pool: &SemanticPool, term: TermId) -> VmResult<usize> {
    match pool.view(term) {
        TermData::ValInt(big) => {
            let v = big.to_u64().ok_or(VmError::IntegerOverflow)?;
            usize::try_from(v).map_err(|_| VmError::IntegerOverflow)
        }
        other => Err(VmError::TypeMismatch {
            expected: "non-negative integer index",
            detail: format!("got {other:?}"),
        }),
    }
}

pub(crate) fn extract_sym(pool: &SemanticPool, term: TermId) -> VmResult<SymId> {
    match pool.view(term) {
        TermData::ValSymbol(s) | TermData::ValString(s) => Ok(s),
        other => Err(VmError::TypeMismatch {
            expected: "Symbol or str",
            detail: format!("got {other:?}"),
        }),
    }
}

pub fn flatten_list_term(pool: &SemanticPool, term: TermId, out: &mut Vec<TermId>) -> VmResult<()> {
    if let Some(items) = pool.flat_list_elements(term) {
        out.extend(items);
        return Ok(());
    }
    match pool.view(term) {
        TermData::ValListConcat {
            ty: outer_ty,
            parts,
        } => {
            for p in parts {
                match pool.view(p) {
                    TermData::ValListConcat { ty: inner_ty, .. }
                        if outer_ty != TermId::ANY_TYPE && inner_ty == outer_ty =>
                    {
                        flatten_list_term(pool, p, out)?
                    }
                    _ => out.push(p),
                }
            }
            Ok(())
        }
        TermData::ValTuple(items) => {
            out.extend(items);
            Ok(())
        }
        TermData::ValNominal {
            variant: None,
            fields,
            ..
        } => {
            out.extend(fields);
            Ok(())
        }
        other => Err(VmError::TypeMismatch {
            expected: "list or tuple",
            detail: format!("got {other:?}"),
        }),
    }
}

fn list_len_of_term(pool: &SemanticPool, term: TermId) -> VmResult<usize> {
    if let Some(items) = pool.flat_list_elements(term) {
        return Ok(items.len());
    }
    let mut flat = Vec::new();
    flatten_list_term(pool, term, &mut flat)?;
    Ok(flat.len())
}

pub(crate) fn list_item_at(pool: &SemanticPool, list: TermId, index: usize) -> VmResult<TermId> {
    let bounds = |len| VmError::IndexOutOfBounds {
        index: index as i128,
        len,
    };
    if let Some(mut items) = pool.flat_list_elements(list) {
        let len = items.len();
        return items.nth(index).ok_or_else(|| bounds(len));
    }
    let mut flat = Vec::new();
    flatten_list_term(pool, list, &mut flat)?;
    flat.get(index).copied().ok_or_else(|| bounds(flat.len()))
}

fn extract_tuple_nf_args(pool: &SemanticPool, args: &[TermId]) -> Vec<TermId> {
    if args.len() == 1 {
        let mut flat = Vec::new();
        if flatten_list_term(pool, args[0], &mut flat).is_ok() {
            return flat;
        }
    }
    args.to_vec()
}

pub(crate) fn infer_value_type_basic(
    pool: &SemanticPool,
    tid: semantic_pool::ThreadId,
    val: TermId,
) -> TermId {
    match pool.view(val) {
        TermData::ValUnit => TermId::UNIT,
        TermData::ValBool(_) => TermId::BOOL,
        TermData::ValChar(_) => TermId::CHAR,
        TermData::ValFloat16(_) => TermId::F16,
        TermData::ValBFloat16(_) => TermId::BF16,
        TermData::ValFloat32(_) => TermId::F32,
        TermData::ValFloat64(_) => TermId::F64,
        TermData::ValInt(_) => TermId::INTEGER,
        TermData::ValDecimal(_) => TermId::FLOAT,
        TermData::ValBitVec(bv) => {
            pool.intern_term(tid, &TermKey::Primitive(Primitive::BitVec(bv.width)))
        }
        TermData::ValString(_) => TermId::STR,
        TermData::ValSymbol(_) => TermId::SYMBOL,
        TermData::ValNominal { ty, .. }
        | TermData::ValListConcat { ty, .. }
        | TermData::ValOptional { ty, .. }
        | TermData::ValError { ty, .. }
        | TermData::ValClosure { ty, .. } => ty,
        TermData::ValTuple(items) => {
            let tys: SmallVec<[TermId; 4]> = items
                .into_iter()
                .map(|t| infer_value_type_basic(pool, tid, t))
                .collect();
            pool.intern_term(tid, &TermKey::Tuple(&tys))
        }
        TermData::ValRecord(_) => TermId::OBJECT,
        _ => {
            if pool.sort(val) == Sort::Type {
                TermId::TYPE
            } else {
                TermId::ANY_TYPE
            }
        }
    }
}

#[cfg(test)]
mod list_tests {
    use super::*;
    use crate::{ComptimeArena, ComptimeVal, ops_kernel, val_ops};
    use semantic_pool::{MountedImageBuilder, RawTag};

    #[test]
    fn list_index_and_length_preserve_mounted_splices_and_untyped_nesting() {
        let mut image = MountedImageBuilder::new(0);
        let ty = image.add_term_import(TermId::TYPE);
        let any = image.add_term_import(TermId::ANY_TYPE);
        let item = image.add_term_import(TermId::TY_PTR_U8);
        let (child, flat) =
            image.push_anchored_term(RawTag::VAL_LIST_CONCAT, 0, &[ty.0, 2, item.0, item.0], 1);
        let (_, spliced) =
            image.push_anchored_term(RawTag::VAL_LIST_CONCAT, 0, &[ty.0, 1, child.0], 2);
        let (_, nested) =
            image.push_anchored_term(RawTag::VAL_LIST_CONCAT, 0, &[any.0, 1, child.0], 3);
        let pool = SemanticPool::with_mounted_images(2, vec![image.finish()]);
        assert!(pool.flat_list_elements(spliced).is_none());
        assert_eq!(list_len_of_term(&pool, spliced).unwrap(), 2);
        assert_eq!(list_item_at(&pool, spliced, 1).unwrap(), TermId::TY_PTR_U8);
        assert_eq!(list_len_of_term(&pool, nested).unwrap(), 1);
        assert_eq!(list_item_at(&pool, nested, 0).unwrap(), flat);
        assert_eq!(
            pool.flat_list_elements(flat).unwrap().nth(1),
            Some(TermId::TY_PTR_U8)
        );
    }

    #[test]
    fn list_index_agrees_across_lanes_and_preserves_bounds() {
        let pool = SemanticPool::with_threads(2);
        let mut parts = vec![TermId::U32; 22000];
        parts[21999] = TermId::U8;
        let list = pool.intern_term(
            ThreadId(1),
            &TermKey::ValListConcat {
                ty: TermId::TYPE,
                parts: &parts,
            },
        );
        let index = ops_kernel::intern_u64_term(&pool, ThreadId::MAIN, 21999);
        let past = ops_kernel::intern_u64_term(&pool, ThreadId::MAIN, 22000);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let arena = ComptimeArena::default();
                    for _ in 0..16 {
                        assert_eq!(list_len_of_term(&pool, list).unwrap(), 22000);
                        let item = val_ops::eval_type_list_index_val(
                            &arena,
                            &pool,
                            ComptimeVal::term(list),
                            ComptimeVal::term(index),
                        )
                        .unwrap();
                        assert_eq!(item.as_term(), Some(TermId::U8));
                        assert_eq!(
                            ops_kernel::eval_field_read(&pool, list, 0, None).unwrap(),
                            TermId::U32
                        );
                    }
                    assert!(matches!(
                        ops_kernel::eval_type_list_index(&pool, list, past),
                        Err(VmError::IndexOutOfBounds {
                            index: 22000,
                            len: 22000
                        })
                    ));
                });
            }
        });
    }
}
