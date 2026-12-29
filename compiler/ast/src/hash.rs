//! Stage 4 AST-level semantic hashing: strips whitespace, comments, and absolute `BytePos`,
//! splitting every top-level item into `HeaderAstHash` and `BodyAstHash`.
use crate::sha256::{Sha256, hex_encode};
use crate::{Ast, NodeIndex, NodeKind, Symbol};
use rustc_span::DUMMY_SP;
use std::fmt;

/// Deterministic Stage 4 semantic hash of a single top-level AST item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AstItemHash {
    pub item_index: usize,
    pub node: NodeIndex,
    pub header_hash: [u8; 32],
    pub body_hash: [u8; 32],
    pub item_kind: NodeKind,
    pub name: Option<Symbol>,
}

impl fmt::Display for AstItemHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(ast-item-hash (index {}) (node {}) (kind {}) (name ",
            self.item_index, self.node, self.item_kind
        )?;
        match self.name {
            Some(sym) => write!(f, "\"{}\"", escape_sexp_str(sym.as_str()))?,
            None => f.write_str("none")?,
        }
        write!(
            f,
            ") (header \"{}\") (body \"{}\"))",
            hex_encode(&self.header_hash),
            hex_encode(&self.body_hash)
        )
    }
}

/// Deterministic Stage 4 semantic hashes for all top-level items in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AstFileHashes {
    pub items: Vec<AstItemHash>,
    pub file_header_hash: [u8; 32],
    pub file_body_hash: [u8; 32],
}

impl fmt::Display for AstFileHashes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(ast-file-hashes (file-header \"{}\") (file-body \"{}\") (items",
            hex_encode(&self.file_header_hash),
            hex_encode(&self.file_body_hash)
        )?;
        for item in &self.items {
            write!(f, " {item}")?;
        }
        f.write_str("))")
    }
}

fn escape_sexp_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Compute Stage 4 header/body semantic hashes for every top-level item in `ast`.
///
/// Strictly ignores whitespace, comments, `NodeIndex` arena layout, and absolute `BytePos`.
pub fn hash_file_ast(ast: &Ast, src: &str) -> AstFileHashes {
    let mut items = Vec::new();
    let mut file_header = Sha256::new();
    file_header.update_str("flurry.ast.file_header.v1");
    let mut file_body = Sha256::new();
    file_body.update_str("flurry.ast.file_body.v1");

    if ast.get_node_kind(ast.root) == Some(NodeKind::FileScope) {
        if let Some(&list_handle) = ast.get_children(ast.root).first() {
            if let Some(top_nodes) = ast.get_multi_child_slice(list_handle) {
                file_header.update_u64(top_nodes.len() as u64);
                file_body.update_u64(top_nodes.len() as u64);
                for (item_index, &node) in top_nodes.iter().enumerate() {
                    let item_hash = hash_item_ast(ast, node, item_index, src);
                    file_header.update(&item_hash.header_hash);
                    file_body.update(&item_hash.body_hash);
                    items.push(item_hash);
                }
            }
        }
    }

    AstFileHashes {
        items,
        file_header_hash: file_header.finalize(),
        file_body_hash: file_body.finalize(),
    }
}

/// Compute Stage 4 header/body semantic hash for a single top-level item node.
pub fn hash_item_ast(ast: &Ast, item_node: NodeIndex, item_index: usize, src: &str) -> AstItemHash {
    let mut header = Sha256::new();
    header.update_str("flurry.ast.item_header.v1");
    let mut body = Sha256::new();
    body.update_str("flurry.ast.item_body.v1");

    let (item_kind, name) = hash_item_split(ast, item_node, src, &mut header, &mut body);

    AstItemHash {
        item_index,
        node: item_node,
        header_hash: header.finalize(),
        body_hash: body.finalize(),
        item_kind,
        name,
    }
}

/// Hash an item splitting its modifiers/signature/structure into `header` and its
/// executable/initializer body into `body`. Returns the unwrapped core `(NodeKind, Option<Symbol>)`.
fn hash_item_split(
    ast: &Ast,
    mut node: NodeIndex,
    src: &str,
    header: &mut Sha256,
    body: &mut Sha256,
) -> (NodeKind, Option<Symbol>) {
    // Peel and hash visibility / attribute / keyword-modifier wrappers into `header`.
    loop {
        let Some((kind, _, children)) = ast.get_node(node) else {
            header.update_str("invalid");
            return (NodeKind::Invalid, None);
        };
        match kind {
            NodeKind::Pub | NodeKind::Private if !children.is_empty() => {
                header.update_str("wrap");
                header.update_u32(kind as u32);
                node = children[0];
            }
            NodeKind::Attribute | NodeKind::AttributeSetTrue if children.len() == 2 => {
                header.update_str("wrap");
                header.update_u32(kind as u32);
                hash_subtree(ast, children[0], src, header);
                node = children[1];
            }
            _ => break,
        }
    }

    let Some((kind, _, children)) = ast.get_node(node) else {
        header.update_str("invalid");
        return (NodeKind::Invalid, None);
    };

    header.update_str("item");
    header.update_u32(kind as u32);

    match kind {
        // 5-slot callables: (id, params_N, return_type, clauses_N, body)
        NodeKind::Function
        | NodeKind::NormalFormHeadDef
        | NodeKind::CaseDef
        | NodeKind::DeriverDef
        | NodeKind::FunctionTemplateInstanceWithParams => {
            let id = children[0];
            let params_list = children[1];
            let ret_ty = children[2];
            let clauses_list = children[3];
            let body_node = children[4];

            hash_subtree(ast, id, src, header);
            hash_list_slot(ast, params_list, src, header);
            hash_subtree(ast, ret_ty, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            header.update(&[u8::from(body_node != 0)]);

            body.update_str("fn-body");
            hash_subtree(ast, body_node, src, body);

            (kind, extract_id_symbol(ast, id, src))
        }

        // template fn ... -> recurse through inner function
        NodeKind::FunctionTemplateDef => {
            let inner = children[0];
            let (_, inner_name) = hash_item_split(ast, inner, src, header, body);
            (kind, inner_name)
        }

        // 3-slot template instances: (id, template_expr, body)
        NodeKind::FunctionTemplateInstance | NodeKind::TestTemplateInstance => {
            let id = children[0];
            let tmpl = children[1];
            let body_node = children[2];
            hash_subtree(ast, id, src, header);
            hash_subtree(ast, tmpl, src, header);
            header.update(&[u8::from(body_node != 0)]);

            body.update_str("instance-body");
            hash_subtree(ast, body_node, src, body);

            (kind, extract_id_symbol(ast, id, src))
        }

        // test id? block
        NodeKind::TestDef => {
            let id = children[0];
            let body_node = children[1];
            hash_subtree(ast, id, src, header);
            body.update_str("test-body");
            hash_subtree(ast, body_node, src, body);
            (kind, extract_id_symbol(ast, id, src))
        }

        // template test id clauses block
        NodeKind::TestTemplateDef => {
            let id = children[0];
            let clauses_list = children[1];
            let body_node = children[2];
            hash_subtree(ast, id, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            body.update_str("test-template-body");
            hash_subtree(ast, body_node, src, body);
            (kind, extract_id_symbol(ast, id, src))
        }

        // template where id { item, ... }
        NodeKind::WhereTemplateDef => {
            let id = children[0];
            let items_list = children[1];
            hash_subtree(ast, id, src, header);
            hash_list_slot(ast, items_list, src, header);
            (kind, extract_id_symbol(ast, id, src))
        }

        // const / static: (id, ty, init)
        NodeKind::ConstDef | NodeKind::StaticDef | NodeKind::StaticVarDef => {
            let id = children[0];
            let ty = children[1];
            let init = children[2];
            hash_subtree(ast, id, src, header);
            hash_subtree(ast, ty, src, header);
            header.update(&[u8::from(init != 0)]);
            body.update_str("init");
            hash_subtree(ast, init, src, body);
            (kind, extract_id_symbol(ast, id, src))
        }

        // assoc id<params>: ty (= default)? clauses?
        NodeKind::AssocDecl => {
            let id = children[0];
            let params_list = children[1];
            let ty = children[2];
            let default_expr = children[3];
            let clauses_list = children[4];
            hash_subtree(ast, id, src, header);
            hash_list_slot(ast, params_list, src, header);
            hash_subtree(ast, ty, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            header.update(&[u8::from(default_expr != 0)]);
            body.update_str("assoc-default");
            hash_subtree(ast, default_expr, src, body);
            (kind, extract_id_symbol(ast, id, src))
        }

        // Anonymous inherent impl / extend: (type_expr, clauses_N, body)
        NodeKind::ImplDef | NodeKind::ExtendDef => {
            let ty = children[0];
            let clauses_list = children[1];
            let block = children[2];
            hash_subtree(ast, ty, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            hash_container_body_split(ast, block, src, header, body);
            (kind, None)
        }

        // Named inherent impl: (name, type_expr, clauses_N, body)
        NodeKind::NamedImplDef => {
            let name_node = children[0];
            let ty = children[1];
            let clauses_list = children[2];
            let block = children[3];
            hash_subtree(ast, name_node, src, header);
            hash_subtree(ast, ty, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            hash_container_body_split(ast, block, src, header, body);
            (kind, extract_id_symbol(ast, name_node, src))
        }

        // Anonymous trait impl / extend: (trait_expr, type_expr, clauses_N, body)
        NodeKind::ImplTraitDef | NodeKind::NegImplTraitDef | NodeKind::ExtendTraitDef => {
            let trait_expr = children[0];
            let ty = children[1];
            let clauses_list = children[2];
            let block = children[3];
            hash_subtree(ast, trait_expr, src, header);
            hash_subtree(ast, ty, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            hash_container_body_split(ast, block, src, header, body);
            (kind, None)
        }

        // Named trait impl: (name, trait_expr, type_expr, clauses_N, body)
        NodeKind::NamedImplTraitDef => {
            let name_node = children[0];
            let trait_expr = children[1];
            let ty = children[2];
            let clauses_list = children[3];
            let block = children[4];
            hash_subtree(ast, name_node, src, header);
            hash_subtree(ast, trait_expr, src, header);
            hash_subtree(ast, ty, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            hash_container_body_split(ast, block, src, header, body);
            (kind, extract_id_symbol(ast, name_node, src))
        }

        // Trait: (id, super_trait, clauses_N, body)
        NodeKind::TraitDef => {
            let id = children[0];
            let super_trait = children[1];
            let clauses_list = children[2];
            let block = children[3];
            hash_subtree(ast, id, src, header);
            hash_subtree(ast, super_trait, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            hash_container_body_split(ast, block, src, header, body);
            (kind, extract_id_symbol(ast, id, src))
        }

        // ADTs / EffectEnum: (id, clauses_N, body)
        // Fields / variants / operations belong to the header; any nested method bodies split.
        NodeKind::StructDef | NodeKind::EnumDef | NodeKind::UnionDef | NodeKind::EffectEnumDef => {
            let id = children[0];
            let clauses_list = children[1];
            let block = children[2];
            hash_subtree(ast, id, src, header);
            hash_list_slot(ast, clauses_list, src, header);
            hash_container_body_split(ast, block, src, header, body);
            (kind, extract_id_symbol(ast, id, src))
        }

        // Inline module: (id, body)
        NodeKind::ModuleDef => {
            let id = children[0];
            let block = children[1];
            hash_subtree(ast, id, src, header);
            hash_container_body_split(ast, block, src, header, body);
            (kind, extract_id_symbol(ast, id, src))
        }

        // Pure header declarations (no executable body)
        NodeKind::TypealiasDef
        | NodeKind::NewtypeDef
        | NodeKind::AlgebraicEffect
        | NodeKind::ModStatement => {
            let id = children[0];
            hash_subtree(ast, node, src, header);
            (kind, extract_id_symbol(ast, id, src))
        }

        NodeKind::NamedDeriveDef => {
            let name_node = children[0];
            hash_subtree(ast, node, src, header);
            (kind, extract_id_symbol(ast, name_node, src))
        }

        NodeKind::DeriveDef | NodeKind::UseStatement | NodeKind::ImplUse => {
            hash_subtree(ast, node, src, header);
            (kind, None)
        }

        // Data-shape declarations inside struct/enum/union/impl blocks belong to header.
        NodeKind::StructField
        | NodeKind::PatternEnumVariant
        | NodeKind::ExprEnumVariant
        | NodeKind::TupleEnumVariant
        | NodeKind::StructEnumVariant
        | NodeKind::SubEnumEnumVariant
        | NodeKind::UnionVariant
        | NodeKind::Property
        | NodeKind::Configuration => {
            hash_subtree(ast, node, src, header);
            let name = children
                .first()
                .and_then(|&n| extract_id_symbol(ast, n, src));
            (kind, name)
        }

        // Local bindings at top-level or container level: pattern+type in header, init+else in body.
        NodeKind::LetDecl | NodeKind::VarDecl | NodeKind::ConstDecl => {
            hash_subtree(ast, children[0], src, header);
            hash_subtree(ast, children[1], src, header);
            body.update_str("decl-init");
            hash_subtree(ast, children[2], src, body);
            hash_subtree(ast, children[3], src, body);
            (kind, extract_id_symbol(ast, children[0], src))
        }

        // Any other statement / expression
        _ => {
            body.update_str("stmt");
            hash_subtree(ast, node, src, body);
            (kind, None)
        }
    }
}

fn hash_container_body_split(
    ast: &Ast,
    block_node: NodeIndex,
    src: &str,
    header: &mut Sha256,
    body: &mut Sha256,
) {
    if block_node == 0 {
        header.update_str("no-block");
        return;
    }
    if ast.get_node_kind(block_node) != Some(NodeKind::Block) {
        body.update_str("non-block-body");
        hash_subtree(ast, block_node, src, body);
        return;
    }
    let members = ast
        .get_children(block_node)
        .first()
        .and_then(|&list| ast.get_multi_child_slice(list))
        .unwrap_or(&[]);

    header.update_str("container-members");
    header.update_u64(members.len() as u64);
    body.update_str("container-bodies");
    body.update_u64(members.len() as u64);

    for &member in members {
        hash_item_split(ast, member, src, header, body);
    }
}

fn hash_list_slot(ast: &Ast, list_handle: NodeIndex, src: &str, hasher: &mut Sha256) {
    let elems = ast.get_multi_child_slice(list_handle).unwrap_or(&[]);
    hasher.update_str("list");
    hasher.update_u64(elems.len() as u64);
    for &elem in elems {
        hash_subtree(ast, elem, src, hasher);
    }
}

fn hash_subtree(ast: &Ast, node: NodeIndex, src: &str, hasher: &mut Sha256) {
    if node == 0 {
        hasher.update_str("absent");
        return;
    }
    let Some((kind, _, children)) = ast.get_node(node) else {
        hasher.update_str("invalid");
        return;
    };

    hasher.update_str("node");
    hasher.update_u32(kind as u32);

    match kind {
        NodeKind::Id => {
            if let Some(sym) = extract_id_symbol(ast, node, src) {
                hasher.update_str(sym.as_str());
            } else {
                hasher.update_str("<invalid-id>");
            }
        }
        NodeKind::Int
        | NodeKind::Real
        | NodeKind::Str
        | NodeKind::Char
        | NodeKind::Bool
        | NodeKind::TokenBufferToken
        | NodeKind::TokenBufferDollar => {
            hasher.update_str(node_source_slice(ast, node, src));
        }
        NodeKind::Symbol => {
            if let Some(&id_node) = children.first() {
                hash_subtree(ast, id_node, src, hasher);
            }
        }
        NodeKind::FnType => {
            if let Some(&flags) = children.first() {
                hasher.update_u32(flags);
            }
            if let Some(&params_list) = children.get(1) {
                hash_list_slot(ast, params_list, src, hasher);
            }
        }
        NodeKind::PostfixAdd
        | NodeKind::PostfixSub
        | NodeKind::PostfixMul
        | NodeKind::PostfixDiv
        | NodeKind::PostfixRem
        | NodeKind::PostfixLt
        | NodeKind::PostfixGt => {
            if let Some(&lhs) = children.first() {
                hash_subtree(ast, lhs, src, hasher);
            }
            if let Some(&rhs) = children.get(1) {
                hash_subtree(ast, rhs, src, hasher);
            }
            if let Some(&postfix_bits) = children.get(2) {
                hasher.update_u32(postfix_bits);
            }
        }
        _ => {
            let list_slots = kind.node_type().list_slots();
            hasher.update_u64(children.len() as u64);
            for (slot, &target) in children.iter().enumerate() {
                if list_slots.contains(&slot) {
                    hash_list_slot(ast, target, src, hasher);
                } else {
                    hash_subtree(ast, target, src, hasher);
                }
            }
        }
    }
}

fn extract_id_symbol(ast: &Ast, node: NodeIndex, src: &str) -> Option<Symbol> {
    if node == 0 || ast.get_node_kind(node) != Some(NodeKind::Id) {
        return None;
    }
    if let Some(sym) = ast.decode_id_symbol(node) {
        return Some(sym);
    }
    let slice = node_source_slice(ast, node, src);
    (!slice.is_empty()).then(|| Symbol::intern(slice))
}

fn node_source_slice<'a>(ast: &Ast, node: NodeIndex, src: &'a str) -> &'a str {
    let Some(span) = ast.get_span(node) else {
        return "";
    };
    if span == DUMMY_SP {
        return "";
    }
    let base = ast.file_byte_pos.0;
    let start = span.lo().0.saturating_sub(base) as usize;
    let end = span.hi().0.saturating_sub(base) as usize;
    src.get(start..end).map(str::trim).unwrap_or("")
}
