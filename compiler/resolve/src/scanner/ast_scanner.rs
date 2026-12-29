//! AST scanner – walks a single file's AST to populate scopes and collect
//! unresolved import directives.
//!
//! Migrated and refactored from `luna/src/scan/ast_scanner.rs`.

use ast::{Ast, NodeIndex, NodeKind};
use rustc_span::SourceMap;
use symbol::{PathAnchor, Symbol};

use crate::binding::{Binding, BindingKind, Visibility};
use crate::error::{ResolveError, ResolveResult};
use crate::ids::{AstNodeRef, DefId, DefIdGen, ScopeId, ScopeIdGen};
use crate::impl_directive::{ImplDirective, ImplKind};
use crate::import::{ImportDirective, ImportKind};
use crate::scope::{Scope, ScopeKind, ScopeTree};

/// A `[pub|private] mod <name>;` visibility declaration targeting an auto-discovered
/// file or directory module in `parent_scope`.
#[derive(Debug, Clone)]
pub struct ModDeclDirective {
    pub parent_scope: ScopeId,
    pub name: Symbol,
    pub vis: Visibility,
    pub span: rustc_span::Span,
}

/// Context carried through an AST scan of one file.
pub struct AstScanner<'a> {
    /// The AST being scanned.
    pub ast: &'a Ast,
    /// Source map for extracting source text from spans.
    pub source_map: &'a SourceMap,
    /// The VFS file id for this file.
    pub file_id: vfs::FileId,
    /// Scope tree (mutable, shared across the entire compilation).
    pub scope_tree: &'a mut ScopeTree,
    /// DefId generator.
    pub def_gen: &'a mut DefIdGen,
    /// ScopeId generator.
    pub scope_gen: &'a mut ScopeIdGen,
    /// Collected import directives.
    pub imports: &'a mut Vec<ImportDirective>,
    /// Collected impl directives.
    pub impls: &'a mut Vec<ImplDirective>,
    /// Collected `[pub|private] mod <name>;` visibility directives for file/directory modules.
    pub mod_decls: &'a mut Vec<ModDeclDirective>,
    /// Mapping from DefId → name (for debug / dump).
    pub def_names: &'a mut Vec<(DefId, Symbol)>,
}

impl<'a> AstScanner<'a> {
    /// Scan the top-level items of a file AST into `parent_scope`.
    pub fn scan_file_items(&mut self, parent_scope: ScopeId) -> ResolveResult<()> {
        let file_scope_items_index = self.ast.get_children(self.ast.root)[0];
        let items = self
            .ast
            .get_multi_child_slice(file_scope_items_index)
            .ok_or_else(|| ResolveError::InternalError("Invalid items slice".into()))?;

        self.scan_items(parent_scope, items)
    }

    /// Scan a list of AST item nodes.
    fn scan_items(&mut self, parent_scope: ScopeId, items: &[NodeIndex]) -> ResolveResult<()> {
        self.scan_items_with_default_visibility(parent_scope, items, Visibility::Package)
    }

    /// Scan a list of AST item nodes using `default_vis` when an item carries no
    /// explicit `pub`/`private` modifier (e.g., operations inside an `effect enum`
    /// inherit the enclosing effect group's visibility).
    fn scan_items_with_default_visibility(
        &mut self,
        parent_scope: ScopeId,
        items: &[NodeIndex],
        default_vis: Visibility,
    ) -> ResolveResult<()> {
        for &item in items {
            // Strip a leading `pub`/`private` wrapper if present and determine visibility.
            let (inner, vis) = self.strip_pub_wrapper_with_default(item, default_vis);
            let item_kind = self
                .ast
                .get_node_kind(inner)
                .ok_or_else(|| ResolveError::InternalError("Invalid node index".into()))?;

            match item_kind {
                NodeKind::ModuleDef => {
                    self.scan_module_def(parent_scope, inner, vis)?;
                }
                NodeKind::ModStatement => {
                    let name_node = self.ast.get_children(inner)[0];
                    let name = self.extract_name(name_node)?;
                    let span = self.ast.get_span(inner).unwrap_or(rustc_span::DUMMY_SP);
                    self.mod_decls.push(ModDeclDirective {
                        parent_scope,
                        name,
                        vis,
                        span,
                    });
                }
                NodeKind::TraitDef => {
                    self.scan_adt_def(parent_scope, inner, ScopeKind::TraitBody, vis)?;
                }
                NodeKind::StructDef => {
                    self.scan_adt_def(parent_scope, inner, ScopeKind::AdtBody, vis)?;
                }
                NodeKind::EnumDef | NodeKind::EffectEnumDef => {
                    self.scan_adt_def(parent_scope, inner, ScopeKind::AdtBody, vis)?;
                }
                NodeKind::UnionDef => {
                    self.scan_adt_def(parent_scope, inner, ScopeKind::AdtBody, vis)?;
                }
                NodeKind::TypealiasDef | NodeKind::NewtypeDef => {
                    self.scan_named_type(parent_scope, inner, vis)?
                }
                NodeKind::WhereTemplateDef => {
                    self.scan_where_template_def(parent_scope, inner, vis)?
                }
                NodeKind::ConstDef
                | NodeKind::ConstDecl
                | NodeKind::StaticDef
                | NodeKind::StaticVarDef => {
                    let name = self.extract_name(self.ast.get_children(inner)[0])?;
                    let def_id = self.def_gen.next();
                    self.define_in_scope(
                        name,
                        BindingKind::Definition(def_id, parent_scope),
                        Some(inner),
                        parent_scope,
                        vis,
                    )?;
                    self.def_names.push((def_id, name));
                }
                NodeKind::TestDef
                | NodeKind::TestTemplateDef
                | NodeKind::TestTemplateInstance
                | NodeKind::FunctionTemplateInstance
                | NodeKind::FunctionTemplateInstanceWithParams
                | NodeKind::Function
                | NodeKind::CaseDef
                | NodeKind::DeriverDef
                | NodeKind::AssocDecl
                | NodeKind::NormalFormHeadDef
                | NodeKind::AlgebraicEffect => {
                    self.scan_function_def(parent_scope, inner, vis)?;
                }
                NodeKind::ImplDef => {
                    self.scan_impl_def(parent_scope, inner, ImplKind::Inherent, None, vis)?;
                }
                NodeKind::NamedImplDef => {
                    let name = self.extract_named_impl_symbol(inner)?;
                    self.scan_impl_def(parent_scope, inner, ImplKind::Inherent, Some(name), vis)?;
                }
                NodeKind::ImplTraitDef | NodeKind::NegImplTraitDef => {
                    self.scan_impl_def(parent_scope, inner, ImplKind::TraitImpl, None, vis)?;
                }
                NodeKind::NamedImplTraitDef => {
                    let name = self.extract_named_impl_symbol(inner)?;
                    self.scan_impl_def(parent_scope, inner, ImplKind::TraitImpl, Some(name), vis)?;
                }
                NodeKind::DeriveDef => {
                    self.scan_impl_def(parent_scope, inner, ImplKind::Derivation, None, vis)?;
                }
                NodeKind::NamedDeriveDef => {
                    let name = self.extract_named_impl_symbol(inner)?;
                    self.scan_impl_def(parent_scope, inner, ImplKind::Derivation, Some(name), vis)?;
                }
                NodeKind::UseStatement => {
                    self.collect_import(parent_scope, inner, vis)?;
                }
                _ => {
                    // Other node kinds are ignored during the scan pass.
                }
            }
        }
        Ok(())
    }

    fn strip_pub_wrapper(&self, item: NodeIndex) -> (NodeIndex, Visibility) {
        self.strip_pub_wrapper_with_default(item, Visibility::Package)
    }

    /// Attributes/modifiers preserve declaration identity. Semantic processing
    /// remains in lowering; scanning only exposes the wrapped declaration.
    fn strip_pub_wrapper_with_default(
        &self,
        mut item: NodeIndex,
        default_vis: Visibility,
    ) -> (NodeIndex, Visibility) {
        let mut visibility = default_vis;
        loop {
            match self.ast.get_node_kind(item) {
                Some(NodeKind::FunctionTemplateDef) => {
                    item = self.ast.get_children(item)[0];
                }
                Some(NodeKind::Pub) => {
                    visibility = Visibility::Public;
                    item = self.ast.get_children(item)[0];
                }
                Some(NodeKind::Private) => {
                    visibility = Visibility::Private;
                    item = self.ast.get_children(item)[0];
                }
                Some(NodeKind::Attribute | NodeKind::AttributeSetTrue) => {
                    item = self.ast.get_children(item)[1]
                }
                _ => return (item, visibility),
            }
        }
    }

    fn scan_module_def(
        &mut self,
        parent_scope: ScopeId,
        item: NodeIndex,
        vis: Visibility,
    ) -> ResolveResult<()> {
        let name = self.extract_name(self.ast.get_children(item)[0])?;
        let def_id = self.def_gen.next();
        let scope_id = self.scope_gen.next();

        // Create module scope
        let scope = Scope::new(
            scope_id,
            ScopeKind::Module,
            Some(parent_scope),
            Some(name),
            def_id,
            false, // unordered
        );
        self.scope_tree.add_scope(scope);
        self.scope_tree.add_child(parent_scope, scope_id);

        // Register the module name in the parent scope
        self.define_in_scope(
            name,
            BindingKind::Definition(def_id, parent_scope),
            Some(item),
            parent_scope,
            vis,
        )?;
        self.def_names.push((def_id, name));

        // ModuleDef has two children: name and body.
        let block_index = self.ast.get_children(item)[1];
        let block_items_index = self.ast.get_children(block_index)[0];
        if let Some(block_items) = self.ast.get_multi_child_slice(block_items_index) {
            self.scan_items(scope_id, block_items)?;
        }

        Ok(())
    }

    fn trait_parent_paths(
        &self,
        node: NodeIndex,
        depth: usize,
    ) -> Option<Vec<Vec<(Symbol, rustc_span::Span)>>> {
        if node == 0 {
            return Some(Vec::new());
        }
        if depth >= 64 {
            return None;
        }
        let children = self.ast.get_children(node);
        match self.ast.get_node_kind(node)? {
            NodeKind::Add => {
                let mut paths = self.trait_parent_paths(children[0], depth + 1)?;
                paths.extend(self.trait_parent_paths(children[1], depth + 1)?);
                Some(paths)
            }
            _ => Some(vec![self.trait_parent_path(node, depth + 1)?]),
        }
    }

    fn trait_parent_path(
        &self,
        node: NodeIndex,
        depth: usize,
    ) -> Option<Vec<(Symbol, rustc_span::Span)>> {
        if depth >= 64 {
            return None;
        }
        let (_, span, children) = self.ast.get_node(node)?;
        match self.ast.get_node_kind(node)? {
            NodeKind::Id => Some(vec![(self.extract_name(node).ok()?, span)]),
            NodeKind::NormalFormHeadApplication => self.trait_parent_path(children[0], depth + 1),
            NodeKind::Projection => {
                let mut path = self.trait_parent_path(children[0], depth + 1)?;
                if self.ast.get_node_kind(children[1]) != Some(NodeKind::Id) {
                    return None;
                }
                path.push((self.extract_name(children[1]).ok()?, span));
                Some(path)
            }
            _ => None,
        }
    }

    fn scan_adt_def(
        &mut self,
        parent_scope: ScopeId,
        item: NodeIndex,
        scope_kind: ScopeKind,
        vis: Visibility,
    ) -> ResolveResult<()> {
        let name = self.extract_name(self.ast.get_children(item)[0])?;
        let def_id = self.def_gen.next();
        let scope_id = self.scope_gen.next();

        let mut scope = Scope::new(
            scope_id,
            scope_kind,
            Some(parent_scope),
            Some(name),
            def_id,
            false,
        );
        if scope_kind == ScopeKind::TraitBody {
            scope.trait_parent_paths = self.trait_parent_paths(self.ast.get_children(item)[1], 0);
        }
        self.scope_tree.add_scope(scope);
        self.scope_tree.add_child(parent_scope, scope_id);

        self.define_in_scope(
            name,
            BindingKind::Definition(def_id, parent_scope),
            Some(item),
            parent_scope,
            vis,
        )?;
        self.def_names.push((def_id, name));

        // Scan clauses
        let clause_index = if scope_kind == ScopeKind::TraitBody {
            2
        } else {
            1
        };
        self.scan_clauses(scope_id, def_id, item, clause_index)?;

        // Scan body items (child[2] = body block, child[0] = items list)
        let body_index = self.ast.get_children(item)[clause_index + 1];
        let body_items_index = self.ast.get_children(body_index)[0];
        if let Some(body_items) = self.ast.get_multi_child_slice(body_items_index) {
            let member_default_vis =
                if self.ast.get_node_kind(item) == Some(NodeKind::EffectEnumDef) {
                    vis
                } else {
                    Visibility::Package
                };
            self.scan_items_with_default_visibility(scope_id, body_items, member_default_vis)?;
        }

        Ok(())
    }

    fn scan_named_type(
        &mut self,
        parent: ScopeId,
        item: NodeIndex,
        vis: Visibility,
    ) -> ResolveResult<()> {
        let name = self.extract_name(self.ast.get_children(item)[0])?;
        let definition = self.def_gen.next();
        let scope = self.scope_gen.next();
        self.scope_tree.add_scope(Scope::new(
            scope,
            if self.ast.get_node_kind(item) == Some(NodeKind::NewtypeDef) {
                ScopeKind::Newtype
            } else {
                ScopeKind::TypeAlias
            },
            Some(parent),
            None,
            definition,
            true,
        ));
        self.scope_tree.add_child(parent, scope);
        self.define_in_scope(
            name,
            BindingKind::Definition(definition, parent),
            Some(item),
            parent,
            vis,
        )?;
        self.def_names.push((definition, name));
        self.scan_clauses(scope, definition, item, 1)
    }

    fn scan_where_template_def(
        &mut self,
        parent: ScopeId,
        item: NodeIndex,
        vis: Visibility,
    ) -> ResolveResult<()> {
        let name = self.extract_name(self.ast.get_children(item)[0])?;
        let definition = self.def_gen.next();
        let scope = self.scope_gen.next();
        self.scope_tree.add_scope(Scope::new(
            scope,
            ScopeKind::WhereTemplate,
            Some(parent),
            Some(name),
            definition,
            true,
        ));
        self.scope_tree.add_child(parent, scope);
        self.define_in_scope(
            name,
            BindingKind::Definition(definition, parent),
            Some(item),
            parent,
            vis,
        )?;
        self.def_names.push((definition, name));
        self.scan_clauses(scope, definition, item, 1)
    }

    fn scan_function_def(
        &mut self,
        parent_scope: ScopeId,
        item: NodeIndex,
        vis: Visibility,
    ) -> ResolveResult<()> {
        let name = if matches!(
            self.ast.get_node_kind(item),
            Some(NodeKind::TestDef | NodeKind::TestTemplateInstance)
        ) {
            crate::test_definition_name(
                self.file_id,
                item,
                if self.ast.get_children(item)[0] == 0 {
                    None
                } else {
                    Some(self.extract_name(self.ast.get_children(item)[0])?)
                },
            )
        } else {
            self.extract_name(self.ast.get_children(item)[0])?
        };
        let def_id = self.def_gen.next();
        let scope_id = self.scope_gen.next();

        // Function body scope (ordered – names must be declared before use)
        let mut scope = Scope::new(
            scope_id,
            ScopeKind::FnBody,
            Some(parent_scope),
            None, // anonymous body scope
            def_id,
            true, // ordered
        );
        let mut has_case_param = false;
        if matches!(
            self.ast.get_node_kind(item),
            Some(NodeKind::Function | NodeKind::CaseDef | NodeKind::DeriverDef)
        ) {
            let entries = self.ast.get_children(item)[1];
            let mut parameters = Vec::new();
            let mut known = true;
            let mut body_contexts = Vec::new();
            for &entry in self.ast.get_multi_child_slice(entries).unwrap_or(&[]) {
                let source_entry = entry;
                let mut staged = false;
                let mut quoted = false;
                let mut lambda = false;
                let mut entry = entry;
                loop {
                    match self.ast.get_node_kind(entry) {
                        Some(NodeKind::Attribute | NodeKind::AttributeSetTrue) => {
                            entry = self.ast.get_children(entry)[1]
                        }
                        Some(NodeKind::ComptimeParam) => {
                            staged = true;
                            entry = self.ast.get_children(entry)[0];
                        }
                        Some(NodeKind::QuoteParam) => {
                            quoted = true;
                            entry = self.ast.get_children(entry)[0];
                        }
                        Some(NodeKind::LambdaParam) => {
                            lambda = true;
                            entry = self.ast.get_children(entry)[0];
                        }
                        Some(
                            NodeKind::ImplicitParam | NodeKind::ErrorParam | NodeKind::CatchParam,
                        ) => entry = self.ast.get_children(entry)[0],
                        _ => break,
                    }
                }
                let name = match self.ast.get_node_kind(entry) {
                    Some(
                        NodeKind::TypeBoundParam | NodeKind::OptionalParam | NodeKind::VarargParam,
                    ) => self.ast.get_children(entry)[0],
                    Some(NodeKind::Id) => entry,
                    Some(NodeKind::CaseParam) => {
                        has_case_param = true;
                        known = false;
                        continue;
                    }
                    _ => {
                        known = false;
                        continue;
                    }
                };
                if quoted
                    && lambda
                    && self.ast.get_node_kind(entry) == Some(NodeKind::TypeBoundParam)
                {
                    let ty = self.ast.get_children(entry)[1];
                    if self.ast.get_node_kind(ty) == Some(NodeKind::ContextualExprType) {
                        let mut ports = Vec::new();
                        for &port in self
                            .ast
                            .get_multi_child_slice(self.ast.get_children(ty)[1])
                            .unwrap_or(&[])
                        {
                            let name = self.ast.get_children(port)[0];
                            ports.push((
                                self.extract_name(name)?,
                                self.ast.get_span(name).unwrap_or_default(),
                            ));
                        }
                        body_contexts.push((self.extract_name(name)?, ports));
                    }
                }
                if staged {
                    scope.staged_parameters.push((
                        AstNodeRef::new(self.file_id, source_entry),
                        self.def_gen.next(),
                    ));
                }
                parameters.push((
                    self.extract_name(name)?,
                    self.ast.get_span(name).unwrap_or_default(),
                ));
            }
            scope.function_parameters = known.then_some(parameters);
            if body_contexts.len() == 1 && self.ast.get_children(item)[4] != 0 {
                scope.function_body_context = body_contexts.pop();
            }
            let mut result = self.ast.get_children(item)[2];
            if self.ast.get_node_kind(result) == Some(NodeKind::ResultWithId) {
                result = self.ast.get_children(result)[1];
            }
            if self.ast.get_node_kind(result) == Some(NodeKind::ContextualPatternType) {
                let entries = self.ast.get_children(result)[1];
                let mut outputs = Vec::new();
                for &entry in self.ast.get_multi_child_slice(entries).unwrap_or(&[]) {
                    let name = self.ast.get_children(entry)[0];
                    outputs.push((
                        self.extract_name(name)?,
                        self.ast.get_span(name).unwrap_or_default(),
                    ));
                }
                scope.pattern_result_outputs = Some(outputs);
            }
        }
        if self.ast.get_node_kind(item) == Some(NodeKind::TestTemplateDef) {
            let clauses = self.ast.get_children(item)[1];
            let mut anchors = Vec::new();
            for &clause in self.ast.get_multi_child_slice(clauses).unwrap_or(&[]) {
                let mut clause = clause;
                while self.ast.get_node_kind(clause) == Some(NodeKind::QuoteDeclClause) {
                    clause = self.ast.get_children(clause)[0];
                }
                if matches!(
                    self.ast.get_node_kind(clause),
                    Some(
                        NodeKind::TypeBoundDeclClause
                            | NodeKind::TypeDeclClause
                            | NodeKind::TraitBoundDeclClause
                    )
                ) {
                    anchors.push(clause);
                }
            }
            if let [anchor] = anchors.as_slice() {
                if self.ast.get_node_kind(*anchor) == Some(NodeKind::TypeBoundDeclClause) {
                    let ty = self.ast.get_children(*anchor)[1];
                    if self.ast.get_node_kind(ty) == Some(NodeKind::ContextualExprType) {
                        let entries = self.ast.get_children(ty)[1];
                        let mut names = Vec::new();
                        for &entry in self.ast.get_multi_child_slice(entries).unwrap_or(&[]) {
                            let name = self.ast.get_children(entry)[0];
                            names.push((
                                self.extract_name(name)?,
                                self.ast.get_span(name).unwrap_or_default(),
                            ));
                        }
                        scope.test_template_context = Some(names);
                    }
                }
            }
        }
        self.scope_tree.add_scope(scope);
        self.scope_tree.add_child(parent_scope, scope_id);

        if self.ast.get_node_kind(item) == Some(NodeKind::Function) && has_case_param {
            // Pattern-function arms share the base declaration's name without
            // colliding in unordered scope; assign an AST-site-keyed DefId instead.
            self.scope_tree
                .get_mut(parent_scope)
                .expect("parent scope exists for pattern fn arm")
                .pattern_fn_arms
                .push((AstNodeRef::new(self.file_id, item), def_id, scope_id));
            self.def_names.push((def_id, name));
        } else {
            // Register the function name in the parent scope
            self.define_in_scope(
                name,
                BindingKind::Definition(def_id, parent_scope),
                Some(item),
                parent_scope,
                vis,
            )?;
            self.def_names.push((def_id, name));
        }

        if self.ast.get_node_kind(item) == Some(NodeKind::TestDef) {
            self.scan_runtime_blocks(scope_id, self.ast.get_children(item)[1])?;
            return Ok(());
        }
        if self.ast.get_node_kind(item) == Some(NodeKind::TestTemplateInstance) {
            return Ok(());
        }
        if self.ast.get_node_kind(item) == Some(NodeKind::TestTemplateDef) {
            return self.scan_clauses(scope_id, def_id, item, 1);
        }
        // Function/effect clauses use slot 3; associated declarations use slot 4.
        if matches!(
            self.ast.get_node_kind(item),
            Some(NodeKind::FunctionTemplateInstance | NodeKind::FunctionTemplateInstanceWithParams)
        ) {
            return Ok(());
        }
        if self.ast.get_node_kind(item) == Some(NodeKind::NormalFormHeadDef) {
            self.scan_clauses(scope_id, def_id, item, 1)?;
            self.scan_clauses(scope_id, def_id, item, 3)?;
        } else if matches!(
            self.ast.get_node_kind(item),
            Some(
                NodeKind::Function
                    | NodeKind::CaseDef
                    | NodeKind::DeriverDef
                    | NodeKind::AlgebraicEffect
            )
        ) {
            self.scan_clauses(scope_id, def_id, item, 3)?;
        } else {
            self.scan_clauses(scope_id, def_id, item, 4)?;
        }

        if matches!(
            self.ast.get_node_kind(item),
            Some(NodeKind::Function | NodeKind::CaseDef | NodeKind::DeriverDef)
        ) {
            // Defaults and annotations contain ordinary lexical blocks too.
            // Register their local definitions before HIR resolves the signature;
            // each block remains a separate scope, not part of the function body.
            for &parameter in self
                .ast
                .get_multi_child_slice(self.ast.get_children(item)[1])
                .unwrap_or(&[])
            {
                self.scan_runtime_blocks(scope_id, parameter)?;
            }
            self.scan_runtime_blocks(scope_id, self.ast.get_children(item)[2])?;
            self.scan_runtime_blocks(scope_id, self.ast.get_children(item)[4])?;
        }
        Ok(())
    }

    /// Discover static declarations without treating ordinary local bindings as
    /// unordered items. Each source block has its own file-qualified scope.
    fn scan_runtime_blocks(&mut self, parent: ScopeId, node: NodeIndex) -> ResolveResult<()> {
        use ast::NodeType as T;
        let Some(kind) = self.ast.get_node_kind(node) else {
            return Ok(());
        };
        if matches!(
            kind,
            NodeKind::QuoteExpr
                | NodeKind::QuotePattern
                | NodeKind::FunctionTemplateDef
                | NodeKind::TestDef
                | NodeKind::TestTemplateDef
                | NodeKind::WhereTemplateDef
                | NodeKind::TestTemplateInstance
                | NodeKind::FunctionTemplateInstance
                | NodeKind::FunctionTemplateInstanceWithParams
        ) {
            return Ok(());
        }
        let children = self.ast.get_children(node);
        if kind == NodeKind::Block {
            let id = self.scope_gen.next();
            let owner = self.scope_tree.get(parent).expect("block parent").owner_def;
            let mut scope = Scope::new(id, ScopeKind::Block, Some(parent), None, owner, false);
            scope.block_site = Some(AstNodeRef::new(self.file_id, node));
            self.scope_tree.add_scope(scope);
            self.scope_tree.add_child(parent, id);
            let statements = self.ast.get_multi_child_slice(children[0]).unwrap_or(&[]);
            for &statement in statements {
                let (inner, _) = self.strip_pub_wrapper(statement);
                if !matches!(
                    self.ast.get_node_kind(inner),
                    Some(
                        NodeKind::ConstDecl
                            | NodeKind::TestDef
                            | NodeKind::TestTemplateDef
                            | NodeKind::TestTemplateInstance
                    )
                ) {
                    self.scan_items(id, &[statement])?;
                }
            }
            for &statement in statements {
                self.scan_runtime_blocks(id, statement)?;
            }
            return Ok(());
        }
        let (single, multi) = match kind.node_type() {
            T::NoChild => (0, None),
            T::SingleChild => (1, None),
            T::DoubleChildren => (2, None),
            T::TripleChildren => (3, None),
            T::QuadrupleChildren => (4, None),
            T::MultiChildren => (0, Some(0)),
            T::SingleWithMultiChildren => (1, Some(1)),
            T::DoubleWithMultiChildren => (2, Some(2)),
            T::TripleWithMultiChildren => (3, Some(3)),
            T::FnTypeChildren => (0, Some(1)),
            // Declaration bodies have their own scanner; raw FnType flags are
            // not AST indices. Neither may be traversed as runtime syntax.
            _ => return Ok(()),
        };
        for &child in &children[..single] {
            self.scan_runtime_blocks(parent, child)?;
        }
        if let Some(index) = multi {
            for &child in self
                .ast
                .get_multi_child_slice(children[index])
                .unwrap_or(&[])
            {
                self.scan_runtime_blocks(parent, child)?;
            }
        }
        Ok(())
    }

    fn extract_named_impl_symbol(&self, item: NodeIndex) -> ResolveResult<Symbol> {
        let name_node = self.ast.get_children(item).first().copied().unwrap_or(0);
        self.ast
            .decode_id_symbol(name_node)
            .ok_or_else(|| ResolveError::InvalidNodeType {
                message: "expected identifier for named impl/derive".into(),
                span: self
                    .ast
                    .get_span(name_node)
                    .or_else(|| self.ast.get_span(item))
                    .unwrap_or_default(),
            })
    }

    /// Scan an anonymous or named `impl`, `impl Trait for Type`, or `derive` block.
    ///
    /// Layout:
    /// - `ImplDef`:           `[type_expr, clauses_N, body]`
    /// - `NamedImplDef`:      `[name_id, type_expr, clauses_N, body]`
    /// - `ImplTraitDef`:      `[trait_expr, type_expr, clauses_N, body]`
    /// - `NamedImplTraitDef`: `[name_id, trait_expr, type_expr, clauses_N, body]`
    /// - `DeriveDef`:         `[traits_N, type_expr, clauses_N]`
    /// - `NamedDeriveDef`:    `[name_id, trait_expr, type_expr, clauses_N]`
    ///
    /// Creates a body scope, scans clauses and body items into it, registers
    /// `name` as an ordinary named definition in `owner_scope` when present,
    /// and pushes an [`ImplDirective`] for later phases.
    fn scan_impl_def(
        &mut self,
        owner_scope: ScopeId,
        item: NodeIndex,
        kind: ImplKind,
        name: Option<Symbol>,
        vis: Visibility,
    ) -> ResolveResult<()> {
        let span = self.ast.get_span(item).unwrap_or_default();
        let def_id = self.def_gen.next();
        let impl_scope_id = self.scope_gen.next();

        let slot_offset = usize::from(name.is_some());
        // Body index and clauses index differ by kind and whether a leading name_id is present.
        let (clauses_child, body_child) = match kind {
            ImplKind::Inherent => (1 + slot_offset, Some(2 + slot_offset)),
            ImplKind::TraitImpl => (2 + slot_offset, Some(3 + slot_offset)),
            ImplKind::Derivation => (2 + slot_offset, None),
        };

        let scope = Scope::new(
            impl_scope_id,
            ScopeKind::ImplBlock,
            Some(owner_scope),
            name,
            def_id,
            false,
        );
        self.scope_tree.add_scope(scope);
        self.scope_tree.add_child(owner_scope, impl_scope_id);

        if let Some(name) = name {
            self.define_in_scope(
                name,
                BindingKind::Definition(def_id, owner_scope),
                Some(item),
                owner_scope,
                vis,
            )?;
            self.def_names.push((def_id, name));
        }

        // Scan clauses into the impl scope.
        self.scan_clauses(impl_scope_id, def_id, item, clauses_child)?;

        // Scan body items into the impl scope.
        let children = self.ast.get_children(item);
        if let Some(body_child) = body_child {
            let body_index = children[body_child];
            let body_items_index = self.ast.get_children(body_index)[0];
            if let Some(body_items) = self.ast.get_multi_child_slice(body_items_index) {
                self.scan_items(impl_scope_id, body_items)?;
            }
        }

        self.impls.push(ImplDirective {
            def_id,
            owner_scope,
            impl_scope: impl_scope_id,
            kind,
            name,
            visibility: vis,
            ast_node: item,
            file_id: self.file_id,
            span,
        });

        Ok(())
    }

    fn scan_clauses(
        &mut self,
        scope_id: ScopeId,
        _owner_def: DefId,
        item: NodeIndex,
        clauses_child_index: usize,
    ) -> ResolveResult<()> {
        let children = self.ast.get_children(item);
        if clauses_child_index >= children.len() {
            return Ok(());
        }
        let clauses_index = children[clauses_child_index];
        let clauses = match self.ast.get_multi_child_slice(clauses_index) {
            Some(c) => c,
            None => return Ok(()),
        };

        let mut seen = std::collections::HashSet::new();
        for &outer in clauses {
            if self.ast.get_node_kind(outer) == Some(NodeKind::WhereUse) {
                let use_children = self.ast.get_children(outer);
                let path_node = use_children[0];
                let args_node = use_children[1];
                let rename_nodes = self
                    .ast
                    .get_multi_child_slice(use_children[2])
                    .unwrap_or(&[]);
                let (anchor, path_segments) = self.extract_where_use_path(path_node)?;
                let mut renames = Vec::with_capacity(rename_nodes.len());
                for &rnode in rename_nodes {
                    if self.ast.get_node_kind(rnode) == Some(NodeKind::WhereUseRename) {
                        let rch = self.ast.get_children(rnode);
                        let from = self.extract_name(rch[0])?;
                        let to = self.extract_name(rch[1])?;
                        let rspan = self.ast.get_span(rnode).unwrap_or_default();
                        renames.push((from, to, rspan));
                    }
                }
                let span = self.ast.get_span(outer).unwrap_or_default();
                let site = AstNodeRef::new(self.file_id, outer);
                if let Some(scope) = self.scope_tree.get_mut(scope_id) {
                    let idx = scope.pending_where_uses.len();
                    scope
                        .pending_where_uses
                        .push(crate::scope::PendingWhereUse {
                            site,
                            anchor,
                            path_segments,
                            has_explicit_args: args_node != 0,
                            renames,
                            span,
                        });
                    scope
                        .where_clause_order
                        .push(crate::scope::WhereClauseSlot::Use(idx));
                }
                continue;
            }
            let mut clause = outer;
            while matches!(
                self.ast.get_node_kind(clause),
                Some(NodeKind::QuoteDeclClause | NodeKind::QuoteParam)
            ) {
                clause = self.ast.get_children(clause)[0];
            }
            let Some(kind) = self.ast.get_node_kind(clause) else {
                continue;
            };
            if matches!(
                kind,
                NodeKind::Id
                    | NodeKind::TypeBoundParam
                    | NodeKind::TraitBoundParam
                    | NodeKind::TypeDeclClause
                    | NodeKind::TypeBoundDeclClause
                    | NodeKind::TraitBoundDeclClause
                    | NodeKind::OptionalParam
                    | NodeKind::OptionalDeclClause
                    | NodeKind::VarargDeclClause
                    | NodeKind::VarargParam
            ) {
                let name = self.extract_name(if kind == NodeKind::Id {
                    clause
                } else {
                    self.ast.get_children(clause)[0]
                })?;
                if !seen.insert(name) {
                    return Err(ResolveError::InvalidNodeType {
                        message: format!("duplicate clause parameter {name}"),
                        span: self.ast.get_span(clause).unwrap_or_default(),
                    });
                }
                let clause_def = self.def_gen.next();
                let clause_span = self.ast.get_span(clause).unwrap_or_default();
                let binding = Binding {
                    entry: None,
                    kind: BindingKind::ClauseParam(
                        clause_def,
                        AstNodeRef::new(self.file_id, clause),
                    ),
                    vis: Visibility::Private,
                };
                if let Some(scope) = self.scope_tree.get_mut(scope_id) {
                    scope.items.add_clause(name, binding);
                    scope
                        .where_clause_order
                        .push(crate::scope::WhereClauseSlot::Direct {
                            name,
                            def_id: clause_def,
                            span: clause_span,
                        });
                }
                self.def_names.push((clause_def, name));
            }
        }
        // Clause defaults and requirements have the same block-local declaration
        // rules as ordinary parameter defaults. All clause identities above are
        // registered before scanning their nested scopes.
        for &clause in clauses {
            self.scan_runtime_blocks(scope_id, clause)?;
        }
        Ok(())
    }

    fn extract_where_use_path(&self, node: NodeIndex) -> ResolveResult<(PathAnchor, Vec<Symbol>)> {
        match self.ast.get_node_kind(node) {
            Some(NodeKind::Id) => Ok((PathAnchor::Local, vec![self.extract_name(node)?])),
            Some(NodeKind::SuperPath) => {
                let child = self.ast.get_children(node)[0];
                let (anchor, segs) = self.extract_where_use_path(child)?;
                let next_anchor = match anchor {
                    PathAnchor::Local => PathAnchor::Super(1),
                    PathAnchor::Super(n) => PathAnchor::Super(n.saturating_add(1)),
                };
                Ok((next_anchor, segs))
            }
            Some(NodeKind::ProjectionPath) => {
                let ch = self.ast.get_children(node);
                let (anchor, mut segs) = self.extract_where_use_path(ch[0])?;
                segs.push(self.extract_name(ch[1])?);
                Ok((anchor, segs))
            }
            _ => Err(ResolveError::InvalidNodeType {
                message: "invalid `where use` path".into(),
                span: self.ast.get_span(node).unwrap_or_default(),
            }),
        }
    }

    fn collect_import(
        &mut self,
        parent_scope: ScopeId,
        item: NodeIndex,
        visibility: Visibility,
    ) -> ResolveResult<()> {
        let path_node = self.ast.get_children(item)[0];

        self.expand_import(
            parent_scope,
            item,
            path_node,
            PathAnchor::Local,
            Vec::new(),
            visibility,
        )
    }

    fn expand_import(
        &mut self,
        owner: ScopeId,
        item: NodeIndex,
        node: NodeIndex,
        inherited: PathAnchor,
        mut prefix: Vec<Symbol>,
        visibility: Visibility,
    ) -> ResolveResult<()> {
        let (anchor, inner) = self.extract_path_anchor(node)?;
        let anchor = if anchor == PathAnchor::Local {
            inherited
        } else {
            if !prefix.is_empty() {
                return Err(ResolveError::InvalidNodeType {
                    message: "anchored path inside a grouped prefix is not implemented".into(),
                    span: self.ast.get_span(node).unwrap_or_default(),
                });
            }
            anchor
        };
        if self.ast.get_node_kind(inner) == Some(NodeKind::ProjectionMultiPath) {
            let children = self.ast.get_children(inner);
            prefix.extend(self.collect_prefix_segments(children[0])?);
            let members = self
                .ast
                .get_multi_child_slice(children[1])
                .unwrap_or(&[])
                .to_vec();
            for child in members {
                self.expand_import(owner, item, child, anchor, prefix.clone(), visibility)?;
            }
        } else {
            let (_, suffix, kind) = self.extract_import_path(inner)?;
            prefix.extend(suffix);
            self.imports.push(ImportDirective::new(
                owner,
                anchor,
                kind,
                prefix,
                self.ast.get_span(node).unwrap_or_default(),
                item,
                self.file_id,
                visibility,
            ));
        }
        Ok(())
    }

    /// Strip leading `SuperPath` nodes and return the anchor plus the
    /// innermost path node.
    ///
    /// `..a.b` → `(Super(2), projection_path(a, b))`
    /// `a.b`   → `(Local,    projection_path(a, b))`
    fn extract_path_anchor(&self, node: NodeIndex) -> ResolveResult<(PathAnchor, NodeIndex)> {
        let Some((kind, _span, children)) = self.ast.get_node(node) else {
            return Err(ResolveError::InternalError("Invalid path node".into()));
        };

        match kind {
            NodeKind::SuperPath => {
                let (inner_anchor, inner_node) = self.extract_path_anchor(children[0])?;
                let depth = match inner_anchor {
                    PathAnchor::Local => 1,
                    PathAnchor::Super(n) => n + 1,
                };
                Ok((PathAnchor::Super(depth), inner_node))
            }
            _ => Ok((PathAnchor::Local, node)),
        }
    }

    /// Recursively extract path anchor, prefix segments, and import kind from
    /// a use-path AST node.
    fn extract_import_path(
        &self,
        path_node: NodeIndex,
    ) -> ResolveResult<(PathAnchor, Vec<Symbol>, ImportKind)> {
        // Step 1: strip Super / Package anchor from the outermost node.
        let (anchor, inner_node) = self.extract_path_anchor(path_node)?;

        let kind = self
            .ast
            .get_node_kind(inner_node)
            .ok_or_else(|| ResolveError::InternalError("Invalid path node".into()))?;

        // Step 2: extract prefix segments and import kind from the inner path.
        match kind {
            NodeKind::Id => {
                let name = self.extract_name(inner_node)?;
                Ok((
                    anchor,
                    vec![],
                    ImportKind::Single {
                        source_scope: None,
                        name,
                    },
                ))
            }
            NodeKind::ProjectionPath => {
                let children = self.ast.get_children(inner_node);
                let right_name = self.extract_name(children[1])?;
                let left_segs = self.collect_prefix_segments(children[0])?;
                Ok((
                    anchor,
                    left_segs,
                    ImportKind::Single {
                        source_scope: None,
                        name: right_name,
                    },
                ))
            }
            NodeKind::ProjectionAllPath => {
                let children = self.ast.get_children(inner_node);
                let segs = self.collect_prefix_segments(children[0])?;
                Ok((anchor, segs, ImportKind::Glob { source_scope: None }))
            }
            NodeKind::ProjectionMultiPath => {
                let children = self.ast.get_children(inner_node);
                let segs = self.collect_prefix_segments(children[0])?;
                let names_slice = self.ast.get_multi_child_slice(children[1]).ok_or_else(|| {
                    ResolveError::InternalError("Invalid multi-import names".into())
                })?;
                let mut names = Vec::new();
                for &name_node in names_slice {
                    names.push(self.extract_name(name_node)?);
                }
                Ok((
                    anchor,
                    segs,
                    ImportKind::Multi {
                        source_scope: None,
                        names,
                    },
                ))
            }
            NodeKind::PathAsBind => {
                let children = self.ast.get_children(inner_node);
                let alias = self.extract_name(children[1])?;
                // Inner path must resolve to a single name.
                let (original, left_segs) = match self.ast.get_node_kind(children[0]) {
                    Some(NodeKind::Id) => (self.extract_name(children[0])?, vec![]),
                    Some(NodeKind::ProjectionPath) => {
                        let ic = self.ast.get_children(children[0]);
                        (
                            self.extract_name(ic[1])?,
                            self.collect_prefix_segments(ic[0])?,
                        )
                    }
                    _ => {
                        return Err(ResolveError::InvalidNodeType {
                            message: "Expected simple path inside `as` bind".into(),
                            span: self.ast.get_span(inner_node).unwrap_or_default(),
                        });
                    }
                };
                Ok((
                    anchor,
                    left_segs,
                    ImportKind::Alias {
                        source_scope: None,
                        original,
                        alias,
                    },
                ))
            }
            _ => Err(ResolveError::InvalidNodeType {
                message: format!("Unexpected node kind in use path: {:?}", kind),
                span: self.ast.get_span(inner_node).unwrap_or_default(),
            }),
        }
    }

    /// Collect flat name segments from a prefix path node (`Id` or chained
    /// `ProjectionPath`).  No anchors allowed here — they are stripped by
    /// `extract_path_anchor` before this is called.
    fn collect_prefix_segments(&self, node: NodeIndex) -> ResolveResult<Vec<Symbol>> {
        let Some((kind, _span, children)) = self.ast.get_node(node) else {
            return Err(ResolveError::InternalError("Invalid path node".into()));
        };

        match kind {
            NodeKind::Id => Ok(vec![self.extract_name(node)?]),
            NodeKind::ProjectionPath => {
                let mut result = self.collect_prefix_segments(children[0])?;
                result.push(self.extract_name(children[1])?);
                Ok(result)
            }
            _ => Err(ResolveError::InvalidNodeType {
                message: format!("Unexpected node kind in path segment: {:?}", kind),
                span: self.ast.get_span(node).unwrap_or_default(),
            }),
        }
    }

    fn extract_name(&self, id_node: NodeIndex) -> ResolveResult<Symbol> {
        let children = self.ast.get_children(id_node);
        // SAFETY: hi/lo produced by Symbol::to_raw_parts() in the parser.
        Ok(unsafe { Symbol::from_raw_parts(children[0], children[1]) })
    }

    fn define_in_scope(
        &mut self,
        name: Symbol,
        kind: BindingKind,
        ast_node: Option<NodeIndex>,
        scope_id: ScopeId,
        vis: Visibility,
    ) -> ResolveResult<()> {
        let binding = Binding {
            kind,
            vis,
            entry: None,
        };
        let span = ast_node
            .and_then(|n| self.ast.get_span(n))
            .unwrap_or_default();

        if let Some(scope) = self.scope_tree.get_mut(scope_id) {
            if let Err(_old) = scope.items.define_with_span(name, binding, span) {
                // In an unordered scope, duplicate is an error
                if !scope.ordered {
                    let first_span = scope
                        .items
                        .get_declaration_span(name)
                        .unwrap_or(rustc_span::DUMMY_SP);
                    return Err(ResolveError::DuplicateDefinition {
                        name: name.as_str().to_string(),
                        first_span,
                        second_span: span,
                    });
                }
            }
        }
        Ok(())
    }
}
