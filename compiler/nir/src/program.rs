//! Owned typed expression trees with explicit declaration execution phases.
//! This stage preserves evaluation order;
//! it does not yet represent checked resource/effect obligations or executable IIR.
use crate::display::string;
use crate::types::ParameterSubstitution;
use crate::{DeclarationId, Term};
use std::fmt;
use std::sync::Arc;

mod definition_attributes;

pub use definition_attributes::{
    CallingConvention, DefinitionAttributes, EffectStackStrategy, EffectiveAttributeError,
    EffectiveAttributes,
    MemberAttributes, STABLE_SINCE_KEY, is_valid_semver,
};

mod formed_nominals;
mod observed_types;
mod published_definitions;

pub use formed_nominals::FormedNullaryNominals;
pub use observed_types::{ObservedAssociatedType, ObservedAssociatedTypes};
pub use published_definitions::PublishedDefinitions;

mod input_schedule;

pub use input_schedule::{
    CheckedInputSchedule, InputPath, InputSchedule, InputStep, TypeComponent, TypeProjections,
    check_lexical_type_inputs,
};

mod function;

pub use function::{
    DefinitionRegion, Function, FunctionDeclaration, IMPLICIT_RUNTIME_ENV_OWNER,
    IMPLICIT_RUNTIME_ENV_PACKAGE, RuntimeEnvParameter, implicit_runtime_env_ids,
    implicit_runtime_env_parameters,
};

mod predicate_shape;

pub use predicate_shape::{
    PredicateShapeError, checkable_predicate, is_spec_only_predicate,
    is_spec_only_predicate_in_package, is_spec_only_predicate_with_contracts,
    predicate_call_candidate,
};

mod layout_alignments;
mod memory;
mod safety;
mod volatile_storage;

pub use crate::match_plan::{
    ListObservationMode, ListViewOps, MatchPlan, MatchPlanKey, MatchPlans,
};
pub use layout_alignments::LayoutAlignments;
pub use memory::{
    AtomicMemoryEffectKind, ContractBoundary, MemoryRootKind, OutcomeCase, OutcomeContract,
    ReachabilityTarget,
};
pub use safety::{PredicateRole, SafetyContracts, SafetyLevel};
pub use volatile_storage::{VolatileNominal, VolatileStorage};

/// Explicit struct layout packing mode derived from `__flurry_packed_mode` or
/// the transitional `packed` attribute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackedMode {
    #[default]
    None,
    Byte,
    Bit,
}

impl PackedMode {
    pub const fn is_packed(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn is_byte(self) -> bool {
        matches!(self, Self::Byte)
    }

    pub const fn is_bit(self) -> bool {
        matches!(self, Self::Bit)
    }
}

impl fmt::Display for PackedMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::Byte => "byte",
            Self::Bit => "bit",
        })
    }
}

/// Relative selections of a writable bit view, in source order.
#[derive(Clone, Debug, PartialEq, Hash)]
pub enum BitSelection {
    Static {
        start: usize,
        end: usize,
    },
    Index(Box<Expr>),
    Window {
        start: Box<Expr>,
        end: Box<Expr>,
        width: usize,
    },
}

/// Expression-free selection shape shared by typed IR and bytecode admission.
#[derive(Clone, Debug)]
pub enum BitSelectionLayout<T> {
    Static { start: usize, end: usize },
    Index(T),
    Window { start: T, end: T, width: usize },
}

impl<T> BitSelectionLayout<T> {
    pub fn output_width(&self, input: usize) -> Option<usize> {
        match self {
            Self::Static { start, end } => (start <= end && *end <= input).then(|| end - start),
            Self::Index(_) => Some(1),
            Self::Window { width, .. } => (*width <= input).then_some(*width),
        }
    }

    pub fn inputs(&self) -> impl Iterator<Item = &T> {
        match self {
            Self::Static { .. } => [None, None],
            Self::Index(index) => [Some(index), None],
            Self::Window { start, end, .. } => [Some(start), Some(end)],
        }
        .into_iter()
        .flatten()
    }
}

impl<T: fmt::Display> fmt::Display for BitSelectionLayout<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static { start, end } => write!(f, "(static {start} {end})"),
            Self::Index(index) => write!(f, "(index {index})"),
            Self::Window { start, end, width } => {
                write!(f, "(window {start} {end} (width {width}))")
            }
        }
    }
}

impl BitSelection {
    pub fn expressions(&self) -> impl Iterator<Item = &Expr> {
        match self {
            Self::Static { .. } => [None, None],
            Self::Index(index) => [Some(index.as_ref()), None],
            Self::Window { start, end, .. } => [Some(start.as_ref()), Some(end.as_ref())],
        }
        .into_iter()
        .flatten()
    }

    pub fn expressions_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        match self {
            Self::Static { .. } => [None, None],
            Self::Index(index) => [Some(index.as_mut()), None],
            Self::Window { start, end, .. } => [Some(start.as_mut()), Some(end.as_mut())],
        }
        .into_iter()
        .flatten()
    }

    pub fn layout(&self) -> BitSelectionLayout<&Term> {
        match self {
            Self::Static { start, end } => BitSelectionLayout::Static {
                start: *start,
                end: *end,
            },
            Self::Index(index) => BitSelectionLayout::Index(&index.ty),
            Self::Window { start, end, width } => BitSelectionLayout::Window {
                start: &start.ty,
                end: &end.ty,
                width: *width,
            },
        }
    }

    pub fn output_width(&self, input: usize) -> Option<usize> {
        self.layout().output_width(input)
    }
}

impl fmt::Display for BitSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static { start, end } => write!(f, "(static (start {start}) (end {end}))"),
            Self::Index(index) => write!(f, "(index {index})"),
            Self::Window { start, end, width } => {
                write!(f, "(window (start {start}) (end {end}) (width {width}))")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalId {
    pub owner: u32,
    pub index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceRange {
    pub start: u32,
    pub end: u32,
}

impl SourceRange {
    /// Generated locations are IR identities, not offsets into a source file.
    /// Their origin and connection site live in the package's expansion table.
    pub fn generated(index: u32) -> Self {
        Self {
            start: u32::MAX,
            end: index,
        }
    }

    pub fn expansion_index(self) -> Option<u32> {
        (self.start == u32::MAX).then_some(self.end)
    }

    /// Recover a source location without erasing the generated IR identity.
    /// Missing entries and cycles are invalid provenance, not file offsets.
    pub fn original(self, expansions: &[ExpansionSource]) -> Option<Self> {
        let mut current = self;
        for _ in 0..=expansions.len() {
            match current.expansion_index() {
                Some(index) => current = expansions.get(index as usize)?.original,
                None => return (current.start <= current.end).then_some(current),
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExpansionSource {
    pub original: SourceRange,
    pub site: SourceRange,
}

impl fmt::Display for ExpansionSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(expansion-origin (original {}) (site {}))",
            self.original, self.site
        )
    }
}

/// Completed descriptions are data of domain Type, separate from identity terms.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DescriptionLiteral {
    Any,
    Refined(crate::refinements::Refinement),
    Application(crate::described_applications::DescribedApplication),
}

impl fmt::Display for DescriptionLiteral {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => f.write_str("(type-value (description any))"),
            Self::Refined(reference) => write!(f, "(type-value (description {reference}))"),
            Self::Application(app) => write!(f, "(type-value {app})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Literal {
    Description(DescriptionLiteral),
    PendingInteger {
        spelling: String,
        negative: bool,
    },
    /// Definition-side exact spelling; must form after type substitution.
    PendingFloat {
        spelling: String,
        negative: bool,
    },
    BitVec {
        width: usize,
        words: Vec<u32>,
    },
    Float16(u16),
    BFloat16(u16),
    Float32(u32),
    Float64(u64),
    SignedInteger(i128),
    UnsignedInteger(u128),
    Bool(bool),
    Char(char),
    String(String),
    Symbol(String),
    Integer(String),
    Float(String),
}

impl Literal {
    /// Check the intrinsic domain and fixed-integer range without evaluating
    /// or parsing a literal. Spelling and bit payload admission remain separate.
    pub fn has_primitive_type(&self, ty: &Term) -> bool {
        self.has_primitive_type_in(ty, None)
    }

    /// Target-dependent literal admission requires an explicit layout. This
    /// does not rewrite the literal's type to a fixed-width primitive.
    pub fn has_primitive_type_in(
        &self,
        ty: &Term,
        target: Option<crate::target::TargetData>,
    ) -> bool {
        use crate::Primitive as P;
        let Term::Primitive(domain) = ty else {
            return false;
        };
        let integer_layout = || match target {
            Some(target) => target.integer_layout(*domain),
            None => domain.fixed_integer_layout(),
        };
        match self {
            Self::PendingFloat { .. } | Self::PendingInteger { .. } => false,
            Self::Description(_) => *domain == P::Type,
            Self::Bool(_) => *domain == P::Bool,
            Self::Char(_) => *domain == P::Char,
            Self::String(_) => *domain == P::Str,
            Self::Symbol(_) => *domain == P::Symbol,
            Self::Integer(_) => *domain == P::Integer,
            Self::Float(_) => *domain == P::Float,
            Self::Float16(_) => *domain == P::F16,
            Self::BFloat16(_) => *domain == P::Bf16,
            Self::Float32(_) => *domain == P::F32,
            Self::Float64(_) => *domain == P::F64,
            Self::BitVec { width, .. } => *domain == P::BitVec(*width),
            Self::SignedInteger(value) => integer_layout().is_some_and(|(signed, width)| {
                signed
                    && comptime_runtime::machine::MachineInteger::from_signed(*value, width as u16)
                        .is_ok()
            }),
            Self::UnsignedInteger(value) => integer_layout().is_some_and(|(signed, width)| {
                !signed
                    && comptime_runtime::machine::MachineInteger::from_unsigned(
                        *value,
                        width as u16,
                    )
                    .is_ok()
            }),
        }
    }
}

/// A lexical preparation in source evaluation order followed by the checked
/// operand for each declaration slot. Temporaries are private to this scope.
#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub struct ClauseOperands {
    /// Source evidence conditional on reaching a slot's result. Executable
    /// consumers always read the operand; this map cannot supply a VM value.
    pub observations: std::collections::BTreeMap<usize, Term>,
    pub statements: Vec<Expr>,
    pub arguments: Vec<Expr>,
}

impl ClauseOperands {
    pub fn observed_argument(&self, slot: usize) -> Option<&Term> {
        match &self.arguments.get(slot)?.kind {
            ExprKind::TypeValue(value) | ExprKind::ComptimeValue(value) => Some(value),
            _ => self.observations.get(&slot),
        }
    }

    /// Dependency key conditional on producing all arguments. This never
    /// evaluates a producer or supplies an operand for execution.
    pub fn copy_observed_arguments(
        &self,
        fuel: &mut usize,
    ) -> Result<Option<Vec<Term>>, crate::copy_budget::CopyBudgetExhausted> {
        *fuel = fuel
            .checked_sub(self.arguments.len())
            .ok_or(crate::copy_budget::CopyBudgetExhausted::Steps)?;
        let mut observed = Vec::with_capacity(self.arguments.len());
        for slot in 0..self.arguments.len() {
            let Some(term) = self.observed_argument(slot) else {
                return Ok(None);
            };
            observed.push(crate::copy_budget::clone_term(term, fuel)?);
        }
        Ok(Some(observed))
    }

    pub fn expressions(&self) -> impl DoubleEndedIterator<Item = &Expr> {
        self.statements.iter().chain(&self.arguments)
    }

    pub(crate) fn expressions_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Expr> {
        self.statements.iter_mut().chain(&mut self.arguments)
    }
}

impl fmt::Display for ClauseOperands {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(clause-operands (statements")?;
        for statement in &self.statements {
            write!(f, " {statement}")?;
        }
        f.write_str(") (arguments")?;
        for argument in &self.arguments {
            write!(f, " {argument}")?;
        }
        f.write_str(") (observations")?;
        for (slot, identity) in &self.observations {
            write!(f, " (slot {slot} {identity})")?;
        }
        f.write_str("))")
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Expr {
    pub ty: Term,
    pub source: SourceRange,
    pub kind: ExprKind,
}

/// Invocation-local evaluation order and bindings for head inputs.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct NormalFormInputPlan {
    pub order: Vec<usize>,
    pub bindings: Vec<LocalId>,
    /// Producers of saved operands before the indicated position in `order`. Position
    /// `order.len()` preserves trailing empty packets as well.
    pub preparations: Vec<NormalFormPreparation>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct NormalFormPreparation {
    pub before: usize,
    pub expression: Expr,
}

impl NormalFormPreparation {
    /// Export the outer binding or the flat bindings unpacked from a tuple
    /// value or a formed normal type. Discard collected exports on failure.
    pub fn visit_bindings<E>(
        &self,
        charge: impl FnOnce(usize) -> Result<(), E>,
        mut visit: impl FnMut(LocalId),
    ) -> Result<bool, E> {
        match &self.expression.kind {
            ExprKind::Let { binding, .. } => {
                charge(1)?;
                visit(*binding);
            }
            ExprKind::LetPattern {
                pattern:
                    Pattern::Tuple(fields)
                    | Pattern::NormalForm {
                        arguments: fields, ..
                    },
                guard: None,
                otherwise: None,
                ..
            } => {
                charge(fields.len())?;
                for field in fields {
                    let Pattern::Binding { binding, inner } = field else {
                        return Ok(false);
                    };
                    if !matches!(inner.as_ref(), Pattern::Wild) {
                        return Ok(false);
                    }
                    visit(*binding);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl fmt::Display for NormalFormInputPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        InputSchedule::normal(Some(self)).fmt(f)
    }
}

/// Source evidence whose value is formed only after the input domain is available.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ContextualLiteral {
    Null,
    Unit,
    Symbol(String),
    Integer { spelling: String, negative: bool },
    Float { spelling: String, negative: bool },
}

impl ContextualLiteral {
    pub fn text_len(&self) -> usize {
        match self {
            Self::Null | Self::Unit => 0,
            Self::Symbol(name) => name.len(),
            Self::Integer { spelling, .. } | Self::Float { spelling, .. } => spelling.len(),
        }
    }

    fn kind_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Unit => "unit",
            Self::Symbol(_) => "symbol",
            Self::Integer { .. } => "integer",
            Self::Float { .. } => "float",
        }
    }

    fn fmt_argument(&self, source: SourceRange, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(contextual-{}-input (source {source})",
            self.kind_name()
        )?;
        match self {
            Self::Unit | Self::Null => {}
            Self::Symbol(name) => write!(f, " (name {})", crate::QuotedDisplay(name))?,
            Self::Integer { spelling, negative } | Self::Float { spelling, negative } => write!(
                f,
                " (negative {negative}) (spelling {})",
                crate::QuotedDisplay(spelling)
            )?,
        }
        f.write_str(")")
    }
}

impl fmt::Display for ContextualLiteral {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({}", self.kind_name())?;
        match self {
            Self::Unit | Self::Null => {}
            Self::Symbol(name) => write!(f, " {}", crate::QuotedDisplay(name))?,
            Self::Integer { spelling, negative } | Self::Float { spelling, negative } => write!(
                f,
                " {} (negative {negative})",
                crate::QuotedDisplay(spelling)
            )?,
        }
        f.write_str(")")
    }
}

/// A head input may need its earlier Type inputs before literal conversion.
#[derive(Clone, Debug, PartialEq, Hash)]
pub enum NormalFormArgument {
    /// Collect expressions into one contextual comptime list in source order.
    List {
        source: SourceRange,
        items: Vec<Self>,
    },
    Value(Expr),
    /// Expand a completed list of the collector's exact contextual list type.
    ListSpread(Expr),
    Literal {
        source: SourceRange,
        value: ContextualLiteral,
    },
    If {
        source: SourceRange,
        condition: Expr,
        then_input: Box<Self>,
        else_input: Box<Self>,
    },
    Block {
        source: SourceRange,
        statements: Vec<Expr>,
        result: Option<Box<Self>>,
    },
    Tuple {
        source: SourceRange,
        items: Vec<Self>,
    },
    Match {
        source: SourceRange,
        value: Expr,
        arms: Vec<NormalMatchArm>,
    },
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct NormalMatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: NormalFormArgument,
}

impl fmt::Display for NormalMatchArm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(contextual-match-arm (pattern {}) (guard", self.pattern)?;
        if let Some(guard) = &self.guard {
            write!(f, " {guard}")?;
        }
        write!(f, ") (body {}))", self.body)
    }
}

impl NormalFormArgument {
    /// A snapshot reads caller storage, but its annotation belongs to the
    /// lexical telescope. Other operand expressions run in the caller scope.
    pub fn is_lexical_snapshot(&self) -> bool {
        matches!(
            self,
            Self::Value(Expr {
                kind: ExprKind::Local(_),
                ..
            })
        )
    }

    pub fn integer(source: SourceRange, spelling: String, negative: bool) -> Self {
        Self::Literal {
            source,
            value: ContextualLiteral::Integer { spelling, negative },
        }
    }

    pub fn unit(source: SourceRange) -> Self {
        Self::Literal {
            source,
            value: ContextualLiteral::Unit,
        }
    }

    pub fn null(source: SourceRange) -> Self {
        Self::Literal {
            source,
            value: ContextualLiteral::Null,
        }
    }

    pub fn symbol(source: SourceRange, name: String) -> Self {
        Self::Literal {
            source,
            value: ContextualLiteral::Symbol(name),
        }
    }

    pub fn expression(&self) -> Option<&Expr> {
        match self {
            Self::ListSpread(value) | Self::Value(value) => Some(value),
            _ => None,
        }
    }

    pub fn expression_mut(&mut self) -> Option<&mut Expr> {
        match self {
            Self::ListSpread(value) | Self::Value(value) => Some(value),
            _ => None,
        }
    }

    pub fn expressions(&self) -> Vec<&Expr> {
        let mut pending = vec![self];
        let mut result = Vec::new();
        while let Some(input) = pending.pop() {
            match input {
                Self::ListSpread(value) | Self::Value(value) => result.push(value),
                Self::Literal { .. } => {}
                Self::If {
                    condition,
                    then_input,
                    else_input,
                    ..
                } => {
                    result.push(condition);
                    pending.push(else_input);
                    pending.push(then_input);
                }
                Self::List { items, .. } | Self::Tuple { items, .. } => {
                    pending.extend(items.iter().rev())
                }
                Self::Match { value, arms, .. } => {
                    result.push(value);
                    for arm in arms.iter().rev() {
                        if let Some(guard) = &arm.guard {
                            result.push(guard);
                        }
                        pending.push(&arm.body);
                    }
                }
                Self::Block {
                    statements,
                    result: tail,
                    ..
                } => {
                    result.extend(statements.iter());
                    if let Some(tail) = tail {
                        pending.push(tail);
                    }
                }
            }
        }
        result
    }

    pub fn expressions_mut(&mut self) -> Vec<&mut Expr> {
        let mut pending = vec![self];
        let mut result = Vec::new();
        while let Some(input) = pending.pop() {
            match input {
                Self::ListSpread(value) | Self::Value(value) => result.push(value),
                Self::Literal { .. } => {}
                Self::If {
                    condition,
                    then_input,
                    else_input,
                    ..
                } => {
                    result.push(condition);
                    pending.push(else_input);
                    pending.push(then_input);
                }
                Self::List { items, .. } | Self::Tuple { items, .. } => {
                    pending.extend(items.iter_mut().rev())
                }
                Self::Match { value, arms, .. } => {
                    result.push(value);
                    for arm in arms.iter_mut().rev() {
                        if let Some(guard) = &mut arm.guard {
                            result.push(guard);
                        }
                        pending.push(&mut arm.body);
                    }
                }
                Self::Block {
                    statements,
                    result: tail,
                    ..
                } => {
                    result.extend(statements.iter_mut());
                    if let Some(tail) = tail {
                        pending.push(tail);
                    }
                }
            }
        }
        result
    }

    pub fn patterns(&self) -> Vec<&Pattern> {
        let mut pending = vec![self];
        let mut patterns = Vec::new();
        while let Some(input) = pending.pop() {
            match input {
                Self::List { items, .. } | Self::Tuple { items, .. } => {
                    pending.extend(items.iter().rev())
                }
                Self::Match { arms, .. } => {
                    for arm in arms.iter().rev() {
                        patterns.push(&arm.pattern);
                        pending.push(&arm.body);
                    }
                }
                Self::If {
                    then_input,
                    else_input,
                    ..
                } => {
                    pending.push(else_input);
                    pending.push(then_input);
                }
                Self::Block {
                    result: Some(result),
                    ..
                } => pending.push(result),
                _ => {}
            }
        }
        patterns
    }

    pub fn patterns_mut(&mut self) -> Vec<&mut Pattern> {
        let mut pending = vec![self];
        let mut patterns = Vec::new();
        while let Some(input) = pending.pop() {
            match input {
                Self::List { items, .. } | Self::Tuple { items, .. } => {
                    pending.extend(items.iter_mut().rev())
                }
                Self::Match { arms, .. } => {
                    for arm in arms.iter_mut().rev() {
                        patterns.push(&mut arm.pattern);
                        pending.push(&mut arm.body);
                    }
                }
                Self::If {
                    then_input,
                    else_input,
                    ..
                } => {
                    pending.push(else_input);
                    pending.push(then_input);
                }
                Self::Block {
                    result: Some(result),
                    ..
                } => pending.push(result),
                _ => {}
            }
        }
        patterns
    }

    /// Whether an ordinary expression that this node executes unconditionally
    /// has no normal result. Contextual children own their own return checks.
    pub fn has_diverging_operand(&self) -> bool {
        let never = |expr: &Expr| expr.ty == Term::Primitive(crate::Primitive::Never);
        match self {
            Self::Value(expr) | Self::ListSpread(expr) => never(expr),
            Self::If { condition, .. } => never(condition),
            Self::Match { value, .. } => never(value),
            Self::Block { statements, .. } => statements.iter().any(never),
            Self::List { .. } | Self::Tuple { .. } | Self::Literal { .. } => false,
        }
    }

    pub fn is_diverging(&self) -> bool {
        // Each suspended fold stores the remaining siblings of one parent.
        // A sequence needs one diverging field; a choice needs every branch.
        enum Siblings<'a> {
            Fields(std::slice::Iter<'a, NormalFormArgument>),
            Arms(std::slice::Iter<'a, NormalMatchArm>),
            Otherwise(Option<&'a NormalFormArgument>),
        }
        let mut parents = Vec::new();
        let mut input = self;
        loop {
            let diverges = if input.has_diverging_operand() {
                true
            } else {
                match input {
                    Self::If {
                        then_input,
                        else_input,
                        ..
                    } => {
                        parents.push(Siblings::Otherwise(Some(else_input)));
                        input = then_input;
                        continue;
                    }
                    Self::List { items, .. } | Self::Tuple { items, .. } => {
                        if let Some((first, rest)) = items.split_first() {
                            parents.push(Siblings::Fields(rest.iter()));
                            input = first;
                            continue;
                        }
                        false
                    }
                    Self::Match { arms, .. } => {
                        if let Some((first, rest)) = arms.split_first() {
                            parents.push(Siblings::Arms(rest.iter()));
                            input = &first.body;
                            continue;
                        }
                        true
                    }
                    Self::Block {
                        result: Some(tail), ..
                    } => {
                        input = tail;
                        continue;
                    }
                    Self::Value(_)
                    | Self::ListSpread(_)
                    | Self::Literal { .. }
                    | Self::Block { result: None, .. } => false,
                }
            };
            loop {
                let Some(parent) = parents.last_mut() else {
                    return diverges;
                };
                let next = match parent {
                    Siblings::Fields(fields) if !diverges => fields.next(),
                    Siblings::Arms(arms) if diverges => arms.next().map(|arm| &arm.body),
                    Siblings::Otherwise(branch) if diverges => branch.take(),
                    _ => None,
                };
                if let Some(child) = next {
                    input = child;
                    break;
                }
                parents.pop();
            }
        }
    }

    pub fn source(&self) -> SourceRange {
        match self {
            Self::ListSpread(value) | Self::Value(value) => value.source,
            Self::Literal { source, .. }
            | Self::If { source, .. }
            | Self::Block { source, .. }
            | Self::List { source, .. }
            | Self::Tuple { source, .. }
            | Self::Match { source, .. } => *source,
        }
    }
}

impl fmt::Display for NormalFormArgument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ListSpread(value) => write!(f, "(contextual-list-spread {value})"),
            Self::Value(value) => write!(f, "{value}"),
            Self::If {
                source,
                condition,
                then_input,
                else_input,
            } => write!(
                f,
                "(contextual-if-input (source {source}) (condition {condition}) (then {then_input}) (else {else_input}))"
            ),
            Self::Block {
                source,
                statements,
                result,
            } => {
                write!(f, "(contextual-block-input (source {source}) (statements")?;
                for statement in statements {
                    write!(f, " {statement}")?;
                }
                f.write_str(") (result")?;
                if let Some(result) = result {
                    write!(f, " {result}")?;
                }
                f.write_str("))")
            }
            Self::List { source, items } => {
                write!(f, "(contextual-list-input (source {source}) (items")?;
                for item in items {
                    write!(f, " {item}")?;
                }
                f.write_str("))")
            }
            Self::Tuple { source, items } => {
                write!(f, "(contextual-tuple-input (source {source}) (items")?;
                for item in items {
                    write!(f, " {item}")?;
                }
                f.write_str("))")
            }
            Self::Match {
                source,
                value,
                arms,
            } => {
                write!(
                    f,
                    "(contextual-match-input (source {source}) (value {value}) (arms"
                )?;
                for arm in arms {
                    write!(f, " {arm}")?;
                }
                f.write_str("))")
            }
            Self::Literal { source, value } => value.fmt_argument(*source, f),
        }
    }
}

/// Exact comptime Integer operations; fixed-width operators use their protocols.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntegerOp {
    Add,
    Subtract,
    Multiply,
    /// Explicit internal rounding rule; source operator selection is separate.
    DivideTrunc,
    RemainderTrunc,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

impl IntegerOp {
    /// Canonical scalar evaluation shared by interpretation and static identity
    /// recovery. Never proves a type relation or reduces an opaque head.
    pub fn evaluate(
        self,
        left: &comptime_runtime::Integer,
        right: &comptime_runtime::Integer,
        budget: &mut comptime_runtime::Budget,
    ) -> Result<Term, comptime_runtime::Error> {
        Ok(match self {
            Self::Add => Term::Integer(left.add(right, budget)?),
            Self::Subtract => Term::Integer(left.subtract(right, budget)?),
            Self::Multiply => Term::Integer(left.multiply(right, budget)?),
            Self::DivideTrunc => Term::Integer(left.div_rem_trunc(right, budget)?.0),
            Self::RemainderTrunc => Term::Integer(left.div_rem_trunc(right, budget)?.1),
            _ => {
                let size = left.bit_len().max(right.bit_len()).div_ceil(32);
                if size > budget.max_limbs {
                    return Err(comptime_runtime::Error::SizeLimit);
                }
                budget.consume(size.saturating_add(1))?;
                let order = left.cmp(right);
                Term::Bool(match self {
                    Self::Equal => order.is_eq(),
                    Self::NotEqual => !order.is_eq(),
                    Self::Less => order.is_lt(),
                    Self::LessEqual => !order.is_gt(),
                    Self::Greater => order.is_gt(),
                    Self::GreaterEqual => !order.is_lt(),
                    _ => unreachable!(),
                })
            }
        })
    }

    pub fn is_comparison(self) -> bool {
        !matches!(
            self,
            Self::Add | Self::Subtract | Self::Multiply | Self::DivideTrunc | Self::RemainderTrunc
        )
    }
}

impl fmt::Display for IntegerOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Add => "add",
            Self::Subtract => "subtract",
            Self::Multiply => "multiply",
            Self::DivideTrunc => "divide-trunc",
            Self::RemainderTrunc => "remainder-trunc",
            Self::Equal => "equal",
            Self::NotEqual => "not-equal",
            Self::Less => "less",
            Self::LessEqual => "less-equal",
            Self::Greater => "greater",
            Self::GreaterEqual => "greater-equal",
        })
    }
}

/// IEEE binary arithmetic; each node rounds at its operand precision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
}

impl FloatOp {
    pub fn evaluate_half(
        self,
        format: comptime_runtime::float16::Float16Format,
        left: u16,
        right: u16,
        budget: &mut comptime_runtime::Budget,
    ) -> Result<u16, comptime_runtime::Error> {
        use comptime_runtime::float16::Float16Op as Op;
        format.arithmetic(
            match self {
                Self::Add => Op::Add,
                Self::Subtract => Op::Subtract,
                Self::Multiply => Op::Multiply,
                Self::Divide => Op::Divide,
                Self::Remainder => Op::Remainder,
            },
            left,
            right,
            budget,
        )
    }

    pub fn evaluate_f32(self, left: u32, right: u32) -> u32 {
        let (left, right) = (f32::from_bits(left), f32::from_bits(right));
        let value = match self {
            Self::Add => left + right,
            Self::Subtract => left - right,
            Self::Multiply => left * right,
            Self::Divide => left / right,
            Self::Remainder => left % right,
        };
        // Do not expose host-selected NaN payloads as invocation nondeterminism.
        if value.is_nan() {
            0x7fc00000
        } else {
            value.to_bits()
        }
    }

    pub fn evaluate_f64(self, left: u64, right: u64) -> u64 {
        let (left, right) = (f64::from_bits(left), f64::from_bits(right));
        let value = match self {
            Self::Add => left + right,
            Self::Subtract => left - right,
            Self::Multiply => left * right,
            Self::Divide => left / right,
            Self::Remainder => left % right,
        };
        if value.is_nan() {
            0x7ff8000000000000
        } else {
            value.to_bits()
        }
    }
}

impl fmt::Display for FloatOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Add => "add",
            Self::Subtract => "subtract",
            Self::Multiply => "multiply",
            Self::Divide => "divide",
            Self::Remainder => "remainder",
        })
    }
}

/// A checked operation branch group with its delivery ABI. `fallback` indexes the outer
/// allowed row when coverage is partial; it is not a continuation value.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct EffectHandler {
    pub operation: crate::effects::Operation,
    pub abi: crate::effects::Abi,
    pub signature: Term,
    pub arms: Vec<MatchArm>,
    pub fallback: Option<usize>,
}

impl fmt::Display for EffectHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(effect-handler {} (abi {}) (signature {}) (fallback",
            self.operation, self.abi, self.signature
        )?;
        if let Some(slot) = self.fallback {
            write!(f, " {slot}")?;
        }
        f.write_str(") (arms")?;
        for arm in &self.arms {
            write!(f, " {arm}")?;
        }
        f.write_str("))")
    }
}

/// Functional editing of ordered heterogeneous Objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectEditKind {
    Slice,
    Concat,
    Append,
    Replace,
    Remove,
}

impl fmt::Display for ObjectEditKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Concat => "concat",
            Self::Append => "append",
            Self::Replace => "replace",
            Self::Remove => "remove",
            Self::Slice => "slice",
        })
    }
}

/// Type formation only; target widths and value bounds are checked at invocation.
pub fn comptime_integer_conversion_valid(input: &Term, result: &Term) -> bool {
    use crate::Primitive;
    let integer = |ty: &Term| {
        matches!(ty, Term::Primitive(p)
        if *p == Primitive::Integer || p.fixed_integer_layout().is_some()
            || matches!(p, Primitive::Usize | Primitive::Isize))
    };
    integer(result) && (integer(input) || *input == Term::Primitive(Primitive::Never))
        || *input == Term::Primitive(Primitive::Never) && *result == *input
}

/// Type formation only; IEEE rounding and overflow bounds are checked at invocation.
pub fn comptime_float_conversion_valid(input: &Term, result: &Term) -> bool {
    use crate::Primitive;
    let target = |ty: &Term| {
        matches!(
            ty,
            Term::Primitive(
                Primitive::Float
                    | Primitive::F16
                    | Primitive::Bf16
                    | Primitive::F32
                    | Primitive::F64
            )
        )
    };
    let source = |ty: &Term| {
        matches!(
            ty,
            Term::Primitive(Primitive::Float | Primitive::Integer | Primitive::Never)
        )
    };
    target(result) && source(input)
        || *input == Term::Primitive(Primitive::Never) && *result == *input
}

/// The result width is fixed even when the input representation needs a target.
pub fn integer_representation_valid(input: &Term, result: &Term) -> bool {
    use crate::Primitive as P;
    match input {
        Term::Primitive(P::Never) => *result == Term::Primitive(P::Never),
        Term::Primitive(p)
            if p.fixed_integer_layout().is_some() || matches!(p, P::Usize | P::Isize) =>
        {
            *result == Term::Primitive(P::U128)
        }
        _ => false,
    }
}

/// Checked conversion between machine integer representations or `u32 -> char` returns `?Dst`.
pub fn try_integer_convert_valid(input: &Term, result: &Term) -> bool {
    use crate::Primitive as P;
    let is_machine = |p: &P| p.fixed_integer_layout().is_some() || matches!(p, P::Usize | P::Isize);
    match input {
        Term::Primitive(P::Never) => *result == Term::Primitive(P::Never),
        Term::Primitive(P::U32) if matches!(result, Term::Optional(inner) if **inner == Term::Primitive(P::Char)) => {
            true
        }
        Term::Primitive(src) if is_machine(src) => matches!(
            result,
            Term::Optional(inner) if matches!(inner.as_ref(), Term::Primitive(dst) if is_machine(dst))
        ),
        _ => false,
    }
}

/// Lossless value-preserving primitive conversion for `.as(Target)`.
pub fn primitive_convert_valid(
    input: &Term,
    result: &Term,
    target: Option<crate::target::TargetData>,
) -> bool {
    use crate::Primitive as P;
    let (Term::Primitive(src), Term::Primitive(dst)) = (input, result) else {
        return false;
    };
    if *src == P::Never {
        return *dst == P::Never;
    }
    if src == dst {
        return true;
    }
    let ptr_bits = target.map(|t| t.pointer_bits() as u32);
    let src_int_layout = |p: P| -> Option<(bool, u32)> {
        if let Some(layout) = p.fixed_integer_layout() {
            return Some(layout);
        }
        match p {
            P::Usize => ptr_bits.map(|w| (false, w)),
            P::Isize => ptr_bits.map(|w| (true, w)),
            _ => None,
        }
    };
    let dst_int_layout = |p: P| -> Option<(bool, u32)> {
        if let Some(layout) = p.fixed_integer_layout() {
            return Some(layout);
        }
        // Without explicit target, usize/isize are guaranteed at least 32-bit for widening into them.
        let min_ptr = ptr_bits.unwrap_or(32);
        match p {
            P::Usize => Some((false, min_ptr)),
            P::Isize => Some((true, min_ptr)),
            _ => None,
        }
    };
    let is_machine_int =
        |p: P| p.fixed_integer_layout().is_some() || matches!(p, P::Usize | P::Isize);
    match (*src, *dst) {
        // Bool -> any machine integer (false => 0, true => 1)
        (P::Bool, d) if is_machine_int(d) => true,
        // Char <-> unsigned integer (lossless Unicode scalar value)
        (P::Char, P::U32 | P::U64 | P::U128) => true,
        (P::Char, P::Usize) => ptr_bits.unwrap_or(32) >= 32,
        (P::U8, P::Char) => true,
        // Lossless float widening
        (P::F16 | P::Bf16, P::F32 | P::F64) | (P::F32, P::F64) => true,
        // Exact integer -> float (fits in significand without rounding)
        (P::U8 | P::I8 | P::U16 | P::I16, P::F32 | P::F64) | (P::U32 | P::I32, P::F64) => true,
        // Machine integer -> comptime arbitrary-precision Integer
        (s, P::Integer) if is_machine_int(s) => true,
        // Lossless machine integer widening
        (s, d) => {
            let (Some((s_signed, s_bits)), Some((d_signed, d_bits))) =
                (src_int_layout(s), dst_int_layout(d))
            else {
                return false;
            };
            match (s_signed, d_signed) {
                (false, false) | (true, true) => s_bits <= d_bits,
                (false, true) => s_bits < d_bits,
                (true, false) => false,
            }
        }
    }
}

/// UTF-8 byte observations, independent of target pointer width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextQueryKind {
    ByteLength,
    Byte,
    SymbolByteLength,
    SymbolByte,
    Slice,
    Concat,
    FromChar,
}

impl fmt::Display for TextQueryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ByteLength => "byte-length",
            Self::Byte => "byte",
            Self::SymbolByteLength => "symbol-byte-length",
            Self::SymbolByte => "symbol-byte",
            Self::Slice => "slice",
            Self::Concat => "concat",
            Self::FromChar => "from-char",
        })
    }
}

impl TextQueryKind {
    pub fn is_length(self) -> bool {
        matches!(self, Self::ByteLength | Self::SymbolByteLength)
    }

    pub fn is_symbol(self) -> bool {
        matches!(self, Self::SymbolByteLength | Self::SymbolByte)
    }

    pub fn is_comptime_only(self) -> bool {
        matches!(self, Self::Concat | Self::FromChar)
    }

    pub fn validate(self, packet: &Term, result: &Term) -> bool {
        use crate::Primitive as P;
        let Term::Tuple(inputs) = packet else {
            return false;
        };
        let expected_inputs: &[P] = match self {
            Self::ByteLength => &[P::Str],
            Self::Byte => &[P::Str, P::U64],
            Self::SymbolByteLength => &[P::Symbol],
            Self::SymbolByte => &[P::Symbol, P::U64],
            Self::Slice => &[P::Str, P::U64, P::U64],
            Self::Concat => &[P::Str, P::Str],
            Self::FromChar => &[P::Char],
        };
        if inputs.len() != expected_inputs.len()
            || inputs.iter().zip(expected_inputs).any(|(ty, expected)| {
                *ty != Term::Primitive(*expected) && *ty != Term::Primitive(P::Never)
            })
        {
            return false;
        }
        let expected = if inputs.contains(&Term::Primitive(P::Never)) {
            Term::Primitive(P::Never)
        } else {
            match self {
                Self::ByteLength | Self::SymbolByteLength => Term::Primitive(P::U64),
                Self::Byte | Self::SymbolByte => Term::Optional(Box::new(Term::Primitive(P::U8))),
                Self::Slice => Term::Optional(Box::new(Term::Primitive(P::Str))),
                Self::Concat | Self::FromChar => Term::Primitive(P::Str),
            }
        };
        *result == expected
    }
}

/// Ordered Object observations. Indexed queries use a checked argument packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectQueryKind {
    Length,
    Key,
    EntryType,
    Value,
    NamedValue,
}

impl fmt::Display for ObjectQueryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "length",
            Self::Key => "key",
            Self::EntryType => "entry-type",
            Self::Value => "value",
            Self::NamedValue => "named-value",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnumBitQuery {
    Width,
    BaseType,
    Masks,
    Values,
    Offsets,
}

impl fmt::Display for EnumBitQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Width => "width",
            Self::BaseType => "base-type",
            Self::Masks => "masks",
            Self::Values => "values",
            Self::Offsets => "offsets",
        })
    }
}

/// Enum structure and explicit encoding; order never synthesizes a discriminant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnumStructureQuery {
    GroupPaths,
    VariantPaths,
    Shapes,
    FieldNames,
    FieldTypes,
    SymbolValues,
    BitEncoding(EnumBitQuery),
}

impl fmt::Display for EnumStructureQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::BitEncoding(query) = self {
            return write!(f, "(bit-encoding {query})");
        }
        f.write_str(match self {
            Self::BitEncoding(_) => unreachable!(),
            Self::GroupPaths => "group-paths",
            Self::VariantPaths => "variant-paths",
            Self::Shapes => "shapes",
            Self::FieldNames => "field-names",
            Self::FieldTypes => "field-types",
            Self::SymbolValues => "symbol-values",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImplicitQueryKind {
    Caller,
    Module,
    Package,
    File,
    Line,
    SourceSpan,
}

impl fmt::Display for ImplicitQueryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Caller => "caller",
            Self::Module => "module",
            Self::Package => "package",
            Self::File => "file",
            Self::Line => "line",
            Self::SourceSpan => "source-span",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct DynCast {
    pub interface: InterfaceInstance,
    pub subject: Term,
    pub by_pointer: bool,
    pub value: Box<Expr>,
    pub env_arguments: Vec<Expr>,
    pub env_identities: Vec<Term>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct DynCall {
    pub interface: InterfaceInstance,
    pub member: DeclarationId,
    pub receiver: Box<Expr>,
    pub by_value_receiver: bool,
    pub arguments: Vec<CallArgument>,
    pub parameter_bindings: Vec<LocalId>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum ExprKind {
    /// Preserve the entire operand as the payload of one new optional layer.
    OptionalPresent(Box<Expr>),
    /// Absence in the optional domain carried by Expr.ty.
    OptionalAbsent,
    /// Comptime construction of an optional Type from a Type-valued expression.
    OptionalType(Box<Expr>),
    /// Comptime construction of a `dyn Trait<args>` Type when arguments are symbolic.
    TraitObjectType {
        interface: DeclarationId,
        arguments: Vec<Expr>,
    },
    /// Encapsulate a pointer view (`by_pointer = true`) or owned value into `dyn Trait` / `%c dyn Trait`.
    DynCast(Box<DynCast>),
    /// Dynamic dispatch of a trait method on `dyn Trait` / `%c dyn Trait`.
    DynCall(Box<DynCall>),
    /// Explicit result construction/transport, independent of effect continuations.
    ErrorConvert {
        conversion: crate::error_results::Conversion,
        value: Box<Expr>,
    },
    /// Early delivery to the lexically enclosing direct handler branch.
    EffectResume(Box<Expr>),
    EffectHandle {
        computation: Box<Expr>,
        handlers: Vec<EffectHandler>,
        outer: Vec<crate::effects::Operation>,
    },
    /// Discharge the source computation's leading occurrences into slots of
    /// the enclosing allowed row. Instantiating a generic result can leave a
    /// residual computation; those later occurrences are not consumed here.
    EffectRun {
        computation: Box<Expr>,
        slots: Vec<usize>,
    },
    /// A body checked in an explicit allowed effect environment. Its outer
    /// type retains this row and the body's result (including bottom coercion).
    EffectComputation {
        effects: Vec<crate::effects::Operation>,
        body: Box<Expr>,
    },
    /// A typed request into the enclosing computation environment. The slot
    /// identifies one occurrence, not a runtime handler activation.
    EffectRequest {
        operation: crate::effects::Operation,
        abi: crate::effects::Abi,
        allowed_index: usize,
        signature: Box<Term>,
        arguments: Vec<Expr>,
    },
    /// A checked type identity, never an instruction to execute its head.
    TypeValue(Term),
    /// A captured comptime value. Invocation substitutes its declaration identity;
    /// reading it never invokes or unfolds a normal-form head.
    ComptimeValue(Term),
    /// A value expression still bound to the owning invocation telescope.
    /// Unlike ComptimeValue this is residual code, not a frozen payload. Input
    /// substitution must close it before runtime lowering or VM execution.
    StagedValue(Term),
    /// Origin-bound host metadata. Only the selected immutable descriptor is admitted.
    BuildMetadata {
        owner: u64,
        selector: Box<Expr>,
        entries: Vec<(String, u64, Option<Term>)>,
    },
    /// Ordered comptime construction of immutable meta.List<T> data.
    /// The expression type carries the trusted head and homogeneous element domain.
    TypeList(Vec<Expr>),
    /// Fixed-length homogeneous Array<T, N> literal construction.
    Array(Vec<Expr>),
    /// Checked comptime indexing of a compiler-bound meta.List<T> value.
    TypeListIndex(Box<Expr>, Box<Expr>),
    /// Length of a checked immutable comptime list.
    ListLength(Box<Expr>),
    /// Arity of a Tuple type, or null if non-Tuple.
    TupleLen(Box<Expr>),
    /// Element type at a Tuple index, or null if non-Tuple or out of bounds.
    TupleElem(Box<Expr>),
    /// Abort comptime compilation with a diagnostic message.
    CompileError(Box<Expr>),
    /// Emit a comptime diagnostic packet (level: u8, message: str, file: str, start: usize, end: usize).
    EmitDiagnostic(Box<Expr>),
    /// Conservative static stack-frame byte bound before delimited effect boundaries.
    BoundedStackBytes(Box<Expr>),
    NewtypeRepresentation(Box<Expr>),
    DefinitionAttributes(Box<Expr>),
    StructFieldTypes(Box<Expr>),
    StructFieldNames(Box<Expr>),
    RecordFieldTypes(Box<Expr>),
    RecordFieldNames(Box<Expr>),
    ReflectCallable(Box<Expr>),
    TypeId(Box<Expr>),
    TypeName(Box<Expr>),
    ImplicitQuery {
        kind: ImplicitQueryKind,
        operand: Box<Expr>,
    },
    TypeHasField {
        subject: Box<Expr>,
        field: Box<Expr>,
    },
    TypeFieldType {
        subject: Box<Expr>,
        field: Box<Expr>,
    },
    StructFieldType {
        subject: Box<Expr>,
        field: Box<Expr>,
    },
    VariantFieldType {
        subject: Box<Expr>,
        variant: Box<Expr>,
        field: Box<Expr>,
    },
    FieldPtr {
        pointer: Box<Expr>,
        field: Box<Expr>,
    },
    FieldValue {
        value: Box<Expr>,
        field: Box<Expr>,
    },
    ComptimeFieldEntry {
        value: Box<Expr>,
        field: Box<Expr>,
        ty: Box<Expr>,
    },
    NamedField {
        value: Box<Expr>,
        name: String,
    },
    ConstructStruct {
        fields: Box<Expr>,
    },
    ConstructEnum {
        variant: Box<Expr>,
        fields: Box<Expr>,
    },
    EnumVariantIndex(Box<Expr>),
    EnumVariantFieldPtr {
        pointer: Box<Expr>,
        variant: Box<Expr>,
        field: Box<Expr>,
    },
    TupleAppend {
        tuple: Box<Expr>,
        element: Box<Expr>,
    },
    StructFieldSpans(Box<Expr>),
    StructFieldAttributes(Box<Expr>),
    RecordFieldSpans(Box<Expr>),
    DeclarationSpan(Box<Expr>),
    EnumVariantSpans(Box<Expr>),
    EnumVariantAttributes(Box<Expr>),
    EnumVariantFieldSpans(Box<Expr>),
    ComptimeEnumVariantIndex(Box<Expr>),
    ComptimeEnumVariantFieldValues(Box<Expr>),
    /// Compiler-private packet: definition name, field names, field Types.
    BuildStruct(Box<Expr>),
    /// Compiler-private packet: definition name and representation Type.
    BuildNewtype(Box<Expr>),
    /// Private packet: name, groups, variants, shapes, field names, field Types,
    /// and optionally a Symbol encoding list or fixed-bit encoding packet.
    BuildEnum(Box<Expr>),
    EnumStructure {
        subject: Box<Expr>,
        query: EnumStructureQuery,
    },
    /// Evaluate and freeze clause operands before creating a comptime callable.
    /// The callable signature is already known; the packet retains input domains.
    /// A trait member declaration retains its origin: packet inputs are Self,
    /// interface inputs, then member inputs, and dispatch uses the trait contract.
    ComptimeFunctionInstance {
        declaration: DeclarationId,
        inputs: ClauseOperands,
    },
    /// Form a named comptime callable from source-ordered contextual operands.
    PlannedFunctionInstance {
        declaration: DeclarationId,
        arguments: Vec<NormalFormArgument>,
        plan: Option<NormalFormInputPlan>,
    },
    ObjectEdit {
        subject: Box<Expr>,
        operation: ObjectEditKind,
    },
    ObjectQuery {
        subject: Box<Expr>,
        query: ObjectQueryKind,
    },
    /// Ordered concatenation preserving the complete List<T> identity.
    ListConcat(Box<Expr>, Box<Expr>),
    /// A value selected by an interface member. Its declaration identity remains
    /// abstract until implementation evidence fixes the value; defaults are not facts.
    AssociatedValue {
        interface: InterfaceInstance,
        member: DeclarationId,
        subject: Term,
    },
    /// Intrinsic BitVec constructor with a concrete comptime Integer operand.
    BitVecType(Box<Expr>),
    /// Decide type equality only with positive equality/disequality evidence.
    TypeEqual(Box<Expr>, Box<Expr>),
    /// Decide closed or assumed type kind classification only with positive or negative proof.
    TypeKind {
        kind: crate::TypeKind,
        operand: Box<Expr>,
    },
    /// Decide closed or assumed outer type qualification (`is_optional`, `is_error`, etc.).
    TypeQualified {
        qualifier: crate::TypeQualifier,
        operand: Box<Expr>,
    },
    /// Decide whether a runtime-representable Type is size-dependent (`is_not_sized`).
    TypeNotSized {
        operand: Box<Expr>,
    },
    /// Query target-aware physical storage layout (`size_of`, `align_of`, `stride_of`,
    /// `bit_width_of`, `field_offset_of`) of a Type.
    TypeLayout {
        query: crate::TypeLayoutQuery,
        operand: Box<Expr>,
    },
    /// Builtin scalar equality, including IEEE floats; never type equality.
    ScalarEqual(Box<Expr>, Box<Expr>),
    /// Internal runtime dispatch comparison of validated staged callable
    /// identities. This does not expose function equality in source syntax.
    TemplateEqual(Box<Expr>, Box<Expr>),
    ScalarLessEqual(Box<Expr>, Box<Expr>),
    ScalarLess(Box<Expr>, Box<Expr>),
    ScalarGreater(Box<Expr>, Box<Expr>),
    ScalarGreaterEqual(Box<Expr>, Box<Expr>),
    NominalType {
        preparations: Vec<NormalFormPreparation>,
        /// Invocation-local input bindings, available to omitted defaults.
        bindings: Option<Vec<LocalId>>,
        /// Source evaluation order; None means declaration order.
        order: Option<Vec<usize>>,
        declaration: DeclarationId,
        arguments: Vec<NormalFormArgument>,
    },
    /// Bind the ordinary comptime inputs of a type, specialize the lexical body,
    /// and resume in the caller's environment. Each Value operand carries its
    /// declaration domain, including dependencies on other fresh slots.
    WithTypeInputs {
        projections: TypeProjections,
        preparations: Vec<NormalFormPreparation>,
        parameters: Vec<DeclarationId>,
        arguments: Vec<NormalFormArgument>,
        body: Box<Expr>,
    },
    /// Comptime-only guard before expanding a transparent type alias.
    CheckTypeAlias {
        declaration: DeclarationId,
        preparations: Vec<NormalFormPreparation>,
        bindings: Option<Vec<LocalId>>,
        order: Option<Vec<usize>>,
        arguments: Vec<NormalFormArgument>,
        /// Execute after admission, specializing captured and own input types.
        body: Option<Box<Expr>>,
    },
    PointerType(Box<Expr>),
    /// Address a checked local/field place without delivering its contents.
    AddressOf(Box<Expr>),
    /// Address immutable global static storage holding a constant value.
    ConstAddress {
        declaration: DeclarationId,
        value: Box<Expr>,
    },
    /// Address global runtime static storage.
    StaticAddress(DeclarationId),
    ReadPointer(Box<Expr>),
    PointerAnonymousField {
        pointer: Box<Expr>,
        name: String,
        index: usize,
    },
    PointerField {
        pointer: Box<Expr>,
        declaration: DeclarationId,
        index: usize,
    },
    WritePointer {
        pointer: Box<Expr>,
        value: Box<Expr>,
    },
    ClosureType {
        environment: Vec<Expr>,
        signature: Box<Expr>,
    },
    /// Construct a callable signature from computed parameter types.
    FunctionType {
        comptime: bool,
        /// One flag per input; its computed domain determines Type vs value sort.
        comptime_parameters: Vec<bool>,
        parameters: Vec<Expr>,
    },
    /// Replace a callable signature's result, preserving its invocation phase.
    FunctionResultType {
        signature: Box<Expr>,
        result: Box<Expr>,
    },
    /// Evaluate inputs and retain the opaque head; never invoke its body.
    NormalFormType {
        head: DeclarationId,
        arguments: Vec<NormalFormArgument>,
        plan: Option<NormalFormInputPlan>,
    },
    /// The callee is evaluated before any input. The input IDs open the
    /// public callable telescope for annotations inside the invocation plan.
    ApplyNormalForm {
        callee: Arc<Expr>,
        input_ids: Vec<DeclarationId>,
        arguments: Vec<NormalFormArgument>,
        plan: Option<NormalFormInputPlan>,
    },
    FloatNegate(Box<Expr>),
    FloatBinary {
        op: FloatOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    IntegerNegate(Box<Expr>),
    IntegerBinary {
        op: IntegerOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Literal(Literal),
    Local(LocalId),
    Function(DeclarationId),
    /// Definition-fixed interface/member source. Only the subject is replaced
    /// during instantiation; no competing member lookup occurs afterwards.
    TraitMethod {
        /// Method-local arguments, separate from enclosing interface arguments.
        method_arguments: Vec<Term>,
        interface_arguments: Vec<Term>,
        interface: DeclarationId,
        member: DeclarationId,
        subject: Term,
    },
    FunctionInstance {
        declaration: DeclarationId,
        arguments: Vec<Term>,
    },
    Closure {
        parameters: Vec<LocalId>,
        captures: Vec<Capture>,
        body: Arc<Expr>,
    },
    Unit,
    Variant {
        declaration: DeclarationId,
        index: usize,
        fields: Vec<Expr>,
    },
    Tuple(Vec<Expr>),
    /// Named structural construction; field labels and types are retained in ty.
    AnonymousRecord {
        fields: Vec<Expr>,
    },
    /// Ordered compile-time metadata. None denotes a positional entry;
    /// duplicate property labels remain distinct until an attribute merge.
    Object {
        names: Vec<Option<String>>,
        fields: Vec<Expr>,
    },
    Record {
        declaration: DeclarationId,
        fields: Vec<Expr>,
    },
    Field {
        value: Box<Expr>,
        declaration: DeclarationId,
        index: usize,
    },
    AnonymousField {
        value: Box<Expr>,
        name: String,
        index: usize,
    },
    Match {
        value: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Block {
        statements: Vec<Expr>,
        result: Option<Box<Expr>>,
    },
    /// Internal call preparation. Statements are fresh Let bindings or plain
    /// tuple LetPattern unpackings, evaluated in source order without creating
    /// full-expression temporary scopes.
    /// The result is a normalized call, variant construction, effect request or
    /// deterministically expanded call block; temporaries keep the surrounding
    /// expression lifetime. Unlike Block, this node is transparent to the
    /// result expression's TemporaryEnd boundary.
    CallPreparation {
        statements: Vec<Expr>,
        result: Option<Box<Expr>>,
    },
    Let {
        binding: LocalId,
        value: Box<Expr>,
    },
    LetPattern {
        pattern: Pattern,
        value: Box<Expr>,
        guard: Option<Box<Expr>>,
        otherwise: Option<Box<Expr>>,
    },
    BitWritePointer {
        pointer: Box<Expr>,
        selections: Vec<BitSelection>,
        value: Box<Expr>,
    },
    BitUpdate {
        place: Place,
        storage_type: Term,
        selections: Vec<BitSelection>,
        value: Box<Expr>,
    },
    BitAssign {
        place: Place,
        storage_type: Term,
        start: usize,
        end: usize,
        value: Box<Expr>,
    },
    Assign {
        place: Place,
        value: Box<Expr>,
    },
    Loop {
        identity: LocalId,
        body: Box<Expr>,
    },
    Break(LocalId),
    Continue(LocalId),
    /// Evaluate a legal program predicate once; failure ends the current path.
    /// Retained inline call/return proof obligations, also checked at execution.
    RequirePredicate(Box<Expr>),
    EnsurePredicate(Box<Expr>),
    CheckPredicate(Box<Expr>),
    /// Lexical unsafe audit boundary; ordinary body contracts still apply.
    UnsafeScope(Box<Expr>),
    /// Target-defined operation. Inputs remain in source evaluation order.
    /// The enclosing Expr carries the explicit output type and source range.
    Intrinsic {
        tag: crate::intrinsics::Tag,
        binding: Option<crate::intrinsics::Checked>,
        inputs: Vec<Expr>,
    },
    Discard(Box<Expr>),
    If {
        condition: Box<Expr>,
        then_branch: Box<Expr>,
        else_branch: Option<Box<Expr>>,
    },
    Return(Option<Box<Expr>>),
    /// Ordinary invocation. Selected opaque heads use ApplyNormalForm, which
    /// carries the declaration-input telescope and its evaluation schedule.
    Call {
        callee: Box<Expr>,
        /// Source-ordered explicit inputs followed by missing defaults in
        /// declaration order. Defaults use a fresh parameter binding frame;
        /// explicit inputs always use the caller's environment.
        arguments: Vec<CallArgument>,
        parameter_bindings: Vec<LocalId>,
        /// Caller runtime expressions delivered for `FunctionDeclaration.env_parameters`.
        env_arguments: Vec<Expr>,
    },
    /// Source-ordered value and runtime position; bounds require program evidence.
    BitIndex(Box<Expr>, Box<Expr>),
    /// Dynamic endpoints, evaluated after the value in source order.
    /// The result type fixes the width; program verification proves the difference.
    BitWindow {
        value: Box<Expr>,
        start: Box<Expr>,
        end: Box<Expr>,
    },
    BitSlice {
        value: Box<Expr>,
        start: usize,
        end: usize,
    },
    /// Zero-extension to BitVec/unsigned integers, or exact-width reinterpretation
    /// to fixed signed integers and IEEE floats. Other representations require
    /// separate construction/validity contracts and are not accepted here.
    BitConvert(Box<Expr>),
    /// Transfer a whole value across exactly one declared newtype representation edge.
    NewtypeConvert(Box<Expr>),
    BitEqual(Box<Expr>, Box<Expr>),
    /// Explicit representation snapshot; resource checking must prove Copy.
    Snapshot(Box<Expr>),
    TakeBits(Box<Expr>),
    SymbolName(Box<Expr>),
    /// Zero-extend integer representation bits to u128 using execution target facts.
    IntegerRepresentation(Box<Expr>),
    /// Checked conversion between machine integer domains returning `?Dst`.
    TryIntegerConvert(Box<Expr>),
    /// Lossless value-preserving primitive conversion (`.as(Target)`).
    PrimitiveConvert(Box<Expr>),
    /// Exact comptime Integer/machine-integer conversion; never truncates.
    ComptimeIntegerConvert(Box<Expr>),
    /// Exact comptime Float-to-IEEE conversion; rounds nearest-even, rejects finite overflow.
    ComptimeFloatConvert(Box<Expr>),
    /// UTF-8 observations; packet is (str) or (str, u64), in evaluation order.
    TextQuery {
        subject: Box<Expr>,
        query: TextQueryKind,
    },
    /// Observe an enum tag without transferring its payload.
    EnumName(Box<Expr>),
    Not(Box<Expr>),
    BitConcat(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    /// Instantiate and publish a comptime-local declaration (`struct`, `enum`,
    /// `newtype`, or `impl`) at comptime invocation time using evaluated captures.
    PublishLocalDef {
        template: DeclarationId,
        captures: Vec<(LocalId, Expr)>,
    },
    /// Specification-layer storage slot view (`place'cell`).
    MemoryCellView(Box<Expr>),
    /// Specification-layer pointed memory view (`ptr'refcell` or `ptr'refcell(range)`).
    MemoryRefCellView {
        target: Box<Expr>,
        range: Option<Box<Expr>>,
    },
    /// Specification-layer named root region (`.constant`, `.heap`, `.local`, `.global`, `.tls`, `.external`).
    MemoryViewRoot(MemoryRootKind),
    /// Specification-layer finite union of memory views.
    MemoryViewUnion(Vec<Expr>),
    /// Specification-layer empty memory view (`empty_view()`).
    MemoryViewEmpty,
    /// Specification-layer backing view of a `str` slice (bound centrally via `.mem_str_view'builtin`).
    MemoryStrView(Box<Expr>),
    /// Specification-layer typed pointer projection from a raw integer address
    /// (`ptr_from_addr<T>(addr)`), used solely inside `spec fn` to construct `'refcell` views.
    MemoryAddrPtr(Box<Expr>),
    /// Specification-layer atomic memory effect (`read`, `write`, `kill`, `move`, `connect`, `system`, `empty`).
    MemoryEffectAtomic {
        kind: AtomicMemoryEffectKind,
        view: Option<Box<Expr>>,
        target: Option<Box<Expr>>,
    },
    /// Specification-layer conjunction of memory effects (`eff1 and eff2`).
    MemoryEffectJoin(Box<Expr>, Box<Expr>),
    /// Specification-layer pairwise disjointness predicate (`separated(v1, v2) -> bool`).
    MemorySeparated(Box<Expr>, Box<Expr>),
    /// Zero-cost reachability assertion on a value (`let x: &r T = value`); erased in IIR/LLVM.
    AssertReachability {
        value: Box<Expr>,
        targets: Vec<Expr>,
    },
}

/// Layout family for a field in a program place. Anonymous records have no
/// declaration identity; their slot is interpreted in the root's checked type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldOwner {
    Nominal(DeclarationId),
    Anonymous,
}

impl fmt::Display for FieldOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nominal(id) => id.fmt(f),
            Self::Anonymous => f.write_str("(anonymous-record)"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Place {
    pub root: LocalId,
    pub fields: Vec<(FieldOwner, usize)>,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(place (root {}) (fields", self.root)?;
        for (declaration, index) in &self.fields {
            write!(f, " (field {declaration} {index})")?;
        }
        f.write_str("))")
    }
}

impl Place {
    /// Locate a syntactic place; no expression evaluation is hidden here.
    pub fn is_root(&self) -> bool {
        self.fields.is_empty()
    }
}

/// Argument transport is distinct from the source type. Comptime references
/// carry invocation-local storage; they never introduce a pointer type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArgumentPassing {
    #[default]
    Value,
    ComptimeReference,
    /// Alias a let binding without granting whole-value replacement.
    ComptimeReferenceNoRebind,
}

impl fmt::Display for ArgumentPassing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Value => "value",
            Self::ComptimeReference => "comptime-reference",
            Self::ComptimeReferenceNoRebind => "comptime-reference-no-rebind",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct CallArgument {
    pub passing: ArgumentPassing,
    pub parameter: usize,
    pub value: Expr,
    pub is_default: bool,
}

impl fmt::Display for CallArgument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(argument (parameter {}) (default {}) (passing {}) (value {}))",
            self.parameter, self.is_default, self.passing, self.value
        )
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Capture {
    pub binding: LocalId,
    pub ty: Term,
    /// None reads the lexical binding. Some evaluates an initializer in the
    /// enclosing scope and binds its result inside the closure.
    pub value: Option<Box<Expr>>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum Pattern {
    /// Match one existing optional layer and expose its whole payload.
    OptionalPresent(Box<Pattern>),
    /// Match absence at exactly this layer.
    OptionalAbsent,
    /// None selects success; Some selects a full error type identity.
    ErrorResult {
        label: Option<Term>,
        inner: Box<Pattern>,
    },
    /// Definition-only pattern-code evidence. Never executable or lowerable.
    CodeEvidence {
        outputs: Vec<(LocalId, Term)>,
    },
    /// Internal decomposition of the checked inputs of a nominal Type value.
    NominalType {
        declaration: DeclarationId,
        fields: Vec<Pattern>,
    },
    /// Read-only candidate-local alias of the current subject. The alias is
    /// available while matching `inner`, but is never a successful export.
    Observe {
        binding: LocalId,
        inner: Box<Pattern>,
    },
    Then {
        first: Box<Pattern>,
        value: Box<Expr>,
        next: Box<Pattern>,
    },
    Guard {
        pattern: Box<Pattern>,
        condition: Box<Expr>,
    },
    Remap {
        pattern: Box<Pattern>,
        bindings: Vec<(LocalId, LocalId)>,
    },
    AnonymousRecord {
        names: Vec<String>,
        fields: Vec<Pattern>,
    },
    Record {
        declaration: DeclarationId,
        fields: Vec<Pattern>,
    },
    Tuple(Vec<Pattern>),
    /// Observe fields of an already exposed tuple type, without unfolding heads.
    TypeTuple(Vec<Pattern>),
    NormalForm {
        head: DeclarationId,
        arguments: Vec<Pattern>,
    },
    Wild,
    Unit,
    Variant {
        declaration: DeclarationId,
        index: usize,
        fields: Vec<Pattern>,
    },
    Literal(Literal),
    Binding {
        binding: LocalId,
        inner: Box<Pattern>,
    },
    Or(Vec<Pattern>),
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OptionalPresent(inner) => write!(f, "(optional-present-pattern {inner})"),
            Self::OptionalAbsent => f.write_str("(optional-absent-pattern)"),
            Self::CodeEvidence { outputs } => {
                f.write_str("(pattern-code-evidence (outputs")?;
                for (id, ty) in outputs {
                    write!(f, " (output {id} {ty})")?;
                }
                f.write_str("))")
            }

            Self::Observe { binding, inner } => {
                write!(f, "(observe-pattern (subject {binding}) (inner {inner}))")
            }
            Self::Then { first, value, next } => {
                write!(f, "(and-is (first {first}) (value {value}) (next {next}))")
            }
            Self::Guard { pattern, condition } => {
                write!(f, "(guard-pattern {pattern} {condition})")
            }
            Self::Remap { pattern, bindings } => {
                write!(f, "(remap-pattern {pattern} (bindings")?;
                for (from, to) in bindings {
                    write!(f, " ({from} {to})")?;
                }
                f.write_str("))")
            }
            Self::AnonymousRecord { names, fields } => {
                f.write_str("(anonymous-record-pattern (names")?;
                for name in names {
                    f.write_str(" ")?;
                    crate::display::string(f, name)?;
                }
                f.write_str(") (fields")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str("))")
            }
            Self::Record {
                declaration,
                fields,
            } => {
                write!(f, "(record-pattern {declaration} (fields")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str("))")
            }
            Self::NominalType {
                declaration,
                fields,
            } => {
                write!(
                    f,
                    "(nominal-type-pattern (declaration {declaration}) (inputs"
                )?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str("))")
            }
            Self::NormalForm { head, arguments } => {
                write!(f, "(normal-form-pattern (head {head}) (arguments")?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                f.write_str("))")
            }
            Self::TypeTuple(fields) => {
                f.write_str("(tuple-type-pattern")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str(")")
            }
            Self::Tuple(fields) => {
                f.write_str("(tuple-pattern")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str(")")
            }
            Self::ErrorResult { label, inner } => {
                f.write_str("(error-result-pattern (branch ")?;
                match label {
                    Some(label) => write!(f, "(error {label})")?,
                    None => f.write_str("success")?,
                };
                write!(f, ") (payload {inner}))")
            }
            Self::Wild => f.write_str("(wild)"),
            Self::Unit => f.write_str("(unit-pattern)"),
            Self::Variant {
                declaration,
                index,
                fields,
            } => {
                write!(f, "(variant-pattern {declaration} {index} (fields")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str("))")
            }
            Self::Literal(value) => write!(f, "(constant {value})"),
            Self::Binding { binding, inner } => write!(f, "(binding {binding} {inner})"),
            Self::Or(patterns) => {
                f.write_str("(or-pattern")?;
                for pattern in patterns {
                    write!(f, " {pattern}")?;
                }
                f.write_str(")")
            }
        }
    }
}

impl fmt::Display for MatchArm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(arm (pattern {}) (guard", self.pattern)?;
        if let Some(guard) = &self.guard {
            write!(f, " {guard}")?;
        }
        write!(f, ") (body {}))", self.body)
    }
}

impl fmt::Display for Capture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(capture (binding {}) (type {})", self.binding, self.ty)?;
        if let Some(value) = &self.value {
            write!(f, " (value {value})")?;
        }
        f.write_str(")")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FunctionPhase {
    #[default]
    Runtime,
    Comptime,
    /// Opaque identity: a checked definition, never an ordinary invocation entry.
    NormalForm,
}

impl fmt::Display for FunctionPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Runtime => "runtime",
            Self::Comptime => "comptime",
            Self::NormalForm => "normal-form",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EntrySnapshot {
    pub parameter: LocalId,
    pub binding: LocalId,
}

impl fmt::Display for EntrySnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(entry-snapshot (parameter {}) (binding {}))",
            self.parameter, self.binding
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InterfaceInstance {
    pub declaration: DeclarationId,
    pub arguments: Vec<Term>,
}

impl From<DeclarationId> for InterfaceInstance {
    fn from(declaration: DeclarationId) -> Self {
        Self {
            declaration,
            arguments: vec![],
        }
    }
}

impl InterfaceInstance {
    pub(crate) fn try_map_types<E>(
        &self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
    ) -> Result<Self, E> {
        Ok(Self {
            declaration: self.declaration,
            arguments: self
                .arguments
                .iter()
                .map(transform)
                .collect::<Result<_, _>>()?,
        })
    }

    pub fn instantiate_parameters_in_scope(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
        frames: &[Vec<crate::Sort>],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::in_scope(parameters, arguments, frames)?;
        self.try_map_types(&mut |ty| substitution.term(ty))
    }

    pub fn instantiate_types(
        &self,
        parameters: &[DeclarationId],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let parameters = parameters
            .iter()
            .map(|&declaration| crate::DeclarationParameter {
                declaration,
                sort: crate::Sort::Type,
            })
            .collect::<Vec<_>>();
        self.instantiate_parameters(&parameters, arguments)
    }

    pub fn instantiate_parameters(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::for_fragments(parameters, arguments)?;
        self.try_map_types(&mut |ty| substitution.term(ty))
    }
}

impl fmt::Display for InterfaceInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(interface-instance {} (arguments", self.declaration)?;
        for argument in &self.arguments {
            write!(f, " {argument}")?;
        }
        write!(f, "))")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TraitRequirement {
    pub interface_arguments: Vec<Term>,
    pub subject: Term,
    pub interface: DeclarationId,
}

impl TraitRequirement {
    pub(crate) fn try_map_types<E>(
        &self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
    ) -> Result<Self, E> {
        Ok(Self {
            interface: self.interface,
            subject: transform(&self.subject)?,
            interface_arguments: self
                .interface_arguments
                .iter()
                .map(transform)
                .collect::<Result<_, _>>()?,
        })
    }

    /// Substitute declaration inputs while retaining ordinary caller bindings.
    pub fn instantiate_parameters_in_scope(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
        frames: &[Vec<crate::Sort>],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::in_scope(parameters, arguments, frames)?;
        self.try_map_types(&mut |ty| substitution.term(ty))
    }

    pub fn mentions_rigid(&self, declaration: DeclarationId) -> bool {
        self.subject.mentions_rigid(declaration)
            || self
                .interface_arguments
                .iter()
                .any(|argument| argument.mentions_rigid(declaration))
    }

    pub fn interface_instance(&self) -> InterfaceInstance {
        InterfaceInstance {
            declaration: self.interface,
            arguments: self.interface_arguments.clone(),
        }
    }

    pub fn instantiate_types(
        &self,
        parameters: &[DeclarationId],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let parameters = parameters
            .iter()
            .map(|&declaration| crate::DeclarationParameter {
                declaration,
                sort: crate::Sort::Type,
            })
            .collect::<Vec<_>>();
        self.instantiate_parameters(&parameters, arguments)
    }

    pub fn instantiate_parameters(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::for_fragments(parameters, arguments)?;
        self.try_map_types(&mut |ty| substitution.term(ty))
    }
}

impl fmt::Display for TraitRequirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(trait-requirement (subject {}) (interface {}))",
            self.subject,
            self.interface_instance()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Static {
    pub declaration: DeclarationId,
    pub name: String,
    pub ty: Term,
    pub initializer: Option<Expr>,
}

impl fmt::Display for Static {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(static (id {}) (name ", self.declaration)?;
        string(f, &self.name)?;
        write!(f, ") (type {})", self.ty)?;
        if let Some(initializer) = &self.initializer {
            write!(f, " (initializer {initializer})")?;
        }
        f.write_str(")")
    }
}

/// Canonical package-level naming and semantic version metadata.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PackageMetadata {
    pub name: String,
    pub version: String,
}

impl Default for PackageMetadata {
    fn default() -> Self {
        Self {
            name: String::new(),
            version: "0.0.0".to_string(),
        }
    }
}

impl fmt::Display for PackageMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(package-metadata (name ")?;
        crate::display::string(f, &self.name)?;
        f.write_str(") (version ")?;
        crate::display::string(f, &self.version)?;
        f.write_str("))")
    }
}

/// Canonical package/module/declaration path for a nominal or constructor item.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CanonicalDeclarationPath {
    pub package: u64,
    pub modules: Vec<String>,
    pub name: String,
}

impl fmt::Display for CanonicalDeclarationPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(declaration-path {} (modules", self.package)?;
        for segment in &self.modules {
            f.write_str(" ")?;
            crate::display::string(f, segment)?;
        }
        f.write_str(") (name ")?;
        crate::display::string(f, &self.name)?;
        f.write_str("))")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Package {
    pub refinements: crate::refinements::Refinements,
    /// Driver-authorized builtin implementation packages retained across snapshots.
    pub builtin_implementation_packages: std::collections::BTreeSet<u64>,
    /// Canonical package name and SemVer version keyed by semantic package identity.
    pub package_metadata: std::collections::BTreeMap<u64, PackageMetadata>,
    /// Canonical module/item path keyed by declaration identity.
    pub declaration_paths:
        std::sync::Arc<std::collections::BTreeMap<DeclarationId, CanonicalDeclarationPath>>,
    /// Explicit compilation target facts. None is target-independent; it must
    /// never be filled from the process host during semantic queries.
    pub target: Option<crate::target::TargetData>,
    /// Ordinary source tests, with their independent declaration identities.
    pub tests: Vec<DeclarationId>,
    /// Callable declaration telescopes; available even when a body is omitted
    /// from a required invocation snapshot. They do not authorize execution.
    pub function_parameters: crate::SharedVec<crate::function_parameters::Declaration>,
    /// Completed residual bodies supplied by a concrete runtime graph. Keys
    /// retain both clause arguments and ordinary staged invocation inputs.
    pub runtime_instances: Vec<RuntimeInstance>,
    /// Checked runtime code templates retained for deterministic expansion.
    /// These are not executable functions or runtime function identities.
    pub quote_templates: crate::SharedVec<Function>,
    /// Next identity in the shared hygienic-expansion namespace.
    pub quote_identity_cursor: u32,
    /// Next resolver identity after source scanning and committed generation.
    /// This includes declarations omitted from an invocation snapshot.
    pub definition_identity_cursor: u32,
    /// Compiler-owned result envelopes have no user-defined destructor. This
    /// provenance permits structural cleanup reasoning, never implicit Copy.
    pub internal_return_packets: std::collections::BTreeSet<DeclarationId>,
    /// At these generated replacement sites the private packet is still empty:
    /// every successful write immediately exits its logical return boundary.
    pub internal_return_empty_replacements: std::collections::BTreeMap<(u32, u32), DeclarationId>,
    /// Index corresponds to SourceRange::generated(index). Entries retain
    /// both the definition location and the site of each hygienic connection.
    pub expansion_sources: crate::SharedVec<ExpansionSource>,
    pub effects: crate::SharedVec<crate::effects::Declaration>,
    /// Body-free identities carried by required comptime evaluation. These do
    /// not authorize execution and must not substitute for runtime definitions.
    pub runtime_function_identities: Vec<RuntimeFunctionIdentity>,
    /// Open function template declarations whose bodies are specialized at
    /// call sites rather than emitted unspecialized into `functions`.
    pub open_function_identities: Vec<MethodLink>,
    /// Checked implementation targets outside the executable closure of a required
    /// computation. A link preserves slot completeness without forming a value.
    pub method_links: Vec<MethodLink>,
    /// Declaration-ordered inputs for opaque heads; separate from executable
    /// function parameters so Type/value interleaving is never reconstructed.
    pub normal_forms: crate::SharedVec<crate::normal_forms::Head>,
    pub normal_form_results: std::collections::BTreeMap<DeclarationId, Term>,
    pub dispatch_instances: crate::SharedVec<DispatchInstance>,
    pub observed_associated_types: std::sync::Arc<ObservedAssociatedTypes>,
    pub traits: crate::SharedVec<Trait>,
    pub implementations: crate::SharedVec<Implementation>,
    pub functions: crate::SharedVec<Function>,
    /// Positive formation evidence published after contract checking. Invocation
    /// snapshots may contain additional, still provisional layout descriptors.
    pub formed_nullary_nominals: FormedNullaryNominals,
    pub structs: crate::SharedVec<Struct>,
    pub newtypes: crate::SharedVec<crate::newtypes::Newtype>,
    pub alias_contracts: crate::SharedVec<crate::type_aliases::Contract>,
    pub enums: crate::SharedVec<Enum>,
    pub statics: crate::SharedVec<Static>,
    pub definition_attributes: DefinitionAttributes,
    pub member_attributes: MemberAttributes,
    pub volatile_storage: VolatileStorage,
    pub layout_alignments: LayoutAlignments,
    pub match_plans: MatchPlans,
    pub safety_contracts: SafetyContracts,
    pub runtime_domains: std::collections::BTreeMap<crate::RuntimeId, Term>,
    pub global_runtime_deliveries: std::collections::BTreeMap<crate::RuntimeId, Expr>,
    /// Source declaration and field spans retained for checked comptime reflection.
    pub reflection_spans: ReflectionSpans,
    /// DOD side table of named implementations (`impl:name`), keyed by the
    /// implementation's [`DeclarationId`]. Named implementations do NOT enter
    /// global `ImplSlot`s and are selected explicitly via `ExportSlot` / `.as(name)`.
    pub named_implementations: std::collections::BTreeMap<DeclarationId, String>,
    /// DOD side table mapping anonymous trait implementation declarations to
    /// their canonical sharded [`crate::ImplSlotKey`] (`ImplSlot(TraitID, TypeHeadID)`
    /// or `BlanketList(TraitID)`).
    pub impl_slot_keys: std::collections::BTreeMap<DeclarationId, crate::ImplSlotKey>,
    /// Visibility/interface contract boundaries (`Public`, `CaseDef`, `TraitMethod`).
    /// Declarations absent from this table are `ContractBoundary::Private`.
    pub contract_boundaries: std::collections::BTreeMap<DeclarationId, ContractBoundary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ReflectionSpans {
    pub structs: std::collections::BTreeMap<DeclarationId, SourceRange>,
    pub struct_fields: std::collections::BTreeMap<DeclarationId, Vec<SourceRange>>,
    pub record_fields: std::collections::BTreeMap<Vec<String>, Vec<SourceRange>>,
    pub enums: std::collections::BTreeMap<DeclarationId, SourceRange>,
    pub enum_variants: std::collections::BTreeMap<DeclarationId, Vec<SourceRange>>,
    pub enum_variant_fields: std::collections::BTreeMap<DeclarationId, Vec<Vec<SourceRange>>>,
}

/// Acquired cleanup accesses, expressed relative to one residual invocation's inputs.
/// This supplements the body footprint; it is not a standalone safety certificate.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct RuntimeCleanupAccess {
    pub parameter: usize,
    pub input_fields: Vec<usize>,
    pub through: Vec<Vec<(FieldOwner, usize)>>,
    pub fields: Vec<(FieldOwner, usize)>,
    pub write: bool,
    pub read_value: bool,
    pub ty: Term,
    pub conditions: std::collections::BTreeMap<usize, Vec<(Vec<usize>, usize)>>,
}

impl fmt::Display for RuntimeCleanupAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(cleanup-access (parameter {}) (input-fields",
            self.parameter
        )?;
        for field in &self.input_fields {
            write!(f, " {field}")?;
        }
        f.write_str(") (through")?;
        for path in &self.through {
            f.write_str(" (load-pointer")?;
            for (owner, index) in path {
                write!(f, " (field {owner} {index})")?;
            }
            f.write_str(")")?;
        }
        f.write_str(") (fields")?;
        for (owner, index) in &self.fields {
            write!(f, " (field {owner} {index})")?;
        }
        f.write_str(")")?;
        for (stage, guards) in &self.conditions {
            write!(f, " (conditions (stage {stage})")?;
            for (path, tag) in guards {
                f.write_str(" (guard (fields")?;
                for field in path {
                    write!(f, " {field}")?;
                }
                write!(f, ") (variant {tag}))")?;
            }
            f.write_str(")")?;
        }
        write!(
            f,
            " (write {}) (read-value {}) (type {}))",
            self.write, self.read_value, self.ty
        )
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct RuntimeInstance {
    pub declaration: DeclarationId,
    pub arguments: Vec<Term>,
    pub function: Function,
    pub cleanup_accesses: Vec<RuntimeCleanupAccess>,
}

impl fmt::Display for RuntimeInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(runtime-instance {} (arguments", self.declaration)?;
        for argument in &self.arguments {
            write!(f, " {argument}")?;
        }
        f.write_str(") (cleanup-accesses")?;
        for access in &self.cleanup_accesses {
            write!(f, " {access}")?;
        }
        write!(f, ") {})", self.function)
    }
}

impl Package {
    /// Return the explicit `impl:name` label for `declaration`, if it is a named implementation.
    pub fn named_implementation(&self, declaration: DeclarationId) -> Option<&str> {
        self.named_implementations
            .get(&declaration)
            .map(String::as_str)
    }

    /// Returns `true` if `declaration` is a named `impl:name` (excluded from global `ImplSlot`s).
    pub fn is_named_implementation(&self, declaration: DeclarationId) -> bool {
        self.named_implementations.contains_key(&declaration)
    }

    /// Register `declaration` as a named `impl:name` implementation.
    pub fn set_named_implementation(
        &mut self,
        declaration: DeclarationId,
        name: impl Into<String>,
    ) {
        self.named_implementations.insert(declaration, name.into());
        self.impl_slot_keys.remove(&declaration);
    }

    /// Return the explicitly recorded sharded [`crate::ImplSlotKey`] for `declaration`.
    pub fn impl_slot_key(&self, declaration: DeclarationId) -> Option<crate::ImplSlotKey> {
        self.impl_slot_keys.get(&declaration).copied()
    }

    /// Record the sharded [`crate::ImplSlotKey`] for an anonymous trait implementation.
    pub fn set_impl_slot_key(&mut self, declaration: DeclarationId, key: crate::ImplSlotKey) {
        self.impl_slot_keys.insert(declaration, key);
    }

    /// Resolve the canonical [`crate::ImplSlotKey`] for `implementation`.
    ///
    /// Returns `None` for named implementations (`impl:name`) and inherent
    /// implementations (`interface == None`). For anonymous trait implementations,
    /// returns the cached entry in `impl_slot_keys` or derives it directly from
    /// `(trait_id, crate::type_head(&implementation.subject))`.
    pub fn implementation_slot_key(
        &self,
        implementation: &Implementation,
    ) -> Option<crate::ImplSlotKey> {
        if self.is_named_implementation(implementation.declaration) {
            return None;
        }
        let trait_id = implementation.interface?;
        if let Some(&key) = self.impl_slot_keys.get(&implementation.declaration) {
            return Some(key);
        }
        Some(crate::ImplSlotKey::from_subject(
            trait_id,
            &implementation.subject,
        ))
    }

    /// Collect all anonymous trait implementations belonging to `slot`, excluding
    /// named `impl:name` declarations.
    pub fn anonymous_implementations_for_slot(
        &self,
        slot: crate::ImplSlotKey,
    ) -> Vec<&Implementation> {
        self.implementations
            .iter()
            .filter(|imp| self.implementation_slot_key(imp) == Some(slot))
            .collect()
    }

    /// Collect all anonymous blanket implementations (`BlanketList(trait_id)`)
    /// for `trait_id`, excluding named `impl:name` declarations.
    pub fn blanket_implementations_for_trait(
        &self,
        trait_id: DeclarationId,
    ) -> Vec<&Implementation> {
        self.anonymous_implementations_for_slot(crate::ImplSlotKey::new(
            trait_id,
            crate::ImplTypeHead::Blanket,
        ))
    }

    /// Return the exact residual body when present. Completed bodies have no
    /// remaining clause substitutions; their invocation identity stays in the key.
    pub fn runtime_body<'a, 'b>(
        &'a self,
        declaration: DeclarationId,
        arguments: &'b [Term],
    ) -> Option<(&'a Function, &'b [Term])> {
        self.runtime_body_checked(declaration, arguments).ok()
    }

    /// Diagnostic-preserving form of runtime_body. An invalid selected
    /// instance is an error, never permission to use the source definition.
    pub fn runtime_body_checked<'a, 'b>(
        &'a self,
        declaration: DeclarationId,
        arguments: &'b [Term],
    ) -> Result<(&'a Function, &'b [Term]), &'static str> {
        if let Some(instance) = self.runtime_instance_body_checked(declaration, arguments)? {
            return Ok((instance, &[]));
        }
        let mut declarations = self
            .functions
            .iter()
            .chain(&self.quote_templates)
            .filter(|function| function.declaration == declaration);
        let function = declarations.next().ok_or("unknown function")?;
        if declarations.next().is_some() {
            return Err("function declaration is ambiguous");
        }
        if function.type_parameters.len() != arguments.len() {
            return Err("function type arguments have incorrect arity");
        }
        Ok((function, arguments))
    }

    /// Select only an exact residual. An absent residual permits consulting
    /// the source interface. An invalid or ambiguous residual never does.
    pub fn runtime_instance_body_checked(
        &self,
        declaration: DeclarationId,
        arguments: &[Term],
    ) -> Result<Option<&Function>, &'static str> {
        let mut matches = self.runtime_instances.iter().filter(|instance| {
            instance.declaration == declaration && instance.arguments == arguments
        });
        if let Some(instance) = matches.next() {
            if matches.next().is_some()
                || instance.function.declaration != declaration
                || !instance.function.type_parameters.is_empty()
                || instance.function.phase != FunctionPhase::Runtime
                || !matches!(&instance.function.signature, Term::Function { parameters, .. }
                    if parameters.len() == instance.function.parameters.len()
                        && parameters.iter().all(|p| p.sort == crate::Sort::Runtime))
            {
                return Err("runtime function instance is ambiguous or malformed");
            }
            return Ok(Some(&instance.function));
        }
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct MethodLink {
    pub source: SourceRange,
    pub declaration: DeclarationId,
    pub phase: FunctionPhase,
    pub is_quote: bool,
    pub type_parameters: Vec<DeclarationId>,
}

impl fmt::Display for MethodLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(method-link {} {} {} (quote {}) (type-parameters",
            self.declaration, self.source, self.phase, self.is_quote
        )?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        f.write_str("))")
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct RuntimeFunctionIdentity {
    pub source: SourceRange,
    /// Type obligations for forming this identity in the receiving world.
    /// Calling a staged template still requires its source program contracts.
    pub requirements: Vec<TypePredicate>,
    pub capabilities: Vec<TraitRequirement>,
    pub declaration: DeclarationId,
    pub type_parameters: Vec<DeclarationId>,
    pub signature: Term,
}

impl fmt::Display for RuntimeFunctionIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(runtime-function-identity {} {} (type-parameters",
            self.declaration, self.source
        )?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        write!(f, ") (signature {}) (requires", self.signature)?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        f.write_str(") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        f.write_str("))")
    }
}

/// A compiler-selected concrete interface instance. Execution only looks up
/// this table; implementation templates are never searched at runtime.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct DispatchInstance {
    pub interface_arguments: Vec<Term>,
    pub interface: DeclarationId,
    pub subject: Term,
    pub implementation: DeclarationId,
    pub arguments: Vec<Term>,
    pub methods: Vec<MethodInstance>,
    /// Demanded, completed associated values selected by elaboration.
    pub associated: Vec<(DeclarationId, Expr)>,
    /// Required comptime programs, kept separate from completed data values.
    pub associated_initializers: Vec<(
        DeclarationId,
        crate::associated_initializers::AssociatedInitializer,
    )>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct MethodInstance {
    pub method_arguments: Vec<Term>,
    pub member: DeclarationId,
    pub body: DeclarationId,
    pub arguments: Vec<Term>,
}

impl DispatchInstance {
    pub fn interface_instance(&self) -> InterfaceInstance {
        InterfaceInstance {
            declaration: self.interface,
            arguments: self.interface_arguments.clone(),
        }
    }
}

impl Implementation {
    pub fn interface_instance(&self) -> Option<InterfaceInstance> {
        self.interface.map(|declaration| InterfaceInstance {
            declaration,
            arguments: self.interface_arguments.clone(),
        })
    }
}

impl Trait {
    pub fn parameters_with_self(&self) -> Vec<DeclarationId> {
        std::iter::once(self.self_parameter)
            .chain(self.type_parameters.iter().copied())
            .collect()
    }
}

impl fmt::Display for DispatchInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(dispatch-instance (interface {}) (subject {}) (implementation {}) (arguments",
            InterfaceInstance {
                declaration: self.interface,
                arguments: self.interface_arguments.clone()
            },
            self.subject,
            self.implementation
        )?;
        for argument in &self.arguments {
            write!(f, " {argument}")?;
        }
        write!(f, ") (methods")?;
        for method in &self.methods {
            write!(f, " {method}")?;
        }
        write!(f, ") (associated")?;
        for (member, value) in &self.associated {
            write!(f, " (value (member {member}) {value})")?;
        }
        write!(f, ") (associated-initializers")?;
        for (member, value) in &self.associated_initializers {
            write!(f, " (initializer {member} {value})")?;
        }
        write!(f, "))")
    }
}

impl fmt::Display for MethodInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(method-instance (member {}) (body {}) (arguments",
            self.member, self.body
        )?;
        for argument in &self.arguments {
            write!(f, " {argument}")?;
        }
        write!(f, ") (method-arguments")?;
        for argument in &self.method_arguments {
            write!(f, " {argument}")?;
        }
        write!(f, "))")
    }
}

/// Interface membership, independent of a function's execution phase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TraitPhase {
    #[default]
    Runtime,
    Comptime,
}

impl fmt::Display for TraitPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Runtime => "runtime",
            Self::Comptime => "comptime",
        })
    }
}

/// The contributions admitted for one selected implementation relationship.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImplementationPhases {
    pub runtime: bool,
    pub comptime: bool,
}

impl Default for ImplementationPhases {
    fn default() -> Self {
        Self {
            runtime: true,
            comptime: false,
        }
    }
}

impl ImplementationPhases {
    pub fn contains(self, phase: TraitPhase) -> bool {
        match phase {
            TraitPhase::Runtime => self.runtime,
            TraitPhase::Comptime => self.comptime,
        }
    }
}

impl fmt::Display for ImplementationPhases {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(phases (runtime {}) (comptime {}))",
            self.runtime, self.comptime
        )
    }
}

/// A declared associated value. Type is one possible value type.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct AssociatedContract {
    pub phase: TraitPhase,
    pub declaration: DeclarationId,
    pub name: String,
    pub ty: Term,
    pub default: Option<Expr>,
}

impl fmt::Display for AssociatedContract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(associated {} (name {:?}) (phase {}) (type {}) (default",
            self.declaration, self.name, self.phase, self.ty
        )?;
        if let Some(value) = &self.default {
            write!(f, " {value}")?;
        }
        write!(f, "))")
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Trait {
    /// All interface members belong to the comptime phase; not function purity.
    pub comptime_only: bool,
    /// Ordered declaration input domains. Empty is the compact all-Type form;
    /// otherwise there must be exactly one domain per declaration parameter.
    pub parameter_types: Vec<Term>,
    pub associated: Vec<AssociatedContract>,
    pub requirements: Vec<TypePredicate>,
    pub capabilities: Vec<TraitRequirement>,
    pub type_parameters: Vec<DeclarationId>,
    pub declaration: DeclarationId,
    pub parents: Vec<InterfaceInstance>,
    /// Rigid definition-side Self identity, substituted at an interface use.
    pub self_parameter: DeclarationId,
    pub name: String,
    pub methods: Vec<MethodContract>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct MethodContract {
    pub source: SourceRange,
    pub phase: TraitPhase,
    /// Deterministic code application required by the interface; independent
    /// of execution phase and purity. Never authorizes a runtime call fallback.
    pub is_quote: bool,
    /// Protocol method may be omitted by implementations when unused.
    pub is_optional: bool,
    /// Runtime P4 promise; not a termination guarantee or a type predicate.
    pub pure: bool,
    /// Caller must establish an explicit unsafe boundary; independent of phase/purity.
    pub is_unsafe: bool,
    /// Specification-only trait method (e.g. `AsCell.as_cell`, associated effect views).
    pub is_spec: bool,
    /// Concrete method arguments for a retained specialized interface entry.
    pub type_arguments: Vec<Term>,
    /// Method-local binders, excluding Self and enclosing trait parameters.
    pub type_parameters: Vec<DeclarationId>,
    pub capabilities: Vec<TraitRequirement>,
    pub program: crate::contracts::ProgramContract,
    /// Definition-side locals used while preparing interface arguments.
    pub parameter_bindings: Vec<LocalId>,
    pub by_value_receiver: bool,
    pub by_reference_receiver: bool,
    pub declaration: DeclarationId,
    pub name: String,
    pub signature: crate::code_interfaces::MethodSignature,
    pub requirements: Vec<TypePredicate>,
    pub default: Option<DeclarationId>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Implementation {
    pub phases: ImplementationPhases,
    /// Ordered declaration domains; empty denotes all Type parameters.
    pub parameter_types: Vec<Term>,
    /// Values indexed by the originating interface member, in declaration order.
    pub associated: Vec<(DeclarationId, Expr)>,
    /// Required comptime programs, kept separate from completed data values.
    pub associated_initializers: Vec<(
        DeclarationId,
        crate::associated_initializers::AssociatedInitializer,
    )>,
    pub interface_arguments: Vec<Term>,
    pub capabilities: Vec<TraitRequirement>,
    /// Rigid declaration parameters; invocation substitutes only after selection.
    pub type_parameters: Vec<DeclarationId>,
    pub requirements: Vec<TypePredicate>,
    pub declaration: DeclarationId,
    pub subject: Term,
    pub interface: Option<DeclarationId>,
    /// Contract order, with each entry retaining the selected body's identity.
    pub methods: Vec<(String, DeclarationId)>,
}

impl fmt::Display for Trait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(trait {} (self-parameter {}) (name {:?}) (comptime-only {}) (type-parameters",
            self.declaration, self.self_parameter, self.name, self.comptime_only
        )?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        write!(f, ") (parameter-types")?;
        if self.parameter_types.is_empty() {
            for _ in &self.type_parameters {
                write!(f, " {}", Term::Primitive(crate::Primitive::Type))?;
            }
        } else {
            for ty in &self.parameter_types {
                write!(f, " {ty}")?;
            }
        }
        write!(f, ") (requires")?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        write!(f, ") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        write!(f, ") (parents")?;
        for parent in &self.parents {
            write!(f, " {parent}")?;
        }
        write!(f, ") (methods")?;
        for method in &self.methods {
            write!(f, " {method}")?;
        }
        write!(f, ") (associated")?;
        for item in &self.associated {
            write!(f, " {item}")?;
        }
        write!(f, "))")
    }
}

impl fmt::Display for MethodContract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(method {} (name {:?}) {} (phase {}) (quote {}) (optional {}) (pure {}) (unsafe {}) (by-value-receiver {}) (by-reference-receiver {}) (signature {}) (requires",
            self.declaration,
            self.name,
            self.source,
            self.phase,
            self.is_quote,
            self.is_optional,
            self.pure,
            self.is_unsafe,
            self.by_value_receiver,
            self.by_reference_receiver,
            self.signature
        )?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        write!(f, ") (type-parameters")?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        write!(f, ") (type-arguments")?;
        for argument in &self.type_arguments {
            write!(f, " {argument}")?;
        }
        write!(f, ") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        write!(f, ") (parameter-bindings")?;
        for binding in &self.parameter_bindings {
            write!(f, " {binding}")?;
        }
        write!(f, ") {} (default", self.program)?;
        if let Some(default) = self.default {
            write!(f, " {default}")?;
        }
        if self.is_spec {
            f.write_str(") (spec true))")
        } else {
            write!(f, "))")
        }
    }
}

impl Implementation {
    pub fn parameter_binders(&self) -> Result<Vec<crate::DeclarationParameter>, crate::TypeError> {
        crate::declaration_parameters(&self.type_parameters, &self.parameter_types)
    }
}

impl fmt::Display for Implementation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(implementation {} {} (type-parameters",
            self.declaration, self.phases
        )?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        write!(f, ") (parameter-types")?;
        for domain in &self.parameter_types {
            write!(f, " {domain}")?;
        }
        write!(f, ") (requires")?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        write!(f, ") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        write!(f, ") (subject {}) (interface", self.subject)?;
        if let Some(interface) = self.interface {
            write!(
                f,
                " {}",
                InterfaceInstance {
                    declaration: interface,
                    arguments: self.interface_arguments.clone()
                }
            )?;
        }
        write!(f, ") (methods")?;
        for (name, declaration) in &self.methods {
            write!(f, " (method {name:?} {declaration})")?;
        }
        write!(f, ") (associated")?;
        for (member, value) in &self.associated {
            write!(f, " (value {member} {value})")?;
        }
        write!(f, ") (associated-initializers")?;
        for (member, value) in &self.associated_initializers {
            write!(f, " (initializer {member} {value})")?;
        }
        write!(f, "))")
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Enum {
    /// Source-declared operation-label family. Target support needs a separate binding.
    pub is_intrinsic: bool,
    /// Ordered declaration input domains; empty is the compact all-Type form.
    pub parameter_types: Vec<Term>,
    pub capabilities: Vec<TraitRequirement>,
    pub requirements: Vec<TypePredicate>,
    pub type_parameters: Vec<DeclarationId>,
    pub declaration: DeclarationId,
    pub name: String,
    pub variants: Vec<Variant>,
    /// Fully qualified group paths; groups never occupy variant indices.
    pub groups: Vec<String>,
    pub encoding: Option<crate::enum_encoding::Representation>,
    pub symbol_encoding: Option<crate::enum_encoding::SymbolRepresentation>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Variant {
    pub name: String,
    pub shape: VariantShape,
    pub fields: Vec<Term>,
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub enum VariantShape {
    Unit,
    Tuple,
    Named(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UnitVariantError {
    Budget,
    Unknown(String),
    RequiresArguments(String),
}

impl fmt::Display for UnitVariantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Budget => f.write_str("enum variant lookup budget exhausted"),
            Self::Unknown(name) => write!(f, "unknown enum variant {name}"),
            Self::RequiresArguments(name) => {
                write!(f, "enum payload variant requires arguments: {name}")
            }
        }
    }
}

impl std::error::Error for UnitVariantError {}

impl Enum {
    /// Resolve a bare variant name against the declaration's logical variants.
    /// Representation codes and groups do not supply constructors.
    pub fn unit_variant_index(
        &self,
        name: &str,
        steps: &mut u64,
    ) -> Result<usize, UnitVariantError> {
        // Cover retaining the spelling for a diagnostic as well as scanning
        // candidates. String equality compares bytes only for equal lengths.
        *steps = steps
            .checked_sub(name.len() as u64)
            .ok_or(UnitVariantError::Budget)?;
        for (index, variant) in self.variants.iter().enumerate() {
            let work = if variant.name.len() == name.len() {
                name.len() as u64
            } else {
                0
            };
            *steps = steps
                .checked_sub(work.saturating_add(1))
                .ok_or(UnitVariantError::Budget)?;
            if variant.name == name {
                return match variant.shape {
                    VariantShape::Unit => Ok(index),
                    _ => Err(UnitVariantError::RequiresArguments(name.to_owned())),
                };
            }
        }
        Err(UnitVariantError::Unknown(name.to_owned()))
    }

    /// Check completed indices before constructing a concrete layout instance.
    pub fn validate_completed_arguments(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
    ) -> Result<(), crate::nominal_parameters::AdmissionError> {
        crate::nominal_parameters::validate_completed(
            &self.type_parameters,
            &self.parameter_types,
            arguments,
            fuel,
        )
    }

    pub fn parameter_binders(&self) -> Result<Vec<crate::DeclarationParameter>, crate::TypeError> {
        crate::nominal_parameters::binders(&self.type_parameters, &self.parameter_types)
    }

    pub fn validate_encoding(&self) -> Result<(), &'static str> {
        self.validate_encoding_in(None)
    }

    pub fn validate_encoding_in(
        &self,
        target: Option<crate::target::TargetData>,
    ) -> Result<(), &'static str> {
        let groups = self
            .groups
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        if groups.len() != self.groups.len() {
            return Err("duplicate enum group");
        }
        let mut leaves = std::collections::BTreeSet::new();
        for name in &self.groups {
            if name.is_empty()
                || name.split('.').any(str::is_empty)
                || name
                    .rsplit_once('.')
                    .is_some_and(|(parent, _)| !groups.contains(parent))
            {
                return Err("enum group path has no declared parent");
            }
        }
        for variant in &self.variants {
            if !leaves.insert(&variant.name) || groups.contains(variant.name.as_str()) {
                return Err("enum leaf and group names are not unique");
            }
            if variant
                .name
                .rsplit_once('.')
                .is_some_and(|(parent, _)| !groups.contains(parent))
            {
                return Err("enum leaf path has no declared group");
            }
        }
        if let Some(symbols) = &self.symbol_encoding {
            if self.encoding.is_some() {
                return Err("enum has conflicting representation domains");
            }
            if symbols.variants().len() != self.variants.len()
                || symbols
                    .variants()
                    .iter()
                    .zip(&self.variants)
                    .any(|(encoded, variant)| {
                        encoded.name != variant.name
                            || variant.shape != VariantShape::Unit
                            || !variant.fields.is_empty()
                    })
            {
                return Err("Symbol enum encoding does not describe the logical variants");
            }
        }
        let Some(layout) = &self.encoding else {
            return Ok(());
        };
        layout.validate_in(target)?;
        if layout.variants().len() != self.variants.len() {
            return Err("enum encoding variant count differs from the logical enum");
        }
        for (variant, encoded) in self.variants.iter().zip(layout.variants()) {
            if variant.name != encoded.name() || variant.fields.len() != encoded.fields().len() {
                return Err("enum encoding does not describe the logical variant");
            }
            match &variant.shape {
                VariantShape::Unit if encoded.fields().is_empty() => (),
                VariantShape::Named(names)
                    if names.len() == encoded.fields().len()
                        && names
                            .iter()
                            .zip(encoded.fields())
                            .all(|(name, field)| *name == field.name) =>
                {
                    ()
                }
                _ => return Err("enum encoding payload names differ from the logical variant"),
            }
            for (ty, field) in variant.fields.iter().zip(encoded.fields()) {
                let width = match ty {
                    Term::Primitive(crate::Primitive::BitVec(width)) => Some(*width),
                    Term::Primitive(primitive) => primitive
                        .unrestricted_scalar_width_in(target)
                        .map(|w| w as usize),
                    _ => None,
                };
                if width != Some(field.width) {
                    return Err("enum encoding payload type has a different representation");
                }
            }
        }
        Ok(())
    }
}

impl fmt::Display for Enum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(enum (id {}) (name ", self.declaration)?;
        string(f, &self.name)?;
        write!(f, ") (intrinsic {}) (type-parameters", self.is_intrinsic)?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        f.write_str(") (parameter-types")?;
        for domain in &self.parameter_types {
            write!(f, " {domain}")?;
        }
        f.write_str(") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        f.write_str(") (requires")?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        if let Some(encoding) = &self.encoding {
            write!(f, ") (encoding {encoding}")?;
        }
        if let Some(encoding) = &self.symbol_encoding {
            write!(f, ") (encoding {encoding}")?;
        }
        if !self.groups.is_empty() {
            f.write_str(") (groups")?;
            for group in &self.groups {
                f.write_str(" ")?;
                string(f, group)?;
            }
        }
        f.write_str(") (variants")?;
        for variant in &self.variants {
            f.write_str(" (variant (name ")?;
            string(f, &variant.name)?;
            f.write_str(") (shape ")?;
            match &variant.shape {
                VariantShape::Unit => f.write_str("unit")?,
                VariantShape::Tuple => f.write_str("tuple")?,
                VariantShape::Named(names) => {
                    f.write_str("(named")?;
                    for name in names {
                        f.write_str(" ")?;
                        string(f, name)?;
                    }
                    f.write_str(")")?;
                }
            }
            f.write_str(") (fields")?;
            for ty in &variant.fields {
                write!(f, " {ty}")?;
            }
            f.write_str("))")?;
        }
        f.write_str("))")
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Struct {
    /// Ordered declaration input domains; empty is the compact all-Type form.
    pub parameter_types: Vec<Term>,
    pub capabilities: Vec<TraitRequirement>,
    pub requirements: Vec<TypePredicate>,
    pub type_parameters: Vec<DeclarationId>,
    pub declaration: DeclarationId,
    pub name: String,
    pub fields: Vec<(String, Term)>,
    pub packed: PackedMode,
}

impl Struct {
    /// Check completed indices before constructing a concrete layout instance.
    pub fn validate_completed_arguments(
        &self,
        arguments: &[Term],
        fuel: &mut usize,
    ) -> Result<(), crate::nominal_parameters::AdmissionError> {
        crate::nominal_parameters::validate_completed(
            &self.type_parameters,
            &self.parameter_types,
            arguments,
            fuel,
        )
    }

    pub fn parameter_binders(&self) -> Result<Vec<crate::DeclarationParameter>, crate::TypeError> {
        crate::nominal_parameters::binders(&self.type_parameters, &self.parameter_types)
    }
}

impl fmt::Display for Struct {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(struct (id {}) (name ", self.declaration)?;
        string(f, &self.name)?;
        f.write_str(") (type-parameters")?;
        for parameter in &self.type_parameters {
            write!(f, " {parameter}")?;
        }
        f.write_str(") (parameter-types")?;
        for domain in &self.parameter_types {
            write!(f, " {domain}")?;
        }
        f.write_str(") (capabilities")?;
        for capability in &self.capabilities {
            write!(f, " {capability}")?;
        }
        f.write_str(") (requires")?;
        for requirement in &self.requirements {
            write!(f, " {requirement}")?;
        }
        f.write_str(") (fields")?;
        for (name, ty) in &self.fields {
            f.write_str(" (field (name ")?;
            string(f, name)?;
            write!(f, ") (type {ty}))")?;
        }
        match self.packed {
            PackedMode::None => f.write_str("))"),
            PackedMode::Byte => f.write_str(") (packed byte))"),
            PackedMode::Bit => f.write_str(") (packed bit))"),
        }
    }
}

impl fmt::Display for LocalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(local {} {})", self.owner, self.index)
    }
}

impl fmt::Display for SourceRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(index) = self.expansion_index() {
            write!(f, "(generated-source {index})")
        } else {
            write!(f, "(source {} {})", self.start, self.end)
        }
    }
}

impl fmt::Display for Literal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Description(description) => description.fmt(f),
            Self::BitVec { width, words } => {
                write!(f, "(bitvec (width {width}) (words")?;
                for word in words {
                    write!(f, " {word}")?;
                }
                f.write_str("))")
            }
            Self::PendingFloat { spelling, negative } => {
                write!(f, "(pending-float (negative {negative}) (spelling ")?;
                string(f, spelling)?;
                f.write_str("))")
            }
            Self::PendingInteger { spelling, negative } => {
                write!(f, "(pending-integer (negative {negative}) (spelling ")?;
                string(f, spelling)?;
                f.write_str("))")
            }
            Self::Float16(bits) => write!(f, "(float16 (bits \"{bits:04x}\"))"),
            Self::BFloat16(bits) => write!(f, "(bfloat16 (bits \"{bits:04x}\"))"),
            Self::Float32(bits) => write!(f, "(float32 (bits \"{bits:08x}\"))"),
            Self::Float64(bits) => write!(f, "(float64 (bits \"{bits:016x}\"))"),
            Self::SignedInteger(value) => write!(f, "(signed-integer {value})"),
            Self::UnsignedInteger(value) => write!(f, "(unsigned-integer {value})"),
            Self::Bool(value) => write!(f, "(bool {value})"),
            Self::Char(value) => write!(f, "(char {})", *value as u32),
            Self::Symbol(value)
            | Self::String(value)
            | Self::Integer(value)
            | Self::Float(value) => {
                f.write_str(match self {
                    Self::String(_) => "(string ",
                    Self::Symbol(_) => "(symbol ",
                    Self::Integer(_) => "(integer ",
                    _ => "(float ",
                })?;
                string(f, value)?;
                f.write_str(")")
            }
        }
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(expr (type {}) {} {})", self.ty, self.source, self.kind)
    }
}

impl fmt::Display for ExprKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OptionalPresent(inner) => write!(f, "(optional-present {inner})"),
            Self::OptionalAbsent => f.write_str("(optional-absent)"),
            Self::OptionalType(inner) => write!(f, "(optional-type-value {inner})"),
            Self::TraitObjectType {
                interface,
                arguments,
            } => {
                write!(f, "(trait-object-type-value {interface} (arguments")?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                f.write_str("))")
            }
            Self::DynCast(cast) => {
                write!(
                    f,
                    "(dyn-cast (interface {}) (subject {}) (by-pointer {}) (value {})",
                    cast.interface, cast.subject, cast.by_pointer, cast.value
                )?;
                if !cast.env_arguments.is_empty() {
                    f.write_str(" (env-arguments")?;
                    for arg in &cast.env_arguments {
                        write!(f, " {arg}")?;
                    }
                    f.write_str(")")?;
                }
                if !cast.env_identities.is_empty() {
                    f.write_str(" (env-identities")?;
                    for id in &cast.env_identities {
                        write!(f, " {id}")?;
                    }
                    f.write_str(")")?;
                }
                f.write_str(")")
            }
            Self::DynCall(call) => {
                write!(
                    f,
                    "(dyn-call (interface {}) (member {}) (by-value-receiver {}) (receiver {}) (arguments",
                    call.interface, call.member, call.by_value_receiver, call.receiver
                )?;
                for arg in &call.arguments {
                    write!(f, " {arg}")?;
                }
                f.write_str(")")?;
                if !call.parameter_bindings.is_empty() {
                    f.write_str(" (parameter-bindings")?;
                    for binding in &call.parameter_bindings {
                        write!(f, " {binding}")?;
                    }
                    f.write_str(")")?;
                }
                f.write_str(")")
            }
            Self::EffectResume(value) => write!(f, "(effect-resume {value})"),
            Self::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                f.write_str("(effect-handle (outer")?;
                for operation in outer {
                    write!(f, " {operation}")?;
                }
                f.write_str(") (handlers")?;
                for handler in handlers {
                    write!(f, " {handler}")?;
                }
                write!(f, ") (computation {computation}))")
            }
            Self::EffectRun { computation, slots } => {
                f.write_str("(effect-run (slots")?;
                for slot in slots {
                    write!(f, " {slot}")?;
                }
                write!(f, ") (computation {computation}))")
            }
            Self::EffectComputation { effects, body } => {
                f.write_str("(effect-computation (allowed")?;
                for effect in effects {
                    write!(f, " {effect}")?;
                }
                write!(f, ") (body {body}))")
            }
            Self::EffectRequest {
                operation,
                abi,
                allowed_index,
                signature,
                arguments,
            } => {
                write!(
                    f,
                    "(effect-request {operation} (abi {abi}) (allowed-index {allowed_index}) (signature {signature}) (arguments"
                )?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                f.write_str("))")
            }
            Self::AssociatedValue {
                interface,
                member,
                subject,
            } => write!(
                f,
                "(associated-value (interface {interface}) (member {member}) (subject {subject}))"
            ),
            Self::Literal(x) => x.fmt(f),
            Self::Local(x) => x.fmt(f),
            Self::Function(x) => write!(f, "(function-ref {x})"),
            Self::TraitMethod {
                method_arguments,
                interface,
                interface_arguments,
                member,
                subject,
            } => {
                let interface = InterfaceInstance {
                    declaration: *interface,
                    arguments: interface_arguments.clone(),
                };
                write!(
                    f,
                    "(trait-method (interface {interface}) (member {member}) (subject {subject}) (method-arguments"
                )?;
                for argument in method_arguments {
                    write!(f, " {argument}")?;
                }
                write!(f, "))")
            }
            Self::FunctionInstance {
                declaration,
                arguments,
            } => {
                write!(f, "(function-instance {declaration} (arguments")?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                f.write_str("))")
            }
            Self::Closure {
                parameters,
                captures,
                body,
            } => {
                f.write_str("(closure (parameters")?;
                for parameter in parameters {
                    write!(f, " {parameter}")?;
                }
                f.write_str(") (captures")?;
                for capture in captures {
                    write!(f, " {capture}")?;
                }
                write!(f, ") (body {body}))")
            }
            Self::Unit => f.write_str("(unit)"),
            Self::Variant {
                declaration,
                index,
                fields,
            } => {
                write!(f, "(variant {declaration} {index} (fields")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str("))")
            }
            Self::Object { names, fields } => {
                f.write_str("(object (names")?;
                for name in names {
                    match name {
                        None => f.write_str(" (positional)")?,
                        Some(name) => {
                            f.write_str(" (property ")?;
                            crate::display::string(f, name)?;
                            f.write_str(")")?;
                        }
                    }
                }
                f.write_str(") (fields")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str("))")
            }
            Self::AnonymousRecord { fields } => {
                f.write_str("(anonymous-record (fields")?;
                for field in fields {
                    write!(f, " {field}")?;
                }
                f.write_str("))")
            }
            Self::Record {
                declaration,
                fields,
            } => {
                write!(f, "(record (declaration {declaration}) (fields")?;
                for value in fields {
                    write!(f, " {value}")?;
                }
                f.write_str("))")
            }
            Self::AnonymousField { value, name, index } => {
                f.write_str("(record-field-read (name ")?;
                crate::display::string(f, name)?;
                write!(f, ") (index {index}) (value {value}))")
            }
            Self::Field {
                value,
                declaration,
                index,
            } => write!(
                f,
                "(field-read (declaration {declaration}) (index {index}) (value {value}))"
            ),
            Self::Match { value, arms } => {
                write!(f, "(match (value {value}) (arms")?;
                for arm in arms {
                    write!(f, " {arm}")?;
                }
                f.write_str("))")
            }
            Self::Tuple(xs) => {
                f.write_str("(tuple")?;
                for x in xs {
                    write!(f, " {x}")?;
                }
                f.write_str(")")
            }
            Self::Array(xs) => {
                f.write_str("(array")?;
                for x in xs {
                    write!(f, " {x}")?;
                }
                f.write_str(")")
            }
            Self::Block { statements, result } | Self::CallPreparation { statements, result } => {
                f.write_str(if matches!(self, Self::CallPreparation { .. }) {
                    "(call-preparation (statements"
                } else {
                    "(block (statements"
                })?;
                for x in statements {
                    write!(f, " {x}")?;
                }
                f.write_str(") (result")?;
                if let Some(x) = result {
                    write!(f, " {x}")?;
                }
                f.write_str("))")
            }
            Self::Let { binding, value } => write!(f, "(let {binding} {value})"),
            Self::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                write!(f, "(let-pattern (pattern {pattern}) (value {value}) (guard")?;
                if let Some(guard) = guard {
                    write!(f, " {guard}")?;
                }
                f.write_str(") (else")?;
                if let Some(otherwise) = otherwise {
                    write!(f, " {otherwise}")?;
                }
                f.write_str("))")
            }
            Self::BitWritePointer {
                pointer,
                selections,
                value,
            } => {
                write!(f, "(bit-write-pointer (pointer {pointer}) (selections")?;
                for selection in selections {
                    write!(f, " {selection}")?;
                }
                write!(f, ") (value {value}))")
            }
            Self::BitUpdate {
                place,
                storage_type,
                selections,
                value,
            } => {
                write!(
                    f,
                    "(bit-update (place {place}) (storage-type {storage_type}) (selections"
                )?;
                for selection in selections {
                    write!(f, " {selection}")?;
                }
                write!(f, ") (value {value}))")
            }
            Self::BitAssign {
                place,
                storage_type,
                start,
                end,
                value,
            } => write!(
                f,
                "(bit-assign (place {place}) (storage-type {storage_type}) (start {start}) (end {end}) (value {value}))"
            ),
            Self::Assign { place, value } => write!(f, "(assign {place} {value})"),
            Self::Loop { identity, body } => {
                write!(f, "(loop (identity {identity}) (body {body}))")
            }
            Self::Break(identity) => write!(f, "(break {identity})"),
            Self::Continue(identity) => write!(f, "(continue {identity})"),
            Self::RequirePredicate(value) => write!(f, "(require-predicate {value})"),
            Self::EnsurePredicate(value) => write!(f, "(ensure-predicate {value})"),
            Self::CheckPredicate(value) => write!(f, "(check-predicate (condition {value}))"),
            Self::Intrinsic {
                tag,
                inputs,
                binding,
            } => {
                write!(f, "(intrinsic {tag} (binding")?;
                if let Some(binding) = binding {
                    write!(f, " {binding}")?;
                }
                write!(f, ") (inputs")?;
                for input in inputs {
                    write!(f, " {input}")?;
                }
                write!(f, "))")
            }
            Self::UnsafeScope(x) => write!(f, "(unsafe-scope {x})"),
            Self::Discard(x) => write!(f, "(discard {x})"),
            Self::If {
                condition,
                then_branch,
                else_branch,
            } => {
                write!(f, "(if {condition} {then_branch}")?;
                if let Some(x) = else_branch {
                    write!(f, " {x}")?;
                }
                f.write_str(")")
            }
            Self::Return(x) => {
                f.write_str("(return")?;
                if let Some(x) = x {
                    write!(f, " {x}")?;
                }
                f.write_str(")")
            }
            Self::Call {
                callee,
                arguments,
                parameter_bindings,
                env_arguments,
            } => {
                write!(f, "(call (callee {callee}) (parameter-bindings")?;
                for binding in parameter_bindings {
                    write!(f, " {binding}")?;
                }
                f.write_str(") (arguments")?;
                for x in arguments {
                    write!(f, " {x}")?;
                }
                if !env_arguments.is_empty() {
                    f.write_str(") (env-arguments")?;
                    for x in env_arguments {
                        write!(f, " {x}")?;
                    }
                }
                f.write_str("))")
            }
            Self::BitWindow { value, start, end } => write!(
                f,
                "(bit-window (value {value}) (start {start}) (end {end}))"
            ),
            Self::BitIndex(value, index) => {
                write!(f, "(bit-index (value {value}) (index {index}))")
            }
            Self::BitSlice { value, start, end } => {
                write!(f, "(bit-slice (value {value}) (start {start}) (end {end}))")
            }
            Self::TypeValue(ty) => write!(f, "(type-value {ty})"),
            Self::ComptimeValue(value) => write!(f, "(comptime-value {value})"),
            Self::StagedValue(value) => write!(f, "(staged-value {value})"),
            Self::BuildMetadata {
                owner,
                selector,
                entries,
            } => {
                write!(
                    f,
                    "(build-metadata (owner {owner}) (selector {selector}) (entries"
                )?;
                for (alias, provider, value) in entries {
                    write!(
                        f,
                        " (entry (alias {}) (provider {provider}) (value",
                        crate::QuotedDisplay(alias)
                    )?;
                    if let Some(value) = value {
                        write!(f, " {value}")?;
                    } else {
                        f.write_str(" unavailable")?;
                    }
                    f.write_str("))")?;
                }
                f.write_str("))")
            }
            Self::TypeList(elements) => {
                f.write_str("(type-list (elements")?;
                for element in elements {
                    write!(f, " {element}")?;
                }
                f.write_str("))")
            }
            Self::PlannedFunctionInstance {
                arguments, plan, ..
            }
            | Self::NormalFormType {
                arguments, plan, ..
            }
            | Self::ApplyNormalForm {
                arguments, plan, ..
            } => {
                match self {
                    Self::PlannedFunctionInstance { declaration, .. } => {
                        write!(f, "(planned-function-instance (declaration {declaration})")?
                    }
                    Self::NormalFormType { head, .. } => {
                        write!(f, "(normal-form-type-value (head {head})")?
                    }
                    Self::ApplyNormalForm {
                        callee, input_ids, ..
                    } => {
                        write!(f, "(apply-normal-form (callee {callee}) (inputs")?;
                        for id in input_ids {
                            write!(f, " {id}")?;
                        }
                        f.write_str(")")?;
                    }
                    _ => unreachable!(),
                }
                f.write_str(" (arguments")?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                f.write_str(")")?;
                if let Some(plan) = plan {
                    write!(f, " {plan}")?;
                }
                f.write_str(")")
            }
            Self::WithTypeInputs {
                projections,
                preparations,
                parameters,
                arguments,
                body,
            } => {
                write!(
                    f,
                    "(with-type-inputs {} {projections} (parameters",
                    InputSchedule {
                        preparations,
                        ..Default::default()
                    }
                )?;
                for id in parameters {
                    write!(f, " {id}")?;
                }
                f.write_str(") (arguments")?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                write!(f, ") (body {body}))")
            }
            Self::CheckTypeAlias {
                declaration,
                arguments,
                body,
                preparations,
                bindings,
                order,
            } => {
                write!(
                    f,
                    "(check-type-alias (declaration {declaration}) (arguments"
                )?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                f.write_str(") (preparations")?;
                for preparation in preparations {
                    write!(
                        f,
                        " (before {} {})",
                        preparation.before, preparation.expression
                    )?;
                }
                f.write_str(") (bindings")?;
                if let Some(bindings) = bindings {
                    for binding in bindings {
                        write!(f, " {binding}")?;
                    }
                }
                f.write_str(") (order")?;
                if let Some(order) = order {
                    for slot in order {
                        write!(f, " {slot}")?;
                    }
                }
                f.write_str(") (body")?;
                if let Some(body) = body {
                    write!(f, " {body}")?;
                }
                f.write_str("))")
            }
            Self::NominalType {
                preparations,
                bindings,
                order,
                declaration,
                arguments,
            } => {
                write!(
                    f,
                    "(nominal-type-value (declaration {declaration}) (arguments"
                )?;
                for argument in arguments {
                    write!(f, " {argument}")?;
                }
                f.write_str(")")?;
                if let Some(order) = order {
                    f.write_str(" (order")?;
                    for slot in order {
                        write!(f, " {slot}")?;
                    }
                    f.write_str(")")?;
                }
                if let Some(bindings) = bindings {
                    f.write_str(" (bindings")?;
                    for binding in bindings {
                        write!(f, " {binding}")?;
                    }
                    f.write_str(")")?;
                }
                for preparation in preparations {
                    write!(
                        f,
                        " (prepare (before {}) {})",
                        preparation.before, preparation.expression
                    )?;
                }
                f.write_str(")")
            }
            Self::ScalarGreater(left, right) => {
                write!(f, "(scalar-greater (left {left}) (right {right}))")
            }
            Self::ScalarGreaterEqual(left, right) => {
                write!(f, "(scalar-greater-equal (left {left}) (right {right}))")
            }
            Self::ScalarLess(left, right) => {
                write!(f, "(scalar-less (left {left}) (right {right}))")
            }
            Self::ScalarLessEqual(left, right) => {
                write!(f, "(scalar-less-equal (left {left}) (right {right}))")
            }
            Self::ScalarEqual(left, right) => {
                write!(f, "(scalar-equal (left {left}) (right {right}))")
            }
            Self::TemplateEqual(left, right) => {
                write!(f, "(template-equal (left {left}) (right {right}))")
            }
            Self::ListLength(values) => write!(f, "(list-length {values})"),
            Self::TupleLen(subject) => write!(f, "(tuple-len {subject})"),
            Self::TupleElem(packet) => write!(f, "(tuple-elem {packet})"),
            Self::CompileError(message) => write!(f, "(compile-error {message})"),
            Self::EmitDiagnostic(packet) => write!(f, "(emit-diagnostic {packet})"),
            Self::BoundedStackBytes(target) => write!(f, "(bounded-stack-bytes {target})"),
            Self::NewtypeRepresentation(subject) => write!(f, "(newtype-representation {subject})"),
            Self::DefinitionAttributes(subject) => write!(f, "(definition-attributes {subject})"),
            Self::StructFieldTypes(subject) => write!(f, "(struct-field-types {subject})"),
            Self::RecordFieldTypes(subject) => write!(f, "(record-field-types {subject})"),
            Self::ReflectCallable(subject) => write!(f, "(reflect-callable {subject})"),
            Self::TypeId(subject) => write!(f, "(type-id {subject})"),
            Self::TypeName(subject) => write!(f, "(type-name {subject})"),
            Self::BuildStruct(request) => write!(f, "(build-struct {request})"),
            Self::BuildNewtype(request) => write!(f, "(build-newtype {request})"),
            Self::BuildEnum(request) => write!(f, "(build-enum {request})"),
            Self::EnumStructure { subject, query } => {
                write!(f, "(enum-structure (query {query}) {subject})")
            }
            Self::ComptimeFunctionInstance {
                declaration,
                inputs,
            } => {
                write!(
                    f,
                    "(comptime-function-instance (declaration {declaration}) {inputs})"
                )
            }
            Self::ObjectEdit { subject, operation } => {
                write!(f, "(object-edit (operation {operation}) {subject})")
            }
            Self::ObjectQuery { subject, query } => {
                write!(f, "(object-query (query {query}) {subject})")
            }
            Self::StructFieldNames(subject) => write!(f, "(struct-field-names {subject})"),
            Self::RecordFieldNames(subject) => write!(f, "(record-field-names {subject})"),
            Self::ImplicitQuery { kind, operand } => {
                write!(f, "(implicit-query {kind} {operand})")
            }
            Self::TypeHasField { subject, field } => {
                write!(f, "(type-has-field {subject} {field})")
            }
            Self::TypeFieldType { subject, field } => {
                write!(f, "(type-field-type {subject} {field})")
            }
            Self::StructFieldType { subject, field } => {
                write!(f, "(struct-field-type {subject} {field})")
            }
            Self::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                write!(f, "(variant-field-type {subject} {variant} {field})")
            }
            Self::FieldPtr { pointer, field } => {
                write!(f, "(field-ptr {pointer} {field})")
            }
            Self::FieldValue { value, field } => {
                write!(f, "(field-value {value} {field})")
            }
            Self::ComptimeFieldEntry { value, field, ty } => {
                write!(f, "(comptime-field-entry {value} {field} {ty})")
            }
            Self::NamedField { value, name } => {
                write!(f, "(named-field {value} ")?;
                string(f, name)?;
                f.write_str(")")
            }
            Self::ConstructStruct { fields } => {
                write!(f, "(construct-struct {fields})")
            }
            Self::ConstructEnum { variant, fields } => {
                write!(f, "(construct-enum {variant} {fields})")
            }
            Self::EnumVariantIndex(pointer) => {
                write!(f, "(enum-variant-index {pointer})")
            }
            Self::EnumVariantFieldPtr {
                pointer,
                variant,
                field,
            } => {
                write!(f, "(enum-variant-field-ptr {pointer} {variant} {field})")
            }
            Self::TupleAppend { tuple, element } => {
                write!(f, "(tuple-append {tuple} {element})")
            }
            Self::StructFieldSpans(subject) => write!(f, "(struct-field-spans {subject})"),
            Self::StructFieldAttributes(subject) => {
                write!(f, "(struct-field-attributes {subject})")
            }
            Self::RecordFieldSpans(subject) => write!(f, "(record-field-spans {subject})"),
            Self::DeclarationSpan(subject) => write!(f, "(declaration-span {subject})"),
            Self::EnumVariantSpans(subject) => write!(f, "(enum-variant-spans {subject})"),
            Self::EnumVariantAttributes(subject) => {
                write!(f, "(enum-variant-attributes {subject})")
            }
            Self::EnumVariantFieldSpans(subject) => {
                write!(f, "(enum-variant-field-spans {subject})")
            }
            Self::ComptimeEnumVariantIndex(value) => {
                write!(f, "(comptime-enum-variant-index {value})")
            }
            Self::ComptimeEnumVariantFieldValues(value) => {
                write!(f, "(comptime-enum-variant-field-values {value})")
            }
            Self::ListConcat(left, right) => write!(f, "(list-concat {left} {right})"),
            Self::TypeListIndex(values, index) => {
                write!(f, "(type-list-index (values {values}) (index {index}))")
            }
            Self::TypeEqual(left, right) => write!(f, "(type-equal (left {left}) (right {right}))"),
            Self::TypeKind { kind, operand } => {
                write!(f, "(type-kind {kind} (operand {operand}))")
            }
            Self::TypeQualified { qualifier, operand } => {
                write!(f, "(type-qualified {qualifier} (operand {operand}))")
            }
            Self::TypeNotSized { operand } => {
                write!(f, "(type-not-sized (operand {operand}))")
            }
            Self::TypeLayout { query, operand } => {
                write!(f, "(type-layout {query} (operand {operand}))")
            }
            Self::AddressOf(place) => write!(f, "(address-of (place {place}))"),
            Self::ConstAddress { declaration, value } => {
                write!(f, "(const-address (declaration {declaration}) {value})")
            }
            Self::StaticAddress(declaration) => write!(f, "(static-address {declaration})"),
            Self::ReadPointer(pointer) => write!(f, "(read-pointer (pointer {pointer}))"),
            Self::PointerAnonymousField {
                pointer,
                name,
                index,
            } => {
                write!(f, "(pointer-record-field (pointer {pointer}) (name ")?;
                crate::display::string(f, name)?;
                write!(f, ") (index {index}))")
            }
            Self::PointerField {
                pointer,
                declaration,
                index,
            } => write!(
                f,
                "(pointer-field (pointer {pointer}) (declaration {declaration}) (index {index}))"
            ),
            Self::WritePointer { pointer, value } => {
                write!(f, "(write-pointer (pointer {pointer}) (value {value}))")
            }
            Self::PointerType(inner) => write!(f, "(pointer-type-value (pointee {inner}))"),
            Self::ClosureType {
                environment,
                signature,
            } => {
                f.write_str("(closure-type-value (environment")?;
                for field in environment {
                    write!(f, " {field}")?;
                }
                write!(f, ") (signature {signature}))")
            }
            Self::FunctionType {
                comptime,
                comptime_parameters,
                parameters,
            } => {
                write!(
                    f,
                    "(function-type-value (comptime {comptime}) (parameter-stages"
                )?;
                for staged in comptime_parameters {
                    write!(f, " {staged}")?;
                }
                f.write_str(") (parameters")?;
                for parameter in parameters {
                    write!(f, " {parameter}")?;
                }
                f.write_str("))")
            }
            Self::FunctionResultType { signature, result } => write!(
                f,
                "(function-result-type-value (signature {signature}) (result {result}))"
            ),
            Self::BitVecType(width) => write!(f, "(bitvec-type-value (width {width}))"),
            Self::FloatNegate(value) => write!(f, "(float-negate (value {value}))"),
            Self::FloatBinary { op, left, right } => {
                write!(f, "(float-binary (op {op}) (left {left}) (right {right}))")
            }
            Self::IntegerNegate(value) => write!(f, "(integer-negate {value})"),
            Self::IntegerBinary { op, left, right } => {
                write!(f, "(integer-{op} (left {left}) (right {right}))")
            }
            Self::BitConvert(value) => write!(f, "(bit-convert {value})"),
            Self::ErrorConvert { conversion, value } => write!(
                f,
                "(error-convert (conversion {conversion}) (value {value}))"
            ),
            Self::NewtypeConvert(value) => write!(f, "(newtype-convert {value})"),
            Self::BitEqual(a, b) => write!(f, "(bit-equal {a} {b})"),
            Self::EnumName(x) => write!(f, "(enum-name {x})"),
            Self::IntegerRepresentation(x) => write!(f, "(integer-representation {x})"),
            Self::TryIntegerConvert(x) => write!(f, "(try-integer-convert {x})"),
            Self::PrimitiveConvert(x) => write!(f, "(primitive-convert {x})"),
            Self::ComptimeIntegerConvert(x) => write!(f, "(comptime-integer-convert {x})"),
            Self::ComptimeFloatConvert(x) => write!(f, "(comptime-float-convert {x})"),
            Self::SymbolName(x) => write!(f, "(symbol-name {x})"),
            Self::TextQuery { subject, query } => write!(f, "(text-query {query} {subject})"),
            Self::Snapshot(x) => write!(f, "(snapshot {x})"),
            Self::TakeBits(x) => write!(f, "(take-bits {x})"),
            Self::Not(x) => write!(f, "(not {x})"),
            Self::BitConcat(a, b) => write!(f, "(bit-concat {a} {b})"),
            Self::And(a, b) => write!(f, "(and {a} {b})"),
            Self::Or(a, b) => write!(f, "(or {a} {b})"),
            Self::PublishLocalDef { template, captures } => {
                write!(f, "(publish-local-def {template} (captures")?;
                for (binding, value) in captures {
                    write!(f, " ({binding} {value})")?;
                }
                f.write_str("))")
            }
            Self::MemoryCellView(v) => write!(f, "(memory-cell-view {v})"),
            Self::MemoryRefCellView { target, range } => {
                write!(f, "(memory-refcell-view {target}")?;
                if let Some(range) = range {
                    write!(f, " (range {range})")?;
                }
                f.write_str(")")
            }
            Self::MemoryViewRoot(root) => write!(f, "(memory-view-root {root})"),
            Self::MemoryViewUnion(views) => {
                f.write_str("(memory-view-union")?;
                for v in views {
                    write!(f, " {v}")?;
                }
                f.write_str(")")
            }
            Self::MemoryViewEmpty => f.write_str("(memory-view-empty)"),
            Self::MemoryStrView(v) => write!(f, "(memory-str-view {v})"),
            Self::MemoryAddrPtr(v) => write!(f, "(memory-addr-ptr {v})"),
            Self::MemoryEffectAtomic { kind, view, target } => {
                write!(f, "(memory-effect {kind}")?;
                if let Some(v) = view {
                    write!(f, " (view {v})")?;
                }
                if let Some(t) = target {
                    write!(f, " (target {t})")?;
                }
                f.write_str(")")
            }
            Self::MemoryEffectJoin(a, b) => write!(f, "(memory-effect-join {a} {b})"),
            Self::MemorySeparated(a, b) => write!(f, "(memory-separated {a} {b})"),
            Self::AssertReachability { value, targets } => {
                write!(f, "(assert-reachability {value} (targets")?;
                for t in targets {
                    write!(f, " {t}")?;
                }
                f.write_str("))")
            }
        }
    }
}

impl fmt::Display for Package {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(nir-package")?;
        if !self.observed_associated_types.is_empty() {
            write!(f, "\n {}", self.observed_associated_types)?;
        }
        if !self.formed_nullary_nominals.is_empty() {
            write!(f, " {}", self.formed_nullary_nominals)?;
        }
        if !self.refinements.is_empty() {
            write!(f, "\n {}", self.refinements)?;
        }
        if !self.builtin_implementation_packages.is_empty() {
            f.write_str(" (builtin-implementation-packages")?;
            for package in &self.builtin_implementation_packages {
                write!(f, " {package}")?;
            }
            f.write_str(")")?;
        }
        if self.definition_identity_cursor != 0 {
            write!(
                f,
                " (definition-identity-cursor {})",
                self.definition_identity_cursor
            )?;
        }
        if let Some(target) = self.target {
            write!(f, "\n {target}")?;
        }
        for test in &self.tests {
            write!(f, "\n (test-entry {test})")?;
        }
        for instance in &self.runtime_instances {
            write!(f, "\n {instance}")?;
        }

        if !self.quote_templates.is_empty() {
            write!(f, " (quote-identity-cursor {})", self.quote_identity_cursor)?;
        }
        for ((start, end), declaration) in &self.internal_return_empty_replacements {
            write!(
                f,
                "\n (internal-return-empty-replacement (source {start} {end}) (packet {declaration}))"
            )?;
        }
        for declaration in &self.internal_return_packets {
            write!(f, "\n (internal-return-packet {declaration})")?;
        }
        for (index, origin) in self.expansion_sources.iter().enumerate() {
            write!(f, "\n (expansion-source {index} {origin})")?;
        }
        for effect in &self.effects {
            write!(f, "\n {effect}")?;
        }
        for link in &self.method_links {
            write!(f, "\n {link}")?;
        }
        for identity in &self.runtime_function_identities {
            write!(f, "\n {identity}")?;
        }
        for identity in &self.open_function_identities {
            write!(f, "\n (open-function-identity {identity})")?;
        }
        for declaration in &self.function_parameters {
            write!(f, "\n {declaration}")?;
        }
        for head in &self.normal_forms {
            write!(f, "\n {head}")?;
        }
        for (head, ty) in &self.normal_form_results {
            write!(f, "\n (normal-form-result {head} {ty})")?;
        }
        for definition in &self.traits {
            write!(f, "\n {definition}")?;
        }
        for definition in &self.implementations {
            write!(f, "\n {definition}")?;
        }
        for definition in &self.enums {
            write!(f, "\n {definition}")?;
        }
        for contract in &self.alias_contracts {
            write!(f, "\n {contract}")?;
        }
        for definition in &self.newtypes {
            write!(f, "\n {definition}")?;
        }
        for definition in &self.structs {
            write!(f, "\n {definition}")?;
        }
        for template in &self.quote_templates {
            write!(f, "\n (quote-template {template})")?;
        }
        for function in &self.functions {
            write!(f, "\n {function}")?;
        }
        for instance in &self.dispatch_instances {
            write!(f, "\n {instance}")?;
        }
        if !self.definition_attributes.is_empty() {
            write!(f, "\n {}", self.definition_attributes)?;
        }
        if !self.member_attributes.is_empty() {
            write!(f, "\n {}", self.member_attributes)?;
        }
        if !self.volatile_storage.is_empty() {
            write!(f, "\n {}", self.volatile_storage)?;
        }
        if !self.layout_alignments.is_empty() {
            write!(f, "\n {}", self.layout_alignments)?;
        }
        if !self.match_plans.is_empty() {
            write!(f, "\n {}", self.match_plans)?;
        }
        if !self.safety_contracts.is_empty() {
            write!(f, "\n {}", self.safety_contracts)?;
        }
        if !self.contract_boundaries.is_empty() {
            f.write_str("\n (contract-boundaries")?;
            for (decl, boundary) in &self.contract_boundaries {
                write!(f, " (boundary {decl} {boundary})")?;
            }
            f.write_str(")")?;
        }
        if !self.runtime_domains.is_empty() {
            f.write_str("\n (runtime-domains")?;
            for (runtime, domain) in &self.runtime_domains {
                write!(f, " (runtime-domain {runtime} {domain})")?;
            }
            f.write_str(")")?;
        }
        if !self.package_metadata.is_empty() {
            f.write_str("\n (package-metadata")?;
            for (pkg, meta) in &self.package_metadata {
                write!(f, " (package {pkg} {meta})")?;
            }
            f.write_str(")")?;
        }
        if !self.declaration_paths.is_empty() {
            f.write_str("\n (declaration-paths")?;
            for (declaration, path) in self.declaration_paths.iter() {
                write!(f, " (entry {declaration} {path})")?;
            }
            f.write_str(")")?;
        }
        if !self.global_runtime_deliveries.is_empty() {
            f.write_str("\n (global-runtime-deliveries")?;
            for (runtime, expr) in &self.global_runtime_deliveries {
                write!(f, " (delivery {runtime} {expr})")?;
            }
            f.write_str(")")?;
        }
        if !self.statics.is_empty() {
            f.write_str("\n (statics")?;
            for entry in &self.statics {
                write!(f, " {entry}")?;
            }
            f.write_str(")")?;
        }
        if !self.named_implementations.is_empty() {
            f.write_str("\n (named-implementations")?;
            for (declaration, name) in &self.named_implementations {
                write!(f, " (named-impl {declaration} ")?;
                string(f, name)?;
                f.write_str(")")?;
            }
            f.write_str(")")?;
        }
        if !self.impl_slot_keys.is_empty() {
            f.write_str("\n (impl-slot-keys")?;
            for (declaration, slot) in &self.impl_slot_keys {
                write!(f, " (entry {declaration} {slot})")?;
            }
            f.write_str(")")?;
        }
        f.write_str(")\n")
    }
}

impl Expr {
    /// A statically named function and its declaration inputs, before deciding
    /// whether the consumer needs its identity, template or executable code.
    pub fn named_function(&self) -> Option<(DeclarationId, &[Term])> {
        match &self.kind {
            ExprKind::Function(declaration) => Some((*declaration, &[])),
            ExprKind::FunctionInstance {
                declaration,
                arguments,
            } => Some((*declaration, arguments)),
            _ => None,
        }
    }

    /// A discarded void expression has no separate value to retire. Lowering
    /// commonly gives the statement wrapper and its child the same range; the
    /// child's full-expression hook owns that boundary exactly once.
    pub fn shares_discard_temporary_boundary(&self) -> bool {
        matches!(&self.kind, ExprKind::Discard(inner)
            if self.source == inner.source && matches!(inner.ty, Term::Primitive(crate::Primitive::Void))
                && !matches!(inner.kind, ExprKind::Block {..} | ExprKind::CallPreparation {..}
                    | ExprKind::EffectComputation {..} | ExprKind::EffectRun {..}))
    }

    /// Unwrap zero-boundary wrappers sharing the same span to detect whether an
    /// arm/branch body already owns a `Block` or `CallPreparation` scope end.
    pub fn opens_block_scope(&self) -> bool {
        let mut current = self;
        while let ExprKind::UnsafeScope(inner) | ExprKind::Snapshot(inner) = &current.kind {
            if current.source != inner.source {
                return false;
            }
            current = inner;
        }
        matches!(
            current.kind,
            ExprKind::Block { .. } | ExprKind::CallPreparation { .. }
        )
    }

    pub(crate) fn with_parameter_substitution(
        &self,
        substitution: &ParameterSubstitution<'_, '_>,
    ) -> Result<Self, crate::TypeError> {
        let mut value = self.clone();
        value.rewrite_types(&mut |ty| substitution.term(ty))?;
        Ok(value)
    }

    /// Specialize type-bearing structure using explicitly sorted declaration
    /// inputs. Value locals and runtime erasure remain the instantiation pass's
    /// responsibility; this operation does not invent runtime values.
    pub fn instantiate_parameters(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::for_fragments(parameters, arguments)?;
        self.with_parameter_substitution(&substitution)
    }

    pub fn instantiate_parameters_in_scope(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
        frames: &[Vec<crate::Sort>],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::in_scope(parameters, arguments, frames)?;
        self.with_parameter_substitution(&substitution)
    }

    /// Specialize a declaration-owned template using completed parameter
    /// domains. Full value/formation admission belongs to the caller.
    pub fn instantiate_declaration_parameters_bounded(
        &self,
        parameters: &[DeclarationId],
        domains: &[Term],
        arguments: &[Term],
        frames: &[Vec<crate::Sort>],
        fuel: &mut usize,
    ) -> Result<Self, crate::type_computations::Error> {
        let substitution =
            crate::DeclarationSubstitution::bounded(parameters, domains, arguments, frames, fuel)?;
        substitution
            .instantiate_expression_bounded(self, fuel)
            .map_err(Into::into)
    }

    /// Substitute type annotations throughout a checked template, including
    /// closure captures, defaults and nested generic function references.
    pub fn instantiate_types(
        &self,
        parameters: &[DeclarationId],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let mut value = self.clone();
        value.rewrite_types(&mut |ty| ty.instantiate_types(parameters, arguments))?;
        Ok(value)
    }

    /// Substitute annotations with explicit caller frames without changing term identity.
    pub fn instantiate_types_in_scope(
        &self,
        parameters: &[DeclarationId],
        arguments: &[Term],
        frames: &[Vec<crate::Sort>],
    ) -> Result<Self, crate::TypeError> {
        let mut value = self.clone();
        value.rewrite_types(&mut |ty| {
            ty.instantiate_types_in_scope(parameters, arguments, frames)
        })?;
        Ok(value)
    }

    /// Rewrite every type-bearing annotation and operand in deterministic structural order.
    /// The callback owns recursive Term rewriting. On error this working copy
    /// may be partially changed; callers must discard it rather than publish it.
    pub fn rewrite_types<E>(
        &mut self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
    ) -> Result<(), E> {
        self.rewrite_with(&mut TypeRewriter(transform))
    }

    /// Move annotations between equivalent binding frames. Only use for maps
    /// that rename references; supplying values requires ordinary specialization.
    pub fn relocate_slots(
        &mut self,
        slots: &[Option<(usize, crate::Sort)>],
    ) -> Result<(), crate::TypeError> {
        self.rewrite_with(&mut SlotRelocation(slots))
    }

    /// Rewrite a private expression tree, including binding/control identities.
    /// Callbacks run before children. This deliberately shares the exhaustive
    /// traversal used by type substitution so new operations cannot be skipped.
    pub fn rewrite_with<R: Rewriter>(&mut self, rewriter: &mut R) -> Result<(), R::Error> {
        // Generated code can contain long chains of scopes and operations.
        // Visit ordinary children using a heap frontier in the same preorder
        // as recursive rewriting. Specialized nodes retain their own handling
        // when child rewrites affect a parent's metadata or pattern domain.
        enum Work<'a> {
            Expr(&'a mut Expr),
            Capture(&'a mut Capture),
            ClosureBody(&'a mut Arc<Expr>),
        }
        let mut work = vec![Work::Expr(self)];
        while let Some(next) = work.pop() {
            let expr = match next {
                Work::Expr(expr) => expr,
                Work::Capture(capture) => {
                    rewriter.ty(&mut capture.ty)?;
                    if let Some(value) = &mut capture.value {
                        work.push(Work::Expr(value));
                    }
                    continue;
                }
                // Clone shared code only once all earlier captures succeeded.
                Work::ClosureBody(body) => Arc::make_mut(body),
            };
            if !rewriter.expression(expr)? {
                continue;
            }
            rewriter.ty(&mut expr.ty)?;
            if let ExprKind::Intrinsic {
                binding: Some(binding),
                ..
            } = &mut expr.kind
            {
                binding.rewrite_pending(R::SPECIALIZE, &mut |ty| rewriter.ty(ty))?;
            }
            if !matches!(
                &expr.kind,
                ExprKind::Block { .. }
                    | ExprKind::CallPreparation { .. }
                    | ExprKind::AnonymousField { .. }
                    | ExprKind::Field { .. }
                    | ExprKind::Let { .. }
                    | ExprKind::Assign { .. }
                    | ExprKind::UnsafeScope(_)
                    | ExprKind::Discard(_)
                    | ExprKind::RequirePredicate(_)
                    | ExprKind::EnsurePredicate(_)
                    | ExprKind::CheckPredicate(_)
                    | ExprKind::BitSlice { .. }
                    | ExprKind::AddressOf(_)
                    | ExprKind::ConstAddress { .. }
                    | ExprKind::ReadPointer(_)
                    | ExprKind::PointerAnonymousField { .. }
                    | ExprKind::PointerField { .. }
                    | ExprKind::OptionalPresent(_)
                    | ExprKind::OptionalType(_)
                    | ExprKind::PointerType(_)
                    | ExprKind::ListLength(_)
                    | ExprKind::TupleLen(_)
                    | ExprKind::TupleElem(_)
                    | ExprKind::CompileError(_)
                    | ExprKind::EmitDiagnostic(_)
                    | ExprKind::BoundedStackBytes(_)
                    | ExprKind::NewtypeRepresentation(_)
                    | ExprKind::DefinitionAttributes(_)
                    | ExprKind::StructFieldTypes(_)
                    | ExprKind::RecordFieldTypes(_)
                    | ExprKind::ReflectCallable(_)
                    | ExprKind::TypeId(_)
                    | ExprKind::TypeName(_)
                    | ExprKind::BuildStruct(_)
                    | ExprKind::BuildNewtype(_)
                    | ExprKind::BuildEnum(_)
                    | ExprKind::EnumStructure { .. }
                    | ExprKind::ObjectQuery { .. }
                    | ExprKind::ObjectEdit { .. }
                    | ExprKind::ComptimeFunctionInstance { .. }
                    | ExprKind::StructFieldNames(_)
                    | ExprKind::RecordFieldNames(_)
                    | ExprKind::ImplicitQuery { .. }
                    | ExprKind::TypeHasField { .. }
                    | ExprKind::TypeFieldType { .. }
                    | ExprKind::StructFieldType { .. }
                    | ExprKind::VariantFieldType { .. }
                    | ExprKind::FieldPtr { .. }
                    | ExprKind::FieldValue { .. }
                    | ExprKind::ComptimeFieldEntry { .. }
                    | ExprKind::NamedField { .. }
                    | ExprKind::ConstructStruct { .. }
                    | ExprKind::ConstructEnum { .. }
                    | ExprKind::EnumVariantIndex(_)
                    | ExprKind::EnumVariantFieldPtr { .. }
                    | ExprKind::TupleAppend { .. }
                    | ExprKind::StructFieldSpans(_)
                    | ExprKind::StructFieldAttributes(_)
                    | ExprKind::RecordFieldSpans(_)
                    | ExprKind::DeclarationSpan(_)
                    | ExprKind::EnumVariantSpans(_)
                    | ExprKind::EnumVariantAttributes(_)
                    | ExprKind::EnumVariantFieldSpans(_)
                    | ExprKind::ComptimeEnumVariantIndex(_)
                    | ExprKind::ComptimeEnumVariantFieldValues(_)
                    | ExprKind::BitVecType(_)
                    | ExprKind::IntegerNegate(_)
                    | ExprKind::FloatNegate(_)
                    | ExprKind::BitConvert(_)
                    | ExprKind::NewtypeConvert(_)
                    | ExprKind::Snapshot(_)
                    | ExprKind::TakeBits(_)
                    | ExprKind::TextQuery { subject: _, .. }
                    | ExprKind::IntegerRepresentation(_)
                    | ExprKind::TryIntegerConvert(_)
                    | ExprKind::PrimitiveConvert(_)
                    | ExprKind::ComptimeIntegerConvert(_)
                    | ExprKind::ComptimeFloatConvert(_)
                    | ExprKind::SymbolName(_)
                    | ExprKind::EnumName(_)
                    | ExprKind::TypeKind { .. }
                    | ExprKind::TypeQualified { .. }
                    | ExprKind::TypeNotSized { .. }
                    | ExprKind::TypeLayout { .. }
                    | ExprKind::Not(_)
                    | ExprKind::Loop { .. }
                    | ExprKind::WritePointer { .. }
                    | ExprKind::FunctionResultType { .. }
                    | ExprKind::IntegerBinary { .. }
                    | ExprKind::FloatBinary { .. }
                    | ExprKind::ScalarLess(_, _)
                    | ExprKind::ScalarGreater(_, _)
                    | ExprKind::ScalarGreaterEqual(_, _)
                    | ExprKind::ScalarLessEqual(_, _)
                    | ExprKind::TemplateEqual(_, _)
                    | ExprKind::ScalarEqual(_, _)
                    | ExprKind::TypeEqual(_, _)
                    | ExprKind::ListConcat(_, _)
                    | ExprKind::TypeListIndex(_, _)
                    | ExprKind::BitEqual(_, _)
                    | ExprKind::BitConcat(_, _)
                    | ExprKind::BitIndex(_, _)
                    | ExprKind::And(_, _)
                    | ExprKind::Or(_, _)
                    | ExprKind::BitWindow { .. }
                    | ExprKind::If { .. }
                    | ExprKind::Return(_)
                    | ExprKind::Call { .. }
                    | ExprKind::DynCast(_)
                    | ExprKind::DynCall(_)
                    | ExprKind::TraitObjectType { .. }
                    | ExprKind::FunctionType { .. }
                    | ExprKind::TypeList(_)
                    | ExprKind::Intrinsic { .. }
                    | ExprKind::Tuple(_)
                    | ExprKind::Object { .. }
                    | ExprKind::AnonymousRecord { .. }
                    | ExprKind::Record { .. }
                    | ExprKind::Variant { .. }
                    | ExprKind::ClosureType { .. }
                    | ExprKind::Closure { .. }
                    | ExprKind::EffectResume(_)
                    | ExprKind::EffectRun { .. }
                    | ExprKind::EffectComputation { .. }
                    | ExprKind::EffectRequest { .. }
                    | ExprKind::BuildMetadata { .. }
                    | ExprKind::PublishLocalDef { .. }
                    | ExprKind::MemoryCellView(_)
                    | ExprKind::MemoryRefCellView { .. }
                    | ExprKind::MemoryViewRoot(_)
                    | ExprKind::MemoryViewUnion(_)
                    | ExprKind::MemoryViewEmpty
                    | ExprKind::MemoryStrView(_)
                    | ExprKind::MemoryAddrPtr(_)
                    | ExprKind::MemoryEffectAtomic { .. }
                    | ExprKind::MemoryEffectJoin(_, _)
                    | ExprKind::MemorySeparated(_, _)
                    | ExprKind::AssertReachability { .. }
            ) {
                stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
                    expr.rewrite_operation(rewriter)
                })?;
                continue;
            }
            match &mut expr.kind {
                ExprKind::BuildMetadata {
                    entries, selector, ..
                } => {
                    for (_, _, value) in entries {
                        if let Some(value) = value {
                            rewriter.ty(value)?;
                        }
                    }
                    work.push(Work::Expr(selector));
                }
                ExprKind::ComptimeFunctionInstance { inputs, .. } => {
                    for identity in inputs.observations.values_mut() {
                        rewriter.ty(identity)?;
                    }
                    work.extend(inputs.expressions_mut().rev().map(Work::Expr));
                }
                ExprKind::Block { statements, result }
                | ExprKind::CallPreparation { statements, result } => {
                    if let Some(result) = result {
                        work.push(Work::Expr(result));
                    }
                    work.extend(statements.iter_mut().rev().map(Work::Expr));
                }
                ExprKind::AnonymousField { value, .. }
                | ExprKind::Field { value, .. }
                | ExprKind::Let { value, .. }
                | ExprKind::Assign { value, .. }
                | ExprKind::UnsafeScope(value)
                | ExprKind::Discard(value)
                | ExprKind::RequirePredicate(value)
                | ExprKind::EnsurePredicate(value)
                | ExprKind::CheckPredicate(value)
                | ExprKind::BitSlice { value, .. }
                | ExprKind::AddressOf(value)
                | ExprKind::ConstAddress { value, .. }
                | ExprKind::ReadPointer(value)
                | ExprKind::PointerAnonymousField { pointer: value, .. }
                | ExprKind::PointerField { pointer: value, .. }
                | ExprKind::OptionalPresent(value)
                | ExprKind::OptionalType(value)
                | ExprKind::PointerType(value)
                | ExprKind::ListLength(value)
                | ExprKind::TupleLen(value)
                | ExprKind::TupleElem(value)
                | ExprKind::CompileError(value)
                | ExprKind::EmitDiagnostic(value)
                | ExprKind::BoundedStackBytes(value)
                | ExprKind::NewtypeRepresentation(value)
                | ExprKind::DefinitionAttributes(value)
                | ExprKind::StructFieldTypes(value)
                | ExprKind::RecordFieldTypes(value)
                | ExprKind::ReflectCallable(value)
                | ExprKind::TypeId(value)
                | ExprKind::TypeName(value)
                | ExprKind::BuildStruct(value)
                | ExprKind::BuildNewtype(value)
                | ExprKind::BuildEnum(value)
                | ExprKind::EnumStructure { subject: value, .. }
                | ExprKind::ObjectQuery { subject: value, .. }
                | ExprKind::ObjectEdit { subject: value, .. }
                | ExprKind::StructFieldNames(value)
                | ExprKind::RecordFieldNames(value)
                | ExprKind::ImplicitQuery { operand: value, .. }
                | ExprKind::NamedField { value, .. }
                | ExprKind::ConstructStruct { fields: value }
                | ExprKind::EnumVariantIndex(value)
                | ExprKind::StructFieldSpans(value)
                | ExprKind::StructFieldAttributes(value)
                | ExprKind::RecordFieldSpans(value)
                | ExprKind::DeclarationSpan(value)
                | ExprKind::EnumVariantSpans(value)
                | ExprKind::EnumVariantAttributes(value)
                | ExprKind::EnumVariantFieldSpans(value)
                | ExprKind::ComptimeEnumVariantIndex(value)
                | ExprKind::ComptimeEnumVariantFieldValues(value)
                | ExprKind::BitVecType(value)
                | ExprKind::IntegerNegate(value)
                | ExprKind::FloatNegate(value)
                | ExprKind::BitConvert(value)
                | ExprKind::NewtypeConvert(value)
                | ExprKind::Snapshot(value)
                | ExprKind::TakeBits(value)
                | ExprKind::TextQuery { subject: value, .. }
                | ExprKind::IntegerRepresentation(value)
                | ExprKind::TryIntegerConvert(value)
                | ExprKind::PrimitiveConvert(value)
                | ExprKind::ComptimeIntegerConvert(value)
                | ExprKind::ComptimeFloatConvert(value)
                | ExprKind::SymbolName(value)
                | ExprKind::EnumName(value)
                | ExprKind::TypeKind { operand: value, .. }
                | ExprKind::TypeQualified { operand: value, .. }
                | ExprKind::TypeNotSized { operand: value }
                | ExprKind::TypeLayout { operand: value, .. }
                | ExprKind::Not(value)
                | ExprKind::Loop { body: value, .. } => work.push(Work::Expr(value)),
                ExprKind::WritePointer {
                    pointer: a,
                    value: b,
                }
                | ExprKind::FunctionResultType {
                    signature: a,
                    result: b,
                }
                | ExprKind::IntegerBinary {
                    left: a, right: b, ..
                }
                | ExprKind::FloatBinary {
                    left: a, right: b, ..
                }
                | ExprKind::ScalarLess(a, b)
                | ExprKind::ScalarGreater(a, b)
                | ExprKind::ScalarGreaterEqual(a, b)
                | ExprKind::ScalarLessEqual(a, b)
                | ExprKind::TemplateEqual(a, b)
                | ExprKind::ScalarEqual(a, b)
                | ExprKind::TypeEqual(a, b)
                | ExprKind::ListConcat(a, b)
                | ExprKind::TypeListIndex(a, b)
                | ExprKind::TypeHasField {
                    subject: a,
                    field: b,
                }
                | ExprKind::TypeFieldType {
                    subject: a,
                    field: b,
                }
                | ExprKind::StructFieldType {
                    subject: a,
                    field: b,
                }
                | ExprKind::FieldPtr {
                    pointer: a,
                    field: b,
                }
                | ExprKind::FieldValue { value: a, field: b }
                | ExprKind::ConstructEnum {
                    variant: a,
                    fields: b,
                }
                | ExprKind::TupleAppend {
                    tuple: a,
                    element: b,
                }
                | ExprKind::BitEqual(a, b)
                | ExprKind::BitConcat(a, b)
                | ExprKind::BitIndex(a, b)
                | ExprKind::And(a, b)
                | ExprKind::Or(a, b) => {
                    work.push(Work::Expr(b));
                    work.push(Work::Expr(a));
                }
                ExprKind::BitWindow { value, start, end } => {
                    work.push(Work::Expr(end));
                    work.push(Work::Expr(start));
                    work.push(Work::Expr(value));
                }
                ExprKind::EnumVariantFieldPtr {
                    pointer,
                    variant,
                    field,
                } => {
                    work.push(Work::Expr(field));
                    work.push(Work::Expr(variant));
                    work.push(Work::Expr(pointer));
                }
                ExprKind::VariantFieldType {
                    subject,
                    variant,
                    field,
                } => {
                    work.push(Work::Expr(field));
                    work.push(Work::Expr(variant));
                    work.push(Work::Expr(subject));
                }
                ExprKind::ComptimeFieldEntry { value, field, ty } => {
                    work.push(Work::Expr(ty));
                    work.push(Work::Expr(field));
                    work.push(Work::Expr(value));
                }
                ExprKind::If {
                    condition,
                    then_branch,
                    else_branch,
                } => {
                    if let Some(value) = else_branch {
                        work.push(Work::Expr(value));
                    }
                    work.push(Work::Expr(then_branch));
                    work.push(Work::Expr(condition));
                }
                ExprKind::Return(value) => {
                    if let Some(value) = value {
                        work.push(Work::Expr(value));
                    }
                }
                ExprKind::Call {
                    callee,
                    arguments,
                    env_arguments,
                    ..
                } => {
                    work.extend(env_arguments.iter_mut().rev().map(Work::Expr));
                    work.extend(
                        arguments
                            .iter_mut()
                            .rev()
                            .map(|argument| Work::Expr(&mut argument.value)),
                    );
                    work.push(Work::Expr(callee));
                }
                ExprKind::TraitObjectType { arguments, .. } => {
                    work.extend(arguments.iter_mut().rev().map(Work::Expr));
                }
                ExprKind::DynCast(cast) => {
                    rewriter.ty(&mut cast.subject)?;
                    for argument in &mut cast.interface.arguments {
                        rewriter.ty(argument)?;
                    }
                    for identity in &mut cast.env_identities {
                        rewriter.ty(identity)?;
                    }
                    work.extend(cast.env_arguments.iter_mut().rev().map(Work::Expr));
                    work.push(Work::Expr(&mut cast.value));
                }
                ExprKind::DynCall(call) => {
                    for argument in &mut call.interface.arguments {
                        rewriter.ty(argument)?;
                    }
                    work.extend(
                        call.arguments
                            .iter_mut()
                            .rev()
                            .map(|argument| Work::Expr(&mut argument.value)),
                    );
                    work.push(Work::Expr(&mut call.receiver));
                }
                ExprKind::FunctionType {
                    parameters: fields, ..
                }
                | ExprKind::TypeList(fields)
                | ExprKind::Array(fields)
                | ExprKind::Intrinsic { inputs: fields, .. }
                | ExprKind::Tuple(fields)
                | ExprKind::Object { fields, .. }
                | ExprKind::AnonymousRecord { fields }
                | ExprKind::Record { fields, .. }
                | ExprKind::Variant { fields, .. } => {
                    work.extend(fields.iter_mut().rev().map(Work::Expr))
                }
                ExprKind::Closure { captures, body, .. } => {
                    work.push(Work::ClosureBody(body));
                    work.extend(captures.iter_mut().rev().map(Work::Capture));
                }
                ExprKind::PublishLocalDef { captures, .. } => {
                    work.extend(
                        captures
                            .iter_mut()
                            .rev()
                            .map(|(_, value)| Work::Expr(value)),
                    );
                }
                ExprKind::MemoryCellView(v)
                | ExprKind::MemoryStrView(v)
                | ExprKind::MemoryAddrPtr(v) => {
                    work.push(Work::Expr(v));
                }
                ExprKind::MemoryRefCellView { target, range } => {
                    if let Some(r) = range {
                        work.push(Work::Expr(r));
                    }
                    work.push(Work::Expr(target));
                }
                ExprKind::MemoryViewRoot(_) | ExprKind::MemoryViewEmpty => {}
                ExprKind::MemoryViewUnion(views) => {
                    work.extend(views.iter_mut().rev().map(Work::Expr));
                }
                ExprKind::MemoryEffectAtomic { view, target, .. } => {
                    if let Some(t) = target {
                        work.push(Work::Expr(t));
                    }
                    if let Some(v) = view {
                        work.push(Work::Expr(v));
                    }
                }
                ExprKind::MemoryEffectJoin(a, b) | ExprKind::MemorySeparated(a, b) => {
                    work.push(Work::Expr(b));
                    work.push(Work::Expr(a));
                }
                ExprKind::AssertReachability { value, targets } => {
                    work.extend(targets.iter_mut().rev().map(Work::Expr));
                    work.push(Work::Expr(value));
                }
                ExprKind::ClosureType {
                    environment,
                    signature,
                } => {
                    work.push(Work::Expr(signature));
                    work.extend(environment.iter_mut().rev().map(Work::Expr));
                }
                ExprKind::EffectResume(value)
                | ExprKind::EffectRun {
                    computation: value, ..
                } => work.push(Work::Expr(value)),
                ExprKind::EffectComputation { effects, body } => {
                    for operation in effects {
                        for argument in &mut operation.arguments {
                            rewriter.ty(argument)?;
                        }
                    }
                    work.push(Work::Expr(body));
                }
                ExprKind::EffectRequest {
                    operation,
                    signature,
                    arguments,
                    ..
                } => {
                    for argument in &mut operation.arguments {
                        rewriter.ty(argument)?;
                    }
                    rewriter.ty(signature)?;
                    work.extend(arguments.iter_mut().rev().map(Work::Expr));
                }
                _ => unreachable!("specialized nodes were dispatched before borrowing children"),
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn rewrite_operation<R: Rewriter>(&mut self, rewriter: &mut R) -> Result<(), R::Error> {
        match &mut self.kind {
            ExprKind::ErrorConvert { conversion, value } => {
                let was_error = matches!(value.ty, Term::ErrorResult { .. });
                value.rewrite_with(rewriter)?;
                if *conversion == crate::error_results::Conversion::Success
                    && !was_error
                    && matches!(value.ty, Term::ErrorResult { .. })
                {
                    // A generic success domain can itself acquire an error
                    // qualifier. Preserve its selected branch after flattening.
                    *conversion = crate::error_results::Conversion::Embed;
                }
            }

            ExprKind::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                computation.rewrite_with(rewriter)?;
                for operation in outer {
                    for argument in &mut operation.arguments {
                        rewriter.ty(argument)?;
                    }
                }
                for handler in handlers {
                    for argument in &mut handler.operation.arguments {
                        rewriter.ty(argument)?;
                    }
                    rewriter.ty(&mut handler.signature)?;
                    for arm in &mut handler.arms {
                        arm.pattern.rewrite_with(rewriter)?;
                        if let Some(guard) = &mut arm.guard {
                            guard.rewrite_with(rewriter)?;
                        }
                        arm.body.rewrite_with(rewriter)?;
                    }
                }
            }
            ExprKind::EffectResume(computation) | ExprKind::EffectRun { computation, .. } => {
                computation.rewrite_with(rewriter)?
            }
            ExprKind::EffectComputation { effects, body } => {
                for operation in effects {
                    for argument in &mut operation.arguments {
                        rewriter.ty(argument)?;
                    }
                }
                body.rewrite_with(rewriter)?;
            }
            ExprKind::EffectRequest {
                operation,
                signature,
                arguments,
                ..
            } => {
                for argument in &mut operation.arguments {
                    rewriter.ty(argument)?;
                }
                rewriter.ty(signature)?;
                for argument in arguments {
                    argument.rewrite_with(rewriter)?;
                }
            }
            ExprKind::AssociatedValue {
                interface, subject, ..
            } => {
                rewriter.ty(subject)?;
                for argument in &mut interface.arguments {
                    rewriter.ty(argument)?;
                }
            }
            ExprKind::BuildMetadata {
                entries, selector, ..
            } => {
                for (_, _, value) in entries {
                    if let Some(value) = value {
                        rewriter.ty(value)?;
                    }
                }
                selector.rewrite_with(rewriter)?;
            }
            ExprKind::TypeValue(ty) => {
                rewriter.ty(ty)?;
            }
            ExprKind::ComptimeValue(value) | ExprKind::StagedValue(value) => {
                rewriter.ty(value)?;
                if !R::SPECIALIZE {
                    return Ok(());
                }
                // Reclassification moves the rewritten payload; it must not
                // duplicate a potentially large immutable value graph.
                let value = std::mem::replace(value, Term::Unit);
                self.kind = if self.ty == Term::Primitive(crate::Primitive::Type)
                    && value.sort() == crate::Sort::Type
                {
                    ExprKind::TypeValue(value)
                } else if !value
                    .substitution_parameters()
                    .is_ok_and(|inputs| inputs.is_empty())
                {
                    // Malformed scope is retained for validation, never treated
                    // as evidence that the value has become closed.
                    ExprKind::StagedValue(value)
                } else {
                    ExprKind::ComptimeValue(value)
                };
            }

            ExprKind::BitWritePointer {
                pointer,
                selections,
                value,
            } => {
                pointer.rewrite_with(rewriter)?;
                for input in selections
                    .iter_mut()
                    .flat_map(BitSelection::expressions_mut)
                {
                    input.rewrite_with(rewriter)?;
                }
                value.rewrite_with(rewriter)?;
            }
            ExprKind::BitUpdate {
                storage_type,
                selections,
                value,
                ..
            } => {
                rewriter.ty(storage_type)?;
                for expression in selections
                    .iter_mut()
                    .flat_map(BitSelection::expressions_mut)
                {
                    expression.rewrite_with(rewriter)?;
                }
                value.rewrite_with(rewriter)?;
            }
            ExprKind::BitAssign {
                storage_type,
                value,
                ..
            } => {
                rewriter.ty(storage_type)?;
                (value).rewrite_with(rewriter)?;
            }
            ExprKind::TraitMethod {
                subject,
                interface_arguments,
                method_arguments,
                ..
            } => {
                rewriter.ty(subject)?;
                for argument in interface_arguments.iter_mut().chain(method_arguments) {
                    rewriter.ty(argument)?;
                }
            }
            ExprKind::FunctionInstance {
                arguments: types, ..
            } => {
                for ty in types {
                    rewriter.ty(ty)?;
                }
            }
            ExprKind::Closure { captures, body, .. } => {
                for capture in captures {
                    rewriter.ty(&mut capture.ty)?;
                    if let Some(value) = &mut capture.value {
                        (value).rewrite_with(rewriter)?;
                    }
                }
                Arc::make_mut(body).rewrite_with(rewriter)?;
            }
            ExprKind::PublishLocalDef { captures, .. } => {
                for (_, value) in captures {
                    value.rewrite_with(rewriter)?;
                }
            }
            ExprKind::MemoryCellView(v)
            | ExprKind::MemoryStrView(v)
            | ExprKind::MemoryAddrPtr(v) => {
                v.rewrite_with(rewriter)?;
            }
            ExprKind::MemoryRefCellView { target, range } => {
                target.rewrite_with(rewriter)?;
                if let Some(r) = range {
                    r.rewrite_with(rewriter)?;
                }
            }
            ExprKind::MemoryViewRoot(_) | ExprKind::MemoryViewEmpty => {}
            ExprKind::MemoryViewUnion(views) => {
                for v in views {
                    v.rewrite_with(rewriter)?;
                }
            }
            ExprKind::MemoryEffectAtomic { view, target, .. } => {
                if let Some(v) = view {
                    v.rewrite_with(rewriter)?;
                }
                if let Some(t) = target {
                    t.rewrite_with(rewriter)?;
                }
            }
            ExprKind::MemoryEffectJoin(a, b) | ExprKind::MemorySeparated(a, b) => {
                a.rewrite_with(rewriter)?;
                b.rewrite_with(rewriter)?;
            }
            ExprKind::AssertReachability { value, targets } => {
                value.rewrite_with(rewriter)?;
                for t in targets {
                    t.rewrite_with(rewriter)?;
                }
            }
            kind @ (ExprKind::PlannedFunctionInstance { .. }
            | ExprKind::NormalFormType { .. }
            | ExprKind::ApplyNormalForm { .. }) => {
                let (inputs, plan) = match kind {
                    ExprKind::ApplyNormalForm {
                        callee,
                        arguments,
                        plan,
                        ..
                    } => {
                        Arc::make_mut(callee).rewrite_with(rewriter)?;
                        (arguments, plan)
                    }
                    ExprKind::PlannedFunctionInstance {
                        arguments, plan, ..
                    }
                    | ExprKind::NormalFormType {
                        arguments, plan, ..
                    } => (arguments, plan),
                    _ => unreachable!(),
                };
                for preparation in plan.iter_mut().flat_map(|p| &mut p.preparations) {
                    preparation.expression.rewrite_with(rewriter)?;
                }
                for pattern in inputs.iter_mut().flat_map(NormalFormArgument::patterns_mut) {
                    pattern.rewrite_with(rewriter)?;
                }
                for field in inputs
                    .iter_mut()
                    .flat_map(NormalFormArgument::expressions_mut)
                {
                    (field).rewrite_with(rewriter)?;
                }
            }
            ExprKind::ClosureType {
                environment,
                signature,
            } => {
                for field in environment {
                    (field).rewrite_with(rewriter)?;
                }
                (signature).rewrite_with(rewriter)?;
            }
            ExprKind::NominalType {
                arguments,
                preparations,
                ..
            } => {
                for preparation in preparations {
                    preparation.expression.rewrite_with(rewriter)?;
                }
                for pattern in arguments
                    .iter_mut()
                    .flat_map(NormalFormArgument::patterns_mut)
                {
                    pattern.rewrite_with(rewriter)?;
                }
                for field in arguments
                    .iter_mut()
                    .flat_map(NormalFormArgument::expressions_mut)
                {
                    field.rewrite_with(rewriter)?;
                }
            }
            ExprKind::WithTypeInputs {
                projections: _,
                arguments,
                body,
                preparations,
                parameters,
            } => {
                for preparation in preparations {
                    preparation.expression.rewrite_with(rewriter)?;
                }
                for argument in arguments.iter_mut().filter(|a| !a.is_lexical_snapshot()) {
                    for pattern in argument.patterns_mut() {
                        pattern.rewrite_with(rewriter)?;
                    }
                    for expression in argument.expressions_mut() {
                        expression.rewrite_with(rewriter)?;
                    }
                }
                rewriter.with_lexical_scope(parameters, |rewriter| {
                    for argument in arguments.iter_mut().filter(|a| a.is_lexical_snapshot()) {
                        for local in argument.expressions_mut() {
                            local.rewrite_with(rewriter)?;
                        }
                    }
                    body.rewrite_with(rewriter)
                })?;
            }
            ExprKind::CheckTypeAlias {
                arguments,
                body,
                preparations,
                ..
            } => {
                for preparation in preparations {
                    preparation.expression.rewrite_with(rewriter)?;
                }
                for argument in arguments {
                    for pattern in argument.patterns_mut() {
                        pattern.rewrite_with(rewriter)?;
                    }
                    for expression in argument.expressions_mut() {
                        expression.rewrite_with(rewriter)?;
                    }
                }
                if let Some(body) = body {
                    body.rewrite_with(rewriter)?;
                }
            }
            ExprKind::ComptimeFunctionInstance { inputs, .. } => {
                for identity in inputs.observations.values_mut() {
                    rewriter.ty(identity)?;
                }
                for operand in inputs.expressions_mut() {
                    operand.rewrite_with(rewriter)?;
                }
            }
            ExprKind::FunctionType {
                parameters: fields, ..
            }
            | ExprKind::TypeList(fields)
            | ExprKind::Array(fields)
            | ExprKind::Intrinsic { inputs: fields, .. }
            | ExprKind::Tuple(fields)
            | ExprKind::Object { fields, .. }
            | ExprKind::AnonymousRecord { fields }
            | ExprKind::Record { fields, .. }
            | ExprKind::Variant { fields, .. } => {
                for field in fields {
                    (field).rewrite_with(rewriter)?;
                }
            }
            ExprKind::AnonymousField { value, .. }
            | ExprKind::Field { value, .. }
            | ExprKind::Let { value, .. }
            | ExprKind::Assign { value, .. }
            | ExprKind::UnsafeScope(value)
            | ExprKind::Discard(value)
            | ExprKind::RequirePredicate(value)
            | ExprKind::EnsurePredicate(value)
            | ExprKind::CheckPredicate(value)
            | ExprKind::BitSlice { value, .. }
            | ExprKind::AddressOf(value)
            | ExprKind::ConstAddress { value, .. }
            | ExprKind::ReadPointer(value)
            | ExprKind::PointerAnonymousField { pointer: value, .. }
            | ExprKind::PointerField { pointer: value, .. }
            | ExprKind::OptionalPresent(value)
            | ExprKind::OptionalType(value)
            | ExprKind::PointerType(value)
            | ExprKind::ListLength(value)
            | ExprKind::TupleLen(value)
            | ExprKind::TupleElem(value)
            | ExprKind::CompileError(value)
            | ExprKind::EmitDiagnostic(value)
            | ExprKind::BoundedStackBytes(value)
            | ExprKind::NewtypeRepresentation(value)
            | ExprKind::DefinitionAttributes(value)
            | ExprKind::StructFieldTypes(value)
            | ExprKind::RecordFieldTypes(value)
            | ExprKind::ReflectCallable(value)
            | ExprKind::TypeId(value)
            | ExprKind::TypeName(value)
            | ExprKind::BuildStruct(value)
            | ExprKind::BuildNewtype(value)
            | ExprKind::BuildEnum(value)
            | ExprKind::EnumStructure { subject: value, .. }
            | ExprKind::ObjectQuery { subject: value, .. }
            | ExprKind::ObjectEdit { subject: value, .. }
            | ExprKind::StructFieldNames(value)
            | ExprKind::RecordFieldNames(value)
            | ExprKind::ImplicitQuery { operand: value, .. }
            | ExprKind::NamedField { value, .. }
            | ExprKind::ConstructStruct { fields: value }
            | ExprKind::EnumVariantIndex(value)
            | ExprKind::StructFieldSpans(value)
            | ExprKind::StructFieldAttributes(value)
            | ExprKind::RecordFieldSpans(value)
            | ExprKind::DeclarationSpan(value)
            | ExprKind::EnumVariantSpans(value)
            | ExprKind::EnumVariantAttributes(value)
            | ExprKind::EnumVariantFieldSpans(value)
            | ExprKind::ComptimeEnumVariantIndex(value)
            | ExprKind::ComptimeEnumVariantFieldValues(value)
            | ExprKind::BitVecType(value)
            | ExprKind::IntegerNegate(value)
            | ExprKind::FloatNegate(value)
            | ExprKind::BitConvert(value)
            | ExprKind::NewtypeConvert(value)
            | ExprKind::Snapshot(value)
            | ExprKind::TakeBits(value)
            | ExprKind::TextQuery { subject: value, .. }
            | ExprKind::IntegerRepresentation(value)
            | ExprKind::TryIntegerConvert(value)
            | ExprKind::PrimitiveConvert(value)
            | ExprKind::ComptimeIntegerConvert(value)
            | ExprKind::ComptimeFloatConvert(value)
            | ExprKind::SymbolName(value)
            | ExprKind::EnumName(value)
            | ExprKind::TypeKind { operand: value, .. }
            | ExprKind::TypeQualified { operand: value, .. }
            | ExprKind::TypeNotSized { operand: value }
            | ExprKind::TypeLayout { operand: value, .. }
            | ExprKind::Not(value)
            | ExprKind::Loop { body: value, .. } => (value).rewrite_with(rewriter)?,
            ExprKind::WritePointer {
                pointer: a,
                value: b,
            }
            | ExprKind::FunctionResultType {
                signature: a,
                result: b,
            }
            | ExprKind::IntegerBinary {
                left: a, right: b, ..
            }
            | ExprKind::FloatBinary {
                left: a, right: b, ..
            }
            | ExprKind::ScalarLess(a, b)
            | ExprKind::ScalarGreater(a, b)
            | ExprKind::ScalarGreaterEqual(a, b)
            | ExprKind::ScalarLessEqual(a, b)
            | ExprKind::TemplateEqual(a, b)
            | ExprKind::ScalarEqual(a, b)
            | ExprKind::TypeEqual(a, b)
            | ExprKind::ListConcat(a, b)
            | ExprKind::TypeListIndex(a, b)
            | ExprKind::TypeHasField {
                subject: a,
                field: b,
            }
            | ExprKind::TypeFieldType {
                subject: a,
                field: b,
            }
            | ExprKind::StructFieldType {
                subject: a,
                field: b,
            }
            | ExprKind::FieldPtr {
                pointer: a,
                field: b,
            }
            | ExprKind::FieldValue { value: a, field: b }
            | ExprKind::ConstructEnum {
                variant: a,
                fields: b,
            }
            | ExprKind::TupleAppend {
                tuple: a,
                element: b,
            }
            | ExprKind::BitEqual(a, b)
            | ExprKind::BitConcat(a, b)
            | ExprKind::BitIndex(a, b)
            | ExprKind::And(a, b)
            | ExprKind::Or(a, b) => {
                (a).rewrite_with(rewriter)?;
                (b).rewrite_with(rewriter)?;
            }
            ExprKind::EnumVariantFieldPtr {
                pointer,
                variant,
                field,
            }
            | ExprKind::VariantFieldType {
                subject: pointer,
                variant,
                field,
            }
            | ExprKind::ComptimeFieldEntry {
                value: pointer,
                field: variant,
                ty: field,
            } => {
                pointer.rewrite_with(rewriter)?;
                variant.rewrite_with(rewriter)?;
                field.rewrite_with(rewriter)?;
            }
            ExprKind::BitWindow { value, start, end } => {
                value.rewrite_with(rewriter)?;
                start.rewrite_with(rewriter)?;
                end.rewrite_with(rewriter)?;
            }
            ExprKind::Match { value, arms } => {
                let pattern_domain = R::SPECIALIZE.then(|| value.ty.clone());
                let (mut known_errors, projections) = match &value.ty {
                    Term::ErrorResult { errors, result }
                        if R::SPECIALIZE
                            && !matches!(result.as_ref(), Term::ErrorResult { .. }) =>
                    {
                        let projections = arms
                            .iter()
                            .enumerate()
                            .filter_map(|(index, arm)| {
                                crate::error_results::specialize::projection_operand(&arm.body)
                                    .is_some_and(|operand| operand.ty == **result)
                                    .then_some(index)
                            })
                            .collect::<Vec<_>>();
                        (errors.clone(), projections)
                    }
                    _ => (Vec::new(), Vec::new()),
                };
                (value).rewrite_with(rewriter)?;
                for arm in arms.iter_mut() {
                    arm.pattern
                        .rewrite_with_domain(rewriter, pattern_domain.as_ref())?;
                    if let Some(g) = &mut arm.guard {
                        (g).rewrite_with(rewriter)?;
                    }
                    (&mut arm.body).rewrite_with(rewriter)?;
                }
                if projections.iter().any(|index| {
                    crate::error_results::specialize::projection_operand(&arms[*index].body)
                        .is_some_and(|operand| matches!(operand.ty, Term::ErrorResult { .. }))
                }) {
                    for label in &mut known_errors {
                        rewriter.ty(label)?;
                    }
                    // Preserve the user's arm order. Newly exposed inner
                    // branches belong beside their original success arm.
                    for index in projections.into_iter().rev() {
                        let additional =
                            crate::error_results::specialize::complete_success_projection(
                                &value.ty,
                                &known_errors,
                                &mut arms[index],
                            );
                        arms.splice(index + 1..index + 1, additional);
                    }
                }
            }
            ExprKind::Block { .. } | ExprKind::CallPreparation { .. } => {
                unreachable!("lexical nodes are handled by rewrite_with")
            }
            ExprKind::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                let pattern_domain = R::SPECIALIZE.then(|| value.ty.clone());
                pattern.rewrite_with_domain(rewriter, pattern_domain.as_ref())?;
                (value).rewrite_with(rewriter)?;
                if let Some(g) = guard {
                    (g).rewrite_with(rewriter)?;
                }
                if let Some(v) = otherwise {
                    (v).rewrite_with(rewriter)?;
                }
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                (condition).rewrite_with(rewriter)?;
                (then_branch).rewrite_with(rewriter)?;
                if let Some(v) = else_branch {
                    (v).rewrite_with(rewriter)?;
                }
            }
            ExprKind::Return(value) => {
                if let Some(v) = value {
                    (v).rewrite_with(rewriter)?;
                }
            }
            ExprKind::Call {
                callee,
                arguments,
                env_arguments,
                ..
            } => {
                (callee).rewrite_with(rewriter)?;
                for arg in arguments {
                    (&mut arg.value).rewrite_with(rewriter)?;
                }
                for env_arg in env_arguments {
                    env_arg.rewrite_with(rewriter)?;
                }
            }
            ExprKind::TraitObjectType { arguments, .. } => {
                for argument in arguments {
                    argument.rewrite_with(rewriter)?;
                }
            }
            ExprKind::DynCast(cast) => {
                for arg in &mut cast.interface.arguments {
                    rewriter.ty(arg)?;
                }
                rewriter.ty(&mut cast.subject)?;
                cast.value.rewrite_with(rewriter)?;
                for env_arg in &mut cast.env_arguments {
                    env_arg.rewrite_with(rewriter)?;
                }
                for env_id in &mut cast.env_identities {
                    rewriter.ty(env_id)?;
                }
            }
            ExprKind::DynCall(call) => {
                for arg in &mut call.interface.arguments {
                    rewriter.ty(arg)?;
                }
                call.receiver.rewrite_with(rewriter)?;
                for arg in &mut call.arguments {
                    arg.value.rewrite_with(rewriter)?;
                }
            }
            ExprKind::Literal(_)
            | ExprKind::Local(_)
            | ExprKind::Function(_)
            | ExprKind::OptionalAbsent
            | ExprKind::Unit
            | ExprKind::Break(_)
            | ExprKind::Continue(_)
            | ExprKind::StaticAddress(_) => {}
        }
        Ok(())
    }
}

/// Type-only requirements retained with a normalized definition. Runtime
/// contracts belong to program verification and are not represented here.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TypePredicate {
    Bool(bool),
    Trait(TraitRequirement),
    Equal(Term, Term),
    IntLe(crate::IntegerTerm, crate::IntegerTerm),
    Kind(Term, crate::TypeKind),
    NotSized(Term),
    HasField {
        subject: Term,
        field: Term,
    },
    InUniverse(Term, crate::Universe),
    Qualified(Term, crate::TypeQualifier),
    HasSlot {
        subject: Term,
        slot: crate::SlotSelector,
    },
    Matches {
        domain: crate::MatchDomain,
        subject: Term,
        pattern: crate::MatchPattern,
    },
    Compatible {
        domain: crate::CompatibilityDomain,
        left: Term,
        right: Term,
    },
    Subtype {
        sub: Term,
        sup: Term,
    },
    BvUnsignedLe {
        left: Term,
        right: Term,
        width: u32,
    },
    BvSignedLe {
        left: Term,
        right: Term,
        width: u32,
    },
    HasHeadShape {
        subject: Term,
        head: DeclarationId,
    },
    IntCongruent {
        term: crate::IntegerTerm,
        remainder: i128,
        modulus: i128,
    },
    RowContains {
        kind: crate::RowKind,
        row: Term,
        label: crate::RowLabel,
    },
    RowSubset {
        kind: crate::RowKind,
        left: Term,
        right: Term,
    },
    RowDisjoint {
        kind: crate::RowKind,
        left: Term,
        right: Term,
    },
    PredicateCall {
        definition: DeclarationId,
        arguments: Vec<Term>,
    },
    Not(Box<TypePredicate>),
    And(Vec<TypePredicate>),
    Or(Vec<TypePredicate>),
}

impl TypePredicate {
    pub(crate) fn try_map_types<E: From<crate::TypeError>>(
        &self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
    ) -> Result<Self, E> {
        self.try_map_types_with_invalid_integer(transform, &|| {
            crate::TypeError::InvalidIntegerTerm.into()
        })
    }

    pub(crate) fn try_map_types_with_invalid_integer<E>(
        &self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
        invalid_integer: &impl Fn() -> E,
    ) -> Result<Self, E> {
        Ok(match self {
            Self::Bool(value) => Self::Bool(*value),
            Self::Trait(requirement) => Self::Trait(requirement.try_map_types(transform)?),
            Self::Equal(left, right) => Self::Equal(transform(left)?, transform(right)?),
            Self::IntLe(left, right) => Self::IntLe(
                left.try_map_rigid(transform, invalid_integer)?,
                right.try_map_rigid(transform, invalid_integer)?,
            ),
            Self::Kind(ty, kind) => Self::Kind(transform(ty)?, *kind),
            Self::NotSized(ty) => Self::NotSized(transform(ty)?),
            Self::HasField { subject, field } => Self::HasField {
                subject: transform(subject)?,
                field: transform(field)?,
            },
            Self::InUniverse(ty, universe) => Self::InUniverse(transform(ty)?, *universe),
            Self::Qualified(ty, qualifier) => Self::Qualified(transform(ty)?, *qualifier),
            Self::HasSlot { subject, slot } => Self::HasSlot {
                subject: transform(subject)?,
                slot: slot.clone(),
            },
            Self::Matches {
                domain,
                subject,
                pattern,
            } => Self::Matches {
                domain: *domain,
                subject: transform(subject)?,
                pattern: pattern.try_map_types(transform)?,
            },
            Self::Compatible {
                domain,
                left,
                right,
            } => Self::Compatible {
                domain: *domain,
                left: transform(left)?,
                right: transform(right)?,
            },
            Self::Subtype { sub, sup } => Self::Subtype {
                sub: transform(sub)?,
                sup: transform(sup)?,
            },
            Self::BvUnsignedLe { left, right, width } => Self::BvUnsignedLe {
                left: transform(left)?,
                right: transform(right)?,
                width: *width,
            },
            Self::BvSignedLe { left, right, width } => Self::BvSignedLe {
                left: transform(left)?,
                right: transform(right)?,
                width: *width,
            },
            Self::HasHeadShape { subject, head } => Self::HasHeadShape {
                subject: transform(subject)?,
                head: *head,
            },
            Self::IntCongruent {
                term,
                remainder,
                modulus,
            } => Self::IntCongruent {
                term: term.try_map_rigid(transform, invalid_integer)?,
                remainder: *remainder,
                modulus: *modulus,
            },
            Self::RowContains { kind, row, label } => Self::RowContains {
                kind: *kind,
                row: transform(row)?,
                label: label.try_map_types(transform)?,
            },
            Self::RowSubset { kind, left, right } => Self::RowSubset {
                kind: *kind,
                left: transform(left)?,
                right: transform(right)?,
            },
            Self::RowDisjoint { kind, left, right } => Self::RowDisjoint {
                kind: *kind,
                left: transform(left)?,
                right: transform(right)?,
            },
            Self::PredicateCall {
                definition,
                arguments,
            } => Self::PredicateCall {
                definition: *definition,
                arguments: arguments
                    .iter()
                    .map(|arg| transform(arg))
                    .collect::<Result<_, _>>()?,
            },
            Self::Not(inner) => Self::Not(Box::new(
                inner.try_map_types_with_invalid_integer(transform, invalid_integer)?,
            )),
            Self::And(parts) => Self::And(
                parts
                    .iter()
                    .map(|p| p.try_map_types_with_invalid_integer(transform, invalid_integer))
                    .collect::<Result<_, _>>()?,
            ),
            Self::Or(parts) => Self::Or(
                parts
                    .iter()
                    .map(|p| p.try_map_types_with_invalid_integer(transform, invalid_integer))
                    .collect::<Result<_, _>>()?,
            ),
        })
    }

    /// Instantiate a type proposition inside an explicit caller telescope.
    /// Even constant propositions validate supplied arguments. This operation
    /// preserves the proposition; it neither proves it nor admits state facts.
    pub fn instantiate_parameters_in_scope(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
        frames: &[Vec<crate::Sort>],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::in_scope(parameters, arguments, frames)?;
        self.try_map_types(&mut |ty| substitution.term(ty))
    }

    /// Observe rigid declaration references across this predicate without
    /// cloning terms. Bounded by `fuel`.
    pub fn rigid_declarations_bounded(
        &self,
        fuel: &mut usize,
        declarations: &mut std::collections::BTreeSet<DeclarationId>,
    ) -> Result<(), crate::type_computations::Error> {
        use crate::type_computations::{Error, rigid_declarations_bounded as term_rigids};
        let mut stack = vec![self];
        while let Some(predicate) = stack.pop() {
            *fuel = fuel.checked_sub(1).ok_or(Error::Budget)?;
            match predicate {
                Self::Bool(_) => {}
                Self::Trait(requirement) => {
                    term_rigids(&requirement.subject, fuel, declarations)?;
                    for argument in &requirement.interface_arguments {
                        term_rigids(argument, fuel, declarations)?;
                    }
                }
                Self::Equal(left, right)
                | Self::Compatible { left, right, .. }
                | Self::Subtype {
                    sub: left,
                    sup: right,
                }
                | Self::BvUnsignedLe { left, right, .. }
                | Self::BvSignedLe { left, right, .. }
                | Self::RowSubset { left, right, .. }
                | Self::RowDisjoint { left, right, .. } => {
                    term_rigids(left, fuel, declarations)?;
                    term_rigids(right, fuel, declarations)?;
                }
                Self::IntLe(left, right) => {
                    if let Some(id) = left.variable {
                        declarations.insert(id);
                    }
                    if let Some(id) = right.variable {
                        declarations.insert(id);
                    }
                }
                Self::IntCongruent { term, .. } => {
                    if let Some(id) = term.variable {
                        declarations.insert(id);
                    }
                }
                Self::Kind(ty, _)
                | Self::NotSized(ty)
                | Self::InUniverse(ty, _)
                | Self::Qualified(ty, _)
                | Self::HasSlot { subject: ty, .. }
                | Self::HasHeadShape { subject: ty, .. } => {
                    term_rigids(ty, fuel, declarations)?;
                }
                Self::RowContains { row, label, .. } => {
                    term_rigids(row, fuel, declarations)?;
                    match label {
                        crate::RowLabel::Error(ty) => term_rigids(ty, fuel, declarations)?,
                        crate::RowLabel::Effect(op) => {
                            for arg in &op.arguments {
                                term_rigids(arg, fuel, declarations)?;
                            }
                        }
                    }
                }
                Self::HasField { subject, field } => {
                    term_rigids(subject, fuel, declarations)?;
                    term_rigids(field, fuel, declarations)?;
                }
                Self::Matches {
                    subject, pattern, ..
                } => {
                    term_rigids(subject, fuel, declarations)?;
                    let mut terms = Vec::new();
                    pattern.collect_terms(&mut terms);
                    for term in terms {
                        term_rigids(term, fuel, declarations)?;
                    }
                }
                Self::PredicateCall { arguments, .. } => {
                    for argument in arguments {
                        term_rigids(argument, fuel, declarations)?;
                    }
                }
                Self::Not(inner) => stack.push(inner),
                Self::And(parts) | Self::Or(parts) => stack.extend(parts.iter()),
            }
        }
        Ok(())
    }

    /// A bounded proof shortcut, not a disequality theory. Distinct terms remain
    /// unknown; callers must use their type solver for nontrivial relations.
    pub fn trivial_truth(&self) -> Option<bool> {
        fn visit(predicate: &TypePredicate, depth: usize, fuel: &mut usize) -> Option<bool> {
            if depth >= 128 || *fuel == 0 {
                return None;
            }
            *fuel -= 1;
            match predicate {
                TypePredicate::Bool(value) => Some(*value),
                TypePredicate::Trait(_) => None,
                TypePredicate::Kind(..)
                | TypePredicate::NotSized(_)
                | TypePredicate::InUniverse(..)
                | TypePredicate::Qualified(..)
                | TypePredicate::HasSlot { .. }
                | TypePredicate::Matches { .. }
                | TypePredicate::Compatible { .. }
                | TypePredicate::Subtype { .. }
                | TypePredicate::BvUnsignedLe { .. }
                | TypePredicate::BvSignedLe { .. }
                | TypePredicate::HasHeadShape { .. }
                | TypePredicate::IntCongruent { .. }
                | TypePredicate::RowContains { .. }
                | TypePredicate::RowSubset { .. }
                | TypePredicate::RowDisjoint { .. }
                | TypePredicate::PredicateCall { .. } => None,
                TypePredicate::HasField { subject, field } => match (subject, field) {
                    (Term::Record(fields), Term::Symbol(name)) => {
                        Some(fields.iter().any(|(label, _)| label == name.as_ref()))
                    }
                    (
                        Term::Primitive(_)
                        | Term::Tuple(_)
                        | Term::Function { .. }
                        | Term::Pointer(_)
                        | Term::Optional(_)
                        | Term::ErrorResult { .. }
                        | Term::Computation { .. },
                        Term::Symbol(_),
                    ) => Some(false),
                    _ => None,
                },
                TypePredicate::Equal(left, right) => (left == right).then_some(true),
                TypePredicate::IntLe(left, right) => {
                    (left.variable == right.variable).then_some(left.offset <= right.offset)
                }
                TypePredicate::Not(value) => visit(value, depth + 1, fuel).map(|v| !v),
                TypePredicate::And(values) | TypePredicate::Or(values) => {
                    let is_and = matches!(predicate, TypePredicate::And(_));
                    let mut unknown = false;
                    for value in values {
                        match visit(value, depth + 1, fuel) {
                            Some(value) if value != is_and => return Some(value),
                            None => unknown = true,
                            _ => {}
                        }
                    }
                    (!unknown).then_some(is_and)
                }
            }
        }
        visit(self, 0, &mut 10_000)
    }

    pub fn mentions_rigid(&self, declaration: DeclarationId) -> bool {
        let mut predicates = vec![self];
        let mut terms = Vec::new();
        while let Some(predicate) = predicates.pop() {
            match predicate {
                Self::Trait(requirement) => {
                    terms.push(&requirement.subject);
                    terms.extend(&requirement.interface_arguments);
                }
                Self::Equal(a, b)
                | Self::Compatible {
                    left: a, right: b, ..
                }
                | Self::Subtype { sub: a, sup: b }
                | Self::BvUnsignedLe {
                    left: a, right: b, ..
                }
                | Self::BvSignedLe {
                    left: a, right: b, ..
                }
                | Self::RowSubset {
                    left: a, right: b, ..
                }
                | Self::RowDisjoint {
                    left: a, right: b, ..
                } => {
                    terms.push(a);
                    terms.push(b);
                }
                Self::IntLe(a, b) => {
                    if a.variable == Some(declaration) || b.variable == Some(declaration) {
                        return true;
                    }
                }
                Self::IntCongruent { term, .. } => {
                    if term.variable == Some(declaration) {
                        return true;
                    }
                }
                Self::Kind(ty, _)
                | Self::NotSized(ty)
                | Self::InUniverse(ty, _)
                | Self::Qualified(ty, _)
                | Self::HasSlot { subject: ty, .. }
                | Self::HasHeadShape { subject: ty, .. } => terms.push(ty),
                Self::RowContains { row, label, .. } => {
                    terms.push(row);
                    label.collect_terms(&mut terms);
                }
                Self::HasField { subject, field } => {
                    terms.push(subject);
                    terms.push(field);
                }
                Self::Matches {
                    subject, pattern, ..
                } => {
                    terms.push(subject);
                    pattern.collect_terms(&mut terms);
                }
                Self::PredicateCall { arguments, .. } => terms.extend(arguments),
                Self::Not(p) => predicates.push(p),
                Self::And(ps) | Self::Or(ps) => predicates.extend(ps),
                Self::Bool(_) => {}
            }
        }
        terms
            .into_iter()
            .any(|term| term.mentions_rigid(declaration))
    }

    pub fn instantiate_types(
        &self,
        parameters: &[DeclarationId],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let parameters = parameters
            .iter()
            .map(|&declaration| crate::DeclarationParameter {
                declaration,
                sort: crate::Sort::Type,
            })
            .collect::<Vec<_>>();
        self.instantiate_parameters(&parameters, arguments)
    }

    /// Substitute declaration inputs in type propositions. Compile-time values
    /// may occur inside opaque type heads; this neither evaluates those heads
    /// nor admits program-state predicates into the type solver.
    pub fn instantiate_parameters(
        &self,
        parameters: &[crate::DeclarationParameter],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        let substitution = ParameterSubstitution::for_fragments(parameters, arguments)?;
        self.try_map_types(&mut |ty| substitution.term(ty))
    }

    pub fn instantiate_rigids(
        &self,
        parameters: &[DeclarationId],
        arguments: &[Term],
    ) -> Result<Self, crate::TypeError> {
        self.try_map_types(&mut |ty| ty.instantiate_rigids(parameters, arguments))
    }
}

impl fmt::Display for TypePredicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(f, "(type-proposition {value})"),
            Self::Trait(requirement) => write!(f, "(trait-proposition {requirement})"),
            Self::Equal(a, b) => write!(f, "(type-equal {a} {b})"),
            Self::IntLe(a, b) => write!(f, "(int-le {a} {b})"),
            Self::Kind(ty, kind) => write!(f, "(kind {kind} {ty})"),
            Self::NotSized(ty) => write!(f, "(not-sized {ty})"),
            Self::HasField { subject, field } => write!(f, "(has-field {subject} {field})"),
            Self::InUniverse(ty, universe) => write!(f, "(in-universe {ty} {universe})"),
            Self::Qualified(ty, qualifier) => write!(f, "(qualified {ty} {qualifier})"),
            Self::HasSlot { subject, slot } => write!(f, "(has-slot {subject} {slot})"),
            Self::Matches {
                domain,
                subject,
                pattern,
            } => write!(f, "(matches {domain} {subject} {pattern})"),
            Self::Compatible {
                domain,
                left,
                right,
            } => write!(f, "(compatible {domain} {left} {right})"),
            Self::Subtype { sub, sup } => write!(f, "(subtype {sub} {sup})"),
            Self::BvUnsignedLe { left, right, width } => {
                write!(f, "(bv-unsigned-le {width} {left} {right})")
            }
            Self::BvSignedLe { left, right, width } => {
                write!(f, "(bv-signed-le {width} {left} {right})")
            }
            Self::HasHeadShape { subject, head } => {
                write!(f, "(has-head-shape {subject} {head})")
            }
            Self::IntCongruent {
                term,
                remainder,
                modulus,
            } => write!(f, "(int-congruent {term} {remainder} {modulus})"),
            Self::RowContains { kind, row, label } => {
                write!(f, "(row-contains {kind} {row} {label})")
            }
            Self::RowSubset { kind, left, right } => {
                write!(f, "(row-subset {kind} {left} {right})")
            }
            Self::RowDisjoint { kind, left, right } => {
                write!(f, "(row-disjoint {kind} {left} {right})")
            }
            Self::PredicateCall {
                definition,
                arguments,
            } => {
                write!(f, "(predicate-call {definition}")?;
                for arg in arguments {
                    write!(f, " {arg}")?;
                }
                f.write_str(")")
            }
            Self::Not(p) => write!(f, "(not {p})"),
            Self::And(ps) | Self::Or(ps) => {
                f.write_str(if matches!(self, Self::And(_)) {
                    "(and"
                } else {
                    "(or"
                })?;
                for p in ps {
                    write!(f, " {p}")?;
                }
                f.write_str(")")
            }
        }
    }
}

/// Scope-aware, fallible rewriting of a private typed tree. Returning false
/// from expression delegates its entire subtree (including types) to the
/// rewriter. This supports defaults and closures with independent binding frames.
pub trait Rewriter {
    /// Specialization can change residual value and error-pattern categories.
    const SPECIALIZE: bool = false;

    type Error;

    fn ty(&mut self, _ty: &mut Term) -> Result<(), Self::Error> {
        Ok(())
    }

    fn expression(&mut self, _expression: &mut Expr) -> Result<bool, Self::Error> {
        Ok(true)
    }

    /// Snapshot annotations and the body share the fresh declarations. Run
    /// preparations and ordinary operand expressions in the enclosing scope.
    fn with_lexical_scope(
        &mut self,
        _parameters: &[DeclarationId],
        rewrite: impl FnOnce(&mut Self) -> Result<(), Self::Error>,
    ) -> Result<(), Self::Error>
    where
        Self: Sized,
    {
        rewrite(self)
    }

    fn pattern(&mut self, _pattern: &mut Pattern) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct TypeRewriter<'a, T>(&'a mut T);

impl<E, T: FnMut(&Term) -> Result<Term, E>> Rewriter for TypeRewriter<'_, T> {
    const SPECIALIZE: bool = true;

    type Error = E;

    fn ty(&mut self, ty: &mut Term) -> Result<(), E> {
        *ty = (self.0)(ty)?;
        Ok(())
    }
}

struct SlotRelocation<'a>(&'a [Option<(usize, crate::Sort)>]);

impl Rewriter for SlotRelocation<'_> {
    type Error = crate::TypeError;

    fn ty(&mut self, ty: &mut Term) -> Result<(), Self::Error> {
        ty.relocate_slots_in_place(self.0)
    }
}

impl Pattern {
    /// Visit embedded expressions and nested patterns using the same type
    /// rewrite as Expr. Failure leaves a private, partially rewritten copy.
    pub fn rewrite_types<E>(
        &mut self,
        transform: &mut impl FnMut(&Term) -> Result<Term, E>,
    ) -> Result<(), E> {
        self.rewrite_with(&mut TypeRewriter(transform))
    }

    pub fn rewrite_with<R: Rewriter>(&mut self, rewriter: &mut R) -> Result<(), R::Error> {
        self.rewrite_with_domain(rewriter, None)
    }

    /// Carry the original subject domain through structural patterns. Only
    /// explicit field layouts are used; opaque nominal/normal heads stay opaque.
    fn rewrite_with_domain<R: Rewriter>(
        &mut self,
        rewriter: &mut R,
        domain: Option<&Term>,
    ) -> Result<(), R::Error> {
        stacker::maybe_grow(512 * 1024, 4 * 1024 * 1024, || {
            self.rewrite_with_domain_inner(rewriter, domain)
        })
    }

    fn rewrite_with_domain_inner<R: Rewriter>(
        &mut self,
        rewriter: &mut R,
        domain: Option<&Term>,
    ) -> Result<(), R::Error> {
        rewriter.pattern(self)?;
        let completion = match (&*self, domain.filter(|_| R::SPECIALIZE)) {
            (Self::ErrorResult { label: None, .. }, Some(Term::ErrorResult { errors, result }))
                if matches!(
                    result.as_ref(),
                    Term::Rigid { .. }
                        | Term::Bound { .. }
                        | Term::Hole { .. }
                        | Term::AssociatedType { .. }
                        | Term::NormalForm { .. }
                ) =>
            {
                Some((errors, result))
            }
            _ => None,
        };
        match self {
            Self::OptionalPresent(inner) => {
                let payload = match domain {
                    Some(Term::Optional(payload)) => Some(payload.as_ref()),
                    _ => None,
                };
                inner.rewrite_with_domain(rewriter, payload)?;
            }
            Self::ErrorResult { label, inner } => {
                let inner_domain = if R::SPECIALIZE {
                    label
                        .as_ref()
                        .or_else(|| match domain {
                            Some(Term::ErrorResult { result, .. }) => Some(result.as_ref()),
                            _ => None,
                        })
                        .cloned()
                } else {
                    None
                };
                if let Some(ty) = label {
                    rewriter.ty(ty)?;
                }
                inner.rewrite_with_domain(rewriter, inner_domain.as_ref())?;
            }
            Self::CodeEvidence { outputs } => {
                for (_, ty) in outputs {
                    rewriter.ty(ty)?;
                }
            }

            Self::Then { first, value, next } => {
                first.rewrite_with_domain(rewriter, domain)?;
                let computed_domain = R::SPECIALIZE.then(|| value.ty.clone());
                value.rewrite_with(rewriter)?;
                next.rewrite_with_domain(rewriter, computed_domain.as_ref())?;
            }
            Self::Observe { binding, inner } => {
                inner.rewrite_with_domain(rewriter, domain)?;
                // The temporary subject is in scope for the complete computed
                // pattern. Once its error domain is concrete, a direct match
                // can replace the observation if no later read needs the alias.
                if R::SPECIALIZE
                    && let Self::Then { first, value, next } = inner.as_mut()
                    && matches!(first.as_ref(), Self::Wild)
                    && matches!(&value.kind, ExprKind::Local(id) if id == binding)
                    && matches!(&value.ty, Term::ErrorResult { result, .. }
                        if !matches!(result.as_ref(), Term::Rigid { .. }
                            | Term::Bound { .. } | Term::Hole { .. }
                            | Term::AssociatedType { .. }))
                    && crate::free_bindings::collect_pattern(next, &mut 4096)
                        .is_ok_and(|free| !free.contains(binding))
                {
                    *self = *std::mem::replace(next, Box::new(Self::Wild));
                }
            }
            Self::Guard { pattern, condition } => {
                pattern.rewrite_with_domain(rewriter, domain)?;
                condition.rewrite_with(rewriter)?;
            }
            Self::Remap { pattern, .. } | Self::Binding { inner: pattern, .. } => {
                pattern.rewrite_with_domain(rewriter, domain)?
            }
            Self::Or(alternatives) => {
                for pattern in alternatives {
                    pattern.rewrite_with_domain(rewriter, domain)?;
                }
            }
            Self::Tuple(fields) => {
                let domains = match domain {
                    Some(Term::Tuple(types)) if types.len() == fields.len() => Some(types),
                    _ => None,
                };
                for (index, pattern) in fields.iter_mut().enumerate() {
                    pattern.rewrite_with_domain(rewriter, domains.map(|types| &types[index]))?;
                }
            }
            Self::AnonymousRecord { names, fields } => {
                for (index, pattern) in fields.iter_mut().enumerate() {
                    let field_domain = match (domain, names.get(index)) {
                        (Some(Term::Record(types)), Some(name)) => types
                            .iter()
                            .find(|(field, _)| field == name)
                            .map(|(_, ty)| ty),
                        _ => None,
                    };
                    pattern.rewrite_with_domain(rewriter, field_domain)?;
                }
            }
            Self::NormalForm {
                arguments: fields, ..
            }
            | Self::TypeTuple(fields)
            | Self::NominalType { fields, .. }
            | Self::Record { fields, .. }
            | Self::Variant { fields, .. } => {
                for pattern in fields {
                    pattern.rewrite_with(rewriter)?;
                }
            }
            _ => {}
        }
        if let Some((errors, result)) = completion {
            let mut payload = (**result).clone();
            rewriter.ty(&mut payload)?;
            if matches!(payload, Term::ErrorResult { .. }) {
                let mut labels = errors.clone();
                for label in &mut labels {
                    rewriter.ty(label)?;
                }
                crate::error_results::specialize::complete_ignored_success_pattern(
                    self, &labels, &payload,
                );
            }
        }
        Ok(())
    }
}

/// Representation selected for an integer operation, not a safety proof.
pub fn machine_integer_type(expr: &Expr) -> Option<crate::Primitive> {
    machine_integer_type_in(expr, None)
}

pub fn machine_integer_type_in(
    expr: &Expr,
    target: Option<crate::target::TargetData>,
) -> Option<crate::Primitive> {
    let supported = |p: crate::Primitive| match target {
        Some(target) => target.integer_layout(p).is_some(),
        None => p.fixed_integer_layout().is_some(),
    };
    let operand = match &expr.kind {
        ExprKind::IntegerBinary { left, right, .. } => {
            if left.ty == Term::Primitive(crate::Primitive::Never) {
                &right.ty
            } else {
                &left.ty
            }
        }
        ExprKind::IntegerNegate(value) => &value.ty,
        _ => return None,
    };
    match operand {
        Term::Primitive(p) if supported(*p) => Some(*p),
        _ => match expr.ty {
            Term::Primitive(p) if supported(p) => Some(p),
            _ => None,
        },
    }
}

/// Structural pointer-operation checks, independent of memory access evidence.
pub fn pointer_operation_error(expr: &Expr) -> Option<&'static str> {
    pointer_operation_error_in(expr, None)
}

pub fn pointer_operation_error_in(
    expr: &Expr,
    target: Option<crate::target::TargetData>,
) -> Option<&'static str> {
    pointer_operation_error_core(expr, |inner| {
        bit_writeback_width_in(inner, target).is_some()
    })
}

pub fn pointer_operation_error_with_world(
    world: &impl crate::LayoutWorld,
    expr: &Expr,
    fuel: &mut usize,
) -> Option<&'static str> {
    pointer_operation_error_core(expr, |inner| {
        bit_writeback_width_with_world(world, inner, fuel).is_some()
    })
}

fn pointer_operation_error_core(
    expr: &Expr,
    bit_write_storage_allowed: impl FnOnce(&Term) -> bool,
) -> Option<&'static str> {
    use ExprKind as K;
    match &expr.kind {
        K::ConstAddress { value, .. } => {
            if expr.ty != Term::Pointer(Box::new(value.ty.clone())) {
                return Some("const-address type disagrees with pointee");
            }
        }
        K::StaticAddress(_) => {
            if !matches!(expr.ty, Term::Pointer(_)) {
                return Some("static-address must have pointer type");
            }
        }
        K::AddressOf(place) => {
            if expr.ty != Term::Pointer(Box::new(place.ty.clone())) {
                return Some("address-of result does not match its place type");
            }
            let mut place = place.as_ref();
            let mut depth = 0;
            while let K::AnonymousField { value, .. } | K::Field { value, .. } = &place.kind {
                if depth >= 128 {
                    return Some("address place depth exhausted");
                }
                depth += 1;
                place = value;
            }
            if !matches!(place.kind, K::Local(_)) {
                return Some("address-of requires a local or field place");
            }
        }
        K::ReadPointer(pointer) => match &pointer.ty {
            Term::Pointer(inner) if **inner == expr.ty => (),
            _ => return Some("pointer read type mismatch"),
        },
        K::PointerAnonymousField {
            pointer,
            name,
            index,
        } => {
            let (Term::Pointer(base), Term::Pointer(result)) = (&pointer.ty, &expr.ty) else {
                return Some("record field pointer requires pointer operands");
            };
            match base.as_ref() {
                Term::Record(fields)
                    if fields
                        .get(*index)
                        .is_some_and(|(label, ty)| label == name && ty == result.as_ref()) =>
                {
                    ()
                }
                Term::AssociatedType { .. }
                | Term::Rigid { .. }
                | Term::NormalForm { .. }
                | Term::Bound { .. }
                | Term::Hole { .. } => (),
                _ => return Some("record field pointer label, index or type mismatch"),
            }
        }
        K::PointerField { pointer, .. } => {
            if !matches!(pointer.ty, Term::Pointer(_)) || !matches!(expr.ty, Term::Pointer(_)) {
                return Some("field pointer requires pointer operands");
            }
        }
        K::BitWritePointer { pointer, .. } => match &pointer.ty {
            Term::Pointer(inner) if bit_write_storage_allowed(inner) => (),
            _ => {
                return Some(
                    "bit writeback pointer requires an unrestricted scalar representation",
                );
            }
        },
        K::WritePointer { pointer, value } => match &pointer.ty {
            Term::Pointer(inner)
                if (**inner == value.ty && expr.ty == Term::Primitive(crate::Primitive::Void))
                    || (value.ty == Term::Primitive(crate::Primitive::Never)
                        && expr.ty == Term::Primitive(crate::Primitive::Never)) =>
            {
                ()
            }
            _ => return Some("pointer write type mismatch"),
        },
        _ => (),
    }
    None
}

/// Structural representation rules for normalized bit-position updates. This
/// checks widths/types only; availability and evaluation order belong to the
/// resource and execution layers.
fn bit_writeback_width_in(
    storage: &Term,
    target: Option<crate::target::TargetData>,
) -> Option<usize> {
    match storage {
        Term::Primitive(crate::Primitive::BitVec(width)) => Some(*width),
        Term::Primitive(primitive) => primitive
            .unrestricted_scalar_width_in(target)
            .map(|n| n as usize),
        _ => None,
    }
}

pub fn bit_writeback_width_with_world(
    world: &impl crate::LayoutWorld,
    storage: &Term,
    fuel: &mut usize,
) -> Option<usize> {
    if let Some(width) = bit_writeback_width_in(storage, world.target()) {
        return Some(width);
    }
    let Term::Nominal { .. } = storage else {
        return None;
    };
    let Ok(Some(crate::NominalLayout::BitPackedStruct(fields))) =
        world.nominal_layout(storage, fuel)
    else {
        return None;
    };
    let Ok(layout) = crate::bit_packed_struct_layout(world, &fields, fuel) else {
        return None;
    };
    (!layout.restricted).then_some(layout.total_bits as usize)
}

fn bit_writeback_width_check(
    width: Option<usize>,
    start: usize,
    end: usize,
    value: &Term,
    result: &Term,
) -> Option<&'static str> {
    use crate::Primitive;
    let Some(width) = width else {
        return Some("bit writeback requires an unrestricted scalar representation");
    };
    let never = Term::Primitive(Primitive::Never);
    if start > end
        || end > width
        || (*result != Term::Primitive(Primitive::Void) && !(*result == never && *value == never))
        || (*value != never && *value != Term::Primitive(Primitive::BitVec(end - start)))
    {
        return Some("bit writeback width or result type mismatch");
    }
    None
}

pub fn bit_writeback_error(
    storage: &Term,
    start: usize,
    end: usize,
    value: &Term,
    result: &Term,
) -> Option<&'static str> {
    bit_writeback_error_in(storage, start, end, value, result, None)
}

pub fn bit_writeback_error_in(
    storage: &Term,
    start: usize,
    end: usize,
    value: &Term,
    result: &Term,
    target: Option<crate::target::TargetData>,
) -> Option<&'static str> {
    bit_writeback_width_check(
        bit_writeback_width_in(storage, target),
        start,
        end,
        value,
        result,
    )
}

pub fn bit_writeback_error_with_world(
    world: &impl crate::LayoutWorld,
    storage: &Term,
    start: usize,
    end: usize,
    value: &Term,
    result: &Term,
    fuel: &mut usize,
) -> Option<&'static str> {
    bit_writeback_width_check(
        bit_writeback_width_with_world(world, storage, fuel),
        start,
        end,
        value,
        result,
    )
}

/// Current pointer interpreter subset: representation reads/writes whose Copy
/// behavior is intrinsic. Nominal ownership transfer needs resource evidence.
/// Bounded shape check for scalar-only observation values. Product types
/// still require separate Copy evidence; their structure does not grant
/// copying or authorize user-defined cleanup inside a failed candidate.
pub fn scalar_observation_shape(ty: &Term) -> bool {
    scalar_observation_shape_in_package(None, ty)
}

/// Registered Tuple layouts may be inspected without unfolding normal-form
/// identity. This checks representation only; callers still require Copy.
pub fn scalar_observation_shape_in_package(package: Option<&Package>, ty: &Term) -> bool {
    let mut pending = vec![ty];
    let mut remaining = 4096usize;
    while let Some(ty) = pending.pop() {
        let Some(next) = remaining.checked_sub(1) else {
            return false;
        };
        remaining = next;
        if let Some(fields) = crate::normal_forms::tuple_fields(package, ty) {
            if fields.len().saturating_add(pending.len()) > remaining {
                return false;
            }
            pending.extend(fields);
            continue;
        }
        match ty {
            Term::Primitive(crate::Primitive::Void) => {}
            Term::Primitive(_) if intrinsic_pointer_value(ty) => {}
            Term::Tuple(fields) if fields.len().saturating_add(pending.len()) <= remaining => {
                pending.extend(fields)
            }
            Term::Record(fields) if fields.len().saturating_add(pending.len()) <= remaining => {
                pending.extend(fields.iter().map(|(_, ty)| ty))
            }
            _ => return false,
        }
    }
    true
}

pub fn intrinsic_pointer_value(ty: &Term) -> bool {
    matches!(
        ty,
        Term::Pointer(_)
            | Term::Primitive(
                crate::Primitive::Void
                    | crate::Primitive::Usize
                    | crate::Primitive::Isize
                    | crate::Primitive::Bool
                    | crate::Primitive::Integer
                    | crate::Primitive::Float
                    | crate::Primitive::Symbol
                    | crate::Primitive::Char
                    | crate::Primitive::BitVec(_)
                    | crate::Primitive::F16
                    | crate::Primitive::Bf16
                    | crate::Primitive::F32
                    | crate::Primitive::F64
            )
    ) || matches!(ty,Term::Primitive(p) if p.fixed_integer_layout().is_some())
}

pub fn bit_update_error(
    storage: &Term,
    selections: &[BitSelection],
    value: &Term,
    result: &Term,
) -> Option<&'static str> {
    bit_update_error_in(storage, selections, value, result, None)
}

/// Validate a writeback using the selected target for platform-integer indices.
/// The storage representation is checked independently of the index width.
pub fn bit_update_error_in(
    storage: &Term,
    selections: &[BitSelection],
    value: &Term,
    result: &Term,
    target: Option<crate::target::TargetData>,
) -> Option<&'static str> {
    bit_update_layout_error_in(
        storage,
        selections.iter().map(BitSelection::layout),
        value,
        result,
        target,
    )
}

pub fn bit_update_error_with_world(
    world: &impl crate::LayoutWorld,
    storage: &Term,
    selections: &[BitSelection],
    value: &Term,
    result: &Term,
    fuel: &mut usize,
) -> Option<&'static str> {
    bit_update_layout_error_with_world(
        world,
        storage,
        selections.iter().map(BitSelection::layout),
        value,
        result,
        fuel,
    )
}

fn bit_update_layout_width_check<'a>(
    total_width: Option<usize>,
    selections: impl IntoIterator<Item = BitSelectionLayout<&'a Term>>,
    value: &Term,
    result: &Term,
    target: Option<crate::target::TargetData>,
) -> Option<&'static str> {
    let Some(total_width) = total_width else {
        return Some("bit writeback requires an unrestricted scalar representation");
    };
    let mut width = total_width;
    let mut divergent = false;
    for selection in selections {
        let Some(next) = selection.output_width(width) else {
            return Some("bit writeback selection is out of bounds");
        };
        for ty in selection.inputs() {
            divergent |= **ty == Term::Primitive(crate::Primitive::Never);
            if matches!(**ty, Term::Primitive(p) if !matches!(p,crate::Primitive::Integer | crate::Primitive::Never) && target.map_or_else(|| p.fixed_integer_layout(), |target| target.integer_layout(p)).is_none())
            {
                return Some("bit writeback index must be an integer");
            }
        }
        width = next;
    }
    if divergent {
        if *result != Term::Primitive(crate::Primitive::Never) {
            return Some("divergent bit writeback must have Never type");
        }
        if *value != Term::Primitive(crate::Primitive::Never)
            && *value != Term::Primitive(crate::Primitive::BitVec(width))
        {
            return Some("bit writeback width or result type mismatch");
        }
        return None;
    }
    bit_writeback_width_check(Some(total_width), 0, width, value, result)
}

pub fn bit_update_layout_error_in<'a>(
    storage: &Term,
    selections: impl IntoIterator<Item = BitSelectionLayout<&'a Term>>,
    value: &Term,
    result: &Term,
    target: Option<crate::target::TargetData>,
) -> Option<&'static str> {
    bit_update_layout_width_check(
        bit_writeback_width_in(storage, target),
        selections,
        value,
        result,
        target,
    )
}

pub fn bit_update_layout_error_with_world<'a>(
    world: &impl crate::LayoutWorld,
    storage: &Term,
    selections: impl IntoIterator<Item = BitSelectionLayout<&'a Term>>,
    value: &Term,
    result: &Term,
    fuel: &mut usize,
) -> Option<&'static str> {
    bit_update_layout_width_check(
        bit_writeback_width_with_world(world, storage, fuel),
        selections,
        value,
        result,
        world.target(),
    )
}
