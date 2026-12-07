//! Linear invocation code. Unsupported operations are detected before execution.
//! Constants and default templates own bounded typed NIR copies; opcodes never evaluate trees.
pub mod associated;
pub mod bit_updates;
pub mod bits;
pub mod closures;
pub mod constants;
pub mod declaration_inputs;

pub use declaration_inputs::DeclarationInputPlan;

pub mod definitions;
pub mod instances;
pub mod leaf_inputs;
pub mod leaf_patterns;
pub mod lists;
pub mod metadata;
pub mod methods;
pub mod normal_types;
pub mod objects;
pub mod observations;
mod patterns;
mod preparation;
pub mod scalar;
pub mod staged_inputs;
pub mod type_constructors;

use nir::program::{ArgumentPassing, Expr, ExprKind as K, FieldOwner, LocalId, SourceRange};
use nir::{Primitive, Term};
use scalar::{OwnedScalar, Scalar};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

pub type Register = usize;

#[derive(Debug)]
pub struct ErrorConversion {
    pub conversion: nir::error_results::Conversion,
    pub input: Term,
    pub output: Term,
}

impl fmt::Display for ErrorConversion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(error-conversion {} (input {}) (output {}))",
            self.conversion, self.input, self.output
        )
    }
}

#[derive(Debug)]
pub struct BitsOp {
    pub destination: Register,
    pub operation: bits::Operation,
    pub inputs: Vec<(Register, Term)>,
    pub output: Term,
}

#[derive(Debug)]
pub struct TypeInputPlanOp {
    pub destination: Register,
    pub selected: Option<Register>,
    pub plan: Arc<DeclarationInputPlan>,
    pub collisions: Vec<Register>,
    pub environment: Vec<(LocalId, Register)>,
}

#[derive(Debug)]
pub struct LocalListIndexOp {
    pub destination: Register,
    pub contract: Arc<lists::Index>,
    pub list: Register,
    pub list_source: SourceRange,
    pub index: leaf_inputs::Selector,
}

#[derive(Debug)]
pub struct LocalObjectAccessOp {
    pub destination: Register,
    pub access: Arc<objects::ObjectAccess>,
    pub receiver: Register,
    pub receiver_source: SourceRange,
    pub selectors: Vec<leaf_inputs::Selector>,
}

#[derive(Debug)]
pub struct FieldOperationOp {
    pub destination: Register,
    pub op: observations::FieldOp,
    pub operands: Vec<Register>,
    pub ty: Arc<Term>,
}

#[derive(Debug)]
pub struct VariantOp {
    pub destination: Register,
    pub declaration: nir::DeclarationId,
    pub index: usize,
    pub ty: Term,
    pub fields: Vec<Register>,
}

#[derive(Debug)]
pub struct RecordOp {
    pub destination: Register,
    pub declaration: Option<nir::DeclarationId>,
    pub ty: Term,
    pub fields: Vec<Register>,
}

#[derive(Debug)]
pub struct WriteBitsOp {
    pub local: Register,
    pub value: Register,
    pub fields: Vec<(FieldOwner, usize)>,
    pub storage_type: Term,
    pub output: Term,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug)]
pub struct FieldOp {
    pub destination: Register,
    pub base: Register,
    pub local: bool,
    pub nominal: Option<nir::DeclarationId>,
    pub name: Option<String>,
    pub index: usize,
    pub ty: Term,
    pub base_source: SourceRange,
}

#[derive(Debug)]
pub struct BeginCallOp {
    pub call: Register,
    pub callee: Register,
    pub callee_source: SourceRange,
    pub parameter_bindings: Vec<LocalId>,
    pub prepare_defaults: bool,
    pub method: Option<Arc<methods::Method>>,
}

#[derive(Debug)]
pub struct ReferenceOp {
    pub destination: Register,
    pub base: Register,
    pub local: bool,
    pub fields: Vec<(FieldOwner, usize)>,
    pub rebind: bool,
}

#[derive(Debug)]
pub struct DefaultArgumentOp {
    pub call: Register,
    pub destination: Register,
    pub value: Arc<Expr>,
    pub imports: Vec<LocalId>,
    pub dynamic: bool,
}

#[derive(Debug)]
pub struct PrepareIntrinsicOp {
    pub tag: nir::intrinsics::Tag,
    pub binding: Option<Arc<nir::intrinsics::Checked>>,
    pub inputs: Vec<Term>,
    pub output: Term,
}

#[derive(Debug)]
pub struct LogicalFinishOp {
    pub destination: Register,
    pub is_and: bool,
    pub left: Register,
    pub right: Register,
    pub inputs: [Arc<Term>; 2],
    pub output: Arc<Term>,
}

#[derive(Debug)]
pub struct BeginTypePatternOp {
    pub identity: Register,
    pub destination: Register,
    pub value: Register,
    pub shape: nir::pattern_structure::TypeStructure,
}

#[derive(Debug)]
pub enum Op {
    AssociatedValue {
        destination: Register,
        access: Arc<associated::Access>,
    },
    BeginTypePattern(Box<BeginTypePatternOp>),
    TypePatternField {
        identity: Register,
        destination: Option<Register>,
        value: Register,
        index: usize,
    },
    FinishTypePattern {
        identity: Register,
    },
    CheckPatternStructure {
        destination: Register,
        value: Register,
        shape: Arc<nir::pattern_structure::Structure>,
    },
    PatternStructureField {
        destination: Option<Register>,
        value: Register,
        shape: Arc<nir::pattern_structure::Structure>,
        index: usize,
    },
    BindPattern {
        local: Register,
        value: Register,
        observe: bool,
    },
    ClearPatternAlias {
        local: Register,
    },
    CheckPatternRemap(Arc<Vec<(Register, Register)>>),
    RemapPattern(Arc<Vec<(Register, Register)>>),
    BeginInstance {
        constructor: Arc<instances::Constructor>,
    },
    RetainInstanceArgument {
        value: Register,
    },
    FreezeInstanceArgument {
        domain: Box<Term>,
    },
    FinishInstance {
        destination: Register,
        direct: bool,
    },
    PreparePredicate {
        valid: bool,
    },
    CheckPredicate {
        value: Register,
        condition_source: SourceRange,
    },
    PrepareNewtypeConversion {
        identity: Register,
        input: Arc<Term>,
        output: Arc<Term>,
    },
    FinishNewtypeConversion {
        identity: Register,
        destination: Register,
        value: Register,
    },
    CheckBuildMetadata,
    ReadBuildMetadata {
        destination: Register,
        selector: Register,
        snapshot: Arc<metadata::Snapshot>,
    },
    CheckDefinitionBuild(Arc<definitions::Build>),
    BuildDefinition {
        destination: Register,
        value: Register,
        build: Arc<definitions::Build>,
    },
    CheckPublishLocalDef(Arc<definitions::LocalDef>),
    PublishLocalDef {
        destination: Register,
        local_def: Arc<definitions::LocalDef>,
    },
    CheckObservation(Arc<observations::Observation>),
    Observe {
        destination: Register,
        value: Register,
        observation: Arc<observations::Observation>,
    },
    BeginBitUpdate {
        identity: Register,
        plan: Arc<bit_updates::Plan>,
    },
    SelectBitRange {
        identity: Register,
        index: usize,
    },
    FinishBitUpdate {
        identity: Register,
        value: Register,
    },
    BitOperand {
        value: Register,
        requires_bits: bool,
    },
    Bits(Box<BitsOp>),
    BeginClosure {
        closure: Register,
        constructor: Arc<closures::Constructor>,
    },
    Capture {
        closure: Register,
        index: usize,
        value: Register,
    },
    Closure {
        closure: Register,
        destination: Register,
    },
    TypeInputPlan(Box<TypeInputPlanOp>),
    Stage(Box<staged_inputs::Instruction>),
    BeginContextualInput {
        expected: Arc<Term>,
        input: Arc<normal_types::Shape>,
    },
    AppendNormalContainer {
        parent: Register,
        value: Register,
        spread: bool,
        diverges: bool,
    },
    FinishNormalContainer {
        value: Register,
        diverges: bool,
    },
    NormalResult {
        destination: Register,
        value: Register,
        diverges: bool,
    },
    NormalLiteral {
        destination: Register,
    },
    CheckListAppend {
        local: Register,
        ty: Box<Term>,
    },
    ListAppend {
        local: Register,
        suffix: Register,
        ty: Box<Term>,
    },
    PrepareListIndex {
        destination: Register,
        contract: Arc<lists::Index>,
    },
    CheckIndexedList {
        prepared: Register,
        value: Register,
        contract: Arc<lists::Index>,
    },
    ListIndex {
        destination: Register,
        list: Register,
        index: Register,
    },
    LocalListIndex(Box<LocalListIndexOp>),
    PrepareList {
        destination: Register,
        list: Arc<lists::Construction>,
    },
    List {
        destination: Register,
        list: Arc<lists::Construction>,
        values: Vec<Register>,
    },
    PrepareListOperation {
        destination: Register,
        operation: Arc<lists::Operation>,
    },
    CheckListOperand {
        right: bool,
        prepared: Register,
        value: Register,
        ty: Arc<Term>,
    },
    ListLength {
        destination: Register,
        value: Register,
        ty: Arc<Term>,
        local: bool,
        value_source: SourceRange,
    },
    ListConcat {
        destination: Register,
        left: Register,
        right: Register,
    },
    LocalObjectAccess(Box<LocalObjectAccessOp>),
    PrepareSnapshot {
        input: Box<Term>,
        output: Box<Term>,
    },
    PrepareBitVecType {
        input: Box<Term>,
        output: Box<Term>,
    },
    BitVecType {
        destination: Register,
        width: Register,
    },
    PrepareTypeConstructor(Arc<type_constructors::Constructor>),
    CheckTypeConstructorInput {
        constructor: Arc<type_constructors::Constructor>,
        index: usize,
        value: Register,
    },
    TypeConstructor {
        destination: Register,
        constructor: Arc<type_constructors::Constructor>,
        inputs: Vec<Register>,
    },
    PrepareTypeEqual {
        ty: Arc<Term>,
        inputs: [Arc<Term>; 2],
    },
    TypeDescription(Register),
    TypeIdentity(Register),
    CheckBool(Register),
    TypeEqual {
        destination: Register,
        left: Register,
        right: Register,
    },
    CheckTemplateEqual {
        output: Arc<Term>,
        inputs: [Arc<Term>; 2],
    },
    TemplateEqual {
        destination: Register,
        left: Register,
        right: Register,
        inputs: [Arc<Term>; 2],
    },
    PrepareTypeKind {
        ty: Arc<Term>,
        operand: Arc<Term>,
    },
    TypeKind {
        destination: Register,
        kind: nir::TypeKind,
        operand: Register,
    },
    PrepareTypeQualified {
        ty: Arc<Term>,
        operand: Arc<Term>,
    },
    TypeQualified {
        destination: Register,
        qualifier: nir::TypeQualifier,
        operand: Register,
    },
    PrepareTypeNotSized {
        ty: Arc<Term>,
        operand: Arc<Term>,
    },
    TypeNotSized {
        destination: Register,
        operand: Register,
    },
    FieldOperation(Box<FieldOperationOp>),
    PrepareObjectAccess(Arc<objects::ObjectAccess>),
    ObjectAccess {
        destination: Register,
        access: Arc<objects::ObjectAccess>,
        packet: Register,
    },
    PrepareObject(Arc<objects::ObjectConstructor>),
    CheckObjectEntry {
        object: Arc<objects::ObjectConstructor>,
        index: usize,
        value: Register,
    },
    Object {
        destination: Register,
        object: Arc<objects::ObjectConstructor>,
        fields: Vec<Register>,
    },
    Tuple {
        destination: Register,
        fields: Vec<Register>,
    },
    Array {
        destination: Register,
        fields: Vec<Register>,
        ty: Arc<Term>,
    },
    MatchLeaf {
        destination: Register,
        value: Register,
        pattern: Arc<leaf_patterns::Leaf>,
    },
    NonExhaustiveMatch,
    InvalidControlFlow,
    CommitScope,

    PrepareOptional {
        destination: Register,
        ty: Arc<Term>,
        input: Option<(Arc<Term>, SourceRange)>,
    },
    Optional {
        destination: Register,
        ty: Arc<Term>,
        value: Option<Register>,
        value_source: SourceRange,
    },
    PrepareError {
        destination: Register,
        conversion: Arc<ErrorConversion>,
    },
    ErrorConvert {
        destination: Register,
        value: Register,
        conversion: Arc<ErrorConversion>,
    },

    PrepareAggregate {
        destination: Register,
        ty: Box<Term>,
    },
    Variant(Box<VariantOp>),

    Record(Box<RecordOp>),

    WriteBits(Box<WriteBitsOp>),
    CheckBinding(Register),
    WritePlace {
        local: Register,
        value: Register,
        fields: Vec<(FieldOwner, usize)>,
    },
    Field(Box<FieldOp>),

    BeginCall(Box<BeginCallOp>),
    CheckCallArgument {
        call: Register,
        parameter: usize,
        is_default: bool,
        passing: ArgumentPassing,
        argument_source: SourceRange,
    },
    Reference(Box<ReferenceOp>),
    DefaultArgument(Box<DefaultArgumentOp>),
    StoreCallArgument {
        call: Register,
        parameter: usize,
        value: Register,
    },
    Invoke {
        call: Register,
        destination: Register,
    },
    PrepareIntrinsic(Box<PrepareIntrinsicOp>),
    Intrinsic {
        destination: Register,
        binding: Option<Arc<nir::intrinsics::Checked>>,
        inputs: Vec<Register>,
    },
    Constant {
        destination: Register,
        constant: constants::Id,
    },
    FunctionInstance {
        destination: Register,
        instance: Arc<instances::Function>,
    },
    TraitMethod {
        destination: Register,
        method: Arc<methods::Method>,
    },
    PrepareScalar(Arc<OwnedScalar>),
    CheckScalarOperand {
        scalar: Arc<OwnedScalar>,
        value: Register,
    },
    Scalar {
        destination: Register,
        scalar: Arc<OwnedScalar>,
        left: Register,
        right: Option<Register>,
    },
    Unit(Register),
    EnterScope,
    LeaveScope,
    Unwind {
        scopes: usize,
        calls: usize,
    },
    BreakEnclosing(LocalId),
    ContinueEnclosing(LocalId),
    Read {
        destination: Register,
        local: Register,
    },
    Store {
        local: Register,
        value: Register,
        initialize: bool,
    },
    Not {
        destination: Register,
        value: Register,
        ty: Box<Term>,
    },
    Jump(usize),
    Branch {
        condition: Register,
        when: bool,
        target: usize,
    },
    LogicalLeft {
        destination: Register,
        is_and: bool,
        left: Register,
        done_target: usize,
    },
    LogicalFinish(Box<LogicalFinishOp>),
    Finish {
        value: Register,
        explicit: bool,
    },
}

#[derive(Debug)]
pub struct Instruction {
    pub source: SourceRange,
    pub op: Op,
}

const _: () = assert!(std::mem::size_of::<Op>() <= 48);

const _: () = assert!(std::mem::size_of::<Instruction>() <= 56);

#[derive(Debug)]
pub struct Program {
    constants: Vec<Arc<constants::Constant>>,
    instructions: Vec<Instruction>,
    // Only loops containing a suspension need an external entry point.
    loop_regions: BTreeMap<(LocalId, usize), LoopRegion>,
    locals: Vec<(LocalId, Register)>,
    registers: usize,
    prepared_type_slots: Vec<usize>,
    prepared_type_count: usize,
    storage_work: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct LoopRegion {
    pub start: usize,
    pub end: usize,
    pub scope_depth: usize,
    pub call_depth: usize,
}

impl Program {
    /// Repeated lowerings may reuse an identity in disjoint instruction ranges.
    pub fn enclosing_loop(&self, identity: LocalId, suspended_at: usize) -> Option<LoopRegion> {
        self.loop_regions
            .range((identity, 0)..=(identity, suspended_at))
            .next_back()
            .map(|(_, region)| *region)
            .filter(|region| suspended_at < region.end)
    }

    pub fn constants(&self) -> &[Arc<constants::Constant>] {
        &self.constants
    }

    pub fn instructions(&self) -> &[Instruction] {
        &self.instructions
    }

    pub fn locals(&self) -> &[(LocalId, Register)] {
        &self.locals
    }

    /// Conservative retention charge, including copied payloads and lowering work.
    /// These units bound storage; they are not a byte-size or timing measurement.
    pub fn storage_work(&self) -> usize {
        self.storage_work
    }

    pub fn registers(&self) -> usize {
        self.registers
    }

    /// Compact frame-local slots for observed domains; ordinary value registers
    /// do not allocate Type storage. The index table is shared with the code.
    pub fn prepared_type_slot(&self, register: Register) -> Option<usize> {
        self.prepared_type_slots
            .get(register)
            .copied()
            .filter(|slot| *slot != usize::MAX)
    }

    pub fn prepared_type_count(&self) -> usize {
        self.prepared_type_count
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported(SourceRange),
    Budget(SourceRange),
    Depth(SourceRange),
    InvalidControl(SourceRange),
    InvalidPreparation(SourceRange),
    /// Definition-checking evidence reached executable pattern lowering.
    UnresolvedTypeEvidence(SourceRange),
}

impl Error {
    pub fn source(&self) -> SourceRange {
        match *self {
            Self::Unsupported(source)
            | Self::Budget(source)
            | Self::Depth(source)
            | Self::InvalidControl(source)
            | Self::InvalidPreparation(source)
            | Self::UnresolvedTypeEvidence(source) => source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(source) => {
                write!(
                    f,
                    "expression is not supported by the comptime bytecode compiler at {source}"
                )
            }
            Self::Budget(source) => {
                write!(
                    f,
                    "comptime bytecode compilation budget exhausted at {source}"
                )
            }
            Self::Depth(source) => write!(
                f,
                "comptime bytecode compilation nesting depth limit exceeded at {source}"
            ),
            Self::InvalidControl(source) => write!(
                f,
                "invalid control flow target during comptime bytecode compilation at {source}"
            ),
            Self::InvalidPreparation(source) => write!(
                f,
                "invalid input or type preparation during comptime bytecode compilation at {source}"
            ),
            Self::UnresolvedTypeEvidence(source) => write!(
                f,
                "unresolved definition-checking type evidence reached executable comptime pattern lowering at {source}"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl fmt::Display for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(engine-code (registers {}) (locals", self.registers)?;
        for (local, slot) in &self.locals {
            write!(f, " ({local} {slot})")?;
        }
        write!(f, ") (prepared-types")?;
        for (register, slot) in self.prepared_type_slots.iter().enumerate() {
            if *slot != usize::MAX {
                write!(f, " (%{register} {slot})")?;
            }
        }
        write!(f, ") (constants")?;
        for (index, value) in self.constants.iter().enumerate() {
            write!(f, " ({index} {value})")?;
        }
        if !self.loop_regions.is_empty() {
            write!(f, ") (loop-regions")?;
            for ((id, _), region) in &self.loop_regions {
                write!(
                    f,
                    " ({id} (continue {}) (break {}) (scope-depth {}) (call-depth {}))",
                    region.start, region.end, region.scope_depth, region.call_depth
                )?;
            }
        }
        write!(f, ") (instructions")?;
        for (pc, instruction) in self.instructions.iter().enumerate() {
            write!(
                f,
                " ({pc} (source {} {}) ",
                instruction.source.start, instruction.source.end
            )?;
            match &instruction.op {
                Op::BeginTypePattern(op) => {
                    let BeginTypePatternOp {
                        identity,
                        destination,
                        value,
                        shape,
                    } = op.as_ref();
                    write!(
                        f,
                        "(begin-type-pattern %{identity} (matched %{destination}) (value %{value}) {shape})"
                    )?;
                }
                Op::TypePatternField {
                    identity,
                    destination,
                    value,
                    index,
                } => {
                    write!(f, "(type-pattern-field %{identity} (destination")?;
                    if let Some(destination) = destination {
                        write!(f, " %{destination}")?;
                    }
                    write!(f, ") (value %{value}) (index {index}))")?;
                }
                Op::FinishTypePattern { identity } => {
                    write!(f, "(finish-type-pattern %{identity})")?
                }
                Op::CheckPatternStructure {
                    destination,
                    value,
                    shape,
                } => write!(
                    f,
                    "(check-pattern-structure %{destination} %{value} {shape})"
                )?,
                Op::PatternStructureField {
                    destination,
                    value,
                    shape,
                    index,
                } => {
                    write!(f, "(pattern-structure-field (destination")?;
                    if let Some(slot) = destination {
                        write!(f, " %{slot}")?;
                    }
                    write!(f, ") (value %{value}) (index {index}) {shape})")?;
                }
                Op::BindPattern {
                    local,
                    value,
                    observe,
                } => write!(f, "(pattern-bind %{local} %{value} (observe {observe}))")?,
                Op::ClearPatternAlias { local } => write!(f, "(pattern-clear-alias %{local})")?,
                Op::CheckPatternRemap(pairs) | Op::RemapPattern(pairs) => {
                    write!(
                        f,
                        "({}",
                        if matches!(instruction.op, Op::CheckPatternRemap(_)) {
                            "check-pattern-remap"
                        } else {
                            "pattern-remap"
                        }
                    )?;
                    for (from, to) in pairs.iter() {
                        write!(f, " (%{from} %{to})")?;
                    }
                    write!(f, ")")?;
                }
                Op::BeginInstance { constructor } => write!(f, "(begin-instance {constructor})")?,
                Op::RetainInstanceArgument { value } => {
                    write!(f, "(retain-instance-argument %{value})")?
                }
                Op::FreezeInstanceArgument { domain } => {
                    write!(f, "(freeze-instance-argument {domain})")?
                }
                Op::FinishInstance {
                    destination,
                    direct,
                } => write!(f, "(finish-instance %{destination} (direct {direct}))")?,
                Op::PreparePredicate { valid } => write!(f, "(prepare-predicate {valid})")?,
                Op::CheckPredicate {
                    value,
                    condition_source,
                } => write!(
                    f,
                    "(check-predicate %{value} (condition-source {} {}))",
                    condition_source.start, condition_source.end
                )?,
                Op::CheckBuildMetadata => write!(f, "(check-build-metadata)")?,
                Op::ReadBuildMetadata {
                    destination,
                    selector,
                    snapshot,
                } => write!(
                    f,
                    "(read-build-metadata %{destination} %{selector} {snapshot})"
                )?,
                Op::CheckDefinitionBuild(build) => write!(f, "(check-definition-build {build})")?,
                Op::BuildDefinition {
                    destination,
                    value,
                    build,
                } => write!(f, "(build-definition %{destination} %{value} {build})")?,
                Op::CheckPublishLocalDef(local_def) => {
                    write!(f, "(check-publish-local-def {local_def})")?
                }
                Op::PublishLocalDef {
                    destination,
                    local_def,
                } => write!(f, "(publish-local-def %{destination} {local_def})")?,
                Op::PrepareNewtypeConversion {
                    identity,
                    input,
                    output,
                } => write!(
                    f,
                    "(prepare-newtype-conversion %{identity} (input {input}) (output {output}))"
                )?,
                Op::FinishNewtypeConversion {
                    identity,
                    destination,
                    value,
                } => write!(
                    f,
                    "(finish-newtype-conversion %{destination} (plan %{identity}) (value %{value}))"
                )?,
                Op::CheckObservation(observation) => {
                    write!(f, "(check-observation {observation})")?
                }
                Op::Observe {
                    destination,
                    value,
                    observation,
                } => write!(f, "(observe %{destination} %{value} {observation})")?,
                Op::BeginBitUpdate { identity, plan } => {
                    write!(f, "(begin-bit-update %{identity} {plan})")?
                }
                Op::SelectBitRange { identity, index } => {
                    write!(f, "(select-bit-range %{identity} {index})")?
                }
                Op::FinishBitUpdate { identity, value } => {
                    write!(f, "(finish-bit-update %{identity} %{value})")?
                }
                Op::BitOperand {
                    value,
                    requires_bits,
                } => write!(f, "(bit-operand %{value} (requires-bits {requires_bits}))")?,
                Op::Bits(op) => {
                    let BitsOp {
                        destination,
                        operation,
                        inputs,
                        output,
                    } = &**op;
                    write!(f, "(bits %{destination} {operation} (inputs")?;
                    for (slot, ty) in inputs {
                        write!(f, " (%{slot} {ty})")?;
                    }
                    write!(f, ") (output {output}))")?;
                }
                Op::BeginClosure {
                    closure,
                    constructor,
                } => write!(f, "(begin-closure %{closure} {constructor})")?,
                Op::Capture {
                    closure,
                    index,
                    value,
                } => write!(f, "(capture %{closure} (index {index}) (value %{value}))")?,
                Op::Closure {
                    closure,
                    destination,
                } => write!(f, "(closure %{destination} (prepared %{closure}))")?,
                Op::TypeInputPlan(op) => {
                    let TypeInputPlanOp {
                        destination,
                        plan,
                        collisions,
                        environment,
                        selected,
                    } = &**op;
                    write!(f, "(type-input-plan %{destination}")?;
                    if let Some(slot) = selected {
                        write!(f, " (selected %{slot})")?;
                    }
                    f.write_str(" (environment")?;
                    for (binding, slot) in environment {
                        write!(f, " ({binding} %{slot})")?;
                    }
                    f.write_str(") (collision-registers")?;
                    for slot in collisions {
                        write!(f, " %{slot}")?;
                    }
                    write!(f, ") {plan})")?;
                }
                Op::CheckListAppend { local, ty } => {
                    write!(f, "(check-list-append %{local} {ty})")?
                }
                Op::ListAppend { local, suffix, ty } => {
                    write!(f, "(list-append %{local} %{suffix} {ty})")?
                }
                Op::PrepareListIndex {
                    destination,
                    contract,
                } => write!(f, "(prepare-list-index %{destination} {contract})")?,
                Op::CheckIndexedList {
                    prepared,
                    value,
                    contract,
                } => write!(
                    f,
                    "(check-indexed-list %{value} (prepared %{prepared}) {contract})"
                )?,
                Op::ListIndex {
                    destination,
                    list,
                    index,
                } => write!(f, "(list-index %{destination} %{list} %{index})")?,
                Op::LocalListIndex(op) => {
                    let LocalListIndexOp {
                        destination,
                        contract,
                        list,
                        list_source,
                        index,
                    } = &**op;
                    write!(
                        f,
                        "(local-list-index %{destination} {contract} (list %{list} (source {} {})) (index {index}))",
                        list_source.start, list_source.end
                    )?
                }
                Op::PrepareList { destination, list } => {
                    write!(f, "(prepare-list %{destination} {list})")?
                }
                Op::List {
                    destination,
                    list,
                    values,
                } => {
                    write!(f, "(list %{destination} {list} (values")?;
                    for value in values {
                        write!(f, " %{value}")?;
                    }
                    write!(f, "))")?;
                }
                Op::PrepareListOperation {
                    destination,
                    operation,
                } => write!(f, "(prepare-list-operation %{destination} {operation})")?,
                Op::CheckListOperand {
                    right,
                    prepared,
                    value,
                    ty,
                } => write!(
                    f,
                    "(check-list-operand %{value} (prepared %{prepared}) (right {right}) {ty})"
                )?,
                Op::ListLength {
                    destination,
                    value,
                    ty,
                    local,
                    value_source,
                } => write!(
                    f,
                    "(list-length %{destination} %{value} (type {ty}) (local {local}) (source {} {}))",
                    value_source.start, value_source.end
                )?,
                Op::ListConcat {
                    destination,
                    left,
                    right,
                } => write!(f, "(list-concat %{destination} %{left} %{right})")?,
                Op::LocalObjectAccess(op) => {
                    let LocalObjectAccessOp {
                        destination,
                        access,
                        receiver,
                        receiver_source,
                        selectors,
                    } = &**op;
                    write!(
                        f,
                        "(local-object-access %{destination} {access} (receiver %{receiver} (source {} {})) (selectors",
                        receiver_source.start, receiver_source.end
                    )?;
                    for selector in selectors {
                        write!(f, " {selector}")?;
                    }
                    write!(f, "))")?;
                }
                Op::Stage(operation) => write!(f, "{operation}")?,
                Op::BeginContextualInput { expected, input } => {
                    write!(f, "(begin-contextual-input (expected {expected}) {input})")?
                }
                Op::AppendNormalContainer {
                    parent,
                    value,
                    spread,
                    diverges,
                } => write!(
                    f,
                    "(append-normal-container %{parent} %{value} (spread {spread}) (diverges {diverges}))"
                )?,
                Op::FinishNormalContainer { value, diverges } => write!(
                    f,
                    "(finish-normal-container %{value} (diverges {diverges}))"
                )?,
                Op::NormalResult {
                    destination,
                    value,
                    diverges,
                } => write!(
                    f,
                    "(normal-result %{destination} %{value} (diverges {diverges}))"
                )?,
                Op::NormalLiteral { destination } => write!(f, "(normal-literal %{destination})")?,
                Op::AssociatedValue {
                    destination,
                    access,
                } => write!(f, "(read-associated %{destination} {access})")?,
                Op::PrepareSnapshot { input, output } => {
                    write!(f, "(prepare-snapshot (input {input}) (output {output}))")?
                }
                Op::PrepareBitVecType { input, output } => {
                    write!(f, "(prepare-bitvec-type (input {input}) (output {output}))")?
                }
                Op::BitVecType { destination, width } => {
                    write!(f, "(bitvec-type %{destination} %{width})")?
                }
                Op::PrepareTypeConstructor(constructor) => {
                    write!(f, "(prepare-type-constructor {constructor})")?
                }
                Op::CheckTypeConstructorInput {
                    constructor,
                    index,
                    value,
                } => write!(
                    f,
                    "(check-type-constructor-input {constructor} {index} %{value})"
                )?,
                Op::TypeConstructor {
                    destination,
                    constructor,
                    inputs,
                } => {
                    write!(f, "(construct-type %{destination} {constructor} (inputs")?;
                    for input in inputs {
                        write!(f, " %{input}")?;
                    }
                    write!(f, "))")?;
                }
                Op::PrepareTypeEqual { ty, inputs } => write!(
                    f,
                    "(prepare-type-equal (type {ty}) (left {}) (right {}))",
                    inputs[0], inputs[1]
                )?,
                Op::TypeIdentity(value) => write!(f, "(type-identity %{value})")?,
                Op::CheckBool(value) => write!(f, "(check-bool %{value})")?,
                Op::TypeDescription(value) => write!(f, "(type-description %{value})")?,
                Op::TypeEqual {
                    destination,
                    left,
                    right,
                } => write!(f, "(type-equal %{destination} %{left} %{right})")?,
                Op::CheckTemplateEqual { output, inputs } => write!(
                    f,
                    "(check-template-equal (output {output}) (left {}) (right {}))",
                    inputs[0], inputs[1]
                )?,
                Op::TemplateEqual {
                    destination,
                    left,
                    right,
                    ..
                } => write!(f, "(template-equal %{destination} %{left} %{right})")?,
                Op::PrepareTypeKind { ty, operand } => {
                    write!(f, "(prepare-type-kind (type {ty}) (operand {operand}))")?
                }
                Op::TypeKind {
                    destination,
                    kind,
                    operand,
                } => write!(f, "(type-kind %{destination} {kind} %{operand})")?,
                Op::PrepareTypeQualified { ty, operand } => write!(
                    f,
                    "(prepare-type-qualified (type {ty}) (operand {operand}))"
                )?,
                Op::TypeQualified {
                    destination,
                    qualifier,
                    operand,
                } => write!(f, "(type-qualified %{destination} {qualifier} %{operand})")?,
                Op::PrepareTypeNotSized { ty, operand } => write!(
                    f,
                    "(prepare-type-not-sized (type {ty}) (operand {operand}))"
                )?,
                Op::TypeNotSized {
                    destination,
                    operand,
                } => write!(f, "(type-not-sized %{destination} %{operand})")?,
                Op::FieldOperation(field_op) => {
                    let FieldOperationOp {
                        destination,
                        op,
                        operands,
                        ty,
                    } = &**field_op;
                    write!(f, "(field-operation %{destination} ({op}) (type {ty})")?;
                    for operand in operands {
                        write!(f, " %{operand}")?;
                    }
                    write!(f, ")")?;
                }
                Op::PrepareObjectAccess(access) => write!(f, "(prepare-object-access {access})")?,
                Op::ObjectAccess {
                    destination,
                    access,
                    packet,
                } => {
                    write!(f, "(object-access %{destination} {access} %{packet})")?;
                }
                Op::PrepareObject(object) => write!(f, "(prepare-object {object})")?,
                Op::CheckObjectEntry {
                    object,
                    index,
                    value,
                } => write!(f, "(check-object-entry {index} {value} {object})")?,
                Op::Object {
                    destination,
                    object,
                    fields,
                } => {
                    write!(f, "(object {destination} {object} (inputs")?;
                    for field in fields {
                        write!(f, " {field}")?;
                    }
                    write!(f, "))")?;
                }
                Op::Tuple {
                    destination,
                    fields,
                } => {
                    write!(f, "(tuple {destination} (inputs")?;
                    for field in fields {
                        write!(f, " {field}")?;
                    }
                    write!(f, "))")?;
                }
                Op::Array {
                    destination,
                    fields,
                    ty,
                } => {
                    write!(f, "(array {destination} {ty} (inputs")?;
                    for field in fields {
                        write!(f, " {field}")?;
                    }
                    write!(f, "))")?;
                }
                Op::MatchLeaf {
                    destination,
                    value,
                    pattern,
                } => {
                    write!(f, "(match-leaf {destination} {value} {pattern})")?;
                }
                Op::NonExhaustiveMatch => write!(f, "(non-exhaustive-match)")?,
                Op::InvalidControlFlow => write!(f, "(invalid-control-flow)")?,
                Op::CommitScope => write!(f, "(commit-scope)")?,
                Op::PrepareOptional {
                    destination,
                    ty,
                    input,
                } => {
                    write!(f, "(prepare-optional %{destination} {ty} (input")?;
                    if let Some((ty, at)) = input {
                        write!(f, " {ty} (source {} {})", at.start, at.end)?;
                    }
                    write!(f, "))")?;
                }
                Op::Optional {
                    destination,
                    ty,
                    value,
                    value_source,
                } => {
                    write!(f, "(optional {destination} {ty} (input")?;
                    if let Some(value) = value {
                        write!(f, " {value}")?;
                    }
                    write!(
                        f,
                        ") (value-source {} {}))",
                        value_source.start, value_source.end
                    )?;
                }
                Op::PrepareError {
                    destination,
                    conversion,
                } => write!(f, "(prepare-error %{destination} {conversion})")?,
                Op::ErrorConvert {
                    destination,
                    value,
                    conversion,
                } => write!(f, "(error-convert {destination} {value} {conversion})")?,

                Op::PrepareAggregate { destination, ty } => {
                    write!(f, "(prepare-aggregate %{destination} {ty})")?;
                }
                Op::Variant(op) => {
                    let VariantOp {
                        destination,
                        declaration,
                        index,
                        ty,
                        fields,
                    } = &**op;
                    write!(
                        f,
                        "(variant {destination} (declaration {declaration}) (index {index}) (type {ty}) (fields"
                    )?;
                    for field in fields {
                        write!(f, " {field}")?;
                    }
                    write!(f, "))")?;
                }

                Op::Record(op) => {
                    let RecordOp {
                        destination,
                        declaration,
                        ty,
                        fields,
                    } = &**op;
                    write!(f, "(record {destination} (declaration")?;
                    if let Some(declaration) = declaration {
                        write!(f, " {declaration}")?;
                    }
                    write!(f, ") (type {ty}) (fields")?;
                    for field in fields {
                        write!(f, " {field}")?;
                    }
                    write!(f, "))")?;
                }

                Op::WriteBits(op) => {
                    let WriteBitsOp {
                        local,
                        value,
                        fields,
                        storage_type,
                        output,
                        start,
                        end,
                    } = &**op;
                    write!(
                        f,
                        "(write-bits %{local} %{value} (storage-type {storage_type}) (output {output}) (range {start} {end}) (fields"
                    )?;
                    for (owner, index) in fields {
                        write!(f, " (field {owner} {index})")?;
                    }
                    write!(f, "))")?;
                }
                Op::CheckBinding(local) => write!(f, "(check-binding {local})")?,
                Op::WritePlace {
                    local,
                    value,
                    fields,
                } => {
                    write!(f, "(write-place {local} {value} (fields")?;
                    for (owner, index) in fields {
                        write!(f, " (field {owner} {index})")?;
                    }
                    write!(f, "))")?;
                }
                Op::Field(op) => {
                    let FieldOp {
                        destination,
                        base,
                        local,
                        nominal,
                        name,
                        index,
                        ty,
                        base_source,
                    } = &**op;
                    write!(f, "(field {destination} {base} (local {local}) (owner")?;
                    if let Some(owner) = nominal {
                        write!(f, " {owner}")?;
                    }
                    write!(f, ") (name")?;
                    if let Some(name) = name {
                        write!(f, " {:?}", name)?;
                    }
                    write!(
                        f,
                        ") (index {index}) (type {ty}) (base-source {} {}))",
                        base_source.start, base_source.end
                    )?;
                }

                Op::BeginCall(op) => {
                    let BeginCallOp {
                        call,
                        callee,
                        callee_source,
                        parameter_bindings,
                        prepare_defaults,
                        method,
                    } = &**op;
                    write!(
                        f,
                        "(begin-call {call} {callee} (callee-source {} {}) (prepare-defaults {prepare_defaults}) (parameters",
                        callee_source.start, callee_source.end
                    )?;
                    for binding in parameter_bindings {
                        write!(f, " {binding}")?;
                    }
                    write!(f, ")")?;
                    if let Some(method) = method {
                        write!(f, " (interface-method {method})")?;
                    }
                    write!(f, ")")?;
                }
                Op::CheckCallArgument {
                    call,
                    parameter,
                    is_default,
                    passing,
                    argument_source,
                } => write!(
                    f,
                    "(check-call-argument {call} {parameter} {is_default} {passing} (argument-source {} {}))",
                    argument_source.start, argument_source.end
                )?,
                Op::Reference(op) => {
                    let ReferenceOp {
                        destination,
                        base,
                        local,
                        fields,
                        rebind,
                    } = &**op;
                    write!(
                        f,
                        "(value-reference {destination} (base {base} (local {local})) (fields"
                    )?;
                    for (owner, index) in fields {
                        write!(f, " (field {owner} {index})")?;
                    }
                    write!(f, ") (rebind {rebind}))")?;
                }
                Op::DefaultArgument(op) => {
                    let DefaultArgumentOp {
                        call,
                        destination,
                        value,
                        imports,
                        dynamic,
                    } = &**op;
                    write!(
                        f,
                        "(default-argument {call} {destination} (dynamic {dynamic}) (imports"
                    )?;
                    for binding in imports {
                        write!(f, " {binding}")?;
                    }
                    write!(f, ") {value})")?;
                }
                Op::StoreCallArgument {
                    call,
                    parameter,
                    value,
                } => write!(f, "(store-call-argument {call} {parameter} {value})")?,
                Op::Invoke { call, destination } => write!(f, "(invoke {call} {destination})")?,
                Op::PrepareIntrinsic(op) => {
                    let PrepareIntrinsicOp {
                        tag,
                        binding,
                        inputs,
                        output,
                    } = &**op;
                    write!(f, "(prepare-intrinsic {tag} (binding")?;
                    if let Some(binding) = binding {
                        write!(f, " {binding}")?;
                    }
                    write!(f, ") (inputs")?;
                    for input in inputs {
                        write!(f, " {input}")?;
                    }
                    write!(f, ") (output {output}))")?;
                }
                Op::Intrinsic {
                    destination,
                    binding,
                    inputs,
                } => {
                    write!(f, "(intrinsic {destination} (binding")?;
                    if let Some(binding) = binding {
                        write!(f, " {binding}")?;
                    }
                    write!(f, ") (inputs")?;
                    for input in inputs {
                        write!(f, " {input}")?;
                    }
                    write!(f, "))")?;
                }
                Op::Constant {
                    destination,
                    constant,
                } => write!(f, "(constant {destination} (index {constant}))")?,
                Op::FunctionInstance {
                    destination,
                    instance,
                } => write!(f, "(form-function-instance {destination} {instance})")?,
                Op::TraitMethod {
                    destination,
                    method,
                } => write!(f, "(select-trait-method {destination} {method})")?,
                Op::EnterScope => write!(f, "(enter-scope)")?,
                Op::LeaveScope => write!(f, "(leave-scope)")?,
                Op::Unwind { scopes, calls } => {
                    write!(f, "(unwind (scopes {scopes}) (calls {calls}))")?
                }
                Op::BreakEnclosing(id) => write!(f, "(break-to-enclosing-loop {id})")?,
                Op::ContinueEnclosing(id) => write!(f, "(continue-enclosing-loop {id})")?,
                Op::PrepareScalar(scalar) => write!(f, "(prepare-scalar {scalar})")?,
                Op::CheckScalarOperand { scalar, value } => {
                    write!(f, "(check-scalar-operand {value} {scalar})")?
                }
                Op::Scalar {
                    destination,
                    scalar,
                    left,
                    right,
                } => {
                    write!(f, "(scalar {destination} {scalar} (inputs {left}")?;
                    if let Some(right) = right {
                        write!(f, " {right}")?;
                    }
                    write!(f, "))")?;
                }
                Op::Unit(dst) => write!(f, "(unit {dst})")?,
                Op::Read { destination, local } => write!(f, "(read {destination} {local})")?,
                Op::Store {
                    local,
                    value,
                    initialize,
                } => write!(f, "(store {local} {value} {initialize})")?,
                Op::Not {
                    destination,
                    value,
                    ty,
                } => write!(f, "(not {destination} {value} {ty})")?,
                Op::Jump(target) => write!(f, "(jump {target})")?,
                Op::Branch {
                    condition,
                    when,
                    target,
                } => write!(f, "(branch {condition} {when} {target})")?,
                Op::LogicalLeft {
                    destination,
                    is_and,
                    left,
                    done_target,
                } => write!(
                    f,
                    "(logical-left %{destination} (and {is_and}) %{left} (done {done_target}))"
                )?,
                Op::LogicalFinish(op) => {
                    let LogicalFinishOp {
                        destination,
                        is_and,
                        left,
                        right,
                        inputs,
                        output,
                    } = &**op;
                    write!(
                        f,
                        "(logical-finish %{destination} (and {is_and}) %{left} %{right} (left {}) (right {}) (output {output}))",
                        inputs[0], inputs[1]
                    )?
                }
                Op::Finish { value, explicit } => write!(f, "(finish {value} {explicit})")?,
            }
            write!(f, ")")?;
        }
        write!(f, "))")
    }
}

enum Work<'a> {
    Expression(&'a Expr, Register),
    DirectCallee(&'a Expr, Register),
    Emit(SourceRange, Op),
    Label(usize),
    EndLoop(LocalId),
    BeginScope(SourceRange),
    EndScope(SourceRange),
}

/// Compilation state for one immutable code world. Retains bounded constant
/// identities and lexical code. Invocation values belong to each activation.
#[derive(Default)]
pub struct CompilationSession {
    constants: constants::Pool,
    preparations: preparation::Cache,
    concrete_instances: bool,
}

impl CompilationSession {
    pub fn for_concrete_graph() -> Self {
        Self {
            concrete_instances: true,
            ..Self::default()
        }
    }

    pub fn compile(&mut self, body: &Expr, fuel: &mut usize) -> Result<Program, Error> {
        compile_root(Root::Expression(body), fuel, self).map(|(program, _)| program)
    }

    /// A checked input expression executes in its source activation's lexical context.
    pub fn compile_lexical_expression(
        &mut self,
        body: &Expr,
        fuel: &mut usize,
    ) -> Result<Program, Error> {
        compile_root(Root::LexicalExpression(body), fuel, self).map(|(program, _)| program)
    }

    pub fn compile_staged_input(
        &mut self,
        input: &nir::program::NormalFormArgument,
        fuel: &mut usize,
    ) -> Result<(Program, normal_types::Shape), Error> {
        let (program, shape) = compile_root(Root::Staged(input), fuel, self)?;
        let shape = shape.ok_or(Error::InvalidControl(input.source()))?;
        Ok((program, shape))
    }

    pub fn compile_contextual_input(
        &mut self,
        input: &nir::program::NormalFormArgument,
        expected: &Term,
        fuel: &mut usize,
    ) -> Result<Program, Error> {
        compile_root(Root::Contextual(input, expected), fuel, self).map(|(program, _)| program)
    }
}

/// Compile structured control using a heap worklist, not host recursion. Fuel
/// bounds traversal and register/code allocation, including unreachable code.
pub fn compile(body: &Expr, fuel: &mut usize) -> Result<Program, Error> {
    CompilationSession::default().compile(body, fuel)
}

/// Compile operands while retaining contextual literal/container placeholders.
/// The returned shape uses stable register keys, never borrowed NIR addresses.
pub fn compile_staged_input(
    input: &nir::program::NormalFormArgument,
    fuel: &mut usize,
) -> Result<(Program, normal_types::Shape), Error> {
    CompilationSession::default().compile_staged_input(input, fuel)
}

/// Compile an input with a known domain, prechecking its entire contextual
/// shape before any operand executes. This constructs a value, not an NF head.
pub fn compile_contextual_input(
    input: &nir::program::NormalFormArgument,
    expected: &Term,
    fuel: &mut usize,
) -> Result<Program, Error> {
    CompilationSession::default().compile_contextual_input(input, expected, fuel)
}

enum Root<'a> {
    Expression(&'a Expr),
    LexicalExpression(&'a Expr),
    Staged(&'a nir::program::NormalFormArgument),
    Contextual(&'a nir::program::NormalFormArgument, &'a Term),
}

fn compile_root<'a>(
    root: Root<'a>,
    fuel: &mut usize,
    session: &mut CompilationSession,
) -> Result<(Program, Option<normal_types::Shape>), Error> {
    let lexical_input = !matches!(root, Root::Expression(_));
    let source = match root {
        Root::Expression(body) | Root::LexicalExpression(body) => body.source,
        Root::Staged(input) | Root::Contextual(input, _) => input.source(),
    };
    let initial_fuel = *fuel;
    let mut instructions = Vec::new();
    let mut constant_table = constants::Table::default();
    let mut locals = BTreeMap::new();
    let mut registers = 1;
    let mut labels = Vec::new();
    let mut loops = BTreeMap::new();
    let mut loop_regions = BTreeMap::new();
    let mut last_suspension = None;
    let mut scope_depth = 0;
    let mut call_depth = 0usize;
    let (mut work, shape) = match root {
        Root::Expression(body) | Root::LexicalExpression(body) => (
            vec![
                Work::Emit(
                    source,
                    Op::Finish {
                        value: 0,
                        explicit: false,
                    },
                ),
                Work::Expression(body, 0),
            ],
            None,
        ),
        Root::Contextual(input, expected) => {
            let mut fresh = || {
                let slot = registers;
                registers += 1;
                slot
            };
            let (shape, code) = normal_types::compile_input(
                input,
                &mut fresh,
                fuel,
                &mut labels,
                &mut locals,
                false,
            )?;
            let mut work = vec![
                Work::Emit(
                    source,
                    Op::Finish {
                        value: 0,
                        explicit: false,
                    },
                ),
                Work::Emit(
                    source,
                    Op::NormalResult {
                        destination: 0,
                        value: shape.slot,
                        diverges: shape.diverges,
                    },
                ),
            ];
            work.extend(code.into_iter().rev());
            work.push(Work::Emit(
                source,
                Op::BeginContextualInput {
                    expected: Arc::new(copy_term(expected, fuel, source)?),
                    input: Arc::new(shape),
                },
            ));
            (work, None)
        }
        Root::Staged(input) => {
            let mut fresh = || {
                let slot = registers;
                registers += 1;
                slot
            };
            let (shape, code) = normal_types::compile_input(
                input,
                &mut fresh,
                fuel,
                &mut labels,
                &mut locals,
                true,
            )?;
            let mut work = vec![Work::Emit(
                source,
                Op::Stage(Box::new(staged_inputs::Instruction::Finish {
                    value: shape.slot,
                    diverges: shape.diverges,
                })),
            )];
            work.extend(code.into_iter().rev());
            (work, Some(shape))
        }
    };
    while let Some(task) = work.pop() {
        let direct_callee = matches!(&task, Work::DirectCallee(..));
        *fuel = fuel.checked_sub(1).ok_or(Error::Budget(source))?;
        match task {
            Work::Emit(source, op) => {
                // Operand programs can contain lexical loops. A transfer out
                // of one of those loops must restore exactly its enclosing calls.
                match op {
                    Op::BeginCall(_) => call_depth += 1,
                    Op::Invoke { .. } => {
                        call_depth = call_depth
                            .checked_sub(1)
                            .ok_or(Error::InvalidControl(source))?
                    }
                    _ => {}
                }
                if matches!(op, Op::TypeInputPlan(_)) {
                    last_suspension = Some(instructions.len());
                }
                instructions.push(Instruction { source, op });
            }
            Work::Label(label) => labels[label] = Some(instructions.len()),
            Work::EndLoop(id) => {
                let (start, end, scope_depth, call_depth): (usize, usize, usize, usize) =
                    loops.remove(&id).ok_or(Error::InvalidControl(source))?;
                let start = labels[start].ok_or(Error::InvalidControl(source))?;
                if last_suspension.is_some_and(|pc| pc >= start) {
                    *fuel = fuel.checked_sub(1).ok_or(Error::Budget(source))?;
                    let end = labels[end].ok_or(Error::InvalidControl(source))?;
                    loop_regions.insert(
                        (id, start),
                        LoopRegion {
                            start,
                            end,
                            scope_depth,
                            call_depth,
                        },
                    );
                }
            }
            Work::BeginScope(source) => {
                scope_depth += 1;
                instructions.push(Instruction {
                    source,
                    op: Op::EnterScope,
                });
            }
            Work::EndScope(source) => {
                scope_depth -= 1;
                instructions.push(Instruction {
                    source,
                    op: Op::LeaveScope,
                });
            }
            Work::Expression(expr, dst) | Work::DirectCallee(expr, dst) => {
                let source = expr.source;
                let mut fresh = || {
                    let slot = registers;
                    registers += 1;
                    slot
                };
                let emit = |work: &mut Vec<_>, op| work.push(Work::Emit(source, op));
                match &expr.kind {
                    K::ComptimeIntegerConvert(_)
                    | K::ComptimeFloatConvert(_)
                    | K::IntegerRepresentation(_)
                    | K::TryIntegerConvert(_)
                    | K::PrimitiveConvert(_)
                    | K::IntegerBinary { .. }
                    | K::IntegerNegate(_)
                    | K::FloatNegate(_)
                    | K::FloatBinary { .. }
                    | K::ScalarEqual(..)
                    | K::ScalarLess(..)
                    | K::ScalarLessEqual(..)
                    | K::ScalarGreater(..)
                    | K::ScalarGreaterEqual(..) => {
                        let (scalar, left, right) =
                            Scalar::expression(expr).ok_or(Error::Unsupported(source))?;
                        let scalar = Arc::new(OwnedScalar::copy(scalar, fuel, source)?);
                        let a = fresh();
                        let b = right.map(|_| fresh());
                        emit(
                            &mut work,
                            Op::Scalar {
                                destination: dst,
                                scalar: scalar.clone(),
                                left: a,
                                right: b,
                            },
                        );
                        if let Some((right, b)) = right.zip(b) {
                            emit(
                                &mut work,
                                Op::CheckScalarOperand {
                                    scalar: scalar.clone(),
                                    value: b,
                                },
                            );
                            work.push(Work::Expression(right, b));
                        }
                        emit(
                            &mut work,
                            Op::CheckScalarOperand {
                                scalar: scalar.clone(),
                                value: a,
                            },
                        );
                        work.push(Work::Expression(left, a));
                        emit(&mut work, Op::PrepareScalar(scalar));
                    }
                    K::ComptimeFunctionInstance {
                        declaration,
                        inputs,
                    } => {
                        *fuel = fuel
                            .checked_sub(inputs.statements.len())
                            .and_then(|remaining| remaining.checked_sub(inputs.arguments.len()))
                            .ok_or(Error::Budget(source))?;
                        let link = if session.concrete_instances {
                            Some(
                                inputs
                                    .copy_observed_arguments(fuel)
                                    .map_err(|e| copy_error(e, source))?
                                    .ok_or(Error::InvalidControl(source))?
                                    .into(),
                            )
                        } else {
                            None
                        };
                        let constructor = Arc::new(instances::Constructor {
                            link,
                            declaration: *declaration,
                            arity: inputs.arguments.len(),
                            output: copy_term(&expr.ty, fuel, source)?,
                        });
                        emit(
                            &mut work,
                            Op::FinishInstance {
                                destination: dst,
                                direct: direct_callee,
                            },
                        );
                        // Execute all producers and close their lexical scope before
                        // freezing any returned value. Each admission can yield at
                        // its own source position without replaying a producer.
                        for operand in inputs.arguments.iter().rev() {
                            work.push(Work::Emit(
                                operand.source,
                                Op::FreezeInstanceArgument {
                                    domain: Box::new(copy_term(&operand.ty, fuel, operand.source)?),
                                },
                            ));
                        }
                        work.push(Work::EndScope(source));
                        let scratch = fresh();
                        for operand in inputs.arguments.iter().rev() {
                            work.push(Work::Emit(
                                operand.source,
                                Op::RetainInstanceArgument { value: scratch },
                            ));
                            work.push(Work::Expression(operand, scratch));
                        }
                        for statement in inputs.statements.iter().rev() {
                            work.push(Work::Expression(statement, scratch));
                        }
                        emit(&mut work, Op::BeginInstance { constructor });
                        work.push(Work::BeginScope(source));
                    }
                    K::BuildMetadata {
                        owner,
                        selector,
                        entries,
                    } => {
                        *fuel = fuel
                            .checked_sub(entries.len().saturating_add(1))
                            .ok_or(Error::Budget(source))?;
                        let mut copied = Vec::with_capacity(entries.len());
                        for (alias, provider, value) in entries {
                            *fuel = fuel.checked_sub(alias.len()).ok_or(Error::Budget(source))?;
                            let value = value
                                .as_ref()
                                .map(|value| copy_term(value, fuel, source))
                                .transpose()?;
                            copied.push((alias.clone(), *provider, value));
                        }
                        let snapshot = Arc::new(metadata::Snapshot {
                            owner: *owner,
                            output: copy_term(&expr.ty, fuel, source)?,
                            entries: copied,
                        });
                        let value = fresh();
                        emit(
                            &mut work,
                            Op::ReadBuildMetadata {
                                destination: dst,
                                selector: value,
                                snapshot,
                            },
                        );
                        work.push(Work::Expression(selector, value));
                        emit(&mut work, Op::CheckBuildMetadata);
                    }
                    K::NewtypeConvert(operand) => {
                        let identity = fresh();
                        let value = fresh();
                        emit(
                            &mut work,
                            Op::FinishNewtypeConversion {
                                identity,
                                destination: dst,
                                value,
                            },
                        );
                        work.push(Work::Expression(operand, value));
                        emit(
                            &mut work,
                            Op::PrepareNewtypeConversion {
                                identity,
                                input: Arc::new(copy_term(&operand.ty, fuel, source)?),
                                output: Arc::new(copy_term(&expr.ty, fuel, source)?),
                            },
                        );
                    }
                    K::BuildStruct(request) | K::BuildEnum(request) | K::BuildNewtype(request) => {
                        let build = Arc::new(definitions::Build {
                            kind: if matches!(expr.kind, K::BuildStruct(_)) {
                                definitions::Kind::Struct
                            } else if matches!(expr.kind, K::BuildNewtype(_)) {
                                definitions::Kind::Newtype
                            } else {
                                definitions::Kind::Enum
                            },
                            output: copy_term(&expr.ty, fuel, source)?,
                        });
                        let value = fresh();
                        emit(
                            &mut work,
                            Op::BuildDefinition {
                                destination: dst,
                                value,
                                build: build.clone(),
                            },
                        );
                        work.push(Work::Expression(request, value));
                        emit(&mut work, Op::CheckDefinitionBuild(build));
                    }
                    K::PublishLocalDef { template, captures } => {
                        *fuel = fuel
                            .checked_sub(captures.len())
                            .ok_or(Error::Budget(source))?;
                        let capture_regs: Vec<(LocalId, Register)> = captures
                            .iter()
                            .map(|(local, _)| (*local, fresh()))
                            .collect();
                        let local_def = Arc::new(definitions::LocalDef {
                            template: *template,
                            captures: capture_regs.clone(),
                            output: copy_term(&expr.ty, fuel, source)?,
                        });
                        emit(
                            &mut work,
                            Op::PublishLocalDef {
                                destination: dst,
                                local_def: local_def.clone(),
                            },
                        );
                        for ((_, capture_expr), (_, reg)) in
                            captures.iter().zip(capture_regs.iter()).rev()
                        {
                            work.push(Work::Expression(capture_expr, *reg));
                        }
                        emit(&mut work, Op::CheckPublishLocalDef(local_def));
                    }
                    K::EnumName(_)
                    | K::SymbolName(_)
                    | K::TextQuery { .. }
                    | K::NewtypeRepresentation(_)
                    | K::DefinitionAttributes(_)
                    | K::StructFieldTypes(_)
                    | K::StructFieldNames(_)
                    | K::RecordFieldTypes(_)
                    | K::RecordFieldNames(_)
                    | K::ReflectCallable(_)
                    | K::TypeId(_)
                    | K::TypeName(_)
                    | K::TupleLen(_)
                    | K::TupleElem(_)
                    | K::BoundedStackBytes(_)
                    | K::CompileError(_)
                    | K::EmitDiagnostic(_)
                    | K::EnumStructure { .. }
                    | K::TypeLayout { .. }
                    | K::ImplicitQuery { .. }
                    | K::StructFieldSpans(_)
                    | K::StructFieldAttributes(_)
                    | K::RecordFieldSpans(_)
                    | K::DeclarationSpan(_)
                    | K::EnumVariantSpans(_)
                    | K::EnumVariantAttributes(_)
                    | K::EnumVariantFieldSpans(_)
                    | K::ComptimeEnumVariantIndex(_)
                    | K::ComptimeEnumVariantFieldValues(_) => {
                        use observations::{Kind as O, Observation};
                        let (kind, operand) = match &expr.kind {
                            K::NewtypeRepresentation(operand) => {
                                (O::NewtypeRepresentation, operand.as_ref())
                            }
                            K::DefinitionAttributes(operand) => {
                                (O::DefinitionAttributes, operand.as_ref())
                            }
                            K::StructFieldTypes(operand) => {
                                (O::StructFields { names: false }, operand.as_ref())
                            }
                            K::StructFieldNames(operand) => {
                                (O::StructFields { names: true }, operand.as_ref())
                            }
                            K::RecordFieldTypes(operand) => {
                                (O::RecordFields { names: false }, operand.as_ref())
                            }
                            K::RecordFieldNames(operand) => {
                                (O::RecordFields { names: true }, operand.as_ref())
                            }
                            K::ReflectCallable(operand) => {
                                (O::CallableReflection, operand.as_ref())
                            }
                            K::TypeId(operand) => (O::TypeId, operand.as_ref()),
                            K::TypeName(operand) => (O::TypeName, operand.as_ref()),
                            K::EnumStructure { subject, query } => {
                                (O::EnumStructure(*query), subject.as_ref())
                            }
                            K::EnumName(operand) => (O::EnumName, operand.as_ref()),
                            K::SymbolName(operand) => (O::SymbolName, operand.as_ref()),
                            K::TextQuery { subject, query } => (O::Text(*query), subject.as_ref()),
                            K::TypeLayout { query, operand } => {
                                (O::TypeLayout(*query), operand.as_ref())
                            }
                            K::ImplicitQuery { kind, operand } => {
                                (O::ImplicitQuery(*kind), operand.as_ref())
                            }
                            K::StructFieldSpans(operand) => (O::StructFieldSpans, operand.as_ref()),
                            K::StructFieldAttributes(operand) => {
                                (O::StructFieldAttributes, operand.as_ref())
                            }
                            K::RecordFieldSpans(operand) => (O::RecordFieldSpans, operand.as_ref()),
                            K::DeclarationSpan(operand) => (O::DeclarationSpan, operand.as_ref()),
                            K::EnumVariantSpans(operand) => (O::EnumVariantSpans, operand.as_ref()),
                            K::EnumVariantAttributes(operand) => {
                                (O::EnumVariantAttributes, operand.as_ref())
                            }
                            K::EnumVariantFieldSpans(operand) => {
                                (O::EnumVariantFieldSpans, operand.as_ref())
                            }
                            K::ComptimeEnumVariantIndex(operand) => {
                                (O::ComptimeEnumVariantIndex, operand.as_ref())
                            }
                            K::ComptimeEnumVariantFieldValues(operand) => {
                                (O::ComptimeEnumVariantFieldValues, operand.as_ref())
                            }
                            K::TupleLen(operand) => (O::TupleLen, operand.as_ref()),
                            K::TupleElem(operand) => (O::TupleElem, operand.as_ref()),
                            K::BoundedStackBytes(operand) => {
                                (O::BoundedStackBytes, operand.as_ref())
                            }
                            K::CompileError(operand) => (O::CompileError, operand.as_ref()),
                            K::EmitDiagnostic(operand) => (O::EmitDiagnostic, operand.as_ref()),
                            _ => unreachable!(),
                        };
                        let observation = Arc::new(Observation {
                            kind,
                            input: copy_term(&operand.ty, fuel, source)?,
                            output: copy_term(&expr.ty, fuel, source)?,
                            operand_source: operand.source,
                        });
                        let value = fresh();
                        emit(
                            &mut work,
                            Op::Observe {
                                destination: dst,
                                value,
                                observation: observation.clone(),
                            },
                        );
                        work.push(Work::Expression(operand, value));
                        emit(&mut work, Op::CheckObservation(observation));
                    }
                    K::BitSlice { .. }
                    | K::BitIndex(..)
                    | K::BitWindow { .. }
                    | K::BitConcat(..)
                    | K::BitEqual(..)
                    | K::BitConvert(..)
                    | K::TakeBits(..) => {
                        use bits::Operation as B;
                        let (operation, values): (_, Vec<&Expr>) = match &expr.kind {
                            K::BitSlice { value, start, end } => (
                                B::Slice {
                                    start: *start,
                                    end: *end,
                                },
                                vec![value],
                            ),
                            K::BitIndex(value, index) => (B::Index, vec![value, index]),
                            K::BitWindow { value, start, end } => {
                                (B::Window, vec![value, start, end])
                            }
                            K::BitConcat(left, right) => (B::Concat, vec![left, right]),
                            K::BitEqual(left, right) => (B::Equal, vec![left, right]),
                            K::BitConvert(value) => (B::Convert, vec![value]),
                            K::TakeBits(value) => (B::Take, vec![value]),
                            _ => unreachable!(),
                        };
                        for ty in values
                            .iter()
                            .map(|value| &value.ty)
                            .chain(std::iter::once(&expr.ty))
                        {
                            nir::type_computations::charge_term(ty, fuel)
                                .map_err(|_| Error::Budget(source))?;
                        }
                        let slots: Vec<_> = values.iter().map(|_| fresh()).collect();
                        emit(
                            &mut work,
                            Op::Bits(Box::new(BitsOp {
                                destination: dst,
                                operation,
                                inputs: slots
                                    .iter()
                                    .zip(&values)
                                    .map(|(slot, value)| (*slot, value.ty.clone()))
                                    .collect(),
                                output: expr.ty.clone(),
                            })),
                        );
                        for (index, (value, slot)) in values.iter().zip(slots).enumerate().rev() {
                            emit(
                                &mut work,
                                Op::BitOperand {
                                    value: slot,
                                    requires_bits: operation.requires_bits(index),
                                },
                            );
                            work.push(Work::Expression(value, slot));
                        }
                    }
                    K::Closure {
                        parameters,
                        captures,
                        body,
                    } => {
                        nir::copy_budget::charge_substitution(expr, &[], &[], fuel)
                            .map_err(|error| copy_error(error, source))?;
                        let closure = fresh();
                        emit(
                            &mut work,
                            Op::Closure {
                                closure,
                                destination: dst,
                            },
                        );
                        for (index, capture) in captures.iter().enumerate().rev() {
                            let value = fresh();
                            emit(
                                &mut work,
                                Op::Capture {
                                    closure,
                                    index,
                                    value,
                                },
                            );
                            if let Some(expression) = &capture.value {
                                work.push(Work::Expression(expression, value));
                            } else {
                                let local =
                                    *locals.entry(capture.binding).or_insert_with(&mut fresh);
                                emit(
                                    &mut work,
                                    Op::Read {
                                        destination: value,
                                        local,
                                    },
                                );
                            }
                        }
                        emit(
                            &mut work,
                            Op::BeginClosure {
                                closure,
                                constructor: Arc::new(closures::Constructor {
                                    ty: expr.ty.clone(),
                                    parameters: parameters.clone(),
                                    captures: captures
                                        .iter()
                                        .map(|capture| (capture.binding, capture.ty.clone()))
                                        .collect(),
                                    body: body.clone(),
                                }),
                            },
                        );
                    }
                    K::Call {
                        callee,
                        arguments,
                        parameter_bindings,
                        env_arguments,
                    } => {
                        if callee.ty.is_normal_form_callable() || !env_arguments.is_empty() {
                            return Err(Error::InvalidPreparation(source));
                        }
                        *fuel = fuel
                            .checked_sub(arguments.len() + parameter_bindings.len())
                            .ok_or(Error::Budget(source))?;
                        let call = fresh();
                        let target = fresh();
                        emit(
                            &mut work,
                            Op::Invoke {
                                call,
                                destination: dst,
                            },
                        );
                        for argument in arguments.iter().rev() {
                            let value = fresh();
                            work.push(Work::Emit(
                                source,
                                Op::StoreCallArgument {
                                    call,
                                    parameter: argument.parameter,
                                    value,
                                },
                            ));
                            if argument.is_default {
                                nir::copy_budget::charge_substitution(
                                    &argument.value,
                                    &[],
                                    &[],
                                    fuel,
                                )
                                .map_err(|error| copy_error(error, argument.value.source))?;
                                emit(
                                    &mut work,
                                    Op::DefaultArgument(Box::new(DefaultArgumentOp {
                                        call,
                                        destination: value,
                                        imports: default_imports(
                                            &argument.value,
                                            parameter_bindings,
                                            fuel,
                                        )?,
                                        value: Arc::new(argument.value.clone()),
                                        dynamic: !matches!(
                                            callee.kind,
                                            K::Function(_)
                                                | K::FunctionInstance { .. }
                                                | K::TraitMethod { .. }
                                        ),
                                    })),
                                );
                            } else if argument.passing != ArgumentPassing::Value {
                                let mut base = &argument.value;
                                let mut fields = Vec::new();
                                loop {
                                    let (next, field) = match &base.kind {
                                        K::Field {
                                            value,
                                            declaration,
                                            index,
                                        } => (
                                            value.as_ref(),
                                            (FieldOwner::Nominal(*declaration), *index),
                                        ),
                                        K::AnonymousField { value, index, .. } => {
                                            (value.as_ref(), (FieldOwner::Anonymous, *index))
                                        }
                                        _ => break,
                                    };
                                    *fuel =
                                        fuel.checked_sub(1).ok_or(Error::Budget(base.source))?;
                                    fields.push(field);
                                    base = next;
                                }
                                fields.reverse();
                                let (base_slot, local) = match base.kind {
                                    K::Local(binding) => {
                                        (*locals.entry(binding).or_insert_with(&mut fresh), true)
                                    }
                                    _ => (fresh(), false),
                                };
                                work.push(Work::Emit(
                                    argument.value.source,
                                    Op::Reference(Box::new(ReferenceOp {
                                        destination: value,
                                        base: base_slot,
                                        local,
                                        fields,
                                        rebind: argument.passing
                                            == ArgumentPassing::ComptimeReference,
                                    })),
                                ));
                                if !local {
                                    work.push(Work::Expression(base, base_slot));
                                }
                            } else {
                                work.push(Work::Expression(&argument.value, value));
                            }
                            emit(
                                &mut work,
                                Op::CheckCallArgument {
                                    call,
                                    parameter: argument.parameter,
                                    is_default: argument.is_default,
                                    passing: argument.passing,
                                    argument_source: argument.value.source,
                                },
                            );
                        }
                        emit(
                            &mut work,
                            Op::BeginCall(Box::new(BeginCallOp {
                                call,
                                callee: target,
                                callee_source: callee.source,
                                parameter_bindings: parameter_bindings.clone(),
                                prepare_defaults: arguments.iter().any(|a| a.is_default),
                                method: if matches!(callee.kind, K::TraitMethod { .. }) {
                                    Some(Arc::new(methods::Method::copy(callee, fuel)?))
                                } else {
                                    None
                                },
                            })),
                        );
                        if !matches!(callee.kind, K::TraitMethod { .. }) {
                            work.push(Work::DirectCallee(callee, target));
                        }
                    }
                    K::Field { value, .. } | K::AnonymousField { value, .. } => {
                        let (nominal, name, index) = match &expr.kind {
                            K::Field {
                                declaration, index, ..
                            } => (Some(*declaration), None, *index),
                            K::AnonymousField { name, index, .. } => {
                                *fuel =
                                    fuel.checked_sub(name.len()).ok_or(Error::Budget(source))?;
                                (None, Some(name.clone()), *index)
                            }
                            _ => unreachable!(),
                        };
                        let (base, local) = match value.kind {
                            K::Local(binding) => {
                                (*locals.entry(binding).or_insert_with(&mut fresh), true)
                            }
                            _ => (fresh(), false),
                        };
                        emit(
                            &mut work,
                            Op::Field(Box::new(FieldOp {
                                destination: dst,
                                base,
                                local,
                                nominal,
                                name,
                                index,
                                ty: copy_term(&expr.ty, fuel, source)?,
                                base_source: value.source,
                            })),
                        );
                        if !local {
                            work.push(Work::Expression(value, base));
                        }
                    }
                    K::Record { fields, .. } | K::AnonymousRecord { fields } => {
                        *fuel = fuel
                            .checked_sub(fields.len())
                            .ok_or(Error::Budget(source))?;
                        let slots: Vec<_> = fields.iter().map(|_| fresh()).collect();
                        let declaration = match expr.kind {
                            K::Record { declaration, .. } => Some(declaration),
                            _ => None,
                        };
                        emit(
                            &mut work,
                            Op::Record(Box::new(RecordOp {
                                destination: dst,
                                declaration,
                                ty: copy_term(&expr.ty, fuel, source)?,
                                fields: slots.clone(),
                            })),
                        );
                        for (field, slot) in fields.iter().zip(slots).rev() {
                            work.push(Work::Expression(field, slot));
                        }
                        emit(
                            &mut work,
                            Op::PrepareAggregate {
                                destination: dst,
                                ty: Box::new(copy_term(&expr.ty, fuel, source)?),
                            },
                        );
                    }
                    K::Variant {
                        declaration,
                        index,
                        fields,
                    } => {
                        *fuel = fuel
                            .checked_sub(fields.len())
                            .ok_or(Error::Budget(source))?;
                        let slots: Vec<_> = fields.iter().map(|_| fresh()).collect();
                        emit(
                            &mut work,
                            Op::Variant(Box::new(VariantOp {
                                destination: dst,
                                declaration: *declaration,
                                index: *index,
                                ty: copy_term(&expr.ty, fuel, source)?,
                                fields: slots.clone(),
                            })),
                        );
                        for (field, slot) in fields.iter().zip(slots).rev() {
                            work.push(Work::Expression(field, slot));
                        }
                        emit(
                            &mut work,
                            Op::PrepareAggregate {
                                destination: dst,
                                ty: Box::new(copy_term(&expr.ty, fuel, source)?),
                            },
                        );
                    }
                    K::AssociatedValue {
                        interface,
                        subject,
                        member,
                    } => {
                        *fuel = fuel
                            .checked_sub(interface.arguments.len().saturating_add(1))
                            .ok_or(Error::Budget(source))?;
                        let mut arguments = Vec::with_capacity(interface.arguments.len());
                        for argument in &interface.arguments {
                            arguments.push(copy_term(argument, fuel, source)?);
                        }
                        let access = Arc::new(associated::Access {
                            interface: nir::program::InterfaceInstance {
                                declaration: interface.declaration,
                                arguments,
                            },
                            subject: copy_term(subject, fuel, source)?,
                            member: *member,
                            ty: copy_term(&expr.ty, fuel, source)?,
                        });
                        emit(
                            &mut work,
                            Op::AssociatedValue {
                                destination: dst,
                                access,
                            },
                        );
                    }
                    K::Snapshot(value) => {
                        work.push(Work::Expression(value, dst));
                        emit(
                            &mut work,
                            Op::PrepareSnapshot {
                                input: Box::new(copy_term(&value.ty, fuel, source)?),
                                output: Box::new(copy_term(&expr.ty, fuel, source)?),
                            },
                        );
                    }
                    K::Tuple(fields) => {
                        *fuel = fuel
                            .checked_sub(fields.len())
                            .ok_or(Error::Budget(source))?;
                        let slots: Vec<_> = fields.iter().map(|_| fresh()).collect();
                        emit(
                            &mut work,
                            Op::Tuple {
                                destination: dst,
                                fields: slots.clone(),
                            },
                        );
                        for (field, slot) in fields.iter().zip(slots).rev() {
                            work.push(Work::Expression(field, slot));
                        }
                    }
                    K::Array(fields) => {
                        *fuel = fuel
                            .checked_sub(fields.len())
                            .ok_or(Error::Budget(source))?;
                        let slots: Vec<_> = fields.iter().map(|_| fresh()).collect();
                        let ty = Arc::new(copy_term(&expr.ty, fuel, source)?);
                        emit(
                            &mut work,
                            Op::Array {
                                destination: dst,
                                fields: slots.clone(),
                                ty,
                            },
                        );
                        for (field, slot) in fields.iter().zip(slots).rev() {
                            work.push(Work::Expression(field, slot));
                        }
                    }
                    K::NormalFormType { .. }
                    | K::ApplyNormalForm { .. }
                    | K::PlannedFunctionInstance { .. }
                    | K::NominalType { .. }
                    | K::CheckTypeAlias { .. }
                    | K::WithTypeInputs { .. } => {
                        let (plan, imports) = DeclarationInputPlan::compile(expr, fuel)?;
                        *fuel = fuel
                            .checked_sub(imports.len())
                            .ok_or(Error::Budget(source))?;
                        let environment = imports
                            .into_iter()
                            .map(|binding| {
                                let slot = *locals.entry(binding).or_insert_with(&mut fresh);
                                (binding, slot)
                            })
                            .collect();
                        let selection = match &expr.kind {
                            K::ApplyNormalForm { callee, .. } => Some((callee.as_ref(), fresh())),
                            _ => None,
                        };
                        emit(
                            &mut work,
                            Op::TypeInputPlan(Box::new(TypeInputPlanOp {
                                selected: selection.map(|(_, register)| register),
                                destination: dst,
                                plan: Arc::new(plan),
                                collisions: Vec::new(),
                                environment,
                            })),
                        );
                        if let Some((callee, register)) = selection {
                            work.push(Work::Expression(callee, register));
                        }
                    }
                    K::BitVecType(width) => {
                        let value = fresh();
                        emit(
                            &mut work,
                            Op::BitVecType {
                                destination: dst,
                                width: value,
                            },
                        );
                        work.push(Work::Expression(width, value));
                        emit(
                            &mut work,
                            Op::PrepareBitVecType {
                                input: Box::new(copy_term(&width.ty, fuel, source)?),
                                output: Box::new(copy_term(&expr.ty, fuel, source)?),
                            },
                        );
                    }
                    K::FunctionType { .. }
                    | K::FunctionResultType { .. }
                    | K::OptionalType(_)
                    | K::PointerType(_)
                    | K::TraitObjectType { .. }
                    | K::ClosureType { .. } => {
                        use type_constructors::{Constructor, Kind};
                        let count = match &expr.kind {
                            K::FunctionType {
                                comptime_parameters,
                                parameters,
                                ..
                            } => comptime_parameters.len().saturating_add(parameters.len()),
                            K::ClosureType { environment, .. } => {
                                environment.len().saturating_add(1)
                            }
                            K::TraitObjectType { arguments, .. } => {
                                arguments.len().saturating_add(1)
                            }
                            _ => 2,
                        };
                        *fuel = fuel.checked_sub(count).ok_or(Error::Budget(source))?;
                        let (kind, fields): (_, Vec<&Expr>) = match &expr.kind {
                            K::FunctionType {
                                comptime,
                                comptime_parameters,
                                parameters,
                            } => (
                                Kind::Function {
                                    comptime: *comptime,
                                    parameters: comptime_parameters.clone(),
                                },
                                parameters.iter().collect(),
                            ),
                            K::FunctionResultType { signature, result } => {
                                (Kind::Result, vec![signature, result])
                            }
                            K::OptionalType(inner) => (Kind::Optional, vec![inner]),
                            K::PointerType(inner) => (Kind::Pointer, vec![inner]),
                            K::TraitObjectType {
                                interface,
                                arguments,
                            } => (Kind::TraitObject(*interface), arguments.iter().collect()),
                            K::ClosureType {
                                environment,
                                signature,
                            } => (
                                Kind::Closure,
                                environment
                                    .iter()
                                    .chain(std::iter::once(signature.as_ref()))
                                    .collect(),
                            ),
                            _ => unreachable!(),
                        };
                        let constructor = Arc::new(Constructor {
                            kind,
                            ty: copy_term(&expr.ty, fuel, source)?,
                            inputs: fields
                                .iter()
                                .map(|field| copy_term(&field.ty, fuel, field.source))
                                .collect::<Result<_, _>>()?,
                        });
                        let inputs: Vec<_> = fields.iter().map(|_| fresh()).collect();
                        emit(
                            &mut work,
                            Op::TypeConstructor {
                                destination: dst,
                                constructor: constructor.clone(),
                                inputs: inputs.clone(),
                            },
                        );
                        for (index, (field, value)) in fields.iter().zip(inputs).enumerate().rev() {
                            work.push(Work::Emit(
                                field.source,
                                Op::CheckTypeConstructorInput {
                                    constructor: constructor.clone(),
                                    index,
                                    value,
                                },
                            ));
                            work.push(Work::Expression(field, value));
                        }
                        emit(&mut work, Op::PrepareTypeConstructor(constructor));
                    }
                    K::TypeListIndex(list, index) => {
                        let contract = Arc::new(lists::Index {
                            ty: copy_term(&expr.ty, fuel, source)?,
                            list: copy_term(&list.ty, fuel, list.source)?,
                            index: copy_term(&index.ty, fuel, index.source)?,
                        });
                        if let K::Local(binding) = list.kind
                            && matches!(
                                index.kind,
                                K::Local(_) | K::Literal(nir::program::Literal::Integer(_))
                            )
                        {
                            let slot = *locals.entry(binding).or_insert_with(&mut fresh);
                            let index = match index.kind {
                                K::Local(binding) => leaf_inputs::Selector::Local(
                                    *locals.entry(binding).or_insert_with(&mut fresh),
                                    index.source,
                                ),
                                _ => {
                                    let constant =
                                        constant_table.insert(session.constants.get(index, fuel)?);
                                    leaf_inputs::Selector::Literal(constant, index.source)
                                }
                            };
                            emit(
                                &mut work,
                                Op::LocalListIndex(Box::new(LocalListIndexOp {
                                    destination: dst,
                                    contract: contract.clone(),
                                    list: slot,
                                    list_source: list.source,
                                    index,
                                })),
                            );
                        } else {
                            let list_slot = fresh();
                            let index_slot = fresh();
                            emit(
                                &mut work,
                                Op::ListIndex {
                                    destination: dst,
                                    list: list_slot,
                                    index: index_slot,
                                },
                            );
                            work.push(Work::Expression(index, index_slot));
                            emit(
                                &mut work,
                                Op::CheckIndexedList {
                                    prepared: dst,
                                    value: list_slot,
                                    contract: contract.clone(),
                                },
                            );
                            work.push(Work::Expression(list, list_slot));
                        }
                        emit(
                            &mut work,
                            Op::PrepareListIndex {
                                destination: dst,
                                contract,
                            },
                        );
                    }
                    K::TypeList(fields) => {
                        *fuel = fuel
                            .checked_sub(fields.len())
                            .ok_or(Error::Budget(source))?;
                        let list = Arc::new(lists::Construction {
                            ty: copy_term(&expr.ty, fuel, source)?,
                            inputs: fields
                                .iter()
                                .map(|field| copy_term(&field.ty, fuel, field.source))
                                .collect::<Result<_, _>>()?,
                        });
                        let values: Vec<_> = fields.iter().map(|_| fresh()).collect();
                        emit(
                            &mut work,
                            Op::List {
                                destination: dst,
                                list: list.clone(),
                                values: values.clone(),
                            },
                        );
                        for (field, slot) in fields.iter().zip(values).rev() {
                            if expr.ty != Term::Primitive(Primitive::Never)
                                && field.ty == Term::Primitive(Primitive::Type)
                            {
                                work.push(Work::Emit(field.source, Op::TypeDescription(slot)));
                            }
                            work.push(Work::Expression(field, slot));
                        }
                        emit(
                            &mut work,
                            Op::PrepareList {
                                destination: dst,
                                list,
                            },
                        );
                    }
                    K::ListLength(left) | K::ListConcat(left, _) => {
                        let right = if let K::ListConcat(_, right) = &expr.kind {
                            Some(right.as_ref())
                        } else {
                            None
                        };
                        let operation = Arc::new(lists::Operation {
                            ty: copy_term(&expr.ty, fuel, source)?,
                            left: copy_term(&left.ty, fuel, left.source)?,
                            right: right
                                .map(|right| copy_term(&right.ty, fuel, right.source))
                                .transpose()?,
                        });
                        let local = if right.is_none() {
                            if let K::Local(binding) = left.kind {
                                Some(*locals.entry(binding).or_insert_with(&mut fresh))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let left_slot = local.unwrap_or_else(&mut fresh);
                        if let Some(right) = right {
                            let right_slot = fresh();
                            let right_ty = operation
                                .right
                                .as_ref()
                                .ok_or(Error::InvalidControl(source))?;
                            emit(
                                &mut work,
                                Op::ListConcat {
                                    destination: dst,
                                    left: left_slot,
                                    right: right_slot,
                                },
                            );
                            emit(
                                &mut work,
                                Op::CheckListOperand {
                                    right: true,
                                    prepared: dst,
                                    value: right_slot,
                                    ty: Arc::new(right_ty.clone()),
                                },
                            );
                            work.push(Work::Expression(right, right_slot));
                        } else {
                            emit(
                                &mut work,
                                Op::ListLength {
                                    destination: dst,
                                    value: left_slot,
                                    ty: Arc::new(operation.left.clone()),
                                    local: local.is_some(),
                                    value_source: left.source,
                                },
                            );
                        }
                        if local.is_none() {
                            emit(
                                &mut work,
                                Op::CheckListOperand {
                                    right: false,
                                    prepared: dst,
                                    value: left_slot,
                                    ty: Arc::new(operation.left.clone()),
                                },
                            );
                            work.push(Work::Expression(left, left_slot));
                        }
                        emit(
                            &mut work,
                            Op::PrepareListOperation {
                                destination: dst,
                                operation,
                            },
                        );
                    }
                    K::TypeHasField { subject, field }
                    | K::TypeFieldType { subject, field }
                    | K::StructFieldType { subject, field } => {
                        let op = match &expr.kind {
                            K::TypeHasField { .. } => observations::FieldOp::TypeHasField,
                            K::TypeFieldType { .. } => observations::FieldOp::TypeFieldType,
                            K::StructFieldType { .. } => observations::FieldOp::StructFieldType,
                            _ => unreachable!(),
                        };
                        let s_slot = fresh();
                        let f_slot = fresh();
                        emit(
                            &mut work,
                            Op::FieldOperation(Box::new(FieldOperationOp {
                                destination: dst,
                                op,
                                operands: vec![s_slot, f_slot],
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                            })),
                        );
                        work.push(Work::Expression(field, f_slot));
                        emit(&mut work, Op::TypeIdentity(s_slot));
                        work.push(Work::Expression(subject, s_slot));
                    }
                    K::VariantFieldType {
                        subject,
                        variant,
                        field,
                    } => {
                        let s_slot = fresh();
                        let v_slot = fresh();
                        let f_slot = fresh();
                        emit(
                            &mut work,
                            Op::FieldOperation(Box::new(FieldOperationOp {
                                destination: dst,
                                op: observations::FieldOp::VariantFieldType,
                                operands: vec![s_slot, v_slot, f_slot],
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                            })),
                        );
                        work.push(Work::Expression(field, f_slot));
                        work.push(Work::Expression(variant, v_slot));
                        emit(&mut work, Op::TypeIdentity(s_slot));
                        work.push(Work::Expression(subject, s_slot));
                    }
                    K::ComptimeFieldEntry {
                        value,
                        field,
                        ty: field_ty,
                    } => {
                        let v_slot = fresh();
                        let f_slot = fresh();
                        let t_slot = fresh();
                        emit(
                            &mut work,
                            Op::FieldOperation(Box::new(FieldOperationOp {
                                destination: dst,
                                op: observations::FieldOp::ComptimeFieldEntry,
                                operands: vec![v_slot, f_slot, t_slot],
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                            })),
                        );
                        work.push(Work::Expression(field_ty, t_slot));
                        work.push(Work::Expression(field, f_slot));
                        work.push(Work::Expression(value, v_slot));
                    }
                    K::FieldValue {
                        value: left,
                        field: right,
                    }
                    | K::ConstructEnum {
                        variant: left,
                        fields: right,
                    }
                    | K::TupleAppend {
                        tuple: left,
                        element: right,
                    } => {
                        let op = match &expr.kind {
                            K::FieldValue { .. } => observations::FieldOp::FieldValue,
                            K::ConstructEnum { .. } => observations::FieldOp::ConstructEnum,
                            K::TupleAppend { .. } => observations::FieldOp::TupleAppend,
                            _ => unreachable!(),
                        };
                        let l_slot = fresh();
                        let r_slot = fresh();
                        emit(
                            &mut work,
                            Op::FieldOperation(Box::new(FieldOperationOp {
                                destination: dst,
                                op,
                                operands: vec![l_slot, r_slot],
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                            })),
                        );
                        work.push(Work::Expression(right, r_slot));
                        work.push(Work::Expression(left, l_slot));
                    }
                    K::NamedField { value, name } => {
                        let slot = fresh();
                        emit(
                            &mut work,
                            Op::FieldOperation(Box::new(FieldOperationOp {
                                destination: dst,
                                op: observations::FieldOp::NamedField(Arc::from(name.as_str())),
                                operands: vec![slot],
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                            })),
                        );
                        work.push(Work::Expression(value, slot));
                    }
                    K::ConstructStruct { fields } => {
                        let slot = fresh();
                        emit(
                            &mut work,
                            Op::FieldOperation(Box::new(FieldOperationOp {
                                destination: dst,
                                op: observations::FieldOp::ConstructStruct,
                                operands: vec![slot],
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                            })),
                        );
                        work.push(Work::Expression(fields, slot));
                    }
                    K::TypeEqual(left, right) => {
                        let left_slot = fresh();
                        let right_slot = fresh();
                        emit(
                            &mut work,
                            Op::TypeEqual {
                                destination: dst,
                                left: left_slot,
                                right: right_slot,
                            },
                        );
                        emit(&mut work, Op::TypeIdentity(right_slot));
                        work.push(Work::Expression(right, right_slot));
                        emit(&mut work, Op::TypeIdentity(left_slot));
                        work.push(Work::Expression(left, left_slot));
                        emit(
                            &mut work,
                            Op::PrepareTypeEqual {
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                                inputs: [
                                    Arc::new(copy_term(&left.ty, fuel, source)?),
                                    Arc::new(copy_term(&right.ty, fuel, source)?),
                                ],
                            },
                        );
                    }
                    K::TypeKind { kind, operand } => {
                        let slot = fresh();
                        emit(
                            &mut work,
                            Op::TypeKind {
                                destination: dst,
                                kind: *kind,
                                operand: slot,
                            },
                        );
                        emit(&mut work, Op::TypeDescription(slot));
                        work.push(Work::Expression(operand, slot));
                        emit(
                            &mut work,
                            Op::PrepareTypeKind {
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                                operand: Arc::new(copy_term(&operand.ty, fuel, source)?),
                            },
                        );
                    }
                    K::TypeQualified { qualifier, operand } => {
                        let slot = fresh();
                        emit(
                            &mut work,
                            Op::TypeQualified {
                                destination: dst,
                                qualifier: *qualifier,
                                operand: slot,
                            },
                        );
                        emit(&mut work, Op::TypeDescription(slot));
                        work.push(Work::Expression(operand, slot));
                        emit(
                            &mut work,
                            Op::PrepareTypeQualified {
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                                operand: Arc::new(copy_term(&operand.ty, fuel, source)?),
                            },
                        );
                    }
                    K::TypeNotSized { operand } => {
                        let slot = fresh();
                        emit(
                            &mut work,
                            Op::TypeNotSized {
                                destination: dst,
                                operand: slot,
                            },
                        );
                        emit(&mut work, Op::TypeDescription(slot));
                        work.push(Work::Expression(operand, slot));
                        emit(
                            &mut work,
                            Op::PrepareTypeNotSized {
                                ty: Arc::new(copy_term(&expr.ty, fuel, source)?),
                                operand: Arc::new(copy_term(&operand.ty, fuel, source)?),
                            },
                        );
                    }
                    K::ObjectQuery { subject, .. } | K::ObjectEdit { subject, .. } => {
                        let operation = match &expr.kind {
                            K::ObjectQuery { query, .. } => objects::ObjectOperation::Query(*query),
                            K::ObjectEdit { operation, .. } => {
                                objects::ObjectOperation::Edit(*operation)
                            }
                            _ => unreachable!(),
                        };
                        let access = Arc::new(objects::ObjectAccess {
                            operation,
                            ty: copy_term(&expr.ty, fuel, source)?,
                            input: copy_term(&subject.ty, fuel, subject.source)?,
                        });
                        let leaf_count = match &access.operation {
                            objects::ObjectOperation::Query(query) => {
                                Some(if *query == nir::program::ObjectQueryKind::Length {
                                    1
                                } else {
                                    2
                                })
                            }
                            objects::ObjectOperation::Edit(nir::program::ObjectEditKind::Slice) => {
                                Some(3)
                            }
                            _ => None,
                        };
                        let local = match &subject.kind {
                            K::Tuple(fields)
                                if leaf_count == Some(fields.len())
                                    && matches!(fields[0].kind, K::Local(_))
                                    && fields[1..].iter().all(|field| {
                                        matches!(field.kind, K::Local(_) | K::Literal(_))
                                    }) =>
                            {
                                Some(fields)
                            }
                            _ => None,
                        };
                        if let Some(fields) = local {
                            let K::Local(binding) = fields[0].kind else {
                                unreachable!()
                            };
                            let receiver = *locals.entry(binding).or_insert_with(&mut fresh);
                            let selectors = fields[1..]
                                .iter()
                                .map(|field| match field.kind {
                                    K::Local(binding) => Ok(leaf_inputs::Selector::Local(
                                        *locals.entry(binding).or_insert_with(&mut fresh),
                                        field.source,
                                    )),
                                    K::Literal(_) => {
                                        let constant = constant_table
                                            .insert(session.constants.get(field, fuel)?);
                                        Ok(leaf_inputs::Selector::Literal(constant, field.source))
                                    }
                                    _ => unreachable!(),
                                })
                                .collect::<Result<Vec<_>, Error>>()?;
                            emit(
                                &mut work,
                                Op::LocalObjectAccess(Box::new(LocalObjectAccessOp {
                                    destination: dst,
                                    access: access.clone(),
                                    receiver,
                                    receiver_source: fields[0].source,
                                    selectors,
                                })),
                            );
                        } else {
                            let packet = fresh();
                            emit(
                                &mut work,
                                Op::ObjectAccess {
                                    destination: dst,
                                    access: access.clone(),
                                    packet,
                                },
                            );
                            work.push(Work::Expression(subject, packet));
                        }
                        emit(&mut work, Op::PrepareObjectAccess(access));
                    }
                    K::Object { names, fields } => {
                        let mut weight = names.len().saturating_add(fields.len());
                        for name in names.iter().flatten() {
                            weight = weight.saturating_add(name.len());
                        }
                        *fuel = fuel.checked_sub(weight).ok_or(Error::Budget(source))?;
                        let object = Arc::new(objects::ObjectConstructor {
                            ty: copy_term(&expr.ty, fuel, source)?,
                            names: names.clone(),
                            fields: fields
                                .iter()
                                .map(|field| copy_term(&field.ty, fuel, field.source))
                                .collect::<Result<_, _>>()?,
                        });
                        let slots: Vec<_> = fields.iter().map(|_| fresh()).collect();
                        emit(
                            &mut work,
                            Op::Object {
                                destination: dst,
                                object: object.clone(),
                                fields: slots.clone(),
                            },
                        );
                        for (index, (field, slot)) in fields.iter().zip(slots).enumerate().rev() {
                            work.push(Work::Emit(
                                field.source,
                                Op::CheckObjectEntry {
                                    object: object.clone(),
                                    index,
                                    value: slot,
                                },
                            ));
                            work.push(Work::Expression(field, slot));
                        }
                        emit(&mut work, Op::PrepareObject(object));
                    }
                    K::Match { value, arms } => {
                        let subject = fresh();
                        let condition = fresh();
                        let done = labels.len();
                        labels.push(None);
                        let mut sequence = vec![Work::Expression(value, subject)];
                        for arm in arms {
                            let next = labels.len();
                            labels.push(None);
                            sequence.push(Work::BeginScope(source));
                            sequence.extend(patterns::lower(
                                &arm.pattern,
                                subject,
                                condition,
                                next,
                                &mut locals,
                                &mut fresh,
                                &mut labels,
                                fuel,
                                source,
                            )?);
                            if let Some(guard) = &arm.guard {
                                sequence.push(Work::Expression(guard, condition));
                                sequence.push(Work::Emit(
                                    guard.source,
                                    Op::Branch {
                                        condition,
                                        when: false,
                                        target: next,
                                    },
                                ));
                            }
                            sequence.push(Work::Expression(&arm.body, dst));
                            sequence.push(Work::Emit(source, Op::LeaveScope));
                            sequence.push(Work::Emit(source, Op::Jump(done)));
                            sequence.push(Work::Label(next));
                            sequence.push(Work::EndScope(source));
                        }
                        sequence.push(Work::Emit(source, Op::NonExhaustiveMatch));
                        sequence.push(Work::Label(done));
                        work.extend(sequence.into_iter().rev());
                    }
                    K::OptionalPresent(_) | K::OptionalAbsent => {
                        let operand = match &expr.kind {
                            K::OptionalPresent(v) => Some(v.as_ref()),
                            _ => None,
                        };
                        let ty = Arc::new(copy_term(&expr.ty, fuel, source)?);
                        let slot = operand.map(|_| fresh());
                        emit(
                            &mut work,
                            Op::Optional {
                                destination: dst,
                                ty: ty.clone(),
                                value: slot,
                                value_source: operand.map_or(source, |v| v.source),
                            },
                        );
                        if let Some((operand, slot)) = operand.zip(slot) {
                            work.push(Work::Expression(operand, slot));
                        }
                        let input = operand
                            .map(|v| {
                                Ok::<_, Error>((
                                    Arc::new(copy_term(&v.ty, fuel, v.source)?),
                                    v.source,
                                ))
                            })
                            .transpose()?;
                        emit(
                            &mut work,
                            Op::PrepareOptional {
                                destination: dst,
                                ty,
                                input,
                            },
                        );
                    }
                    K::ErrorConvert { conversion, value } => {
                        let conversion = Arc::new(ErrorConversion {
                            conversion: *conversion,
                            input: copy_term(&value.ty, fuel, source)?,
                            output: copy_term(&expr.ty, fuel, source)?,
                        });
                        let slot = fresh();
                        emit(
                            &mut work,
                            Op::ErrorConvert {
                                destination: dst,
                                value: slot,
                                conversion: conversion.clone(),
                            },
                        );
                        work.push(Work::Expression(value, slot));
                        emit(
                            &mut work,
                            Op::PrepareError {
                                destination: dst,
                                conversion,
                            },
                        );
                    }
                    K::UnsafeScope(body) => work.push(Work::Expression(body, dst)),
                    K::Intrinsic {
                        tag,
                        binding,
                        inputs,
                    } => {
                        *fuel = fuel
                            .checked_sub(inputs.len())
                            .ok_or(Error::Budget(source))?;
                        let binding = binding
                            .as_ref()
                            .map(|binding| {
                                binding
                                    .charge_copy(fuel)
                                    .map_err(|error| copy_error(error, source))?;
                                Ok::<_, Error>(Arc::new(binding.clone()))
                            })
                            .transpose()?;
                        let slots: Vec<_> = inputs.iter().map(|_| fresh()).collect();
                        emit(
                            &mut work,
                            Op::Intrinsic {
                                destination: dst,
                                binding: binding.clone(),
                                inputs: slots.clone(),
                            },
                        );
                        for (input, slot) in inputs.iter().zip(slots).rev() {
                            work.push(Work::Expression(input, slot));
                        }
                        emit(
                            &mut work,
                            Op::PrepareIntrinsic(Box::new(PrepareIntrinsicOp {
                                tag: *tag,
                                binding: binding.clone(),
                                inputs: inputs
                                    .iter()
                                    .map(|input| copy_term(&input.ty, fuel, source))
                                    .collect::<Result<_, _>>()?,
                                output: copy_term(&expr.ty, fuel, source)?,
                            })),
                        );
                    }
                    K::Unit => emit(&mut work, Op::Unit(dst)),
                    K::Literal(_) | K::TypeValue(_) | K::ComptimeValue(_) | K::Function(_) => {
                        let constant = constant_table.insert(session.constants.get(expr, fuel)?);
                        emit(
                            &mut work,
                            Op::Constant {
                                destination: dst,
                                constant,
                            },
                        );
                    }
                    K::FunctionInstance {
                        declaration,
                        arguments,
                    } => {
                        nir::copy_budget::charge_substitution(expr, &[], &[], fuel)
                            .map_err(|error| copy_error(error, source))?;
                        emit(
                            &mut work,
                            Op::FunctionInstance {
                                destination: dst,
                                instance: Arc::new(instances::Function {
                                    declaration: *declaration,
                                    arguments: arguments.clone(),
                                    output: expr.ty.clone(),
                                }),
                            },
                        );
                    }
                    K::TraitMethod { .. } => {
                        let method = Arc::new(methods::Method::copy(expr, fuel)?);
                        emit(
                            &mut work,
                            Op::TraitMethod {
                                destination: dst,
                                method,
                            },
                        );
                    }
                    K::Local(id) => {
                        let slot = *locals.entry(*id).or_insert_with(&mut fresh);
                        emit(
                            &mut work,
                            Op::Read {
                                destination: dst,
                                local: slot,
                            },
                        );
                    }
                    K::LetPattern {
                        pattern,
                        value,
                        guard,
                        otherwise,
                    } => {
                        let subject = fresh();
                        let condition = fresh();
                        let failed = labels.len();
                        labels.push(None);
                        let done = labels.len();
                        labels.push(None);
                        let mut sequence =
                            vec![Work::Expression(value, subject), Work::BeginScope(source)];
                        sequence.extend(patterns::lower(
                            pattern,
                            subject,
                            condition,
                            failed,
                            &mut locals,
                            &mut fresh,
                            &mut labels,
                            fuel,
                            source,
                        )?);
                        if let Some(guard) = guard.as_deref() {
                            sequence.push(Work::Expression(guard, condition));
                            sequence.push(Work::Emit(
                                guard.source,
                                Op::Branch {
                                    condition,
                                    when: false,
                                    target: failed,
                                },
                            ));
                        }
                        sequence.push(Work::Emit(source, Op::CommitScope));
                        sequence.push(Work::Emit(source, Op::Unit(dst)));
                        sequence.push(Work::Emit(source, Op::Jump(done)));
                        sequence.push(Work::Label(failed));
                        sequence.push(Work::EndScope(source));
                        if let Some(otherwise) = otherwise {
                            sequence.push(Work::Expression(otherwise, dst));
                            sequence.push(Work::Emit(source, Op::InvalidControlFlow));
                        } else {
                            sequence.push(Work::Emit(source, Op::NonExhaustiveMatch));
                        }
                        sequence.push(Work::Label(done));
                        work.extend(sequence.into_iter().rev());
                    }
                    K::Let { binding, value } => {
                        let slot = *locals.entry(*binding).or_insert_with(&mut fresh);
                        let src = fresh();
                        emit(&mut work, Op::Unit(dst));
                        emit(
                            &mut work,
                            Op::Store {
                                local: slot,
                                value: src,
                                initialize: true,
                            },
                        );
                        work.push(Work::Expression(value, src));
                    }
                    K::BitUpdate {
                        place,
                        storage_type,
                        selections,
                        value,
                    } => {
                        use nir::program::{BitSelection as S, BitSelectionLayout as L};
                        *fuel = fuel
                            .checked_sub(place.fields.len().saturating_add(selections.len()))
                            .ok_or(Error::Budget(source))?;
                        let local = *locals.entry(place.root).or_insert_with(&mut fresh);
                        let identity = fresh();
                        let rhs = fresh();
                        let mut operands = Vec::new();
                        let mut layouts = Vec::new();
                        for selection in selections {
                            let mut input = |expr: &'a Expr| -> Result<bit_updates::Input, Error> {
                                let register = fresh();
                                operands.push((expr, register));
                                Ok(bit_updates::Input {
                                    register,
                                    ty: copy_term(&expr.ty, fuel, expr.source)?,
                                    source: expr.source,
                                })
                            };
                            layouts.push(match selection {
                                S::Static { start, end } => L::Static {
                                    start: *start,
                                    end: *end,
                                },
                                S::Index(index) => L::Index(input(index)?),
                                S::Window { start, end, width } => L::Window {
                                    start: input(start)?,
                                    end: input(end)?,
                                    width: *width,
                                },
                            });
                        }
                        let plan = Arc::new(bit_updates::Plan {
                            local,
                            fields: place.fields.clone(),
                            storage: copy_term(storage_type, fuel, source)?,
                            value: copy_term(&value.ty, fuel, source)?,
                            output: copy_term(&expr.ty, fuel, source)?,
                            selections: layouts,
                        });
                        emit(&mut work, Op::Unit(dst));
                        emit(
                            &mut work,
                            Op::FinishBitUpdate {
                                identity,
                                value: rhs,
                            },
                        );
                        work.push(Work::Expression(value, rhs));
                        for (index, selection) in plan.selections.iter().enumerate().rev() {
                            emit(&mut work, Op::SelectBitRange { identity, index });
                            for _ in selection.inputs() {
                                let (expr, slot) =
                                    operands.pop().ok_or(Error::InvalidControl(source))?;
                                work.push(Work::Expression(expr, slot));
                            }
                        }
                        emit(&mut work, Op::BeginBitUpdate { identity, plan });
                    }
                    K::BitAssign {
                        place,
                        storage_type,
                        start,
                        end,
                        value,
                    } => {
                        *fuel = fuel
                            .checked_sub(place.fields.len())
                            .ok_or(Error::Budget(source))?;
                        let local = *locals.entry(place.root).or_insert_with(&mut fresh);
                        let input = fresh();
                        emit(&mut work, Op::Unit(dst));
                        emit(
                            &mut work,
                            Op::WriteBits(Box::new(WriteBitsOp {
                                local,
                                value: input,
                                fields: place.fields.clone(),
                                storage_type: copy_term(storage_type, fuel, source)?,
                                output: copy_term(&expr.ty, fuel, source)?,
                                start: *start,
                                end: *end,
                            })),
                        );
                        work.push(Work::Expression(value, input));
                        emit(&mut work, Op::CheckBinding(local));
                    }
                    K::Assign { place, value } => {
                        *fuel = fuel
                            .checked_sub(place.fields.len())
                            .ok_or(Error::Budget(source))?;
                        let slot = *locals.entry(place.root).or_insert_with(&mut fresh);
                        let src = fresh();
                        if let K::ListConcat(left, right) = &value.kind
                            && place.fields.is_empty()
                            && matches!(left.kind, K::Local(binding) if binding == place.root)
                            && expr.ty == Term::Primitive(Primitive::Void)
                            && left.ty == value.ty
                            && right.ty == value.ty
                            && lists::inert_suffix(right, fuel)?
                        {
                            emit(&mut work, Op::Unit(dst));
                            work.push(Work::Emit(
                                value.source,
                                Op::ListAppend {
                                    local: slot,
                                    suffix: src,
                                    ty: Box::new(copy_term(&value.ty, fuel, value.source)?),
                                },
                            ));
                            work.push(Work::Expression(right, src));
                            work.push(Work::Emit(
                                left.source,
                                Op::CheckListAppend {
                                    local: slot,
                                    ty: Box::new(copy_term(&value.ty, fuel, value.source)?),
                                },
                            ));
                            emit(&mut work, Op::CheckBinding(slot));
                            continue;
                        }
                        emit(&mut work, Op::Unit(dst));
                        emit(
                            &mut work,
                            Op::WritePlace {
                                local: slot,
                                value: src,
                                fields: place.fields.clone(),
                            },
                        );
                        work.push(Work::Expression(value, src));
                        emit(&mut work, Op::CheckBinding(slot));
                    }
                    K::Block { statements, result } | K::CallPreparation { statements, result } => {
                        scope_depth += 1;
                        instructions.push(Instruction {
                            source,
                            op: Op::EnterScope,
                        });
                        work.push(Work::EndScope(source));
                        if let Some(value) = result {
                            work.push(Work::Expression(value, dst));
                        } else {
                            emit(&mut work, Op::Unit(dst));
                        }
                        let scratch = fresh();
                        *fuel = fuel
                            .checked_sub(statements.len())
                            .ok_or(Error::Budget(source))?;
                        for statement in statements.iter().rev() {
                            work.push(Work::Expression(statement, scratch));
                        }
                    }
                    K::CheckPredicate(condition)
                    | K::RequirePredicate(condition)
                    | K::EnsurePredicate(condition) => {
                        let mut allowance = *fuel as u64;
                        let charged =
                            nir::copy_budget::charge_expression(condition, &mut allowance);
                        *fuel = allowance as usize;
                        charged.map_err(|error| copy_error(error, source))?;
                        let valid = expr.ty == Term::Primitive(Primitive::Void)
                            && nir::program::checkable_predicate(condition, fuel)
                                .map_err(|_| Error::Budget(condition.source))?;
                        let value = fresh();
                        emit(&mut work, Op::Unit(dst));
                        emit(
                            &mut work,
                            Op::CheckPredicate {
                                value,
                                condition_source: condition.source,
                            },
                        );
                        work.push(Work::Expression(condition, value));
                        emit(&mut work, Op::PreparePredicate { valid });
                    }
                    K::Discard(value) => {
                        let scratch = fresh();
                        emit(&mut work, Op::Unit(dst));
                        work.push(Work::Expression(value, scratch));
                    }
                    K::Not(value) => {
                        let src = fresh();
                        emit(
                            &mut work,
                            Op::Not {
                                destination: dst,
                                value: src,
                                ty: Box::new(copy_term(&expr.ty, fuel, source)?),
                            },
                        );
                        work.push(Work::Expression(value, src));
                    }
                    K::If {
                        condition,
                        then_branch,
                        else_branch,
                    } => {
                        let otherwise = labels.len();
                        labels.push(None);
                        let done = labels.len();
                        labels.push(None);
                        let src = fresh();
                        work.push(Work::Label(done));
                        if let Some(value) = else_branch {
                            work.push(Work::Expression(value, dst));
                        } else {
                            emit(&mut work, Op::Unit(dst));
                        }
                        work.push(Work::Label(otherwise));
                        emit(&mut work, Op::Jump(done));
                        work.push(Work::Expression(then_branch, dst));
                        emit(
                            &mut work,
                            Op::Branch {
                                condition: src,
                                when: false,
                                target: otherwise,
                            },
                        );
                        work.push(Work::Expression(condition, src));
                    }
                    K::And(left, right) | K::Or(left, right)
                        if matches!(left.ty, Term::Primitive(Primitive::BitVec(_))) =>
                    {
                        let operation = if matches!(expr.kind, K::And(..)) {
                            bits::Operation::And
                        } else {
                            bits::Operation::Or
                        };
                        let lhs = fresh();
                        let rhs = fresh();
                        emit(
                            &mut work,
                            Op::Bits(Box::new(BitsOp {
                                destination: dst,
                                operation,
                                inputs: vec![
                                    (lhs, copy_term(&left.ty, fuel, source)?),
                                    (rhs, copy_term(&right.ty, fuel, source)?),
                                ],
                                output: copy_term(&expr.ty, fuel, source)?,
                            })),
                        );
                        emit(
                            &mut work,
                            Op::BitOperand {
                                value: rhs,
                                requires_bits: true,
                            },
                        );
                        work.push(Work::Expression(right, rhs));
                        emit(
                            &mut work,
                            Op::BitOperand {
                                value: lhs,
                                requires_bits: true,
                            },
                        );
                        work.push(Work::Expression(left, lhs));
                    }
                    K::And(left, right) | K::Or(left, right)
                        if matches!(
                            left.ty,
                            Term::Primitive(Primitive::Bool | Primitive::Never)
                        ) || (matches!(left.ty, Term::AssociatedType { .. })
                            && matches!(
                                expr.ty,
                                Term::Primitive(Primitive::Bool | Primitive::Never)
                            )) =>
                    {
                        let done = labels.len();
                        labels.push(None);
                        work.push(Work::Label(done));
                        emit(&mut work, Op::CheckBool(dst));
                        work.push(Work::Expression(right, dst));
                        emit(
                            &mut work,
                            Op::Branch {
                                condition: dst,
                                when: matches!(expr.kind, K::Or(..)),
                                target: done,
                            },
                        );
                        work.push(Work::Expression(left, dst));
                    }
                    K::Loop { identity, body } => {
                        if loops.contains_key(identity) {
                            return Err(Error::InvalidControl(source));
                        }
                        let start = labels.len();
                        labels.push(None);
                        let done = labels.len();
                        labels.push(None);
                        loops.insert(*identity, (start, done, scope_depth, call_depth));
                        work.push(Work::EndLoop(*identity));
                        emit(&mut work, Op::Unit(dst));
                        work.push(Work::Label(done));
                        emit(&mut work, Op::Jump(start));
                        work.push(Work::Expression(body, fresh()));
                        work.push(Work::Label(start));
                    }
                    K::Break(id) | K::Continue(id) => {
                        let Some((start, done, scopes, calls)) = loops.get(id) else {
                            if !lexical_input {
                                return Err(Error::InvalidControl(source));
                            }
                            let transfer = if matches!(expr.kind, K::Break(_)) {
                                Op::BreakEnclosing(*id)
                            } else {
                                Op::ContinueEnclosing(*id)
                            };
                            emit(&mut work, transfer);
                            continue;
                        };
                        emit(
                            &mut work,
                            Op::Jump(if matches!(expr.kind, K::Break(_)) {
                                *done
                            } else {
                                *start
                            }),
                        );
                        emit(
                            &mut work,
                            Op::Unwind {
                                scopes: *scopes,
                                calls: *calls,
                            },
                        );
                    }
                    K::Return(value) => {
                        let src = fresh();
                        emit(
                            &mut work,
                            Op::Finish {
                                value: src,
                                explicit: true,
                            },
                        );
                        if let Some(value) = value {
                            work.push(Work::Expression(value, src));
                        } else {
                            emit(&mut work, Op::Unit(src));
                        }
                    }
                    K::TemplateEqual(left, right) => {
                        let left_slot = fresh();
                        let right_slot = fresh();
                        let left_ty = Arc::new(copy_term(&left.ty, fuel, source)?);
                        let right_ty = Arc::new(copy_term(&right.ty, fuel, source)?);
                        emit(
                            &mut work,
                            Op::TemplateEqual {
                                destination: dst,
                                left: left_slot,
                                right: right_slot,
                                inputs: [Arc::clone(&left_ty), Arc::clone(&right_ty)],
                            },
                        );
                        work.push(Work::Expression(right, right_slot));
                        work.push(Work::Expression(left, left_slot));
                        emit(
                            &mut work,
                            Op::CheckTemplateEqual {
                                output: Arc::new(copy_term(&expr.ty, fuel, source)?),
                                inputs: [left_ty, right_ty],
                            },
                        );
                    }
                    // Dynamic/symbolic logical domains (Rigid, NormalForm, AssociatedType
                    // yielding BitVec, etc.) resolve bool vs BitVec at execution time
                    // while evaluating the right-hand operand at most once (linear O(N)).
                    K::And(left, right) | K::Or(left, right) => {
                        let lhs = fresh();
                        let rhs = fresh();
                        let done_target = labels.len();
                        labels.push(None);
                        let is_and = matches!(expr.kind, K::And(..));
                        let inputs = [
                            Arc::new(copy_term(&left.ty, fuel, source)?),
                            Arc::new(copy_term(&right.ty, fuel, source)?),
                        ];
                        let output = Arc::new(copy_term(&expr.ty, fuel, source)?);
                        work.push(Work::Label(done_target));
                        emit(
                            &mut work,
                            Op::LogicalFinish(Box::new(LogicalFinishOp {
                                destination: dst,
                                is_and,
                                left: lhs,
                                right: rhs,
                                inputs,
                                output,
                            })),
                        );
                        work.push(Work::Expression(right, rhs));
                        emit(
                            &mut work,
                            Op::LogicalLeft {
                                destination: dst,
                                is_and,
                                left: lhs,
                                done_target,
                            },
                        );
                        work.push(Work::Expression(left, lhs));
                    }
                    // Normal-form calls with parameter bindings still require
                    // a preparation protocol; reference execution rejects them too.
                    K::AddressOf(_)
                    | K::ReadPointer(_)
                    | K::WritePointer { .. }
                    | K::PointerAnonymousField { .. }
                    | K::PointerField { .. }
                    | K::FieldPtr { .. }
                    | K::EnumVariantIndex(_)
                    | K::EnumVariantFieldPtr { .. }
                    | K::BitWritePointer { .. }
                    | K::EffectResume(_)
                    | K::EffectHandle { .. }
                    | K::EffectRun { .. }
                    | K::EffectComputation { .. }
                    | K::EffectRequest { .. }
                    | K::StagedValue(_)
                    | K::ConstAddress { .. }
                    | K::StaticAddress(_)
                    | K::DynCast(_)
                    | K::DynCall(_)
                    | K::MemoryCellView(_)
                    | K::MemoryRefCellView { .. }
                    | K::MemoryViewRoot(_)
                    | K::MemoryViewUnion(_)
                    | K::MemoryViewEmpty
                    | K::MemoryStrView(_)
                    | K::MemoryAddrPtr(_)
                    | K::MemoryEffectAtomic { .. }
                    | K::MemoryEffectJoin(_, _)
                    | K::MemorySeparated(_, _) => return Err(Error::Unsupported(source)),
                    K::AssertReachability { value, .. } => {
                        work.push(Work::Expression(value, dst));
                    }
                }
            }
        }
    }
    let mut prepared_type_slots = Vec::new();
    let mut prepared_type_count = 0;
    for instruction in &mut instructions {
        *fuel = fuel.checked_sub(1).ok_or(Error::Budget(source))?;
        let prepared = match &instruction.op {
            Op::PrepareList { destination, .. }
            | Op::PrepareListIndex { destination, .. }
            | Op::PrepareOptional { destination, .. }
            | Op::PrepareAggregate { destination, .. } => Some(*destination),
            Op::CheckListAppend { local, .. } => Some(*local),
            _ => None,
        };
        if let Some(register) = prepared {
            if prepared_type_slots.is_empty() {
                *fuel = fuel.checked_sub(registers).ok_or(Error::Budget(source))?;
                prepared_type_slots.resize(registers, usize::MAX);
            }
            if prepared_type_slots[register] == usize::MAX {
                prepared_type_slots[register] = prepared_type_count;
                prepared_type_count += 1;
            }
        }
        if let Op::TypeInputPlan(op) = &mut instruction.op {
            let TypeInputPlanOp {
                plan, collisions, ..
            } = &mut **op;
            // Only now are registers for locals first seen later in the body known.
            *fuel = fuel
                .checked_sub(plan.locals().len())
                .ok_or(Error::Budget(instruction.source))?;
            collisions.extend(
                plan.locals()
                    .iter()
                    .filter_map(|id| locals.get(id).copied()),
            );
        }
        match &mut instruction.op {
            Op::Jump(target) | Op::Branch { target, .. } => {
                *target = labels[*target].ok_or(Error::InvalidControl(instruction.source))?;
            }
            Op::LogicalLeft { done_target, .. } => {
                *done_target =
                    labels[*done_target].ok_or(Error::InvalidControl(instruction.source))?;
            }
            _ => {}
        }
    }
    Ok((
        Program {
            constants: constant_table.finish(),
            instructions,
            loop_regions,
            locals: locals.into_iter().collect(),
            registers,
            prepared_type_slots,
            prepared_type_count,
            storage_work: initial_fuel - *fuel,
        },
        shape,
    ))
}

/// Lexical inputs of one selected ordinary default. Declaration substitution
/// specializes annotations and leaves ordinary local identities intact.
pub fn default_imports(
    value: &Expr,
    bindings: &[LocalId],
    fuel: &mut usize,
) -> Result<Vec<LocalId>, Error> {
    if bindings.is_empty() {
        return Ok(Vec::new());
    }
    match nir::free_bindings::collect(value, fuel) {
        Ok(reads) => {
            *fuel = fuel
                .checked_sub(reads.len())
                .ok_or(Error::Budget(value.source))?;
            Ok(reads.into_iter().collect())
        }
        Err(nir::visit::Error::Budget(_)) => Err(Error::Budget(value.source)),
        // Retained pattern evidence may not yet expose executable code.
        // Preserve the complete lexical environment until execution selects it.
        Err(nir::visit::Error::Invalid(_)) => {
            *fuel = fuel
                .checked_sub(bindings.len())
                .ok_or(Error::Budget(value.source))?;
            Ok(bindings.to_vec())
        }
    }
}

fn copy_error(error: nir::copy_budget::CopyBudgetExhausted, source: SourceRange) -> Error {
    match error {
        nir::copy_budget::CopyBudgetExhausted::Steps => Error::Budget(source),
        nir::copy_budget::CopyBudgetExhausted::Depth => Error::Depth(source),
    }
}

fn copy_term(ty: &Term, fuel: &mut usize, source: SourceRange) -> Result<Term, Error> {
    nir::copy_budget::charge_type_substitution(ty, &[], &[], fuel)
        .map_err(|error| copy_error(error, source))?;
    Ok(ty.clone())
}

#[cfg(test)]
mod error_display_tests {
    use super::*;
    use nir::{DeclarationId, program::Literal};

    #[test]
    fn comptime_compiler_errors_display_human_readable_messages() {
        let src = SourceRange { start: 1, end: 5 };
        let gen_src = SourceRange::generated(2);
        assert!(
            Error::Unsupported(src)
                .to_string()
                .contains("not supported")
        );
        assert!(Error::Budget(src).to_string().contains("budget exhausted"));
        assert!(Error::Depth(src).to_string().contains("depth limit"));
        assert!(
            Error::InvalidControl(src)
                .to_string()
                .contains("control flow")
        );
        assert!(
            Error::InvalidPreparation(src)
                .to_string()
                .contains("preparation")
        );
        assert!(
            Error::UnresolvedTypeEvidence(gen_src)
                .to_string()
                .contains("(generated-source 2)")
        );
    }

    #[test]
    fn publish_local_def_emits_check_captures_in_order_and_publish_op() {
        let src = SourceRange { start: 10, end: 20 };
        let template = DeclarationId {
            package: 1,
            local: 42,
        };
        let cap0 = LocalId { owner: 7, index: 0 };
        let cap1 = LocalId { owner: 7, index: 1 };
        let expr = Expr {
            source: src,
            ty: Term::Primitive(Primitive::Type),
            kind: K::PublishLocalDef {
                template,
                captures: vec![
                    (
                        cap0,
                        Expr {
                            source: SourceRange { start: 11, end: 12 },
                            ty: Term::Primitive(Primitive::Type),
                            kind: K::TypeValue(Term::Primitive(Primitive::U32)),
                        },
                    ),
                    (
                        cap1,
                        Expr {
                            source: SourceRange { start: 13, end: 14 },
                            ty: Term::Primitive(Primitive::Bool),
                            kind: K::Literal(Literal::Bool(true)),
                        },
                    ),
                ],
            },
        };
        let program = compile(&expr, &mut 1000).expect("compile publish_local_def");
        let ops = program.instructions();
        assert_eq!(ops.len(), 5);
        assert!(matches!(ops[0].op, Op::CheckPublishLocalDef(_)));
        let r0 = match ops[1].op {
            Op::Constant { destination, .. } => destination,
            ref other => panic!("expected first capture constant, got {other:?}"),
        };
        let r1 = match ops[2].op {
            Op::Constant { destination, .. } => destination,
            ref other => panic!("expected second capture constant, got {other:?}"),
        };
        match &ops[3].op {
            Op::PublishLocalDef { local_def, .. } => {
                assert_eq!(local_def.template, template);
                assert_eq!(local_def.captures, vec![(cap0, r0), (cap1, r1)]);
                assert_eq!(local_def.output, Term::Primitive(Primitive::Type));
            }
            other => panic!("expected PublishLocalDef op, got {other:?}"),
        }
        assert!(matches!(ops[4].op, Op::Finish { .. }));
        let dump = program.to_string();
        assert!(dump.contains("(check-publish-local-def (local-def-build"));
        assert!(dump.contains("(publish-local-def %"));
    }
}
