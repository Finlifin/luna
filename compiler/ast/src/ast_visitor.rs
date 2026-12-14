use super::{Ast, NodeIndex, NodeKind, NodeType, fn_mod_flags_to_string};
use rustc_span::SourceMap;
use std::cell::Cell;

/// Maximum AST visitor recursion depth before bailing out cleanly instead of overflowing the stack.
pub const MAX_AST_VISITOR_DEPTH: usize = 512;

thread_local! {
    static AST_VISITOR_DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct AstVisitorDepthGuard;

impl AstVisitorDepthGuard {
    fn enter() -> Option<Self> {
        AST_VISITOR_DEPTH.with(|depth| {
            let current = depth.get();
            if current >= MAX_AST_VISITOR_DEPTH {
                return None;
            }
            depth.set(current + 1);
            Some(Self)
        })
    }
}

impl Drop for AstVisitorDepthGuard {
    fn drop(&mut self) {
        AST_VISITOR_DEPTH.with(|depth| {
            depth.set(depth.get().saturating_sub(1));
        });
    }
}

/// AST visitor trait，用于遍历 AST 并对每个节点执行操作
pub trait AstVisitor {
    /// 访问者的返回类型
    type Output: Default;

    /// 访问无效或缺失节点时的回退结果
    fn visit_invalid_node(
        &mut self,
        _ast: &Ast,
        _node_index: NodeIndex,
        _source_map: &SourceMap,
    ) -> Self::Output {
        Self::Output::default()
    }

    /// 超过最大遍历深度时的回退结果
    fn visit_depth_exceeded(
        &mut self,
        _ast: &Ast,
        _node_index: NodeIndex,
        _source_map: &SourceMap,
    ) -> Self::Output {
        Self::Output::default()
    }

    /// 访问一个节点
    fn visit_node(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问无子节点的节点（叶子节点）
    fn visit_no_child(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问单子节点
    fn visit_single_child(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        child: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问双子节点
    fn visit_double_children(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        children: [NodeIndex; 2],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问三子节点
    fn visit_triple_children(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        children: [NodeIndex; 3],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问四子节点
    fn visit_quadruple_children(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        children: [NodeIndex; 4],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问多个子节点
    fn visit_multi_children(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问单个子节点 + 多个子节点
    fn visit_single_with_multi_children(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        single_child: NodeIndex,
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问双子节点 + 多个子节点
    fn visit_double_with_multi_children(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        double_children: [NodeIndex; 2],
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问三子节点 + 多个子节点
    fn visit_triple_with_multi_children(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        triple_children: [NodeIndex; 3],
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问函数定义节点 (id, params, return_type, clauses, body)
    fn visit_function_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问钻石函数定义节点 (id, type_params, return_type, clauses, body)
    fn visit_diamond_function_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        type_params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问效果定义节点 (id, params, return_type, clauses, body)
    fn visit_effect_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问类型定义节点 (id, clauses, body) - 用于 struct/enum/union/impl/extend/module
    fn visit_type_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问 trait 定义节点 (id, super_trait, clauses, body)
    fn visit_trait_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        super_trait: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问 impl trait/extend trait 定义节点 (trait_expr, type_expr, clauses, body)
    fn visit_impl_trait_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        trait_expr: NodeIndex,
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问具名 inherent impl 定义节点 (name, type_expr, clauses, body)
    fn visit_named_impl_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        name: NodeIndex,
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_impl_trait_def(
            ast, node_index, kind, name, type_expr, clauses, body, source_map,
        )
    }

    /// 访问具名 trait impl 定义节点 (name, trait_expr, type_expr, clauses, body)
    fn visit_named_impl_trait_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        name: NodeIndex,
        trait_expr: NodeIndex,
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let _ = self.visit_node(ast, name, source_map);
        self.visit_impl_trait_def(
            ast, node_index, kind, trait_expr, type_expr, clauses, body, source_map,
        )
    }

    /// 访问 derive 定义节点 (traits, type_expr, clauses)
    fn visit_derive_def(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        traits: &[NodeIndex],
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问类型别名节点 (id, type_params, type_expr) - 用于 typealias/newtype
    fn visit_type_alias(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        type_params: &[NodeIndex],
        type_expr: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问 assoc 声明节点 (id, params, type_expr, default_expr, clauses)
    fn visit_assoc_decl(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        type_expr: NodeIndex,
        default_expr: NodeIndex,
        clauses: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 访问 FnType 节点 (flags, parameter_types)
    fn visit_fn_type(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        flags: u32,
        params: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output;

    /// 默认的 visitor 实现，根据节点类型分发到对应的方法
    fn default_visit_node(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        if node_index == 0 {
            return self.visit_invalid_node(ast, node_index, source_map);
        }
        let Some(_depth_guard) = AstVisitorDepthGuard::enter() else {
            return self.visit_depth_exceeded(ast, node_index, source_map);
        };

        if let Some(kind) = ast.get_node_kind(node_index) {
            match kind.node_type() {
                NodeType::NoChild => self.visit_no_child(ast, node_index, kind, source_map),
                NodeType::SingleChild => {
                    let child_index = ast.get_children(node_index).first().copied().unwrap_or(0);
                    self.visit_single_child(ast, node_index, kind, child_index, source_map)
                }
                NodeType::DoubleChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    self.visit_double_children(
                        ast,
                        node_index,
                        kind,
                        [child(0), child(1)],
                        source_map,
                    )
                }
                NodeType::TripleChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    self.visit_triple_children(
                        ast,
                        node_index,
                        kind,
                        [child(0), child(1), child(2)],
                        source_map,
                    )
                }
                NodeType::QuadrupleChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    self.visit_quadruple_children(
                        ast,
                        node_index,
                        kind,
                        [child(0), child(1), child(2), child(3)],
                        source_map,
                    )
                }
                NodeType::MultiChildren => {
                    let elements = ast.get_children(node_index).first().copied().unwrap_or(0);
                    let child_nodes = ast.get_multi_child_slice(elements).unwrap_or(&[]);
                    self.visit_multi_children(ast, node_index, kind, child_nodes, source_map)
                }
                NodeType::SingleWithMultiChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let first_child = child(0);
                    let multi_children_node = child(1);
                    let multi_children = ast
                        .get_multi_child_slice(multi_children_node)
                        .unwrap_or(&[]);
                    self.visit_single_with_multi_children(
                        ast,
                        node_index,
                        kind,
                        first_child,
                        multi_children,
                        source_map,
                    )
                }
                NodeType::DoubleWithMultiChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let first_child = child(0);
                    let second_child = child(1);
                    let multi_children_node = child(2);
                    let multi_children = ast
                        .get_multi_child_slice(multi_children_node)
                        .unwrap_or(&[]);
                    self.visit_double_with_multi_children(
                        ast,
                        node_index,
                        kind,
                        [first_child, second_child],
                        multi_children,
                        source_map,
                    )
                }
                NodeType::TripleWithMultiChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let first_child = child(0);
                    let second_child = child(1);
                    let third_child = child(2);
                    let multi_children_node = child(3);
                    let multi_children = ast
                        .get_multi_child_slice(multi_children_node)
                        .unwrap_or(&[]);
                    self.visit_triple_with_multi_children(
                        ast,
                        node_index,
                        kind,
                        [first_child, second_child, third_child],
                        multi_children,
                        source_map,
                    )
                }

                // Complex children patterns
                NodeType::FunctionDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let id = child(0);
                    let params_node = child(1);
                    let return_type = child(2);
                    let clauses_node = child(3);
                    let body = child(4);

                    let params = ast.get_multi_child_slice(params_node).unwrap_or(&[]);
                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_function_def(
                        ast,
                        node_index,
                        kind,
                        id,
                        params,
                        return_type,
                        clauses,
                        body,
                        source_map,
                    )
                }

                NodeType::NormalFormHeadDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let id = child(0);
                    let type_params_node = child(1);
                    let return_type = child(2);
                    let clauses_node = child(3);
                    let body = child(4);

                    let type_params = ast.get_multi_child_slice(type_params_node).unwrap_or(&[]);
                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_diamond_function_def(
                        ast,
                        node_index,
                        kind,
                        id,
                        type_params,
                        return_type,
                        clauses,
                        body,
                        source_map,
                    )
                }

                NodeType::AlgebraicEffectChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let id = child(0);
                    let params_node = child(1);
                    let return_type = child(2);
                    let clauses_node = child(3);
                    let body = child(4);

                    let params = ast.get_multi_child_slice(params_node).unwrap_or(&[]);
                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_effect_def(
                        ast,
                        node_index,
                        kind,
                        id,
                        params,
                        return_type,
                        clauses,
                        body,
                        source_map,
                    )
                }

                NodeType::TypeDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let id = child(0);
                    let clauses_node = child(1);
                    let body = child(2);

                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_type_def(ast, node_index, kind, id, clauses, body, source_map)
                }

                NodeType::TraitDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let id = child(0);
                    let super_trait = child(1);
                    let clauses_node = child(2);
                    let body = child(3);

                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_trait_def(
                        ast,
                        node_index,
                        kind,
                        id,
                        super_trait,
                        clauses,
                        body,
                        source_map,
                    )
                }

                NodeType::ImplTraitDefChildren | NodeType::ExtendTraitDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let trait_expr = child(0);
                    let type_expr = child(1);
                    let clauses_node = child(2);
                    let body = child(3);

                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_impl_trait_def(
                        ast, node_index, kind, trait_expr, type_expr, clauses, body, source_map,
                    )
                }

                NodeType::NamedImplDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let name = child(0);
                    let type_expr = child(1);
                    let clauses_node = child(2);
                    let body = child(3);

                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_named_impl_def(
                        ast, node_index, kind, name, type_expr, clauses, body, source_map,
                    )
                }

                NodeType::NamedImplTraitDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let name = child(0);
                    let trait_expr = child(1);
                    let type_expr = child(2);
                    let clauses_node = child(3);
                    let body = child(4);

                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_named_impl_trait_def(
                        ast, node_index, kind, name, trait_expr, type_expr, clauses, body,
                        source_map,
                    )
                }

                NodeType::DeriveDefChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let traits_node = child(0);
                    let type_expr = child(1);
                    let clauses_node = child(2);

                    let traits = ast.get_multi_child_slice(traits_node).unwrap_or(&[]);
                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_derive_def(
                        ast, node_index, kind, traits, type_expr, clauses, source_map,
                    )
                }

                NodeType::TypeAliasChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let id = child(0);
                    let type_params_node = child(1);
                    let type_expr = child(2);

                    let type_params = ast.get_multi_child_slice(type_params_node).unwrap_or(&[]);

                    self.visit_type_alias(
                        ast,
                        node_index,
                        kind,
                        id,
                        type_params,
                        type_expr,
                        source_map,
                    )
                }

                NodeType::AssocDeclChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let id = child(0);
                    let params_node = child(1);
                    let type_expr = child(2);
                    let default_expr = child(3);
                    let clauses_node = child(4);

                    let params = ast.get_multi_child_slice(params_node).unwrap_or(&[]);
                    let clauses = ast.get_multi_child_slice(clauses_node).unwrap_or(&[]);

                    self.visit_assoc_decl(
                        ast,
                        node_index,
                        kind,
                        id,
                        params,
                        type_expr,
                        default_expr,
                        clauses,
                        source_map,
                    )
                }

                NodeType::FnTypeChildren => {
                    // flags_u32 (raw bitmask), N(parameter_types)
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    let _flags = child(0); // raw u32, not a real node
                    let params_node = child(1);

                    let params = ast.get_multi_child_slice(params_node).unwrap_or(&[]);

                    self.visit_fn_type(ast, node_index, kind, _flags, params, source_map)
                }

                NodeType::PostfixBinaryChildren => {
                    let children = ast.get_children(node_index);
                    let child = |i: usize| children.get(i).copied().unwrap_or(0);
                    self.visit_double_children(
                        ast,
                        node_index,
                        kind,
                        [child(0), child(1)],
                        source_map,
                    )
                }
            }
        } else {
            self.visit_invalid_node(ast, node_index, source_map)
        }
    }
}

/// 遍历 AST 的辅助函数
pub fn visit_ast<V: AstVisitor>(
    visitor: &mut V,
    ast: &Ast,
    node_index: NodeIndex,
    source_map: &SourceMap,
) -> V::Output {
    visitor.visit_node(ast, node_index, source_map)
}

/// S-表达式转储 visitor，模仿 dump_to_s_expression 函数
pub struct SExpressionVisitor;

impl AstVisitor for SExpressionVisitor {
    type Output = String;

    fn visit_invalid_node(
        &mut self,
        _ast: &Ast,
        _node_index: NodeIndex,
        _source_map: &SourceMap,
    ) -> Self::Output {
        "(<invalid node>)".to_string()
    }

    fn visit_depth_exceeded(
        &mut self,
        _ast: &Ast,
        _node_index: NodeIndex,
        _source_map: &SourceMap,
    ) -> Self::Output {
        "(<depth limit exceeded>)".to_string()
    }

    fn visit_node(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        if node_index == 0 {
            return self.visit_invalid_node(ast, node_index, source_map);
        }
        self.default_visit_node(ast, node_index, source_map)
    }

    fn visit_no_child(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        kind: NodeKind,
        source_map: &SourceMap,
    ) -> Self::Output {
        struct Leaf<'a>(NodeKind, &'a str);
        impl std::fmt::Display for Leaf<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                crate::format_leaf_snippet(self.0, self.1, f)
            }
        }
        ast.get_span(node_index)
            .and_then(|span| {
                crate::with_safe_source_slice(span, source_map, |snippet| {
                    Leaf(kind, snippet.trim()).to_string()
                })
            })
            .unwrap_or_else(|| format!("({kind} <invalid source>)"))
    }

    fn visit_single_child(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        child: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        format!("({} {})", kind, self.visit_node(ast, child, source_map))
    }

    fn visit_double_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        children: [NodeIndex; 2],
        source_map: &SourceMap,
    ) -> Self::Output {
        format!(
            "({} {} {})",
            kind,
            self.visit_node(ast, children[0], source_map),
            self.visit_node(ast, children[1], source_map)
        )
    }

    fn visit_triple_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        children: [NodeIndex; 3],
        source_map: &SourceMap,
    ) -> Self::Output {
        format!(
            "({} {} {} {})",
            kind,
            self.visit_node(ast, children[0], source_map),
            self.visit_node(ast, children[1], source_map),
            self.visit_node(ast, children[2], source_map)
        )
    }

    fn visit_quadruple_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        children: [NodeIndex; 4],
        source_map: &SourceMap,
    ) -> Self::Output {
        format!(
            "({} {} {} {} {})",
            kind,
            self.visit_node(ast, children[0], source_map),
            self.visit_node(ast, children[1], source_map),
            self.visit_node(ast, children[2], source_map),
            self.visit_node(ast, children[3], source_map)
        )
    }

    fn visit_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        let children_str = children
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        format!("({} {})", kind, children_str)
    }

    fn visit_single_with_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        single_child: NodeIndex,
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        let multi_children_str = multi_children
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "({} {} {})",
            kind,
            self.visit_node(ast, single_child, source_map),
            multi_children_str
        )
    }

    fn visit_double_with_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        double_children: [NodeIndex; 2],
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        let multi_children_str = multi_children
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "({} {} {} {})",
            kind,
            self.visit_node(ast, double_children[0], source_map),
            self.visit_node(ast, double_children[1], source_map),
            multi_children_str
        )
    }

    fn visit_triple_with_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        triple_children: [NodeIndex; 3],
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        let multi_children_str = multi_children
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "({} {} {} {} {})",
            kind,
            self.visit_node(ast, triple_children[0], source_map),
            self.visit_node(ast, triple_children[1], source_map),
            self.visit_node(ast, triple_children[2], source_map),
            multi_children_str
        )
    }

    fn visit_function_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let params_str = params
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} [{}] {} [{}] {})",
            kind,
            self.visit_node(ast, id, source_map),
            params_str,
            self.visit_node(ast, return_type, source_map),
            clauses_str,
            self.visit_node(ast, body, source_map)
        )
    }

    fn visit_diamond_function_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        type_params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let type_params_str = type_params
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} <{}> {} [{}] {})",
            kind,
            self.visit_node(ast, id, source_map),
            type_params_str,
            self.visit_node(ast, return_type, source_map),
            clauses_str,
            self.visit_node(ast, body, source_map)
        )
    }

    fn visit_effect_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let params_str = params
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} [{}] {} [{}] {})",
            kind,
            self.visit_node(ast, id, source_map),
            params_str,
            self.visit_node(ast, return_type, source_map),
            clauses_str,
            self.visit_node(ast, body, source_map)
        )
    }

    fn visit_type_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} [{}] {})",
            kind,
            self.visit_node(ast, id, source_map),
            clauses_str,
            self.visit_node(ast, body, source_map)
        )
    }

    fn visit_trait_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        super_trait: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} {} [{}] {})",
            kind,
            self.visit_node(ast, id, source_map),
            self.visit_node(ast, super_trait, source_map),
            clauses_str,
            self.visit_node(ast, body, source_map)
        )
    }

    fn visit_impl_trait_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        trait_expr: NodeIndex,
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} {} [{}] {})",
            kind,
            self.visit_node(ast, trait_expr, source_map),
            self.visit_node(ast, type_expr, source_map),
            clauses_str,
            self.visit_node(ast, body, source_map)
        )
    }

    fn visit_named_impl_trait_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        name: NodeIndex,
        trait_expr: NodeIndex,
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} {} {} [{}] {})",
            kind,
            self.visit_node(ast, name, source_map),
            self.visit_node(ast, trait_expr, source_map),
            self.visit_node(ast, type_expr, source_map),
            clauses_str,
            self.visit_node(ast, body, source_map)
        )
    }

    fn visit_type_alias(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        type_params: &[NodeIndex],
        type_expr: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        let type_params_str = type_params
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} <{}> {})",
            kind,
            self.visit_node(ast, id, source_map),
            type_params_str,
            self.visit_node(ast, type_expr, source_map)
        )
    }

    fn visit_assoc_decl(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        type_expr: NodeIndex,
        default_expr: NodeIndex,
        clauses: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        let params_str = params
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        format!(
            "({} {} <{}> {} {} [{}])",
            kind,
            self.visit_node(ast, id, source_map),
            params_str,
            self.visit_node(ast, type_expr, source_map),
            self.visit_node(ast, default_expr, source_map),
            clauses_str
        )
    }

    fn visit_derive_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        kind: NodeKind,
        traits: &[NodeIndex],
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        let traits_str = traits
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        let clauses_str = clauses
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "({} [{}] {} [{}])",
            kind,
            traits_str,
            self.visit_node(ast, type_expr, source_map),
            clauses_str
        )
    }

    fn visit_fn_type(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        flags: u32,
        params: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        let mods_str = fn_mod_flags_to_string(flags);
        let params_str = params
            .iter()
            .map(|&child_index| self.visit_node(ast, child_index, source_map))
            .collect::<Vec<_>>()
            .join(" ");

        if !mods_str.is_empty() {
            format!("(FnType [{}] [{}])", mods_str, params_str)
        } else {
            format!("(FnType [{}])", params_str)
        }
    }
}

/// 便利函数：使用 SExpressionVisitor 转储 AST 为 S-表达式
pub fn dump_ast_to_s_expression(
    ast: &Ast,
    node_index: NodeIndex,
    source_map: &SourceMap,
) -> String {
    let mut visitor = SExpressionVisitor;
    visit_ast(&mut visitor, ast, node_index, source_map)
}

/// 节点计数 visitor 示例
pub struct NodeCountVisitor {
    count: u32,
}

impl NodeCountVisitor {
    pub fn new() -> Self {
        NodeCountVisitor { count: 0 }
    }

    pub fn get_count(&self) -> u32 {
        self.count
    }
}

impl AstVisitor for NodeCountVisitor {
    type Output = ();

    fn visit_node(
        &mut self,
        ast: &Ast,
        node_index: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        if node_index == 0 {
            return;
        }
        self.count += 1;
        self.default_visit_node(ast, node_index, source_map)
    }

    fn visit_no_child(
        &mut self,
        _ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        _source_map: &SourceMap,
    ) -> Self::Output {
        // 叶子节点，无需进一步访问
    }

    fn visit_single_child(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        child: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, child, source_map);
    }

    fn visit_double_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        children: [NodeIndex; 2],
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, children[0], source_map);
        self.visit_node(ast, children[1], source_map);
    }

    fn visit_triple_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        children: [NodeIndex; 3],
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, children[0], source_map);
        self.visit_node(ast, children[1], source_map);
        self.visit_node(ast, children[2], source_map);
    }

    fn visit_quadruple_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        children: [NodeIndex; 4],
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, children[0], source_map);
        self.visit_node(ast, children[1], source_map);
        self.visit_node(ast, children[2], source_map);
        self.visit_node(ast, children[3], source_map);
    }

    fn visit_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        for &child in children {
            self.visit_node(ast, child, source_map);
        }
    }

    fn visit_single_with_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        single_child: NodeIndex,
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, single_child, source_map);
        for &child in multi_children {
            self.visit_node(ast, child, source_map);
        }
    }

    fn visit_double_with_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        double_children: [NodeIndex; 2],
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, double_children[0], source_map);
        self.visit_node(ast, double_children[1], source_map);
        for &child in multi_children {
            self.visit_node(ast, child, source_map);
        }
    }

    fn visit_triple_with_multi_children(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        triple_children: [NodeIndex; 3],
        multi_children: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, triple_children[0], source_map);
        self.visit_node(ast, triple_children[1], source_map);
        self.visit_node(ast, triple_children[2], source_map);
        for &child in multi_children {
            self.visit_node(ast, child, source_map);
        }
    }

    fn visit_function_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, id, source_map);
        for &param in params {
            self.visit_node(ast, param, source_map);
        }
        self.visit_node(ast, return_type, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
        self.visit_node(ast, body, source_map);
    }

    fn visit_diamond_function_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        id: NodeIndex,
        type_params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, id, source_map);
        for &type_param in type_params {
            self.visit_node(ast, type_param, source_map);
        }
        self.visit_node(ast, return_type, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
        self.visit_node(ast, body, source_map);
    }

    fn visit_effect_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        return_type: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, id, source_map);
        for &param in params {
            self.visit_node(ast, param, source_map);
        }
        self.visit_node(ast, return_type, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
        self.visit_node(ast, body, source_map);
    }

    fn visit_type_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        id: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, id, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
        self.visit_node(ast, body, source_map);
    }

    fn visit_trait_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        id: NodeIndex,
        super_trait: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, id, source_map);
        self.visit_node(ast, super_trait, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
        self.visit_node(ast, body, source_map);
    }

    fn visit_impl_trait_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        trait_expr: NodeIndex,
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        body: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, trait_expr, source_map);
        self.visit_node(ast, type_expr, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
        self.visit_node(ast, body, source_map);
    }

    fn visit_type_alias(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        id: NodeIndex,
        type_params: &[NodeIndex],
        type_expr: NodeIndex,
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, id, source_map);
        for &type_param in type_params {
            self.visit_node(ast, type_param, source_map);
        }
        self.visit_node(ast, type_expr, source_map);
    }

    fn visit_assoc_decl(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        id: NodeIndex,
        params: &[NodeIndex],
        type_expr: NodeIndex,
        default_expr: NodeIndex,
        clauses: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        self.visit_node(ast, id, source_map);
        for &param in params {
            self.visit_node(ast, param, source_map);
        }
        self.visit_node(ast, type_expr, source_map);
        self.visit_node(ast, default_expr, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
    }

    fn visit_derive_def(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        traits: &[NodeIndex],
        type_expr: NodeIndex,
        clauses: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        for &trait_expr in traits {
            self.visit_node(ast, trait_expr, source_map);
        }
        self.visit_node(ast, type_expr, source_map);
        for &clause in clauses {
            self.visit_node(ast, clause, source_map);
        }
    }

    fn visit_fn_type(
        &mut self,
        ast: &Ast,
        _node_index: NodeIndex,
        _kind: NodeKind,
        _flags: u32,
        params: &[NodeIndex],
        source_map: &SourceMap,
    ) -> Self::Output {
        for &param in params {
            self.visit_node(ast, param, source_map);
        }
    }
}

/// 便利函数：统计 AST 中的节点数量
pub fn count_ast_nodes(ast: &Ast, node_index: NodeIndex, source_map: &SourceMap) -> u32 {
    let mut visitor = NodeCountVisitor::new();
    visit_ast(&mut visitor, ast, node_index, source_map);
    visitor.get_count()
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_s_expression_visitor() {
        // 这里应该添加一些测试用例
        // 由于需要创建完整的 AST 和 SourceMap，这里只是一个框架
        assert!(true);
    }

    #[test]
    fn test_node_count_visitor() {
        // 这里应该添加一些测试用例
        // 由于需要创建完整的 AST 和 SourceMap，这里只是一个框架
        assert!(true);
    }
}

// 使用示例和文档
//
// 这个 visitor pattern 的设计允许你：
//
// 1. 实现自定义的 AST 遍历逻辑
// 2. 在遍历过程中收集信息或进行转换
// 3. 以类型安全的方式处理不同类型的 AST 节点
//
// ## 示例用法：
//
// ```ignore
// use ast::ast_visitor::{SExpressionVisitor, visit_ast, count_ast_nodes};
// use rustc_span::SourceMap;
//
// // 使用 S-表达式 visitor
// let mut visitor = SExpressionVisitor;
// let s_expr = visit_ast(&mut visitor, &ast, root_index, &source_map);
// println!("AST as S-expression: {}", s_expr);
//
// // 统计节点数量
// let node_count = count_ast_nodes(&ast, root_index, &source_map);
// println!("Total nodes: {}", node_count);
// ```
//
// ## 自定义 Visitor 示例：
//
// ```ignore
// struct MyCustomVisitor {
//     depth: usize,
// }
//
// impl AstVisitor for MyCustomVisitor {
//     type Output = ();
//
//     fn visit_node(&mut self, ast: &Ast, node_index: NodeIndex, source_map: &SourceMap) -> Self::Output {
//         if node_index == 0 {
//             return;
//         }
//
//         // 自定义逻辑：打印节点信息
//         let kind = ast.get_node_kind(node_index).unwrap();
//         println!("{}{:?}", "  ".repeat(self.depth), kind);
//
//         // 增加深度并继续遍历
//         self.depth += 1;
//         self.default_visit_node(ast, node_index, source_map);
//         self.depth -= 1;
//     }
//
//     // 实现其他必需的方法...
//     fn visit_no_child(&mut self, _ast: &Ast, _node_index: NodeIndex, _kind: NodeKind, _source_map: &SourceMap) -> Self::Output {
//         // 叶子节点处理
//     }
//
//     // ... 其他方法的实现
// }
// ```

#[cfg(test)]
mod depth_and_invalid_tests {
    use super::*;
    use crate::{Child, NodeBuilder};
    use rustc_span::source_map::FilePathMapping;
    use rustc_span::{BytePos, Span};

    #[test]
    fn visitor_handles_invalid_and_oob_node_indices_without_panicking() {
        let ast = Ast::new(BytePos(0));
        let source_map = SourceMap::new(FilePathMapping::empty());
        let mut sexp = SExpressionVisitor;
        assert_eq!(
            visit_ast(&mut sexp, &ast, 0, &source_map),
            "(<invalid node>)"
        );
        assert_eq!(
            visit_ast(&mut sexp, &ast, 9999, &source_map),
            "(<invalid node>)"
        );

        let mut counter = NodeCountVisitor::new();
        visit_ast(&mut counter, &ast, 0, &source_map);
        visit_ast(&mut counter, &ast, 9999, &source_map);
        assert_eq!(counter.get_count(), 1);
    }

    #[test]
    fn visitor_stops_cleanly_at_max_depth() {
        let mut ast = Ast::new(BytePos(0));
        let span = Span::default();
        let mut current = ast.add_node(NodeBuilder {
            kind: NodeKind::Int,
            span,
            children: vec![],
        });
        for _ in 0..(MAX_AST_VISITOR_DEPTH + 64) {
            current = ast.add_node(NodeBuilder {
                kind: NodeKind::Negative,
                span,
                children: vec![Child::Single(current)],
            });
        }
        let source_map = SourceMap::new(FilePathMapping::empty());
        let mut sexp = SExpressionVisitor;
        let rendered = visit_ast(&mut sexp, &ast, current, &source_map);
        assert!(
            rendered.contains("(<depth limit exceeded>)"),
            "expected depth-limit marker in rendered output"
        );
    }
}
