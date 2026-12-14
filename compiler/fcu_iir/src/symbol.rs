//! Physical symbol selection shared by lowering, CGU planning and LLVM.
use crate::fl3::{Digest, View, atom, full_digest, node};
use crate::{
    CallConv, DropGlueRoot, FunctionLinkAttrs, IirUnit, MonoKey, PhysicalLlvmType as Phys,
    RuntimeEnvShape, collect_evidence_slots, unit_takes_exec_ctx,
};
use fcu::{DeclId, DeclKind, Fcu, Sort, TermId};
use flurry_hash::Sha256;
use semantic_pool::{Primitive, TermData};

fn empty(tag: &str) -> Digest {
    node(tag, &[])
}

fn target(fcu: &Fcu) -> Digest {
    let triple = fcu.cold_meta.link_target.clone().unwrap_or_else(|| {
        let abi = match fcu.target_os.as_str() {
            "linux" if cfg!(target_env = "musl") => "linux-musl",
            "linux" => "linux-gnu",
            other => other,
        };
        format!("{}-unknown-{abi}", fcu.target_arch)
    });
    let arch = triple.split('-').next().unwrap_or_default();
    let big = arch.ends_with("_be")
        || matches!(
            arch,
            "powerpc" | "powerpc64" | "mips" | "mips64" | "s390x" | "armeb" | "sparc" | "sparc64"
        );
    node(
        "target",
        &[
            atom(triple),
            atom(if big { "be" } else { "le" }),
            atom(fcu.target_pointer_bits.to_string()),
            atom("flurry-1"),
        ],
    )
}

fn term(fcu: &Fcu, t: TermId) -> Digest {
    let mut h = Sha256::new();
    crate::mono::hash_term_canonical(fcu, t, &mut h);
    h.finalize()
}

fn decl_digest(fcu: &Fcu, d: DeclId) -> Digest {
    let mut h = Sha256::new();
    crate::mono::hash_decl_canonical(fcu, d, &mut h);
    h.finalize()
}

fn impl_params(fcu: &Fcu, slice: fcu::ExtraSlice) -> Digest {
    let words = fcu.pool.extra_slice(slice);
    let mut items = Vec::with_capacity(words.len() / 4);
    for chunk in words.chunks_exact(4) {
        let sort = atom([chunk[0] as u8]);
        let domain = term(fcu, TermId(chunk[1]));
        let default_val = term(fcu, TermId(chunk[2]));
        let name = fcu::OptSymId(chunk[3])
            .get()
            .map(|s| node("name", &[atom(fcu.pool.sym_str(s))]))
            .unwrap_or_else(|| empty("unnamed"));
        items.push(node("param", &[sort, domain, default_val, name]));
    }
    node("params", &items)
}

fn impl_clauses(fcu: &Fcu, slice: fcu::ExtraSlice) -> Digest {
    let words = fcu.pool.extra_slice(slice);
    let mut items = Vec::new();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            1 if i + 1 < words.len() => {
                items.push(node("trait-arg", &[term(fcu, TermId(words[i + 1]))]));
                i += 2;
            }
            2 | 6 if i + 3 < words.len() => {
                let tag = if words[i] == 2 {
                    "trait-bound"
                } else {
                    "not-trait-bound"
                };
                let subject = term(fcu, TermId(words[i + 1]));
                let trait_id = decl_digest(fcu, DeclId(words[i + 2]));
                let arg_len = words[i + 3] as usize;
                if i + 4 + arg_len > words.len() {
                    break;
                }
                let args: Vec<Digest> = (0..arg_len)
                    .map(|k| term(fcu, TermId(words[i + 4 + k])))
                    .collect();
                items.push(node(tag, &[subject, trait_id, node("args", &args)]));
                i += 4 + arg_len;
            }
            3 | 4 | 5 if i + 2 < words.len() => {
                let tag = match words[i] {
                    3 => "type-eq",
                    4 => "type-neq",
                    _ => "subtype",
                };
                items.push(node(
                    tag,
                    &[
                        term(fcu, TermId(words[i + 1])),
                        term(fcu, TermId(words[i + 2])),
                    ],
                ));
                i += 3;
            }
            7 if i + 2 < words.len() => {
                items.push(node(
                    "comptime-pred",
                    &[
                        term(fcu, TermId(words[i + 1])),
                        atom([u8::from(words[i + 2] != 0)]),
                    ],
                ));
                i += 3;
            }
            _ => break,
        }
    }
    node("clauses", &items)
}

fn layout(ty: &Phys) -> Digest {
    match ty {
        Phys::Void => empty("void"),
        Phys::Int(w) => node("int", &[atom(w.to_string())]),
        Phys::Alignment(w) => node("align", &[atom(w.to_string())]),
        Phys::Float16 => empty("f16"),
        Phys::BFloat16 => empty("bf16"),
        Phys::Float32 => empty("f32"),
        Phys::Float64 => empty("f64"),
        Phys::Ptr => empty("ptr"),
        Phys::FnPtr => empty("fnptr"),
        Phys::Struct { fields, packed } => node(
            if *packed { "packed" } else { "struct" },
            &fields.iter().map(layout).collect::<Vec<_>>(),
        ),
        Phys::Array { elem, len } => node("array", &[atom(len.to_string()), layout(elem)]),
        Phys::Vector { elem, len } => node("vec", &[atom(len.to_string()), layout(elem)]),
    }
}

fn direct(fcu: &Fcu, t: TermId) -> Digest {
    let inner = match fcu.pool.view(t) {
        TermData::Primitive(p) if let Some((signed, width)) = p.fixed_integer_layout() => {
            node(if signed { "i" } else { "u" }, &[atom(width.to_string())])
        }
        TermData::Primitive(Primitive::Void) => empty("void"),
        _ => node(
            "repr",
            &[
                term(fcu, t),
                layout(&crate::lower_term_to_physical_type(fcu, t)),
            ],
        ),
    };
    node("direct", &[inner])
}

fn type_head(fcu: &Fcu, t: TermId) -> Option<DeclId> {
    match fcu.pool.view(t) {
        TermData::Nominal { decl, .. } | TermData::NormalForm { head: decl, .. } => Some(decl),
        _ => None,
    }
}

fn parts(fcu: &Fcu, d: DeclId, view: &mut View) -> Vec<Digest> {
    let Some(m) = fcu.decls.meta(d) else {
        return vec![];
    };
    let pkg = fcu
        .packages
        .package_name(m.pkg)
        .map(|s| fcu.pool.sym_str(s))
        .unwrap_or("anonymous");
    view.segment('P', pkg);
    let ver = fcu
        .cold_meta
        .package_versions
        .read()
        .get(&m.pkg)
        .map(|v| node("version", &[atom(v)]))
        .unwrap_or_else(|| empty("unversioned"));
    let source = if fcu.packages.is_builtin_impl_exempt(m.pkg) {
        "sysroot"
    } else {
        "root"
    };
    let mut keys = vec![node(
        "package",
        &[atom(pkg), ver, empty(source), empty("config")],
    )];
    for seg in fcu.modules.segments(m.module) {
        let s = fcu.pool.sym_str(seg);
        view.segment('M', s);
        keys.push(node("module", &[atom(s)]));
    }
    let mut cur = m.parent.get();
    let mut parents = Vec::new();
    while let Some(parent) = cur {
        if parents.contains(&parent) {
            break;
        }
        let Some(meta) = fcu.decls.meta(parent) else {
            break;
        };
        parents.push(parent);
        cur = meta.parent.get();
    }
    for parent in parents.into_iter().rev() {
        let meta = fcu.decls.meta(parent).unwrap();
        let name = fcu.pool.sym_str(meta.name);
        match meta.kind {
            DeclKind::Impl => {
                if let Some(header) = fcu.decls.impls.get(parent.0) {
                    let display = header
                        .named_impl
                        .get()
                        .or_else(|| {
                            type_head(fcu, header.subject)
                                .and_then(|d| fcu.decls.meta(d).map(|m| m.name))
                        })
                        .map(|s| fcu.pool.sym_str(s))
                        .unwrap_or("impl");
                    view.segment('I', display);
                    let trait_key = if header.trait_decl.0 == u32::MAX {
                        empty("inherent")
                    } else {
                        decl_digest(fcu, header.trait_decl)
                    };
                    let named_key = header
                        .named_impl
                        .get()
                        .map(|s| node("named", &[atom(fcu.pool.sym_str(s))]))
                        .unwrap_or_else(|| empty("anonymous"));
                    keys.push(node(
                        "impl",
                        &[
                            atom(name),
                            term(fcu, header.subject),
                            trait_key,
                            atom([header.phase as u8]),
                            named_key,
                            impl_params(fcu, header.type_params),
                            impl_clauses(fcu, header.clauses),
                        ],
                    ));
                } else {
                    view.segment('I', name);
                    keys.push(node("impl", &[atom(name)]));
                }
            }
            DeclKind::Module => {
                view.segment('M', name);
                keys.push(node("module", &[atom(name)]));
            }
            DeclKind::Function | DeclKind::Method | DeclKind::OpenFn => {
                view.segment('L', name);
                keys.push(node("local", &[atom(name)]));
            }
            _ => {
                view.segment('T', name);
                keys.push(node("type", &[atom(name), atom([meta.kind as u8])]));
            }
        }
    }
    keys
}

fn preview(fcu: &Fcu, args: &[TermId], v: &mut View) {
    v.arguments(args.len());
    for &a in args {
        if v.is_full() {
            break;
        }
        match fcu.pool.sort(a) {
            Sort::ComptimeValue => v.push("k"),
            Sort::Runtime => v.push("e"),
            Sort::Type => {
                v.push("t");
                let mut t = a;
                while !v.is_full() {
                    match fcu.pool.view(t) {
                        TermData::Pointer(inner) => {
                            v.push("p");
                            t = inner;
                            continue;
                        }
                        TermData::Optional(inner) => {
                            v.push("q");
                            t = inner;
                            continue;
                        }
                        TermData::Primitive(p) => match p {
                            Primitive::Bool => v.push("b"),
                            Primitive::Void => v.push("v"),
                            Primitive::Usize => v.push("w"),
                            Primitive::Isize => v.push("j"),
                            Primitive::Str => v.push("s"),
                            Primitive::F16 | Primitive::F32 | Primitive::F64 => {
                                v.push(&p.sexpr_name());
                                v.push("_");
                            }
                            _ if p.fixed_integer_layout().is_some() => {
                                v.push(&p.sexpr_name());
                                v.push("_");
                            }
                            _ => v.push("x"),
                        },
                        TermData::Nominal { decl, .. }
                        | TermData::NormalForm { head: decl, .. }
                            if fcu.decls.meta(decl).is_some() =>
                        {
                            v.push("d");
                            parts(fcu, decl, v);
                            v.segment('N', fcu.pool.sym_str(fcu.decls.meta(decl).unwrap().name));
                            match fcu.pool.view(t) {
                                TermData::Nominal { args, .. }
                                | TermData::NormalForm { args, .. } => preview(fcu, &args, v),
                                _ => unreachable!(),
                            }
                        }
                        _ => v.push("x"),
                    }
                    break;
                }
            }
        }
    }
}

pub(crate) fn env(fcu: &Fcu, shape: &RuntimeEnvShape) -> Digest {
    let mut slots = Vec::new();
    if shape.eliminates_alloc_err {
        slots.push(empty("elide-alloc-error"));
    }
    for (i, s) in shape.slots.iter().enumerate() {
        let mut fields = vec![atom(s.hole_id.to_string()), term(fcu, s.carrier_ty)];
        if let Some(id) = s.global_id {
            use fcu::GlobalRuntimeOrigin::*;
            fields.push(match fcu.runtime_origins.origin(id) {
                Some(DefaultAllocator) => {
                    node("singleton", &[atom("std.mem.DefaultAllocator.default")])
                }
                Some(StaticAddr(d)) => decl_digest(fcu, d),
                Some(ConstAddr { decl, ty }) => {
                    node("constant", &[decl_digest(fcu, decl), term(fcu, ty)])
                }
                None => node(
                    "singleton",
                    &[atom(
                        fcu.pool
                            .global_runtime_info(id)
                            .map(|d| d.label)
                            .unwrap_or_default(),
                    )],
                ),
            });
        } else if s.kind == crate::EnvSlotDeliveryKind::FieldDerived {
            fields.extend([
                atom(s.base_slot.to_string()),
                atom(s.field_index.to_string()),
            ]);
        } else {
            let first = shape.slots[..i]
                .iter()
                .position(|p| p.kind == s.kind && p.logical_identity == s.logical_identity)
                .unwrap_or(i);
            fields.push(atom(first.to_string()));
        }
        slots.push(node(s.kind.sexpr_name(), &fields));
    }
    node("env", &slots)
}

/// Fixed names are never reconstructed from a sanitized path.
pub fn fixed_name(fcu: &Fcu, key: MonoKey) -> Option<String> {
    let m = fcu.decls.meta(key.decl)?;
    let attrs = fcu
        .decls
        .sigs
        .get(key.decl.0)
        .map(|s| s.attrs)
        .unwrap_or_default();
    let a = FunctionLinkAttrs::from_decl(m.flags, attrs, false);
    if let Some(name) = fcu.decls.external_link_names.read().get(&key.decl) {
        return Some(name.clone());
    }
    if a.no_mangle
        || a.export_c
        || (a.abi != CallConv::FlurryFast
            && key.type_args.is_empty()
            && crate::resolve_runtime_env_shape(key.env_shape)
                .slots
                .is_empty())
    {
        return Some(fcu.pool.sym_str(m.name).to_string());
    }
    None
}

pub fn function(
    fcu: &Fcu,
    u: &IirUnit,
    shape: &RuntimeEnvShape,
    dispatch: Digest,
) -> Result<(String, Digest), String> {
    let key = u.key;
    let m = fcu.decls.meta(key.decl).ok_or("missing function origin")?;
    let leaf = fcu.pool.sym_str(m.name);
    if leaf.is_empty() {
        return Err("empty function name".into());
    }
    let mut path = View::default();
    let mut owner = parts(fcu, key.decl, &mut path);
    let (kind, role) = match m.kind {
        DeclKind::Method => ('M', "method"),
        DeclKind::Test => ('W', "test"),
        DeclKind::OpenFn => ('F', "open"),
        _ => ('F', "fn"),
    };
    owner.push(node(
        if kind == 'F' { "function" } else { role },
        &[atom(leaf)],
    ));
    let args = fcu.pool.term_slice(key.type_args);
    let mut av = View::default();
    preview(fcu, &args, &mut av);
    let args_digest = node(
        "args",
        &args.iter().map(|&a| term(fcu, a)).collect::<Vec<_>>(),
    );
    let params = node(
        "params",
        &u.params
            .iter()
            .map(|p| direct(fcu, p.ty.core))
            .collect::<Vec<_>>(),
    );
    let result = node("result", &[direct(fcu, u.return_ty.core)]);
    let mut hidden = Vec::new();
    for p in &u.env_params {
        hidden.push(node(
            "delivery",
            &[atom(p.hole_id.to_string()), direct(fcu, p.ty.core)],
        ));
    }
    if u.link_attrs.abi == CallConv::FlurryFast {
        for slot in collect_evidence_slots(fcu, u.effect_row) {
            hidden.push(node(
                "evidence",
                &[
                    decl_digest(fcu, slot.op_decl),
                    atom(slot.op_args_hash.to_string()),
                    atom([slot.abi as u8]),
                ],
            ));
        }
    }
    if unit_takes_exec_ctx(fcu, u) {
        hidden.push(empty("ctx"));
    }
    let row = |tag, t| {
        if t == TermId::EMPTY_ROW {
            empty(tag)
        } else {
            node(tag, &[term(fcu, t)])
        }
    };
    let call = node(
        "call",
        &[
            empty(if u.link_attrs.abi == CallConv::FlurryFast {
                "fast"
            } else {
                u.link_attrs.abi.sexpr_name()
            }),
            empty(if u.link_attrs.is_variadic {
                "variadic"
            } else {
                "fixed"
            }),
            params,
            result,
            env(fcu, shape),
            row("errors", u.error_row),
            row("effects", u.effect_row),
            node("hidden", &hidden),
        ],
    );
    let choices = if dispatch == Sha256::digest(b"FLURRY_DISPATCH_HASH_V1") {
        empty("choices")
    } else {
        node("choices", &[dispatch])
    };
    let digest = full_digest(node(
        "link",
        &[
            target(fcu),
            empty(role),
            node("owner", &owner),
            args_digest,
            call,
            choices,
        ],
    ));
    if let Some(fixed) = fixed_name(fcu, key) {
        if !args.is_empty()
            || !hidden.is_empty()
            || !shape.slots.is_empty()
            || fixed.is_empty()
            || fixed.contains('\0')
        {
            return Err(format!(
                "invalid fixed linkage for {leaf}: expected a single concrete entry without hidden parameters"
            ));
        }
        return Ok((fixed, digest));
    }
    Ok((path.finish(kind, leaf, &av, digest), digest))
}

pub fn drop_symbol(fcu: &Fcu, root: &DropGlueRoot) -> (String, Digest) {
    let mut path = View::default();
    if let Some(d) = type_head(fcu, root.ty).filter(|d| fcu.decls.meta(*d).is_some()) {
        parts(fcu, d, &mut path);
        path.segment('T', fcu.pool.sym_str(fcu.decls.meta(d).unwrap().name));
    } else {
        path.segment('P', "builtin");
    }
    let mut av = View::default();
    preview(fcu, &[root.ty], &mut av);
    let shape = crate::resolve_runtime_env_shape(root.env_shape);
    let digest = full_digest(node(
        "link",
        &[
            target(fcu),
            empty("drop"),
            direct(fcu, root.ty),
            env(fcu, &shape),
        ],
    ));
    (path.finish('D', "drop", &av, digest), digest)
}

pub fn static_symbol(fcu: &Fcu, d: DeclId, ty: TermId) -> Option<String> {
    if let Some(name) = fixed_name(fcu, MonoKey::monomorphic(d)) {
        return Some(name);
    }
    let meta = fcu.decls.meta(d)?;
    let mut path = View::default();
    let mut owner = parts(fcu, d, &mut path);
    let name = fcu.pool.sym_str(meta.name);
    owner.push(node("static", &[atom(name)]));
    let mut av = View::default();
    av.arguments(0);
    let mutable = fcu.decls.statics.get(d.0).is_some_and(|s| s.is_mut);
    let digest = full_digest(node(
        "link",
        &[
            target(fcu),
            node("owner", &owner),
            direct(fcu, ty),
            atom([mutable as u8]),
        ],
    ));
    Some(path.finish('S', name, &av, digest))
}

/// Run before cache lookup as well as single-module emission. Never let an
/// abbreviated digest or a duplicate export silently select a body.
pub fn validate_definitions(units: &[IirUnit]) -> Result<(), String> {
    let mut by_name = std::collections::HashMap::new();
    for u in units {
        if let Some(prev) = by_name.insert(u.symbol.as_str(), u) {
            if prev.link_digest != u.link_digest
                || prev.content_hash != u.content_hash
                || (prev.key.decl != u.key.decl && !u.symbol.starts_with("_FL3D"))
            {
                return Err(format!(
                    "conflicting definitions of linkage symbol {} (declarations {:?} and {:?})",
                    u.symbol, prev.key.decl, u.key.decl
                ));
            }
        }
    }
    Ok(())
}

/// Lifted code is scoped to its parent contract. Count only sibling sites of
/// the same kind so inserting an unrelated expression cannot rename them.
pub(crate) enum Helper<'a> {
    Closure(crate::IirId),
    Handler {
        site: crate::IirId,
        index: usize,
        capturing: bool,
    },
    Computation(crate::IirId),
    Cleanup(&'a str),
}

pub(crate) fn helper(fcu: &Fcu, u: &IirUnit, helper: Helper<'_>) -> String {
    let mut path = View::default();
    if let Some(meta) = fcu.decls.meta(u.key.decl) {
        parts(fcu, u.key.decl, &mut path);
        path.segment('L', fcu.pool.sym_str(meta.name));
    } else {
        path.segment('P', "builtin");
    }
    let mut fields = vec![u.link_digest];
    let (tag, role, leaf, site) = match helper {
        Helper::Closure(id) => ('C', "closure", "closure", Some(id)),
        Helper::Handler {
            site,
            index,
            capturing,
        } => {
            fields.push(atom(index.to_string()));
            (
                'E',
                if capturing {
                    "capturing-handler"
                } else {
                    "direct-handler"
                },
                "effect",
                Some(site),
            )
        }
        Helper::Computation(id) => ('E', "computation", "effect", Some(id)),
        Helper::Cleanup(owner) => {
            fields.push(atom(owner));
            ('T', "osdc-cleanup", "thunk", None)
        }
    };
    if let Some(id) = site {
        let op = u.ops[id.index()].0;
        let ordinal = u.ops[..id.index()].iter().filter(|o| o.0 == op).count();
        fields.push(atom(ordinal.to_string()));
        fields.push(term(fcu, u.tys[id.index()].core));
        path.segment('L', &format!("{role}{ordinal}"));
    }
    let mut av = View::default();
    preview(fcu, &fcu.pool.term_slice(u.key.type_args), &mut av);
    path.finish(tag, leaf, &av, full_digest(node(role, &fields)))
}

pub(crate) fn dynamic_drop(fcu: &Fcu, interface: DeclId) -> Result<String, crate::EmitError> {
    let m = fcu
        .decls
        .meta(interface)
        .ok_or_else(|| crate::EmitError::MalformedUnit("missing dynamic drop interface".into()))?;
    let mut path = View::default();
    let mut owner = parts(fcu, interface, &mut path);
    path.segment('T', fcu.pool.sym_str(m.name));
    owner.push(decl_digest(fcu, interface));
    let mut args = View::default();
    args.arguments(0);
    let digest = full_digest(node("dyn-drop", &[target(fcu), node("owner", &owner)]));
    Ok(path.finish('D', "drop", &args, digest))
}
