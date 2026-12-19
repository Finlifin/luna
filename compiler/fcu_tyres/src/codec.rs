//! Canonical `ExtraSlice` encodings for `ImplHeaderData`, `TraitHeaderData`, and `DeclSigData`
//! shared between `fcu_tyres` and `fcu_elab`.
//!
//! All layouts are compact, deterministic, little-endian `[u32]` sequences stored directly in
//! `SemanticPool`'s lock-free `extra` pool with zero heap indirection per item.

use fcu::{DeclId, ImplPhase, OptSymId, Sort, SymId, TermId, ThreadId};
use semantic_pool::{ExtraSlice, SemanticPool};
use smallvec::SmallVec;

// ── Parameter Declarations (`type_params` ExtraSlice) ───────────────────────

/// One generic / clause parameter declaration (`sort`, `domain` type, optional default term, and
/// optional parameter name for named clause argument routing).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ParamDecl {
    pub sort: Sort,
    pub domain: TermId,
    /// Optional default term evaluated at declaration site (`TermId::ANY_TYPE` = none).
    pub default_val: TermId,
    /// Optional parameter name for named clause arguments (e.g. `.A`, `.allocator`).
    pub name: OptSymId,
}

impl ParamDecl {
    #[inline]
    pub const fn ty() -> Self {
        Self {
            sort: Sort::Type,
            domain: TermId::TYPE,
            default_val: TermId::ANY_TYPE,
            name: OptSymId::NONE,
        }
    }

    #[inline]
    pub const fn comptime_val(domain: TermId) -> Self {
        Self {
            sort: Sort::ComptimeValue,
            domain,
            default_val: TermId::ANY_TYPE,
            name: OptSymId::NONE,
        }
    }

    #[inline]
    pub const fn runtime_quote(domain: TermId) -> Self {
        Self {
            sort: Sort::Runtime,
            domain,
            default_val: TermId::ANY_TYPE,
            name: OptSymId::NONE,
        }
    }
}

/// Encode `params` into `SemanticPool`'s `extra` pool (4 `u32` words per parameter).
pub fn encode_param_decls(pool: &SemanticPool, tid: ThreadId, params: &[ParamDecl]) -> ExtraSlice {
    if params.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let mut words: SmallVec<[u32; 16]> = SmallVec::with_capacity(params.len() * 4);
    for p in params {
        words.push(p.sort.as_u32());
        words.push(p.domain.0);
        words.push(p.default_val.0);
        words.push(p.name.0);
    }
    pool.alloc_extra(tid, &words)
}

/// Decode `type_params` from an `ExtraSlice` produced by [`encode_param_decls`].
pub fn decode_param_decls(pool: &SemanticPool, slice: ExtraSlice) -> SmallVec<[ParamDecl; 4]> {
    let words = pool.extra_slice(slice);
    let count = words.len() / 4;
    let mut out = SmallVec::with_capacity(count);
    for i in 0..count {
        let sort = Sort::from_u8(words[i * 4] as u8).unwrap_or(Sort::Type);
        let domain = TermId(words[i * 4 + 1]);
        let default_val = TermId(words[i * 4 + 2]);
        let name = OptSymId(words[i * 4 + 3]);
        out.push(ParamDecl {
            sort,
            domain,
            default_val,
            name,
        });
    }
    out
}

// ── Impl & Trait Clauses TLV (`clauses` / `super_capabilities` ExtraSlice) ──

/// TLV tags for `ImplHeaderData::clauses`, `TraitHeaderData::super_capabilities`,
/// and `DeclSigData::capabilities` / `requirements`.
pub mod clause_tag {
    /// `[1, term_id]` — one positional trait argument of the impl's trait application.
    pub const TRAIT_ARG: u32 = 1;

    /// `[2, subject_term_id, trait_decl_id, arg_count, arg_0, ...]` — `requires subject :- Trait<args>`.
    pub const TRAIT_BOUND: u32 = 2;

    /// `[3, left_term_id, right_term_id]` — `requires left == right`.
    pub const TYPE_EQ: u32 = 3;

    /// `[4, left_term_id, right_term_id]` — `requires left != right`.
    pub const TYPE_NEQ: u32 = 4;

    /// `[5, sub_term_id, sup_term_id]` — `requires sub <: sup`.
    pub const SUBTYPE: u32 = 5;

    /// `[6, subject_term_id, trait_decl_id, arg_count, arg_0, ...]` — `requires not (subject :- Trait<args>)`.
    pub const NOT_TRAIT_BOUND: u32 = 6;

    /// `[7, expr_term_id, expected_bool]` — `requires <comptime_bool_expr>` (`expected_bool` 1 or 0).
    pub const COMPTIME_PRED: u32 = 7;

    /// `[8, pred_sym_id, subject_term_id, expected_bool]` — `requires [not] Type.predicates.<pred>(subject)`.
    pub const TYPE_PRED: u32 = 8;
}

/// Decoded clause entry from `ImplHeaderData::clauses` or `TraitHeaderData::super_capabilities`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ClauseItem {
    /// Positional trait argument on the implemented trait (e.g., `impl Add<Rhs> for Self`).
    TraitArg(TermId),
    /// Capability requirement `requires subject :- Trait<args>`.
    TraitBound {
        subject: TermId,
        trait_id: DeclId,
        trait_args: SmallVec<[TermId; 2]>,
    },
    /// Negated capability requirement `requires not (subject :- Trait<args>)`.
    NotTraitBound {
        subject: TermId,
        trait_id: DeclId,
        trait_args: SmallVec<[TermId; 2]>,
    },
    /// Type equality requirement `requires left == right`.
    TypeEq { left: TermId, right: TermId },
    /// Type disequality requirement `requires left != right`.
    TypeNeq { left: TermId, right: TermId },
    /// Subtype requirement `requires sub <: sup`.
    Subtype { sub: TermId, sup: TermId },
    /// Comptime boolean predicate requirement `requires expr` (`expected = true`) or `requires not expr` (`expected = false`).
    ComptimePred { expr: TermId, expected: bool },
    /// Builtin `Type.predicates.<pred>(subject)` requirement (`expected = true` or `false` for `not`).
    TypePred {
        pred: SymId,
        subject: TermId,
        expected: bool,
    },
}

/// Structured decoded view of `ImplHeaderData::clauses`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecodedImplClauses {
    pub trait_args: SmallVec<[TermId; 4]>,
    pub requirements: SmallVec<[ClauseItem; 4]>,
}

/// Encode a slice of [`ClauseItem`]s into an `ExtraSlice`.
pub fn encode_clauses(pool: &SemanticPool, tid: ThreadId, items: &[ClauseItem]) -> ExtraSlice {
    if items.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let mut words: SmallVec<[u32; 24]> = SmallVec::new();
    for item in items {
        match item {
            ClauseItem::TraitArg(t) => {
                words.push(clause_tag::TRAIT_ARG);
                words.push(t.0);
            }
            ClauseItem::TraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                words.push(clause_tag::TRAIT_BOUND);
                words.push(subject.0);
                words.push(trait_id.0);
                words.push(trait_args.len() as u32);
                for a in trait_args {
                    words.push(a.0);
                }
            }
            ClauseItem::TypeEq { left, right } => {
                words.push(clause_tag::TYPE_EQ);
                words.push(left.0);
                words.push(right.0);
            }
            ClauseItem::TypeNeq { left, right } => {
                words.push(clause_tag::TYPE_NEQ);
                words.push(left.0);
                words.push(right.0);
            }
            ClauseItem::Subtype { sub, sup } => {
                words.push(clause_tag::SUBTYPE);
                words.push(sub.0);
                words.push(sup.0);
            }
            ClauseItem::NotTraitBound {
                subject,
                trait_id,
                trait_args,
            } => {
                words.push(clause_tag::NOT_TRAIT_BOUND);
                words.push(subject.0);
                words.push(trait_id.0);
                words.push(trait_args.len() as u32);
                for a in trait_args {
                    words.push(a.0);
                }
            }
            ClauseItem::ComptimePred { expr, expected } => {
                words.push(clause_tag::COMPTIME_PRED);
                words.push(expr.0);
                words.push(u32::from(*expected));
            }
            ClauseItem::TypePred {
                pred,
                subject,
                expected,
            } => {
                words.push(clause_tag::TYPE_PRED);
                words.push(pred.0);
                words.push(subject.0);
                words.push(u32::from(*expected));
            }
        }
    }
    pool.alloc_extra(tid, &words)
}

/// Decode a TLV `ExtraSlice` of [`ClauseItem`]s.
pub fn decode_clauses(pool: &SemanticPool, slice: ExtraSlice) -> SmallVec<[ClauseItem; 4]> {
    let words = pool.extra_slice(slice);
    let mut out = SmallVec::new();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            clause_tag::TRAIT_ARG if i + 1 < words.len() => {
                out.push(ClauseItem::TraitArg(TermId(words[i + 1])));
                i += 2;
            }
            clause_tag::TRAIT_BOUND if i + 3 < words.len() => {
                let subject = TermId(words[i + 1]);
                let trait_id = DeclId(words[i + 2]);
                let arg_len = words[i + 3] as usize;
                if i + 4 + arg_len > words.len() {
                    break;
                }
                let mut trait_args = SmallVec::with_capacity(arg_len);
                for k in 0..arg_len {
                    trait_args.push(TermId(words[i + 4 + k]));
                }
                out.push(ClauseItem::TraitBound {
                    subject,
                    trait_id,
                    trait_args,
                });
                i += 4 + arg_len;
            }
            clause_tag::TYPE_EQ if i + 2 < words.len() => {
                out.push(ClauseItem::TypeEq {
                    left: TermId(words[i + 1]),
                    right: TermId(words[i + 2]),
                });
                i += 3;
            }
            clause_tag::TYPE_NEQ if i + 2 < words.len() => {
                out.push(ClauseItem::TypeNeq {
                    left: TermId(words[i + 1]),
                    right: TermId(words[i + 2]),
                });
                i += 3;
            }
            clause_tag::SUBTYPE if i + 2 < words.len() => {
                out.push(ClauseItem::Subtype {
                    sub: TermId(words[i + 1]),
                    sup: TermId(words[i + 2]),
                });
                i += 3;
            }
            clause_tag::NOT_TRAIT_BOUND if i + 3 < words.len() => {
                let subject = TermId(words[i + 1]);
                let trait_id = DeclId(words[i + 2]);
                let arg_len = words[i + 3] as usize;
                if i + 4 + arg_len > words.len() {
                    break;
                }
                let mut trait_args = SmallVec::with_capacity(arg_len);
                for k in 0..arg_len {
                    trait_args.push(TermId(words[i + 4 + k]));
                }
                out.push(ClauseItem::NotTraitBound {
                    subject,
                    trait_id,
                    trait_args,
                });
                i += 4 + arg_len;
            }
            clause_tag::COMPTIME_PRED if i + 2 < words.len() => {
                out.push(ClauseItem::ComptimePred {
                    expr: TermId(words[i + 1]),
                    expected: words[i + 2] != 0,
                });
                i += 3;
            }
            clause_tag::TYPE_PRED if i + 3 < words.len() => {
                out.push(ClauseItem::TypePred {
                    pred: SymId(words[i + 1]),
                    subject: TermId(words[i + 2]),
                    expected: words[i + 3] != 0,
                });
                i += 4;
            }
            _ => break,
        }
    }
    out
}

/// Split decoded `ImplHeaderData::clauses` into trait arguments and `requires` clauses.
pub fn decode_impl_clauses(pool: &SemanticPool, slice: ExtraSlice) -> DecodedImplClauses {
    let mut decoded = DecodedImplClauses::default();
    for item in decode_clauses(pool, slice) {
        match item {
            ClauseItem::TraitArg(t) => decoded.trait_args.push(t),
            other => decoded.requirements.push(other),
        }
    }
    decoded
}

// ── Simple DeclId & ImplPhase Slices ────────────────────────────────────────

/// Encode a slice of `DeclId`s into an `ExtraSlice`.
pub fn encode_decl_slice(pool: &SemanticPool, tid: ThreadId, decls: &[DeclId]) -> ExtraSlice {
    if decls.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let words: SmallVec<[u32; 8]> = decls.iter().map(|d| d.0).collect();
    pool.alloc_extra(tid, &words)
}

/// Decode a slice of `DeclId`s from an `ExtraSlice`.
pub fn decode_decl_slice(pool: &SemanticPool, slice: ExtraSlice) -> SmallVec<[DeclId; 8]> {
    pool.extra_slice(slice).iter().map(|&w| DeclId(w)).collect()
}

/// Encode a slice of `ImplPhase`s into an `ExtraSlice`.
pub fn encode_phase_slice(pool: &SemanticPool, tid: ThreadId, phases: &[ImplPhase]) -> ExtraSlice {
    if phases.is_empty() {
        return ExtraSlice::EMPTY;
    }
    let words: SmallVec<[u32; 8]> = phases.iter().map(|&p| p as u32).collect();
    pool.alloc_extra(tid, &words)
}

/// Decode a slice of `ImplPhase`s from an `ExtraSlice`.
pub fn decode_phase_slice(pool: &SemanticPool, slice: ExtraSlice) -> SmallVec<[ImplPhase; 8]> {
    pool.extra_slice(slice)
        .iter()
        .map(|&w| match w {
            0 => ImplPhase::Runtime,
            1 => ImplPhase::Comptime,
            _ => ImplPhase::Both,
        })
        .collect()
}
