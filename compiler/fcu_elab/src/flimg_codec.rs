//! Full-fidelity `.flimg` (`FLIM` v1) package exporter and zero-copy upstream mounter for [`Fcu`].
//!
//! Bridges `Fcu` <-> `fcu::FlimgBuilder` / `fcu::MappedFlimg`:
//! - Exports a compiled upstream package's `DeclTable`, `ImportTable`, `TermSection`
//!   (all semantic `TermData` variants), `ExportSwissTable`, `FnSummarySection`,
//!   `DepGraphCsrSection`, `ColdMetaSection`, and the verified `PKG_SEMANTIC_META_BLOB_KEY`
//!   semantic metadata blob (`DeclMeta.parent`, full `DeclSigData` extras, `AliasDefData`,
//!   `NominalHeaderData`, `NominalLayoutData`, `TraitHeaderData`, `ImplHeaderData`,
//!   `AssociatedRecipeData`, `StaticData`, `OpenDefData`) with zero `nir::Package`.
//! - Mounts an immutable `.flimg` directly into `Fcu` via `MappedFlimg::open_and_bind_with_base`
//!   (O(1) header + import bind, zero HIR allocation!), restoring every semantic table,
//!   `FrozenImplIndex`, `FrozenInherentIndex`, `Protocols`, `ModuleTree` exports, and
//!   `resolve::DefId -> DeclId` bindings for downstream leaf packages.

use std::path::Path;
use std::sync::Arc;

use comptime_vm::{
    SynthFieldSpec, SynthVariantSpec, decode_nominal_fields, decode_nominal_variants,
    encode_synth_fields, encode_synth_variants,
};
use fcu::{
    AliasDefData, AssociatedRecipeData, BodyIrHandle, ConstValData, ContractBoundary, ContractData,
    DISK_IMPORT_BIT, DeclAttrBits, DeclEntryPod, DeclFlags, DeclId, DeclKind, DeclMeta,
    DeclSigData, Dependee, ExtraSlice, Fcu, FileHir, FileHirBacking, FileId, FlimgBuilder,
    FlimgError, FnVerificationSummary, GlobalRuntimeOrigin, GlobalRuntimeOrigins, ImplHeaderData,
    ImplPhase, ImportedDeclEntry, ImportedPkgEntry, MappedFlimg, NominalHeaderData,
    NominalLayoutData, OpenDefData, OptDeclId, OptSymId, OptTermId, PackageEntry, PackageFlags,
    PackageId, RawTag, SafetyLevel, SectionId, Sort, StableDefHash128, StaticData, SummaryInput,
    TermId, ThreadId, TraitHeaderData, TypeHeadKey, TypeHeadKind,
};
use fcu_tyres::{
    ClauseItem, ParamDecl, decode_clauses, decode_decl_slice, decode_param_decls,
    decode_phase_slice, encode_clauses, encode_decl_slice, encode_param_decls, encode_phase_slice,
    type_head_key_of_term,
};
use rustc_hash::FxHashMap;
use semantic_pool::{
    DomainMarker, EffectOpRef, GlobalRuntimeDescriptor, ParamSpec, Primitive, SemanticPool, SymId,
    TermData, TermKey, VariantShape,
};
use smallvec::SmallVec;

use crate::ingest::IngestReport;

/// Invalidate images when semantic metadata layout changes (`template where` persistence).
pub const FLIMG_COMPILER_ABI_HASH: u64 = 0x4643_555F_464C_4B44; // "FCU_FLKD"

/// Reserved `local_decl` key inside `SectionId::BodyIndexAndIr` carrying the package's
/// full semantic metadata table (`FSMA`), lazily BLAKE3-verified by `MappedFlimg::body_ir_bytes`.
const PKG_SEMANTIC_META_BLOB_KEY: u32 = u32::MAX - 1;

/// Reserved `local_decl` key inside `SectionId::BodyIndexAndIr` carrying the compact `FHF2`
/// per-file HIR directory (`DeclId -> file_idx`) for demand-paged upstream monomorphization.
const PKG_HIR_FILES_BLOB_KEY: u32 = u32::MAX - 2;

/// Base `local_decl` key for individual demand-paged `OwnedFileHir` blobs in `SectionId::BodyIndexAndIr`.
/// File `i` is stored under `PKG_HIR_FILE_BASE_KEY - i`, so faulting in one file only BLAKE3-verifies
/// and decodes that single file's 64 KiB chunks.
const PKG_HIR_FILE_BASE_KEY: u32 = u32::MAX - 16;

const PKG_SEMANTIC_META_MAGIC: [u8; 4] = *b"FSMA";

const PKG_HIR_FILES_MAGIC: [u8; 4] = *b"FHF2";

const PRES_SIG_EXTRAS: u32 = 1 << 0;

const PRES_ALIAS: u32 = 1 << 1;

const PRES_NOMINAL: u32 = 1 << 2;

const PRES_LAYOUT: u32 = 1 << 3;

const PRES_TRAIT: u32 = 1 << 4;

const PRES_IMPL: u32 = 1 << 5;

const PRES_ASSOC: u32 = 1 << 6;

const PRES_STATIC: u32 = 1 << 7;

const PRES_OPEN_DEF: u32 = 1 << 8;

const PRES_SUMMARY_EXTRAS: u32 = 1 << 9;

const PRES_CONTRACT: u32 = 1 << 10;

const PRES_PATTERN_ENUM: u32 = 1 << 11;

const PRES_SYNTH_METHOD: u32 = 1 << 12;

const PRES_EXT_LINK_NAME: u32 = 1 << 13;

const PRES_TARGET_FEATURES: u32 = 1 << 14;

const PRES_PIPELINE_PROJECTION: u32 = 1 << 15;

const PRES_CONST_TY: u32 = 1 << 16;

const PRES_SYMBOL_ENUM: u32 = 1 << 17;

const PRES_MEMBER_DEFAULTS: u32 = 1 << 18;

/// Concentrated `.BitVec'builtin` type-constructor binding marker (zero payload bytes).
const PRES_BUILTIN_BITVEC: u32 = 1 << 19;

/// An effect's control-supplied parameter is absent from the requester signature.
const PRES_EFFECT_CATCH: u32 = 1 << 20;

/// Elaborated `template where` descriptor (`WhereTemplateData`).
const PRES_WHERE_TEMPLATE: u32 = 1 << 21;

/// Expanded host clause bindings (`ExpandedHostClauses`).
const PRES_EXPANDED_CLAUSES: u32 = 1 << 22;

/// Concentrated `.ArbitraryWidthInteger'builtin` type-constructor binding marker (zero payload bytes).
const PRES_BUILTIN_ARB_INT: u32 = 1 << 23;

/// Closed `'builtin` declaration anchor (`BuiltinAttrId::code()`, 4-byte `u32` payload).
const PRES_BUILTIN_ANCHOR: u32 = 1 << 24;
const PRES_ATTRIBUTES: u32 = 1 << 25;
const PRES_MEMBER_ATTRIBUTES: u32 = 1 << 26;

// ── TermSection Compact Codec Tags ──────────────────────────────────────────

const TTAG_ANY: u8 = 0;

const TTAG_PREINTERNED: u8 = 1;

const TTAG_BITVEC: u8 = 2;

const TTAG_OPTIONAL: u8 = 3;

const TTAG_POINTER: u8 = 4;

const TTAG_LIFT: u8 = 5;

const TTAG_COMPTIME_FN: u8 = 6;

const TTAG_UNSAFE_FN: u8 = 7;

const TTAG_PURE_FN: u8 = 8;

const TTAG_NF_FN: u8 = 9;

const TTAG_NOMINAL: u8 = 10;

const TTAG_TRAIT_OBJ: u8 = 11;

const TTAG_NORMAL_FORM: u8 = 12;

const TTAG_FUNCTION: u8 = 13;

const TTAG_ERROR_RESULT: u8 = 14;

const TTAG_DEFERRED_ERROR: u8 = 15;

const TTAG_COMPUTATION: u8 = 16;

const TTAG_TUPLE: u8 = 17;

const TTAG_BOUND: u8 = 18;

const TTAG_RIGID: u8 = 19;

const TTAG_HOLE: u8 = 20;

const TTAG_VAL_UNIT: u8 = 21;

const TTAG_VAL_BOOL: u8 = 22;

const TTAG_VAL_INT_I32: u8 = 23;

const TTAG_VAL_STRING: u8 = 24;

const TTAG_VAL_SYMBOL: u8 = 25;

const TTAG_VAL_FUNCTION: u8 = 26;

const TTAG_DOMAIN_MARKER: u8 = 27;

const TTAG_VAL_INT_BIG: u8 = 28;

const TTAG_RUNTIME_GLOBAL: u8 = 29;

const TTAG_COMPTIME_CALL: u8 = 30;

const TTAG_FIELD_TYPE: u8 = 31;

const TTAG_RECORD: u8 = 32;

const TTAG_VAL_TUPLE: u8 = 33;

const TTAG_VAL_NOMINAL: u8 = 34;

const TTAG_VAL_CHAR: u8 = 35;

const TTAG_VAL_FLOAT32: u8 = 36;

const TTAG_VAL_FLOAT64: u8 = 37;

const TTAG_CLOSURE: u8 = 38;

const TTAG_CONTEXTUAL_CLOSURE: u8 = 39;

const TTAG_CODE_EXPR: u8 = 40;

const TTAG_CODE_PATTERN: u8 = 41;

const TTAG_ASSOC_TYPE: u8 = 42;

const TTAG_VARIANT_FIELD_TYPE: u8 = 43;

const TTAG_RUNTIME_FIELD: u8 = 44;

const TTAG_VAL_OPTIONAL: u8 = 45;

const TTAG_VAL_ERROR: u8 = 46;

const TTAG_VAL_LIST_CONCAT: u8 = 47;

const TTAG_VAL_RECORD: u8 = 48;

const TTAG_CLOSURE_CTX_VAL: u8 = 49;

const TTAG_REFINED_TRAIT: u8 = 50;

const TTAG_ABI_FN: u8 = 51;

const TTAG_SIZED_INT: u8 = 52;

const TTAG_VAL_FLOAT16: u8 = 53;

const TTAG_VAL_BFLOAT16: u8 = 54;

const TTAG_REFINED_CALLBACK: u8 = 55;

const TTAG_COMPUTATION_LAYERED: u8 = 56;

const TTAG_VAL_TYPED_RECORD: u8 = 57;

const TTAG_VAL_BUILTIN_ATTR: u8 = 58;

const TTAG_VAL_BITVEC: u8 = 59;

const TTAG_VAL_DECIMAL: u8 = 60;

struct TermFlimgEncoder<'a> {
    fcu: &'a Fcu,
    pkg_id: PackageId,
    local_decl_map: &'a FxHashMap<DeclId, u32>,
    builder: &'a mut FlimgBuilder,
    pkg_import_map: FxHashMap<PackageId, u16>,
    decl_import_map: FxHashMap<DeclId, u32>,
    term_memo: FxHashMap<TermId, u32>,
}

impl<'a> TermFlimgEncoder<'a> {
    fn encode_decl_ref(&mut self, decl: DeclId) -> u32 {
        if let Some(&local_idx) = self.local_decl_map.get(&decl) {
            return local_idx;
        }
        if let Some(&disk_id) = self.decl_import_map.get(&decl) {
            return disk_id;
        }
        let meta = self.fcu.decls.meta(decl).copied();
        let ext_pkg = meta.map_or(self.pkg_id, |m| m.pkg);
        let pkg_idx = if let Some(&idx) = self.pkg_import_map.get(&ext_pkg) {
            idx
        } else {
            let idx = self.builder.imported_pkgs.len() as u16;
            let semantic_id = self.fcu.packages.package_semantic_id(ext_pkg).unwrap_or(0);
            self.builder.imported_pkgs.push(ImportedPkgEntry {
                pkg_merkle: [0u8; 16],
                pkg_identity: semantic_id,
                flags: 0,
                _pad: 0,
            });
            self.pkg_import_map.insert(ext_pkg, idx);
            idx
        };
        let imp_idx = self.builder.imported_decls.len() as u32;
        self.builder.imported_decls.push(ImportedDeclEntry {
            pkg_idx,
            _pad: 0,
            local_hint: decl.0,
            stable_def_hash: meta.map_or([0u8; 16], |m| m.stable_hash.0),
        });
        let disk_id = DISK_IMPORT_BIT | imp_idx;
        self.decl_import_map.insert(decl, disk_id);
        disk_id
    }

    fn encode_opt_decl_ref(&mut self, opt: OptDeclId) -> u32 {
        match opt.get() {
            Some(d) if d.0 != u32::MAX => self.encode_decl_ref(d),
            _ => u32::MAX,
        }
    }

    fn encode_sym(&mut self, sym: SymId) -> u32 {
        let s = self.fcu.pool.sym_str(sym);
        self.builder.intern_string(s)
    }

    fn encode_opt_sym(&mut self, opt: OptSymId) -> u32 {
        match opt.get() {
            Some(sym) => self.encode_sym(sym),
            None => u32::MAX,
        }
    }

    fn push_node(&mut self, tag: u8, data: u32) -> u32 {
        let idx = self.builder.term_tags.len() as u32;
        self.builder.term_tags.push(RawTag(tag));
        self.builder.term_data.push(data);
        idx
    }

    fn encode_term(&mut self, term: TermId, depth: u32) -> u32 {
        if let Some(&existing) = self.term_memo.get(&term) {
            return existing;
        }
        if depth > 48 {
            return self.push_node(TTAG_ANY, TermId::ANY_TYPE.0);
        }
        let idx = if term.0 < 48 {
            self.push_node(TTAG_PREINTERNED, term.0)
        } else {
            match self.fcu.pool.view(term) {
                TermData::Primitive(Primitive::BitVec(w)) => self.push_node(TTAG_BITVEC, w),
                TermData::Primitive(p @ Primitive::SizedInt { .. }) => {
                    self.push_node(TTAG_SIZED_INT, p.fixed_id().unwrap())
                }
                TermData::Primitive(p) => {
                    let id = p.preinterned_term_id().unwrap_or(TermId::ANY_TYPE).0;
                    self.push_node(TTAG_PREINTERNED, id)
                }
                TermData::DomainMarker(dm) => self.push_node(TTAG_DOMAIN_MARKER, dm as u32),
                TermData::Optional(inner) => {
                    let c = self.encode_term(inner, depth + 1);
                    self.push_node(TTAG_OPTIONAL, c)
                }
                TermData::Pointer(inner) => {
                    let c = self.encode_term(inner, depth + 1);
                    self.push_node(TTAG_POINTER, c)
                }
                TermData::Lift(inner) => {
                    let c = self.encode_term(inner, depth + 1);
                    self.push_node(TTAG_LIFT, c)
                }
                TermData::ComptimeFunction(inner) => {
                    let c = self.encode_term(inner, depth + 1);
                    self.push_node(TTAG_COMPTIME_FN, c)
                }
                TermData::UnsafeFunction(inner) => {
                    let c = self.encode_term(inner, depth + 1);
                    self.push_node(TTAG_UNSAFE_FN, c)
                }
                TermData::PureFunction(inner) => {
                    let c = self.encode_term(inner, depth + 1);
                    self.push_node(TTAG_PURE_FN, c)
                }
                TermData::AbiFunction {
                    abi,
                    variadic,
                    inner,
                } => {
                    let c = self.encode_term(inner, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    let flags = (abi as u32) | ((variadic as u32) << 8);
                    self.builder.term_extra.push(flags);
                    self.builder.term_extra.push(c);
                    self.push_node(TTAG_ABI_FN, off)
                }
                TermData::NormalFormFunction {
                    inner,
                    collector_index,
                } => {
                    let c = self.encode_term(inner, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(c);
                    self.builder
                        .term_extra
                        .push(collector_index.map_or(u32::MAX, |v| v));
                    self.push_node(TTAG_NF_FN, off)
                }
                TermData::Nominal { decl, args } => {
                    let disk_decl = self.encode_decl_ref(decl);
                    let encoded_args: Vec<u32> = args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(disk_decl);
                    self.builder.term_extra.push(encoded_args.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_args);
                    self.push_node(TTAG_NOMINAL, off)
                }
                TermData::TraitObject { interface, args } => {
                    let disk_decl = self.encode_decl_ref(interface);
                    let encoded_args: Vec<u32> = args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(disk_decl);
                    self.builder.term_extra.push(encoded_args.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_args);
                    self.push_node(TTAG_TRAIT_OBJ, off)
                }
                TermData::RefinedTrait {
                    base,
                    interface,
                    args,
                } => {
                    let disk_base = self.encode_term(base, depth + 1);
                    let disk_decl = self.encode_decl_ref(interface);
                    let encoded_args: Vec<u32> = args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(disk_base);
                    self.builder.term_extra.push(disk_decl);
                    self.builder.term_extra.push(encoded_args.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_args);
                    self.push_node(TTAG_REFINED_TRAIT, off)
                }
                TermData::RefinedCallback { base, guarantees } => {
                    let disk_base = self.encode_term(base, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(disk_base);
                    self.builder.term_extra.push(guarantees as u32);
                    self.push_node(TTAG_REFINED_CALLBACK, off)
                }
                TermData::NormalForm { head, sort, args } => {
                    let disk_decl = self.encode_decl_ref(head);
                    let encoded_args: Vec<u32> = args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(disk_decl);
                    self.builder.term_extra.push(sort as u32);
                    self.builder.term_extra.push(encoded_args.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_args);
                    self.push_node(TTAG_NORMAL_FORM, off)
                }
                TermData::Function { params, result } => {
                    let res = self.encode_term(result, depth + 1);
                    let mut encoded_params = Vec::with_capacity(params.len() * 2);
                    for p in &params {
                        let pty = self.encode_term(p.ty, depth + 1);
                        encoded_params.push(pty);
                        encoded_params.push(p.sort as u32);
                    }
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(res);
                    self.builder.term_extra.push(params.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_params);
                    self.push_node(TTAG_FUNCTION, off)
                }
                TermData::ErrorResult { errors, result } => {
                    let res = self.encode_term(result, depth + 1);
                    let encoded_errs: Vec<u32> = errors
                        .iter()
                        .map(|&e| self.encode_term(e, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(res);
                    self.builder.term_extra.push(encoded_errs.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_errs);
                    self.push_node(TTAG_ERROR_RESULT, off)
                }
                TermData::DeferredErrorResult { errors, result } => {
                    let errs = self.encode_term(errors, depth + 1);
                    let res = self.encode_term(result, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(errs);
                    self.builder.term_extra.push(res);
                    self.push_node(TTAG_DEFERRED_ERROR, off)
                }
                TermData::Computation { effects, result } => {
                    let res = self.encode_term(result, depth + 1);
                    let mut encoded_effs = Vec::new();
                    for eff in &effects {
                        let d = self.encode_decl_ref(eff.decl);
                        let args: Vec<u32> = eff
                            .args
                            .iter()
                            .map(|&a| self.encode_term(a, depth + 1))
                            .collect();
                        encoded_effs.push(d);
                        encoded_effs.push(eff.layer);
                        encoded_effs.push(args.len() as u32);
                        encoded_effs.extend_from_slice(&args);
                    }
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(res);
                    self.builder.term_extra.push(effects.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_effs);
                    self.push_node(TTAG_COMPUTATION_LAYERED, off)
                }
                TermData::Tuple(elems) => {
                    let encoded: Vec<u32> = elems
                        .iter()
                        .map(|&e| self.encode_term(e, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(encoded.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded);
                    self.push_node(TTAG_TUPLE, off)
                }
                TermData::Bound {
                    depth: bd,
                    index,
                    sort,
                } => {
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(bd);
                    self.builder.term_extra.push(index);
                    self.builder.term_extra.push(sort as u32);
                    self.push_node(TTAG_BOUND, off)
                }
                TermData::Rigid { decl, sort } => {
                    let disk_decl = self.encode_decl_ref(decl);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(disk_decl);
                    self.builder.term_extra.push(sort as u32);
                    self.push_node(TTAG_RIGID, off)
                }
                TermData::Hole { index, sort } => {
                    let packed = ((index as u32) << 8) | (sort as u32);
                    self.push_node(TTAG_HOLE, packed)
                }
                TermData::ValUnit => self.push_node(TTAG_VAL_UNIT, 0),
                TermData::ValBool(b) => self.push_node(TTAG_VAL_BOOL, b as u32),
                TermData::ValInt(big) => {
                    if let Some(v) = big.to_i32() {
                        self.push_node(TTAG_VAL_INT_I32, v as u32)
                    } else {
                        let off = self.builder.term_extra.len() as u32;
                        self.builder.term_extra.push(big.negative as u32);
                        self.builder.term_extra.push(big.limbs.len() as u32);
                        self.builder.term_extra.extend_from_slice(&big.limbs);
                        self.push_node(TTAG_VAL_INT_BIG, off)
                    }
                }
                TermData::ValString(sym) => {
                    let str_idx = self.encode_sym(sym);
                    self.push_node(TTAG_VAL_STRING, str_idx)
                }
                TermData::ValSymbol(sym) => {
                    let str_idx = self.encode_sym(sym);
                    self.push_node(TTAG_VAL_SYMBOL, str_idx)
                }
                TermData::ValFunction { decl, args } => {
                    let disk_decl = self.encode_decl_ref(decl);
                    let encoded_args: Vec<u32> = args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(disk_decl);
                    self.builder.term_extra.push(encoded_args.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded_args);
                    self.push_node(TTAG_VAL_FUNCTION, off)
                }
                TermData::RuntimeGlobal(gid) => {
                    let origin = self
                        .fcu
                        .runtime_origins
                        .origin(gid)
                        .unwrap_or(GlobalRuntimeOrigin::DefaultAllocator);
                    let off = self.builder.term_extra.len() as u32;
                    match origin {
                        GlobalRuntimeOrigin::DefaultAllocator => {
                            self.builder.term_extra.push(0);
                        }
                        GlobalRuntimeOrigin::StaticAddr(d) => {
                            let dd = self.encode_decl_ref(d);
                            self.builder.term_extra.push(1);
                            self.builder.term_extra.push(dd);
                        }
                        GlobalRuntimeOrigin::ConstAddr { decl, ty } => {
                            let dd = self.encode_decl_ref(decl);
                            let t = self.encode_term(ty, depth + 1);
                            self.builder.term_extra.push(2);
                            self.builder.term_extra.push(dd);
                            self.builder.term_extra.push(t);
                        }
                    }
                    self.push_node(TTAG_RUNTIME_GLOBAL, off)
                }
                TermData::ComptimeCall {
                    decl,
                    ty,
                    type_args,
                    args,
                } => {
                    let dd = self.encode_decl_ref(decl);
                    let ty_i = self.encode_term(ty, depth + 1);
                    let ta: Vec<u32> = type_args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let av: Vec<u32> = args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(dd);
                    self.builder.term_extra.push(ty_i);
                    self.builder.term_extra.push(ta.len() as u32);
                    self.builder.term_extra.extend_from_slice(&ta);
                    self.builder.term_extra.push(av.len() as u32);
                    self.builder.term_extra.extend_from_slice(&av);
                    self.push_node(TTAG_COMPTIME_CALL, off)
                }
                TermData::FieldType { subject, field } => {
                    let s = self.encode_term(subject, depth + 1);
                    let f = self.encode_term(field, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(s);
                    self.builder.term_extra.push(f);
                    self.push_node(TTAG_FIELD_TYPE, off)
                }
                TermData::Record(fields) => {
                    let mut pairs = Vec::with_capacity(fields.len() * 2);
                    for (sym, fty) in fields {
                        pairs.push(self.encode_sym(sym));
                        pairs.push(self.encode_term(fty, depth + 1));
                    }
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push((pairs.len() / 2) as u32);
                    self.builder.term_extra.extend_from_slice(&pairs);
                    self.push_node(TTAG_RECORD, off)
                }
                TermData::ValTuple(elems) => {
                    let encoded: Vec<u32> = elems
                        .iter()
                        .map(|&e| self.encode_term(e, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(encoded.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded);
                    self.push_node(TTAG_VAL_TUPLE, off)
                }
                TermData::ValNominal {
                    ty,
                    variant,
                    fields,
                } => {
                    let ty_i = self.encode_term(ty, depth + 1);
                    let ef: Vec<u32> = fields
                        .iter()
                        .map(|&f| self.encode_term(f, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(ty_i);
                    self.builder
                        .term_extra
                        .push(variant.map_or(u32::MAX, |v| v));
                    self.builder.term_extra.push(ef.len() as u32);
                    self.builder.term_extra.extend_from_slice(&ef);
                    self.push_node(TTAG_VAL_NOMINAL, off)
                }
                TermData::ValChar(c) => self.push_node(TTAG_VAL_CHAR, c as u32),
                TermData::ValFloat16(bits) => self.push_node(TTAG_VAL_FLOAT16, u32::from(bits)),
                TermData::ValBFloat16(bits) => self.push_node(TTAG_VAL_BFLOAT16, u32::from(bits)),
                TermData::ValFloat32(bits) => self.push_node(TTAG_VAL_FLOAT32, bits),
                TermData::ValFloat64(bits) => {
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(bits as u32);
                    self.builder.term_extra.push((bits >> 32) as u32);
                    self.push_node(TTAG_VAL_FLOAT64, off)
                }
                TermData::Closure {
                    environment,
                    signature,
                } => {
                    let sig_i = self.encode_term(signature, depth + 1);
                    let env: Vec<u32> = environment
                        .iter()
                        .map(|&e| self.encode_term(e, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(sig_i);
                    self.builder.term_extra.push(env.len() as u32);
                    self.builder.term_extra.extend_from_slice(&env);
                    self.push_node(TTAG_CLOSURE, off)
                }
                TermData::ContextualClosure { context, signature } => {
                    let c = self.encode_term(context, depth + 1);
                    let s = self.encode_term(signature, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(c);
                    self.builder.term_extra.push(s);
                    self.push_node(TTAG_CONTEXTUAL_CLOSURE, off)
                }
                TermData::CodeExpr { context, result } => {
                    let is_unsafe = self.fcu.pool.is_code_expr_unsafe(term);
                    let r = self.encode_term(result, depth + 1);
                    let mut pairs = Vec::with_capacity(context.len() * 2);
                    for (sym, cty) in context {
                        pairs.push(self.encode_sym(sym));
                        pairs.push(self.encode_term(cty, depth + 1));
                    }
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(r);
                    let len_word = ((pairs.len() / 2) as u32) | if is_unsafe { 1 << 31 } else { 0 };
                    self.builder.term_extra.push(len_word);
                    self.builder.term_extra.extend_from_slice(&pairs);
                    self.push_node(TTAG_CODE_EXPR, off)
                }
                TermData::CodePattern { subject, context } => {
                    let s = self.encode_term(subject, depth + 1);
                    let mut pairs = Vec::with_capacity(context.len() * 2);
                    for (sym, cty) in context {
                        pairs.push(self.encode_sym(sym));
                        pairs.push(self.encode_term(cty, depth + 1));
                    }
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(s);
                    self.builder.term_extra.push((pairs.len() / 2) as u32);
                    self.builder.term_extra.extend_from_slice(&pairs);
                    self.push_node(TTAG_CODE_PATTERN, off)
                }
                TermData::AssociatedType {
                    interface,
                    member,
                    subject,
                    args,
                } => {
                    let i_d = self.encode_decl_ref(interface);
                    let m_d = self.encode_decl_ref(member);
                    let s = self.encode_term(subject, depth + 1);
                    let av: Vec<u32> = args
                        .iter()
                        .map(|&a| self.encode_term(a, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(i_d);
                    self.builder.term_extra.push(m_d);
                    self.builder.term_extra.push(s);
                    self.builder.term_extra.push(av.len() as u32);
                    self.builder.term_extra.extend_from_slice(&av);
                    self.push_node(TTAG_ASSOC_TYPE, off)
                }
                TermData::VariantFieldType {
                    subject,
                    variant,
                    field,
                } => {
                    let s = self.encode_term(subject, depth + 1);
                    let v = self.encode_term(variant, depth + 1);
                    let f = self.encode_term(field, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(s);
                    self.builder.term_extra.push(v);
                    self.builder.term_extra.push(f);
                    self.push_node(TTAG_VARIANT_FIELD_TYPE, off)
                }
                TermData::RuntimeField { base, field_index } => {
                    let b = self.encode_term(base, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(b);
                    self.builder.term_extra.push(field_index);
                    self.push_node(TTAG_RUNTIME_FIELD, off)
                }
                TermData::ValOptional { ty, value } => {
                    let t = self.encode_term(ty, depth + 1);
                    let v = value.map_or(u32::MAX, |vv| self.encode_term(vv, depth + 1));
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(t);
                    self.builder.term_extra.push(v);
                    self.push_node(TTAG_VAL_OPTIONAL, off)
                }
                TermData::ValError { ty, label, value } => {
                    let t = self.encode_term(ty, depth + 1);
                    let l = label.map_or(u32::MAX, |ll| self.encode_term(ll, depth + 1));
                    let v = self.encode_term(value, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(t);
                    self.builder.term_extra.push(l);
                    self.builder.term_extra.push(v);
                    self.push_node(TTAG_VAL_ERROR, off)
                }
                TermData::ValListConcat { ty, parts } => {
                    let t = self.encode_term(ty, depth + 1);
                    let ps: Vec<u32> = parts
                        .iter()
                        .map(|&p| self.encode_term(p, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(t);
                    self.builder.term_extra.push(ps.len() as u32);
                    self.builder.term_extra.extend_from_slice(&ps);
                    self.push_node(TTAG_VAL_LIST_CONCAT, off)
                }
                TermData::ValRecord(fields) => {
                    if let Some(typed) = self.fcu.pool.view_typed_record(term) {
                        let mut triples = Vec::with_capacity(typed.len() * 3);
                        for (sym, fty, fv) in typed {
                            triples.push(self.encode_sym(sym));
                            triples.push(self.encode_term(fty, depth + 1));
                            triples.push(self.encode_term(fv, depth + 1));
                        }
                        let off = self.builder.term_extra.len() as u32;
                        self.builder.term_extra.push((triples.len() / 3) as u32);
                        self.builder.term_extra.extend_from_slice(&triples);
                        self.push_node(TTAG_VAL_TYPED_RECORD, off)
                    } else {
                        let mut pairs = Vec::with_capacity(fields.len() * 2);
                        for (sym, fv) in fields {
                            pairs.push(self.encode_sym(sym));
                            pairs.push(self.encode_term(fv, depth + 1));
                        }
                        let off = self.builder.term_extra.len() as u32;
                        self.builder.term_extra.push((pairs.len() / 2) as u32);
                        self.builder.term_extra.extend_from_slice(&pairs);
                        self.push_node(TTAG_VAL_RECORD, off)
                    }
                }
                TermData::ValBuiltinAttr { id, payload } => {
                    let ep = self.encode_term(payload, depth + 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(id.code());
                    self.builder.term_extra.push(ep);
                    self.push_node(TTAG_VAL_BUILTIN_ATTR, off)
                }
                TermData::ValBitVec(bv) => {
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(bv.width);
                    self.builder.term_extra.push(bv.words.len() as u32);
                    self.builder.term_extra.extend_from_slice(&bv.words);
                    self.push_node(TTAG_VAL_BITVEC, off)
                }
                TermData::ValDecimal(dec) => {
                    let digits = self.encode_sym(dec.digits);
                    let flags = u32::from(dec.negative) | (u32::from(dec.exp_negative) << 1);
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(digits);
                    self.builder.term_extra.push(flags);
                    self.builder.term_extra.push(dec.exp_limbs.len() as u32);
                    self.builder.term_extra.extend_from_slice(&dec.exp_limbs);
                    self.push_node(TTAG_VAL_DECIMAL, off)
                }
                TermData::ClosureContextValue(elems) => {
                    let encoded: Vec<u32> = elems
                        .iter()
                        .map(|&e| self.encode_term(e, depth + 1))
                        .collect();
                    let off = self.builder.term_extra.len() as u32;
                    self.builder.term_extra.push(encoded.len() as u32);
                    self.builder.term_extra.extend_from_slice(&encoded);
                    self.push_node(TTAG_CLOSURE_CTX_VAL, off)
                }
                _ => self.push_node(TTAG_ANY, TermId::ANY_TYPE.0),
            }
        };
        self.term_memo.insert(term, idx);
        idx
    }
}

fn decode_sort(raw: u32) -> Sort {
    Sort::from_u8(raw as u8).unwrap_or(Sort::Type)
}

fn decode_flimg_term_table(
    flimg: &MappedFlimg,
    str_pool: fcu::FlimgStringPool<'_>,
    pool: &SemanticPool,
    runtime_origins: &GlobalRuntimeOrigins,
    sym_cache: &mut [OptSymId],
) -> Result<Vec<TermId>, FlimgError> {
    let (tags, data, extra, _structural_end) = flimg.term_section()?;
    let n = tags.len();
    let mut decoded = vec![TermId::ANY_TYPE; n];

    for i in 0..n {
        let tag = tags[i].0;
        let d = data[i];
        let term = match tag {
            TTAG_PREINTERNED => TermId(d),
            TTAG_SIZED_INT => {
                let Some(p @ Primitive::SizedInt { .. }) = Primitive::from_fixed_id(d) else {
                    return Err(FlimgError::CorruptSection("invalid integer primitive"));
                };
                pool.intern_term(ThreadId::MAIN, &TermKey::Primitive(p))
            }
            TTAG_BITVEC => {
                pool.intern_term(ThreadId::MAIN, &TermKey::Primitive(Primitive::BitVec(d)))
            }
            TTAG_DOMAIN_MARKER => {
                let dm = DomainMarker::from_u32(d).unwrap_or(DomainMarker::Any);
                dm.preinterned_term_id()
            }
            TTAG_OPTIONAL => {
                let inner = decoded.get(d as usize).copied().unwrap_or(TermId::ANY_TYPE);
                pool.intern_term(ThreadId::MAIN, &TermKey::Optional(inner))
            }
            TTAG_POINTER => {
                let inner = decoded.get(d as usize).copied().unwrap_or(TermId::ANY_TYPE);
                pool.intern_term(ThreadId::MAIN, &TermKey::Pointer(inner))
            }
            TTAG_LIFT => {
                let inner = decoded.get(d as usize).copied().unwrap_or(TermId::ANY_TYPE);
                pool.intern_term(ThreadId::MAIN, &TermKey::Lift(inner))
            }
            TTAG_COMPTIME_FN => {
                let inner = decoded.get(d as usize).copied().unwrap_or(TermId::ANY_TYPE);
                pool.intern_term(ThreadId::MAIN, &TermKey::ComptimeFunction(inner))
            }
            TTAG_UNSAFE_FN => {
                let inner = decoded.get(d as usize).copied().unwrap_or(TermId::ANY_TYPE);
                pool.intern_term(ThreadId::MAIN, &TermKey::UnsafeFunction(inner))
            }
            TTAG_PURE_FN => {
                let inner = decoded.get(d as usize).copied().unwrap_or(TermId::ANY_TYPE);
                pool.intern_term(ThreadId::MAIN, &TermKey::PureFunction(inner))
            }
            TTAG_ABI_FN => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let flags = extra[off];
                    let abi = semantic_pool::AbiKind::from_u8((flags & 0xFF) as u8)
                        .unwrap_or(semantic_pool::AbiKind::C);
                    let variadic = ((flags >> 8) & 1) != 0;
                    let inner = decoded
                        .get(extra[off + 1] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::AbiFunction {
                            abi,
                            variadic,
                            inner,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_NF_FN => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let inner = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let collector_index = (extra[off + 1] != u32::MAX).then_some(extra[off + 1]);
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::NormalFormFunction {
                            inner,
                            collector_index,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_NOMINAL => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let decl = flimg.resolve_disk_decl(extra[off]);
                    let len = extra[off + 1] as usize;
                    let mut args = Vec::with_capacity(len);
                    for j in 0..len {
                        let a = extra
                            .get(off + 2 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        args.push(a);
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::Nominal { decl, args: &args })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_TRAIT_OBJ => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let interface = flimg.resolve_disk_decl(extra[off]);
                    let len = extra[off + 1] as usize;
                    let mut args = Vec::with_capacity(len);
                    for j in 0..len {
                        let a = extra
                            .get(off + 2 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        args.push(a);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::TraitObject {
                            interface,
                            args: &args,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_REFINED_TRAIT => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    let base = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let interface = flimg.resolve_disk_decl(extra[off + 1]);
                    let len = extra[off + 2] as usize;
                    let mut args = Vec::with_capacity(len);
                    for j in 0..len {
                        let a = extra
                            .get(off + 3 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        args.push(a);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::RefinedTrait {
                            base,
                            interface,
                            args: &args,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_REFINED_CALLBACK => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let base = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let guarantees = extra[off + 1] as u8;
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::RefinedCallback { base, guarantees },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_NORMAL_FORM => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    let head = flimg.resolve_disk_decl(extra[off]);
                    let sort = decode_sort(extra[off + 1]);
                    let len = extra[off + 2] as usize;
                    let mut args = Vec::with_capacity(len);
                    for j in 0..len {
                        let a = extra
                            .get(off + 3 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        args.push(a);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::NormalForm {
                            head,
                            sort,
                            args: &args,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_FUNCTION => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let result = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::VOID);
                    let len = extra[off + 1] as usize;
                    let mut params = Vec::with_capacity(len);
                    for j in 0..len {
                        let base = off + 2 + j * 2;
                        let ty = extra
                            .get(base)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        let sort = extra
                            .get(base + 1)
                            .copied()
                            .map_or(Sort::Runtime, decode_sort);
                        params.push(ParamSpec { ty, sort });
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::Function {
                            params: &params,
                            result,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_ERROR_RESULT => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let result = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::VOID);
                    let len = extra[off + 1] as usize;
                    let mut errors = Vec::with_capacity(len);
                    for j in 0..len {
                        let e = extra
                            .get(off + 2 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        errors.push(e);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::ErrorResult {
                            errors: &errors,
                            result,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_DEFERRED_ERROR => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let errors = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::EMPTY_ROW);
                    let result = decoded
                        .get(extra[off + 1] as usize)
                        .copied()
                        .unwrap_or(TermId::VOID);
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::DeferredErrorResult { errors, result },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_COMPUTATION => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let result = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::VOID);
                    let eff_count = extra[off + 1] as usize;
                    let mut cur = off + 2;
                    let mut arg_vecs: Vec<(DeclId, Vec<TermId>)> = Vec::with_capacity(eff_count);
                    for _ in 0..eff_count {
                        if cur + 2 > extra.len() {
                            break;
                        }
                        let decl = flimg.resolve_disk_decl(extra[cur]);
                        let alen = extra[cur + 1] as usize;
                        cur += 2;
                        let mut args = Vec::with_capacity(alen);
                        for j in 0..alen {
                            let a = extra
                                .get(cur + j)
                                .and_then(|&idx| decoded.get(idx as usize).copied())
                                .unwrap_or(TermId::ANY_TYPE);
                            args.push(a);
                        }
                        cur += alen;
                        arg_vecs.push((decl, args));
                    }
                    let eff_refs: Vec<EffectOpRef<'_>> = arg_vecs
                        .iter()
                        .map(|(decl, args)| EffectOpRef { decl: *decl, args })
                        .collect();
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::Computation {
                            effects: &eff_refs,
                            result,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_COMPUTATION_LAYERED => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let result = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let op_count = extra[off + 1] as usize;
                    let mut cur = off + 2;
                    let mut arg_vecs: Vec<(DeclId, u32, Vec<TermId>)> =
                        Vec::with_capacity(op_count);
                    for _ in 0..op_count {
                        if cur + 3 > extra.len() {
                            break;
                        }
                        let decl = flimg.resolve_disk_decl(extra[cur]);
                        let layer = extra[cur + 1];
                        let alen = extra[cur + 2] as usize;
                        cur += 3;
                        let mut args = Vec::with_capacity(alen);
                        for j in 0..alen {
                            let a = extra
                                .get(cur + j)
                                .and_then(|&idx| decoded.get(idx as usize).copied())
                                .unwrap_or(TermId::ANY_TYPE);
                            args.push(a);
                        }
                        cur += alen;
                        arg_vecs.push((decl, layer, args));
                    }
                    let eff_refs: Vec<(EffectOpRef<'_>, u32)> = arg_vecs
                        .iter()
                        .map(|(decl, layer, args)| (EffectOpRef { decl: *decl, args }, *layer))
                        .collect();
                    pool.intern_computation_layered(ThreadId::MAIN, &eff_refs, result)
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_TUPLE => {
                let off = d as usize;
                if off < extra.len() {
                    let len = extra[off] as usize;
                    let mut elems = Vec::with_capacity(len);
                    for j in 0..len {
                        let e = extra
                            .get(off + 1 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        elems.push(e);
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::Tuple(&elems))
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_BOUND => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::Bound {
                            depth: extra[off],
                            index: extra[off + 1],
                            sort: decode_sort(extra[off + 2]),
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_RIGID => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::Rigid {
                            decl: flimg.resolve_disk_decl(extra[off]),
                            sort: decode_sort(extra[off + 1]),
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_HOLE => pool.intern_term(
                ThreadId::MAIN,
                &TermKey::Hole {
                    index: (d >> 8) as u16,
                    sort: decode_sort(d & 0xFF),
                },
            ),
            TTAG_VAL_UNIT => TermId::VAL_UNIT,
            TTAG_VAL_BOOL => {
                if d != 0 {
                    TermId::VAL_TRUE
                } else {
                    TermId::VAL_FALSE
                }
            }
            TTAG_VAL_INT_I32 => pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(d as i32)),
            TTAG_VAL_INT_BIG => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let negative = extra[off] != 0;
                    let len = extra[off + 1] as usize;
                    let limbs = if off + 2 + len <= extra.len() {
                        &extra[off + 2..off + 2 + len]
                    } else {
                        &[]
                    };
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValIntBig { negative, limbs })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_STRING => {
                let sym = intern_flimg_str(str_pool, pool, sym_cache, d);
                pool.intern_term(ThreadId::MAIN, &TermKey::ValString(sym))
            }
            TTAG_VAL_SYMBOL => {
                let sym = intern_flimg_str(str_pool, pool, sym_cache, d);
                pool.intern_term(ThreadId::MAIN, &TermKey::ValSymbol(sym))
            }
            TTAG_VAL_FUNCTION => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let decl = flimg.resolve_disk_decl(extra[off]);
                    let len = extra[off + 1] as usize;
                    let mut args = Vec::with_capacity(len);
                    for j in 0..len {
                        let a = extra
                            .get(off + 2 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        args.push(a);
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValFunction { decl, args: &args })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_RUNTIME_GLOBAL => {
                let off = d as usize;
                let origin = match extra.get(off).copied().unwrap_or(0) {
                    1 if off + 2 <= extra.len() => {
                        GlobalRuntimeOrigin::StaticAddr(flimg.resolve_disk_decl(extra[off + 1]))
                    }
                    2 if off + 3 <= extra.len() => GlobalRuntimeOrigin::ConstAddr {
                        decl: flimg.resolve_disk_decl(extra[off + 1]),
                        ty: decoded
                            .get(extra[off + 2] as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE),
                    },
                    _ => GlobalRuntimeOrigin::DefaultAllocator,
                };
                let gid = runtime_origins.get_or_intern(origin);
                pool.intern_term(ThreadId::MAIN, &TermKey::RuntimeGlobal(gid))
            }
            TTAG_COMPTIME_CALL => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    let decl = flimg.resolve_disk_decl(extra[off]);
                    let ty = decoded
                        .get(extra[off + 1] as usize)
                        .copied()
                        .unwrap_or(TermId::TYPE);
                    let ta_len = extra[off + 2] as usize;
                    let mut cur = off + 3;
                    let mut type_args = Vec::with_capacity(ta_len);
                    for _ in 0..ta_len {
                        let a = extra
                            .get(cur)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        type_args.push(a);
                        cur += 1;
                    }
                    let a_len = extra.get(cur).copied().unwrap_or(0) as usize;
                    cur += 1;
                    let mut args = Vec::with_capacity(a_len);
                    for _ in 0..a_len {
                        let a = extra
                            .get(cur)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        args.push(a);
                        cur += 1;
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::ComptimeCall {
                            decl,
                            ty,
                            type_args: &type_args,
                            args: &args,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_FIELD_TYPE => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let subject = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let field = decoded
                        .get(extra[off + 1] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    pool.intern_term(ThreadId::MAIN, &TermKey::FieldType { subject, field })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_RECORD => {
                let off = d as usize;
                if off < extra.len() {
                    let len = extra[off] as usize;
                    let mut fields = Vec::with_capacity(len);
                    for j in 0..len {
                        let base = off + 1 + j * 2;
                        if base + 1 >= extra.len() {
                            break;
                        }
                        let sym = intern_flimg_str(str_pool, pool, sym_cache, extra[base]);
                        let fty = decoded
                            .get(extra[base + 1] as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        fields.push((sym, fty));
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::Record(&fields))
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_TUPLE => {
                let off = d as usize;
                if off < extra.len() {
                    let len = extra[off] as usize;
                    let mut elems = Vec::with_capacity(len);
                    for j in 0..len {
                        let e = extra
                            .get(off + 1 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        elems.push(e);
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValTuple(&elems))
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_NOMINAL => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    let ty = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let variant = (extra[off + 1] != u32::MAX).then_some(extra[off + 1]);
                    let len = extra[off + 2] as usize;
                    let mut fields = Vec::with_capacity(len);
                    for j in 0..len {
                        let f = extra
                            .get(off + 3 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        fields.push(f);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::ValNominal {
                            ty,
                            variant,
                            fields: &fields,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_CHAR => {
                let c = char::from_u32(d).unwrap_or('\0');
                pool.intern_term(ThreadId::MAIN, &TermKey::ValChar(c))
            }
            TTAG_VAL_FLOAT16 => pool.intern_term(ThreadId::MAIN, &TermKey::ValFloat16(d as u16)),
            TTAG_VAL_BFLOAT16 => pool.intern_term(ThreadId::MAIN, &TermKey::ValBFloat16(d as u16)),
            TTAG_VAL_FLOAT32 => pool.intern_term(ThreadId::MAIN, &TermKey::ValFloat32(d)),
            TTAG_VAL_FLOAT64 => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let bits = (extra[off] as u64) | ((extra[off + 1] as u64) << 32);
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValFloat64(bits))
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_CLOSURE => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let signature = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let len = extra[off + 1] as usize;
                    let mut env = Vec::with_capacity(len);
                    for j in 0..len {
                        let e = extra
                            .get(off + 2 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        env.push(e);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::Closure {
                            environment: &env,
                            signature,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_CONTEXTUAL_CLOSURE => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let context = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let signature = decoded
                        .get(extra[off + 1] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::ContextualClosure { context, signature },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_CODE_EXPR => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let result = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let len_word = extra[off + 1];
                    let is_unsafe = (len_word & (1 << 31)) != 0;
                    let len = (len_word & !(1 << 31)) as usize;
                    let mut context = Vec::with_capacity(len);
                    for j in 0..len {
                        let base = off + 2 + j * 2;
                        if base + 1 >= extra.len() {
                            break;
                        }
                        let sym = intern_flimg_str(str_pool, pool, sym_cache, extra[base]);
                        let cty = decoded
                            .get(extra[base + 1] as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        context.push((sym, cty));
                    }
                    pool.intern_code_expr(ThreadId::MAIN, &context, result, is_unsafe)
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_CODE_PATTERN => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let subject = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let len = extra[off + 1] as usize;
                    let mut context = Vec::with_capacity(len);
                    for j in 0..len {
                        let base = off + 2 + j * 2;
                        if base + 1 >= extra.len() {
                            break;
                        }
                        let sym = intern_flimg_str(str_pool, pool, sym_cache, extra[base]);
                        let cty = decoded
                            .get(extra[base + 1] as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        context.push((sym, cty));
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::CodePattern {
                            subject,
                            context: &context,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_ASSOC_TYPE => {
                let off = d as usize;
                if off + 4 <= extra.len() {
                    let interface = flimg.resolve_disk_decl(extra[off]);
                    let member = flimg.resolve_disk_decl(extra[off + 1]);
                    let subject = decoded
                        .get(extra[off + 2] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let len = extra[off + 3] as usize;
                    let mut args = Vec::with_capacity(len);
                    for j in 0..len {
                        let a = extra
                            .get(off + 4 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        args.push(a);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::AssociatedType {
                            interface,
                            member,
                            subject,
                            args: &args,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VARIANT_FIELD_TYPE => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    let subject = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let variant = decoded
                        .get(extra[off + 1] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let field = decoded
                        .get(extra[off + 2] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::VariantFieldType {
                            subject,
                            variant,
                            field,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_RUNTIME_FIELD => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let base = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::RuntimeField {
                            base,
                            field_index: extra[off + 1],
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_OPTIONAL => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let ty = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let value = if extra[off + 1] == u32::MAX {
                        None
                    } else {
                        Some(
                            decoded
                                .get(extra[off + 1] as usize)
                                .copied()
                                .unwrap_or(TermId::ANY_TYPE),
                        )
                    };
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValOptional { ty, value })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_ERROR => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    let ty = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let label = if extra[off + 1] == u32::MAX {
                        None
                    } else {
                        Some(
                            decoded
                                .get(extra[off + 1] as usize)
                                .copied()
                                .unwrap_or(TermId::ANY_TYPE),
                        )
                    };
                    let value = decoded
                        .get(extra[off + 2] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValError { ty, label, value })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_LIST_CONCAT => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let ty = decoded
                        .get(extra[off] as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE);
                    let len = extra[off + 1] as usize;
                    let mut parts = Vec::with_capacity(len);
                    for j in 0..len {
                        let p = extra
                            .get(off + 2 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        parts.push(p);
                    }
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::ValListConcat { ty, parts: &parts },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_RECORD => {
                let off = d as usize;
                if off < extra.len() {
                    let len = extra[off] as usize;
                    let mut fields = Vec::with_capacity(len);
                    for j in 0..len {
                        let base = off + 1 + j * 2;
                        if base + 1 >= extra.len() {
                            break;
                        }
                        let sym = intern_flimg_str(str_pool, pool, sym_cache, extra[base]);
                        let fv = decoded
                            .get(extra[base + 1] as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        fields.push((sym, fv));
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValRecord(&fields))
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_TYPED_RECORD => {
                let off = d as usize;
                if off < extra.len() {
                    let len = extra[off] as usize;
                    let mut fields = Vec::with_capacity(len);
                    for j in 0..len {
                        let base = off + 1 + j * 3;
                        if base + 2 >= extra.len() {
                            break;
                        }
                        let sym = intern_flimg_str(str_pool, pool, sym_cache, extra[base]);
                        let fty = decoded
                            .get(extra[base + 1] as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        let fv = decoded
                            .get(extra[base + 2] as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        fields.push((sym, fty, fv));
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValTypedRecord(&fields))
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_BUILTIN_ATTR => {
                let off = d as usize;
                if off + 1 < extra.len()
                    && let Some(id) = fcu::BuiltinAttrId::from_code(extra[off])
                {
                    let payload = decoded
                        .get(extra[off + 1] as usize)
                        .copied()
                        .unwrap_or(TermId::UNIT);
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValBuiltinAttr { id, payload })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_BITVEC => {
                let off = d as usize;
                if off + 2 <= extra.len() {
                    let width = extra[off];
                    let len = extra[off + 1] as usize;
                    let words = if off + 2 + len <= extra.len() {
                        &extra[off + 2..off + 2 + len]
                    } else {
                        &[]
                    };
                    pool.intern_term(ThreadId::MAIN, &TermKey::ValBitVec { width, words })
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_VAL_DECIMAL => {
                let off = d as usize;
                if off + 3 <= extra.len() {
                    let digits = intern_flimg_str(str_pool, pool, sym_cache, extra[off]);
                    let flags = extra[off + 1];
                    let negative = (flags & 1) != 0;
                    let exp_negative = (flags & 2) != 0;
                    let len = extra[off + 2] as usize;
                    let exp_limbs = if off + 3 + len <= extra.len() {
                        &extra[off + 3..off + 3 + len]
                    } else {
                        &[]
                    };
                    pool.intern_term(
                        ThreadId::MAIN,
                        &TermKey::ValDecimal {
                            digits,
                            negative,
                            exp_negative,
                            exp_limbs,
                        },
                    )
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_CLOSURE_CTX_VAL => {
                let off = d as usize;
                if off < extra.len() {
                    let len = extra[off] as usize;
                    let mut elems = Vec::with_capacity(len);
                    for j in 0..len {
                        let e = extra
                            .get(off + 1 + j)
                            .and_then(|&idx| decoded.get(idx as usize).copied())
                            .unwrap_or(TermId::ANY_TYPE);
                        elems.push(e);
                    }
                    pool.intern_term(ThreadId::MAIN, &TermKey::ClosureContextValue(&elems))
                } else {
                    TermId::ANY_TYPE
                }
            }
            TTAG_ANY | _ => TermId::ANY_TYPE,
        };
        decoded[i] = term;
    }

    Ok(decoded)
}

// ── Binary Wire Helpers for `PKG_SEMANTIC_META_BLOB_KEY` (`FSM1`) ───────────

struct BlobWriter {
    buf: Vec<u8>,
}

impl BlobWriter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    #[inline]
    fn put_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    #[allow(dead_code)]
    fn put_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn put_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn put_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn put_param_decls(&mut self, enc: &mut TermFlimgEncoder<'_>, slice: ExtraSlice) {
        let params = decode_param_decls(&enc.fcu.pool, slice);
        self.put_u32(params.len() as u32);
        for p in params {
            self.put_u8(p.sort as u8);
            self.put_u32(enc.encode_term(p.domain, 0));
            let def_idx = if p.default_val == TermId::ANY_TYPE {
                u32::MAX
            } else {
                enc.encode_term(p.default_val, 0)
            };
            self.put_u32(def_idx);
            self.put_u32(enc.encode_opt_sym(p.name));
        }
    }

    fn put_term_slice(&mut self, enc: &mut TermFlimgEncoder<'_>, slice: ExtraSlice) {
        let words = enc.fcu.pool.extra_slice(slice);
        self.put_u32(words.len() as u32);
        for &w in words {
            self.put_u32(enc.encode_term(TermId(w), 0));
        }
    }

    fn put_raw_u32_slice(&mut self, pool: &SemanticPool, slice: ExtraSlice) {
        let words = pool.extra_slice(slice);
        self.put_u32(words.len() as u32);
        for &w in words {
            self.put_u32(w);
        }
    }

    fn put_decl_slice(&mut self, enc: &mut TermFlimgEncoder<'_>, slice: ExtraSlice) {
        let decls = decode_decl_slice(&enc.fcu.pool, slice);
        self.put_u32(decls.len() as u32);
        for d in decls {
            self.put_u32(enc.encode_decl_ref(d));
        }
    }

    fn put_phase_slice(&mut self, pool: &SemanticPool, slice: ExtraSlice) {
        let phases = decode_phase_slice(pool, slice);
        self.put_u32(phases.len() as u32);
        for p in phases {
            self.put_u8(p as u8);
        }
    }

    fn put_clauses(&mut self, enc: &mut TermFlimgEncoder<'_>, slice: ExtraSlice) {
        let items = decode_clauses(&enc.fcu.pool, slice);
        self.put_u32(items.len() as u32);
        for item in items {
            match item {
                ClauseItem::TraitArg(t) => {
                    self.put_u8(1);
                    self.put_u32(enc.encode_term(t, 0));
                }
                ClauseItem::TraitBound {
                    subject,
                    trait_id,
                    trait_args,
                } => {
                    self.put_u8(2);
                    self.put_u32(enc.encode_term(subject, 0));
                    self.put_u32(enc.encode_decl_ref(trait_id));
                    self.put_u32(trait_args.len() as u32);
                    for a in trait_args {
                        self.put_u32(enc.encode_term(a, 0));
                    }
                }
                ClauseItem::TypeEq { left, right } => {
                    self.put_u8(3);
                    self.put_u32(enc.encode_term(left, 0));
                    self.put_u32(enc.encode_term(right, 0));
                }
                ClauseItem::TypeNeq { left, right } => {
                    self.put_u8(4);
                    self.put_u32(enc.encode_term(left, 0));
                    self.put_u32(enc.encode_term(right, 0));
                }
                ClauseItem::Subtype { sub, sup } => {
                    self.put_u8(5);
                    self.put_u32(enc.encode_term(sub, 0));
                    self.put_u32(enc.encode_term(sup, 0));
                }
                ClauseItem::NotTraitBound {
                    subject,
                    trait_id,
                    trait_args,
                } => {
                    self.put_u8(6);
                    self.put_u32(enc.encode_term(subject, 0));
                    self.put_u32(enc.encode_decl_ref(trait_id));
                    self.put_u32(trait_args.len() as u32);
                    for a in trait_args {
                        self.put_u32(enc.encode_term(a, 0));
                    }
                }
                ClauseItem::ComptimePred { expr, expected } => {
                    self.put_u8(7);
                    self.put_u32(enc.encode_term(expr, 0));
                    self.put_u8(u8::from(expected));
                }
                ClauseItem::TypePred {
                    pred,
                    subject,
                    expected,
                } => {
                    self.put_u8(8);
                    let pred_str = enc.fcu.pool.sym_str(pred).to_string();
                    self.put_u32(enc.builder.intern_string(&pred_str));
                    self.put_u32(enc.encode_term(subject, 0));
                    self.put_u8(u8::from(expected));
                }
            }
        }
    }
}

struct BlobReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> BlobReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn get_u8(&mut self) -> Result<u8, FlimgError> {
        if self.pos >= self.bytes.len() {
            return Err(FlimgError::CorruptSection("FSM1 truncated u8"));
        }
        let v = self.bytes[self.pos];
        self.pos += 1;
        Ok(v)
    }

    #[allow(dead_code)]
    fn get_u16(&mut self) -> Result<u16, FlimgError> {
        if self.pos + 2 > self.bytes.len() {
            return Err(FlimgError::CorruptSection("FSM1 truncated u16"));
        }
        let v = u16::from_le_bytes([self.bytes[self.pos], self.bytes[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    fn get_u32(&mut self) -> Result<u32, FlimgError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(FlimgError::CorruptSection("FSM1 truncated u32"));
        }
        let v = u32::from_le_bytes([
            self.bytes[self.pos],
            self.bytes[self.pos + 1],
            self.bytes[self.pos + 2],
            self.bytes[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }

    fn get_u64(&mut self) -> Result<u64, FlimgError> {
        if self.pos + 8 > self.bytes.len() {
            return Err(FlimgError::CorruptSection("FSM1 truncated u64"));
        }
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&self.bytes[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_le_bytes(arr))
    }

    fn get_u32_vec(&mut self) -> Result<Vec<u32>, FlimgError> {
        let len = self.get_u32()? as usize;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.get_u32()?);
        }
        Ok(out)
    }

    fn get_u8_vec(&mut self) -> Result<Vec<u8>, FlimgError> {
        let len = self.get_u32()? as usize;
        if self.pos + len > self.bytes.len() {
            return Err(FlimgError::CorruptSection("FSM1 truncated u8 vec"));
        }
        let out = self.bytes[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(out)
    }

    fn get_raw_params(&mut self) -> Result<Vec<RawParamDecl>, FlimgError> {
        let len = self.get_u32()? as usize;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let sort = self.get_u8()?;
            let domain = self.get_u32()?;
            let default_val = self.get_u32()?;
            let name_str_idx = self.get_u32()?;
            out.push(RawParamDecl {
                sort,
                domain,
                default_val,
                name_str_idx,
            });
        }
        Ok(out)
    }

    fn get_raw_clauses(&mut self) -> Result<Vec<RawClause>, FlimgError> {
        let len = self.get_u32()? as usize;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let tag = self.get_u8()?;
            match tag {
                1 => out.push(RawClause::TraitArg(self.get_u32()?)),
                2 => {
                    let subject = self.get_u32()?;
                    let trait_disk = self.get_u32()?;
                    let args = self.get_u32_vec()?;
                    out.push(RawClause::TraitBound {
                        subject,
                        trait_disk,
                        args,
                    });
                }
                3 => out.push(RawClause::TypeEq(self.get_u32()?, self.get_u32()?)),
                4 => out.push(RawClause::TypeNeq(self.get_u32()?, self.get_u32()?)),
                5 => out.push(RawClause::Subtype(self.get_u32()?, self.get_u32()?)),
                6 => {
                    let subject = self.get_u32()?;
                    let trait_disk = self.get_u32()?;
                    let args = self.get_u32_vec()?;
                    out.push(RawClause::NotTraitBound {
                        subject,
                        trait_disk,
                        args,
                    });
                }
                7 => {
                    let expr = self.get_u32()?;
                    let expected = self.get_u8()? != 0;
                    out.push(RawClause::ComptimePred(expr, expected));
                }
                8 => {
                    let pred_str_idx = self.get_u32()?;
                    let subject = self.get_u32()?;
                    let expected = self.get_u8()? != 0;
                    out.push(RawClause::TypePred(pred_str_idx, subject, expected));
                }
                _ => return Err(FlimgError::CorruptSection("FSM1 invalid clause tag")),
            }
        }
        Ok(out)
    }
}

struct RawParamDecl {
    sort: u8,
    domain: u32,
    default_val: u32,
    name_str_idx: u32,
}

#[derive(PartialEq, Eq)]
enum RawClause {
    TraitArg(u32),
    TraitBound {
        subject: u32,
        trait_disk: u32,
        args: Vec<u32>,
    },
    TypeEq(u32, u32),
    TypeNeq(u32, u32),
    Subtype(u32, u32),
    NotTraitBound {
        subject: u32,
        trait_disk: u32,
        args: Vec<u32>,
    },
    ComptimePred(u32, bool),
    TypePred(u32, u32, bool),
}

enum RawNormalParams {
    Terms(Vec<u32>),
    ParamDecls(Vec<RawParamDecl>),
}

struct RawSigExtras {
    effect_catch_slot: Option<u32>,
    attrs_bits: u64,
    lexical_plan_id: u32,
    type_params: Vec<RawParamDecl>,
    normal_params: RawNormalParams,
    param_domains: Vec<u32>,
    capabilities: Vec<RawClause>,
    requirements: Vec<RawClause>,
    result_guarantees: Vec<u32>,
    defaults: Vec<u32>,
}

struct RawAliasRec {
    target_ty: u32,
    scope_disk: u32,
    is_abstract: bool,
}

struct RawNominalRec {
    kind: u8,
    packed_mode: u8,
    is_sized: bool,
    is_comptime_only: bool,
    align_override: u32,
    nf_result_ty: u32,
    type_params: Vec<RawParamDecl>,
    fields: Vec<(u32, u32)>,
    variants: Vec<(u32, u8, Vec<(u32, u32)>)>,
    is_volatile: bool,
    is_intrinsic_enum: bool,
    builtin_anchor: u32,
    volatile_fields: Vec<u32>,
    field_aligns: Vec<u32>,
    field_flags: Vec<u8>,
}

struct RawLayoutRec {
    size_bytes: u64,
    align_bytes: u64,
    bit_packed_valid: bool,
    is_formed_nullary: bool,
    field_offsets: Vec<u32>,
}

struct RawTraitRec {
    self_param: u32,
    type_params: Vec<RawParamDecl>,
    members: Vec<u32>,
    member_phases: Vec<u8>,
    super_capabilities: Vec<RawClause>,
}

struct RawImplRec {
    trait_disk: u32,
    subject: u32,
    phase: u8,
    named_impl_str: u32,
    type_params: Vec<RawParamDecl>,
    clauses: Vec<RawClause>,
    assoc_recipes: Vec<u32>,
    methods: Vec<u32>,
}

struct RawAssocRec {
    impl_disk: u32,
    member_disk: u32,
    equation_term: u32,
}

struct RawStaticRec {
    ty: u32,
    init: u32,
    is_mut: bool,
    volatile: bool,
}

struct RawOpenDefRec {
    result_annotation: u32,
    has_default_behavior: bool,
    requires_open_instance: bool,
    param_annotations: Vec<u32>,
    default_deps: Vec<u32>,
}

struct RawSummaryExtrasRec {
    error_row: u32,
    effect_row: u32,
    footprint: Vec<u32>,
    reachability: Vec<u32>,
    text_regions: Vec<u32>,
    flow_elisions: Vec<u32>,
    param_contracts: Vec<u32>,
    callsite_behaviors: Vec<u32>,
    cleanup_sites: Vec<(u32, u32, u32, u32)>,
    drop_glue_roots: Vec<u32>,
}

struct RawContractRec {
    preconditions: Vec<u32>,
    postconditions: Vec<u32>,
    decreases: Vec<u32>,
    outcomes: Vec<u32>,
    safety_level: u8,
    boundary: u8,
}

struct RawPatternEnumFieldRec {
    name_str: u32,
    bit_start: u32,
    bit_width: u32,
    ty: u32,
}

struct RawPatternEnumVariantRec {
    bit_width: u32,
    fixed_mask: u128,
    fixed_value: u128,
    ranges: Vec<(u128, u128)>,
    fields: Vec<RawPatternEnumFieldRec>,
}

struct RawPatternEnumRec {
    bit_width: u32,
    is_dst: bool,
    variants: Vec<RawPatternEnumVariantRec>,
}

struct RawSynthMethodRec {
    target_ty: u32,
    return_type: u32,
    body_source_str: u32,
    params: Vec<(u32, u32)>,
    param_defaults: Vec<(bool, Option<u32>)>,
    type_bindings: Vec<(u32, u32)>,
}

enum RawWhereTemplateSlot {
    Open {
        name_str: u32,
        open_index: u32,
        sort: u8,
        domain: u32,
        default_val: u32,
        is_variadic: bool,
        is_quote: bool,
        span_lo: u32,
        span_hi: u32,
    },
    Fixed {
        name_str: u32,
        term: u32,
        domain: u32,
        sort: u8,
        is_quote: bool,
        span_lo: u32,
        span_hi: u32,
    },
}

struct RawWhereTemplateRec {
    span_lo: u32,
    span_hi: u32,
    slots: Vec<RawWhereTemplateSlot>,
    capabilities: Vec<RawClause>,
    referenced_templates: Vec<u32>,
}

enum RawExpandedClauseEntry {
    Open {
        name_str: u32,
        def_id: Option<(u32, u32)>,
        open_index: u32,
        domain: u32,
        sort: u8,
        is_quote: bool,
        is_variadic: bool,
    },
    Fixed {
        name_str: u32,
        def_id: Option<(u32, u32)>,
        term: u32,
        domain: u32,
        sort: u8,
        is_quote: bool,
    },
}

struct RawDeclMetaRec {
    attributes: Option<(u32, u32, u64)>,
    member_attributes: Option<Vec<u32>>,
    parent_disk: u32,
    module_rel: u32,
    sig_extras: Option<RawSigExtras>,
    alias: Option<RawAliasRec>,
    nominal: Option<RawNominalRec>,
    layout: Option<RawLayoutRec>,
    trait_hdr: Option<RawTraitRec>,
    impl_hdr: Option<RawImplRec>,
    assoc: Option<RawAssocRec>,
    static_data: Option<RawStaticRec>,
    open_def: Option<RawOpenDefRec>,
    summary_extras: Option<RawSummaryExtrasRec>,
    contract: Option<RawContractRec>,
    pattern_enum: Option<RawPatternEnumRec>,
    synth_method: Option<RawSynthMethodRec>,
    ext_link_name_str: Option<u32>,
    target_features_str: Option<u32>,
    pipeline_projection_disk: Option<u32>,
    const_ty: Option<u32>,
    symbol_enum_syms: Option<Vec<u32>>,
    member_default_terms: Option<Vec<u32>>,
    is_builtin_bitvec: bool,
    is_builtin_arb_int: bool,
    builtin_anchor: u32,
    where_template: Option<RawWhereTemplateRec>,
    expanded_clauses: Option<Vec<RawExpandedClauseEntry>>,
}

fn decode_semantic_meta_blob(
    bytes: &[u8],
) -> Result<(Vec<(u32, u32)>, Vec<RawDeclMetaRec>), FlimgError> {
    if bytes.len() < 8 || &bytes[0..4] != &PKG_SEMANTIC_META_MAGIC {
        return Err(FlimgError::CorruptSection("FSMA invalid magic"));
    }
    let mut r = BlobReader::new(&bytes[4..]);
    let modules = r.get_u32()? as usize;
    if modules > bytes.len() / 8 {
        return Err(FlimgError::CorruptSection("module table size"));
    }
    let mut parents = Vec::with_capacity(modules);
    for i in 0..modules {
        let parent = r.get_u32()?;
        if parent as usize > i {
            return Err(FlimgError::CorruptSection("invalid module parent"));
        }
        parents.push((parent, r.get_u32()?));
    }
    let count = r.get_u32()? as usize;
    if count > bytes.len() / 10 {
        return Err(FlimgError::CorruptSection("definition table size"));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let parent_disk = r.get_u32()?;
        let module_rel = r.get_u32()?;
        if module_rel as usize > modules {
            return Err(FlimgError::CorruptSection("invalid declaration module"));
        }
        let mask = r.get_u32()?;
        if mask & PRES_EFFECT_CATCH != 0 && mask & PRES_SIG_EXTRAS == 0 {
            return Err(FlimgError::CorruptSection(
                "effect catch without signature metadata",
            ));
        }
        let sig_extras = if (mask & PRES_SIG_EXTRAS) != 0 {
            Some(RawSigExtras {
                effect_catch_slot: (mask & PRES_EFFECT_CATCH != 0)
                    .then(|| r.get_u32())
                    .transpose()?,
                attrs_bits: r.get_u64()?,
                lexical_plan_id: r.get_u32()?,
                type_params: r.get_raw_params()?,
                normal_params: if r.get_u8()? != 0 {
                    RawNormalParams::ParamDecls(r.get_raw_params()?)
                } else {
                    RawNormalParams::Terms(r.get_u32_vec()?)
                },
                param_domains: r.get_u32_vec()?,
                capabilities: r.get_raw_clauses()?,
                requirements: r.get_raw_clauses()?,
                result_guarantees: r.get_u32_vec()?,
                defaults: r.get_u32_vec()?,
            })
        } else {
            None
        };
        let alias = if (mask & PRES_ALIAS) != 0 {
            Some(RawAliasRec {
                target_ty: r.get_u32()?,
                scope_disk: r.get_u32()?,
                is_abstract: r.get_u8()? != 0,
            })
        } else {
            None
        };
        let nominal = if (mask & PRES_NOMINAL) != 0 {
            let kind = r.get_u8()?;
            let packed_mode = r.get_u8()?;
            let is_sized = r.get_u8()? != 0;
            let is_comptime_only = r.get_u8()? != 0;
            let align_override = r.get_u32()?;
            let nf_result_ty = r.get_u32()?;
            let type_params = r.get_raw_params()?;
            let flen = r.get_u32()? as usize;
            let mut fields = Vec::with_capacity(flen);
            for _ in 0..flen {
                fields.push((r.get_u32()?, r.get_u32()?));
            }
            let vlen = r.get_u32()? as usize;
            let mut variants = Vec::with_capacity(vlen);
            for _ in 0..vlen {
                let vname = r.get_u32()?;
                let shape = r.get_u8()?;
                let vflen = r.get_u32()? as usize;
                let mut vfields = Vec::with_capacity(vflen);
                for _ in 0..vflen {
                    vfields.push((r.get_u32()?, r.get_u32()?));
                }
                variants.push((vname, shape, vfields));
            }
            Some(RawNominalRec {
                kind,
                packed_mode,
                is_sized,
                is_comptime_only,
                align_override,
                nf_result_ty,
                type_params,
                fields,
                variants,
                is_volatile: r.get_u8()? != 0,
                is_intrinsic_enum: r.get_u8()? != 0,
                builtin_anchor: r.get_u32()?,
                volatile_fields: r.get_u32_vec()?,
                field_aligns: r.get_u32_vec()?,
                field_flags: r.get_u8_vec()?,
            })
        } else {
            None
        };
        let layout = if (mask & PRES_LAYOUT) != 0 {
            Some(RawLayoutRec {
                size_bytes: r.get_u64()?,
                align_bytes: r.get_u64()?,
                bit_packed_valid: r.get_u8()? != 0,
                is_formed_nullary: r.get_u8()? != 0,
                field_offsets: r.get_u32_vec()?,
            })
        } else {
            None
        };
        let trait_hdr = if (mask & PRES_TRAIT) != 0 {
            Some(RawTraitRec {
                self_param: r.get_u32()?,
                type_params: r.get_raw_params()?,
                members: r.get_u32_vec()?,
                member_phases: r.get_u8_vec()?,
                super_capabilities: r.get_raw_clauses()?,
            })
        } else {
            None
        };
        let impl_hdr = if (mask & PRES_IMPL) != 0 {
            Some(RawImplRec {
                trait_disk: r.get_u32()?,
                subject: r.get_u32()?,
                phase: r.get_u8()?,
                named_impl_str: r.get_u32()?,
                type_params: r.get_raw_params()?,
                clauses: r.get_raw_clauses()?,
                assoc_recipes: r.get_u32_vec()?,
                methods: r.get_u32_vec()?,
            })
        } else {
            None
        };
        let assoc = if (mask & PRES_ASSOC) != 0 {
            Some(RawAssocRec {
                impl_disk: r.get_u32()?,
                member_disk: r.get_u32()?,
                equation_term: r.get_u32()?,
            })
        } else {
            None
        };
        let static_data = if (mask & PRES_STATIC) != 0 {
            Some(RawStaticRec {
                ty: r.get_u32()?,
                init: r.get_u32()?,
                is_mut: r.get_u8()? != 0,
                volatile: r.get_u8()? != 0,
            })
        } else {
            None
        };
        let open_def = if (mask & PRES_OPEN_DEF) != 0 {
            Some(RawOpenDefRec {
                result_annotation: r.get_u32()?,
                has_default_behavior: r.get_u8()? != 0,
                requires_open_instance: r.get_u8()? != 0,
                param_annotations: r.get_u32_vec()?,
                default_deps: r.get_u32_vec()?,
            })
        } else {
            None
        };
        let summary_extras = if (mask & PRES_SUMMARY_EXTRAS) != 0 {
            let error_row = r.get_u32()?;
            let effect_row = r.get_u32()?;
            let footprint = r.get_u32_vec()?;
            let reachability = r.get_u32_vec()?;
            let text_regions = r.get_u32_vec()?;
            let flow_elisions = r.get_u32_vec()?;
            let param_contracts = r.get_u32_vec()?;
            let callsite_behaviors = r.get_u32_vec()?;
            let clen = r.get_u32()? as usize;
            let mut cleanup_sites = Vec::with_capacity(clen);
            for _ in 0..clen {
                cleanup_sites.push((r.get_u32()?, r.get_u32()?, r.get_u32()?, r.get_u32()?));
            }
            let drop_glue_roots = r.get_u32_vec()?;
            Some(RawSummaryExtrasRec {
                error_row,
                effect_row,
                footprint,
                reachability,
                text_regions,
                flow_elisions,
                param_contracts,
                callsite_behaviors,
                cleanup_sites,
                drop_glue_roots,
            })
        } else {
            None
        };
        let contract = if (mask & PRES_CONTRACT) != 0 {
            Some(RawContractRec {
                preconditions: r.get_u32_vec()?,
                postconditions: r.get_u32_vec()?,
                decreases: r.get_u32_vec()?,
                outcomes: r.get_u32_vec()?,
                safety_level: r.get_u8()?,
                boundary: r.get_u8()?,
            })
        } else {
            None
        };
        let pattern_enum = if (mask & PRES_PATTERN_ENUM) != 0 {
            let bit_width = r.get_u32()?;
            let is_dst = r.get_u8()? != 0;
            let vcount = r.get_u32()? as usize;
            let mut variants = Vec::with_capacity(vcount);
            for _ in 0..vcount {
                let v_bit_width = r.get_u32()?;
                let m_lo = r.get_u64()? as u128;
                let m_hi = r.get_u64()? as u128;
                let v_lo = r.get_u64()? as u128;
                let v_hi = r.get_u64()? as u128;
                let rcount = r.get_u32()? as usize;
                let mut ranges = Vec::with_capacity(rcount);
                for _ in 0..rcount {
                    let rlo_lo = r.get_u64()? as u128;
                    let rlo_hi = r.get_u64()? as u128;
                    let rhi_lo = r.get_u64()? as u128;
                    let rhi_hi = r.get_u64()? as u128;
                    ranges.push((rlo_lo | (rlo_hi << 64), rhi_lo | (rhi_hi << 64)));
                }
                let fcount = r.get_u32()? as usize;
                let mut fields = Vec::with_capacity(fcount);
                for _ in 0..fcount {
                    fields.push(RawPatternEnumFieldRec {
                        name_str: r.get_u32()?,
                        bit_start: r.get_u32()?,
                        bit_width: r.get_u32()?,
                        ty: r.get_u32()?,
                    });
                }
                variants.push(RawPatternEnumVariantRec {
                    bit_width: v_bit_width,
                    fixed_mask: m_lo | (m_hi << 64),
                    fixed_value: v_lo | (v_hi << 64),
                    ranges,
                    fields,
                });
            }
            Some(RawPatternEnumRec {
                bit_width,
                is_dst,
                variants,
            })
        } else {
            None
        };
        let synth_method = if (mask & PRES_SYNTH_METHOD) != 0 {
            let target_ty = r.get_u32()?;
            let return_type = r.get_u32()?;
            let body_source_str = r.get_u32()?;
            let pcount = r.get_u32()? as usize;
            let mut params = Vec::with_capacity(pcount);
            for _ in 0..pcount {
                let s = r.get_u32()?;
                let t = r.get_u32()?;
                params.push((s, t));
            }
            let dcount = r.get_u32()? as usize;
            let mut param_defaults = Vec::with_capacity(dcount);
            for _ in 0..dcount {
                let is_named = r.get_u8()? != 0;
                let has_def = r.get_u8()? != 0;
                let def_str = if has_def { Some(r.get_u32()?) } else { None };
                param_defaults.push((is_named, def_str));
            }
            let bcount = r.get_u32()? as usize;
            let mut type_bindings = Vec::with_capacity(bcount);
            for _ in 0..bcount {
                let s = r.get_u32()?;
                let t = r.get_u32()?;
                type_bindings.push((s, t));
            }
            Some(RawSynthMethodRec {
                target_ty,
                return_type,
                body_source_str,
                params,
                param_defaults,
                type_bindings,
            })
        } else {
            None
        };
        let ext_link_name_str = if (mask & PRES_EXT_LINK_NAME) != 0 {
            Some(r.get_u32()?)
        } else {
            None
        };
        let target_features_str = if (mask & PRES_TARGET_FEATURES) != 0 {
            Some(r.get_u32()?)
        } else {
            None
        };
        let pipeline_projection_disk = if (mask & PRES_PIPELINE_PROJECTION) != 0 {
            Some(r.get_u32()?)
        } else {
            None
        };
        let const_ty = if (mask & PRES_CONST_TY) != 0 {
            Some(r.get_u32()?)
        } else {
            None
        };
        let symbol_enum_syms = if (mask & PRES_SYMBOL_ENUM) != 0 {
            let n = r.get_u32()? as usize;
            let mut syms = Vec::with_capacity(n);
            for _ in 0..n {
                syms.push(r.get_u32()?);
            }
            Some(syms)
        } else {
            None
        };
        let member_default_terms = if (mask & PRES_MEMBER_DEFAULTS) != 0 {
            let n = r.get_u32()? as usize;
            let mut terms = Vec::with_capacity(n);
            for _ in 0..n {
                terms.push(r.get_u32()?);
            }
            Some(terms)
        } else {
            None
        };
        let is_builtin_bitvec = (mask & PRES_BUILTIN_BITVEC) != 0;
        let is_builtin_arb_int = (mask & PRES_BUILTIN_ARB_INT) != 0;
        let builtin_anchor = if (mask & PRES_BUILTIN_ANCHOR) != 0 {
            r.get_u32()?
        } else {
            0
        };
        let attributes = if mask & PRES_ATTRIBUTES != 0 {
            Some((r.get_u32()?, r.get_u32()?, r.get_u64()?))
        } else {
            None
        };
        let member_attributes = if mask & PRES_MEMBER_ATTRIBUTES != 0 {
            let count = r.get_u32()? as usize;
            if count > bytes.len() / 4 {
                return Err(FlimgError::CorruptSection("member attributes size"));
            }
            Some(
                (0..count)
                    .map(|_| r.get_u32())
                    .collect::<Result<Vec<_>, _>>()?,
            )
        } else {
            None
        };
        let where_template = if (mask & PRES_WHERE_TEMPLATE) != 0 {
            let span_lo = r.get_u32()?;
            let span_hi = r.get_u32()?;
            let sn = r.get_u32()? as usize;
            let mut slots = Vec::with_capacity(sn);
            for _ in 0..sn {
                let tag = r.get_u8()?;
                match tag {
                    0 => slots.push(RawWhereTemplateSlot::Open {
                        name_str: r.get_u32()?,
                        open_index: r.get_u32()?,
                        sort: r.get_u8()?,
                        domain: r.get_u32()?,
                        default_val: r.get_u32()?,
                        is_variadic: r.get_u8()? != 0,
                        is_quote: r.get_u8()? != 0,
                        span_lo: r.get_u32()?,
                        span_hi: r.get_u32()?,
                    }),
                    1 => slots.push(RawWhereTemplateSlot::Fixed {
                        name_str: r.get_u32()?,
                        term: r.get_u32()?,
                        domain: r.get_u32()?,
                        sort: r.get_u8()?,
                        is_quote: r.get_u8()? != 0,
                        span_lo: r.get_u32()?,
                        span_hi: r.get_u32()?,
                    }),
                    _ => {
                        return Err(FlimgError::CorruptSection(
                            "FSMA invalid where_template slot",
                        ));
                    }
                }
            }
            let capabilities = r.get_raw_clauses()?;
            let rn = r.get_u32()? as usize;
            let mut referenced_templates = Vec::with_capacity(rn);
            for _ in 0..rn {
                referenced_templates.push(r.get_u32()?);
            }
            Some(RawWhereTemplateRec {
                span_lo,
                span_hi,
                slots,
                capabilities,
                referenced_templates,
            })
        } else {
            None
        };
        let expanded_clauses = if (mask & PRES_EXPANDED_CLAUSES) != 0 {
            let en = r.get_u32()? as usize;
            let mut entries = Vec::with_capacity(en);
            for _ in 0..en {
                let tag = r.get_u8()?;
                let name_str = r.get_u32()?;
                let def_id = if r.get_u8()? != 0 {
                    Some((r.get_u32()?, r.get_u32()?))
                } else {
                    None
                };
                match tag {
                    0 => entries.push(RawExpandedClauseEntry::Open {
                        name_str,
                        def_id,
                        open_index: r.get_u32()?,
                        domain: r.get_u32()?,
                        sort: r.get_u8()?,
                        is_quote: r.get_u8()? != 0,
                        is_variadic: r.get_u8()? != 0,
                    }),
                    1 => entries.push(RawExpandedClauseEntry::Fixed {
                        name_str,
                        def_id,
                        term: r.get_u32()?,
                        domain: r.get_u32()?,
                        sort: r.get_u8()?,
                        is_quote: r.get_u8()? != 0,
                    }),
                    _ => {
                        return Err(FlimgError::CorruptSection(
                            "FSMA invalid expanded_clause entry",
                        ));
                    }
                }
            }
            Some(entries)
        } else {
            None
        };
        out.push(RawDeclMetaRec {
            attributes,
            member_attributes,
            parent_disk,
            module_rel,
            sig_extras,
            alias,
            nominal,
            layout,
            trait_hdr,
            impl_hdr,
            assoc,
            static_data,
            open_def,
            summary_extras,
            contract,
            pattern_enum,
            synth_method,
            ext_link_name_str,
            target_features_str,
            pipeline_projection_disk,
            const_ty,
            symbol_enum_syms,
            member_default_terms,
            is_builtin_bitvec,
            is_builtin_arb_int,
            builtin_anchor,
            where_template,
            expanded_clauses,
        });
    }
    Ok((parents, out))
}

#[inline]
fn intern_flimg_str(
    str_pool: fcu::FlimgStringPool<'_>,
    pool: &SemanticPool,
    sym_cache: &mut [OptSymId],
    str_idx: u32,
) -> SymId {
    if let Some(slot) = sym_cache.get(str_idx as usize)
        && let Some(sym) = slot.get()
    {
        return sym;
    }
    let s = str_pool.get(str_idx).unwrap_or("");
    let sym = pool.intern_sym(ThreadId::MAIN, s);
    if let Some(slot) = sym_cache.get_mut(str_idx as usize) {
        *slot = OptSymId::some(sym);
    }
    sym
}

fn materialize_params(
    raw: &[RawParamDecl],
    str_pool: fcu::FlimgStringPool<'_>,
    pool: &SemanticPool,
    terms: &[TermId],
    sym_cache: &mut [OptSymId],
) -> ExtraSlice {
    if raw.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let mut params = SmallVec::<[ParamDecl; 4]>::with_capacity(raw.len());
    for p in raw {
        let sort = Sort::from_u8(p.sort).unwrap_or(Sort::Type);
        let domain = terms
            .get(p.domain as usize)
            .copied()
            .unwrap_or(TermId::TYPE);
        let default_val = if p.default_val == u32::MAX {
            TermId::ANY_TYPE
        } else {
            terms
                .get(p.default_val as usize)
                .copied()
                .unwrap_or(TermId::ANY_TYPE)
        };
        let name = if p.name_str_idx == u32::MAX {
            OptSymId::NONE
        } else {
            OptSymId::some(intern_flimg_str(str_pool, pool, sym_cache, p.name_str_idx))
        };
        params.push(ParamDecl {
            sort,
            domain,
            default_val,
            name,
        });
    }
    encode_param_decls(pool, ThreadId::MAIN, &params)
}

fn materialize_clauses(
    raw: &[RawClause],
    flimg: &MappedFlimg,
    str_pool: fcu::FlimgStringPool<'_>,
    pool: &SemanticPool,
    sym_cache: &mut [OptSymId],
    terms: &[TermId],
) -> ExtraSlice {
    if raw.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let mut items = SmallVec::<[ClauseItem; 4]>::with_capacity(raw.len());
    for c in raw {
        match c {
            RawClause::TraitArg(ti) => {
                items.push(ClauseItem::TraitArg(
                    terms.get(*ti as usize).copied().unwrap_or(TermId::ANY_TYPE),
                ));
            }
            RawClause::TraitBound {
                subject,
                trait_disk,
                args,
            } => {
                let subj = terms
                    .get(*subject as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE);
                let trait_id = flimg.resolve_disk_decl(*trait_disk);
                let trait_args: SmallVec<[TermId; 2]> = args
                    .iter()
                    .map(|&a| terms.get(a as usize).copied().unwrap_or(TermId::ANY_TYPE))
                    .collect();
                items.push(ClauseItem::TraitBound {
                    subject: subj,
                    trait_id,
                    trait_args,
                });
            }
            RawClause::TypeEq(l, r) => items.push(ClauseItem::TypeEq {
                left: terms.get(*l as usize).copied().unwrap_or(TermId::ANY_TYPE),
                right: terms.get(*r as usize).copied().unwrap_or(TermId::ANY_TYPE),
            }),
            RawClause::TypeNeq(l, r) => items.push(ClauseItem::TypeNeq {
                left: terms.get(*l as usize).copied().unwrap_or(TermId::ANY_TYPE),
                right: terms.get(*r as usize).copied().unwrap_or(TermId::ANY_TYPE),
            }),
            RawClause::Subtype(s, u) => items.push(ClauseItem::Subtype {
                sub: terms.get(*s as usize).copied().unwrap_or(TermId::ANY_TYPE),
                sup: terms.get(*u as usize).copied().unwrap_or(TermId::ANY_TYPE),
            }),
            RawClause::NotTraitBound {
                subject,
                trait_disk,
                args,
            } => {
                let subj = terms
                    .get(*subject as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE);
                let trait_id = flimg.resolve_disk_decl(*trait_disk);
                let trait_args: SmallVec<[TermId; 2]> = args
                    .iter()
                    .map(|&a| terms.get(a as usize).copied().unwrap_or(TermId::ANY_TYPE))
                    .collect();
                items.push(ClauseItem::NotTraitBound {
                    subject: subj,
                    trait_id,
                    trait_args,
                });
            }
            RawClause::ComptimePred(expr, expected) => items.push(ClauseItem::ComptimePred {
                expr: terms
                    .get(*expr as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE),
                expected: *expected,
            }),
            RawClause::TypePred(pred_str_idx, subject, expected) => {
                items.push(ClauseItem::TypePred {
                    pred: intern_flimg_str(str_pool, pool, sym_cache, *pred_str_idx),
                    subject: terms
                        .get(*subject as usize)
                        .copied()
                        .unwrap_or(TermId::ANY_TYPE),
                    expected: *expected,
                })
            }
        }
    }
    encode_clauses(pool, ThreadId::MAIN, &items)
}

fn materialize_term_slice(raw: &[u32], pool: &SemanticPool, terms: &[TermId]) -> ExtraSlice {
    if raw.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let ts: Vec<TermId> = raw
        .iter()
        .map(|&idx| terms.get(idx as usize).copied().unwrap_or(TermId::ANY_TYPE))
        .collect();
    pool.alloc_term_slice(ThreadId::MAIN, &ts)
}

/// Build an immutable [`FlimgBuilder`] snapshot for `pkg_id` from a compiled/verified [`Fcu`].
///
/// Encodes every declaration in `pkg_id` along with its `DeclMeta`, full `DeclSigData`,
/// `AliasDefData`, `NominalHeaderData`, `NominalLayoutData`, `TraitHeaderData`, `ImplHeaderData`,
/// `AssociatedRecipeData`, `ConstValData`, `StaticData`, `OpenDefData`, `FnVerificationSummary`,
/// `resolve::DefId` provenance, `ColdMetaStore` canonical paths, and CSR dependency snapshot.
pub fn export_package_to_flimg<S: std::hash::BuildHasher>(
    fcu: &Fcu,
    pkg_id: PackageId,
    merkle_key: [u8; 32],
    decl_to_def: &std::collections::HashMap<DeclId, (u32, u32), S>,
) -> FlimgBuilder {
    export_package_to_flimg_with_options(fcu, pkg_id, merkle_key, decl_to_def, None, false)
}

/// Build an immutable [`FlimgBuilder`] snapshot for `pkg_id`, optionally embedding demand-paged
/// per-file `OwnedFileHir` payloads (`FLIMG_FLAG_HAS_BODIES`) for downstream `build`/`test`
/// monomorphization without re-parsing upstream packages.
///
/// When `pkg_def_base` is `Some(base)`, each declaration's `resolve::DefId` is stored as a
/// position-independent package-relative offset (`def_index - base`) so the `.flimg` can be
/// safely mounted into any downstream dependency graph regardless of sibling package ordering
/// or assigned `resolution_id`.
pub fn export_package_to_flimg_with_options<S: std::hash::BuildHasher>(
    fcu: &Fcu,
    pkg_id: PackageId,
    merkle_key: [u8; 32],
    decl_to_def: &std::collections::HashMap<DeclId, (u32, u32), S>,
    pkg_def_base: Option<u32>,
    include_bodies: bool,
) -> FlimgBuilder {
    export_package_to_flimg_with_exec(
        fcu,
        pkg_id,
        merkle_key,
        decl_to_def,
        pkg_def_base,
        include_bodies,
        None,
    )
}

/// Same as [`export_package_to_flimg_with_options`], additionally reusing already-decoded
/// [`crate::hir_repr::OwnedFileHir`] files cached in `exec` when embedding `FHF2` HIR payloads
/// so export never re-decodes every file in the package.
pub fn export_package_to_flimg_with_exec<S: std::hash::BuildHasher>(
    fcu: &Fcu,
    pkg_id: PackageId,
    merkle_key: [u8; 32],
    decl_to_def: &std::collections::HashMap<DeclId, (u32, u32), S>,
    pkg_def_base: Option<u32>,
    include_bodies: bool,
    exec: Option<&crate::FcuElabExecutor>,
) -> FlimgBuilder {
    let semantic_id = fcu.packages.package_semantic_id(pkg_id).unwrap_or(0);
    let mut builder = FlimgBuilder::new(semantic_id, FLIMG_COMPILER_ABI_HASH);
    builder.target_pointer_bits = fcu.target_pointer_bits;
    builder.pkg_merkle_key = merkle_key;
    if include_bodies {
        builder.flags |= fcu::FLIMG_FLAG_HAS_BODIES;
    }

    let total_decls = fcu.decls.decl_count();
    let mut pkg_decls: Vec<(DeclId, DeclMeta)> = Vec::new();
    let mut local_decl_map: FxHashMap<DeclId, u32> = FxHashMap::default();

    for raw in 0..total_decls {
        let decl = DeclId(raw);
        let Some(meta) = fcu.decls.meta(decl).copied() else {
            continue;
        };
        if meta.pkg != pkg_id {
            continue;
        }
        let local_idx = pkg_decls.len() as u32;
        local_decl_map.insert(decl, local_idx);
        pkg_decls.push((decl, meta));
    }

    let modules = fcu.modules.package_modules(pkg_id);
    let module_numbers: FxHashMap<_, _> = modules
        .iter()
        .enumerate()
        .map(|(i, m)| (m.0, i as u32))
        .collect();

    // Encode signatures, constants, and full per-decl semantic metadata through a single
    // `TermFlimgEncoder` so every `TermId`, cross-package `DeclId`, and `SymId` is interned!
    let mut sig_indices = Vec::with_capacity(pkg_decls.len());
    let mut const_indices = Vec::with_capacity(pkg_decls.len());
    let mut meta_blob = BlobWriter::new();
    meta_blob.buf.extend_from_slice(&PKG_SEMANTIC_META_MAGIC);
    meta_blob.put_u32(modules.len().saturating_sub(1) as u32);
    for (_, parent, name) in modules.iter().skip(1) {
        meta_blob.put_u32(module_numbers[&parent.expect("submodule has parent")]);
        meta_blob.put_u32(builder.intern_string(fcu.pool.sym_str(*name)));
    }
    meta_blob.put_u32(pkg_decls.len() as u32);

    {
        let mut encoder = TermFlimgEncoder {
            fcu,
            pkg_id,
            local_decl_map: &local_decl_map,
            builder: &mut builder,
            pkg_import_map: FxHashMap::default(),
            decl_import_map: FxHashMap::default(),
            term_memo: FxHashMap::default(),
        };
        for &(decl, meta) in &pkg_decls {
            let sig_opt = fcu.decls.sigs.get(decl.0).copied();
            let sig_idx = sig_opt.map_or(0, |s| encoder.encode_term(s.sig, 0) + 1);
            let const_opt = fcu.decls.consts.get(decl.0).copied();
            let const_idx = const_opt.map_or(0, |c| encoder.encode_term(c.val, 0) + 1);
            sig_indices.push(sig_idx);
            const_indices.push(const_idx);

            let parent_disk = encoder.encode_opt_decl_ref(meta.parent);
            meta_blob.put_u32(parent_disk);
            let mod_rel = module_numbers.get(&meta.module).copied().unwrap_or(0);
            meta_blob.put_u32(mod_rel);

            let alias_opt = fcu.decls.aliases.get(decl.0).copied();
            let nom_opt = fcu.decls.nominals.get(decl.0).copied();
            let layout_opt = fcu.decls.layouts.get(decl.0).copied();
            let trait_opt = fcu.decls.traits.get(decl.0).copied();
            let impl_opt = fcu.decls.impls.get(decl.0).copied();
            let assoc_opt = fcu.decls.assoc_recipes.get(decl.0).copied();
            let static_opt = fcu.decls.statics.get(decl.0).copied();
            let open_opt = fcu.decls.open_defs.get(decl.0).copied();
            let summary_opt = fcu
                .decls
                .verify_summaries
                .get(decl.0)
                .and_then(|sid| fcu.summaries.get(*sid))
                .copied();
            let contract_opt = fcu.decls.contracts.get(decl.0).copied();
            let pattern_enum_opt = fcu.pattern_enums.read().get(&decl).cloned();
            let symbol_enum_opt = fcu.symbol_enums.read().get(&decl).cloned();
            let member_defaults_opt = fcu.member_default_values.read().get(&decl).cloned();
            let synth_method_opt = fcu.decls.synth_methods.read().get(&decl).cloned();
            let ext_link_name_opt = fcu.decls.external_link_names.read().get(&decl).cloned();
            let target_features_opt = fcu.decls.target_features(decl);
            let pipeline_projection_opt = fcu.decls.pipeline_projection(decl);

            let mut mask = 0u32;
            if sig_opt.is_some() {
                mask |= PRES_SIG_EXTRAS;
            }
            if alias_opt.is_some() {
                mask |= PRES_ALIAS;
            }
            if nom_opt.is_some() {
                mask |= PRES_NOMINAL;
            }
            if layout_opt.is_some() {
                mask |= PRES_LAYOUT;
            }
            if trait_opt.is_some() {
                mask |= PRES_TRAIT;
            }
            if impl_opt.is_some() {
                mask |= PRES_IMPL;
            }
            if assoc_opt.is_some() {
                mask |= PRES_ASSOC;
            }
            if static_opt.is_some() {
                mask |= PRES_STATIC;
            }
            if open_opt.is_some() {
                mask |= PRES_OPEN_DEF;
            }
            if summary_opt.is_some() {
                mask |= PRES_SUMMARY_EXTRAS;
            }
            if contract_opt.is_some() {
                mask |= PRES_CONTRACT;
            }
            if pattern_enum_opt.is_some() {
                mask |= PRES_PATTERN_ENUM;
            }
            if synth_method_opt.is_some() {
                mask |= PRES_SYNTH_METHOD;
            }
            if ext_link_name_opt.is_some() {
                mask |= PRES_EXT_LINK_NAME;
            }
            if target_features_opt.is_some() {
                mask |= PRES_TARGET_FEATURES;
            }
            if pipeline_projection_opt.is_some() {
                mask |= PRES_PIPELINE_PROJECTION;
            }
            if symbol_enum_opt.is_some() {
                mask |= PRES_SYMBOL_ENUM;
            }
            if member_defaults_opt.is_some() {
                mask |= PRES_MEMBER_DEFAULTS;
            }
            if const_opt.is_some() {
                mask |= PRES_CONST_TY;
            }
            if fcu.decls.is_builtin_bitvec(decl) {
                mask |= PRES_BUILTIN_BITVEC;
            }
            if fcu.decls.is_builtin_arb_int(decl) {
                mask |= PRES_BUILTIN_ARB_INT;
            }
            let decl_builtin_anchor = fcu
                .decls
                .builtin_anchor(decl)
                .map_or(0u32, fcu::BuiltinAttrId::code);
            if decl_builtin_anchor != 0 {
                mask |= PRES_BUILTIN_ANCHOR;
            }
            let catch_slot = fcu.decls.effect_catch_slots.get(decl.0).copied();
            if catch_slot.is_some() {
                mask |= PRES_EFFECT_CATCH;
            }
            let attrs = fcu.decls.attributes.get(decl.0);
            let member_attrs = fcu.decls.member_attributes.get(decl.0);
            if attrs.is_some() {
                mask |= PRES_ATTRIBUTES;
            }
            if member_attrs.is_some() {
                mask |= PRES_MEMBER_ATTRIBUTES;
            }
            let where_template_opt = fcu.decls.where_templates.get(decl.0);
            if where_template_opt.is_some() {
                mask |= PRES_WHERE_TEMPLATE;
            }
            let expanded_clauses_opt = fcu.decls.expanded_clauses.get(decl.0);
            if expanded_clauses_opt.is_some() {
                mask |= PRES_EXPANDED_CLAUSES;
            }
            meta_blob.put_u32(mask);

            if let Some(s) = sig_opt {
                if let Some(slot) = catch_slot {
                    meta_blob.put_u32(slot);
                }
                meta_blob.put_u64(s.attrs.bits());
                meta_blob.put_u32(s.lexical_plan_id);
                meta_blob.put_param_decls(&mut encoder, s.type_params);
                if meta.kind == DeclKind::CodeGenerator {
                    meta_blob.put_u8(1);
                    meta_blob.put_param_decls(&mut encoder, s.normal_params);
                } else {
                    meta_blob.put_u8(0);
                    meta_blob.put_term_slice(&mut encoder, s.normal_params);
                }
                meta_blob.put_term_slice(&mut encoder, s.param_domains);
                meta_blob.put_clauses(&mut encoder, s.capabilities);
                meta_blob.put_clauses(&mut encoder, s.requirements);
                meta_blob.put_raw_u32_slice(&fcu.pool, s.result_guarantees);
                meta_blob.put_raw_u32_slice(&fcu.pool, s.defaults);
            }
            if let Some(a) = alias_opt {
                meta_blob.put_u32(encoder.encode_term(a.target_ty, 0));
                meta_blob.put_u32(encoder.encode_opt_decl_ref(a.scope));
                meta_blob.put_u8(a.is_abstract as u8);
            }
            if let Some(n) = nom_opt {
                meta_blob.put_u8(n.kind as u8);
                meta_blob.put_u8(n.packed_mode);
                meta_blob.put_u8(n.is_sized as u8);
                meta_blob.put_u8(n.is_comptime_only as u8);
                meta_blob.put_u32(n.align_override);
                let nf_res = n
                    .nf_result_ty
                    .get()
                    .map_or(u32::MAX, |t| encoder.encode_term(t, 0));
                meta_blob.put_u32(nf_res);
                meta_blob.put_param_decls(&mut encoder, n.type_params);

                let fields = decode_nominal_fields(&fcu.pool, n.fields);
                meta_blob.put_u32(fields.len() as u32);
                for f in fields {
                    meta_blob.put_u32(encoder.encode_sym(f.name));
                    meta_blob.put_u32(encoder.encode_term(f.ty, 0));
                }

                let variants = decode_nominal_variants(&fcu.pool, n.variants);
                meta_blob.put_u32(variants.len() as u32);
                for v in variants {
                    meta_blob.put_u32(encoder.encode_sym(v.name));
                    meta_blob.put_u8(v.shape as u8);
                    meta_blob.put_u32(v.fields.len() as u32);
                    for vf in v.fields {
                        meta_blob.put_u32(encoder.encode_sym(vf.name));
                        meta_blob.put_u32(encoder.encode_term(vf.ty, 0));
                    }
                }
                meta_blob.put_u8(fcu.decls.is_nominal_volatile(decl) as u8);
                meta_blob.put_u8(fcu.decls.is_intrinsic_enum(decl) as u8);
                meta_blob.put_u32(
                    fcu.decls
                        .builtin_anchor(decl)
                        .map_or(0u32, fcu::BuiltinAttrId::code),
                );
                let vfields = fcu
                    .decls
                    .nominal_volatile_fields
                    .get(decl.0)
                    .copied()
                    .unwrap_or(ExtraSlice::EMPTY);
                meta_blob.put_raw_u32_slice(&fcu.pool, vfields);
                let faligns = fcu
                    .decls
                    .nominal_field_aligns
                    .get(decl.0)
                    .copied()
                    .unwrap_or(ExtraSlice::EMPTY);
                meta_blob.put_raw_u32_slice(&fcu.pool, faligns);
                let fflags = fcu.decls.nominal_field_flags_slice(decl).unwrap_or(&[]);
                meta_blob.put_u32(fflags.len() as u32);
                meta_blob.buf.extend_from_slice(fflags);
            }
            if let Some(l) = layout_opt {
                meta_blob.put_u64(l.size_bytes);
                meta_blob.put_u64(l.align_bytes);
                meta_blob.put_u8(l.bit_packed_valid as u8);
                meta_blob.put_u8(l.is_formed_nullary as u8);
                meta_blob.put_raw_u32_slice(&fcu.pool, l.field_offsets);
            }
            if let Some(tr) = trait_opt {
                meta_blob.put_u32(encoder.encode_term(tr.self_param, 0));
                meta_blob.put_param_decls(&mut encoder, tr.type_params);
                meta_blob.put_decl_slice(&mut encoder, tr.members);
                meta_blob.put_phase_slice(&fcu.pool, tr.member_phases);
                meta_blob.put_clauses(&mut encoder, tr.super_capabilities);
            }
            if let Some(imp) = impl_opt {
                let tr_disk = if imp.trait_decl.0 == u32::MAX {
                    u32::MAX
                } else {
                    encoder.encode_decl_ref(imp.trait_decl)
                };
                meta_blob.put_u32(tr_disk);
                meta_blob.put_u32(encoder.encode_term(imp.subject, 0));
                meta_blob.put_u8(imp.phase as u8);
                meta_blob.put_u32(encoder.encode_opt_sym(imp.named_impl));
                meta_blob.put_param_decls(&mut encoder, imp.type_params);
                meta_blob.put_clauses(&mut encoder, imp.clauses);
                meta_blob.put_decl_slice(&mut encoder, imp.assoc_recipes);
                meta_blob.put_decl_slice(&mut encoder, imp.methods);
            }
            if let Some(ar) = assoc_opt {
                meta_blob.put_u32(encoder.encode_decl_ref(ar.impl_decl));
                meta_blob.put_u32(encoder.encode_decl_ref(ar.member_decl));
                let eq = ar
                    .equation_term
                    .get()
                    .map_or(u32::MAX, |t| encoder.encode_term(t, 0));
                meta_blob.put_u32(eq);
            }
            if let Some(st) = static_opt {
                meta_blob.put_u32(encoder.encode_term(st.ty, 0));
                meta_blob.put_u32(encoder.encode_term(st.init, 0));
                meta_blob.put_u8(st.is_mut as u8);
                meta_blob.put_u8(st.volatile as u8);
            }
            if let Some(od) = open_opt {
                let ra = od
                    .result_annotation
                    .get()
                    .map_or(u32::MAX, |t| encoder.encode_term(t, 0));
                meta_blob.put_u32(ra);
                meta_blob.put_u8(od.has_default_behavior as u8);
                meta_blob.put_u8(od.requires_open_instance as u8);
                meta_blob.put_term_slice(&mut encoder, od.param_annotations);
                meta_blob.put_raw_u32_slice(&fcu.pool, od.default_deps);
            }
            if let Some(sum) = summary_opt {
                meta_blob.put_u32(encoder.encode_term(sum.error_row, 0));
                meta_blob.put_u32(encoder.encode_term(sum.effect_row, 0));
                for slice in [
                    sum.footprint,
                    sum.reachability,
                    sum.text_regions,
                    sum.flow_elisions,
                    sum.param_contracts,
                    sum.callsite_behaviors,
                ] {
                    let words = fcu.summaries.extra_slice(slice);
                    meta_blob.put_u32(words.len() as u32);
                    for &w in words {
                        meta_blob.put_u32(w);
                    }
                }
                let cplan =
                    fcu_verify::decode_cleanup_plan(fcu.summaries.extra_slice(sum.cleanup_sites));
                meta_blob.put_u32(cplan.sites.len() as u32);
                for site in &cplan.sites {
                    meta_blob.put_u32(site.expr_id);
                    meta_blob.put_u32(site.action_word());
                    meta_blob.put_u32(site.local.0);
                    meta_blob.put_u32(encoder.encode_term(site.drop_ty, 0));
                }
                meta_blob.put_u32(cplan.drop_glue_roots.len() as u32);
                for &rty in &cplan.drop_glue_roots {
                    meta_blob.put_u32(encoder.encode_term(rty, 0));
                }
            }
            if let Some(c) = contract_opt {
                meta_blob.put_raw_u32_slice(&fcu.pool, c.preconditions);
                meta_blob.put_raw_u32_slice(&fcu.pool, c.postconditions);
                meta_blob.put_raw_u32_slice(&fcu.pool, c.decreases);
                meta_blob.put_raw_u32_slice(&fcu.pool, c.outcomes);
                meta_blob.put_u8(c.safety_level as u8);
                meta_blob.put_u8(c.boundary as u8);
            }
            if let Some(pe) = pattern_enum_opt {
                meta_blob.put_u32(pe.bit_width);
                meta_blob.put_u8(u8::from(pe.is_dst));
                meta_blob.put_u32(pe.variants.len() as u32);
                for v in &pe.variants {
                    meta_blob.put_u32(v.bit_width);
                    meta_blob.put_u64(v.fixed_mask as u64);
                    meta_blob.put_u64((v.fixed_mask >> 64) as u64);
                    meta_blob.put_u64(v.fixed_value as u64);
                    meta_blob.put_u64((v.fixed_value >> 64) as u64);
                    meta_blob.put_u32(v.ranges.len() as u32);
                    for &(rlo, rhi) in &v.ranges {
                        meta_blob.put_u64(rlo as u64);
                        meta_blob.put_u64((rlo >> 64) as u64);
                        meta_blob.put_u64(rhi as u64);
                        meta_blob.put_u64((rhi >> 64) as u64);
                    }
                    meta_blob.put_u32(v.fields.len() as u32);
                    for f in &v.fields {
                        meta_blob.put_u32(encoder.encode_sym(f.name));
                        meta_blob.put_u32(f.bit_start);
                        meta_blob.put_u32(f.bit_width);
                        meta_blob.put_u32(encoder.encode_term(f.ty, 0));
                    }
                }
            }
            if let Some(sm) = &synth_method_opt {
                meta_blob.put_u32(encoder.encode_term(sm.target_ty, 0));
                meta_blob.put_u32(encoder.encode_term(sm.return_type, 0));
                meta_blob.put_u32(encoder.builder.intern_string(&sm.body_source));
                meta_blob.put_u32(sm.params.len() as u32);
                for &(sym, ty) in &sm.params {
                    meta_blob.put_u32(encoder.encode_sym(sym));
                    meta_blob.put_u32(encoder.encode_term(ty, 0));
                }
                meta_blob.put_u32(sm.param_defaults.len() as u32);
                for (is_named, def_src) in &sm.param_defaults {
                    meta_blob.put_u8(u8::from(*is_named));
                    if let Some(ds) = def_src {
                        meta_blob.put_u8(1);
                        meta_blob.put_u32(encoder.builder.intern_string(ds));
                    } else {
                        meta_blob.put_u8(0);
                    }
                }
                meta_blob.put_u32(sm.type_bindings.len() as u32);
                for &(sym, ty) in &sm.type_bindings {
                    meta_blob.put_u32(encoder.encode_sym(sym));
                    meta_blob.put_u32(encoder.encode_term(ty, 0));
                }
            }
            if let Some(link_name) = &ext_link_name_opt {
                meta_blob.put_u32(encoder.builder.intern_string(link_name));
            }
            if let Some(feats) = &target_features_opt {
                meta_blob.put_u32(encoder.builder.intern_string(feats));
            }
            if let Some(cb_decl) = pipeline_projection_opt {
                meta_blob.put_u32(encoder.encode_decl_ref(cb_decl));
            }
            if let Some(c) = const_opt {
                meta_blob.put_u32(encoder.encode_term(c.ty, 0));
            }
            if let Some(syms) = symbol_enum_opt {
                meta_blob.put_u32(syms.len() as u32);
                for s in syms {
                    meta_blob.put_u32(encoder.encode_sym(s));
                }
            }
            if let Some(defaults) = member_defaults_opt {
                meta_blob.put_u32(defaults.len() as u32);
                for d in defaults {
                    let encoded = d.map_or(u32::MAX, |t| encoder.encode_term(t, 0));
                    meta_blob.put_u32(encoded);
                }
            }
            if decl_builtin_anchor != 0 {
                meta_blob.put_u32(decl_builtin_anchor);
            }
            if let Some(&(local, ordered, bits)) = attrs {
                meta_blob.put_u32(encoder.encode_term(local, 0));
                meta_blob.put_u32(encoder.encode_term(ordered, 0));
                meta_blob.put_u64(bits.bits());
            }
            if let Some(members) = member_attrs {
                meta_blob.put_u32(members.len() as u32);
                for &object in members {
                    meta_blob.put_u32(encoder.encode_term(object, 0));
                }
            }
            if let Some(wt) = where_template_opt {
                meta_blob.put_u32(wt.span.start);
                meta_blob.put_u32(wt.span.end);
                meta_blob.put_u32(wt.slots.len() as u32);
                for slot in &wt.slots {
                    match slot {
                        fcu::WhereTemplateSlot::Open {
                            name,
                            open_index,
                            sort,
                            domain,
                            default_val,
                            is_variadic,
                            is_quote,
                            span,
                        } => {
                            meta_blob.put_u8(0);
                            meta_blob.put_u32(encoder.encode_sym(*name));
                            meta_blob.put_u32(*open_index);
                            meta_blob.put_u8(*sort as u8);
                            meta_blob.put_u32(encoder.encode_term(*domain, 0));
                            let def_enc = if *default_val == TermId::ANY_TYPE {
                                u32::MAX
                            } else {
                                encoder.encode_term(*default_val, 0)
                            };
                            meta_blob.put_u32(def_enc);
                            meta_blob.put_u8(*is_variadic as u8);
                            meta_blob.put_u8(*is_quote as u8);
                            meta_blob.put_u32(span.start);
                            meta_blob.put_u32(span.end);
                        }
                        fcu::WhereTemplateSlot::Fixed {
                            name,
                            term,
                            domain,
                            sort,
                            is_quote,
                            span,
                        } => {
                            meta_blob.put_u8(1);
                            meta_blob.put_u32(encoder.encode_sym(*name));
                            meta_blob.put_u32(encoder.encode_term(*term, 0));
                            meta_blob.put_u32(encoder.encode_term(*domain, 0));
                            meta_blob.put_u8(*sort as u8);
                            meta_blob.put_u8(*is_quote as u8);
                            meta_blob.put_u32(span.start);
                            meta_blob.put_u32(span.end);
                        }
                    }
                }
                meta_blob.put_clauses(&mut encoder, wt.capabilities);
                meta_blob.put_u32(wt.referenced_templates.len() as u32);
                for &rd in &wt.referenced_templates {
                    meta_blob.put_u32(encoder.encode_decl_ref(rd));
                }
            }
            if let Some(ec) = expanded_clauses_opt {
                meta_blob.put_u32(ec.entries.len() as u32);
                for entry in &ec.entries {
                    match entry {
                        fcu::ExpandedClauseEntry::Open {
                            name,
                            def_id,
                            open_index,
                            domain,
                            sort,
                            is_quote,
                            is_variadic,
                        } => {
                            meta_blob.put_u8(0);
                            meta_blob.put_u32(encoder.encode_sym(*name));
                            if let Some((p, i)) = def_id {
                                meta_blob.put_u8(1);
                                meta_blob.put_u32(*p);
                                meta_blob.put_u32(*i);
                            } else {
                                meta_blob.put_u8(0);
                            }
                            meta_blob.put_u32(*open_index);
                            meta_blob.put_u32(encoder.encode_term(*domain, 0));
                            meta_blob.put_u8(*sort as u8);
                            meta_blob.put_u8(*is_quote as u8);
                            meta_blob.put_u8(*is_variadic as u8);
                        }
                        fcu::ExpandedClauseEntry::Fixed {
                            name,
                            def_id,
                            term,
                            domain,
                            sort,
                            is_quote,
                        } => {
                            meta_blob.put_u8(1);
                            meta_blob.put_u32(encoder.encode_sym(*name));
                            if let Some((p, i)) = def_id {
                                meta_blob.put_u8(1);
                                meta_blob.put_u32(*p);
                                meta_blob.put_u32(*i);
                            } else {
                                meta_blob.put_u8(0);
                            }
                            meta_blob.put_u32(encoder.encode_term(*term, 0));
                            meta_blob.put_u32(encoder.encode_term(*domain, 0));
                            meta_blob.put_u8(*sort as u8);
                            meta_blob.put_u8(*is_quote as u8);
                        }
                    }
                }
            }
        }

        // If `include_bodies`, embed a compact `FHF2` per-file directory under
        // `PKG_HIR_FILES_BLOB_KEY` plus one `BodyIndexAndIr` blob per file under
        // `PKG_HIR_FILE_BASE_KEY - file_idx` for O(1) demand-paged upstream monomorphization!
        if include_bodies {
            let mut dir_blob = BlobWriter::new();
            dir_blob.buf.extend_from_slice(&PKG_HIR_FILES_MAGIC);
            let mut dir_entries: Vec<Vec<u32>> = Vec::new();
            let mut file_blobs: Vec<(u32, Vec<u8>)> = Vec::new();
            for raw_fid in 0..fcu.hir.file_count() {
                let fid = FileId(raw_fid as u32);
                let Some(fh) = fcu.hir.file(fid) else {
                    continue;
                };
                if fh.pkg != pkg_id {
                    continue;
                }
                if let FileHirBacking::InMemory { raw_payload, .. } = &fh.backing {
                    if raw_payload.is_empty() {
                        continue;
                    }
                    // Reuse already-decoded `OwnedFileHir` from `exec` when available to avoid
                    // decoding every file in the package a second time during `.flimg` export!
                    let cached_arc = exec.and_then(|e| e.cached_file_hir(fid));
                    let owned_fallback;
                    let decoded: &crate::hir_repr::OwnedFileHir = match cached_arc.as_deref() {
                        Some(d) => d,
                        None => match crate::hir_repr::decode_owned_file_hir(raw_payload) {
                            Ok(d) => {
                                owned_fallback = d;
                                &owned_fallback
                            }
                            Err(_) => continue,
                        },
                    };
                    let mut refs = rustc_hash::FxHashSet::default();
                    decoded.collect_referenced_decls(&mut refs);
                    let mut sorted_refs: Vec<DeclId> = refs.into_iter().collect();
                    sorted_refs.sort_by_key(|d| d.0);
                    let mut own_decls: Vec<DeclId> = decoded.decl_to_item.keys().copied().collect();
                    own_decls.sort_by_key(|d| d.0);
                    let mut own_disk_decls = Vec::with_capacity(own_decls.len());
                    for own_decl in own_decls {
                        own_disk_decls.push(encoder.encode_decl_ref(own_decl));
                    }

                    let file_idx = dir_entries.len() as u32;
                    let mut file_blob = BlobWriter::new();
                    file_blob
                        .buf
                        .reserve(4 + raw_payload.len() + 4 + sorted_refs.len() * 8);
                    file_blob.put_u32(raw_payload.len() as u32);
                    file_blob.buf.extend_from_slice(raw_payload);
                    file_blob.put_u32(sorted_refs.len() as u32);
                    for orig_decl in sorted_refs {
                        let disk_decl = encoder.encode_decl_ref(orig_decl);
                        file_blob.put_u32(orig_decl.0);
                        file_blob.put_u32(disk_decl);
                    }
                    dir_entries.push(own_disk_decls);
                    file_blobs.push((PKG_HIR_FILE_BASE_KEY - file_idx, file_blob.buf));
                }
            }
            dir_blob.put_u32(dir_entries.len() as u32);
            for own_disk_decls in dir_entries {
                dir_blob.put_u32(own_disk_decls.len() as u32);
                for d in own_disk_decls {
                    dir_blob.put_u32(d);
                }
            }
            encoder
                .builder
                .body_blobs
                .push((PKG_HIR_FILES_BLOB_KEY, 0, 0, dir_blob.buf));
            for (blob_key, blob_bytes) in file_blobs {
                encoder
                    .builder
                    .body_blobs
                    .push((blob_key, 0, 0, blob_bytes));
            }
        }
    }

    builder
        .body_blobs
        .push((PKG_SEMANTIC_META_BLOB_KEY, 0, 0, meta_blob.buf));

    for (local_idx, &(decl, meta)) in pkg_decls.iter().enumerate() {
        let name_str = fcu.pool.sym_str(meta.name).to_owned();
        let name_str_idx = builder.intern_string(&name_str);
        let safety_level = fcu
            .decls
            .sigs
            .get(decl.0)
            .map_or(SafetyLevel::Safe, |s| s.safety_level) as u8;
        let body_hash = fcu
            .deps
            .fingerprint(Dependee::SrcBodyHash(decl))
            .unwrap_or(0)
            .to_le_bytes();
        let (extra_start, extra_len) = match (decl_to_def.get(&decl), pkg_def_base) {
            (Some(&(_def_pkg, def_index)), Some(base)) => match def_index.checked_sub(base) {
                Some(rel_offset) => (rel_offset, 1),
                None => (0, 0),
            },
            (Some(&(def_pkg, def_index)), None) => (def_index, def_pkg.saturating_add(1)),
            (None, _) => (0, 0),
        };

        builder.decls.push(DeclEntryPod {
            kind: meta.kind as u8,
            safety_level,
            boundary: meta.boundary as u8,
            _pad: 0,
            flags: meta.flags.bits(),
            sig_term: sig_indices[local_idx],
            layout_offset: 0,
            const_val: const_indices[local_idx],
            name_str_idx,
            header_hir_hash: meta.stable_hash.0,
            body_hir_hash: body_hash,
            extra_start,
            extra_len,
        });

        let summary = fcu
            .decls
            .verify_summaries
            .get(decl.0)
            .and_then(|sid| fcu.summaries.get(*sid))
            .copied()
            .unwrap_or_else(FnVerificationSummary::zeroed);
        builder.fn_summaries.push(summary);

        builder.cold_decl_paths.push(fcu.cold_meta.decl_path(decl));

        if meta.parent.is_none() && !matches!(meta.kind, DeclKind::Impl | DeclKind::Module) {
            builder
                .exports
                .push((0, name_str, local_idx as u32, meta.flags.bits()));
        }
    }

    // Upstream `.flimg` snapshots are content-addressed by package Merkle keys and never mount
    // global session-wide CSR dependency graphs; avoid serializing every session unit's edges
    // redundantly into every exported upstream package!
    builder.dep_snapshot = None;
    builder.build_observations = fcu.build_observations.observations_for_pkg(pkg_id);
    builder
}

/// Open a package from disk and mount it in upstream order.
pub fn mount_upstream_flimg(
    fcu: &mut Fcu,
    name: &str,
    semantic_id: u64,
    flags: PackageFlags,
    merkle_key: [u8; 32],
    path: &Path,
    def_binding: Option<(u32, u32)>,
    report: &mut IngestReport,
) -> Result<PackageId, FlimgError> {
    mount_mapped_flimg(
        fcu,
        name,
        semantic_id,
        flags,
        merkle_key,
        Box::new(MappedFlimg::open_standalone(path)?),
        def_binding,
        report,
    )
}

/// Mount the same immutable package selected during cache revalidation.
/// Must be called in topological upstream order before ingesting dirty/source packages so
/// `ImportTable` bindings resolve against already-mounted upstream `StableDefHash128`s and
/// `report.def_to_decl` carries every upstream `resolve::DefId -> DeclId` binding.
pub fn mount_mapped_flimg(
    fcu: &mut Fcu,
    name: &str,
    semantic_id: u64,
    flags: PackageFlags,
    merkle_key: [u8; 32],
    mut flimg: Box<MappedFlimg>,
    def_binding: Option<(u32, u32)>,
    report: &mut IngestReport,
) -> Result<PackageId, FlimgError> {
    // Reject stale `.flimg` images from an older ABI hash cleanly.
    if flimg.header().compiler_abi_hash != FLIMG_COMPILER_ABI_HASH {
        return Err(FlimgError::CorruptSection("compiler ABI hash mismatch"));
    }

    // Validate this mapping before publishing any part of the package.
    if flimg.header().package_identity != semantic_id || flimg.header().pkg_merkle_key != merkle_key
    {
        return Err(FlimgError::CorruptSection(
            "package identity or key mismatch",
        ));
    }
    let obs = flimg.build_observations()?;
    let local_decl_base = fcu.decls.decl_count();
    flimg.bind_imports(fcu, local_decl_base)?;
    let flimg: Arc<MappedFlimg> = flimg.into();

    let (modules, records) = decode_semantic_meta_blob(
        flimg
            .body_ir_bytes(PKG_SEMANTIC_META_BLOB_KEY)?
            .ok_or(FlimgError::CorruptSection("missing semantic metadata"))?,
    )?;
    if records.len() != flimg.header().sections[SectionId::DeclTable as usize].elem_count as usize {
        return Err(FlimgError::CorruptSection("definition count mismatch"));
    }
    let meta_recs = Some(records);

    let pkg_sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let pkg_id_preview = PackageId(fcu.packages.len() as u16);
    let root_mod = fcu.modules.add_module(pkg_id_preview, None, true, pkg_sym);

    let pkg_id = fcu.packages.push_package(PackageEntry {
        id: pkg_id_preview,
        name: pkg_sym,
        semantic_id,
        flags,
        merkle_key,
        root_module: root_mod,
        tests: Box::new([]),
        mounted_flimg: Some(Arc::clone(&flimg)),
    });
    debug_assert_eq!(pkg_id, pkg_id_preview);
    report.packages.push(pkg_id);

    if flags.contains(PackageFlags::BUILTIN_IMPL_EXEMPT) {
        fcu.protocols.builtin_implementation_packages.insert(pkg_id);
    }

    fcu.build_observations.record_pkg_batch(pkg_id, &obs);

    let local_decl_count = flimg.header().sections[SectionId::DeclTable as usize].elem_count;
    let file_id = FileId(fcu.hir.file_count() as u32);
    let path_sym = fcu
        .pool
        .intern_sym(ThreadId::MAIN, &format!("<flimg:{name}>"));

    // Per-`.flimg` string_idx -> SymId memo table so every string in `StringPool` is interned into
    // `fcu.pool` at most once across declarations, params, fields, variants, and terms.
    let str_pool = flimg.string_pool()?;
    let decl_entries = flimg.decl_entries()?;
    let mut sym_cache: Vec<OptSymId> = vec![OptSymId::NONE; str_pool.len()];

    // Register Section 11 (`ColdMetaSection`) lazily so mounting never faults in or allocates
    // 19k+ cold canonical path strings unless actually queried.
    fcu.cold_meta.register_flimg_decl_paths(
        local_decl_base,
        local_decl_count,
        Arc::clone(&flimg),
        name.to_string(),
    );

    // Restore package-local submodule `ModuleId`s so module-scoped CGU partitioning matches
    // cold-from-source builds identically (`module_rel == 0` -> `root_mod`).
    let mut mod_table = vec![root_mod];
    for (parent, name_index) in modules {
        let m_sym = intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, name_index);
        let mid = fcu
            .modules
            .add_module(pkg_id, Some(mod_table[parent as usize]), false, m_sym);
        mod_table.push(mid);
    }

    // Pass 1: Allocate all `DeclMeta`s (with accurate `parent` resolved via `open_and_bind_with_base`)
    // so intra-package `Nominal` / `ValFunction` / `Impl` / `Deriver` terms and parent links resolve!
    report.decls.reserve(local_decl_count as usize);
    report.def_to_decl.reserve(local_decl_count as usize);
    let mut decl_ids = Vec::with_capacity(local_decl_count as usize);
    for local_idx in 0..local_decl_count {
        let pod = decl_entries
            .get(local_idx as usize)
            .copied()
            .ok_or(FlimgError::OutOfBounds {
                what: "decl",
                index: local_idx,
                len: decl_entries.len() as u32,
            })?;
        let kind = DeclKind::from_u8(pod.kind).unwrap_or(DeclKind::Function);
        let decl_flags = DeclFlags::from_bits_truncate(pod.flags);
        let boundary = ContractBoundary::from_u8(pod.boundary).unwrap_or(ContractBoundary::Public);
        let (name_str, name_sym): (std::borrow::Cow<'_, str>, SymId) =
            if let Ok(s) = str_pool.get(pod.name_str_idx) {
                let sym = if let Some(slot) = sym_cache.get(pod.name_str_idx as usize)
                    && let Some(cached) = slot.get()
                {
                    cached
                } else {
                    let sym = fcu.pool.intern_sym(ThreadId::MAIN, s);
                    if let Some(slot) = sym_cache.get_mut(pod.name_str_idx as usize) {
                        *slot = OptSymId::some(sym);
                    }
                    sym
                };
                (std::borrow::Cow::Borrowed(s), sym)
            } else {
                let fallback = format!("upstream_{local_idx}");
                let sym = fcu.pool.intern_sym(ThreadId::MAIN, &fallback);
                (std::borrow::Cow::Owned(fallback), sym)
            };
        let stable_hash = StableDefHash128(pod.header_hir_hash);
        let parent = meta_recs
            .as_ref()
            .and_then(|recs| recs.get(local_idx as usize))
            .map(|r| r.parent_disk)
            .filter(|&p| p != u32::MAX)
            .map(|p| OptDeclId::some(flimg.resolve_disk_decl(p)))
            .unwrap_or(OptDeclId::NONE);
        let decl_module = meta_recs
            .as_ref()
            .and_then(|recs| recs.get(local_idx as usize))
            .and_then(|r| mod_table.get(r.module_rel as usize).copied())
            .unwrap_or(root_mod);

        let decl_id = fcu.decls.alloc_static_decl(DeclMeta {
            pkg: pkg_id,
            kind,
            boundary,
            file: file_id,
            module: decl_module,
            flags: decl_flags,
            hir_item: local_idx,
            name: name_sym,
            parent,
            stable_hash,
        });
        debug_assert_eq!(decl_id.0, local_decl_base + local_idx);

        if pod.extra_len > 0 {
            let (def_pkg, def_index) = match def_binding {
                Some((cur_res_id, cur_def_base)) => {
                    (cur_res_id, cur_def_base.wrapping_add(pod.extra_start))
                }
                None => (pod.extra_len - 1, pod.extra_start),
            };
            report.def_to_decl.insert((def_pkg, def_index), decl_id);
        }

        report.decls.push(decl_id);
        decl_ids.push(decl_id);
        if decl_flags.contains(DeclFlags::IS_LOCAL_IMPL) {
            continue;
        }
        if parent.is_none() {
            if !matches!(kind, DeclKind::Impl | DeclKind::Module) {
                fcu.modules.insert_export(root_mod, name_sym, decl_id);
                if kind == DeclKind::Trait {
                    fcu.modules.add_exported_trait(root_mod, decl_id);
                }
            }
            report
                .name_to_decl
                .insert((pkg_id, name_str.into_owned()), decl_id);
        }
    }

    // Pass 2: Decode `TermSection` once and restore ALL semantic tables + `FrozenImplIndex` + `FrozenInherentIndex`!
    let term_table = decode_flimg_term_table(
        &flimg,
        str_pool,
        &fcu.pool,
        &fcu.runtime_origins,
        &mut sym_cache,
    )?;
    let fn_summaries = flimg.fn_summaries().unwrap_or(&[]);
    let mut impl_buckets: FxHashMap<(DeclId, TypeHeadKey), Vec<DeclId>> = FxHashMap::default();
    let mut impl_blankets: FxHashMap<DeclId, Vec<DeclId>> = FxHashMap::default();

    // Register concentrated `.BitVec'builtin` bindings before indexing impls so polymorphic
    // `BitVec<N>` impls canonicalize to `PrimitiveBitVec(0)` regardless of declaration order.
    if let Some(recs) = meta_recs.as_ref() {
        for (&decl_id, rec) in decl_ids.iter().zip(recs.iter()) {
            let load_object = |idx: u32| {
                let object = term_table
                    .get(idx as usize)
                    .copied()
                    .ok_or(FlimgError::CorruptSection("attribute object index"))?;
                let TermData::ValRecord(entries) = fcu.pool.view(object) else {
                    return Err(FlimgError::CorruptSection("expected attribute object"));
                };
                for (key, _) in entries {
                    let name = fcu.pool.sym_str(key);
                    if name.starts_with("__flurry_")
                        && !comptime_vm::reflection::OFFICIAL_ATTRIBUTE_KEYS.contains(&name)
                    {
                        return Err(FlimgError::CorruptSection("unknown reserved attribute"));
                    }
                }
                Ok(object)
            };
            if let Some((local, ordered, raw_bits)) = rec.attributes {
                let bits = DeclAttrBits::from_bits(raw_bits)
                    .ok_or(FlimgError::CorruptSection("attribute facts"))?;
                let local = load_object(local)?;
                let ordered = load_object(ordered)?;
                fcu.decls
                    .attributes
                    .publish(decl_id.0, (local, ordered, bits));
            }
            if let Some(members) = &rec.member_attributes {
                let objects = members
                    .iter()
                    .copied()
                    .map(load_object)
                    .collect::<Result<Vec<_>, _>>()?;
                fcu.decls.member_attributes.publish(decl_id.0, objects);
            }
            if rec.is_builtin_bitvec {
                fcu.decls.register_builtin_bitvec(decl_id);
            }
            if rec.is_builtin_arb_int {
                fcu.decls.register_builtin_arb_int(decl_id);
            }
            if let Some(anchor) = fcu::BuiltinAttrId::from_code(rec.builtin_anchor) {
                fcu.decls.set_builtin_anchor(decl_id, anchor);
                if let Some(meta) = fcu.decls.meta(decl_id).copied() {
                    crate::ingest::register_protocol_by_anchor(fcu, anchor, meta.kind, decl_id);
                }
                if fcu.protocols.default_allocator_decl == Some(decl_id) {
                    let _ = fcu
                        .runtime_origins
                        .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
                    let digest =
                        flurry_hash::Sha256::digest(b"flurry:std.mem.DefaultAllocator.default");
                    let _ = fcu.pool.register_global_runtime(GlobalRuntimeDescriptor {
                        owner: decl_id,
                        field_path: vec![0],
                        digest,
                        label: "std.mem.DefaultAllocator.default".to_string(),
                    });
                }
            }
        }
    }

    for (local_idx, (&decl_id, pod)) in decl_ids.iter().zip(decl_entries).enumerate() {
        let sig_term = if pod.sig_term > 0 {
            term_table
                .get((pod.sig_term - 1) as usize)
                .copied()
                .unwrap_or(TermId::VOID)
        } else {
            TermId::VOID
        };
        let safety_level = SafetyLevel::from_u8(pod.safety_level).unwrap_or(SafetyLevel::Safe);
        let rec = meta_recs.as_ref().and_then(|recs| recs.get(local_idx));

        let extras = rec.and_then(|r| r.sig_extras.as_ref());
        if let Some(se) = extras
            && let Some(slot) = se.effect_catch_slot
        {
            let (params, _) = crate::exprs::try_extract_callable_sig(&fcu.pool, sig_term)
                .map_err(|_| FlimgError::CorruptSection("missing effect request signature"))?;
            if slot as usize > params.len()
                || params.len() != se.param_domains.len()
                || fcu.decls.is_direct_passing(decl_id)
                || !fcu.decls.meta(decl_id).is_some_and(|m| {
                    matches!(m.kind, DeclKind::Effect | DeclKind::EffectOp)
                        && !m
                            .flags
                            .intersects(DeclFlags::IS_ASYNC_EFFECT | DeclFlags::IS_DIRECT_PASSING)
                })
            {
                return Err(FlimgError::CorruptSection("invalid effect catch slot"));
            }
            fcu.decls.effect_catch_slots.publish(decl_id.0, slot);
        }
        if pod.sig_term > 0 {
            let sig_data = if let Some(se) = extras {
                let param_domains =
                    materialize_term_slice(&se.param_domains, &fcu.pool, &term_table);
                let normal_params = match &se.normal_params {
                    RawNormalParams::Terms(ts) if *ts == se.param_domains => param_domains,
                    RawNormalParams::Terms(ts) => {
                        materialize_term_slice(ts, &fcu.pool, &term_table)
                    }
                    RawNormalParams::ParamDecls(ps) => {
                        materialize_params(ps, str_pool, &fcu.pool, &term_table, &mut sym_cache)
                    }
                };
                let capabilities = materialize_clauses(
                    &se.capabilities,
                    &flimg,
                    str_pool,
                    &fcu.pool,
                    &mut sym_cache,
                    &term_table,
                );
                let requirements = if se.requirements == se.capabilities {
                    capabilities
                } else {
                    materialize_clauses(
                        &se.requirements,
                        &flimg,
                        str_pool,
                        &fcu.pool,
                        &mut sym_cache,
                        &term_table,
                    )
                };
                DeclSigData {
                    sig: sig_term,
                    type_params: materialize_params(
                        &se.type_params,
                        str_pool,
                        &fcu.pool,
                        &term_table,
                        &mut sym_cache,
                    ),
                    normal_params,
                    param_domains,
                    capabilities,
                    requirements,
                    result_guarantees: if se.result_guarantees.is_empty() {
                        ExtraSlice::EMPTY
                    } else {
                        fcu.pool.alloc_extra(ThreadId::MAIN, &se.result_guarantees)
                    },
                    defaults: if se.defaults.is_empty() {
                        ExtraSlice::EMPTY
                    } else {
                        fcu.pool.alloc_extra(ThreadId::MAIN, &se.defaults)
                    },
                    lexical_plan_id: se.lexical_plan_id,
                    safety_level,
                    attrs: DeclAttrBits::from_bits_truncate(se.attrs_bits),
                }
            } else {
                DeclSigData {
                    sig: sig_term,
                    type_params: ExtraSlice::EMPTY,
                    normal_params: ExtraSlice::EMPTY,
                    param_domains: ExtraSlice::EMPTY,
                    capabilities: ExtraSlice::EMPTY,
                    requirements: ExtraSlice::EMPTY,
                    result_guarantees: ExtraSlice::EMPTY,
                    defaults: ExtraSlice::EMPTY,
                    lexical_plan_id: 0,
                    safety_level,
                    attrs: DeclAttrBits::empty(),
                }
            };
            fcu.decls.sigs.publish(decl_id.0, sig_data);
        }

        if pod.const_val > 0 {
            let val = term_table
                .get((pod.const_val - 1) as usize)
                .copied()
                .unwrap_or(TermId::VAL_UNIT);
            let const_ty = rec
                .and_then(|r| r.const_ty)
                .and_then(|idx| term_table.get(idx as usize).copied())
                .unwrap_or(sig_term);
            fcu.decls
                .consts
                .publish(decl_id.0, ConstValData { ty: const_ty, val });
        }

        if let Some(rec) = rec {
            if let Some(a) = &rec.alias {
                let target_ty = term_table
                    .get(a.target_ty as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE);
                let scope = if a.scope_disk == u32::MAX {
                    OptDeclId::NONE
                } else {
                    OptDeclId::some(flimg.resolve_disk_decl(a.scope_disk))
                };
                fcu.decls.aliases.publish(
                    decl_id.0,
                    AliasDefData {
                        target_ty,
                        scope,
                        type_views: ExtraSlice::EMPTY,
                        is_abstract: a.is_abstract,
                    },
                );
            }
            if let Some(n) = &rec.nominal {
                let fields_vec: Vec<SynthFieldSpec> = n
                    .fields
                    .iter()
                    .map(|&(name_idx, ty_idx)| SynthFieldSpec {
                        name: intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, name_idx),
                        ty: term_table
                            .get(ty_idx as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE),
                    })
                    .collect();
                let variants_vec: Vec<SynthVariantSpec> = n
                    .variants
                    .iter()
                    .map(|(vname_idx, shape_raw, vfields)| {
                        let shape = match shape_raw {
                            1 => VariantShape::Tuple,
                            2 => VariantShape::Struct,
                            _ => VariantShape::Unit,
                        };
                        let fs: SmallVec<[SynthFieldSpec; 4]> = vfields
                            .iter()
                            .map(|&(fn_idx, ft_idx)| SynthFieldSpec {
                                name: intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, fn_idx),
                                ty: term_table
                                    .get(ft_idx as usize)
                                    .copied()
                                    .unwrap_or(TermId::ANY_TYPE),
                            })
                            .collect();
                        SynthVariantSpec {
                            name: intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, *vname_idx),
                            shape,
                            fields: fs,
                        }
                    })
                    .collect();
                let nf_result_ty = if n.nf_result_ty == u32::MAX {
                    OptTermId::NONE
                } else {
                    OptTermId::some(
                        term_table
                            .get(n.nf_result_ty as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE),
                    )
                };
                fcu.decls.nominals.publish(
                    decl_id.0,
                    NominalHeaderData {
                        kind: DeclKind::from_u8(n.kind).unwrap_or(DeclKind::Struct),
                        packed_mode: n.packed_mode,
                        is_sized: n.is_sized,
                        is_comptime_only: n.is_comptime_only,
                        align_override: n.align_override,
                        type_params: materialize_params(
                            &n.type_params,
                            str_pool,
                            &fcu.pool,
                            &term_table,
                            &mut sym_cache,
                        ),
                        fields: encode_synth_fields(&fcu.pool, ThreadId::MAIN, &fields_vec),
                        variants: encode_synth_variants(&fcu.pool, ThreadId::MAIN, &variants_vec),
                        nf_result_ty,
                    },
                );
                if n.is_volatile {
                    fcu.decls.nominal_volatile.publish(decl_id.0, true);
                }
                if n.is_intrinsic_enum {
                    fcu.decls.set_intrinsic_enum(decl_id);
                }
                if let Some(anchor) = fcu::BuiltinAttrId::from_code(n.builtin_anchor) {
                    fcu.decls.set_builtin_anchor(decl_id, anchor);
                }
                if !n.volatile_fields.is_empty() {
                    let vf_slice = fcu.pool.alloc_extra(ThreadId::MAIN, &n.volatile_fields);
                    fcu.decls
                        .nominal_volatile_fields
                        .publish(decl_id.0, vf_slice);
                }
                if !n.field_aligns.is_empty() {
                    let fa_slice = fcu.pool.alloc_extra(ThreadId::MAIN, &n.field_aligns);
                    fcu.decls.nominal_field_aligns.publish(decl_id.0, fa_slice);
                }
                if !n.field_flags.is_empty() {
                    fcu.decls
                        .nominal_field_flags
                        .publish(decl_id.0, n.field_flags.clone().into_boxed_slice());
                }
            }
            if let Some(l) = &rec.layout {
                let field_offsets = if l.field_offsets.is_empty() {
                    ExtraSlice::EMPTY
                } else {
                    fcu.pool.alloc_extra(ThreadId::MAIN, &l.field_offsets)
                };
                fcu.decls.layouts.publish(
                    decl_id.0,
                    NominalLayoutData {
                        size_bytes: l.size_bytes,
                        align_bytes: l.align_bytes,
                        field_offsets,
                        bit_packed_valid: l.bit_packed_valid,
                        is_formed_nullary: l.is_formed_nullary,
                    },
                );
            }
            if let Some(pe) = &rec.pattern_enum {
                let mut variants = Vec::with_capacity(pe.variants.len());
                for v in &pe.variants {
                    let mut fields = Vec::with_capacity(v.fields.len());
                    for f in &v.fields {
                        let name =
                            intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, f.name_str);
                        let ty = term_table
                            .get(f.ty as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        fields.push(fcu::PatternEnumFieldSpec {
                            name,
                            bit_start: f.bit_start,
                            bit_width: f.bit_width,
                            ty,
                        });
                    }
                    variants.push(fcu::PatternEnumVariantSpec {
                        bit_width: v.bit_width,
                        fixed_mask: v.fixed_mask,
                        fixed_value: v.fixed_value,
                        ranges: v.ranges.clone(),
                        fields,
                    });
                }
                fcu.pattern_enums.write().insert(
                    decl_id,
                    fcu::PatternEnumLayout {
                        bit_width: pe.bit_width,
                        is_dst: pe.is_dst,
                        variants,
                    },
                );
            }
            if let Some(sym_indices) = &rec.symbol_enum_syms {
                let syms: Vec<SymId> = sym_indices
                    .iter()
                    .map(|&s_idx| intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, s_idx))
                    .collect();
                fcu.symbol_enums.write().insert(decl_id, syms);
            }
            if let Some(default_indices) = &rec.member_default_terms {
                let defaults: Vec<Option<TermId>> = default_indices
                    .iter()
                    .map(|&t_idx| {
                        if t_idx == u32::MAX {
                            None
                        } else {
                            term_table.get(t_idx as usize).copied()
                        }
                    })
                    .collect();
                fcu.member_default_values.write().insert(decl_id, defaults);
            }
            if let Some(sm) = &rec.synth_method {
                let target_ty = term_table
                    .get(sm.target_ty as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE);
                let return_type = term_table
                    .get(sm.return_type as usize)
                    .copied()
                    .unwrap_or(TermId::VOID);
                let body_source = str_pool.get(sm.body_source_str).unwrap_or("").to_string();
                let params: Vec<(SymId, TermId)> = sm
                    .params
                    .iter()
                    .map(|&(s_idx, t_idx)| {
                        let sym = intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, s_idx);
                        let ty = term_table
                            .get(t_idx as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        (sym, ty)
                    })
                    .collect();
                let type_bindings: Vec<(SymId, TermId)> = sm
                    .type_bindings
                    .iter()
                    .map(|&(s_idx, t_idx)| {
                        let sym = intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, s_idx);
                        let ty = term_table
                            .get(t_idx as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE);
                        (sym, ty)
                    })
                    .collect();
                let param_defaults: Vec<(bool, Option<String>)> = sm
                    .param_defaults
                    .iter()
                    .map(|&(is_named, def_str_opt)| {
                        let def_src =
                            def_str_opt.map(|s_idx| str_pool.get(s_idx).unwrap_or("").to_string());
                        (is_named, def_src)
                    })
                    .collect();
                let scope_module = fcu.decls.meta(decl_id).map_or(root_mod, |m| m.module);
                fcu.decls.synth_methods.write().insert(
                    decl_id,
                    fcu::SynthMethodData {
                        target_ty,
                        params,
                        param_defaults,
                        return_type,
                        body_source,
                        type_bindings,
                        scope_pkg: pkg_id,
                        scope_file: file_id,
                        scope_module,
                    },
                );
            }
            if let Some(link_str_idx) = rec.ext_link_name_str
                && let Ok(link_name) = str_pool.get(link_str_idx)
            {
                fcu.decls
                    .external_link_names
                    .write()
                    .insert(decl_id, link_name.to_string());
            }
            if let Some(tf_str_idx) = rec.target_features_str
                && let Ok(tf) = str_pool.get(tf_str_idx)
            {
                fcu.decls.set_target_features(decl_id, tf.to_string());
            }
            if let Some(cb_disk) = rec.pipeline_projection_disk {
                let cb_decl = flimg.resolve_disk_decl(cb_disk);
                fcu.decls.set_pipeline_projection(decl_id, cb_decl);
            }
            if let Some(tr) = &rec.trait_hdr {
                let self_param = term_table
                    .get(tr.self_param as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE);
                let members_vec: Vec<DeclId> = tr
                    .members
                    .iter()
                    .map(|&d| flimg.resolve_disk_decl(d))
                    .collect();
                let phases_vec: Vec<ImplPhase> = tr
                    .member_phases
                    .iter()
                    .map(|&p| match p {
                        1 => ImplPhase::Comptime,
                        2 => ImplPhase::Both,
                        _ => ImplPhase::Runtime,
                    })
                    .collect();
                fcu.decls.traits.publish(
                    decl_id.0,
                    TraitHeaderData {
                        self_param,
                        type_params: materialize_params(
                            &tr.type_params,
                            str_pool,
                            &fcu.pool,
                            &term_table,
                            &mut sym_cache,
                        ),
                        members: encode_decl_slice(&fcu.pool, ThreadId::MAIN, &members_vec),
                        member_phases: encode_phase_slice(&fcu.pool, ThreadId::MAIN, &phases_vec),
                        super_capabilities: materialize_clauses(
                            &tr.super_capabilities,
                            &flimg,
                            str_pool,
                            &fcu.pool,
                            &mut sym_cache,
                            &term_table,
                        ),
                    },
                );
            }
            if let Some(imp) = &rec.impl_hdr {
                let trait_decl = if imp.trait_disk == u32::MAX {
                    DeclId(u32::MAX)
                } else {
                    flimg.resolve_disk_decl(imp.trait_disk)
                };
                let subject = term_table
                    .get(imp.subject as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE);
                let phase = match imp.phase {
                    1 => ImplPhase::Comptime,
                    2 => ImplPhase::Both,
                    _ => ImplPhase::Runtime,
                };
                let named_impl = if imp.named_impl_str == u32::MAX {
                    OptSymId::NONE
                } else {
                    OptSymId::some(intern_flimg_str(
                        str_pool,
                        &fcu.pool,
                        &mut sym_cache,
                        imp.named_impl_str,
                    ))
                };
                let assoc_vec: Vec<DeclId> = imp
                    .assoc_recipes
                    .iter()
                    .map(|&d| flimg.resolve_disk_decl(d))
                    .collect();
                let methods_vec: Vec<DeclId> = imp
                    .methods
                    .iter()
                    .map(|&d| flimg.resolve_disk_decl(d))
                    .collect();
                let hdr = ImplHeaderData {
                    trait_decl,
                    subject,
                    type_params: materialize_params(
                        &imp.type_params,
                        str_pool,
                        &fcu.pool,
                        &term_table,
                        &mut sym_cache,
                    ),
                    clauses: materialize_clauses(
                        &imp.clauses,
                        &flimg,
                        str_pool,
                        &fcu.pool,
                        &mut sym_cache,
                        &term_table,
                    ),
                    phase,
                    named_impl,
                    assoc_recipes: encode_decl_slice(&fcu.pool, ThreadId::MAIN, &assoc_vec),
                    methods: encode_decl_slice(&fcu.pool, ThreadId::MAIN, &methods_vec),
                };
                fcu.decls.impls.publish(decl_id.0, hdr);

                // Populate `FrozenImplIndex` / `FrozenInherentIndex` from restored `ImplHeaderData`!
                let head = fcu.canonicalize_type_head(type_head_key_of_term(&fcu.pool, subject));
                if !DeclFlags::from_bits_truncate(pod.flags).contains(DeclFlags::IS_LOCAL_IMPL) {
                    if trait_decl.0 != u32::MAX {
                        if named_impl.is_none() {
                            if head.kind == TypeHeadKind::Any {
                                impl_blankets.entry(trait_decl).or_default().push(decl_id);
                            } else {
                                impl_buckets
                                    .entry((trait_decl, head))
                                    .or_default()
                                    .push(decl_id);
                            }
                        }
                    } else if head.kind != TypeHeadKind::Any {
                        for &m_decl in &methods_vec {
                            if let Some(m_meta) = fcu.decls.meta(m_decl) {
                                fcu.inherent_index.insert(head, m_meta.name, m_decl);
                            }
                        }
                        for &a_decl in &assoc_vec {
                            if let Some(a_meta) = fcu.decls.meta(a_decl) {
                                fcu.inherent_index.insert(head, a_meta.name, a_decl);
                            }
                        }
                    }
                }
            }
            if let Some(ar) = &rec.assoc {
                let impl_decl = flimg.resolve_disk_decl(ar.impl_disk);
                let member_decl = flimg.resolve_disk_decl(ar.member_disk);
                let equation_term = if ar.equation_term == u32::MAX {
                    OptTermId::NONE
                } else {
                    OptTermId::some(
                        term_table
                            .get(ar.equation_term as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE),
                    )
                };
                fcu.decls.assoc_recipes.publish(
                    decl_id.0,
                    AssociatedRecipeData {
                        impl_decl,
                        member_decl,
                        equation_term,
                        init_body: BodyIrHandle::NONE,
                    },
                );
            }
            if let Some(st) = &rec.static_data {
                let ty = term_table
                    .get(st.ty as usize)
                    .copied()
                    .unwrap_or(TermId::ANY_TYPE);
                let init = term_table
                    .get(st.init as usize)
                    .copied()
                    .unwrap_or(TermId::VAL_UNIT);
                fcu.decls.statics.publish(
                    decl_id.0,
                    StaticData {
                        ty,
                        init,
                        is_mut: st.is_mut,
                        volatile: st.volatile,
                    },
                );
            }
            if let Some(od) = &rec.open_def {
                let result_annotation = if od.result_annotation == u32::MAX {
                    OptTermId::NONE
                } else {
                    OptTermId::some(
                        term_table
                            .get(od.result_annotation as usize)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE),
                    )
                };
                fcu.decls.open_defs.publish(
                    decl_id.0,
                    OpenDefData {
                        param_annotations: materialize_term_slice(
                            &od.param_annotations,
                            &fcu.pool,
                            &term_table,
                        ),
                        result_annotation,
                        default_deps: if od.default_deps.is_empty() {
                            ExtraSlice::EMPTY
                        } else {
                            fcu.pool.alloc_extra(ThreadId::MAIN, &od.default_deps)
                        },
                        ordinary_behavior_body: BodyIrHandle::NONE,
                        has_default_behavior: od.has_default_behavior,
                        requires_open_instance: od.requires_open_instance,
                    },
                );
            }
            if let Some(c) = &rec.contract {
                let alloc_words = |pool: &SemanticPool, words: &[u32]| {
                    if words.is_empty() {
                        ExtraSlice::EMPTY
                    } else {
                        pool.alloc_extra(ThreadId::MAIN, words)
                    }
                };
                let safety_level =
                    SafetyLevel::from_u8(c.safety_level).unwrap_or(SafetyLevel::Safe);
                let boundary =
                    ContractBoundary::from_u8(c.boundary).unwrap_or(ContractBoundary::Private);
                fcu.decls.contracts.publish(
                    decl_id.0,
                    ContractData {
                        preconditions: alloc_words(&fcu.pool, &c.preconditions),
                        postconditions: alloc_words(&fcu.pool, &c.postconditions),
                        decreases: alloc_words(&fcu.pool, &c.decreases),
                        outcomes: alloc_words(&fcu.pool, &c.outcomes),
                        safety_level,
                        boundary,
                    },
                );
            }
            if let Some(wt) = &rec.where_template {
                let slots = wt
                    .slots
                    .iter()
                    .map(|s| match s {
                        RawWhereTemplateSlot::Open {
                            name_str,
                            open_index,
                            sort,
                            domain,
                            default_val,
                            is_variadic,
                            is_quote,
                            span_lo,
                            span_hi,
                        } => fcu::WhereTemplateSlot::Open {
                            name: intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, *name_str),
                            open_index: *open_index,
                            sort: Sort::from_u8(*sort).unwrap_or(Sort::Type),
                            domain: term_table
                                .get(*domain as usize)
                                .copied()
                                .unwrap_or(TermId::TYPE),
                            default_val: if *default_val == u32::MAX {
                                TermId::ANY_TYPE
                            } else {
                                term_table
                                    .get(*default_val as usize)
                                    .copied()
                                    .unwrap_or(TermId::ANY_TYPE)
                            },
                            is_variadic: *is_variadic,
                            is_quote: *is_quote,
                            span: fcu::SourceSpan::new(*span_lo, *span_hi),
                        },
                        RawWhereTemplateSlot::Fixed {
                            name_str,
                            term,
                            domain,
                            sort,
                            is_quote,
                            span_lo,
                            span_hi,
                        } => fcu::WhereTemplateSlot::Fixed {
                            name: intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, *name_str),
                            term: term_table
                                .get(*term as usize)
                                .copied()
                                .unwrap_or(TermId::ANY_TYPE),
                            domain: term_table
                                .get(*domain as usize)
                                .copied()
                                .unwrap_or(TermId::TYPE),
                            sort: Sort::from_u8(*sort).unwrap_or(Sort::Type),
                            is_quote: *is_quote,
                            span: fcu::SourceSpan::new(*span_lo, *span_hi),
                        },
                    })
                    .collect();
                let capabilities = materialize_clauses(
                    &wt.capabilities,
                    &flimg,
                    str_pool,
                    &fcu.pool,
                    &mut sym_cache,
                    &term_table,
                );
                let referenced_templates = wt
                    .referenced_templates
                    .iter()
                    .map(|&d| flimg.resolve_disk_decl(d))
                    .collect();
                fcu.decls.where_templates.publish(
                    decl_id.0,
                    fcu::WhereTemplateData {
                        decl: decl_id,
                        file: fcu::FileId(0),
                        span: fcu::SourceSpan::new(wt.span_lo, wt.span_hi),
                        slots,
                        capabilities,
                        referenced_templates,
                    },
                );
            }
            if let Some(ec_raw) = &rec.expanded_clauses {
                let entries = ec_raw
                    .iter()
                    .map(|e| match e {
                        RawExpandedClauseEntry::Open {
                            name_str,
                            def_id,
                            open_index,
                            domain,
                            sort,
                            is_quote,
                            is_variadic,
                        } => fcu::ExpandedClauseEntry::Open {
                            name: intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, *name_str),
                            def_id: *def_id,
                            open_index: *open_index,
                            domain: term_table
                                .get(*domain as usize)
                                .copied()
                                .unwrap_or(TermId::TYPE),
                            sort: Sort::from_u8(*sort).unwrap_or(Sort::Type),
                            is_quote: *is_quote,
                            is_variadic: *is_variadic,
                        },
                        RawExpandedClauseEntry::Fixed {
                            name_str,
                            def_id,
                            term,
                            domain,
                            sort,
                            is_quote,
                        } => fcu::ExpandedClauseEntry::Fixed {
                            name: intern_flimg_str(str_pool, &fcu.pool, &mut sym_cache, *name_str),
                            def_id: *def_id,
                            term: term_table
                                .get(*term as usize)
                                .copied()
                                .unwrap_or(TermId::ANY_TYPE),
                            domain: term_table
                                .get(*domain as usize)
                                .copied()
                                .unwrap_or(TermId::TYPE),
                            sort: Sort::from_u8(*sort).unwrap_or(Sort::Type),
                            is_quote: *is_quote,
                        },
                    })
                    .collect();
                fcu.decls
                    .expanded_clauses
                    .publish(decl_id.0, fcu::ExpandedHostClauses { entries });
            }
        }

        if let Some(&summary) = fn_summaries.get(local_idx) {
            if summary.summary_hash != [0u8; 16] || summary.flags.0 != 0 {
                let (
                    error_row,
                    effect_row,
                    footprint,
                    reachability,
                    text_regions,
                    flow_elisions,
                    param_contracts,
                    callsite_behaviors,
                    cleanup_sites,
                ) = if let Some(se) = rec.and_then(|r| r.summary_extras.as_ref()) {
                    let er = term_table
                        .get(se.error_row as usize)
                        .copied()
                        .unwrap_or(TermId::EMPTY_ROW);
                    let eff = term_table
                        .get(se.effect_row as usize)
                        .copied()
                        .unwrap_or(TermId::EMPTY_ROW);
                    let sites: Vec<fcu_verify::CleanupSite> = se
                        .cleanup_sites
                        .iter()
                        .filter_map(|&(eid, act, loc, dty_idx)| {
                            let drop_ty = term_table
                                .get(dty_idx as usize)
                                .copied()
                                .unwrap_or(TermId::ANY_TYPE);
                            fcu_verify::CleanupSite::decode([eid, act, loc, drop_ty.0])
                        })
                        .collect();
                    let roots: Vec<TermId> = se
                        .drop_glue_roots
                        .iter()
                        .map(|&idx| {
                            term_table
                                .get(idx as usize)
                                .copied()
                                .unwrap_or(TermId::ANY_TYPE)
                        })
                        .collect();
                    let encoded_cleanup = fcu_verify::encode_cleanup_plan(&sites, &roots);
                    (
                        er,
                        eff,
                        se.footprint.clone(),
                        se.reachability.clone(),
                        se.text_regions.clone(),
                        se.flow_elisions.clone(),
                        se.param_contracts.clone(),
                        se.callsite_behaviors.clone(),
                        encoded_cleanup,
                    )
                } else {
                    (
                        TermId::EMPTY_ROW,
                        TermId::EMPTY_ROW,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    )
                };
                let sid = fcu.summaries.publish(&SummaryInput {
                    flags: summary.flags,
                    safety_level: summary.safety_level_enum(),
                    purity_tier: summary.purity_tier_enum(),
                    memory_effect: summary.memory_effect_enum(),
                    boundary: summary.boundary_enum(),
                    stack_bytes: summary.stack_bytes,
                    stack_bound_kind: summary.stack_bound_kind_enum(),
                    error_row,
                    effect_row,
                    footprint: &footprint,
                    reachability: &reachability,
                    text_regions: &text_regions,
                    flow_elisions: &flow_elisions,
                    param_contracts: &param_contracts,
                    callsite_behaviors: &callsite_behaviors,
                    cleanup_sites: &cleanup_sites,
                });
                fcu.decls.verify_summaries.publish(decl_id.0, sid);
                fcu.deps.set_fingerprint(
                    Dependee::FnSummary(decl_id),
                    u128::from_le_bytes(summary.summary_hash),
                );
            }
        }
    }

    // Merge restored impl buckets and blankets into `fcu.impl_index` without overwriting earlier packages!
    for ((trait_decl, head), new_impls) in impl_buckets {
        let (neg_new, pos_new): (Vec<_>, Vec<_>) = new_impls
            .into_iter()
            .partition(|&d| fcu.decls.is_negative_impl(d));
        if !pos_new.is_empty() {
            let mut combined = fcu.impl_index.lookup_bucket(trait_decl, head);
            combined.extend(pos_new);
            combined.sort();
            combined.dedup();
            fcu.impl_index.publish_bucket(trait_decl, head, combined);
        }
        if !neg_new.is_empty() {
            let mut combined = fcu.impl_index.lookup_negative_bucket(trait_decl, head);
            combined.extend(neg_new);
            combined.sort();
            combined.dedup();
            fcu.impl_index
                .publish_negative_bucket(trait_decl, head, combined);
        }
    }
    for (trait_decl, new_impls) in impl_blankets {
        let (neg_new, pos_new): (Vec<_>, Vec<_>) = new_impls
            .into_iter()
            .partition(|&d| fcu.decls.is_negative_impl(d));
        if !pos_new.is_empty() {
            let mut combined = fcu.impl_index.lookup_blankets(trait_decl);
            combined.extend(pos_new);
            combined.sort();
            combined.dedup();
            fcu.impl_index.publish_blankets(trait_decl, combined);
        }
        if !neg_new.is_empty() {
            let mut combined = fcu.impl_index.lookup_negative_blankets(trait_decl);
            combined.extend(neg_new);
            combined.sort();
            combined.dedup();
            fcu.impl_index
                .publish_negative_blankets(trait_decl, combined);
        }
    }
    fcu.impl_index.freeze();
    fcu.inherent_index.freeze();

    let first_decl = decl_ids.first().map_or(local_decl_base, |d| d.0);
    let _ = fcu.hir.add_file(Arc::new(FileHir {
        file_id,
        pkg: pkg_id,
        module: root_mod,
        path: path_sym,
        backing: FileHirBacking::MappedFlimg {
            flimg,
            local_decl_start: first_decl,
            local_decl_count,
        },
    }));
    report.files.push(file_id);

    Ok(pkg_id)
}

/// Parsed `FHF2` per-file directory for a mounted `.flimg` package: maps each resolved
/// session `DeclId` to its `file_idx` without decoding or BLAKE3-verifying any file HIR blob.
pub struct FlimgHirIndex {
    pub file_count: u32,
    pub decl_to_file_idx: FxHashMap<DeclId, u32>,
}

/// Load ONLY the compact `FHF2` directory for a mounted `.flimg` package (zero `OwnedFileHir`
/// decoding and zero cold blob verification).
pub fn load_flimg_hir_index(flimg: &MappedFlimg) -> Option<FlimgHirIndex> {
    if (flimg.header().flags & fcu::FLIMG_FLAG_HAS_BODIES) == 0 {
        return None;
    }
    let bytes = flimg.body_ir_bytes(PKG_HIR_FILES_BLOB_KEY).ok()??;
    if bytes.len() < 8 || &bytes[0..4] != &PKG_HIR_FILES_MAGIC {
        return None;
    }
    let mut r = BlobReader::new(&bytes[4..]);
    let file_count = r.get_u32().ok()?;
    let mut decl_to_file_idx: FxHashMap<DeclId, u32> = FxHashMap::default();
    for file_idx in 0..file_count {
        let decl_count = r.get_u32().ok()? as usize;
        for _ in 0..decl_count {
            let disk_decl = r.get_u32().ok()?;
            let resolved = flimg.resolve_disk_decl(disk_decl);
            decl_to_file_idx.insert(resolved, file_idx);
        }
    }
    Some(FlimgHirIndex {
        file_count,
        decl_to_file_idx,
    })
}

/// Demand-load and remap ONE individual `OwnedFileHir` (`file_idx`) from a mounted `.flimg`
/// package carrying `FHF2`, BLAKE3-verifying and decoding ONLY that single file's blob!
pub fn load_single_hir_file_from_flimg(
    fcu: &Fcu,
    pkg_id: PackageId,
    flimg: &MappedFlimg,
    file_id: FileId,
    file_idx: u32,
) -> Option<Arc<crate::hir_repr::OwnedFileHir>> {
    if (flimg.header().flags & fcu::FLIMG_FLAG_HAS_BODIES) == 0 {
        return None;
    }
    let blob_key = PKG_HIR_FILE_BASE_KEY.checked_sub(file_idx)?;
    let bytes = flimg.body_ir_bytes(blob_key).ok()??;
    let root_mod = fcu
        .hir
        .file(file_id)
        .map(|f| f.module)
        .unwrap_or(fcu::ModuleId(0));
    let mut r = BlobReader::new(bytes);
    let payload_len = r.get_u32().ok()? as usize;
    if r.pos + payload_len > r.bytes.len() {
        return None;
    }
    let payload = &r.bytes[r.pos..r.pos + payload_len];
    r.pos += payload_len;
    let remap_len = r.get_u32().ok()? as usize;
    let mut remap = FxHashMap::with_capacity_and_hasher(remap_len, Default::default());
    for _ in 0..remap_len {
        let orig = r.get_u32().ok()?;
        let disk = r.get_u32().ok()?;
        let resolved = flimg.resolve_disk_decl(disk);
        remap.insert(DeclId(orig), resolved);
    }
    let mut decoded = crate::hir_repr::decode_owned_file_hir(payload).ok()?;
    decoded.remap_decls(pkg_id, file_id, root_mod, &remap);
    Some(Arc::new(decoded))
}

/// Cold-path helper: locate and decode the single `OwnedFileHir` containing `decl` directly
/// from a mounted `.flimg` (used only for rare cold error diagnostics without an executor handle).
pub fn load_decl_file_from_flimg(
    fcu: &Fcu,
    pkg_id: PackageId,
    flimg: &MappedFlimg,
    file_id: FileId,
    decl: DeclId,
) -> Option<Arc<crate::hir_repr::OwnedFileHir>> {
    let idx = load_flimg_hir_index(flimg)?;
    let &file_idx = idx.decl_to_file_idx.get(&decl)?;
    load_single_hir_file_from_flimg(fcu, pkg_id, flimg, file_id, file_idx)
}

/// Demand-load and remap every embedded per-file [`crate::hir_repr::OwnedFileHir`] from a
/// mounted `.flimg` package carrying [`fcu::FLIMG_FLAG_HAS_BODIES`], returning a map from
/// current-session `DeclId` -> `Arc<OwnedFileHir>`.
pub fn load_package_hir_files_from_flimg(
    fcu: &Fcu,
    pkg_id: PackageId,
    flimg: &MappedFlimg,
    file_id: FileId,
) -> Option<FxHashMap<DeclId, Arc<crate::hir_repr::OwnedFileHir>>> {
    let idx = load_flimg_hir_index(flimg)?;
    let mut decl_to_file: FxHashMap<DeclId, Arc<crate::hir_repr::OwnedFileHir>> =
        FxHashMap::default();
    for file_idx in 0..idx.file_count {
        let arc = load_single_hir_file_from_flimg(fcu, pkg_id, flimg, file_id, file_idx)?;
        for &d in arc.decl_to_item.keys() {
            decl_to_file.insert(d, Arc::clone(&arc));
        }
    }
    Some(decl_to_file)
}
