//! Per-file HIR ingestion & upstream `.flimg` mounting directly into [`Fcu`]
//! (`02-fcu-and-concurrency.md` §2.2.1–2.2.3).
//!
//! Guarantees:
//! - **ZERO whole-world `hir::Package` merging**: every source file is lowered independently
//!   into an immutable, `Send + Sync` per-file [`OwnedFileHir`] encoded directly into
//!   `fcu.hir` (`FileHirBacking::InMemory`), while closed upstream packages mount directly
//!   via `FileHirBacking::MappedFlimg` with zero HIR allocation.
//! - **Deterministic `DeclId(u32)` pre-assignment** strictly ordered by
//!   `(PackageId, sorted FilePath, item order)` before parallel elaboration begins.
//! - **Head-indexed impl/inherent pre-indexing** (`FrozenImplIndex` / `FrozenInherentIndex` /
//!   `HirStore` syntactic impl heads), `Protocols` (`Copy`/`Drop`/`Once`/`DefaultAllocator`/
//!   `runtime_abort`/6 builtin-impl-exempt packages), and `ModuleTree` export slots (keeping
//!   named `impl:name` out of `FrozenImplIndex`).
//! - **Fine-grained `SrcHeaderHash` & `SrcBodyHash`** recording in `FileHirItem` and
//!   `Fcu::deps` for `DepGraph` Early Cutoff.

use std::sync::Arc;

use fcu::{
    ColdDeclDiag, ContractBoundary, DeclFlags, DeclId, DeclKind, DeclMeta, Dependee, Fcu, FileHir,
    FileHirBacking, FileHirItem, FileId, MappedFlimg, ModuleId, OptDeclId, OutdatedKind,
    PackageEntry, PackageFlags, PackageId, SectionId, StableDefHash128, SummaryInput, ThreadId,
    TypeHeadKey, TypeHeadKind,
};
use flurry_hash::Sha256;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::hir_repr::{
    FileHirLowerer, OwnedExprId, OwnedExprKind, OwnedFileHir, OwnedItemKind, encode_owned_file_hir,
    hash_owned_item, span_to_source_span,
};

/// The six builtin packages exempt from orphan rules for builtin types (`AGENTS.md` §3).
pub const BUILTIN_IMPL_EXEMPT_PACKAGES: [&str; 6] =
    ["attrs", "verification", "builtin", "meta", "build", "std"];

/// Returns `true` iff `name` is one of the six builtin packages.
#[inline]
pub fn is_builtin_impl_exempt_package(name: &str) -> bool {
    BUILTIN_IMPL_EXEMPT_PACKAGES.contains(&name)
}

/// Default `PackageFlags` inferred from a package name and whether it is primary/upstream.
pub fn default_package_flags(name: &str, is_primary: bool, is_upstream: bool) -> PackageFlags {
    let mut flags = PackageFlags::empty();
    if is_builtin_impl_exempt_package(name) {
        flags |= PackageFlags::BUILTIN_IMPL_EXEMPT;
        // All builtin packages except `std` auto-import their prelude (`AGENTS.md` §5).
        if name != "std" {
            flags |= PackageFlags::AUTO_PRELUDE;
        }
    }
    if is_primary {
        flags |= PackageFlags::IS_PRIMARY;
    }
    if is_upstream {
        flags |= PackageFlags::IS_UPSTREAM;
    }
    flags
}

/// One source file's lowered HIR ready for per-file ingestion (zero whole-world merge).
pub struct HirFileInput<'a, 'hir> {
    /// Canonical package-relative file path (used for deterministic sorting).
    pub file_path: String,
    /// Dotted module path relative to package root (empty or `"lib"`/`"main"` for pkg root).
    pub module_path: Vec<String>,
    /// Whether this file is the package root module (`lib.fl` / `main.fl`).
    pub is_pkg_root: bool,
    /// Per-file HIR package produced by `ast_lowering`.
    pub hir: &'a hir::Package<'hir>,
}

/// One package's per-file HIR inputs (or a pre-built upstream `.flimg`).
pub enum PackageSource<'a, 'hir> {
    /// Source package composed of independent per-file HIR units.
    SourceFiles { files: Vec<HirFileInput<'a, 'hir>> },
    /// Closed upstream package backed by a zero-copy `mmap` `.flimg` image.
    UpstreamFlimg {
        flimg: Arc<MappedFlimg>,
        /// Optional known exported names `(name, local_decl)` to mount into `ModuleTree`.
        exports: Vec<(String, u32)>,
    },
}

/// Top-level package ingestion descriptor (supplied in topological build order).
pub struct PackageInput<'a, 'hir> {
    pub name: String,
    pub semantic_id: u64,
    pub flags: PackageFlags,
    pub merkle_key: [u8; 32],
    pub source: PackageSource<'a, 'hir>,
}

/// Summary returned after ingesting packages into an [`Fcu`].
#[derive(Clone, Debug, Default)]
pub struct IngestReport {
    pub packages: Vec<PackageId>,
    pub files: Vec<FileId>,
    pub decls: Vec<DeclId>,
    pub def_to_decl: FxHashMap<(u32, u32), DeclId>,
    pub name_to_decl: FxHashMap<(PackageId, String), DeclId>,
}

/// Ingest a topologically ordered list of packages (both `.flimg` upstream mounts and
/// per-file source HIR packages) into `fcu`.
///
/// Deterministically assigns `DeclId(u32)` strictly by `(PackageId, sorted FilePath, item order)`
/// and populates `PackageTable`, `ModuleTree`, `HirStore`, `DenseDeclTable`, `FrozenImplIndex`,
/// `FrozenInherentIndex`, `Protocols`, and `DepGraph` source hashes.
pub fn ingest_packages(fcu: &mut Fcu, inputs: Vec<PackageInput<'_, '_>>) -> IngestReport {
    let mut report = IngestReport::default();
    ingest_packages_into(fcu, inputs, &mut report);
    report
}

/// Ingest a topologically ordered list of packages into `fcu`, merging into an existing
/// [`IngestReport`] (e.g. after mounting cached upstream `.flimg` packages via
/// [`crate::flimg_codec::mount_upstream_flimg`]) so cross-package `DefId -> DeclId` mappings
/// from previously mounted `.flimg` packages remain visible to downstream source files!
pub fn ingest_packages_into(
    fcu: &mut Fcu,
    inputs: Vec<PackageInput<'_, '_>>,
    report: &mut IngestReport,
) {
    let mut global_def_to_decl: FxHashMap<(u32, u32), DeclId> = report.def_to_decl.clone();
    let mut mounted_impl_decls: FxHashSet<DeclId> = FxHashSet::default();
    let mut deferred_files: Vec<PendingFile<'_, '_>> = Vec::new();

    // Pass 1: Register packages, module trees, upstream `.flimg`s, and deterministically
    // pre-allocate all `DeclId`s in `(PackageId, sorted FilePath, item order)` order.
    for mut pkg_in in inputs {
        let pkg_sym = fcu.pool.intern_sym(ThreadId::MAIN, &pkg_in.name);
        let pkg_id_preview = PackageId(fcu.packages.len() as u16);
        let root_mod = fcu.modules.add_module(pkg_id_preview, None, true, pkg_sym);

        let mounted_flimg = match &pkg_in.source {
            PackageSource::UpstreamFlimg { flimg, .. } => Some(Arc::clone(flimg)),
            PackageSource::SourceFiles { .. } => None,
        };

        let pkg_id = fcu.packages.push_package(PackageEntry {
            id: pkg_id_preview,
            name: pkg_sym,
            semantic_id: pkg_in.semantic_id,
            flags: pkg_in.flags,
            merkle_key: pkg_in.merkle_key,
            root_module: root_mod,
            tests: Box::new([]),
            mounted_flimg,
        });
        debug_assert_eq!(pkg_id, pkg_id_preview);
        report.packages.push(pkg_id);

        if pkg_in.flags.contains(PackageFlags::BUILTIN_IMPL_EXEMPT) {
            fcu.protocols.builtin_implementation_packages.insert(pkg_id);
        }

        match pkg_in.source {
            PackageSource::UpstreamFlimg { flimg, exports } => {
                mount_flimg_into_fcu(fcu, pkg_id, root_mod, &pkg_in.name, flimg, &exports, report);
            }
            PackageSource::SourceFiles { mut files } => {
                // Strict deterministic ordering by file_path within the package!
                files.sort_by(|a, b| a.file_path.cmp(&b.file_path));

                let mut mod_cache: FxHashMap<Vec<String>, ModuleId> = FxHashMap::default();
                mod_cache.insert(Vec::new(), root_mod);

                // Collect package-local `impl use` targets (`docs/traits/coherence.md`) along with
                // their mount-point `ModuleId`: mounting a package-private `impl:name` /
                // `derive:name` upgrades it to a canonical impl in `FrozenImplIndex` /
                // `FrozenInherentIndex`, removes it from the named-impl export table, and
                // re-homes its `DeclMeta.module` to the mount-point module so subtree locality
                // checks reflect the mounted module rather than the defining helper module.
                let mut pkg_mounted_defs: FxHashMap<(u32, u32), ModuleId> = FxHashMap::default();
                for file_in in &files {
                    let mount_mod_id = if file_in.is_pkg_root || file_in.module_path.is_empty() {
                        root_mod
                    } else {
                        ensure_module_chain(
                            fcu,
                            pkg_id,
                            root_mod,
                            &file_in.module_path,
                            &mut mod_cache,
                        )
                    };
                    for (ow, _) in file_in.hir.owners() {
                        if let Some(item) = file_in.hir.item(ow)
                            && let hir::ItemKind::ImplUse(iu) = &item.kind
                        {
                            for (target_def, _) in iu.targets.iter().copied() {
                                pkg_mounted_defs
                                    .entry((target_def.pkg, target_def.index))
                                    .or_insert(mount_mod_id);
                            }
                        }
                    }
                }

                for file_in in files {
                    let mod_id = if file_in.is_pkg_root || file_in.module_path.is_empty() {
                        root_mod
                    } else {
                        ensure_module_chain(
                            fcu,
                            pkg_id,
                            root_mod,
                            &file_in.module_path,
                            &mut mod_cache,
                        )
                    };

                    let file_id = FileId(fcu.hir.file_count() as u32);
                    // Reserve placeholder slot in HirStore so `FileId` is dense and monotonic.
                    let path_sym = fcu.pool.intern_sym(ThreadId::MAIN, &file_in.file_path);

                    // Collect owners in deterministic canonical order (by LocalDefId raw index).
                    let mut raw_owners: Vec<hir::OwnerId> =
                        file_in.hir.owners().map(|(o, _)| o).collect();
                    raw_owners.sort_by_key(|o| o.def_id.raw());

                    // Build parent map (for impl/trait/struct/enum/deriver nested members).
                    let mut owner_parent_raw: FxHashMap<u32, u32> = FxHashMap::default();
                    for &ow in &raw_owners {
                        if let Some(item) = file_in.hir.item(ow) {
                            match &item.kind {
                                hir::ItemKind::Deriver(d) => {
                                    if let Some(body) = file_in.hir.body(d.body) {
                                        collect_hir_expr_child_items(
                                            body.value,
                                            ow.def_id.raw(),
                                            &mut owner_parent_raw,
                                        );
                                    }
                                }
                                hir::ItemKind::Fn(_, body_id) => {
                                    if let Some(body) = file_in.hir.body(*body_id) {
                                        collect_hir_expr_child_items(
                                            body.value,
                                            ow.def_id.raw(),
                                            &mut owner_parent_raw,
                                        );
                                    }
                                }
                                _ => {
                                    let children: &[hir::OwnerId] = match &item.kind {
                                        hir::ItemKind::Trait(t) => &t.items,
                                        hir::ItemKind::Impl(i) => &i.items,
                                        hir::ItemKind::Struct(s) => &s.nested_items,
                                        hir::ItemKind::Enum(e) => &e.nested_items,
                                        hir::ItemKind::Union(u) => &u.nested_items,
                                        hir::ItemKind::EffectGroup(eg) => &eg.operations,
                                        _ => &[],
                                    };
                                    for &child in children {
                                        owner_parent_raw
                                            .insert(child.def_id.raw(), ow.def_id.raw());
                                    }
                                }
                            }
                        }
                    }

                    // Lowering records the lexical owner even in nested control
                    // flow. Do not infer scope from a declaration's source range.
                    let mut lexical_impls = FxHashSet::default();
                    for (&child, &owner) in &file_in.hir.lexical_parents {
                        if matches!(
                            file_in.hir.item(child).map(|it| &it.kind),
                            Some(hir::ItemKind::Impl(_) | hir::ItemKind::Derive(_))
                        ) {
                            lexical_impls.insert(child.def_id.raw());
                            owner_parent_raw.insert(child.def_id.raw(), owner.def_id.raw());
                        }
                    }

                    let mut c_abi_owners: FxHashSet<u32> = FxHashSet::default();
                    let mut volatile_owners: FxHashSet<u32> = FxHashSet::default();
                    let mut direct_passing_owners: FxHashSet<u32> = FxHashSet::default();
                    for attr in &file_in.hir.definition_attributes {
                        if let hir::AttributeTarget::Definition(def_ow) = attr.target {
                            let s = attr.expression.as_str();
                            if (s.contains("abi(")
                                && (s.contains(".c")
                                    || s.contains(".system")
                                    || s.contains(".stdcall")
                                    || s.contains(".win64")
                                    || s.contains(".sysv64")))
                                || s.contains("abi.c")
                                || s.contains("abi.export")
                                || s.contains("export_c")
                            {
                                c_abi_owners.insert(def_ow.def_id.raw());
                            }
                            if s.contains("attrs.mem.volatile") || s.contains("attrs.volatile") {
                                volatile_owners.insert(def_ow.def_id.raw());
                            }
                            if s.contains("direct_passing") {
                                direct_passing_owners.insert(def_ow.def_id.raw());
                            }
                        }
                    }

                    // Assign distinct child `ModuleId`s to inline `mod foo { ... }` blocks and
                    // propagate each owner's lexical module to its nested impl/trait/struct/fn
                    // children so `private` visibility boundaries work identically for inline
                    // modules and file-based submodules (`docs/code-organization/visibility.md`).
                    let owner_module_id = compute_file_owner_modules(
                        fcu,
                        pkg_id,
                        mod_id,
                        file_in.hir,
                        &raw_owners,
                        &owner_parent_raw,
                    );

                    // A pattern-function signature is not an external declaration.
                    // Collect definitions before assigning flags, independent of order.
                    let case_key = |owner: hir::OwnerId, name: String, arity: usize| {
                        let raw = owner.def_id.raw();
                        (
                            owner_module_id.get(&raw).copied().unwrap_or(mod_id),
                            owner_parent_raw.get(&raw).copied(),
                            name,
                            arity,
                        )
                    };
                    let mut case_groups = FxHashSet::default();
                    for &ow in &raw_owners {
                        if let Some(item) = file_in.hir.item(ow)
                            && let hir::ItemKind::Fn(sig, body) = &item.kind
                            && sig
                                .params
                                .iter()
                                .any(|p| matches!(p.ty.kind, hir::common::TyParamKind::Case(_)))
                            && file_in.hir.body(*body).is_some()
                        {
                            case_groups.insert(case_key(
                                ow,
                                item.ident.name.to_string(),
                                sig.params.len(),
                            ));
                        }
                    }

                    // Pre-assign DeclIds for every owner in this file in item order!
                    let mut local_owner_to_decl: FxHashMap<u32, DeclId> = FxHashMap::default();
                    let mut ordered_owners: Vec<(hir::OwnerId, DeclId, Option<DeclId>)> =
                        Vec::with_capacity(raw_owners.len());

                    for (item_idx, &ow) in raw_owners.iter().enumerate() {
                        let Some(item) = file_in.hir.item(ow) else {
                            continue;
                        };
                        let name_str = item.ident.name.to_string();
                        let name_sym = fcu.pool.intern_sym(ThreadId::MAIN, &name_str);
                        let is_public = file_in.hir.is_public(ow);
                        let is_private = file_in.hir.is_private(ow);
                        let is_raw_named_impl = file_in.hir.impl_name(ow).is_some()
                            || file_in.hir.derive_name(ow).is_some();
                        let mounted_target_mod = if is_raw_named_impl && !is_public {
                            file_in
                                .hir
                                .owner_definition(ow)
                                .and_then(|d| pkg_mounted_defs.get(&(d.pkg, d.index)).copied())
                        } else {
                            None
                        };
                        let is_mounted_named_impl = mounted_target_mod.is_some();
                        let is_named_impl = is_raw_named_impl && !is_mounted_named_impl;
                        let parent_raw = owner_parent_raw.get(&ow.def_id.raw()).copied();
                        let parent_is_trait = parent_raw.is_some_and(|p| {
                            raw_owners
                                .binary_search_by_key(&p, |o| o.def_id.raw())
                                .ok()
                                .and_then(|idx| file_in.hir.item(raw_owners[idx]))
                                .is_some_and(|pit| matches!(pit.kind, hir::ItemKind::Trait(_)))
                        });
                        let (kind, mut flags, boundary) = classify_hir_item(
                            item,
                            is_public,
                            is_private,
                            is_named_impl,
                            parent_raw.is_some(),
                            parent_is_trait,
                            matches!(&item.kind, hir::ItemKind::FnDeclaration(sig)
                                if case_groups.contains(&case_key(ow, name_str.clone(), sig.params.len()))),
                        );
                        if file_in.hir.owner_where_uses.contains_key(&ow)
                            && !matches!(kind, DeclKind::WhereTemplate)
                        {
                            flags |= DeclFlags::IS_GENERIC;
                        }
                        if file_in.hir.has_pub_newtype_repr(ow) {
                            flags |= DeclFlags::NEWTYPE_PUB_REPR;
                        }
                        if lexical_impls.contains(&ow.def_id.raw())
                            || owner_parent_raw
                                .get(&ow.def_id.raw())
                                .is_some_and(|p| lexical_impls.contains(p))
                        {
                            flags |= DeclFlags::IS_LOCAL_IMPL;
                        }
                        // Function conventions are determined by the evaluated
                        // attribute object when the signature is published.
                        if !matches!(
                            item.kind,
                            hir::ItemKind::Fn(..) | hir::ItemKind::FnDeclaration(_)
                        ) && c_abi_owners.contains(&ow.def_id.raw())
                        {
                            flags |= DeclFlags::C_ABI;
                        }
                        if volatile_owners.contains(&ow.def_id.raw()) {
                            flags |= DeclFlags::VOLATILE;
                        }
                        if direct_passing_owners.contains(&ow.def_id.raw()) {
                            flags |= DeclFlags::IS_DIRECT_PASSING;
                        }

                        let parent_decl = owner_parent_raw
                            .get(&ow.def_id.raw())
                            .and_then(|p| local_owner_to_decl.get(p).copied());

                        let canonical_path = format!("{}.{name_str}", pkg_in.name);
                        let stable_hash = compute_stable_def_hash(
                            pkg_in.semantic_id,
                            &file_in.file_path,
                            item_idx as u32,
                            &canonical_path,
                        );

                        let item_mod_id = owner_module_id
                            .get(&ow.def_id.raw())
                            .copied()
                            .unwrap_or(mod_id);

                        let meta = DeclMeta {
                            pkg: pkg_id,
                            kind,
                            boundary,
                            file: file_id,
                            module: mounted_target_mod.unwrap_or(item_mod_id),
                            flags,
                            hir_item: item_idx as u32,
                            name: name_sym,
                            parent: parent_decl.map_or(OptDeclId::NONE, OptDeclId::some),
                            stable_hash,
                        };
                        let decl_id = fcu.decls.alloc_static_decl(meta);
                        let span = span_to_source_span(item.span);
                        let path_sym_canon = fcu.pool.intern_sym(ThreadId::MAIN, &canonical_path);
                        fcu.decls.cold_diag.publish(
                            decl_id.0,
                            ColdDeclDiag {
                                canonical_path: path_sym_canon,
                                span,
                                reflection_span: span,
                            },
                        );
                        fcu.cold_meta.set_decl_path(decl_id, canonical_path);
                        fcu.cold_meta.set_reflection_span(decl_id, file_id, span);

                        local_owner_to_decl.insert(ow.def_id.raw(), decl_id);
                        if is_mounted_named_impl {
                            mounted_impl_decls.insert(decl_id);
                        }
                        if let Some(def_id) = file_in.hir.owner_definition(ow) {
                            global_def_to_decl.insert((def_id.pkg, def_id.index), decl_id);
                        }
                        ordered_owners.push((ow, decl_id, parent_decl));
                        report.decls.push(decl_id);
                        if flags.contains(DeclFlags::IS_LOCAL_IMPL) {
                            continue;
                        }
                        report
                            .name_to_decl
                            .insert((pkg_id, name_str.clone()), decl_id);

                        // Register module exports & named impls (NEVER put named impls into FrozenImplIndex!).
                        let is_fn_case_arm = matches!(
                            &item.kind,
                            hir::ItemKind::Fn(sig, _)
                                if sig.params.iter().any(|p| matches!(
                                    p.ty.kind,
                                    hir::common::TyParamKind::Case(_)
                                ))
                        );
                        if is_named_impl
                            && let Some(named) = file_in
                                .hir
                                .impl_name(ow)
                                .or_else(|| file_in.hir.derive_name(ow))
                        {
                            let named_sym = fcu.pool.intern_sym(ThreadId::MAIN, &named.to_string());
                            fcu.modules.insert_export(item_mod_id, named_sym, decl_id);
                        } else if !matches!(kind, DeclKind::Impl | DeclKind::Module)
                            && !is_fn_case_arm
                        {
                            fcu.modules.insert_export(item_mod_id, name_sym, decl_id);
                            if kind == DeclKind::Trait {
                                fcu.modules.add_exported_trait(item_mod_id, decl_id);
                                if is_public {
                                    fcu.modules.add_exported_trait(root_mod, decl_id);
                                }
                            }
                        }

                        // Detect well-known language-item protocols automatically.
                        register_protocol_if_match(fcu, &pkg_in.name, &name_str, kind, decl_id);
                    }

                    // Reserve the FileId slot in HirStore immediately so file IDs stay aligned.
                    let reserved_id = fcu.hir.add_file(Arc::new(FileHir {
                        file_id,
                        pkg: pkg_id,
                        module: mod_id,
                        path: path_sym,
                        backing: FileHirBacking::InMemory {
                            items: Box::new([]),
                            raw_payload: Box::new([]),
                        },
                    }));
                    debug_assert_eq!(reserved_id, file_id);
                    report.files.push(file_id);

                    deferred_files.push(PendingFile {
                        file_id,
                        pkg: pkg_id,
                        pkg_name: pkg_in.name.clone(),
                        module: mod_id,
                        file_path: file_in.file_path,
                        hir: file_in.hir,
                        ordered_owners,
                    });
                }
            }
        }
        pkg_in.name.clear();
    }

    // Pass 2: Lower each per-file HIR into an immutable `OwnedFileHir` with complete cross-file
    // `def_to_decl` mapping, compute `SrcHeaderHash` & `SrcBodyHash`, encode into `HirStore`,
    // and populate syntactic impl/inherent head pre-indices!
    //
    // Note: `HirStore::add_file` is append-only; we replace the `fcu.hir` with freshly built
    // finalized files via a clean `HirStore` swap on `&mut Fcu` so `FileId` indices are exact!
    let mut new_files: Vec<Option<Arc<FileHir>>> = vec![None; fcu.hir.file_count()];
    for i in 0..fcu.hir.file_count() {
        new_files[i] = fcu.hir.file(FileId(i as u32));
    }

    let mut impl_heads: Vec<(DeclId, TypeHeadKey, DeclId)> = Vec::new();
    let mut blanket_impls: Vec<(DeclId, DeclId)> = Vec::new();

    // Lower all deferred files first so cross-file `typealias` chains (e.g.
    // `pub typealias u8 = .u8'builtin;`, `pub typealias Type = .Type'builtin;`,
    // `pub const Tuple = .Tuple'builtin;`, or user `typealias MyAlias = Concrete`)
    // resolve to their true underlying `TypeHeadKey` before indexing `impl` blocks!
    let mut lowered_files: Vec<(FileId, PackageId, ModuleId, String, OwnedFileHir)> =
        Vec::with_capacity(deferred_files.len());
    for pf in deferred_files {
        let owned = FileHirLowerer::lower(
            pf.file_id,
            pf.pkg,
            pf.module,
            pf.file_path.clone(),
            pf.hir,
            &pf.ordered_owners,
            &global_def_to_decl,
        );
        lowered_files.push((pf.file_id, pf.pkg, pf.module, pf.file_path, owned));
    }

    // Pass 2b: Resolve closed `'builtin` declaration anchors (`const x = .lang_*'builtin` /
    // `.host_intrinsic_*'builtin` strictly inside the 6 builtin packages) and attach them to
    // items carrying `^x` / `^bindings.x`, registering compiler protocols by `BuiltinAttrId`.
    {
        let mut builtin_attr_consts: FxHashMap<DeclId, fcu::BuiltinAttrId> = FxHashMap::default();
        for raw_decl in 0..fcu.decls.decl_count() {
            let decl_id = DeclId(raw_decl);
            if let Some(cv) = fcu.decls.consts.get(raw_decl)
                && let semantic_pool::TermData::ValBuiltinAttr { id, .. } = fcu.pool.view(cv.val)
            {
                builtin_attr_consts.insert(decl_id, id);
            }
        }
        let is_six_builtin_pkg = |fcu: &Fcu, pkg: PackageId| -> bool {
            fcu.packages
                .package_name(pkg)
                .and_then(|s| fcu.pool.try_sym_str(s))
                .is_some_and(|n| {
                    matches!(
                        n,
                        "builtin" | "meta" | "build" | "attrs" | "std" | "verification"
                    )
                })
        };
        for &(_, pkg, _, _, ref owned) in &lowered_files {
            if !is_six_builtin_pkg(fcu, pkg) {
                continue;
            }
            for item in &owned.items {
                if let OwnedItemKind::Const { init, .. } = &item.kind
                    && !init.is_none()
                    && let OwnedExprKind::Builtin(b) = &owned.expr(*init).kind
                {
                    if let Some(aid) = fcu::BuiltinAttrId::from_builtin_sym(b) {
                        builtin_attr_consts.insert(item.decl_id, aid);
                    }
                    let nf_anchor = match b.as_str() {
                        "Array" => Some(fcu::BuiltinAttrId::LangNfArray),
                        "Tuple" => Some(fcu::BuiltinAttrId::LangNfTuple),
                        "Pointer" => Some(fcu::BuiltinAttrId::LangNfPointer),
                        "Optional" => Some(fcu::BuiltinAttrId::LangNfOptional),
                        "ErrorQualified" => Some(fcu::BuiltinAttrId::LangNfErrorQualified),
                        "List" => Some(fcu::BuiltinAttrId::LangNfList),
                        _ => None,
                    };
                    if let Some(nf_aid) = nf_anchor {
                        fcu.decls.set_builtin_anchor(item.decl_id, nf_aid);
                        if let Some(meta) = fcu.decls.meta(item.decl_id).copied() {
                            register_protocol_by_anchor(fcu, nf_aid, meta.kind, item.decl_id);
                        }
                    }
                }
            }
        }
        // Build quick package-local lookup by name for `^bindings.lang_*` / `^lang_*` attrs.
        let mut pkg_const_anchors: FxHashMap<(PackageId, String), fcu::BuiltinAttrId> =
            FxHashMap::default();
        for (&decl_id, &aid) in &builtin_attr_consts {
            if let Some(meta) = fcu.decls.meta(decl_id) {
                let cname = fcu.pool.sym_str(meta.name).to_string();
                pkg_const_anchors.insert((meta.pkg, cname), aid);
            }
        }
        for &(_, pkg, _, _, ref owned) in &lowered_files {
            let in_builtin_pkg = is_six_builtin_pkg(fcu, pkg);
            for (item_idx, item) in owned.items.iter().enumerate() {
                let Some(attrs) = owned.item_attrs.get(&(item_idx as u32)) else {
                    continue;
                };
                for attr in attrs {
                    let resolved_anchor =
                        resolve_syntactic_decl(owned, attr.value, &report.name_to_decl, pkg)
                            .and_then(|d| builtin_attr_consts.get(&d).copied())
                            .or_else(|| {
                                if !in_builtin_pkg {
                                    return None;
                                }
                                match &owned.expr(attr.value).kind {
                                    OwnedExprKind::Projection(_, field) => {
                                        pkg_const_anchors.get(&(pkg, field.clone())).copied()
                                    }
                                    OwnedExprKind::UnresolvedIdent(n) => {
                                        pkg_const_anchors.get(&(pkg, n.clone())).copied()
                                    }
                                    OwnedExprKind::Path { segments, .. } => {
                                        segments.last().and_then(|s| {
                                            pkg_const_anchors.get(&(pkg, s.name.clone())).copied()
                                        })
                                    }
                                    _ => None,
                                }
                            });
                    if let Some(aid) = resolved_anchor {
                        fcu.decls.set_builtin_anchor(item.decl_id, aid);
                        if let Some(meta) = fcu.decls.meta(item.decl_id).copied() {
                            register_protocol_by_anchor(fcu, aid, meta.kind, item.decl_id);
                        }
                    }
                }
            }
        }
    }

    // Seed `typealias_heads` from any already-mounted upstream `.flimg` aliases, then iterate
    // newly ingested `TypeAlias` and builtin-type `Const` (e.g. `Tuple`) items to fixpoint.
    let mut typealias_heads: FxHashMap<DeclId, TypeHeadKey> = FxHashMap::default();
    for raw_decl in 0..fcu.decls.decl_count() {
        let decl_id = DeclId(raw_decl);
        if fcu.decls.is_builtin_bitvec(decl_id) {
            typealias_heads.insert(decl_id, TypeHeadKey::new(TypeHeadKind::PrimitiveBitVec, 0));
            continue;
        }
        if let Some(alias_def) = fcu.decls.aliases.get(raw_decl) {
            let head = fcu.canonicalize_type_head(fcu_tyres::type_head_key_of_term(
                &fcu.pool,
                alias_def.target_ty,
            ));
            if head.kind != TypeHeadKind::Any {
                typealias_heads.insert(decl_id, head);
            }
        } else if let Some(meta) = fcu.decls.meta(decl_id) {
            if meta.kind == DeclKind::NormalFormHead {
                typealias_heads.insert(decl_id, TypeHeadKey::normal_form(decl_id));
            } else if meta.kind == DeclKind::Const {
                if let Some(cv) = fcu.decls.consts.get(raw_decl) {
                    if matches!(
                        fcu.pool.view(cv.val),
                        semantic_pool::TermData::ValFunction { .. }
                    ) {
                        typealias_heads.insert(decl_id, TypeHeadKey::normal_form(decl_id));
                    } else {
                        let head = fcu_tyres::type_head_key_of_term(&fcu.pool, cv.val);
                        if head.kind != TypeHeadKind::Any {
                            typealias_heads.insert(decl_id, head);
                        }
                    }
                }
            }
        }
    }
    for _pass in 0..4 {
        let mut changed = false;
        for &(_, pkg, _, _, ref owned) in &lowered_files {
            for item in &owned.items {
                if typealias_heads.contains_key(&item.decl_id) {
                    continue;
                }
                let resolved_head = match &item.kind {
                    OwnedItemKind::TypeAlias { target, .. } => {
                        if is_raw_builtin_bitvec_target(owned, *target) {
                            fcu.decls.register_builtin_bitvec(item.decl_id);
                            Some(TypeHeadKey::new(TypeHeadKind::PrimitiveBitVec, 0))
                        } else if is_raw_builtin_arb_int_target(owned, *target) {
                            fcu.decls.register_builtin_arb_int(item.decl_id);
                            None
                        } else {
                            syntactic_type_head(
                                fcu,
                                owned,
                                *target,
                                &report.name_to_decl,
                                pkg,
                                &typealias_heads,
                            )
                        }
                    }
                    OwnedItemKind::Const { init, .. } if !init.is_none() => {
                        match &owned.expr(*init).kind {
                            // `pub const Tuple/List/Array: pure comptime fn<...> -> Type = .X'builtin;`
                            // All normal-form type-constructor `const`s produce `TermKey::NormalForm { head: decl, .. }`,
                            // whose `TypeHeadKey` is `TypeHeadKey::normal_form(decl)` (`AGENTS.md` §5: zero special-casing!).
                            OwnedExprKind::Builtin(b) => builtin_name_to_prim_head(b)
                                .or_else(|| Some(TypeHeadKey::normal_form(item.decl_id))),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(head) = resolved_head {
                    typealias_heads.insert(item.decl_id, head);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    for (file_id, pkg, module, file_path, mut owned) in lowered_files {
        // Mounted `impl:name` / `derive:name` targets become canonical impls: strip them from
        // `owned.named_impls` so both `FrozenImplIndex` and `elaborate_impl_header` treat them
        // as canonical implementations exported with their type/trait.
        if !mounted_impl_decls.is_empty() {
            owned.named_impls.retain(|&idx, _| {
                owned
                    .items
                    .get(idx as usize)
                    .is_none_or(|it| !mounted_impl_decls.contains(&it.decl_id))
            });
        }
        // Expand multi-target `derive Trait1, Trait2 for T;` into one `DeclId` per target trait
        // so every derived trait has its own `ImplHeaderData` and enters `FrozenImplIndex`.
        let mut extra_derive_items: Vec<crate::hir_repr::OwnedItem> = Vec::new();
        let base_items_len = owned.items.len();
        for item in &mut owned.items {
            if let OwnedItemKind::Derive {
                is_comptime,
                targets,
                strategies,
                self_ty,
                clause_params,
                clause_constraints,
            } = &mut item.kind
            {
                if targets.len() > 1 {
                    let tail_targets: Vec<_> = targets.drain(1..).collect();
                    let tail_strategies: Vec<_> = if strategies.len() > 1 {
                        strategies.drain(1..).collect()
                    } else {
                        vec![None; tail_targets.len()]
                    };
                    for (t_offset, (t_expr, s_expr)) in tail_targets
                        .into_iter()
                        .zip(tail_strategies.into_iter())
                        .enumerate()
                    {
                        let syn_name = fcu.pool.intern_sym(
                            ThreadId::MAIN,
                            &format!("{}$derive{}", item.name, t_offset + 1),
                        );
                        let syn_hash = StableDefHash128::from_u128(
                            ((fcu.decls.decl_count() as u128 + 0xDE00_0001) << 64)
                                | ((pkg.0 as u128) << 32)
                                | (item.decl_id.0 as u128),
                        );
                        let syn_item_idx = (base_items_len + extra_derive_items.len()) as u32;
                        let syn_decl = fcu.decls.alloc_static_decl(DeclMeta {
                            kind: DeclKind::Impl,
                            pkg,
                            module,
                            file: file_id,
                            hir_item: syn_item_idx,
                            parent: OptDeclId::some(item.decl_id),
                            name: syn_name,
                            boundary: ContractBoundary::Public,
                            flags: DeclFlags::IS_PUBLIC
                                | fcu
                                    .decls
                                    .meta(item.decl_id)
                                    .map_or(DeclFlags::empty(), |m| {
                                        m.flags
                                            & (DeclFlags::IS_LOCAL_IMPL
                                                | DeclFlags::IS_UNSAFE
                                                | DeclFlags::IS_COMPTIME
                                                | DeclFlags::IS_GENERIC)
                                    }),
                            stable_hash: syn_hash,
                        });
                        extra_derive_items.push(crate::hir_repr::OwnedItem {
                            decl_id: syn_decl,
                            owner_raw: item.owner_raw,
                            def_id: None,
                            name: format!("{}$derive{}", item.name, t_offset + 1),
                            is_public: item.is_public,
                            parent_decl: Some(item.decl_id),
                            span: item.span,
                            where_uses: item.where_uses.clone(),
                            kind: OwnedItemKind::Derive {
                                is_comptime: *is_comptime,
                                targets: vec![t_expr],
                                strategies: vec![s_expr],
                                self_ty: *self_ty,
                                clause_params: clause_params.clone(),
                                clause_constraints: clause_constraints.clone(),
                            },
                        });
                    }
                }
            }
        }
        for syn_item in extra_derive_items {
            let idx = owned.items.len() as u32;
            owned.decl_to_item.insert(syn_item.decl_id, idx);
            owned.items.push(syn_item);
        }

        let mut hir_items = Vec::with_capacity(owned.items.len());
        for (item_idx, item) in owned.items.iter().enumerate() {
            let (header_hash, body_hash, body_weight) = hash_owned_item(&owned, item);
            let decl = item.decl_id;

            // Record source fingerprints in DepGraph for Early Cutoff!
            fcu.deps.set_fingerprint(
                Dependee::SrcHeaderHash(decl),
                u128::from_le_bytes(header_hash),
            );
            fcu.deps
                .set_fingerprint(Dependee::SrcBodyHash(decl), u128::from_le_bytes(body_hash));

            hir_items.push(FileHirItem {
                decl_id: decl,
                header_hash,
                body_hash,
                span: item.span,
                body_weight,
            });

            if fcu
                .decls
                .meta(decl)
                .is_some_and(|m| m.flags.contains(DeclFlags::IS_LOCAL_IMPL))
            {
                continue;
            }

            // Syntactic head pre-index for anonymous impls, derives, and inherent impls!
            if let OwnedItemKind::Derive {
                ref targets,
                self_ty,
                ..
            } = item.kind
            {
                let self_head = syntactic_type_head(
                    fcu,
                    &owned,
                    self_ty,
                    &report.name_to_decl,
                    pkg,
                    &typealias_heads,
                );
                if let Some(&trait_expr) = targets.first() {
                    if let Some(trait_decl) =
                        resolve_syntactic_decl(&owned, trait_expr, &report.name_to_decl, pkg)
                    {
                        if let Some(head) = self_head {
                            impl_heads.push((trait_decl, head, decl));
                        } else {
                            blanket_impls.push((trait_decl, decl));
                        }
                    }
                }
            } else if let OwnedItemKind::Impl(ref imp) = item.kind {
                let is_named = owned.named_impls.contains_key(&(item_idx as u32));
                let self_head = syntactic_type_head(
                    fcu,
                    &owned,
                    imp.self_ty,
                    &report.name_to_decl,
                    pkg,
                    &typealias_heads,
                );
                if let Some(trait_expr) = imp.trait_ref {
                    // Named `impl:name` NEVER enters `FrozenImplIndex`!
                    if !is_named {
                        if let Some(trait_decl) =
                            resolve_syntactic_decl(&owned, trait_expr, &report.name_to_decl, pkg)
                        {
                            if let Some(head) = self_head {
                                impl_heads.push((trait_decl, head, decl));
                            } else {
                                blanket_impls.push((trait_decl, decl));
                            }
                        }
                    }
                } else if let Some(head) = self_head {
                    // Inherent impl block: register each member into `FrozenInherentIndex`.
                    let alias =
                        resolve_syntactic_decl(&owned, imp.self_ty, &report.name_to_decl, pkg)
                            .filter(|&id| {
                                fcu.decls
                                    .meta(id)
                                    .is_some_and(|m| m.kind == DeclKind::TypeAlias)
                            });
                    for &member_decl in &imp.items {
                        if let Some(member_meta) = fcu.decls.meta(member_decl) {
                            if let Some(alias) = alias {
                                fcu.inherent_index.register_alias_member(
                                    alias,
                                    member_meta.name,
                                    member_decl,
                                );
                            }
                            fcu.inherent_index
                                .insert(head, member_meta.name, member_decl);
                        }
                    }
                }
            } else if let OwnedItemKind::Struct(ref s) | OwnedItemKind::Union(ref s) = item.kind {
                let head = TypeHeadKey::nominal(decl);
                for &member_decl in &s.nested_items {
                    if let Some(member_meta) = fcu.decls.meta(member_decl) {
                        fcu.inherent_index
                            .insert(head, member_meta.name, member_decl);
                    }
                }
            } else if let OwnedItemKind::Enum(ref e) = item.kind {
                let head = TypeHeadKey::nominal(decl);
                for &member_decl in &e.nested_items {
                    if let Some(member_meta) = fcu.decls.meta(member_decl) {
                        fcu.inherent_index
                            .insert(head, member_meta.name, member_decl);
                    }
                }
            }
        }

        let raw_payload = encode_owned_file_hir(&owned);
        let path_sym = fcu.pool.intern_sym(ThreadId::MAIN, &file_path);
        new_files[file_id.0 as usize] = Some(Arc::new(FileHir {
            file_id,
            pkg,
            module,
            path: path_sym,
            backing: FileHirBacking::InMemory {
                items: hir_items.into_boxed_slice(),
                raw_payload,
            },
        }));
    }

    // Reinstall finalized immutable files and syntactic impl heads into `fcu.hir`.
    let finalized_store = fcu::HirStore::new();
    for opt_file in new_files {
        if let Some(file) = opt_file {
            finalized_store.add_file(file);
        }
    }
    for (trait_decl, head, impl_decl) in &impl_heads {
        finalized_store.register_syntactic_impl_head(*trait_decl, *head, *impl_decl);
    }
    for (trait_decl, impl_decl) in &blanket_impls {
        finalized_store.register_syntactic_blanket_impl(*trait_decl, *impl_decl);
    }
    fcu.hir = finalized_store;

    // Pre-populate `FrozenImplIndex` buckets + freeze `FrozenInherentIndex` SwissTable.
    // Route negative impls (`impl not C for T`) into the dedicated negative index so positive
    // queries across all crates can never observe a negative impl as positive evidence.
    let mut bucket_map: FxHashMap<(DeclId, TypeHeadKey), Vec<DeclId>> = FxHashMap::default();
    let mut neg_bucket_map: FxHashMap<(DeclId, TypeHeadKey), Vec<DeclId>> = FxHashMap::default();
    for (trait_decl, head, impl_decl) in impl_heads {
        if fcu.decls.is_negative_impl(impl_decl) {
            neg_bucket_map
                .entry((trait_decl, head))
                .or_default()
                .push(impl_decl);
        } else {
            bucket_map
                .entry((trait_decl, head))
                .or_default()
                .push(impl_decl);
        }
    }
    for ((trait_decl, head), new_impls) in bucket_map {
        let mut impls = fcu.impl_index.lookup_bucket(trait_decl, head);
        impls.extend(new_impls);
        impls.sort();
        impls.dedup();
        fcu.impl_index.publish_bucket(trait_decl, head, impls);
    }
    for ((trait_decl, head), new_impls) in neg_bucket_map {
        let mut impls = fcu.impl_index.lookup_negative_bucket(trait_decl, head);
        impls.extend(new_impls);
        impls.sort();
        impls.dedup();
        fcu.impl_index
            .publish_negative_bucket(trait_decl, head, impls);
    }
    let mut blanket_map: FxHashMap<DeclId, Vec<DeclId>> = FxHashMap::default();
    let mut neg_blanket_map: FxHashMap<DeclId, Vec<DeclId>> = FxHashMap::default();
    for (trait_decl, impl_decl) in blanket_impls {
        if fcu.decls.is_negative_impl(impl_decl) {
            neg_blanket_map
                .entry(trait_decl)
                .or_default()
                .push(impl_decl);
        } else {
            blanket_map.entry(trait_decl).or_default().push(impl_decl);
        }
    }
    for (trait_decl, new_impls) in blanket_map {
        let mut impls = fcu.impl_index.lookup_blankets(trait_decl);
        impls.extend(new_impls);
        impls.sort();
        impls.dedup();
        fcu.impl_index.publish_blankets(trait_decl, impls);
    }
    for (trait_decl, new_impls) in neg_blanket_map {
        let mut impls = fcu.impl_index.lookup_negative_blankets(trait_decl);
        impls.extend(new_impls);
        impls.sort();
        impls.dedup();
        fcu.impl_index.publish_negative_blankets(trait_decl, impls);
    }
    fcu.impl_index.freeze();
    fcu.inherent_index.freeze();

    report.def_to_decl = global_def_to_decl;
}

/// Convenience helper: ingest a single primary source file `hir::Package` into `fcu`.
pub fn ingest_single_hir_package(
    fcu: &mut Fcu,
    pkg_name: &str,
    file_path: &str,
    hir: &hir::Package<'_>,
) -> IngestReport {
    let semantic_id = stable_pkg_semantic_id(pkg_name);
    let flags = default_package_flags(pkg_name, true, false);
    ingest_packages(
        fcu,
        vec![PackageInput {
            name: pkg_name.to_string(),
            semantic_id,
            flags,
            merkle_key: [0u8; 32],
            source: PackageSource::SourceFiles {
                files: vec![HirFileInput {
                    file_path: file_path.to_string(),
                    module_path: Vec::new(),
                    is_pkg_root: true,
                    hir,
                }],
            },
        }],
    )
}

/// Mount an upstream immutable `.flimg` package directly into `fcu` with ZERO HIR allocation!
fn mount_flimg_into_fcu(
    fcu: &mut Fcu,
    pkg_id: PackageId,
    root_mod: ModuleId,
    pkg_name: &str,
    flimg: Arc<MappedFlimg>,
    exports: &[(String, u32)],
    report: &mut IngestReport,
) {
    let local_decl_count = flimg.header().sections[SectionId::DeclTable as usize].elem_count;
    let file_id = FileId(fcu.hir.file_count() as u32);
    let path_sym = fcu
        .pool
        .intern_sym(ThreadId::MAIN, &format!("<flimg:{pkg_name}>"));

    let mut decl_ids = Vec::with_capacity(local_decl_count as usize);
    for local_idx in 0..local_decl_count {
        let entry = flimg.decl_entry(local_idx).ok();
        let (kind, flags, boundary, name_str, stable_hash) = if let Some(pod) = entry {
            let k = DeclKind::from_u8(pod.kind).unwrap_or(DeclKind::Function);
            let fl = DeclFlags::from_bits_truncate(pod.flags);
            let bd = ContractBoundary::from_u8(pod.boundary).unwrap_or(ContractBoundary::Public);
            let n = flimg
                .string_at(pod.name_str_idx)
                .map(|s| s.to_string())
                .unwrap_or_else(|_| format!("upstream_{local_idx}"));
            (k, fl, bd, n, StableDefHash128(pod.header_hir_hash))
        } else {
            (
                DeclKind::Function,
                DeclFlags::IS_PUBLIC,
                ContractBoundary::Public,
                format!("upstream_{local_idx}"),
                StableDefHash128::ZERO,
            )
        };

        let name_sym = fcu.pool.intern_sym(ThreadId::MAIN, &name_str);
        let decl_id = fcu.decls.alloc_static_decl(DeclMeta {
            pkg: pkg_id,
            kind,
            boundary,
            file: file_id,
            module: root_mod,
            flags,
            hir_item: local_idx,
            name: name_sym,
            parent: OptDeclId::NONE,
            stable_hash,
        });

        // Pre-mount published verification summaries directly from the `.flimg` mmap!
        if let Ok(&summary) = flimg.fn_summary(local_idx) {
            let sid = fcu.summaries.publish(&SummaryInput {
                flags: summary.flags,
                safety_level: summary.safety_level_enum(),
                purity_tier: summary.purity_tier_enum(),
                memory_effect: summary.memory_effect_enum(),
                boundary: summary.boundary_enum(),
                stack_bytes: summary.stack_bytes,
                stack_bound_kind: summary.stack_bound_kind_enum(),
                error_row: summary.error_row,
                effect_row: summary.effect_row,
                ..SummaryInput::default()
            });
            fcu.decls.verify_summaries.publish(decl_id.0, sid);
            fcu.deps.set_fingerprint(
                Dependee::FnSummary(decl_id),
                u128::from_le_bytes(summary.summary_hash),
            );
        }

        if let Ok(Some(path_str)) = flimg.cold_decl_path(local_idx) {
            fcu.cold_meta.set_decl_path(decl_id, path_str.to_string());
        } else {
            fcu.cold_meta
                .set_decl_path(decl_id, format!("{pkg_name}.{name_str}"));
        }

        if !flags.contains(DeclFlags::IS_LOCAL_IMPL) {
            register_protocol_if_match(fcu, pkg_name, &name_str, kind, decl_id);
            fcu.modules.insert_export(root_mod, name_sym, decl_id);
            report.name_to_decl.insert((pkg_id, name_str), decl_id);
        }
        report.decls.push(decl_id);
        decl_ids.push(decl_id);
    }

    for (exp_name, local_decl) in exports {
        if let Some(&decl_id) = decl_ids.get(*local_decl as usize)
            && !fcu
                .decls
                .meta(decl_id)
                .is_some_and(|m| m.flags.contains(DeclFlags::IS_LOCAL_IMPL))
        {
            let sym = fcu.pool.intern_sym(ThreadId::MAIN, exp_name);
            fcu.modules.insert_export(root_mod, sym, decl_id);
        }
    }

    let first_decl = decl_ids.first().map_or(0, |d| d.0);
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
}

/// Update an already-ingested declaration's source hashes (`SrcHeaderHash` / `SrcBodyHash`)
/// after an incremental edit and mark only changed dependees as `Outdated` in `Fcu::deps`!
///
/// Returns `(header_changed, body_changed)` so callers can trigger `DepGraph` Early Cutoff.
pub fn notify_decl_source_change(
    fcu: &Fcu,
    decl: DeclId,
    new_header_hash: [u8; 16],
    new_body_hash: [u8; 16],
) -> (bool, bool) {
    let new_h = u128::from_le_bytes(new_header_hash);
    let new_b = u128::from_le_bytes(new_body_hash);

    let header_changed = fcu.deps.fingerprint(Dependee::SrcHeaderHash(decl)) != Some(new_h);
    let body_changed = fcu.deps.fingerprint(Dependee::SrcBodyHash(decl)) != Some(new_b);

    if header_changed {
        fcu.deps
            .set_fingerprint(Dependee::SrcHeaderHash(decl), new_h);
        fcu.deps.mark_dependee_outdated(
            OutdatedKind::NotMarkedPo,
            Dependee::SrcHeaderHash(decl),
            &fcu.units,
        );
    }
    if body_changed {
        fcu.deps.set_fingerprint(Dependee::SrcBodyHash(decl), new_b);
        fcu.deps.mark_dependee_outdated(
            OutdatedKind::NotMarkedPo,
            Dependee::SrcBodyHash(decl),
            &fcu.units,
        );
    }
    (header_changed, body_changed)
}

// ── Internal Ingestion Helpers ──────────────────────────────────────────────

struct PendingFile<'a, 'hir> {
    file_id: FileId,
    pkg: PackageId,
    #[allow(dead_code)]
    pkg_name: String,
    module: ModuleId,
    file_path: String,
    hir: &'a hir::Package<'hir>,
    ordered_owners: Vec<(hir::OwnerId, DeclId, Option<DeclId>)>,
}

fn collect_hir_expr_child_items(
    expr: &hir::Expr<'_>,
    parent_raw: u32,
    out: &mut FxHashMap<u32, u32>,
) {
    match &expr.kind {
        hir::ExprKind::Item(child) => {
            out.insert(child.def_id.raw(), parent_raw);
        }
        hir::ExprKind::Block(b)
        | hir::ExprKind::UnsafeBlock(b)
        | hir::ExprKind::ComptimeBlock(b) => {
            for s in b.stmts {
                collect_hir_expr_child_items(s, parent_raw, out);
            }
            if let Some(e) = b.expr {
                collect_hir_expr_child_items(e, parent_raw, out);
            }
        }
        hir::ExprKind::Semi(inner) => collect_hir_expr_child_items(inner, parent_raw, out),
        _ => {}
    }
}

fn ensure_child_module(fcu: &Fcu, pkg: PackageId, parent: ModuleId, name: &str) -> ModuleId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    if let Some(existing) = fcu.modules.find_child(parent, sym) {
        return existing;
    }
    fcu.modules.add_module(pkg, Some(parent), false, sym)
}

fn ensure_module_chain(
    fcu: &Fcu,
    pkg: PackageId,
    root_mod: ModuleId,
    segments: &[String],
    cache: &mut FxHashMap<Vec<String>, ModuleId>,
) -> ModuleId {
    let mut cur_path = Vec::with_capacity(segments.len());
    let mut parent = root_mod;
    for seg in segments {
        cur_path.push(seg.clone());
        if let Some(&existing) = cache.get(&cur_path) {
            parent = existing;
        } else {
            let m = ensure_child_module(fcu, pkg, parent, seg);
            cache.insert(cur_path.clone(), m);
            parent = m;
        }
    }
    parent
}

fn assign_inline_mod_tree<'hir>(
    fcu: &Fcu,
    pkg: PackageId,
    hir: &hir::Package<'hir>,
    owner: hir::OwnerId,
    enclosing_mod: ModuleId,
    owner_module_id: &mut FxHashMap<u32, ModuleId>,
    visited: &mut FxHashSet<u32>,
) {
    let raw = owner.def_id.raw();
    if !visited.insert(raw) {
        return;
    }
    let Some(item) = hir.item(owner) else {
        return;
    };
    if owner == hir.root_mod {
        owner_module_id.insert(raw, enclosing_mod);
        if let hir::ItemKind::Mod(m) = &item.kind {
            for &child in &m.items {
                assign_inline_mod_tree(
                    fcu,
                    pkg,
                    hir,
                    child,
                    enclosing_mod,
                    owner_module_id,
                    visited,
                );
            }
        }
        return;
    }
    if let hir::ItemKind::Mod(m) = &item.kind {
        let mod_name = item.ident.name.to_string();
        let child_mod = ensure_child_module(fcu, pkg, enclosing_mod, &mod_name);
        owner_module_id.insert(raw, child_mod);
        for &child in &m.items {
            assign_inline_mod_tree(fcu, pkg, hir, child, child_mod, owner_module_id, visited);
        }
    } else {
        owner_module_id.insert(raw, enclosing_mod);
    }
}

fn compute_file_owner_modules<'hir>(
    fcu: &Fcu,
    pkg: PackageId,
    file_mod: ModuleId,
    hir: &hir::Package<'hir>,
    raw_owners: &[hir::OwnerId],
    owner_parent_raw: &FxHashMap<u32, u32>,
) -> FxHashMap<u32, ModuleId> {
    let mut owner_module_id: FxHashMap<u32, ModuleId> = FxHashMap::default();
    let mut visited: FxHashSet<u32> = FxHashSet::default();

    if hir.root_mod != hir::OwnerId::INVALID {
        assign_inline_mod_tree(
            fcu,
            pkg,
            hir,
            hir.root_mod,
            file_mod,
            &mut owner_module_id,
            &mut visited,
        );
    }

    // Handle any inline `mod` not directly reachable from `hir.root_mod` (e.g. a local
    // `mod` nested inside a function body or synthetic HIR packages without `root_mod`).
    let mut child_of_mod: FxHashSet<u32> = FxHashSet::default();
    for &ow in raw_owners {
        if let Some(item) = hir.item(ow)
            && let hir::ItemKind::Mod(m) = &item.kind
        {
            for &ch in &m.items {
                child_of_mod.insert(ch.def_id.raw());
            }
        }
    }
    for &ow in raw_owners {
        let raw = ow.def_id.raw();
        if visited.contains(&raw) || child_of_mod.contains(&raw) {
            continue;
        }
        if let Some(item) = hir.item(ow)
            && matches!(item.kind, hir::ItemKind::Mod(_))
        {
            let mut enclosing = file_mod;
            let mut cur = owner_parent_raw.get(&raw).copied();
            for _ in 0..64 {
                let Some(p) = cur else {
                    break;
                };
                if let Some(&pm) = owner_module_id.get(&p) {
                    enclosing = pm;
                    break;
                }
                cur = owner_parent_raw.get(&p).copied();
            }
            assign_inline_mod_tree(
                fcu,
                pkg,
                hir,
                ow,
                enclosing,
                &mut owner_module_id,
                &mut visited,
            );
        }
    }

    // Propagate lexical modules to nested children (`impl` methods, `trait` items,
    // `struct`/`enum` nested items, local fns/impls inside bodies).
    for &ow in raw_owners {
        let raw = ow.def_id.raw();
        if owner_module_id.contains_key(&raw) {
            continue;
        }
        let mut resolved = file_mod;
        let mut cur = owner_parent_raw.get(&raw).copied();
        for _ in 0..64 {
            let Some(p) = cur else {
                break;
            };
            if let Some(&pm) = owner_module_id.get(&p) {
                resolved = pm;
                break;
            }
            cur = owner_parent_raw.get(&p).copied();
        }
        owner_module_id.insert(raw, resolved);
    }

    owner_module_id
}

fn classify_hir_item(
    item: &hir::Item<'_>,
    is_public: bool,
    is_private: bool,
    is_named_impl: bool,
    has_parent: bool,
    parent_is_trait: bool,
    has_case_body: bool,
) -> (DeclKind, DeclFlags, ContractBoundary) {
    let mut flags = DeclFlags::empty();
    if is_public {
        flags |= DeclFlags::IS_PUBLIC;
    }
    if is_private {
        flags |= DeclFlags::IS_PRIVATE;
    }
    if is_named_impl {
        flags |= DeclFlags::NAMED_IMPL;
    }

    let mut boundary = if is_public {
        ContractBoundary::Public
    } else {
        ContractBoundary::Private
    };

    let kind = match &item.kind {
        hir::ItemKind::Fn(sig, _) => {
            apply_fn_modifiers(&mut flags, &sig.modifiers, !sig.clause_params.is_empty());
            if sig.modifiers.is_normal_form_head {
                DeclKind::NormalFormHead
            } else if sig.modifiers.is_test {
                DeclKind::Test
            } else if sig
                .params
                .iter()
                .any(|p| matches!(p.ty.kind, hir::common::TyParamKind::Case(_)))
            {
                flags |= DeclFlags::IS_OPEN | DeclFlags::IS_TRANSPARENT;
                DeclKind::OpenFn
            } else if has_parent {
                DeclKind::Method
            } else {
                DeclKind::Function
            }
        }
        hir::ItemKind::FnDeclaration(sig) => {
            apply_fn_modifiers(&mut flags, &sig.modifiers, !sig.clause_params.is_empty());
            if parent_is_trait {
                boundary = ContractBoundary::TraitMethod;
                DeclKind::Method
            } else if sig.modifiers.is_normal_form_head {
                DeclKind::NormalFormHead
            } else if has_case_body {
                flags.insert(DeclFlags::HAS_CASE_BODY);
                DeclKind::Function
            } else if sig.modifiers.is_function_template {
                DeclKind::Function
            } else {
                // Bodyless non-trait, non-normal-form function declarations are external FFI
                // imports whose bodies the compiler cannot verify: they are always `unsafe`
                // and can never be trusted as `pure`.
                flags.insert(DeclFlags::IS_UNSAFE);
                flags.remove(DeclFlags::IS_PURE);
                DeclKind::Function
            }
        }
        hir::ItemKind::Case(sig, _) => {
            apply_fn_modifiers(&mut flags, &sig.modifiers, !sig.clause_params.is_empty());
            boundary = ContractBoundary::CaseDef;
            DeclKind::Function
        }
        hir::ItemKind::TestTemplateInstance { .. } => DeclKind::Test,
        hir::ItemKind::FunctionTemplateInstance { modifiers, .. } => {
            apply_fn_modifiers(&mut flags, modifiers, false);
            if has_parent {
                DeclKind::Method
            } else {
                DeclKind::Function
            }
        }
        hir::ItemKind::WhereTemplate(_) => DeclKind::WhereTemplate,
        hir::ItemKind::Effect(_, mods) => {
            if mods.is_inline {
                flags |= DeclFlags::IS_INLINE;
            }
            if mods.is_direct_passing {
                flags |= DeclFlags::IS_DIRECT_PASSING;
            }
            if mods.is_async {
                flags |= DeclFlags::IS_ASYNC_EFFECT;
            }
            DeclKind::EffectOp
        }
        hir::ItemKind::EffectGroup(..) => DeclKind::Effect,
        hir::ItemKind::Struct(s) => {
            if !s.clause_params.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::Struct
        }
        hir::ItemKind::Enum(e) => {
            if !e.clause_params.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::Enum
        }
        hir::ItemKind::Union(u) => {
            if !u.clause_params.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::Union
        }
        hir::ItemKind::Newtype(_, cp, _) => {
            if !cp.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::Newtype
        }
        hir::ItemKind::TypeAlias(_, cp, _) => {
            if !cp.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::TypeAlias
        }
        hir::ItemKind::Trait(t) => {
            flags.set(DeclFlags::IS_UNSAFE, t.is_unsafe);
            if t.comptime_only {
                flags |= DeclFlags::IS_COMPTIME | DeclFlags::IS_PURE;
            }
            if !t.clause_params.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::Trait
        }
        hir::ItemKind::Impl(i) => {
            flags.set(DeclFlags::IS_UNSAFE, i.is_unsafe);
            flags.set(DeclFlags::IS_NEGATIVE_IMPL, i.is_negative);
            if matches!(i.phase, hir::ImplementationPhase::Comptime) {
                flags |= DeclFlags::IS_COMPTIME;
            }
            if !i.clause_params.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::Impl
        }
        hir::ItemKind::Associated(a) => {
            if a.parameters.is_empty() {
                DeclKind::AssocType
            } else {
                DeclKind::AssocConst
            }
        }
        hir::ItemKind::Const(..) => {
            flags |= DeclFlags::IS_COMPTIME;
            DeclKind::Const
        }
        hir::ItemKind::Static(_, _, is_mut) => {
            flags.set(DeclFlags::IS_MUTABLE_STATIC, *is_mut);
            DeclKind::Static
        }
        hir::ItemKind::Mod(..) => DeclKind::Module,
        hir::ItemKind::Deriver(..) => DeclKind::CodeGenerator,
        hir::ItemKind::Derive(d) => {
            flags.set(DeclFlags::IS_UNSAFE, d.is_unsafe);
            if matches!(d.phase, hir::ImplementationPhase::Comptime) {
                flags |= DeclFlags::IS_COMPTIME;
            }
            if !d.clause_params.is_empty() {
                flags |= DeclFlags::IS_GENERIC;
            }
            DeclKind::Impl
        }
        _ => DeclKind::Function,
    };

    (kind, flags, boundary)
}

fn apply_fn_modifiers(flags: &mut DeclFlags, m: &hir::item::FnModifiers, has_clauses: bool) {
    if m.is_comptime {
        flags.insert(DeclFlags::IS_COMPTIME | DeclFlags::IS_TRANSPARENT);
    }
    if m.is_pure {
        flags.insert(DeclFlags::IS_PURE);
    }
    if m.is_unsafe {
        flags.insert(DeclFlags::IS_UNSAFE);
    }
    if m.is_spec {
        flags.insert(DeclFlags::IS_SPEC);
    }
    if m.is_inline {
        flags.insert(DeclFlags::IS_INLINE | DeclFlags::IS_TRANSPARENT);
    }
    if m.is_quote {
        flags.insert(DeclFlags::IS_OPEN | DeclFlags::IS_TRANSPARENT);
    }
    if has_clauses {
        flags.insert(DeclFlags::IS_GENERIC | DeclFlags::IS_TRANSPARENT);
    }
}

pub(crate) fn register_protocol_by_anchor(
    fcu: &mut Fcu,
    anchor: fcu::BuiltinAttrId,
    kind: DeclKind,
    decl: DeclId,
) {
    use fcu::BuiltinAttrId as A;
    match (anchor, kind) {
        (A::LangIterator, DeclKind::Trait) => fcu.protocols.iterator_trait = Some(decl),
        (A::LangIntoIterator, DeclKind::Trait) => fcu.protocols.into_iterator_trait = Some(decl),
        (A::LangIndex, DeclKind::Trait) => fcu.protocols.index_trait = Some(decl),
        (A::LangComptimeIterator, DeclKind::Trait) => {
            fcu.protocols.comptime_iterator_trait = Some(decl)
        }
        (A::LangComptimeIntoIterator, DeclKind::Trait) => {
            fcu.protocols.comptime_into_iterator_trait = Some(decl)
        }
        (A::LangCarriedView, DeclKind::Function) => fcu.protocols.carried_view = Some(decl),
        (A::LangUnionView, DeclKind::Function) => fcu.protocols.union_view = Some(decl),
        (A::LangEmptyView, DeclKind::Function) => fcu.protocols.empty_view = Some(decl),
        (A::LangAsCell, DeclKind::Trait) => fcu.protocols.as_cell_trait = Some(decl),
        (A::LangCopy, DeclKind::Trait) => fcu.protocols.copy_trait = Some(decl),
        (A::LangClone, DeclKind::Trait) => fcu.protocols.clone_trait = Some(decl),
        (A::LangDrop, DeclKind::Trait) => fcu.protocols.drop_trait = Some(decl),
        (A::LangOnce, DeclKind::Trait) => fcu.protocols.once_trait = Some(decl),
        (A::LangLinear, DeclKind::Trait) => fcu.protocols.linear_trait = Some(decl),
        (A::LangSend, DeclKind::Trait) => fcu.protocols.send_trait = Some(decl),
        (A::LangSync, DeclKind::Trait) => fcu.protocols.sync_trait = Some(decl),
        (A::LangOptionCase, DeclKind::Trait) => fcu.protocols.option_case_trait = Some(decl),
        (A::LangVariadicCollector, DeclKind::Trait) => {
            fcu.protocols.variadic_collector_trait = Some(decl)
        }
        (A::LangExtendedVariadicCollector, DeclKind::Trait) => {
            fcu.protocols.extended_variadic_collector_trait = Some(decl)
        }
        (A::LangTryVariadicCollector, DeclKind::Trait) => {
            fcu.protocols.try_variadic_collector_trait = Some(decl)
        }
        (A::LangImplicitPassing, DeclKind::Trait) => {
            fcu.protocols.implicit_passing_trait = Some(decl)
        }
        (A::LangCallContext, DeclKind::Struct) => fcu.protocols.call_context_type = Some(decl),
        (A::LangCallDescription, DeclKind::Struct) => {
            fcu.protocols.call_description_type = Some(decl)
        }
        (A::LangListPatternView, DeclKind::Trait) => fcu.protocols.list_pattern_trait = Some(decl),
        (A::LangStableListPatternView, DeclKind::Trait) => {
            fcu.protocols.stable_list_pattern_trait = Some(decl)
        }
        (A::LangListPatternViewEndless, DeclKind::Trait) => {
            fcu.protocols.list_pattern_endless_trait = Some(decl)
        }
        (A::LangStableListPatternViewEndless, DeclKind::Trait) => {
            fcu.protocols.stable_list_pattern_endless_trait = Some(decl)
        }
        (A::LangRangeEnd, DeclKind::Enum) => fcu.protocols.range_end_type = Some(decl),
        (A::LangRangePatternView, DeclKind::Trait) => {
            fcu.protocols.range_pattern_trait = Some(decl)
        }
        (A::LangStableRangePatternView, DeclKind::Trait) => {
            fcu.protocols.stable_range_pattern_trait = Some(decl)
        }
        (A::LangConcatPatternView, DeclKind::Trait) => {
            fcu.protocols.concat_pattern_trait = Some(decl)
        }
        (A::LangStableConcatPatternView, DeclKind::Trait) => {
            fcu.protocols.stable_concat_pattern_trait = Some(decl)
        }
        (A::LangMapPatternView, DeclKind::Trait) => fcu.protocols.map_pattern_trait = Some(decl),
        (A::LangStableMapPatternView, DeclKind::Trait) => {
            fcu.protocols.stable_map_pattern_trait = Some(decl)
        }
        (A::LangStructPatternView, DeclKind::Trait) => {
            fcu.protocols.struct_pattern_trait = Some(decl)
        }
        (A::LangStableStructPatternView, DeclKind::Trait) => {
            fcu.protocols.stable_struct_pattern_trait = Some(decl)
        }
        (A::LangVariantPatternView, DeclKind::Trait) => {
            fcu.protocols.variant_pattern_trait = Some(decl)
        }
        (A::LangStableVariantPatternView, DeclKind::Trait) => {
            fcu.protocols.stable_variant_pattern_trait = Some(decl)
        }
        (A::LangTuplePatternView, DeclKind::Trait) => {
            fcu.protocols.tuple_pattern_trait = Some(decl)
        }
        (A::LangCodeBinding, DeclKind::Struct) => fcu.protocols.code_binding_type = Some(decl),
        (A::LangExprCode, DeclKind::Struct) => fcu.protocols.expr_code_type = Some(decl),
        (A::LangPatternShape, DeclKind::Enum) => fcu.protocols.pattern_shape_type = Some(decl),
        (A::LangPatternInput, DeclKind::Struct) => fcu.protocols.pattern_input_type = Some(decl),
        (A::LangMatchPreparation, DeclKind::Struct) => {
            fcu.protocols.match_preparation_type = Some(decl)
        }
        (A::LangTuplePatternPrefix, DeclKind::Struct) => {
            fcu.protocols.tuple_pattern_prefix_type = Some(decl)
        }
        (A::LangTuplePatternStart, DeclKind::Struct) => {
            fcu.protocols.tuple_pattern_start_type = Some(decl)
        }
        (A::LangTuplePatternSlot, DeclKind::Struct) => {
            fcu.protocols.tuple_pattern_slot_type = Some(decl)
        }
        (A::LangRuntimeAbort, DeclKind::Function) => fcu.protocols.runtime_abort_fn = Some(decl),
        (A::LangAwait, DeclKind::Trait) => fcu.protocols.await_trait = Some(decl),
        (A::LangAsyncRuntime, DeclKind::Trait) => fcu.protocols.async_runtime_trait = Some(decl),
        (A::LangAsyncHandle, DeclKind::Struct) => fcu.protocols.async_handle_type = Some(decl),
        (A::LangAsyncScopeGuard, DeclKind::Struct) => {
            fcu.protocols.async_scope_guard_type = Some(decl)
        }
        (A::LangAsyncRuntimeOps, DeclKind::Effect) => {
            fcu.protocols.async_runtime_ops_effect = Some(decl)
        }
        (A::LangAsyncSpawnTask, DeclKind::Function) => {
            fcu.protocols.async_spawn_task_fn = Some(decl)
        }
        (A::LangHandleError, DeclKind::Trait) => fcu.protocols.handle_error_trait = Some(decl),
        (A::LangStackPool, DeclKind::Trait) => fcu.protocols.stack_pool_trait = Some(decl),
        (A::LangStackPoolVtableAcquire, DeclKind::Function) => {
            fcu.protocols.stack_pool_vtable_acquire_fn = Some(decl)
        }
        (A::LangStackPoolVtableRelease, DeclKind::Function) => {
            fcu.protocols.stack_pool_vtable_release_fn = Some(decl)
        }
        (A::LangAdd, DeclKind::Trait) => fcu.protocols.add_trait = Some(decl),
        (A::LangSub, DeclKind::Trait) => fcu.protocols.sub_trait = Some(decl),
        (A::LangMul, DeclKind::Trait) => fcu.protocols.mul_trait = Some(decl),
        (A::LangDiv, DeclKind::Trait) => fcu.protocols.div_trait = Some(decl),
        (A::LangRem, DeclKind::Trait) => fcu.protocols.rem_trait = Some(decl),
        (A::LangLt, DeclKind::Trait) => fcu.protocols.lt_trait = Some(decl),
        (A::LangGt, DeclKind::Trait) => fcu.protocols.gt_trait = Some(decl),
        (A::LangOrd, DeclKind::Trait) => fcu.protocols.ord_trait = Some(decl),
        (A::LangEq, DeclKind::Trait) => fcu.protocols.eq_trait = Some(decl),
        (A::LangComptimeAdd, DeclKind::Trait) => fcu.protocols.comptime_add_trait = Some(decl),
        (A::LangComptimeSub, DeclKind::Trait) => fcu.protocols.comptime_sub_trait = Some(decl),
        (A::LangComptimeMul, DeclKind::Trait) => fcu.protocols.comptime_mul_trait = Some(decl),
        (A::LangComptimeDiv, DeclKind::Trait) => fcu.protocols.comptime_div_trait = Some(decl),
        (A::LangComptimeRem, DeclKind::Trait) => fcu.protocols.comptime_rem_trait = Some(decl),
        (A::LangComptimeLt, DeclKind::Trait) => fcu.protocols.comptime_lt_trait = Some(decl),
        (A::LangComptimeGt, DeclKind::Trait) => fcu.protocols.comptime_gt_trait = Some(decl),
        (A::LangComptimeOrd, DeclKind::Trait) => fcu.protocols.comptime_ord_trait = Some(decl),
        (A::LangComptimeEq, DeclKind::Trait) => fcu.protocols.comptime_eq_trait = Some(decl),
        (A::LangDefaultAllocator, _) => fcu.protocols.default_allocator_decl = Some(decl),
        (A::LangNfArray, DeclKind::Const | DeclKind::NormalFormHead) => {
            fcu.protocols.array_nf_decl = Some(decl)
        }
        (A::LangNfTuple, DeclKind::Const | DeclKind::NormalFormHead) => {
            fcu.protocols.tuple_nf_decl = Some(decl)
        }
        (A::LangNfPointer, DeclKind::Const | DeclKind::NormalFormHead) => {
            fcu.protocols.pointer_nf_decl = Some(decl)
        }
        (A::LangNfOptional, DeclKind::Const | DeclKind::NormalFormHead) => {
            fcu.protocols.optional_nf_decl = Some(decl)
        }
        (A::LangNfErrorQualified, DeclKind::Const | DeclKind::NormalFormHead) => {
            fcu.protocols.error_qualified_nf_decl = Some(decl)
        }
        (A::LangNfList, DeclKind::Const | DeclKind::NormalFormHead) => {
            fcu.protocols.list_nf_decl = Some(decl)
        }
        _ => {}
    }
}

pub(crate) fn register_protocol_if_match(
    fcu: &mut Fcu,
    pkg_name: &str,
    name: &str,
    kind: DeclKind,
    decl: DeclId,
) {
    // Sysroot protocols are registered strictly by closed `'builtin` anchors
    // (`register_protocol_by_anchor`). Retain only the standalone no-sysroot
    // fallback for synthetic single-file Rust unit tests when no anchored
    // protocol is present.
    if matches!(
        pkg_name,
        "builtin" | "meta" | "build" | "attrs" | "std" | "verification"
    ) || crate::ptc_bridge::is_builtin_package_decl(fcu, decl)
    {
        return;
    }
    match (name, kind) {
        ("Copy", DeclKind::Trait) if fcu.protocols.copy_trait.is_none() => {
            fcu.protocols.copy_trait = Some(decl);
        }
        ("Clone", DeclKind::Trait) if fcu.protocols.clone_trait.is_none() => {
            fcu.protocols.clone_trait = Some(decl);
        }
        ("Drop", DeclKind::Trait) if fcu.protocols.drop_trait.is_none() => {
            fcu.protocols.drop_trait = Some(decl);
        }
        ("Once", DeclKind::Trait) if fcu.protocols.once_trait.is_none() => {
            fcu.protocols.once_trait = Some(decl);
        }
        ("Linear", DeclKind::Trait) if fcu.protocols.linear_trait.is_none() => {
            fcu.protocols.linear_trait = Some(decl);
        }
        ("DefaultAllocator", _) if fcu.protocols.default_allocator_decl.is_none() => {
            fcu.protocols.default_allocator_decl = Some(decl);
        }
        _ => {}
    }
}

fn resolve_syntactic_decl(
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    name_to_decl: &FxHashMap<(PackageId, String), DeclId>,
    pkg: PackageId,
) -> Option<DeclId> {
    if expr_id.is_none() {
        return None;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedDef { def_id, .. } => file.resolve_def(def_id.0, def_id.1),
        OwnedExprKind::Path { segments, res } => {
            if let Some((p, i)) = res {
                if let Some(d) = file.resolve_def(*p, *i) {
                    return Some(d);
                }
            }
            segments
                .last()
                .and_then(|s| name_to_decl.get(&(pkg, s.name.clone())).copied())
        }
        OwnedExprKind::UnresolvedIdent(n) => name_to_decl.get(&(pkg, n.clone())).copied(),
        OwnedExprKind::Application(head, _)
        | OwnedExprKind::ExtendedApplication(head, _)
        | OwnedExprKind::NFApplication(head, _) => {
            resolve_syntactic_decl(file, *head, name_to_decl, pkg)
        }
        _ => None,
    }
}

fn syntactic_type_head(
    fcu: &fcu::Fcu,
    file: &OwnedFileHir,
    expr_id: OwnedExprId,
    name_to_decl: &FxHashMap<(PackageId, String), DeclId>,
    pkg: PackageId,
    typealias_heads: &FxHashMap<DeclId, TypeHeadKey>,
) -> Option<TypeHeadKey> {
    if expr_id.is_none() {
        return None;
    }
    let resolve_decl_head = |d: DeclId| -> TypeHeadKey {
        typealias_heads
            .get(&d)
            .copied()
            .unwrap_or_else(|| TypeHeadKey::nominal(d))
    };
    match &file.expr(expr_id).kind {
        OwnedExprKind::ResolvedClauseParam(..) => None, // blanket impl over generic param!
        OwnedExprKind::TyPtr(_) => Some(TypeHeadKey::pointer()),
        OwnedExprKind::TyOptional(_) => Some(TypeHeadKey::optional()),
        OwnedExprKind::ErrorQualifiedType(..) => {
            Some(TypeHeadKey::new(TypeHeadKind::ErrorResult, 0))
        }
        OwnedExprKind::EffectQualifiedType(..) => {
            Some(TypeHeadKey::new(TypeHeadKind::Computation, 0))
        }
        OwnedExprKind::TyFn { .. } | OwnedExprKind::TyFnArrow(..) => {
            Some(TypeHeadKey::new(TypeHeadKind::Function, 0))
        }
        OwnedExprKind::TyTraitObject(inner) => {
            let iface = resolve_syntactic_decl(file, *inner, name_to_decl, pkg)?;
            Some(TypeHeadKey::trait_object(iface))
        }
        OwnedExprKind::Builtin(b) => {
            if b == "BitVec" {
                Some(TypeHeadKey::new(TypeHeadKind::PrimitiveBitVec, 0))
            } else {
                builtin_name_to_type_head(b)
            }
        }
        OwnedExprKind::UnresolvedIdent(n) => {
            if let Some(prim) = builtin_name_to_type_head(n) {
                return Some(prim);
            }
            let d = name_to_decl.get(&(pkg, n.clone())).copied()?;
            Some(resolve_decl_head(d))
        }
        OwnedExprKind::ResolvedDef { def_id, .. } => {
            let d = file.resolve_def(def_id.0, def_id.1)?;
            Some(resolve_decl_head(d))
        }
        OwnedExprKind::Path { segments, res } => {
            if let Some((p, i)) = res {
                if let Some(d) = file.resolve_def(*p, *i) {
                    return Some(resolve_decl_head(d));
                }
            }
            if let Some(last) = segments.last() {
                if let Some(prim) = builtin_name_to_type_head(&last.name) {
                    return Some(prim);
                }
                if let Some(d) = name_to_decl.get(&(pkg, last.name.clone())).copied() {
                    return Some(resolve_decl_head(d));
                }
            }
            None
        }
        OwnedExprKind::Application(head, args)
        | OwnedExprKind::ExtendedApplication(head, args)
        | OwnedExprKind::NFApplication(head, args) => {
            let is_arb_int = matches!(&file.expr(*head).kind, OwnedExprKind::Builtin(b) if b == "ArbitraryWidthInteger")
                || resolve_syntactic_decl(file, *head, name_to_decl, pkg)
                    .is_some_and(|d| fcu.decls.is_builtin_arb_int(d));
            if is_arb_int {
                if let Some(prim) = syntactic_arb_int_primitive(file, args) {
                    return prim.fixed_id().map(TypeHeadKey::primitive);
                }
                return None;
            }
            syntactic_type_head(fcu, file, *head, name_to_decl, pkg, typealias_heads)
        }
        _ => None,
    }
}

pub(crate) fn syntactic_arb_int_primitive(
    file: &OwnedFileHir,
    args: &[crate::hir_repr::OwnedArg],
) -> Option<semantic_pool::Primitive> {
    use crate::hir_repr::{OwnedArg, OwnedLit};
    let mut width: Option<u16> = None;
    let mut signed: Option<bool> = None;
    for arg in args {
        match arg {
            OwnedArg::Positional(e) | OwnedArg::Implicit(e) => {
                if width.is_none()
                    && let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(*e).kind
                {
                    let cleaned = s.replace('_', "");
                    width = cleaned.parse::<u16>().ok();
                }
            }
            OwnedArg::Named(name, e) if name == "width" => {
                if let OwnedExprKind::Lit(OwnedLit::Integer(s)) = &file.expr(*e).kind {
                    let cleaned = s.replace('_', "");
                    width = cleaned.parse::<u16>().ok();
                }
            }
            OwnedArg::Named(name, e) if name == "signed" => {
                if let OwnedExprKind::Lit(OwnedLit::Bool(b)) = &file.expr(*e).kind {
                    signed = Some(*b);
                }
            }
            _ => {}
        }
    }
    let w = u8::try_from(width?).ok()?;
    semantic_pool::Primitive::fixed_integer(signed.unwrap_or(false), w)
}

/// Returns `true` iff `expr` is a direct concentrated `.ArbitraryWidthInteger'builtin`
/// or `.ArbitraryWidthInteger'builtin<...>` binding target.
fn is_raw_builtin_arb_int_target(file: &OwnedFileHir, expr: OwnedExprId) -> bool {
    match &file.expr(expr).kind {
        OwnedExprKind::Builtin(b) => b == "ArbitraryWidthInteger",
        OwnedExprKind::Application(head, _)
        | OwnedExprKind::ExtendedApplication(head, _)
        | OwnedExprKind::NFApplication(head, _) => {
            matches!(
                &file.expr(*head).kind,
                OwnedExprKind::Builtin(b) if b == "ArbitraryWidthInteger"
            )
        }
        _ => false,
    }
}

/// Returns `true` iff `expr` is a direct concentrated `.BitVec'builtin` or `.BitVec'builtin<...>`
/// binding target (never matching alias declaration names by string).
fn is_raw_builtin_bitvec_target(file: &OwnedFileHir, expr: OwnedExprId) -> bool {
    match &file.expr(expr).kind {
        OwnedExprKind::Builtin(b) => b == "BitVec",
        OwnedExprKind::Application(head, _)
        | OwnedExprKind::ExtendedApplication(head, _)
        | OwnedExprKind::NFApplication(head, _) => {
            matches!(&file.expr(*head).kind, OwnedExprKind::Builtin(b) if b == "BitVec")
        }
        _ => false,
    }
}

pub(crate) fn builtin_name_to_type_head(name: &str) -> Option<TypeHeadKey> {
    match name {
        "Tuple" => return Some(TypeHeadKey::new(TypeHeadKind::Tuple, 0)),
        "Pointer" => return Some(TypeHeadKey::pointer()),
        "Optional" => return Some(TypeHeadKey::optional()),
        "ErrorQualified" => return Some(TypeHeadKey::new(TypeHeadKind::ErrorResult, 0)),
        _ => {}
    }
    builtin_name_to_prim_head(name)
}

pub(crate) fn builtin_name_to_prim_head(name: &str) -> Option<TypeHeadKey> {
    let prim = builtin_name_to_primitive(name)?;
    match prim {
        semantic_pool::Primitive::BitVec(_) => {
            Some(TypeHeadKey::new(TypeHeadKind::PrimitiveBitVec, 0))
        }
        other => other.fixed_id().map(TypeHeadKey::primitive),
    }
}

/// Map a canonical builtin primitive spelling (e.g. `"u8"`, `"i32"`, `"bool"`, `"str"`)
/// to its [`semantic_pool::Primitive`].
pub fn builtin_name_to_primitive(name: &str) -> Option<semantic_pool::Primitive> {
    use semantic_pool::Primitive as P;
    Some(match name {
        "Type" => P::Type,
        "Object" => P::Object,
        "bool" => P::Bool,
        "char" => P::Char,
        "str" => P::Str,
        "Symbol" | "symbol" => P::Symbol,
        "Integer" | "comptime_int" => P::Integer,
        "Float" | "comptime_float" => P::Float,
        "Unit" | "unit" => P::Unit,
        "void" => P::Void,
        "never" | "Never" | "NoReturn" => P::Never,
        "Continuation" => P::Continuation,
        "MemoryView" => P::MemoryView,
        "MemoryEffect" => P::MemoryEffect,
        "i8" => P::I8,
        "i16" => P::I16,
        "i32" => P::I32,
        "i64" => P::I64,
        "i128" => P::I128,
        "u8" => P::U8,
        "u16" => P::U16,
        "u32" => P::U32,
        "u64" => P::U64,
        "u128" => P::U128,
        "isize" => P::Isize,
        "usize" => P::Usize,
        "f16" => P::F16,
        "bf16" => P::Bf16,
        "f32" => P::F32,
        "f64" => P::F64,
        _ => return None,
    })
}

pub fn compute_stable_def_hash(
    pkg_semantic_id: u64,
    file_path: &str,
    item_index: u32,
    canonical_path: &str,
) -> StableDefHash128 {
    let mut h = Sha256::new();
    h.update(b"fcu-decl-stable-v1:");
    h.update(&pkg_semantic_id.to_le_bytes());
    h.update(file_path.as_bytes());
    h.update(&item_index.to_le_bytes());
    h.update(canonical_path.as_bytes());
    let digest = h.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    StableDefHash128(out)
}

pub fn stable_pkg_semantic_id(name: &str) -> u64 {
    let mut h = Sha256::new();
    h.update(b"fcu-pkg-id-v1:");
    h.update(name.as_bytes());
    let d = h.finalize();
    u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
}
