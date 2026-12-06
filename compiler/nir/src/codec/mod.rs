//! Deterministic, zero-dependency binary codec for NIR functions, expressions,
//! terms, and compiled pattern-matching plans.
//!
//! Designed for cross-process `.flpkg` persistence (`ArtifactKind::ElaboratedBase`).
//! Session-local world handles (`DescriptionLiteral::Refined`,
//! `DescriptionLiteral::Application`, `Term::Value`) return
//! [`CodecError::Unserializable`] so callers can skip individual entries cleanly
//! without corrupting or weakening the surrounding cache.

mod decls;
mod expr;
mod match_plan;
mod term;

use crate::program::{
    DispatchInstance, EntrySnapshot, ExpansionSource, Function, FunctionDeclaration, FunctionPhase,
    LocalId, MethodInstance, PredicateRole, RuntimeEnvParameter, SafetyLevel, SourceRange,
};
use crate::{DeclarationId, RuntimeId};
use std::collections::BTreeMap;
use std::fmt;

/// Current wire format version for the NIR binary codec.
pub const NIR_CODEC_VERSION: u32 = 3;

const MAX_DEPTH: usize = 512;

const MAX_COLLECTION_LEN: usize = 1 << 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    UnexpectedEof,
    InvalidTag(&'static str, u32),
    InvalidUtf8,
    InvalidValue(&'static str),
    LimitExceeded(&'static str),
    Unserializable(&'static str),
    TrailingBytes,
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of NIR binary stream"),
            Self::InvalidTag(kind, tag) => write!(f, "invalid {kind} tag: {tag}"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 string in NIR binary stream"),
            Self::InvalidValue(detail) => write!(f, "invalid NIR binary value: {detail}"),
            Self::LimitExceeded(detail) => write!(f, "NIR binary limit exceeded: {detail}"),
            Self::Unserializable(kind) => {
                write!(f, "session-local NIR node is not serializable: {kind}")
            }
            Self::TrailingBytes => f.write_str("trailing bytes after NIR binary payload"),
        }
    }
}

impl std::error::Error for CodecError {}

pub type CodecResult<T = ()> = Result<T, CodecError>;

/// Growable little-endian binary writer with compact varint encoding for sizes
/// and indices.
#[derive(Clone, Debug, Default)]
pub struct Encoder {
    buf: Vec<u8>,
    depth: usize,
    watched_decl_local_range: Option<(u32, u32)>,
    watched_decl_local_hit: bool,
    pub(crate) refinement_world: Option<crate::refinements::Refinements>,
}

impl Encoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
            depth: 0,
            watched_decl_local_range: None,
            watched_decl_local_hit: false,
            refinement_world: None,
        }
    }

    pub fn set_refinements(&mut self, refinements: Option<crate::refinements::Refinements>) {
        self.refinement_world = refinements;
    }

    pub fn set_watched_declaration_local_range(&mut self, start: u32, end: u32) {
        self.watched_decl_local_range = Some((start, end));
        self.watched_decl_local_hit = false;
    }

    pub fn watched_declaration_local_hit(&self) -> bool {
        self.watched_decl_local_hit
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.depth = 0;
        self.refinement_world = None;
    }

    pub(crate) fn with_depth<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> CodecResult<T>,
    ) -> CodecResult<T> {
        if self.depth >= MAX_DEPTH {
            return Err(CodecError::LimitExceeded("recursion depth"));
        }
        self.depth += 1;
        let res = stacker::maybe_grow(64 * 1024, 1024 * 1024, || f(self));
        self.depth -= 1;
        res
    }

    pub fn write_u8(&mut self, value: u8) {
        self.buf.push(value);
    }

    pub fn write_bool(&mut self, value: bool) {
        self.buf.push(u8::from(value));
    }

    pub fn write_u16(&mut self, value: u16) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_u32(&mut self, value: u32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_u64(&mut self, value: u64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_i64(&mut self, value: i64) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_u128(&mut self, value: u128) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_i128(&mut self, value: i128) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn write_var_u64(&mut self, mut value: u64) {
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            self.buf.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    pub fn write_var_u32(&mut self, value: u32) {
        self.write_var_u64(u64::from(value));
    }

    pub fn write_usize(&mut self, value: usize) {
        self.write_var_u64(value as u64);
    }

    pub fn write_char(&mut self, value: char) {
        self.write_var_u32(u32::from(value));
    }

    pub fn write_raw_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_usize(bytes.len());
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_str(&mut self, text: &str) {
        self.write_bytes(text.as_bytes());
    }

    pub fn write_option<T>(
        &mut self,
        value: Option<&T>,
        mut f: impl FnMut(&mut Self, &T) -> CodecResult,
    ) -> CodecResult {
        match value {
            None => {
                self.write_u8(0);
                Ok(())
            }
            Some(inner) => {
                self.write_u8(1);
                f(self, inner)
            }
        }
    }

    pub fn write_slice<T>(
        &mut self,
        items: &[T],
        mut f: impl FnMut(&mut Self, &T) -> CodecResult,
    ) -> CodecResult {
        self.write_usize(items.len());
        for item in items {
            f(self, item)?;
        }
        Ok(())
    }

    pub fn write_declaration_id(&mut self, id: DeclarationId) {
        if let Some((start, end)) = self.watched_decl_local_range
            && id.local >= start
            && id.local < end
        {
            self.watched_decl_local_hit = true;
        }
        self.write_u64(id.package);
        self.write_var_u32(id.local);
    }

    pub fn write_runtime_id(&mut self, id: RuntimeId) {
        self.write_var_u64(id.instance);
        self.write_var_u32(id.local);
    }

    pub fn write_local_id(&mut self, id: LocalId) {
        self.write_var_u32(id.owner);
        self.write_var_u32(id.index);
    }

    pub fn write_source_range(&mut self, range: SourceRange) {
        self.write_var_u32(range.start);
        self.write_var_u32(range.end);
    }

    pub fn write_expansion_source(&mut self, source: &ExpansionSource) {
        self.write_source_range(source.original);
        self.write_source_range(source.site);
    }

    pub fn write_safety_level(&mut self, level: SafetyLevel) {
        self.write_u8(match level {
            SafetyLevel::Safe => 0,
            SafetyLevel::Spec => 1,
            SafetyLevel::Verified => 2,
            SafetyLevel::Unsafe => 3,
        });
    }

    pub fn write_predicate_role(&mut self, role: PredicateRole) {
        self.write_u8(match role {
            PredicateRole::Assume => 0,
            PredicateRole::Assert => 1,
            PredicateRole::Invariant => 2,
            PredicateRole::LoopDecreases => 3,
        });
    }

    pub fn write_function_phase(&mut self, phase: FunctionPhase) {
        self.write_u8(match phase {
            FunctionPhase::Runtime => 0,
            FunctionPhase::Comptime => 1,
            FunctionPhase::NormalForm => 2,
        });
    }

    pub fn write_entry_snapshot(&mut self, snapshot: &EntrySnapshot) {
        self.write_local_id(snapshot.parameter);
        self.write_local_id(snapshot.binding);
    }

    pub fn write_runtime_env_parameter(&mut self, param: &RuntimeEnvParameter) -> CodecResult {
        self.write_declaration_id(param.declaration);
        self.write_option(param.runtime_id.as_ref(), |enc, id| {
            enc.write_runtime_id(*id);
            Ok(())
        })?;
        self.write_local_id(param.binding);
        self.write_term(&param.ty)
    }

    pub fn write_function_declaration(&mut self, decl: &FunctionDeclaration) -> CodecResult {
        self.write_source_range(decl.source);
        self.write_function_phase(decl.phase);
        let flags =
            u8::from(decl.inline) | (u8::from(decl.pure) << 1) | (u8::from(decl.is_unsafe) << 2);
        self.write_u8(flags);
        self.write_slice(&decl.preconditions, |enc, e| enc.write_expr(e))?;
        self.write_slice(&decl.postconditions, |enc, e| enc.write_expr(e))?;
        self.write_option(decl.outcomes.as_ref(), |enc, o| {
            enc.write_outcome_contract(o)
        })?;
        self.write_slice(&decl.result_reachability, |enc, t| {
            enc.write_reachability_target(t)
        })?;
        self.write_option(decl.result_binding.as_ref(), |enc, id| {
            enc.write_local_id(*id);
            Ok(())
        })?;
        self.write_option(decl.result_type_binder.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_slice(&decl.result_guarantees, |enc, p| {
            enc.write_type_predicate(p)
        })?;
        self.write_slice(&decl.entry_snapshots, |enc, s| {
            enc.write_entry_snapshot(s);
            Ok(())
        })?;
        self.write_slice(&decl.capabilities, |enc, c| enc.write_trait_requirement(c))?;
        self.write_slice(&decl.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_slice(&decl.type_parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_declaration_id(decl.declaration);
        self.write_str(&decl.name);
        self.write_term(&decl.signature)?;
        self.write_slice(&decl.parameters, |enc, id| {
            enc.write_local_id(*id);
            Ok(())
        })?;
        self.write_slice(&decl.env_parameters, |enc, p| {
            enc.write_runtime_env_parameter(p)
        })?;
        self.write_slice(&decl.defaults, |enc, (index, expr)| {
            enc.write_usize(*index);
            enc.write_expr(expr)
        })
    }

    pub fn write_function(&mut self, func: &Function) -> CodecResult {
        self.write_function_declaration(&func.interface)?;
        self.write_expr(&func.body)?;
        self.write_usize(func.runtime_deliveries.len());
        for (&id, expr) in &func.runtime_deliveries {
            self.write_runtime_id(id);
            self.write_expr(expr)?;
        }
        Ok(())
    }

    pub fn write_method_instance(&mut self, method: &MethodInstance) -> CodecResult {
        self.write_slice(&method.method_arguments, |enc, term| enc.write_term(term))?;
        self.write_declaration_id(method.member);
        self.write_declaration_id(method.body);
        self.write_slice(&method.arguments, |enc, term| enc.write_term(term))
    }

    pub fn write_dispatch_instance(&mut self, instance: &DispatchInstance) -> CodecResult {
        self.write_slice(&instance.interface_arguments, |enc, term| {
            enc.write_term(term)
        })?;
        self.write_declaration_id(instance.interface);
        self.write_term(&instance.subject)?;
        self.write_declaration_id(instance.implementation);
        self.write_slice(&instance.arguments, |enc, term| enc.write_term(term))?;
        self.write_slice(&instance.methods, |enc, method| {
            enc.write_method_instance(method)
        })?;
        self.write_slice(&instance.associated, |enc, (id, expr)| {
            enc.write_declaration_id(*id);
            enc.write_expr(expr)
        })?;
        self.write_slice(&instance.associated_initializers, |enc, (id, init)| {
            enc.write_declaration_id(*id);
            enc.write_expr(init.expression())
        })
    }
}

/// Bounds-checked binary reader matching [`Encoder`].
#[derive(Clone, Debug)]
pub struct Decoder<'a> {
    data: &'a [u8],
    offset: usize,
    depth: usize,
    pub(crate) refinements: Option<crate::refinements::Refinements>,
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            offset: 0,
            depth: 0,
            refinements: None,
        }
    }

    pub fn set_refinements(&mut self, refinements: Option<crate::refinements::Refinements>) {
        self.refinements = refinements;
    }

    pub fn position(&self) -> usize {
        self.offset
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.offset)
    }

    pub fn finish(self) -> CodecResult {
        if self.offset == self.data.len() {
            Ok(())
        } else {
            Err(CodecError::TrailingBytes)
        }
    }

    pub(crate) fn with_depth<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> CodecResult<T>,
    ) -> CodecResult<T> {
        if self.depth >= MAX_DEPTH {
            return Err(CodecError::LimitExceeded("recursion depth"));
        }
        self.depth += 1;
        let res = stacker::maybe_grow(64 * 1024, 1024 * 1024, || f(self));
        self.depth -= 1;
        res
    }

    pub fn read_raw_bytes(&mut self, len: usize) -> CodecResult<&'a [u8]> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(CodecError::UnexpectedEof)?;
        if end > self.data.len() {
            return Err(CodecError::UnexpectedEof);
        }
        let slice = &self.data[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    pub fn read_u8(&mut self) -> CodecResult<u8> {
        let bytes = self.read_raw_bytes(1)?;
        Ok(bytes[0])
    }

    pub fn read_bool(&mut self) -> CodecResult<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            tag => Err(CodecError::InvalidTag("bool", u32::from(tag))),
        }
    }

    pub fn read_u16(&mut self) -> CodecResult<u16> {
        let bytes = self.read_raw_bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    pub fn read_u32(&mut self) -> CodecResult<u32> {
        let bytes = self.read_raw_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn read_u64(&mut self) -> CodecResult<u64> {
        let bytes = self.read_raw_bytes(8)?;
        Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn read_i64(&mut self) -> CodecResult<i64> {
        let bytes = self.read_raw_bytes(8)?;
        Ok(i64::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn read_u128(&mut self) -> CodecResult<u128> {
        let bytes = self.read_raw_bytes(16)?;
        Ok(u128::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn read_i128(&mut self) -> CodecResult<i128> {
        let bytes = self.read_raw_bytes(16)?;
        Ok(i128::from_le_bytes(bytes.try_into().unwrap()))
    }

    pub fn read_var_u64(&mut self) -> CodecResult<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.read_u8()?;
            if shift == 63 && (byte & 0xfe) != 0 {
                return Err(CodecError::InvalidValue("varint u64 overflow"));
            }
            value |= u64::from(byte & 0x7f) << shift;
            if (byte & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift > 63 {
                return Err(CodecError::InvalidValue("varint u64 overflow"));
            }
        }
    }

    pub fn read_var_u32(&mut self) -> CodecResult<u32> {
        u32::try_from(self.read_var_u64()?)
            .map_err(|_| CodecError::InvalidValue("varint u32 overflow"))
    }

    pub fn read_usize(&mut self) -> CodecResult<usize> {
        usize::try_from(self.read_var_u64()?)
            .map_err(|_| CodecError::InvalidValue("varint usize overflow"))
    }

    pub fn read_char(&mut self) -> CodecResult<char> {
        char::from_u32(self.read_var_u32()?).ok_or(CodecError::InvalidValue("invalid char scalar"))
    }

    pub fn read_bounded_len(&mut self, min_item_bytes: usize) -> CodecResult<usize> {
        let len = self.read_usize()?;
        if len > MAX_COLLECTION_LEN {
            return Err(CodecError::LimitExceeded("collection length"));
        }
        if min_item_bytes > 0 && len.saturating_mul(min_item_bytes) > self.remaining() {
            return Err(CodecError::UnexpectedEof);
        }
        Ok(len)
    }

    pub fn read_bytes(&mut self) -> CodecResult<&'a [u8]> {
        let len = self.read_bounded_len(1)?;
        self.read_raw_bytes(len)
    }

    pub fn read_str(&mut self) -> CodecResult<&'a str> {
        let bytes = self.read_bytes()?;
        std::str::from_utf8(bytes).map_err(|_| CodecError::InvalidUtf8)
    }

    pub fn read_string(&mut self) -> CodecResult<String> {
        Ok(self.read_str()?.to_owned())
    }

    pub fn read_option<T>(
        &mut self,
        mut f: impl FnMut(&mut Self) -> CodecResult<T>,
    ) -> CodecResult<Option<T>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(f(self)?)),
            tag => Err(CodecError::InvalidTag("Option", u32::from(tag))),
        }
    }

    pub fn read_vec<T>(
        &mut self,
        min_item_bytes: usize,
        mut f: impl FnMut(&mut Self) -> CodecResult<T>,
    ) -> CodecResult<Vec<T>> {
        let len = self.read_bounded_len(min_item_bytes)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(f(self)?);
        }
        Ok(out)
    }

    pub fn read_declaration_id(&mut self) -> CodecResult<DeclarationId> {
        Ok(DeclarationId {
            package: self.read_u64()?,
            local: self.read_var_u32()?,
        })
    }

    pub fn read_runtime_id(&mut self) -> CodecResult<RuntimeId> {
        Ok(RuntimeId {
            instance: self.read_var_u64()?,
            local: self.read_var_u32()?,
        })
    }

    pub fn read_local_id(&mut self) -> CodecResult<LocalId> {
        Ok(LocalId {
            owner: self.read_var_u32()?,
            index: self.read_var_u32()?,
        })
    }

    pub fn read_source_range(&mut self) -> CodecResult<SourceRange> {
        Ok(SourceRange {
            start: self.read_var_u32()?,
            end: self.read_var_u32()?,
        })
    }

    pub fn read_expansion_source(&mut self) -> CodecResult<ExpansionSource> {
        Ok(ExpansionSource {
            original: self.read_source_range()?,
            site: self.read_source_range()?,
        })
    }

    pub fn read_safety_level(&mut self) -> CodecResult<SafetyLevel> {
        match self.read_u8()? {
            0 => Ok(SafetyLevel::Safe),
            1 => Ok(SafetyLevel::Spec),
            2 => Ok(SafetyLevel::Verified),
            3 => Ok(SafetyLevel::Unsafe),
            tag => Err(CodecError::InvalidTag("SafetyLevel", u32::from(tag))),
        }
    }

    pub fn read_predicate_role(&mut self) -> CodecResult<PredicateRole> {
        match self.read_u8()? {
            0 => Ok(PredicateRole::Assume),
            1 => Ok(PredicateRole::Assert),
            2 => Ok(PredicateRole::Invariant),
            3 => Ok(PredicateRole::LoopDecreases),
            tag => Err(CodecError::InvalidTag("PredicateRole", u32::from(tag))),
        }
    }

    pub fn read_function_phase(&mut self) -> CodecResult<FunctionPhase> {
        match self.read_u8()? {
            0 => Ok(FunctionPhase::Runtime),
            1 => Ok(FunctionPhase::Comptime),
            2 => Ok(FunctionPhase::NormalForm),
            tag => Err(CodecError::InvalidTag("FunctionPhase", u32::from(tag))),
        }
    }

    pub fn read_entry_snapshot(&mut self) -> CodecResult<EntrySnapshot> {
        Ok(EntrySnapshot {
            parameter: self.read_local_id()?,
            binding: self.read_local_id()?,
        })
    }

    pub fn read_runtime_env_parameter(&mut self) -> CodecResult<RuntimeEnvParameter> {
        Ok(RuntimeEnvParameter {
            declaration: self.read_declaration_id()?,
            runtime_id: self.read_option(|dec| dec.read_runtime_id())?,
            binding: self.read_local_id()?,
            ty: self.read_term()?,
        })
    }

    pub fn read_function_declaration(&mut self) -> CodecResult<FunctionDeclaration> {
        let source = self.read_source_range()?;
        let phase = self.read_function_phase()?;
        let flags = self.read_u8()?;
        if (flags & !0x07) != 0 {
            return Err(CodecError::InvalidValue("FunctionDeclaration flags"));
        }
        let inline = (flags & 0x01) != 0;
        let pure = (flags & 0x02) != 0;
        let is_unsafe = (flags & 0x04) != 0;
        let preconditions = self.read_vec(1, |dec| dec.read_expr())?;
        let postconditions = self.read_vec(1, |dec| dec.read_expr())?;
        let outcomes = self.read_option(|dec| dec.read_outcome_contract())?;
        let result_reachability = self.read_vec(2, |dec| dec.read_reachability_target())?;
        let result_binding = self.read_option(|dec| dec.read_local_id())?;
        let result_type_binder = self.read_option(|dec| dec.read_declaration_id())?;
        let result_guarantees = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let entry_snapshots = self.read_vec(4, |dec| dec.read_entry_snapshot())?;
        let capabilities = self.read_vec(1, |dec| dec.read_trait_requirement())?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let type_parameters = self.read_vec(9, |dec| dec.read_declaration_id())?;
        let declaration = self.read_declaration_id()?;
        let name = self.read_string()?;
        let signature = self.read_term()?;
        let parameters = self.read_vec(2, |dec| dec.read_local_id())?;
        let env_parameters = self.read_vec(1, |dec| dec.read_runtime_env_parameter())?;
        let defaults = self.read_vec(2, |dec| {
            let index = dec.read_usize()?;
            let expr = dec.read_expr()?;
            Ok((index, expr))
        })?;
        Ok(FunctionDeclaration {
            source,
            phase,
            inline,
            pure,
            is_unsafe,
            preconditions,
            postconditions,
            outcomes,
            result_reachability,
            result_binding,
            result_type_binder,
            result_guarantees,
            entry_snapshots,
            capabilities,
            requirements,
            type_parameters,
            declaration,
            name,
            signature,
            parameters,
            env_parameters,
            defaults,
        })
    }

    pub fn read_function(&mut self) -> CodecResult<Function> {
        let interface = self.read_function_declaration()?;
        let body = self.read_expr()?;
        let delivery_len = self.read_bounded_len(3)?;
        let mut runtime_deliveries = BTreeMap::new();
        for _ in 0..delivery_len {
            let id = self.read_runtime_id()?;
            let expr = self.read_expr()?;
            runtime_deliveries.insert(id, expr);
        }
        Ok(Function {
            interface,
            body,
            runtime_deliveries,
        })
    }

    pub fn read_method_instance(&mut self) -> CodecResult<MethodInstance> {
        let method_arguments = self.read_vec(1, |dec| dec.read_term())?;
        let member = self.read_declaration_id()?;
        let body = self.read_declaration_id()?;
        let arguments = self.read_vec(1, |dec| dec.read_term())?;
        Ok(MethodInstance {
            method_arguments,
            member,
            body,
            arguments,
        })
    }

    pub fn read_dispatch_instance(&mut self) -> CodecResult<DispatchInstance> {
        let interface_arguments = self.read_vec(1, |dec| dec.read_term())?;
        let interface = self.read_declaration_id()?;
        let subject = self.read_term()?;
        let implementation = self.read_declaration_id()?;
        let arguments = self.read_vec(1, |dec| dec.read_term())?;
        let methods = self.read_vec(4, |dec| dec.read_method_instance())?;
        let associated = self.read_vec(3, |dec| {
            let id = dec.read_declaration_id()?;
            let expr = dec.read_expr()?;
            Ok((id, expr))
        })?;
        let associated_initializers = self.read_vec(3, |dec| {
            let id = dec.read_declaration_id()?;
            let expr = dec.read_expr()?;
            let mut fuel = 1_000_000usize;
            let init = crate::associated_initializers::AssociatedInitializer::new(expr, &mut fuel)
                .map_err(|_| CodecError::InvalidValue("AssociatedInitializer"))?;
            Ok((id, init))
        })?;
        Ok(DispatchInstance {
            interface_arguments,
            interface,
            subject,
            implementation,
            arguments,
            methods,
            associated,
            associated_initializers,
        })
    }
}

pub fn encode_function(func: &Function) -> CodecResult<Vec<u8>> {
    let mut enc = Encoder::new();
    enc.write_function(func)?;
    Ok(enc.into_bytes())
}

pub fn decode_function(bytes: &[u8]) -> CodecResult<Function> {
    let mut dec = Decoder::new(bytes);
    let func = dec.read_function()?;
    dec.finish()?;
    Ok(func)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::match_plan::{
        CaseViewOps, ListObservationMode, ListViewOps, MatchPlan, MatchPlanKey,
    };
    use crate::program::{
        ArgumentPassing, CallArgument, Expr, ExprKind, FunctionDeclaration, FunctionPhase, Literal,
        Pattern, TraitRequirement, TypePredicate,
    };
    use crate::{
        CompatibilityDomain, IntegerTerm, MatchDomain, MatchPattern, Parameter, Primitive,
        SlotSelector, Sort, Term, TypeQualifier, Universe,
    };
    use pattern_automata::{
        BitInterval, BitValue, CompileBudget, CompileStats, DagBuilder, LenInterval, Place,
        SwitchKind, TypeDesc,
    };
    use std::sync::Arc;

    #[test]
    fn function_and_match_plan_round_trip() {
        let decl_id = DeclarationId {
            package: 0xdead_beef_cafe_1234,
            local: 42,
        };
        let param_id = DeclarationId {
            package: 0xdead_beef_cafe_1234,
            local: 43,
        };
        let local0 = LocalId { owner: 7, index: 0 };
        let local1 = LocalId { owner: 7, index: 1 };
        let range = SourceRange { start: 10, end: 88 };

        let mut budget = comptime_runtime::Budget::default();
        let big_int =
            comptime_runtime::Integer::parse_literal("123456789012345678901234567890", &mut budget)
                .unwrap()
                .negated();
        let dec_val =
            comptime_runtime::decimal::DecimalValue::parse_literal("-0.0", &mut budget).unwrap();
        let bv = comptime_runtime::bitvec::BitVec::from_words(12, &[0x0abc], &mut budget).unwrap();

        let signature = Term::Function {
            parameters: vec![
                Parameter {
                    sort: Sort::Type,
                    ty: Term::Primitive(Primitive::Type),
                },
                Parameter {
                    sort: Sort::Runtime,
                    ty: Term::Optional(Box::new(Term::Primitive(Primitive::U32))),
                },
            ],
            result: Box::new(Term::ErrorResult {
                errors: vec![Term::Nominal {
                    declaration: decl_id,
                    arguments: vec![
                        Term::Integer(big_int),
                        Term::Float(dec_val),
                        Term::BitVec(bv),
                        Term::String(Arc::from("hello\nworld")),
                        Term::Symbol(Arc::from("tag")),
                    ],
                }],
                result: Box::new(Term::Primitive(Primitive::I64)),
            }),
        };

        let body = Expr {
            ty: Term::Primitive(Primitive::I64),
            source: range,
            kind: ExprKind::Block {
                statements: vec![Expr {
                    ty: Term::Primitive(Primitive::Void),
                    source: range,
                    kind: ExprKind::LetPattern {
                        pattern: Pattern::Tuple(vec![
                            Pattern::Binding {
                                binding: local1,
                                inner: Box::new(Pattern::Wild),
                            },
                            Pattern::Literal(Literal::SignedInteger(-99)),
                        ]),
                        value: Box::new(Expr {
                            ty: Term::Primitive(Primitive::U32),
                            source: range,
                            kind: ExprKind::Local(local0),
                        }),
                        guard: None,
                        otherwise: None,
                    },
                }],
                result: Some(Box::new(Expr {
                    ty: Term::Primitive(Primitive::I64),
                    source: range,
                    kind: ExprKind::Call {
                        callee: Box::new(Expr {
                            ty: signature.clone(),
                            source: range,
                            kind: ExprKind::Function(decl_id),
                        }),
                        arguments: vec![CallArgument {
                            passing: ArgumentPassing::Value,
                            parameter: 0,
                            value: Expr {
                                ty: Term::Primitive(Primitive::U32),
                                source: range,
                                kind: ExprKind::Literal(Literal::UnsignedInteger(7)),
                            },
                            is_default: false,
                        }],
                        parameter_bindings: vec![local0],
                        env_arguments: vec![],
                    },
                })),
            },
        };

        let func = Function {
            interface: FunctionDeclaration {
                source: range,
                phase: FunctionPhase::Runtime,
                inline: true,
                pure: true,
                is_unsafe: false,
                preconditions: vec![],
                postconditions: vec![],
                outcomes: None,
                result_reachability: vec![],
                result_binding: Some(local1),
                result_type_binder: Some(param_id),
                result_guarantees: vec![
                    TypePredicate::InUniverse(
                        Term::Rigid {
                            declaration: param_id,
                            sort: Sort::Type,
                        },
                        Universe::Runtime,
                    ),
                    TypePredicate::Qualified(
                        Term::Primitive(Primitive::U32),
                        TypeQualifier::Optional,
                    ),
                    TypePredicate::HasSlot {
                        subject: Term::Primitive(Primitive::U32),
                        slot: SlotSelector::Field(Arc::from("x")),
                    },
                    TypePredicate::Matches {
                        domain: MatchDomain::Type,
                        subject: Term::Primitive(Primitive::U32),
                        pattern: MatchPattern::Head(decl_id),
                    },
                    TypePredicate::Compatible {
                        domain: CompatibilityDomain::Value,
                        left: Term::Primitive(Primitive::U32),
                        right: Term::Primitive(Primitive::U32),
                    },
                    TypePredicate::IntLe(
                        IntegerTerm::variable(param_id, 1),
                        IntegerTerm::constant(8),
                    ),
                ],
                entry_snapshots: vec![EntrySnapshot {
                    parameter: local0,
                    binding: local1,
                }],
                capabilities: vec![TraitRequirement {
                    interface_arguments: vec![Term::Primitive(Primitive::Bool)],
                    subject: Term::Rigid {
                        declaration: param_id,
                        sort: Sort::Type,
                    },
                    interface: decl_id,
                }],
                requirements: vec![TypePredicate::Bool(true)],
                type_parameters: vec![param_id],
                declaration: decl_id,
                name: "demo_fn".to_owned(),
                signature,
                parameters: vec![local0],
                env_parameters: vec![RuntimeEnvParameter {
                    declaration: decl_id,
                    runtime_id: Some(RuntimeId {
                        instance: 0,
                        local: 3,
                    }),
                    binding: local0,
                    ty: Term::Primitive(Primitive::Usize),
                }],
                defaults: vec![],
            },
            body,
            runtime_deliveries: BTreeMap::new(),
        };

        let encoded = encode_function(&func).expect("encode function");
        let decoded = decode_function(&encoded).expect("decode function");
        assert_eq!(func, decoded);

        let mut builder = DagBuilder::new(CompileBudget::default());
        let leaf0 = builder.leaf(0, vec![]).unwrap();
        let leaf1 = builder.leaf(1, vec![]).unwrap();
        let bit_switch = builder
            .switch(
                Place::root().bit_slice(0, 4, TypeDesc::BitVec(4)),
                SwitchKind::BitSlice {
                    lo: 0,
                    hi: 4,
                    cases: vec![(
                        BitInterval::point(BitValue::from_u64(4, 0b1010).unwrap()),
                        leaf0,
                    )],
                    default: Some(leaf1),
                },
            )
            .unwrap();
        let root = builder
            .switch(
                Place::root(),
                SwitchKind::ListLen {
                    cases: vec![
                        (LenInterval::exact(0), leaf0),
                        (LenInterval::at_least(1), bit_switch),
                    ],
                    default: None,
                },
            )
            .unwrap();
        let dag = builder.finalize(root);
        let plan = MatchPlan {
            source: range,
            scrutinee_type: Term::Primitive(Primitive::U32),
            type_desc: TypeDesc::List(Box::new(TypeDesc::BitVec(4))),
            dag,
            list_views: BTreeMap::from([(
                Place::root(),
                ListViewOps {
                    protocol: decl_id,
                    mode: ListObservationMode::StableProtocol,
                    endless: false,
                    by_value: true,
                    size_type: Term::Primitive(Primitive::Usize),
                    element_type: Term::Primitive(Primitive::BitVec(4)),
                    rest_type: None,
                    length_method: Some(decl_id),
                    element_method: None,
                    rest_method: None,
                },
            )]),
            case_views: vec![CaseViewOps {
                id: 1,
                place: Place::root().case_payload(1),
                declaration: decl_id,
                bindings: vec![local0],
                is_predicate: false,
                payload_type: Term::Primitive(Primitive::Bool),
            }],
            unreachable_arms: vec![2],
            is_exhaustive: true,
            stats: CompileStats {
                steps_used: 4,
                allocated_nodes: 4,
                final_nodes: 4,
                memo_hits: 1,
            },
            exact: true,
            structural_exact: false,
        };
        let key = MatchPlanKey {
            function: Some(decl_id),
            source: range,
        };
        let mut enc = Encoder::new();
        enc.write_match_plan_key(key);
        enc.write_match_plan(&plan).expect("encode match plan");
        let bytes = enc.into_bytes();
        let mut dec = Decoder::new(&bytes);
        assert_eq!(dec.read_match_plan_key().unwrap(), key);
        assert_eq!(dec.read_match_plan().unwrap(), plan);
        dec.finish().unwrap();
    }

    #[test]
    fn session_local_term_value_returns_unserializable() {
        let mut enc = Encoder::new();
        let err = enc
            .write_term(&Term::Value { store: 1, index: 2 })
            .expect_err("Term::Value must report Unserializable");
        assert!(matches!(err, CodecError::Unserializable(_)));
    }

    #[test]
    fn memory_effects_views_outcomes_and_reachability_roundtrip_and_display() {
        use crate::program::{
            AtomicMemoryEffectKind, ContractBoundary, MemoryRootKind, OutcomeCase, OutcomeContract,
            Package, ReachabilityTarget,
        };

        let range = SourceRange { start: 10, end: 30 };
        let local0 = LocalId { owner: 1, index: 0 };
        let decl_id = DeclarationId {
            package: 3,
            local: 7,
        };
        let mv = Term::Primitive(Primitive::MemoryView);
        let me = Term::Primitive(Primitive::MemoryEffect);

        let root_heap = Expr {
            ty: mv.clone(),
            source: range,
            kind: ExprKind::MemoryViewRoot(MemoryRootKind::Heap),
        };
        let cell_view = Expr {
            ty: mv.clone(),
            source: range,
            kind: ExprKind::MemoryCellView(Box::new(Expr {
                ty: Term::Primitive(Primitive::I32),
                source: range,
                kind: ExprKind::Local(local0),
            })),
        };
        let refcell_view = Expr {
            ty: mv.clone(),
            source: range,
            kind: ExprKind::MemoryRefCellView {
                target: Box::new(Expr {
                    ty: Term::Pointer(Box::new(Term::Primitive(Primitive::I32))),
                    source: range,
                    kind: ExprKind::Local(local0),
                }),
                range: Some(Box::new(Expr {
                    ty: Term::Primitive(Primitive::Usize),
                    source: range,
                    kind: ExprKind::Literal(Literal::UnsignedInteger(0)),
                })),
            },
        };
        let str_view = Expr {
            ty: mv.clone(),
            source: range,
            kind: ExprKind::MemoryStrView(Box::new(Expr {
                ty: Term::Primitive(Primitive::Str),
                source: range,
                kind: ExprKind::Literal(Literal::String("hi".into())),
            })),
        };
        let addr_ptr_refcell_view = Expr {
            ty: mv.clone(),
            source: range,
            kind: ExprKind::MemoryRefCellView {
                target: Box::new(Expr {
                    ty: Term::Pointer(Box::new(Term::Primitive(Primitive::I32))),
                    source: range,
                    kind: ExprKind::MemoryAddrPtr(Box::new(Expr {
                        ty: Term::Primitive(Primitive::Usize),
                        source: range,
                        kind: ExprKind::Literal(Literal::UnsignedInteger(4096)),
                    })),
                }),
                range: None,
            },
        };
        let empty_view = Expr {
            ty: mv.clone(),
            source: range,
            kind: ExprKind::MemoryViewEmpty,
        };
        let union_view = Expr {
            ty: mv.clone(),
            source: range,
            kind: ExprKind::MemoryViewUnion(vec![
                root_heap.clone(),
                cell_view.clone(),
                refcell_view.clone(),
                str_view.clone(),
                addr_ptr_refcell_view.clone(),
                empty_view.clone(),
            ]),
        };
        let eff_read = Expr {
            ty: me.clone(),
            source: range,
            kind: ExprKind::MemoryEffectAtomic {
                kind: AtomicMemoryEffectKind::Read,
                view: Some(Box::new(union_view.clone())),
                target: None,
            },
        };
        let eff_connect = Expr {
            ty: me.clone(),
            source: range,
            kind: ExprKind::MemoryEffectAtomic {
                kind: AtomicMemoryEffectKind::Connect,
                view: Some(Box::new(cell_view.clone())),
                target: Some(Box::new(root_heap.clone())),
            },
        };
        let eff_join = Expr {
            ty: me.clone(),
            source: range,
            kind: ExprKind::MemoryEffectJoin(Box::new(eff_read.clone()), Box::new(eff_connect)),
        };
        let sep = Expr {
            ty: Term::Primitive(Primitive::Bool),
            source: range,
            kind: ExprKind::MemorySeparated(
                Box::new(cell_view.clone()),
                Box::new(root_heap.clone()),
            ),
        };
        let assert_reach = Expr {
            ty: Term::Pointer(Box::new(Term::Primitive(Primitive::I32))),
            source: range,
            kind: ExprKind::AssertReachability {
                value: Box::new(Expr {
                    ty: Term::Pointer(Box::new(Term::Primitive(Primitive::I32))),
                    source: range,
                    kind: ExprKind::Local(local0),
                }),
                targets: vec![root_heap.clone()],
            },
        };

        let outcomes = OutcomeContract::Conditional {
            cases: vec![
                OutcomeCase {
                    label: Some("within_cap".into()),
                    condition: Some(sep.clone()),
                    effect: eff_join.clone(),
                    source: range,
                },
                OutcomeCase {
                    label: Some("need_realloc".into()),
                    condition: None,
                    effect: eff_read.clone(),
                    source: range,
                },
            ],
            source: range,
        };
        let target = ReachabilityTarget {
            view: root_heap.clone(),
            source: range,
        };

        let mut pkg = Package::default();
        pkg.safety_contracts
            .predicate_labels
            .insert(range, "disjoint".into());
        pkg.contract_boundaries
            .insert(decl_id, ContractBoundary::Public);
        pkg.functions = vec![Function {
            interface: FunctionDeclaration {
                source: range,
                declaration: decl_id,
                name: "mem_fn".into(),
                phase: FunctionPhase::Runtime,
                inline: false,
                pure: false,
                is_unsafe: false,
                signature: Term::Function {
                    parameters: vec![],
                    result: Box::new(Term::Pointer(Box::new(Term::Primitive(Primitive::I32)))),
                },
                parameters: vec![],
                env_parameters: vec![],
                type_parameters: vec![],
                defaults: vec![],
                preconditions: vec![sep],
                postconditions: vec![],
                outcomes: Some(outcomes.clone()),
                result_reachability: vec![target],
                result_binding: None,
                result_type_binder: None,
                result_guarantees: vec![],
                entry_snapshots: vec![],
                requirements: vec![],
                capabilities: vec![],
            },
            body: assert_reach,
            runtime_deliveries: Default::default(),
        }]
        .into();

        // Check S-expression Display formatting.
        let rendered = pkg.to_string();
        assert!(rendered.contains("memory-view-root"), "{rendered}");
        assert!(rendered.contains("memory-cell-view"), "{rendered}");
        assert!(rendered.contains("memory-refcell-view"), "{rendered}");
        assert!(rendered.contains("memory-effect-join"), "{rendered}");
        assert!(rendered.contains("memory-separated"), "{rendered}");
        assert!(rendered.contains("assert-reachability"), "{rendered}");
        assert!(rendered.contains("within_cap"), "{rendered}");
        assert!(rendered.contains("need_realloc"), "{rendered}");
        assert!(rendered.contains("disjoint"), "{rendered}");

        // Round-trip through NIR codec v3.
        let mut enc = Encoder::new();
        enc.write_function(&pkg.functions[0])
            .expect("encode function");
        enc.write_safety_contracts(&pkg.safety_contracts)
            .expect("encode safety contracts");
        enc.write_contract_boundary(ContractBoundary::Public);
        let bytes = enc.into_bytes();
        let mut dec = Decoder::new(&bytes);
        let decoded_fn = dec.read_function().expect("decode function");
        let decoded_safety = dec
            .read_safety_contracts()
            .expect("decode safety contracts");
        let decoded_boundary = dec
            .read_contract_boundary()
            .expect("decode contract boundary");
        dec.finish().unwrap();
        assert_eq!(decoded_fn, pkg.functions[0]);
        assert_eq!(decoded_fn.interface.outcomes, Some(outcomes));
        assert_eq!(decoded_boundary, ContractBoundary::Public);
        assert_eq!(decoded_safety.label(range), Some("disjoint"));
    }
}
