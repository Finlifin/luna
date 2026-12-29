//! HIR arena – owns all arena-allocated HIR nodes.
//!
//! The [`HirArena`] is the backing store for every `&'hir` reference in the
//! HIR. It is owned by [`CompilerInstance`] and lives for the entire duration
//! of a compilation. All HIR nodes are allocated through the arena, and
//! references to them (`&'hir T`) are valid as long as the arena lives.
//!
//! Internally, the typed arenas store `T<'static>` and we transmute to/from
//! `T<'hir>`. This is sound because the arena guarantees that allocations
//! live as long as `&self`, and `'hir` is exactly that borrow lifetime.

use crate::pattern::TypePatternArg;
use std::mem;

use rustc_arena_modified::typed_arena::TypedArena;

use crate::body::{Body, BodyParam};
use crate::clause::{
    ClauseConstraint, ClauseParam, OutcomeCase, WhereUse, WhereUseBinding, WhereUseRename,
};
use crate::common::{Arg, FnParam, PathSegment, TyParam};
use crate::decl::LetDecl;
use crate::expr::{Block, ClosureEnvironmentBinding, ClosureParam, CondictionArm, Expr, FieldExpr};
use crate::item::{DeriveTarget, FieldDef, Item, UsePath, Variant};
use crate::pattern::{FieldPat, Pattern, PatternArm};

/// The HIR arena – owns the memory for all `&'hir` HIR nodes.
///
/// Created once per compilation, held by `CompilerInstance`. All HIR
/// construction goes through the `alloc_*` methods on this struct.
pub struct HirArena {
    identifiers: TypedArena<crate::common::Ident>,
    use_paths: TypedArena<UsePath<'static>>,
    exprs: TypedArena<Expr<'static>>,
    patterns: TypedArena<Pattern<'static>>,
    blocks: TypedArena<Block<'static>>,
    arms: TypedArena<PatternArm<'static>>,
    items: TypedArena<Item<'static>>,
    derive_targets: TypedArena<DeriveTarget<'static>>,
    field_defs: TypedArena<FieldDef<'static>>,
    variants: TypedArena<Variant<'static>>,
    clauses: TypedArena<ClauseConstraint<'static>>,
    outcome_cases: TypedArena<OutcomeCase<'static>>,
    where_uses: TypedArena<WhereUse<'static>>,
    where_use_renames: TypedArena<WhereUseRename>,
    where_use_bindings: TypedArena<WhereUseBinding>,
    params: TypedArena<BodyParam<'static>>,
    let_decls: TypedArena<LetDecl<'static>>,
    closure_params: TypedArena<ClosureParam<'static>>,
    closure_environment_bindings: TypedArena<ClosureEnvironmentBinding<'static>>,
    field_exprs: TypedArena<FieldExpr<'static>>,
    field_pats: TypedArena<FieldPat<'static>>,
    type_pattern_args: TypedArena<TypePatternArg<'static>>,
    clause_params: TypedArena<ClauseParam<'static>>,
    path_segments: TypedArena<PathSegment<'static>>,
    args: TypedArena<Arg<'static>>,
    ty_params: TypedArena<TyParam<'static>>,
    fn_params: TypedArena<FnParam<'static>>,
    cond_arms: TypedArena<CondictionArm<'static>>,
    bodies: TypedArena<Body<'static>>,
}

impl Default for HirArena {
    fn default() -> Self {
        Self::new()
    }
}

impl HirArena {
    pub fn alloc_ident_slice(&self, values: Vec<crate::common::Ident>) -> &[crate::common::Ident] {
        self.identifiers.alloc_from_iter_reg(values)
    }

    pub fn new() -> Self {
        HirArena {
            identifiers: TypedArena::new(),
            use_paths: TypedArena::new(),
            exprs: TypedArena::new(),
            patterns: TypedArena::new(),
            blocks: TypedArena::new(),
            arms: TypedArena::new(),
            items: TypedArena::new(),
            derive_targets: TypedArena::new(),
            field_defs: TypedArena::new(),
            variants: TypedArena::new(),
            clauses: TypedArena::new(),
            outcome_cases: TypedArena::new(),
            where_uses: TypedArena::new(),
            where_use_renames: TypedArena::new(),
            where_use_bindings: TypedArena::new(),
            params: TypedArena::new(),
            let_decls: TypedArena::new(),
            closure_params: TypedArena::new(),
            closure_environment_bindings: TypedArena::new(),
            field_exprs: TypedArena::new(),
            field_pats: TypedArena::new(),
            type_pattern_args: TypedArena::new(),
            clause_params: TypedArena::new(),
            path_segments: TypedArena::new(),
            args: TypedArena::new(),
            ty_params: TypedArena::new(),
            fn_params: TypedArena::new(),
            cond_arms: TypedArena::new(),
            bodies: TypedArena::new(),
        }
    }
}

// ── Safety note ──────────────────────────────────────────────────────────────
//
// The transmute between `T<'hir>` and `T<'static>` is sound because:
//
// 1. The arena owns the memory and guarantees it lives as long as `&self`.
// 2. `'hir` is the borrow lifetime of `&'hir self`, so any `&'hir T` we
//    hand out is guaranteed to live at least as long as the arena.
// 3. We never allow `T<'static>` references to escape with the wrong
//    lifetime — every alloc method takes `T<'hir>` and returns `&'hir T<'hir>`.

macro_rules! impl_arena_alloc {
    ($alloc:ident, $alloc_slice:ident, $field:ident, $T:ident) => {
        /// Allocate a single node.
        pub fn $alloc<'hir>(&'hir self, val: $T<'hir>) -> &'hir $T<'hir> {
            // SAFETY: see module-level safety note.
            unsafe {
                let val = mem::transmute::<$T<'hir>, $T<'static>>(val);
                let r = self.$field.alloc(val);
                mem::transmute::<&$T<'static>, &'hir $T<'hir>>(r)
            }
        }

        /// Allocate a contiguous slice of nodes.
        pub fn $alloc_slice<'hir>(
            &'hir self,
            vals: impl IntoIterator<Item = $T<'hir>>,
        ) -> &'hir [$T<'hir>] {
            // SAFETY: see module-level safety note.
            unsafe {
                let vals: Vec<$T<'static>> = vals
                    .into_iter()
                    .map(|v| mem::transmute::<$T<'hir>, $T<'static>>(v))
                    .collect();
                let r = self.$field.alloc_from_iter_reg(vals);
                mem::transmute::<&[$T<'static>], &'hir [$T<'hir>]>(r)
            }
        }
    };
}

impl HirArena {
    impl_arena_alloc!(alloc_use_path, alloc_use_path_slice, use_paths, UsePath);

    impl_arena_alloc!(alloc_expr, alloc_expr_slice, exprs, Expr);

    impl_arena_alloc!(
        alloc_closure_environment_binding,
        alloc_closure_environment_binding_slice,
        closure_environment_bindings,
        ClosureEnvironmentBinding
    );

    impl_arena_alloc!(alloc_pattern, alloc_pattern_slice, patterns, Pattern);

    impl_arena_alloc!(alloc_block, alloc_block_slice, blocks, Block);

    impl_arena_alloc!(alloc_arm, alloc_arm_slice, arms, PatternArm);

    impl_arena_alloc!(alloc_item, alloc_item_slice, items, Item);

    impl_arena_alloc!(
        alloc_derive_target,
        alloc_derive_target_slice,
        derive_targets,
        DeriveTarget
    );

    impl_arena_alloc!(alloc_field_def, alloc_field_def_slice, field_defs, FieldDef);

    impl_arena_alloc!(alloc_variant, alloc_variant_slice, variants, Variant);

    impl_arena_alloc!(alloc_clause, alloc_clause_slice, clauses, ClauseConstraint);

    impl_arena_alloc!(
        alloc_outcome_case,
        alloc_outcome_case_slice,
        outcome_cases,
        OutcomeCase
    );

    impl_arena_alloc!(alloc_where_use, alloc_where_use_slice, where_uses, WhereUse);

    pub fn alloc_where_use_rename_slice(
        &self,
        vals: impl IntoIterator<Item = WhereUseRename>,
    ) -> &[WhereUseRename] {
        self.where_use_renames.alloc_from_iter_reg(vals)
    }

    pub fn alloc_where_use_binding_slice(
        &self,
        vals: impl IntoIterator<Item = WhereUseBinding>,
    ) -> &[WhereUseBinding] {
        self.where_use_bindings.alloc_from_iter_reg(vals)
    }

    impl_arena_alloc!(alloc_param, alloc_param_slice, params, BodyParam);

    impl_arena_alloc!(alloc_let_decl, alloc_let_decl_slice, let_decls, LetDecl);

    impl_arena_alloc!(
        alloc_closure_param,
        alloc_closure_param_slice,
        closure_params,
        ClosureParam
    );

    impl_arena_alloc!(
        alloc_field_expr,
        alloc_field_expr_slice,
        field_exprs,
        FieldExpr
    );

    impl_arena_alloc!(
        alloc_type_pattern_arg,
        alloc_type_pattern_arg_slice,
        type_pattern_args,
        TypePatternArg
    );

    impl_arena_alloc!(alloc_field_pat, alloc_field_pat_slice, field_pats, FieldPat);

    impl_arena_alloc!(
        alloc_clause_param,
        alloc_clause_param_slice,
        clause_params,
        ClauseParam
    );

    impl_arena_alloc!(
        alloc_path_segment,
        alloc_path_segment_slice,
        path_segments,
        PathSegment
    );

    impl_arena_alloc!(alloc_arg, alloc_arg_slice, args, Arg);

    impl_arena_alloc!(alloc_ty_param, alloc_ty_param_slice, ty_params, TyParam);

    impl_arena_alloc!(alloc_fn_param, alloc_fn_param_slice, fn_params, FnParam);

    impl_arena_alloc!(
        alloc_cond_arm,
        alloc_cond_arm_slice,
        cond_arms,
        CondictionArm
    );

    impl_arena_alloc!(alloc_body, alloc_body_slice, bodies, Body);
}
