//! Direct `meta.*` reflection, layout, type-id, bounded-stack-bytes, object, and text
//! queries operating directly on `Fcu` + `SemanticPool` + `StagedSynthDefs`
//! (ZERO `nir::Package`, `03-body-ir-and-comptime.md` §三.6.1).

use body_ir::{
    EnumStructureQuery, ImplicitQueryKind, ObjectEditKind, ObjectQueryKind, ReflectUnaryOp,
    TextQueryKind, TypeKindQuery, TypeLayoutQuery, TypeQualifier,
};
use fcu::{DeclKind, StackBoundKind};
use semantic_pool::{
    BigIntData, CanonicalPathRef, ConcreteEnumInfoIds, ConcreteStructInfoIds,
    ConcreteVariantInfoIds, DeclId, FieldLookup, GlobalRuntimeId, LayoutError, LayoutWorld,
    NominalKind, NominalLayoutIds, NormalFormRole, PackageId, PackageMetadata, PackedMode,
    Primitive, SemanticPool, Sort, SymId, TargetData, TermData, TermDisplay, TermId, TermKey,
    ThreadId, TypeIdError, TypeIdWorld, TypeRef, VariantShape, compute_bit_width,
    compute_field_offset, compute_has_niche, compute_layout, compute_needs_drop, compute_stride,
    compute_type_id,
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

    /// Pre-populate package metadata and canonical paths for `TypeIdWorld` queries on `ty`.
    pub fn prime_type_id_metadata(&mut self, root_ty: TermId) {
        let mut stack = vec![root_ty];
        let mut seen = rustc_hash::FxHashSet::default();
        while let Some(ty) = stack.pop() {
            if !seen.insert(ty) {
                continue;
            }
            match self.host.pool().view(ty) {
                TermData::Nominal { decl, args } => {
                    self.prime_decl(decl);
                    stack.extend(args);
                }
                TermData::TraitObject { interface, args } => {
                    self.prime_decl(interface);
                    stack.extend(args);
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
                TermData::Function { params, result } => {
                    for p in params {
                        stack.push(p.ty);
                    }
                    stack.push(result);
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
                let pkg = PackageId(0);
                let segs = SmallVec::from_slice(&[nom.name]);
                self.path_cache.push((decl, pkg, segs));
                self.ensure_pkg_meta(pkg, "staged");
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
                segs.push(self.host.pool().intern_sym(tid, part));
            }
            self.path_cache.push((decl, meta.pkg, segs));
            self.ensure_pkg_meta(meta.pkg, &format!("pkg_{}", meta.pkg.0));
        }
    }

    fn ensure_pkg_meta(&mut self, pkg: PackageId, fallback_name: &str) {
        if self.pkg_meta_cache.iter().any(|(p, _)| *p == pkg) {
            return;
        }
        self.pkg_meta_cache.push((
            pkg,
            PackageMetadata {
                name: fallback_name.to_string(),
                version: "0.0.0".to_string(),
            },
        ));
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
            .ensure_decl_meta(decl)
            .is_ok_and(|m| m.flags.contains(fcu::DeclFlags::C_ABI))
    }

    fn declaration_alignment(&mut self, decl: DeclId) -> Option<u64> {
        if is_staged_decl(decl) {
            let a = self.staged.lookup_nominal(decl)?.align_override;
            return (a > 0).then_some(u64::from(a));
        }
        let hdr = self.host.ensure_nominal_header(decl).ok()?;
        (hdr.align_override > 0).then_some(u64::from(hdr.align_override))
    }

    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind> {
        if is_staged_decl(decl) {
            let nom = self.staged.lookup_nominal(decl)?;
            return match nom.key.kind {
                crate::synth::SynthDeclKind::Struct => Some(NominalKind::Struct),
                crate::synth::SynthDeclKind::Newtype => Some(NominalKind::Newtype),
                crate::synth::SynthDeclKind::Enum => Some(NominalKind::Enum),
                _ => None,
            };
        }
        let hdr = self.host.ensure_nominal_header(decl).ok()?;
        match hdr.kind {
            DeclKind::Struct | DeclKind::SyntheticStruct => Some(NominalKind::Struct),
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
                        exhaustive: false,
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

    fn stable_since_attr(&mut self, _decl: DeclId) -> Result<Option<SymId>, TypeIdError> {
        Ok(None)
    }

    fn global_runtime_origin_digest(&mut self, origin: GlobalRuntimeId) -> Option<[u8; 32]> {
        self.host.global_runtime_digest(origin)
    }

    fn concrete_struct_info(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<ConcreteStructInfoIds>, LayoutError> {
        let TermData::Nominal { decl, .. } = self.host.pool().view(ty) else {
            return Ok(None);
        };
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
        let fields = self.resolve_nominal_fields(decl)?;
        Ok(Some(ConcreteStructInfoIds {
            packed,
            fields: fields.into_iter().map(|f| (f.name, f.ty)).collect(),
        }))
    }

    fn concrete_enum_info(
        &mut self,
        ty: TermId,
        _fuel: &mut usize,
    ) -> Result<Option<ConcreteEnumInfoIds>, LayoutError> {
        let TermData::Nominal { decl, .. } = self.host.pool().view(ty) else {
            return Ok(None);
        };
        let variants = self.resolve_nominal_variants(decl)?;
        Ok(Some(ConcreteEnumInfoIds {
            variants: variants
                .into_iter()
                .map(|v| ConcreteVariantInfoIds {
                    name: v.name,
                    shape: v.shape,
                    fields: v.fields.into_iter().map(|f| f.ty).collect(),
                })
                .collect(),
            encoding: None,
            symbol_encoding: None,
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
            let TermData::Nominal { decl, .. } = host.pool().view(operand) else {
                return Err(VmError::TypeMismatch {
                    expected: "nominal newtype",
                    detail: format!("NewtypeRepresentation on {:?}", host.pool().view(operand)),
                });
            };
            if is_staged_decl(decl) {
                let nom = staged
                    .lookup_nominal(decl)
                    .ok_or(VmError::UnresolvedDecl(decl))?;
                return nom
                    .representation
                    .get()
                    .ok_or_else(|| VmError::TypeMismatch {
                        expected: "newtype",
                        detail: format!("staged decl {} is not a newtype", decl.0),
                    });
            }
            let hdr = host.ensure_nominal_header(decl)?;
            if let Some(rep) = hdr.nf_result_ty.get() {
                return Ok(rep);
            }
            let fields = decode_nominal_fields(host.pool(), hdr.fields);
            fields
                .first()
                .map(|f| f.ty)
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
                variant: Some(_),
                fields,
                ..
            } => Ok(host.pool().intern_term(tid, &TermKey::ValTuple(&fields))),
            other => Err(VmError::TypeMismatch {
                expected: "enum variant value",
                detail: format!("ComptimeEnumVariantFieldValues on {other:?}"),
            }),
        },
        ReflectUnaryOp::DefinitionAttributes => {
            if let TermData::Nominal { decl, .. } = host.pool().view(operand) {
                if !is_staged_decl(decl) {
                    let _ = host.ensure_nominal_header(decl);
                    if let Some(obj) = host.decl_attr_object(decl) {
                        return Ok(obj);
                    }
                }
            }
            Ok(host.pool().intern_term(tid, &TermKey::ValRecord(&[])))
        }
        ReflectUnaryOp::DeclarationSpan => {
            let span_pair = match host.pool().view(operand) {
                TermData::Nominal { decl, .. } | TermData::ValFunction { decl, .. } => host
                    .decl_reflection_span(decl)
                    .map(|(_, s)| (s.start, s.end))
                    .unwrap_or((0, 0)),
                _ => (0, 0),
            };
            let a = intern_usize_term(host.pool(), tid, u64::from(span_pair.0));
            let b = intern_usize_term(host.pool(), tid, u64::from(span_pair.1));
            Ok(host.pool().intern_term(tid, &TermKey::ValTuple(&[a, b])))
        }
        ReflectUnaryOp::StructFieldSpans
        | ReflectUnaryOp::StructFieldAttributes
        | ReflectUnaryOp::RecordFieldSpans
        | ReflectUnaryOp::EnumVariantSpans
        | ReflectUnaryOp::EnumVariantAttributes
        | ReflectUnaryOp::EnumVariantFieldSpans
        | ReflectUnaryOp::ReflectCallable => Ok(host.pool().intern_term(
            tid,
            &TermKey::ValListConcat {
                ty: result_ty,
                parts: &[],
            },
        )),
    }
}

/// Evaluate `0x79 TYPE_KIND` classification queries.
pub fn eval_type_kind<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    kind: TypeKindQuery,
    operand: TermId,
) -> VmResult<TermId> {
    let view = host.pool().view(operand);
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
            nominal_kind_of(host, staged, operand) == Some(NominalKind::Struct)
        }
        TypeKindQuery::NominalEnum => {
            nominal_kind_of(host, staged, operand) == Some(NominalKind::Enum)
        }
        TypeKindQuery::NominalNewtype => {
            nominal_kind_of(host, staged, operand) == Some(NominalKind::Newtype)
        }
        TypeKindQuery::Record => matches!(view, TermData::Record(_)),
        TypeKindQuery::Union => false,
        TypeKindQuery::Module => matches!(
            view,
            TermData::Nominal { decl, .. }
                if host.ensure_decl_meta(decl).is_ok_and(|m| m.kind == DeclKind::Module)
        ),
        TypeKindQuery::Tuple => match view {
            TermData::Tuple(_) => true,
            TermData::NormalForm { head, .. } => {
                host.normal_form_role(head) == Some(NormalFormRole::Tuple)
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
            let zero = intern_usize_term(world.host.pool(), tid, 0);
            Ok(world.host.pool().intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: TermId::TY_OPT_USIZE,
                    value: Some(zero),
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
    let TermData::Nominal { decl, .. } = host.pool().view(subject) else {
        return Err(VmError::TypeMismatch {
            expected: "nominal enum type",
            detail: format!("EnumStructure on {:?}", host.pool().view(subject)),
        });
    };
    let variants = if is_staged_decl(decl) {
        staged
            .lookup_nominal(decl)
            .map(|n| n.variants.clone())
            .ok_or(VmError::UnresolvedDecl(decl))?
    } else {
        let hdr = host.ensure_nominal_header(decl)?;
        decode_nominal_variants(host.pool(), hdr.variants)
    };
    let tid = host.tid();

    match query {
        EnumStructureQuery::VariantPaths | EnumStructureQuery::GroupPaths => {
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                let sym_t = host.pool().intern_term(tid, &TermKey::ValSymbol(v.name));
                // Each variant path is a `meta.List<Symbol>` (e.g. `[.SetId]`), so
                // `enum_variant_paths` returns `meta.List<meta.List<Symbol>>`.
                let path_list = host.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: TermId::ANY_TYPE,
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
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                let mut names: SmallVec<[TermId; 4]> = SmallVec::with_capacity(v.fields.len());
                for f in &v.fields {
                    names.push(host.pool().intern_term(tid, &TermKey::ValSymbol(f.name)));
                }
                out.push(host.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: TermId::SYMBOL,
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
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                let tys: SmallVec<[TermId; 4]> = v.fields.iter().map(|f| f.ty).collect();
                out.push(host.pool().intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty: TermId::TYPE,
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
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for v in &variants {
                out.push(host.pool().intern_term(tid, &TermKey::ValSymbol(v.name)));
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
            let bits = semantic_pool::unit_enum_tag_bits(variants.len())
                .map_err(|e| VmError::LayoutError(e.to_string()))?;
            Ok(intern_usize_term(host.pool(), tid, u64::from(bits)))
        }
        EnumStructureQuery::BitBaseType => {
            let bits = semantic_pool::unit_enum_tag_bits(variants.len())
                .map_err(|e| VmError::LayoutError(e.to_string()))?
                .max(1);
            Ok(host
                .pool()
                .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(bits))))
        }
        EnumStructureQuery::BitMasks
        | EnumStructureQuery::BitValues
        | EnumStructureQuery::BitOffsets => {
            let mut out: SmallVec<[TermId; 8]> = SmallVec::with_capacity(variants.len());
            for (i, _) in variants.iter().enumerate() {
                out.push(intern_usize_term(host.pool(), tid, i as u64));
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
    let TermData::Nominal { decl, .. } = host.pool().view(subject) else {
        return Err(VmError::TypeMismatch {
            expected: "nominal enum type",
            detail: format!("VariantFieldType on {:?}", host.pool().view(subject)),
        });
    };
    let variants = if is_staged_decl(decl) {
        staged
            .lookup_nominal(decl)
            .map(|n| n.variants.clone())
            .ok_or(VmError::UnresolvedDecl(decl))?
    } else {
        let hdr = host.ensure_nominal_header(decl)?;
        decode_nominal_variants(host.pool(), hdr.variants)
    };
    let var_sym = extract_sym(host.pool(), variant)?;
    let v = variants
        .iter()
        .find(|v| v.name == var_sym)
        .ok_or(VmError::UnknownField(var_sym))?;
    if let Ok(idx) = term_to_usize(host.pool(), field) {
        return v
            .fields
            .get(idx)
            .map(|f| f.ty)
            .ok_or(VmError::FieldOutOfBounds {
                index: idx as u32,
                len: v.fields.len(),
            });
    }
    let field_sym = extract_sym(host.pool(), field)?;
    v.fields
        .iter()
        .find(|f| f.name == field_sym)
        .map(|f| f.ty)
        .ok_or(VmError::UnknownField(field_sym))
}

/// Evaluate `0x7D OBJECT_QUERY` on ordered heterogeneous `Object` values (encoded as `ValRecord`,
/// where `SymId::EMPTY` marks positional entries).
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
    let TermData::ValRecord(entries) = pool.view(obj_term) else {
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
            let (name, _) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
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
            let (_, val) = entries.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
                index: idx as i128,
                len: entries.len(),
            })?;
            Ok(infer_value_type_basic(pool, tid, val))
        }
        ObjectQueryKind::Value => {
            let idx = term_to_usize(
                pool,
                extra_arg.ok_or(VmError::InvalidOperation("missing index".into()))?,
            )?;
            entries
                .get(idx)
                .map(|&(_, v)| v)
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
                .find(|&&(k, _)| k == key)
                .map(|&(_, v)| v)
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
    let TermData::ValRecord(mut entries) = pool.view(obj_term) else {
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
            Ok(pool.intern_term(tid, &TermKey::ValRecord(&entries[start..end])))
        }
        ObjectEditKind::Concat => {
            if args.len() != 2 {
                return Err(VmError::InvalidOperation(
                    "ObjectEdit::Concat expects (obj1, obj2)".into(),
                ));
            }
            let TermData::ValRecord(rhs) = pool.view(args[1]) else {
                return Err(VmError::TypeMismatch {
                    expected: "Object",
                    detail: "ObjectEdit::Concat rhs must be Object".into(),
                });
            };
            entries.extend(rhs);
            Ok(pool.intern_term(tid, &TermKey::ValRecord(&entries)))
        }
        ObjectEditKind::Append => {
            if args.len() == 2 {
                entries.push((SymId::EMPTY, args[1]));
            } else if args.len() == 3 {
                let key = match pool.view(args[1]) {
                    TermData::ValOptional { value: None, .. } => SymId::EMPTY,
                    TermData::ValOptional { value: Some(v), .. } => extract_sym(pool, v)?,
                    _ => extract_sym(pool, args[1])?,
                };
                entries.push((key, args[2]));
            } else {
                return Err(VmError::InvalidOperation(
                    "ObjectEdit::Append arity mismatch".into(),
                ));
            }
            Ok(pool.intern_term(tid, &TermKey::ValRecord(&entries)))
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
            entries[idx].1 = args[2];
            Ok(pool.intern_term(tid, &TermKey::ValRecord(&entries)))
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
            Ok(pool.intern_term(tid, &TermKey::ValRecord(&entries)))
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

pub(crate) fn nominal_or_record_fields<H: ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &StagedSynthDefs,
    ty: TermId,
) -> VmResult<Vec<SynthFieldSpec>> {
    match host.pool().view(ty) {
        TermData::Nominal { decl, .. } => {
            if is_staged_decl(decl) {
                Ok(staged
                    .lookup_nominal(decl)
                    .ok_or(VmError::UnresolvedDecl(decl))?
                    .fields
                    .clone())
            } else {
                let hdr = host.ensure_nominal_header(decl)?;
                Ok(decode_nominal_fields(host.pool(), hdr.fields))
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
    if is_staged_decl(decl) {
        let nom = staged.lookup_nominal(decl)?;
        return match nom.key.kind {
            crate::synth::SynthDeclKind::Struct => Some(NominalKind::Struct),
            crate::synth::SynthDeclKind::Newtype => Some(NominalKind::Newtype),
            crate::synth::SynthDeclKind::Enum => Some(NominalKind::Enum),
            _ => None,
        };
    }
    let hdr = host.ensure_nominal_header(decl).ok()?;
    match hdr.kind {
        DeclKind::Struct | DeclKind::SyntheticStruct => Some(NominalKind::Struct),
        DeclKind::Enum | DeclKind::SyntheticEnum => Some(NominalKind::Enum),
        DeclKind::Newtype => Some(NominalKind::Newtype),
        _ => None,
    }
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
        TermData::Primitive(p) => p.sexpr_name().to_string(),
        TermData::Nominal { decl, .. } => decl_display_name(host, staged, decl),
        TermData::NormalForm { head, .. } => decl_display_name(host, staged, head),
        TermData::Optional(inner) => format!("?{}", format_type_name(host, staged, inner)),
        TermData::Pointer(inner) => format!("*{}", format_type_name(host, staged, inner)),
        TermData::Tuple(items) => {
            let parts: Vec<String> = items
                .into_iter()
                .map(|t| format_type_name(host, staged, t))
                .collect();
            format!("({})", parts.join(", "))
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

pub(crate) fn flatten_list_term(
    pool: &SemanticPool,
    term: TermId,
    out: &mut Vec<TermId>,
) -> VmResult<()> {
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
    let mut flat = Vec::new();
    flatten_list_term(pool, term, &mut flat)?;
    Ok(flat.len())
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
