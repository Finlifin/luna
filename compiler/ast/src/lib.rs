use std::fmt::Display;

pub mod ast_visitor;
pub mod hash;
pub mod layout;
pub mod sha256;
pub mod span_map;

pub use hash::{AstFileHashes, AstItemHash, hash_file_ast, hash_item_ast};
pub use span_map::{
    RelativeSpan, SpanMap, TopLevelItemSpan, TopLevelSpanTable, is_delimiter_balanced,
};
pub use symbol::{OpPostfix, Symbol};

use rustc_span::{BytePos, SourceMap, Span};

/// Node index type, for future extensibility
pub type NodeIndex = u32;

#[derive(Debug, Clone)]
pub struct Ast {
    // 以下三个字段, 每一位元素对应一个节点
    // 节点的索引从 1 开始, 0 保留用于无效节点
    // 对于一个节点, 如 for i :: nodes[i] == Add(lhs, rhs), 则children[i] == lhs, children[i + 1] == rhs
    // 子节点也可能被映射为多个次子节点,
    // 如 for i :: nodes[i] == Function, 第二个子节点可能是一个参数列表,
    // 即 children[i + 1] == param_count_index, 则
    // children[param_count_index] == param_count, children[param_count_index + 1 .. param_count_index + param_count] == params
    pub nodes: Vec<NodeKind>,
    pub spans: Vec<Span>,
    pub children_start: Vec<NodeIndex>,
    /// Number of direct storage slots for each node (list handles count as one).
    pub children_len: Vec<NodeIndex>,

    pub children: Vec<NodeIndex>,

    pub root: NodeIndex, // 根节点索引

    pub file_byte_pos: BytePos,
}

impl Ast {
    pub fn new(file_byte_pos: BytePos) -> Self {
        let mut result = Ast {
            nodes: Vec::new(),
            spans: Vec::new(),
            children_start: Vec::new(),
            children_len: Vec::new(),
            children: Vec::new(),
            root: 0,
            file_byte_pos,
        };

        result.nodes.push(NodeKind::Invalid);
        result.spans.push(Span::default());
        result.children_start.push(0);
        result.children_len.push(0);
        result.children.push(0); // 添加一个无效的子节点索引
        result
    }

    pub fn add_node(&mut self, descriptor: NodeBuilder) -> NodeIndex {
        let children_indexes: Vec<_> = descriptor
            .children
            .iter()
            .map(|child| {
                match child {
                    Child::Single(child_index) => *child_index,
                    Child::Multiple(child_indices) => {
                        let len_index = self.children.len() as NodeIndex;
                        // 先存储子节点数量
                        self.children.push(child_indices.len() as NodeIndex);
                        // 然后存储所有子节点索引
                        self.children.extend_from_slice(&child_indices);
                        len_index
                    }
                }
            })
            .collect();

        let node_index = self.nodes.len() as NodeIndex;
        let children_start_pos = self.children.len() as NodeIndex;

        let children_len = children_indexes.len() as NodeIndex;
        self.children.extend(children_indexes);
        // 添加节点信息
        self.nodes.push(descriptor.kind);
        self.spans.push(descriptor.span);
        self.children_start.push(children_start_pos);
        self.children_len.push(children_len);
        node_index
    }

    /// Direct storage slots owned by this node. Multi-child slots contain
    /// handles decoded by get_multi_child_slice; flags remain raw values.
    /// Later arena allocations never become part of this slice.
    pub fn get_children(&self, node_index: NodeIndex) -> &[NodeIndex] {
        self.child_slots(node_index).unwrap_or(&[])
    }

    fn child_slots(&self, node_index: NodeIndex) -> Option<&[NodeIndex]> {
        self.get_node_kind(node_index)?;
        let index = node_index as usize;
        let start = *self.children_start.get(index)? as usize;
        let len = *self.children_len.get(index)? as usize;
        self.children.get(start..start.checked_add(len)?)
    }

    /// Query a non-sentinel node without indexing outside the arena.
    pub fn get_node_kind(&self, node_index: NodeIndex) -> Option<NodeKind> {
        (node_index != 0)
            .then(|| self.nodes.get(node_index as usize).copied())
            .flatten()
    }

    pub fn get_node(&self, node_index: NodeIndex) -> Option<(NodeKind, Span, &[NodeIndex])> {
        let kind = self.get_node_kind(node_index)?;
        let span = self.get_span(node_index)?;
        Some((kind, span, self.child_slots(node_index)?))
    }

    pub fn get_span(&self, node_index: NodeIndex) -> Option<Span> {
        self.get_node_kind(node_index)?;
        self.spans.get(node_index as usize).copied()
    }

    /// Decode the pre-interned [`Symbol`] stored inside a `NodeKind::Id` leaf.
    ///
    /// Returns `None` if `node_index` is not a `NodeKind::Id` or carries synthetic `(0, 0)` raw parts.
    pub fn decode_id_symbol(&self, node_index: NodeIndex) -> Option<Symbol> {
        let (kind, _, children) = self.get_node(node_index)?;
        if kind != NodeKind::Id || children.len() != 2 {
            return None;
        }
        let (hi, lo) = (children[0], children[1]);
        if hi == 0 && lo == 0 {
            return None;
        }
        // SAFETY: `NodeKind::Id` stores `(hi, lo)` produced by `Symbol::to_raw_parts`
        // during lexing/parsing in this process.
        Some(unsafe { Symbol::from_raw_parts(hi, lo) })
    }

    /// Decode the operator postfix stored in slot 2 of a `Postfix*` binary operator node,
    /// returning `OpPostfix::EMPTY` for plain `Add`/`Sub`/`Mul`/`Div`/`Mod`/`BoolLt`/`BoolGt`.
    pub fn decode_op_postfix(&self, node_index: NodeIndex) -> OpPostfix {
        let Some((kind, _, children)) = self.get_node(node_index) else {
            return OpPostfix::EMPTY;
        };
        if kind.is_postfix_binary() && children.len() == 3 {
            OpPostfix::from_u32(children[2])
        } else {
            OpPostfix::EMPTY
        }
    }

    /// Shift every non-dummy span in this AST so that it sits at `new_file_byte_pos`.
    pub fn rebase(&mut self, new_file_byte_pos: BytePos) {
        let old_base = i64::from(self.file_byte_pos.0);
        let new_base = i64::from(new_file_byte_pos.0);
        let delta = new_base - old_base;
        self.file_byte_pos = new_file_byte_pos;
        if delta == 0 {
            return;
        }
        for span in self.spans.iter_mut().skip(1) {
            if *span == rustc_span::DUMMY_SP {
                continue;
            }
            let lo = u32::try_from(i64::from(span.lo().0) + delta)
                .expect("rebased span lo out of u32 BytePos range");
            let hi = u32::try_from(i64::from(span.hi().0) + delta)
                .expect("rebased span hi out of u32 BytePos range");
            *span = Span::new(BytePos(lo), BytePos(hi));
        }
    }

    /// Deep-clone the AST subtree rooted at `src_node` from `self` into `dst`,
    /// shifting all non-dummy spans by `span_delta` bytes.
    pub fn clone_subtree_into(
        &self,
        src_node: NodeIndex,
        dst: &mut Ast,
        span_delta: i64,
    ) -> NodeIndex {
        if src_node == 0 {
            return 0;
        }
        let Some((kind, span, children)) = self.get_node(src_node) else {
            return 0;
        };
        let shifted_span = if span == rustc_span::DUMMY_SP || span_delta == 0 {
            span
        } else {
            let lo = u32::try_from(i64::from(span.lo().0) + span_delta)
                .expect("shifted span lo out of u32 BytePos range");
            let hi = u32::try_from(i64::from(span.hi().0) + span_delta)
                .expect("shifted span hi out of u32 BytePos range");
            Span::new(BytePos(lo), BytePos(hi))
        };

        if kind == NodeKind::Id {
            let mut builder = NodeBuilder::new(kind, shifted_span);
            for &word in children {
                builder = builder.add_single_child(word);
            }
            return builder.build(dst);
        }

        let list_slots = kind.node_type().list_slots();
        let mut cloned_children = Vec::with_capacity(children.len());
        for (slot, &target) in children.iter().enumerate() {
            if (kind == NodeKind::FnType && slot == 0) || (kind.is_postfix_binary() && slot == 2) {
                cloned_children.push(Child::Single(target));
            } else if list_slots.contains(&slot) {
                let slice = self.get_multi_child_slice(target).unwrap_or(&[]);
                let elems = slice
                    .iter()
                    .map(|&elem| self.clone_subtree_into(elem, dst, span_delta))
                    .collect();
                cloned_children.push(Child::Multiple(elems));
            } else if target == 0 {
                cloned_children.push(Child::Single(0));
            } else {
                cloned_children.push(Child::Single(
                    self.clone_subtree_into(target, dst, span_delta),
                ));
            }
        }

        NodeBuilder::new(kind, shifted_span)
            .with_children(cloned_children)
            .build(dst)
    }
}

pub struct NodeBuilder {
    kind: NodeKind,
    span: Span,
    children: Vec<Child>,
}

pub enum Child {
    Single(NodeIndex),        // 单个子节点
    Multiple(Vec<NodeIndex>), // 多个子节点
}

impl NodeBuilder {
    pub fn new(kind: NodeKind, span: Span) -> Self {
        NodeBuilder {
            kind,
            span,
            children: Vec::new(),
        }
    }

    pub fn add_single_child(mut self, child: NodeIndex) -> Self {
        self.children.push(Child::single(child));
        self
    }

    pub fn add_multiple_children(mut self, children: Vec<NodeIndex>) -> Self {
        self.children.push(Child::multiple(children));
        self
    }

    pub fn with_span(mut self, span: Span) -> Self {
        self.span = span;
        self
    }

    pub fn with_children(mut self, children: Vec<Child>) -> Self {
        self.children = children;
        self
    }

    pub fn with_node_kind(mut self, kind: NodeKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn build(self, ast: &mut Ast) -> NodeIndex {
        ast.add_node(self)
    }
}

impl Child {
    fn single(index: NodeIndex) -> Self {
        Child::Single(index)
    }

    fn multiple(indices: Vec<NodeIndex>) -> Self {
        Child::Multiple(indices)
    }
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Invalid = 0,

    Id,
    Str,
    /// Adjacent string leaves separated only by source whitespace.
    StringConcat,
    /// Comptime-interpolated string literal whose children are the parsed interpolated expressions.
    StringInterpolation,
    Int,
    Real,
    Char,
    Bool,
    /// The reserved bool type expression, distinct from true/false literals.
    Unit,
    Symbol,
    Wildcard, // _

    // exprs
    LiteralExtension,      // a, b
    Defer,                 // a: expression retained for instantiation
    RefinedType,           // a: requirement, b: base type
    QuoteExpr,             // a: runtime body, N: context substitutions
    QuotePattern,          // a: runtime pattern, N: output substitutions
    SpliceExpr,            // a: comptime operand, N: context substitutions
    SplicePattern,         // a: comptime operand, N: output substitutions
    CodeSubstitution,      // a: interface name, b: source binding name
    ContextualExprType,    // a: result type, N: ordered runtime bindings
    ContextualPatternType, // a: subject type, N: ordered success bindings
    CodeContextBinding,    // a: name, b: type

    ListOf,
    Tuple,
    Object,
    /// `{{ token_part* }}` macro token-buffer literal (children: MultiChildren of part nodes).
    TokenBuffer,
    /// Verbatim non-interpolated source token inside `{{ ... }}`.
    TokenBufferToken,
    /// `$id`, `$self`, `${expr}`, or `$(expr)` interpolation inside `{{ ... }}` (child: expr/id).
    TokenBufferInterp,
    /// Escaped `$$` inside `{{ ... }}`, emitting a single literal `$` token.
    TokenBufferDollar,
    Lambda, // a, b, N (return_type, body, params)

    BoolNot,  // a
    Negative, // a (prefix `-expr`)

    ErrorNew, // a

    SelfLower,
    SelfCap,
    Null,
    Undefined,

    EffectQualifiedType,       // a, b
    ErrorQualifiedType,        // a, b
    ReachabilityQualifiedType, // a, b
    ClosureQualifiedType,      // a, b (%context body_type)
    ClosureEnvironment,        // N environment bindings
    ClosureEnvironmentBinding, // name, type, optional source
    OptionalType,              // a
    TraitObjectType,           // a
    PointerType,               // a
    LiftType,                  // a (lift expr)
    ForallType,                // a, N (body_expr, params)
    ForType,                   // a, N (body_expr, params)
    // fn_type -> pure? comptime? inline? (unsafe|spec|verified)? fn(parameter_type*)
    // Children: flags_u32, N (modifier_flags, parameter_types)
    // flags_u32 is a raw u32 bitmask stored in the children slot (not a real node index).
    FnType,

    BoolForall, // a, N (body_expr, type_bound_params)
    BoolExists, // a, N (body_expr, type_bound_params)

    RangeFull,
    RangeTo,              // a
    RangeToInclusive,     // a
    RangeFrom,            // a
    RangeFromTo,          // a, b
    RangeFromToInclusive, // a, b

    Add,        // a, b
    Sub,        // a, b
    Mul,        // a, b
    Div,        // a, b
    Mod,        // a, b
    PostfixAdd, // a, b, postfix_u32
    PostfixSub, // a, b, postfix_u32
    PostfixMul, // a, b, postfix_u32
    PostfixDiv, // a, b, postfix_u32
    PostfixRem, // a, b, postfix_u32
    PostfixLt,  // a, b, postfix_u32
    PostfixGt,  // a, b, postfix_u32
    BoolEq,     // a, b
    BoolNotEq,   // a, b
    BoolAnd,     // a, b
    BoolOr,      // a, b
    BoolGt,      // a, b
    BoolGtEq,    // a, b
    BoolLt,      // a, b
    BoolLtEq,    // a, b
    BoolImplies, // a, b
    BoolMatches, // a, b

    Arrow, // a, b

    TypedWith,        // a, b
    Subtype,          // a, b (TODO: needs `<:` token)
    TraitBound,       // a, b
    FieldMethodBound, // TODO
    DeclarationBound, // TODO

    Projection,  // a, b (expr . id)
    TakeView,    // a, b (expr ' id)
    Pipe,        // a, b
    PipePrepend, // a, b

    Deref,              // a
    Refer,              // a
    Await,              // a
    HandlerApplication, // a, b
    TypeCast,           // a, b
    DynCast,            // a, b

    EffectElimination, // a, N
    ErrorElimination,  // a, N
    OptionElimination, // a, b
    EffectPropagation, // a
    ErrorPropagation,  // a
    OptionPropagation, // a

    Application,               // application -> expr(argument*), a, N
    IndexApplication,          // index_application -> expr[argument*], a, N
    ExtendedApplication,       // extended_application -> expr{(property|expr)*}, a, N
    NormalFormHeadApplication, // normal_form_head_application -> expr<argument*>, a, N

    PostMatch,    // a, N (expr match { case_arm* })
    PostLambda,   // a, b (expr do (lambda | block | expr))
    CaseArm,      // a, b
    ArmImport,    // a (use expr inside match)
    ConditionArm, // a, b
    CatchArm,     // a, b

    // statements
    // expr
    ExprStatement, // a
    // inline statement_expr
    InlineStatement, // a
    // expr = expr
    Assign, // a, b
    // expr += expr
    AddAssign, // a, b
    // expr -= expr
    SubAssign, // a, b
    // expr *= expr
    MulAssign, // a, b
    // expr /= expr
    DivAssign, // a, b
    RemAssign, // a, b
    // const pattern (: type)? = expr
    ConstDecl, // a, b, c, d
    // let pattern (: type)? = expr
    VarDecl, // pattern, type, init, else
    LetDecl, // pattern, type, init, else
    // return expr? (while expr)?
    ReturnStatement, // a, b
    // resume expr? (while expr)?
    ResumeStatement, // a, b
    // break label? (while expr)?
    BreakStatement, // a, b
    // continue label? (while expr)?
    ContinueStatement, // a, b
    // if condition block else?
    IfStatement, // a, b, c
    // if expr is pattern do block else?
    IfIsMatch, // a, b, c, d
    // if expr is do { branches }
    IfMatch, // a, N
    // when { condition branches }
    WhenStatement, // N
    // while (: label)? condition block
    WhileStatement, // a, b, c
    // while (: label)? expr is pattern do block
    WhileIsMatch, // a, b, c, d
    // while (: label)? expr is do { branches }
    WhileMatch, // a, b, N
    // for (: label)? pattern in expr block
    ForStatement, // a, b, c, d

    // patterns
    IfGuardPattern,                   // a, b
    AndIsPattern,                     // a, b, c
    HandlerBindPattern,               // a, b (pattern handles expr)
    AsBindPattern,                    // a, b
    OrPattern,                        // a, b
    ConcatPattern,                    // a ++ b
    OptionSomePattern,                // a
    ErrorOkPattern,                   // a
    ErrorPattern,                     // a
    RefPattern,                       // a (ref pattern)
    ApplicationPattern,               // application_pattern -> pattern(pattern*), a, N
    ExtendedApplicationPattern,       // extended_application_pattern -> pattern{...}, a, N
    NormalFormHeadApplicationPattern, // normal_form_head_application_pattern -> expr<type_pattern_argument*>, a, N
    ExprAsPattern,                    // a (< expr >)
    RangeToPattern,                   // a
    RangeToInclusivePattern,          // a
    RangeFromPattern,                 // a
    RangeFromToPattern,               // a, b
    RangeFromToInclusivePattern,      // a, b
    PropertyPattern,                  // a, b (id: pattern)
    ListRestPattern,                  // a (...id)
    StructRestPattern,                // ...
    StructPattern,                    // N
    ListPattern,                      // N
    TuplePattern,                     // N
    BitVecBinPattern,                 // N, segment...
    BitVecOctPattern,                 // N, segment...
    BitVecHexPattern,                 // N, segment...
    AsyncPattern,                     // a
    NotPattern,                       // a
    TypeBindPattern,                  // a

    // items
    // pure? comptime? inline? (unsafe|spec|verified|atomic)?
    //   fn id? ( params ) (-> return_type)? clauses? (block | = expr)
    Function, // a, N, b, N, c
    // pure comptime fn id<params> (-> return_type)? clauses? (block | = expr)
    NormalFormHeadDef, // a, N, b, N, c
    // async? inline? effect id (params) (-> return_type)? clauses?;
    AlgebraicEffect, // a, N, b, N, c (reserved body is always absent)
    // effect enum id clauses? { operation_signature* }
    EffectEnumDef, // a, N, b
    // (id :)? type_expr
    ResultWithId, // a, b

    // struct id clauses? { (property | struct_field | definition | statement)* }
    StructDef, // a, N, b
    // id : type (= default_expr)?
    StructField, // a, b, c

    // enum id clauses? { (property | enum_variant | definition | statement)* }
    EnumDef, // a, N, b
    // id: pattern
    PatternEnumVariant, // a, b
    // id = expr
    ExprEnumVariant, // a, b
    // id (expr*)
    TupleEnumVariant, // a, N
    // id { struct_field* }
    StructEnumVariant, // a, N
    // id.{ enum_variant* }
    SubEnumEnumVariant, // a, N

    // union id clauses? { (property | union_variant | definition | statement)* }
    UnionDef, // a, N, b
    // id : type
    UnionVariant, // a, b

    // trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
    TraitDef, // a, b, N, c
    // assoc id(<parameter*>)?: expr (= default)? clauses?
    AssocDecl, // a, N, b, c, N (id, params, type, default, clauses)
    // impl expr clauses? { (definition | statement)* }
    ImplDef, // a, N, b
    // impl:id expr clauses? { (definition | statement)* }
    NamedImplDef, // a, b, N, c (name, type, clauses, body)
    // impl expr for expr clauses? { (assoc_decl | definition | statement)* }
    ImplTraitDef, // a, b, N, c
    // impl:id expr for expr clauses? { (assoc_decl | definition | statement)* }
    NamedImplTraitDef, // a, b, c, N, d (name, trait, type, clauses, body)
    // extend expr clauses? { (definition | statement)* }
    ExtendDef, // a, N, b
    // extend expr for expr clauses? { (assoc_decl | definition | statement)* }
    ExtendTraitDef, // a, b, N, c
    // derive expr (',' expr)* ','? for expr clauses?
    DeriveDef, // N, a, N (traits, type, clauses)
    // derive:id expr for expr clauses?
    NamedDeriveDef, // a, b, c, N (name, trait, type, clauses)
    // derive fn id (parameter*)? for expr clauses? block
    DeriverDef, // a, N, b, N, c (name, inputs, trait, clauses, body)

    // case id (parameter*) (-> result)? clauses? block
    CaseDef, // a, N, b, N, c

    // typealias id(<parameter*>)? = expr
    TypealiasDef, // a, N, b
    // newtype id(<parameter*>)? = expr
    NewtypeDef, // a, N, b
    // const id (: expr)? = expr
    ConstDef, // a, b, c
    // static id : expr (= expr)?
    StaticDef, // a, b, c

    // mod id { (definition | statement)* }
    ModuleDef, // a, b
    // test id? block
    TestDef, // a, b
    // template test id clauses block
    TestTemplateDef, // a, N, b
    // template followed by a function declaration (including its modifiers).
    FunctionTemplateDef, // a
    // fn id use expr block (parameter list inherited from the template).
    FunctionTemplateInstance, // a, b, c
    // fn id(parameter*) use expr block; keep explicit empty parameters distinct.
    FunctionTemplateInstanceWithParams, // a, N, b, N(empty), c
    // test id use expr block
    TestTemplateInstance, // a, b, c

    // imports
    // mod id
    ModStatement, // a
    // use path
    UseStatement, // a
    // impl use path
    ImplUse, // a
    // path . id
    ProjectionPath, // a, b
    // path . { paths }
    ProjectionMultiPath, // a, N
    // path . *
    ProjectionAllPath, // a
    // . path
    SuperPath, // a
    // @ path
    PackagePath, // a
    // path as id
    PathAsBind,

    // clauses and verification related statements
    // asserts(: label_id)? expr
    Asserts, // a, b
    // assumes(: label_id)? expr
    Assumes, // a, b
    // axiom(: label_id)? expr
    Axiom, // a, b
    // invariant(: label_id)? expr
    Invariant, // a, b
    // decreases(: label_id)? expr
    Decreases, // a, b
    // outcomes (expr | outcome_case*)
    // child 0: unconditional effect expr (0 if conditional cases)
    // child 1: multi-child OutcomeCase list (empty if unconditional)
    Outcomes, // a, N
    // case (: label_id)? (expr | else) => expr
    // child 0: label_id (0 if absent)
    // child 1: condition expr (0 for `else`)
    // child 2: effect expr
    OutcomeCase, // a, b, c
    // requires(: label_id)? expr
    Requires, // a, b
    // ensures(: label_id)? expr
    Ensures, // a, b

    // id :- expr
    TraitBoundDeclClause, // a, b
    // id : expr
    TypeBoundDeclClause, // a, b
    // .id : expr = default
    OptionalDeclClause, // a, b, c
    // ...id : expr
    VarargDeclClause, // a, b
    // quote decl_clause
    QuoteDeclClause, // a
    // id
    TypeDeclClause,

    // parameters
    // .decl_clause in a function type (no runtime default expression)
    OptionalTypeParam, // a
    // .id : expr = expr
    OptionalParam, // a, b, c
    // id : expr
    TypeBoundParam, // a, b
    // id :- expr, gonna be deprecated
    TraitBoundParam, // a, b
    // self
    SelfParam,
    // *self
    SelfRefParam,
    // itself
    ItselfParam,
    // *itself
    ItselfRefParam,
    // ...id : expr
    VarargParam, // a, b
    // comptime parameter
    ComptimeParam, // a
    // error parameter
    ErrorParam, // a
    // catch parameter
    CatchParam, // a
    // lambda parameter
    LambdaParam, // a
    // implicit parameter
    ImplicitParam, // a
    // quote parameter
    QuoteParam, // a
    // assoc parameter_type
    AssocParam, // a
    // ^expr parameter
    AttrParam, // a, b (attr_expr, inner_param)
    // case pattern (quote fn match arm parameter)
    CaseParam, // a

    // blocks
    // { (items | statements | ...)* }
    Block, // N
    // atomic(id*) { statement* }
    AtomicBlock, // a, N (body, resource identifiers)
    // do { statement* }
    DoBlock, // a
    // async { statement* }
    AsyncBlock, // a
    // unsafe { statement* }
    UnsafeBlock, // a
    // comptime { statement* }
    ComptimeBlock, // a

    // others
    FileScope, // N
    // pub term
    Pub, // a
    // private term
    Private, // a
    // ^expr definition
    Attribute, // a, b
    // keyword modifier -> AttributeSetTrue("flurry_kw_...", definition)
    AttributeSetTrue, // a, b
    // property -> id: expr
    Property, // a, b
    // configuration -> .id expr (metadata of the containing definition)
    Configuration, // a, b
    // optional_arg -> .id = expr
    OptionalArg, // a, b
    // extend_arg -> ... expr
    ExpandArg, // a
}

// FnType modifier flags (packed into a u32 stored as children[0]).
pub const FN_MOD_PURE: u32 = 1 << 0;

pub const FN_MOD_COMPTIME: u32 = 1 << 1;

pub const FN_MOD_INLINE: u32 = 1 << 2;

pub const FN_MOD_UNSAFE: u32 = 1 << 3;

pub const FN_MOD_SPEC: u32 = 1 << 4;

pub const FN_MOD_VERIFIED: u32 = 1 << 5;

// Angle-bracket inputs distinguish an opaque normal-form callable type.
pub const FN_MOD_NORMAL_FORM: u32 = 1 << 6;

pub const FN_MOD_ATOMIC: u32 = 1 << 7; // only for function definitions, not fn_type

pub fn fn_mod_flags_to_string(flags: u32) -> String {
    let mut parts = Vec::new();
    if flags & FN_MOD_PURE != 0 {
        parts.push("pure");
    }
    if flags & FN_MOD_COMPTIME != 0 {
        parts.push("comptime");
    }
    if flags & FN_MOD_INLINE != 0 {
        parts.push("inline");
    }
    if flags & FN_MOD_UNSAFE != 0 {
        parts.push("unsafe");
    }
    if flags & FN_MOD_SPEC != 0 {
        parts.push("spec");
    }
    if flags & FN_MOD_VERIFIED != 0 {
        parts.push("verified");
    }
    if flags & FN_MOD_ATOMIC != 0 {
        parts.push("atomic");
    }
    if flags & FN_MOD_NORMAL_FORM != 0 {
        parts.push("normal-form");
    }
    parts.join(" ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    // No children
    NoChild,
    // Single child: a
    SingleChild,
    // Two children: a, b
    DoubleChildren,
    // Three children: a, b, c
    TripleChildren,
    // Four children: a, b, c, d
    QuadrupleChildren,
    // Multiple children: N
    MultiChildren,
    // Single child with multi children: a, N
    SingleWithMultiChildren,
    // Two children with multi children: a, b, N
    DoubleWithMultiChildren,
    // Three children with multi children: a, b, c, N
    TripleWithMultiChildren,

    // Complex patterns for specific node types
    // Function definitions: a, N, b, N, c (id, params, return_type, clauses, body)
    FunctionDefChildren,
    // Normal form / Case definitions: a, N, b, N, c (id, params, return_type, clauses, body)
    NormalFormHeadDefChildren,
    // Effect definitions: a, N, b, N, c (id, params, return_type, clauses, body)
    AlgebraicEffectChildren,
    // Struct/Enum/Union definitions: a, N, b (id, clauses, body)
    TypeDefChildren,
    // Trait definitions: a, b, N, c (id, super_trait, clauses, body)
    TraitDefChildren,
    // Impl trait definitions: a, b, N, c (trait, type, clauses, body)
    ImplTraitDefChildren,
    // Named inherent impl definitions: a, b, N, c (name, type, clauses, body)
    NamedImplDefChildren,
    // Named trait impl definitions: a, b, c, N, d (name, trait, type, clauses, body)
    NamedImplTraitDefChildren,
    // Extend trait definitions: a, b, N, c (trait, type, clauses, body)
    ExtendTraitDefChildren,
    // Derive definitions: N, a, N (traits, type, clauses)
    DeriveDefChildren,
    // Type alias/newtype/const_def: a, N, b (id, type_params, type) or (id, type, init)
    TypeAliasChildren,
    // Assoc decl: a, N, b, c, N (id, params, type, default, clauses)
    AssocDeclChildren,
    // FnType: flags_u32, N (modifier_flags, parameter_types)
    // flags_u32 is NOT a node index but a raw bitmask.
    FnTypeChildren,
    // Postfix binary operator: a, b, postfix_u32 (lhs, rhs, packed OpPostfix).
    // postfix_u32 is NOT a node index but a raw packed 4-byte ASCII postfix.
    PostfixBinaryChildren,
}

impl NodeKind {
    #[inline]
    pub const fn is_postfix_binary(self) -> bool {
        matches!(
            self,
            NodeKind::PostfixAdd
                | NodeKind::PostfixSub
                | NodeKind::PostfixMul
                | NodeKind::PostfixDiv
                | NodeKind::PostfixRem
                | NodeKind::PostfixLt
                | NodeKind::PostfixGt
        )
    }

    /// Convert a raw discriminant (`kind as u32`) back into [`NodeKind`].
    pub fn from_u32(raw: u32) -> Option<Self> {
        macro_rules! map_variants {
            ($($variant:ident),* $(,)?) => {{
                fn _assert_exhaustive(kind: NodeKind) {
                    match kind {
                        $(NodeKind::$variant => (),)*
                    }
                }
                match raw {
                    $(x if x == Self::$variant as u32 => Some(Self::$variant),)*
                    _ => None,
                }
            }};
        }
        map_variants!(
            Invalid,
            Id,
            Str,
            StringConcat,
            StringInterpolation,
            Int,
            Real,
            Char,
            Bool,
            Unit,
            Symbol,
            Wildcard,
            LiteralExtension,
            Defer,
            RefinedType,
            QuoteExpr,
            QuotePattern,
            SpliceExpr,
            SplicePattern,
            CodeSubstitution,
            ContextualExprType,
            ContextualPatternType,
            CodeContextBinding,
            ListOf,
            Tuple,
            Object,
            TokenBuffer,
            TokenBufferToken,
            TokenBufferInterp,
            TokenBufferDollar,
            Lambda,
            BoolNot,
            Negative,
            ErrorNew,
            SelfLower,
            SelfCap,
            Null,
            Undefined,
            EffectQualifiedType,
            ErrorQualifiedType,
            ReachabilityQualifiedType,
            ClosureQualifiedType,
            ClosureEnvironment,
            ClosureEnvironmentBinding,
            OptionalType,
            TraitObjectType,
            PointerType,
            LiftType,
            ForallType,
            ForType,
            FnType,
            BoolForall,
            BoolExists,
            RangeFull,
            RangeTo,
            RangeToInclusive,
            RangeFrom,
            RangeFromTo,
            RangeFromToInclusive,
            Add,
            Sub,
            Mul,
            Div,
            Mod,
            PostfixAdd,
            PostfixSub,
            PostfixMul,
            PostfixDiv,
            PostfixRem,
            PostfixLt,
            PostfixGt,
            BoolEq,
            BoolNotEq,
            BoolAnd,
            BoolOr,
            BoolGt,
            BoolGtEq,
            BoolLt,
            BoolLtEq,
            BoolImplies,
            BoolMatches,
            Arrow,
            TypedWith,
            Subtype,
            TraitBound,
            FieldMethodBound,
            DeclarationBound,
            Projection,
            TakeView,
            Pipe,
            PipePrepend,
            Deref,
            Refer,
            Await,
            HandlerApplication,
            TypeCast,
            DynCast,
            EffectElimination,
            ErrorElimination,
            OptionElimination,
            EffectPropagation,
            ErrorPropagation,
            OptionPropagation,
            Application,
            IndexApplication,
            ExtendedApplication,
            NormalFormHeadApplication,
            PostMatch,
            PostLambda,
            CaseArm,
            ConditionArm,
            CatchArm,
            ExprStatement,
            InlineStatement,
            Assign,
            AddAssign,
            SubAssign,
            MulAssign,
            DivAssign,
            RemAssign,
            ConstDecl,
            VarDecl,
            LetDecl,
            ReturnStatement,
            ResumeStatement,
            BreakStatement,
            ContinueStatement,
            IfStatement,
            IfIsMatch,
            IfMatch,
            WhenStatement,
            WhileStatement,
            WhileIsMatch,
            WhileMatch,
            ForStatement,
            IfGuardPattern,
            AndIsPattern,
            HandlerBindPattern,
            AsBindPattern,
            OrPattern,
            ConcatPattern,
            OptionSomePattern,
            ErrorOkPattern,
            ErrorPattern,
            RefPattern,
            ApplicationPattern,
            ExtendedApplicationPattern,
            NormalFormHeadApplicationPattern,
            ExprAsPattern,
            RangeToPattern,
            RangeToInclusivePattern,
            RangeFromPattern,
            RangeFromToPattern,
            RangeFromToInclusivePattern,
            PropertyPattern,
            ListRestPattern,
            StructRestPattern,
            StructPattern,
            ListPattern,
            TuplePattern,
            BitVecBinPattern,
            BitVecOctPattern,
            BitVecHexPattern,
            AsyncPattern,
            NotPattern,
            TypeBindPattern,
            Function,
            NormalFormHeadDef,
            AlgebraicEffect,
            EffectEnumDef,
            ResultWithId,
            StructDef,
            StructField,
            EnumDef,
            PatternEnumVariant,
            ExprEnumVariant,
            TupleEnumVariant,
            StructEnumVariant,
            SubEnumEnumVariant,
            UnionDef,
            UnionVariant,
            TraitDef,
            AssocDecl,
            ImplDef,
            NamedImplDef,
            ImplTraitDef,
            NamedImplTraitDef,
            ExtendDef,
            ExtendTraitDef,
            DeriveDef,
            NamedDeriveDef,
            DeriverDef,
            CaseDef,
            TypealiasDef,
            NewtypeDef,
            ConstDef,
            StaticDef,
            ModuleDef,
            TestDef,
            TestTemplateDef,
            FunctionTemplateDef,
            FunctionTemplateInstance,
            FunctionTemplateInstanceWithParams,
            TestTemplateInstance,
            ModStatement,
            UseStatement,
            ImplUse,
            ProjectionPath,
            ProjectionMultiPath,
            ProjectionAllPath,
            SuperPath,
            PackagePath,
            PathAsBind,
            Asserts,
            Assumes,
            Axiom,
            Invariant,
            Decreases,
            Outcomes,
            OutcomeCase,
            Requires,
            Ensures,
            TraitBoundDeclClause,
            TypeBoundDeclClause,
            OptionalDeclClause,
            VarargDeclClause,
            QuoteDeclClause,
            TypeDeclClause,
            OptionalTypeParam,
            OptionalParam,
            TypeBoundParam,
            TraitBoundParam,
            SelfParam,
            SelfRefParam,
            ItselfParam,
            ItselfRefParam,
            VarargParam,
            ComptimeParam,
            ErrorParam,
            CatchParam,
            LambdaParam,
            ImplicitParam,
            QuoteParam,
            CaseParam,
            ArmImport,
            AssocParam,
            AttrParam,
            Block,
            AtomicBlock,
            DoBlock,
            AsyncBlock,
            UnsafeBlock,
            ComptimeBlock,
            FileScope,
            Pub,
            Private,
            Attribute,
            AttributeSetTrue,
            Property,
            Configuration,
            OptionalArg,
            ExpandArg,
        )
    }

    pub fn node_type(&self) -> NodeType {
        use NodeKind::*;

        match self {
            // No children
            Invalid | Id | Str | Int | Real | Char | Bool | Unit | Symbol | Wildcard
            | SelfLower | SelfCap | Null | Undefined | SelfParam | SelfRefParam | ItselfParam
            | ItselfRefParam | RangeFull | StructRestPattern | TokenBufferToken
            | TokenBufferDollar => NodeType::NoChild,

            // Single child (a)
            TypeDeclClause
            | FunctionTemplateDef
            | Defer
            | BoolNot
            | Negative
            | ErrorNew
            | OptionalType
            | TraitObjectType
            | PointerType
            | LiftType
            | RangeTo
            | RangeToInclusive
            | RangeFrom
            | Deref
            | Refer
            | Await
            | EffectPropagation
            | ErrorPropagation
            | OptionPropagation
            | ExprStatement
            | InlineStatement
            | OptionSomePattern
            | ErrorOkPattern
            | ErrorPattern
            | RefPattern
            | ExprAsPattern
            | RangeToPattern
            | RangeToInclusivePattern
            | RangeFromPattern
            | ListRestPattern
            | AsyncPattern
            | NotPattern
            | TypeBindPattern
            | DoBlock
            | AsyncBlock
            | UnsafeBlock
            | ComptimeBlock
            | ComptimeParam
            | OptionalTypeParam
            | ErrorParam
            | CatchParam
            | LambdaParam
            | ImplicitParam
            | QuoteParam
            | AssocParam
            | QuoteDeclClause
            | CaseParam
            | ArmImport
            | ModStatement
            | UseStatement
            | ImplUse
            | ProjectionAllPath
            | SuperPath
            | PackagePath
            | Pub
            | Private
            | ExpandArg
            | TokenBufferInterp => NodeType::SingleChild,

            // Double children (a, b)
            LiteralExtension
            | CodeSubstitution
            | CodeContextBinding
            | EffectQualifiedType
            | ErrorQualifiedType
            | ReachabilityQualifiedType
            | ClosureQualifiedType
            | RangeFromTo
            | RangeFromToInclusive
            | Add
            | Sub
            | Mul
            | Div
            | Mod
            | BoolEq
            | BoolNotEq
            | BoolAnd
            | BoolOr
            | BoolGt
            | BoolGtEq
            | BoolLt
            | BoolLtEq
            | BoolImplies
            | BoolMatches
            | Arrow
            | TypedWith
            | Subtype
            | TraitBound
            | Projection
            | TypeBoundDeclClause
            | TakeView
            | Pipe
            | PipePrepend
            | HandlerApplication
            | TypeCast
            | RefinedType
            | DynCast
            | OptionElimination
            | PostLambda
            | Assign
            | AddAssign
            | SubAssign
            | MulAssign
            | DivAssign
            | RemAssign
            | CaseArm
            | ConditionArm
            | CatchArm
            | OrPattern
            | ConcatPattern
            | IfGuardPattern
            | HandlerBindPattern
            | AsBindPattern
            | RangeFromToPattern
            | RangeFromToInclusivePattern
            | PropertyPattern
            | PatternEnumVariant
            | ExprEnumVariant
            | VarargDeclClause
            | UnionVariant
            | TraitBoundDeclClause
            | ProjectionPath
            | PathAsBind
            | TypeBoundParam
            | TraitBoundParam
            | VarargParam
            | AttrParam
            | Property
            | Configuration
            | OptionalArg
            | ModuleDef
            | TestDef
            | Attribute
            | ReturnStatement
            | ResumeStatement
            | BreakStatement
            | ContinueStatement
            | ResultWithId
            | AttributeSetTrue
            | Asserts
            | Assumes
            | Axiom
            | Invariant
            | Decreases
            | Requires
            | Ensures => NodeType::DoubleChildren,

            // Triple children (a, b, c)
            ConstDef
            | StaticDef
            | TestTemplateInstance
            | FunctionTemplateInstance
            | IfStatement
            | WhileStatement
            | AndIsPattern
            | OptionalDeclClause
            | OptionalParam
            | StructField
            | ClosureEnvironmentBinding
            | OutcomeCase => NodeType::TripleChildren,

            // Quadruple children (a, b, c, d)
            LetDecl | VarDecl | ConstDecl | IfIsMatch | WhileIsMatch | ForStatement => {
                NodeType::QuadrupleChildren
            }

            // Multi children (N)
            StringConcat | StringInterpolation | ListOf | Tuple | Object | TokenBuffer
            | ClosureEnvironment | Block | StructPattern | ListPattern | TuplePattern
            | WhenStatement | BitVecBinPattern | BitVecOctPattern | BitVecHexPattern
            | FileScope => NodeType::MultiChildren,

            // Single with multi children (a, N)
            ForallType
            | AtomicBlock
            | ForType
            | BoolForall
            | BoolExists
            | EffectElimination
            | ErrorElimination
            | Application
            | IndexApplication
            | ExtendedApplication
            | NormalFormHeadApplication
            | PostMatch
            | ApplicationPattern
            | ExtendedApplicationPattern
            | NormalFormHeadApplicationPattern
            | IfMatch
            | TupleEnumVariant
            | StructEnumVariant
            | SubEnumEnumVariant => NodeType::SingleWithMultiChildren,

            // Double with multi children (a, b, N)
            Lambda | WhileMatch => NodeType::DoubleWithMultiChildren,

            // Complex children patterns
            Function | FunctionTemplateInstanceWithParams | DeriverDef => {
                NodeType::FunctionDefChildren
            } // a, N, b, N, c
            NormalFormHeadDef | CaseDef => NodeType::NormalFormHeadDefChildren, // a, N, b, N, c
            AlgebraicEffect => NodeType::AlgebraicEffectChildren,               // a, N, b, N, c
            StructDef | EnumDef | EffectEnumDef | UnionDef | ImplDef | ExtendDef
            | TestTemplateDef => NodeType::TypeDefChildren, // a, N, b
            TraitDef => NodeType::TraitDefChildren,                             // a, b, N, c
            ImplTraitDef => NodeType::ImplTraitDefChildren,                     // a, b, N, c
            NamedImplDef => NodeType::NamedImplDefChildren,                     // a, b, N, c
            NamedImplTraitDef => NodeType::NamedImplTraitDefChildren,           // a, b, c, N, d
            ExtendTraitDef => NodeType::ExtendTraitDefChildren,                 // a, b, N, c
            DeriveDef => NodeType::DeriveDefChildren,                           // N, a, N
            NamedDeriveDef => NodeType::TripleWithMultiChildren,                // a, b, c, N
            TypealiasDef | NewtypeDef => NodeType::TypeAliasChildren,           // a, N, b
            AssocDecl => NodeType::AssocDeclChildren,                           // a, N, b, c, N
            FnType => NodeType::FnTypeChildren, // flags_u32, N
            PostfixAdd | PostfixSub | PostfixMul | PostfixDiv | PostfixRem | PostfixLt
            | PostfixGt => NodeType::PostfixBinaryChildren, // lhs, rhs, postfix_u32
            ProjectionMultiPath
            | QuoteExpr
            | QuotePattern
            | SpliceExpr
            | SplicePattern
            | ContextualExprType
            | ContextualPatternType
            | Outcomes => NodeType::SingleWithMultiChildren, // a, N

            // TODO items
            FieldMethodBound | DeclarationBound => NodeType::SingleChild,
        }
    }
}

impl Ast {
    pub fn get_multi_child_slice(&self, slice_len_index: NodeIndex) -> Option<&[NodeIndex]> {
        if slice_len_index == 0 {
            return None;
        }
        let index = slice_len_index as usize;
        let count = *self.children.get(index)? as usize;
        let start = index.checked_add(1)?;
        let end = start.checked_add(count)?;
        self.children.get(start..end)
    }
}

impl Display for NodeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

/// Convert an AST `NodeKind` variant name to a snake_case symbol name for `meta.ast.SyntaxNode`.
pub fn node_kind_symbol_name(kind: NodeKind) -> String {
    let raw = format!("{kind:?}");
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len() + 4);
    for (idx, &ch) in chars.iter().enumerate() {
        if idx > 0 && ch.is_ascii_uppercase() {
            let prev = chars[idx - 1];
            let next_lower = chars.get(idx + 1).is_some_and(|c| c.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                out.push('_');
            }
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

impl Ast {
    pub fn source_content(&self, node_index: NodeIndex, source_map: &SourceMap) -> Option<String> {
        if node_index == 0 {
            return None;
        }
        if let Some(span) = self.get_span(node_index) {
            // let span = span.with_lo(self.start_pos + span.lo());
            let source_file = source_map.lookup_source_file(span.lo());
            if let Some(content) = &source_file.src {
                let byte_start = (span.lo().0 - source_file.start_pos.0) as usize;
                let byte_end = (span.hi().0 - source_file.start_pos.0) as usize;
                Some(content[byte_start..byte_end].trim().to_string())
            } else {
                eprintln!("Error: Source file content not available");
                None
            }
        } else {
            None
        }
    }

    // TODO: 记得改进unwarp
    pub fn dump_to_s_expression(&self, node_index: NodeIndex, source_map: &SourceMap) -> String {
        if node_index == 0 {
            return "(<invalid node>)".to_string();
        }
        if let Some(kind) = self.get_node_kind(node_index) {
            match kind.node_type() {
                NodeType::NoChild => {
                    let source_file =
                        source_map.lookup_source_file(self.get_span(node_index).unwrap().lo());

                    let source_content = match &source_file.src {
                        Some(content) => content.as_str(),
                        None => {
                            eprintln!("Error: Source file content not available");
                            return "<invalid source>".to_string();
                        }
                    };

                    let byte_start = (self.get_span(node_index).unwrap().lo().0
                        - source_file.start_pos.0) as usize;
                    let byte_end = (self.get_span(node_index).unwrap().hi().0
                        - source_file.start_pos.0) as usize;
                    let snippet = source_content[byte_start..byte_end].trim();
                    if matches!(
                        kind,
                        NodeKind::TokenBufferToken | NodeKind::TokenBufferDollar
                    ) {
                        format!("({} {:?})", kind, snippet)
                    } else {
                        format!("({} {})", kind, snippet)
                    }
                }
                NodeType::SingleChild => {
                    let children = self.get_children(node_index);
                    let child_index = children[0];
                    format!(
                        "({} {})",
                        kind,
                        self.dump_to_s_expression(child_index, source_map)
                    )
                }
                NodeType::DoubleChildren => {
                    let children = self.get_children(node_index);
                    format!(
                        "({} {} {})",
                        kind,
                        self.dump_to_s_expression(children[0], source_map),
                        self.dump_to_s_expression(children[1], source_map)
                    )
                }
                NodeType::TripleChildren => {
                    let children = self.get_children(node_index);
                    format!(
                        "({} {} {} {})",
                        kind,
                        self.dump_to_s_expression(children[0], source_map),
                        self.dump_to_s_expression(children[1], source_map),
                        self.dump_to_s_expression(children[2], source_map)
                    )
                }
                NodeType::QuadrupleChildren => {
                    let children = self.get_children(node_index);
                    format!(
                        "({} {} {} {} {})",
                        kind,
                        self.dump_to_s_expression(children[0], source_map),
                        self.dump_to_s_expression(children[1], source_map),
                        self.dump_to_s_expression(children[2], source_map),
                        self.dump_to_s_expression(children[3], source_map)
                    )
                }
                NodeType::MultiChildren => {
                    let elements = self.get_children(node_index)[0];
                    let child_nodes = self.get_multi_child_slice(elements).unwrap();
                    let children_str = child_nodes
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("({} {})", kind, children_str)
                }
                NodeType::SingleWithMultiChildren => {
                    let children = self.get_children(node_index);
                    let first_child = children[0];
                    let multi_children_node = children[1];
                    let multi_children = self.get_multi_child_slice(multi_children_node).unwrap();
                    let multi_children_str = multi_children
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!(
                        "({} {} {})",
                        kind,
                        self.dump_to_s_expression(first_child, source_map),
                        multi_children_str
                    )
                }
                NodeType::DoubleWithMultiChildren => {
                    let children = self.get_children(node_index);
                    let first_child = children[0];
                    let second_child = children[1];
                    let multi_children_node = children[2];
                    let multi_children = self.get_multi_child_slice(multi_children_node).unwrap();
                    let multi_children_str = multi_children
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!(
                        "({} {} {} {})",
                        kind,
                        self.dump_to_s_expression(first_child, source_map),
                        self.dump_to_s_expression(second_child, source_map),
                        multi_children_str
                    )
                }
                NodeType::TripleWithMultiChildren => {
                    let children = self.get_children(node_index);
                    let first_child = children[0];
                    let second_child = children[1];
                    let third_child = children[2];
                    let multi_children_node = children[3];
                    let multi_children = self.get_multi_child_slice(multi_children_node).unwrap();
                    let multi_children_str = multi_children
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!(
                        "({} {} {} {} {})",
                        kind,
                        self.dump_to_s_expression(first_child, source_map),
                        self.dump_to_s_expression(second_child, source_map),
                        self.dump_to_s_expression(third_child, source_map),
                        multi_children_str
                    )
                }

                // Complex children patterns
                NodeType::FunctionDefChildren => {
                    // a, N, b, N, c (id, params, return_type, clauses, body)
                    let children = self.get_children(node_index);
                    let id = children[0];
                    let params_node = children[1];
                    let return_type = children[2];
                    let clauses_node = children[3];
                    let body = children[4];

                    let params = self.get_multi_child_slice(params_node).unwrap();
                    let params_str = params
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} [{}] {} [{}] {})",
                        kind,
                        self.dump_to_s_expression(id, source_map),
                        params_str,
                        self.dump_to_s_expression(return_type, source_map),
                        clauses_str,
                        self.dump_to_s_expression(body, source_map)
                    )
                }

                NodeType::NormalFormHeadDefChildren => {
                    // a, N, b, N, c (id, type_params, return_type, clauses, body)
                    let children = self.get_children(node_index);
                    let id = children[0];
                    let type_params_node = children[1];
                    let return_type = children[2];
                    let clauses_node = children[3];
                    let body = children[4];

                    let type_params = self.get_multi_child_slice(type_params_node).unwrap();
                    let type_params_str = type_params
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} <{}> {} [{}] {})",
                        kind,
                        self.dump_to_s_expression(id, source_map),
                        type_params_str,
                        self.dump_to_s_expression(return_type, source_map),
                        clauses_str,
                        self.dump_to_s_expression(body, source_map)
                    )
                }

                NodeType::AlgebraicEffectChildren => {
                    // a, N, b, N, c (id, params, return_type, clauses, body)
                    let children = self.get_children(node_index);
                    let id = children[0];
                    let params_node = children[1];
                    let return_type = children[2];
                    let clauses_node = children[3];
                    let body = children[4];

                    let params = self.get_multi_child_slice(params_node).unwrap();
                    let params_str = params
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} [{}] {} [{}] {})",
                        kind,
                        self.dump_to_s_expression(id, source_map),
                        params_str,
                        self.dump_to_s_expression(return_type, source_map),
                        clauses_str,
                        self.dump_to_s_expression(body, source_map)
                    )
                }

                NodeType::TypeDefChildren => {
                    // a, N, b (id, clauses, body)
                    let children = self.get_children(node_index);
                    let id = children[0];
                    let clauses_node = children[1];
                    let body = children[2];

                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} [{}] {})",
                        kind,
                        self.dump_to_s_expression(id, source_map),
                        clauses_str,
                        self.dump_to_s_expression(body, source_map)
                    )
                }

                NodeType::TraitDefChildren => {
                    // a, b, N, c (id, super_trait, clauses, body)
                    let children = self.get_children(node_index);
                    let id = children[0];
                    let super_trait = children[1];
                    let clauses_node = children[2];
                    let body = children[3];

                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} {} [{}] {})",
                        kind,
                        self.dump_to_s_expression(id, source_map),
                        self.dump_to_s_expression(super_trait, source_map),
                        clauses_str,
                        self.dump_to_s_expression(body, source_map)
                    )
                }

                NodeType::ImplTraitDefChildren
                | NodeType::NamedImplDefChildren
                | NodeType::ExtendTraitDefChildren => {
                    // a, b, N, c (trait/name, type, clauses, body)
                    let children = self.get_children(node_index);
                    let first = children[0];
                    let second = children[1];
                    let clauses_node = children[2];
                    let body = children[3];

                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} {} [{}] {})",
                        kind,
                        self.dump_to_s_expression(first, source_map),
                        self.dump_to_s_expression(second, source_map),
                        clauses_str,
                        self.dump_to_s_expression(body, source_map)
                    )
                }

                NodeType::NamedImplTraitDefChildren => {
                    // a, b, c, N, d (name, trait, type, clauses, body)
                    let children = self.get_children(node_index);
                    let name = children[0];
                    let trait_expr = children[1];
                    let type_expr = children[2];
                    let clauses_node = children[3];
                    let body = children[4];

                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} {} {} [{}] {})",
                        kind,
                        self.dump_to_s_expression(name, source_map),
                        self.dump_to_s_expression(trait_expr, source_map),
                        self.dump_to_s_expression(type_expr, source_map),
                        clauses_str,
                        self.dump_to_s_expression(body, source_map)
                    )
                }

                NodeType::TypeAliasChildren => {
                    // a, N, b (id, type_params, type)
                    let children = self.get_children(node_index);
                    let id = children[0];
                    let type_params_node = children[1];
                    let type_expr = children[2];

                    let type_params = self.get_multi_child_slice(type_params_node).unwrap();
                    let type_params_str = type_params
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} <{}> {})",
                        kind,
                        self.dump_to_s_expression(id, source_map),
                        type_params_str,
                        self.dump_to_s_expression(type_expr, source_map)
                    )
                }

                NodeType::FnTypeChildren => {
                    // flags_u32, N (modifier_flags, parameter_types)
                    let children = self.get_children(node_index);
                    let flags = children[0]; // raw u32 bitmask, NOT a node index
                    let params_node = children[1];

                    let mods_str = fn_mod_flags_to_string(flags);
                    let params = self.get_multi_child_slice(params_node).unwrap();
                    let params_str = params
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    if !mods_str.is_empty() {
                        format!("(FnType [{}] [{}])", mods_str, params_str)
                    } else {
                        format!("(FnType [{}])", params_str)
                    }
                }

                NodeType::PostfixBinaryChildren => {
                    let children = self.get_children(node_index);
                    let lhs = self.dump_to_s_expression(children[0], source_map);
                    let rhs = self.dump_to_s_expression(children[1], source_map);
                    let postfix = OpPostfix::from_u32(children[2]);
                    format!("({:?} {:?} {} {})", kind, postfix.as_str(), lhs, rhs)
                }

                NodeType::DeriveDefChildren => {
                    // N, a, N (traits, type, clauses)
                    let children = self.get_children(node_index);
                    let traits_node = children[0];
                    let type_expr = children[1];
                    let clauses_node = children[2];

                    let traits = self.get_multi_child_slice(traits_node).unwrap();
                    let traits_str = traits
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} [{}] {} [{}])",
                        kind,
                        traits_str,
                        self.dump_to_s_expression(type_expr, source_map),
                        clauses_str
                    )
                }

                NodeType::AssocDeclChildren => {
                    // a, N, b, c, N (id, params, type, default, clauses)
                    let children = self.get_children(node_index);
                    let id = children[0];
                    let params_node = children[1];
                    let type_expr = children[2];
                    let default_expr = children[3];
                    let clauses_node = children[4];

                    let params = self.get_multi_child_slice(params_node).unwrap();
                    let params_str = params
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let clauses = self.get_multi_child_slice(clauses_node).unwrap();
                    let clauses_str = clauses
                        .iter()
                        .map(|&child_index| self.dump_to_s_expression(child_index, source_map))
                        .collect::<Vec<_>>()
                        .join(" ");

                    format!(
                        "({} {} <{}> {} {} [{}])",
                        kind,
                        self.dump_to_s_expression(id, source_map),
                        params_str,
                        self.dump_to_s_expression(type_expr, source_map),
                        self.dump_to_s_expression(default_expr, source_map),
                        clauses_str
                    )
                }
            }
        } else {
            format!("Invalid node index: {}", node_index)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_kind_from_u32_roundtrips_all_discriminants() {
        let max = NodeKind::ExpandArg as u32;
        for raw in 0..=max {
            let kind = NodeKind::from_u32(raw).expect("valid discriminant");
            assert_eq!(kind as u32, raw);
        }
        assert_eq!(NodeKind::from_u32(max + 1), None);
        assert_eq!(NodeKind::from_u32(u32::MAX), None);
    }

    #[test]
    fn ast_rebase_shifts_non_dummy_spans_forward_and_backward() {
        let mut ast = Ast::new(BytePos(100));
        let real_a =
            NodeBuilder::new(NodeKind::Null, Span::new(BytePos(105), BytePos(109))).build(&mut ast);
        let dummy = NodeBuilder::new(NodeKind::Wildcard, rustc_span::DUMMY_SP).build(&mut ast);
        let root = NodeBuilder::new(NodeKind::FileScope, Span::new(BytePos(100), BytePos(120)))
            .add_multiple_children(vec![real_a, dummy])
            .build(&mut ast);
        ast.root = root;

        ast.rebase(BytePos(500));
        assert_eq!(ast.file_byte_pos, BytePos(500));
        assert_eq!(ast.spans[0], rustc_span::DUMMY_SP);
        assert_eq!(
            ast.get_span(real_a),
            Some(Span::new(BytePos(505), BytePos(509)))
        );
        assert_eq!(ast.get_span(dummy), Some(rustc_span::DUMMY_SP));
        assert_eq!(
            ast.get_span(root),
            Some(Span::new(BytePos(500), BytePos(520)))
        );

        ast.rebase(BytePos(0));
        assert_eq!(ast.file_byte_pos, BytePos(0));
        assert_eq!(ast.spans[0], rustc_span::DUMMY_SP);
        assert_eq!(
            ast.get_span(real_a),
            Some(Span::new(BytePos(5), BytePos(9)))
        );
        assert_eq!(ast.get_span(dummy), Some(rustc_span::DUMMY_SP));
        assert_eq!(ast.get_span(root), Some(Span::new(BytePos(0), BytePos(20))));
    }
}
