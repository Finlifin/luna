//! Structural term digests shared by declaration elaboration and native lowering.
//! A digest supplies deterministic order. Equality remains the identity of the
//! complete interned term in the current semantic pool.

use crate::{DeclId, Fcu, GlobalRuntimeId, GlobalRuntimeOrigin, RuntimeEnvId, SymId, TermId};
use flurry_hash::Sha256;
use semantic_pool::TermData;
use smallvec::SmallVec;

/// Feed a `DeclId`-renumbering-invariant identifier for `decl` into `hasher`.
pub fn hash_decl_canonical(fcu: &Fcu, decl: DeclId, hasher: &mut Sha256) {
    hash_decl_canonical_depth(fcu, decl, hasher, 0);
}

fn hash_decl_canonical_depth(fcu: &Fcu, decl: DeclId, hasher: &mut Sha256, depth: u8) {
    if let Some(m) = fcu.decls.meta(decl)
        && let Some(pkg) = fcu.packages.package_name(m.pkg)
    {
        hasher.update_u8(3);
        hasher.update_str(fcu.pool.sym_str(pkg));
        hasher.update_str(
            fcu.cold_meta
                .package_versions
                .read()
                .get(&m.pkg)
                .map_or("", String::as_str),
        );
        let segments = fcu.modules.segments(m.module);
        hasher.update_u32(segments.len() as u32);
        for name in segments {
            hasher.update_str(fcu.pool.sym_str(name));
        }
        let mut current = Some(decl);
        while let Some(d) = current
            && let Some(meta) = fcu.decls.meta(d)
        {
            hasher.update_u8(1);
            hasher.update_u8(meta.kind as u8);
            hasher.update_str(fcu.pool.sym_str(meta.name));
            if meta.kind == crate::DeclKind::Impl
                && depth < 4
                && let Some(header) = fcu.decls.impls.get(d.0)
            {
                hasher.update_u8(0x49);
                hash_term_canonical_depth(fcu, header.subject, hasher, depth + 1);
                if header.trait_decl.0 == u32::MAX {
                    hasher.update_u8(0);
                } else {
                    hasher.update_u8(1);
                    hash_decl_canonical_depth(fcu, header.trait_decl, hasher, depth + 1);
                }
                hasher.update_u8(header.phase as u8);
                if let Some(named) = header.named_impl.get() {
                    hasher.update_u8(1);
                    hasher.update_str(fcu.pool.sym_str(named));
                } else {
                    hasher.update_u8(0);
                }
                let pwords = fcu.pool.extra_slice(header.type_params);
                hasher.update_u32((pwords.len() / 4) as u32);
                for chunk in pwords.chunks_exact(4) {
                    hasher.update_u32(chunk[0]);
                    hash_term_canonical_depth(fcu, TermId(chunk[1]), hasher, depth + 1);
                    hash_term_canonical_depth(fcu, TermId(chunk[2]), hasher, depth + 1);
                    if let Some(pname) = crate::OptSymId(chunk[3]).get() {
                        hasher.update_u8(1);
                        hasher.update_str(fcu.pool.sym_str(pname));
                    } else {
                        hasher.update_u8(0);
                    }
                }
                let cwords = fcu.pool.extra_slice(header.clauses);
                let mut ci = 0;
                while ci < cwords.len() {
                    let tag = cwords[ci];
                    match tag {
                        1 if ci + 1 < cwords.len() => {
                            hasher.update_u32(tag);
                            hash_term_canonical_depth(
                                fcu,
                                TermId(cwords[ci + 1]),
                                hasher,
                                depth + 1,
                            );
                            ci += 2;
                        }
                        2 | 6 if ci + 3 < cwords.len() => {
                            let arg_len = cwords[ci + 3] as usize;
                            if ci + 4 + arg_len > cwords.len() {
                                break;
                            }
                            hasher.update_u32(tag);
                            hash_term_canonical_depth(
                                fcu,
                                TermId(cwords[ci + 1]),
                                hasher,
                                depth + 1,
                            );
                            hash_decl_canonical_depth(
                                fcu,
                                DeclId(cwords[ci + 2]),
                                hasher,
                                depth + 1,
                            );
                            hasher.update_u32(arg_len as u32);
                            for k in 0..arg_len {
                                hash_term_canonical_depth(
                                    fcu,
                                    TermId(cwords[ci + 4 + k]),
                                    hasher,
                                    depth + 1,
                                );
                            }
                            ci += 4 + arg_len;
                        }
                        3..=5 if ci + 2 < cwords.len() => {
                            hasher.update_u32(tag);
                            hash_term_canonical_depth(
                                fcu,
                                TermId(cwords[ci + 1]),
                                hasher,
                                depth + 1,
                            );
                            hash_term_canonical_depth(
                                fcu,
                                TermId(cwords[ci + 2]),
                                hasher,
                                depth + 1,
                            );
                            ci += 3;
                        }
                        7 if ci + 2 < cwords.len() => {
                            hasher.update_u32(tag);
                            hash_term_canonical_depth(
                                fcu,
                                TermId(cwords[ci + 1]),
                                hasher,
                                depth + 1,
                            );
                            hasher.update_u8(u8::from(cwords[ci + 2] != 0));
                            ci += 3;
                        }
                        _ => break,
                    }
                }
                hasher.update_u8(0);
            }
            current = meta.parent.get();
        }
        hasher.update_u8(0);
    } else if let Some(path) = fcu.cold_meta.decl_path(decl) {
        hasher.update_u8(1);
        hasher.update_str(&path);
    } else if let Some(m) = fcu.decls.meta(decl) {
        hasher.update_u8(2);
        hasher.update(&m.stable_hash.0);
    } else {
        hasher.update_u8(0);
        hasher.update_u32(decl.0);
    }
}

enum Part {
    Term(TermId),
    Decl(DeclId),
    GlobalLabel(Box<str>),
    Symbol(SymId),
    Byte(u8),
    Word(u32),
    Wide(u64),
    BeginMember,
    EndMember,
    EndRow(usize),
    EndEffectRow {
        count: usize,
        edges: Box<[(u32, u32)]>,
    },
}

type Work = SmallVec<[Part; 16]>;

/// Walk the structural encoding with an explicit work list. No depth marker
/// substitutes for the identity of a descendant. Nested unordered rows sort
/// complete member digests without recursing on the native stack.
pub fn hash_term_canonical(fcu: &Fcu, term: TermId, hasher: &mut Sha256) {
    hash_term_canonical_depth(fcu, term, hasher, 0);
}

fn hash_term_canonical_depth(fcu: &Fcu, term: TermId, hasher: &mut Sha256, depth: u8) {
    let mut work = Work::new();
    work.push(Part::Term(term));
    hash_parts(fcu, work, hasher, depth);
}

fn hash_parts(fcu: &Fcu, mut work: Work, hasher: &mut Sha256, depth: u8) {
    work.reverse();
    let mut outer: Vec<Sha256> = Vec::new();
    let mut members: SmallVec<[[u8; 32]; 4]> = SmallVec::new();
    while let Some(part) = work.pop() {
        match part {
            Part::Term(term) => {
                let start = work.len();
                expand_term(fcu, term, &mut work);
                work[start..].reverse();
            }
            Part::Decl(d) => hash_decl_canonical_depth(fcu, d, hasher, depth),
            Part::GlobalLabel(label) => hasher.update_str(&label),
            Part::Symbol(s) => hasher.update_str(fcu.pool.sym_str(s)),
            Part::Byte(n) => hasher.update_u8(n),
            Part::Word(n) => hasher.update_u32(n),
            Part::Wide(n) => hasher.update_u64(n),
            Part::BeginMember => outer.push(std::mem::replace(hasher, Sha256::new())),
            Part::EndMember => {
                let parent = outer.pop().expect("paired row member");
                members.push(std::mem::replace(hasher, parent).finalize());
            }
            Part::EndRow(n) => {
                let start = members.len() - n;
                members[start..].sort_unstable();
                for digest in members.drain(start..) {
                    hasher.update(&digest);
                }
            }
            Part::EndEffectRow { count, edges } => {
                let start = members.len() - count;
                let digests = &members[start..];
                let mut in_degree: SmallVec<[u32; 8]> = smallvec::smallvec![0; count];
                let mut adj: Vec<SmallVec<[u32; 4]>> = vec![SmallVec::new(); count];
                for &(u, v) in edges.iter() {
                    adj[u as usize].push(v);
                    in_degree[v as usize] += 1;
                }
                let mut picked: SmallVec<[bool; 8]> = smallvec::smallvec![false; count];
                for _ in 0..count {
                    let mut best: Option<usize> = None;
                    for i in 0..count {
                        if picked[i] || in_degree[i] != 0 {
                            continue;
                        }
                        if best.is_none_or(|b| digests[i] < digests[b]) {
                            best = Some(i);
                        }
                    }
                    let idx = best.expect("effect dependence graph is a strict DAG");
                    picked[idx] = true;
                    hasher.update(&digests[idx]);
                    for &nxt in &adj[idx] {
                        in_degree[nxt as usize] -= 1;
                    }
                }
                members.truncate(start);
            }
        }
    }
}

fn expand_term(fcu: &Fcu, term: TermId, work: &mut Work) {
    let pool = &fcu.pool;
    match pool.view(term) {
        TermData::Nominal { decl, args } => {
            work.push(Part::Byte(10));
            work.push(Part::Decl(decl));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::NormalForm { head, args, sort } => {
            work.push(Part::Byte(11));
            work.push(Part::Decl(head));
            work.push(Part::Byte(sort as u8));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::Tuple(items) => {
            work.push(Part::Byte(12));
            work.push(Part::Word(items.len() as u32));
            for it in items {
                work.push(Part::Term(it));
            }
        }
        TermData::Pointer(inner) => {
            work.push(Part::Byte(13));
            work.push(Part::Term(inner));
        }
        TermData::Optional(inner) => {
            work.push(Part::Byte(14));
            work.push(Part::Term(inner));
        }
        TermData::Lift(inner) => {
            work.push(Part::Byte(15));
            work.push(Part::Term(inner));
        }
        TermData::ErrorResult { errors, result } => {
            work.push(Part::Byte(16));
            let n = errors.len();
            work.push(Part::Word(n as u32));
            for e in errors {
                work.extend([Part::BeginMember, Part::Term(e), Part::EndMember]);
            }
            work.push(Part::EndRow(n));
            work.push(Part::Term(result));
        }
        TermData::Computation { effects, result } => {
            let mut flat: SmallVec<[semantic_pool::EffectOp; 8]> = SmallVec::new();
            flat.extend(effects);
            let mut cur_res = result;
            while let TermData::Computation {
                effects: inner_effects,
                result: inner_res,
            } = pool.view(cur_res)
            {
                flat.extend(inner_effects);
                cur_res = inner_res;
            }
            if flat.is_empty() {
                work.push(Part::Term(cur_res));
                return;
            }
            let n = flat.len();
            let mut edges: Vec<(u32, u32)> = Vec::new();
            for i in 0..n {
                for j in (i + 1)..n {
                    if !pool.effect_ops_provably_distinct(&flat[i], &flat[j]) {
                        edges.push((i as u32, j as u32));
                    }
                }
            }
            work.push(Part::Byte(17));
            work.push(Part::Word(n as u32));
            for e in &flat {
                work.push(Part::BeginMember);
                work.push(Part::Decl(e.decl));
                work.push(Part::Word(e.args.len() as u32));
                for &a in &e.args {
                    work.push(Part::Term(a));
                }
                work.push(Part::EndMember);
            }
            work.push(Part::EndEffectRow {
                count: n,
                edges: edges.into_boxed_slice(),
            });
            work.push(Part::Term(cur_res));
        }
        TermData::Rigid { decl, sort } => {
            work.push(Part::Byte(18));
            work.push(Part::Decl(decl));
            work.push(Part::Byte(sort as u8));
        }
        TermData::ValFunction { decl, args } => {
            work.push(Part::Byte(19));
            work.push(Part::Decl(decl));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::ValSymbol(s) => {
            work.push(Part::Byte(20));
            work.push(Part::Symbol(s));
        }
        TermData::ValString(s) => {
            work.push(Part::Byte(21));
            work.push(Part::Symbol(s));
        }
        TermData::ValTuple(items) => {
            work.push(Part::Byte(22));
            work.push(Part::Word(items.len() as u32));
            for it in items {
                work.push(Part::Term(it));
            }
        }
        TermData::ValNominal {
            ty,
            variant,
            fields,
        } => {
            work.push(Part::Byte(23));
            work.push(Part::Term(ty));
            work.push(Part::Word(variant.unwrap_or(u32::MAX)));
            work.push(Part::Word(fields.len() as u32));
            for f in fields {
                work.push(Part::Term(f));
            }
        }
        TermData::ValOptional { ty, value } => {
            work.push(Part::Byte(25));
            work.push(Part::Term(ty));
            if let Some(v) = value {
                work.push(Part::Byte(1));
                work.push(Part::Term(v));
            } else {
                work.push(Part::Byte(0));
            }
        }
        TermData::TraitObject { interface, args } => {
            work.push(Part::Byte(26));
            work.push(Part::Decl(interface));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            work.push(Part::Byte(27));
            work.push(Part::Word(environment.len() as u32));
            for e in environment {
                work.push(Part::Term(e));
            }
            work.push(Part::Term(signature));
        }
        TermData::Function { params, result, .. } => {
            work.push(Part::Byte(28));
            work.push(Part::Word(params.len() as u32));
            for p in params {
                work.push(Part::Byte(p.sort as u8));
                work.push(Part::Term(p.ty));
            }
            work.push(Part::Term(result));
        }
        TermData::UnsafeFunction(inner) => {
            work.push(Part::Byte(54));
            work.push(Part::Term(inner));
        }
        TermData::RefinedTrait {
            base,
            interface,
            args,
        } => {
            work.push(Part::Byte(56));
            work.push(Part::Term(base));
            work.push(Part::Decl(interface));
            work.push(Part::Word(args.len() as u32));
            work.extend(args.into_iter().map(Part::Term));
        }
        TermData::RefinedCallback { base, guarantees } => {
            work.push(Part::Byte(57));
            work.push(Part::Term(base));
            work.push(Part::Byte(guarantees));
        }
        TermData::PureFunction(inner) => {
            work.push(Part::Byte(29));
            work.push(Part::Term(inner));
        }
        TermData::AbiFunction {
            abi,
            variadic,
            inner,
        } => {
            work.push(Part::Byte(55));
            work.push(Part::Byte(abi as u8));
            work.push(Part::Byte(u8::from(variadic)));
            work.push(Part::Term(inner));
        }
        TermData::ComptimeCall {
            decl,
            ty,
            type_args,
            args,
        } => {
            work.push(Part::Byte(30));
            work.push(Part::Decl(decl));
            work.push(Part::Term(ty));
            work.push(Part::Word(type_args.len() as u32));
            for a in type_args {
                work.push(Part::Term(a));
            }
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::RuntimeGlobal(gid) => {
            work.push(Part::Byte(31));
            hash_global_runtime_canonical(fcu, gid, work);
        }
        TermData::ValListConcat { ty, parts } => {
            work.push(Part::Byte(32));
            work.push(Part::Term(ty));
            work.push(Part::Word(parts.len() as u32));
            for p in parts {
                work.push(Part::Term(p));
            }
        }
        TermData::Record(fields) => {
            work.push(Part::Byte(33));
            work.push(Part::Word(fields.len() as u32));
            for (s, t) in fields {
                work.push(Part::Symbol(s));
                work.push(Part::Term(t));
            }
        }
        TermData::DeferredErrorResult { errors, result } => {
            work.push(Part::Byte(34));
            work.push(Part::Term(errors));
            work.push(Part::Term(result));
        }
        TermData::ContextualClosure { context, signature } => {
            work.push(Part::Byte(35));
            work.push(Part::Term(context));
            work.push(Part::Term(signature));
        }
        TermData::ClosureContextValue(items) => {
            work.push(Part::Byte(36));
            work.push(Part::Word(items.len() as u32));
            for it in items {
                work.push(Part::Term(it));
            }
        }
        TermData::FieldType { subject, field } => {
            work.push(Part::Byte(37));
            work.push(Part::Term(subject));
            work.push(Part::Term(field));
        }
        TermData::VariantFieldType {
            subject,
            variant,
            field,
        } => {
            work.push(Part::Byte(38));
            work.push(Part::Term(subject));
            work.push(Part::Term(variant));
            work.push(Part::Term(field));
        }
        TermData::AssociatedType {
            interface,
            member,
            subject,
            args,
        } => {
            work.push(Part::Byte(40));
            work.push(Part::Decl(interface));
            work.push(Part::Decl(member));
            work.push(Part::Term(subject));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::AssociatedValue {
            interface,
            member,
            subject,
            args,
        } => {
            work.push(Part::Byte(41));
            work.push(Part::Decl(interface));
            work.push(Part::Decl(member));
            work.push(Part::Term(subject));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::AssociatedTypeCall {
            interface,
            member,
            subject,
            args,
            call_args,
        } => {
            work.push(Part::Byte(42));
            work.push(Part::Decl(interface));
            work.push(Part::Decl(member));
            work.push(Part::Term(subject));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
            work.push(Part::Word(call_args.len() as u32));
            for a in call_args {
                work.push(Part::Term(a));
            }
        }
        TermData::ComptimeFunction(inner) => {
            work.push(Part::Byte(43));
            work.push(Part::Term(inner));
        }
        TermData::ValRecord(fields) => {
            if let Some(typed) = pool.view_typed_record(term) {
                work.push(Part::Byte(54));
                work.push(Part::Word(typed.len() as u32));
                for (s, ty, t) in typed {
                    work.push(Part::Symbol(s));
                    work.push(Part::Term(ty));
                    work.push(Part::Term(t));
                }
            } else {
                work.push(Part::Byte(44));
                work.push(Part::Word(fields.len() as u32));
                for (s, t) in fields {
                    work.push(Part::Symbol(s));
                    work.push(Part::Term(t));
                }
            }
        }
        TermData::ValError { ty, label, value } => {
            work.push(Part::Byte(45));
            work.push(Part::Term(ty));
            if let Some(l) = label {
                work.push(Part::Byte(1));
                work.push(Part::Term(l));
            } else {
                work.push(Part::Byte(0));
            }
            work.push(Part::Term(value));
        }
        TermData::ValMethod {
            interface,
            member,
            subject,
            interface_args,
            method_args,
        } => {
            work.push(Part::Byte(46));
            work.push(Part::Decl(interface));
            work.push(Part::Decl(member));
            work.push(Part::Term(subject));
            work.push(Part::Word(interface_args.len() as u32));
            for a in interface_args {
                work.push(Part::Term(a));
            }
            work.push(Part::Word(method_args.len() as u32));
            for a in method_args {
                work.push(Part::Term(a));
            }
        }
        TermData::ValClosureSnapshot { factory, args } => {
            work.push(Part::Byte(47));
            work.push(Part::Decl(factory));
            work.push(Part::Word(args.len() as u32));
            for a in args {
                work.push(Part::Term(a));
            }
        }
        TermData::NormalFormFunction {
            inner,
            collector_index,
        } => {
            work.push(Part::Byte(48));
            work.push(Part::Term(inner));
            work.push(Part::Word(collector_index.unwrap_or(u32::MAX)));
        }
        TermData::CodeExpr { context, result } => {
            work.push(Part::Byte(49));
            work.push(Part::Byte(u8::from(pool.is_code_expr_unsafe(term))));
            work.push(Part::Word(context.len() as u32));
            for (s, t) in context {
                work.push(Part::Symbol(s));
                work.push(Part::Term(t));
            }
            work.push(Part::Term(result));
        }
        TermData::CodePattern { subject, context } => {
            work.push(Part::Byte(50));
            work.push(Part::Term(subject));
            work.push(Part::Word(context.len() as u32));
            for (s, t) in context {
                work.push(Part::Symbol(s));
                work.push(Part::Term(t));
            }
        }
        TermData::RuntimeField { base, field_index } => {
            work.push(Part::Byte(51));
            work.push(Part::Term(base));
            work.push(Part::Word(field_index));
        }
        TermData::TypeCore { holes, body } => {
            work.push(Part::Byte(52));
            work.push(Part::Word(holes.len() as u32));
            for h in holes {
                work.push(Part::Byte(h.sort as u8));
                work.push(Part::Term(h.ty));
            }
            work.push(Part::Term(body));
        }
        TermData::ValClosure {
            ty,
            body_sexpr,
            captures,
        } => {
            work.push(Part::Byte(53));
            work.push(Part::Term(ty));
            work.push(Part::Symbol(body_sexpr));
            work.push(Part::Word(captures.len() as u32));
            for c in captures {
                work.push(Part::Term(c));
            }
        }
        _ => {
            work.push(Part::Byte(1));
            work.push(Part::Wide(pool.stable_hash(term)));
        }
    }
}

/// Feed a `GlobalRuntimeId`-numbering-invariant identifier into `hasher`.
fn hash_global_runtime_canonical(fcu: &Fcu, gid: GlobalRuntimeId, work: &mut Work) {
    if let Some(origin) = fcu.runtime_origins.origin(gid) {
        match origin {
            GlobalRuntimeOrigin::DefaultAllocator => {
                work.push(Part::Byte(1));
                return;
            }
            GlobalRuntimeOrigin::StaticAddr(d) => {
                work.push(Part::Byte(2));
                work.push(Part::Decl(d));
                return;
            }
            GlobalRuntimeOrigin::ConstAddr { decl, ty } => {
                work.push(Part::Byte(3));
                work.push(Part::Decl(decl));
                work.push(Part::Term(ty));
                return;
            }
        }
    }
    if let Some(desc) = fcu.pool.global_runtime_info(gid) {
        if desc.label == "std.mem.DefaultAllocator.default" {
            work.push(Part::Byte(1));
        } else {
            work.push(Part::Byte(4));
            work.push(Part::GlobalLabel(desc.label.into_boxed_str()));
            work.push(Part::Decl(desc.owner));
            work.push(Part::Word(desc.field_path.len() as u32));
            for &f in &desc.field_path {
                work.push(Part::Word(f));
            }
        }
    } else {
        work.push(Part::Byte(5));
        work.push(Part::Word(gid.0));
    }
}

/// Canonical 64-bit structural digest of `term`, invariant to `DeclId`/`SymId`/lane numbering.
pub fn hash_term_canonical_u64(fcu: &Fcu, term: TermId) -> u64 {
    let mut h = Sha256::new();
    hash_term_canonical(fcu, term, &mut h);
    let d = h.finalize();
    u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
}

/// Deterministic non-zero 128-bit canonical type identity encoded as two `u64` words `(lo, hi)`.
/// Used as the 8-byte-aligned `[2 x i64]` tag for open/erased error rows (`(0, 0)` is reserved for `Ok`).
pub fn hash_term_canonical_u64x2(fcu: &Fcu, term: TermId) -> (u64, u64) {
    let mut h = Sha256::new();
    hash_term_canonical(fcu, term, &mut h);
    let d = h.finalize();
    let mut lo = u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]);
    let hi = u64::from_le_bytes([d[8], d[9], d[10], d[11], d[12], d[13], d[14], d[15]]);
    if lo == 0 && hi == 0 {
        lo = 1;
    }
    (lo, hi)
}

/// Feed a `DeclId`-invariant structural encoding of `env` into `hasher`.
pub fn hash_runtime_env_canonical(fcu: &Fcu, env: RuntimeEnvId, hasher: &mut Sha256) {
    if env.is_empty() {
        hasher.update_u8(0);
        return;
    }
    hasher.update_u8(1);
    let atoms = fcu.pool.env_atoms(env);
    hasher.update_u32(atoms.len() as u32);
    for atom in atoms {
        match atom.as_entry() {
            semantic_pool::RuntimeAtomKind::Local { owner, slot } => {
                hasher.update_u8(1);
                hash_decl_canonical(fcu, DeclId(owner), hasher);
                hasher.update_u32(slot);
            }
            semantic_pool::RuntimeAtomKind::Global(gid) => {
                hasher.update_u8(2);
                let mut work = Work::new();
                hash_global_runtime_canonical(fcu, gid, &mut work);
                hash_parts(fcu, work, hasher, 0);
            }
            semantic_pool::RuntimeAtomKind::Rigid(d) => {
                hasher.update_u8(3);
                hash_decl_canonical(fcu, d, hasher);
            }
            _ => {
                hasher.update_u8(4);
                hasher.update_u32(atom.kind);
                hasher.update_u32(atom.payload_a);
                hasher.update_u32(atom.payload_b);
            }
        }
    }
}

/// Preserve the established first-word ordering while consulting the rest
/// of the digest on a tie. Consumers must compare terms for membership.
pub fn error_order_key(fcu: &Fcu, term: TermId) -> [u64; 4] {
    let mut h = Sha256::new();
    hash_term_canonical(fcu, term, &mut h);
    let bytes = h.finalize();
    std::array::from_fn(|i| u64::from_le_bytes(bytes[i * 8..][..8].try_into().unwrap()))
}

// Structural hashing must not silently replace a deep descendant with a
// sentinel or conflate distinct function wrappers.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ThreadId;
    use semantic_pool::TermKey;

    #[test]
    fn nested_error_member_identity_survives_qualifiers_and_deep_types() {
        let fcu = Fcu::new(1);
        let intern = |key| fcu.pool.intern_term(ThreadId::MAIN, &key);
        let signature = intern(TermKey::Function {
            params: &[],
            result: TermId::U8,
        });
        let pure = intern(TermKey::PureFunction(signature));
        let unsafe_fn = intern(TermKey::UnsafeFunction(signature));
        assert_ne!(
            error_order_key(&fcu, pure),
            error_order_key(&fcu, unsafe_fn)
        );
        let mut a = TermId::U8;
        let mut b = TermId::U32;
        for _ in 0..4096 {
            a = intern(TermKey::Pointer(a));
            b = intern(TermKey::Pointer(b));
        }
        assert_ne!(
            hash_term_canonical_u64x2(&fcu, a),
            hash_term_canonical_u64x2(&fcu, b)
        );

        let row = |errors: &[TermId]| {
            fcu.pool.intern_term(
                ThreadId::MAIN,
                &TermKey::ErrorResult {
                    errors,
                    result: TermId::U8,
                },
            )
        };
        assert_eq!(
            error_order_key(&fcu, row(&[pure, unsafe_fn])),
            error_order_key(&fcu, row(&[unsafe_fn, pure]))
        );
        assert_ne!(
            error_order_key(&fcu, row(&[a, pure])),
            error_order_key(&fcu, row(&[b, pure]))
        );
    }

    #[test]
    fn effect_row_canonical_hash_is_decl_renumbering_invariant_and_preserves_symbolic_order() {
        use crate::{
            ContractBoundary, DeclFlags, DeclKind, DeclMeta, FileId, ModuleId, OptDeclId,
            PackageId, StableDefHash128,
        };
        use semantic_pool::{EffectOpRef, Sort};

        fn build_fcu_with_order(names: [&str; 3]) -> (Fcu, [DeclId; 3], TermId) {
            let fcu = Fcu::new(1);
            let mut decls = [DeclId(0); 3];
            for (i, name) in names.iter().enumerate() {
                let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
                let d = fcu.decls.alloc_static_decl(DeclMeta {
                    pkg: PackageId(0),
                    kind: DeclKind::EffectOp,
                    boundary: ContractBoundary::Public,
                    file: FileId(0),
                    module: ModuleId(0),
                    flags: DeclFlags::IS_PUBLIC,
                    hir_item: 0,
                    name: sym,
                    parent: OptDeclId::NONE,
                    stable_hash: StableDefHash128::ZERO,
                });
                fcu.cold_meta.set_decl_path(d, format!("app.{name}"));
                decls[i] = d;
            }
            let t_decl = fcu.decls.alloc_static_decl(DeclMeta {
                pkg: PackageId(0),
                kind: DeclKind::TypeAlias,
                boundary: ContractBoundary::Public,
                file: FileId(0),
                module: ModuleId(0),
                flags: DeclFlags::IS_PUBLIC,
                hir_item: 0,
                name: fcu.pool.intern_sym(ThreadId::MAIN, "T"),
                parent: OptDeclId::NONE,
                stable_hash: StableDefHash128::ZERO,
            });
            fcu.cold_meta.set_decl_path(t_decl, "app.T".to_string());
            let rigid_t = fcu.pool.intern_term(
                ThreadId::MAIN,
                &TermKey::Rigid {
                    decl: t_decl,
                    sort: Sort::Type,
                },
            );
            (fcu, decls, rigid_t)
        }

        let (fcu1, [a1, b1, s1], t1) = build_fcu_with_order(["alpha", "beta", "state"]);
        let (fcu2, [b2, a2, s2], t2) = build_fcu_with_order(["beta", "alpha", "state"]);

        let comp1 = |ops: &[EffectOpRef<'_>], res: TermId| {
            fcu1.pool.intern_term(
                ThreadId::MAIN,
                &TermKey::Computation {
                    effects: ops,
                    result: res,
                },
            )
        };
        let comp2 = |ops: &[EffectOpRef<'_>], res: TermId| {
            fcu2.pool.intern_term(
                ThreadId::MAIN,
                &TermKey::Computation {
                    effects: ops,
                    result: res,
                },
            )
        };

        let ab1 = comp1(
            &[
                EffectOpRef {
                    decl: a1,
                    args: &[],
                },
                EffectOpRef {
                    decl: b1,
                    args: &[],
                },
            ],
            TermId::I32,
        );
        let ba2 = comp2(
            &[
                EffectOpRef {
                    decl: b2,
                    args: &[],
                },
                EffectOpRef {
                    decl: a2,
                    args: &[],
                },
            ],
            TermId::I32,
        );
        assert_eq!(error_order_key(&fcu1, ab1), error_order_key(&fcu2, ba2));

        let aba1 = comp1(
            &[
                EffectOpRef {
                    decl: a1,
                    args: &[],
                },
                EffectOpRef {
                    decl: b1,
                    args: &[],
                },
                EffectOpRef {
                    decl: a1,
                    args: &[],
                },
            ],
            TermId::I32,
        );
        let baa2 = comp2(
            &[
                EffectOpRef {
                    decl: b2,
                    args: &[],
                },
                EffectOpRef {
                    decl: a2,
                    args: &[],
                },
                EffectOpRef {
                    decl: a2,
                    args: &[],
                },
            ],
            TermId::I32,
        );
        assert_eq!(error_order_key(&fcu1, aba1), error_order_key(&fcu2, baa2));

        let aa1 = comp1(
            &[
                EffectOpRef {
                    decl: a1,
                    args: &[],
                },
                EffectOpRef {
                    decl: a1,
                    args: &[],
                },
            ],
            TermId::I32,
        );
        let single_a1 = comp1(
            &[EffectOpRef {
                decl: a1,
                args: &[],
            }],
            TermId::I32,
        );
        assert_ne!(
            error_order_key(&fcu1, aa1),
            error_order_key(&fcu1, single_a1)
        );

        let sym_lr1 = comp1(
            &[
                EffectOpRef {
                    decl: s1,
                    args: &[t1],
                },
                EffectOpRef {
                    decl: s1,
                    args: &[TermId::I32],
                },
            ],
            TermId::I32,
        );
        let sym_rl1 = comp1(
            &[
                EffectOpRef {
                    decl: s1,
                    args: &[TermId::I32],
                },
                EffectOpRef {
                    decl: s1,
                    args: &[t1],
                },
            ],
            TermId::I32,
        );
        let sym_lr2 = comp2(
            &[
                EffectOpRef {
                    decl: s2,
                    args: &[t2],
                },
                EffectOpRef {
                    decl: s2,
                    args: &[TermId::I32],
                },
            ],
            TermId::I32,
        );
        assert_ne!(
            error_order_key(&fcu1, sym_lr1),
            error_order_key(&fcu1, sym_rl1)
        );
        assert_eq!(
            error_order_key(&fcu1, sym_lr1),
            error_order_key(&fcu2, sym_lr2)
        );
    }
}
