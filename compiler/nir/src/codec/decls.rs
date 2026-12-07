//! Binary encoding/decoding for NIR declaration structures (`Struct`, `Enum`,
//! `Newtype`, `Trait`, `Implementation`, `Static`, `type_aliases::Contract`,
//! and associated program metadata tables) used by `UpstreamDeclarationWorld`.
use super::{CodecError, CodecResult, Decoder, Encoder};
use crate::DeclarationParameter;
use crate::associated_initializers::AssociatedInitializer;
use crate::code_interfaces::{
    CodeFunctionSignature, CodeInput, ExpressionCodeInterface, MethodSignature,
    PatternCodeInterface,
};
use crate::contracts::ProgramContract;
use crate::enum_encoding;
use crate::newtypes::Newtype;
use crate::program::{
    AssociatedContract, ContractBoundary, DefinitionAttributes, Enum, Implementation,
    ImplementationPhases, LayoutAlignments, MatchPlans, MemberAttributes, MethodContract,
    OutcomeCase, OutcomeContract, PackedMode, ReachabilityTarget, ReflectionSpans, SafetyContracts,
    Static, Struct, Trait, TraitPhase, Variant, VariantShape, VolatileStorage,
};
use crate::type_aliases;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

impl Encoder {
    pub fn write_declaration_parameter(&mut self, param: &DeclarationParameter) {
        self.write_declaration_id(param.declaration);
        self.write_sort(param.sort);
    }

    pub fn write_packed_mode(&mut self, mode: PackedMode) {
        self.write_u8(match mode {
            PackedMode::None => 0,
            PackedMode::Byte => 1,
            PackedMode::Bit => 2,
        });
    }

    pub fn write_trait_phase(&mut self, phase: TraitPhase) {
        self.write_u8(match phase {
            TraitPhase::Runtime => 0,
            TraitPhase::Comptime => 1,
        });
    }

    pub fn write_implementation_phases(&mut self, phases: ImplementationPhases) {
        let bits = u8::from(phases.runtime) | (u8::from(phases.comptime) << 1);
        self.write_u8(bits);
    }

    pub fn write_contract_boundary(&mut self, boundary: ContractBoundary) {
        self.write_u8(match boundary {
            ContractBoundary::Private => 0,
            ContractBoundary::Public => 1,
            ContractBoundary::CaseDef => 2,
            ContractBoundary::TraitMethod => 3,
        });
    }

    pub fn write_outcome_case(&mut self, case: &OutcomeCase) -> CodecResult {
        self.write_option(case.label.as_ref(), |enc, label| {
            enc.write_str(label);
            Ok(())
        })?;
        self.write_option(case.condition.as_ref(), |enc, cond| enc.write_expr(cond))?;
        self.write_expr(&case.effect)?;
        self.write_source_range(case.source);
        Ok(())
    }

    pub fn write_outcome_contract(&mut self, outcomes: &OutcomeContract) -> CodecResult {
        match outcomes {
            OutcomeContract::Unconditional { effect, source } => {
                self.write_u8(0);
                self.write_expr(effect)?;
                self.write_source_range(*source);
                Ok(())
            }
            OutcomeContract::Conditional { cases, source } => {
                self.write_u8(1);
                self.write_slice(cases, |enc, c| enc.write_outcome_case(c))?;
                self.write_source_range(*source);
                Ok(())
            }
        }
    }

    pub fn write_reachability_target(&mut self, target: &ReachabilityTarget) -> CodecResult {
        self.write_expr(&target.view)?;
        self.write_source_range(target.source);
        Ok(())
    }

    pub fn write_program_contract(&mut self, contract: &ProgramContract) -> CodecResult {
        self.write_slice(&contract.preconditions, |enc, e| enc.write_expr(e))?;
        self.write_slice(&contract.postconditions, |enc, e| enc.write_expr(e))?;
        self.write_option(contract.outcomes.as_ref(), |enc, o| {
            enc.write_outcome_contract(o)
        })?;
        self.write_slice(&contract.result_reachability, |enc, t| {
            enc.write_reachability_target(t)
        })?;
        self.write_option(contract.result_binding.as_ref(), |enc, id| {
            enc.write_local_id(*id);
            Ok(())
        })?;
        self.write_slice(&contract.entry_snapshots, |enc, s| {
            enc.write_entry_snapshot(s);
            Ok(())
        })
    }

    pub fn write_expression_code_interface(
        &mut self,
        iface: &ExpressionCodeInterface,
    ) -> CodecResult {
        self.write_bool(iface.infer_context);
        self.write_usize(iface.context.len());
        for (&binding, ty) in &iface.context {
            self.write_local_id(binding);
            self.write_term(ty)?;
        }
        self.write_usize(iface.ports.len());
        for (name, &binding) in &iface.ports {
            self.write_str(name);
            self.write_local_id(binding);
        }
        self.write_usize(iface.defaults.len());
        for (&port, &actual) in &iface.defaults {
            self.write_local_id(port);
            self.write_local_id(actual);
        }
        self.write_term(&iface.result)
    }

    pub fn write_pattern_code_interface(&mut self, iface: &PatternCodeInterface) -> CodecResult {
        self.write_term(&iface.subject)?;
        self.write_usize(iface.outputs.len());
        for (name, ty) in &iface.outputs {
            self.write_str(name);
            self.write_term(ty)?;
        }
        Ok(())
    }

    pub fn write_code_input(&mut self, input: &CodeInput) -> CodecResult {
        match input {
            CodeInput::Data(ty) => {
                self.write_u8(0);
                self.write_term(ty)
            }
            CodeInput::Code(iface) => {
                self.write_u8(1);
                self.write_expression_code_interface(iface)
            }
            CodeInput::Pattern(iface) => {
                self.write_u8(2);
                self.write_pattern_code_interface(iface)
            }
        }
    }

    pub fn write_pattern_code(&mut self, code: &crate::code_values::PatternCode) -> CodecResult {
        self.write_term(&code.subject)?;
        self.write_usize(code.outputs.len());
        for (name, (id, ty)) in &code.outputs {
            self.write_str(name);
            self.write_local_id(*id);
            self.write_term(ty)?;
        }
        self.write_option(code.body.as_ref(), |enc, pat| enc.write_pattern(pat))
    }

    pub fn write_code_function_signature<O>(
        &mut self,
        sig: &CodeFunctionSignature<O>,
        write_output: impl FnOnce(&mut Self, &O) -> CodecResult,
    ) -> CodecResult {
        self.write_slice(&sig.clause_domains, |enc, ty| enc.write_term(ty))?;
        self.write_usize(sig.input_binders.len());
        for (&slot, param) in &sig.input_binders {
            self.write_usize(slot);
            self.write_declaration_parameter(param);
        }
        self.write_slice(&sig.inputs, |enc, (id, input)| {
            enc.write_local_id(*id);
            enc.write_code_input(input)
        })?;
        write_output(self, &sig.output)
    }

    pub fn write_method_signature(&mut self, sig: &MethodSignature) -> CodecResult {
        match sig {
            MethodSignature::Callable(ty) => {
                self.write_u8(0);
                self.write_term(ty)
            }
            MethodSignature::Generator(s) => {
                self.write_u8(1);
                self.write_code_function_signature(s, |enc, out| {
                    enc.write_expression_code_interface(out)
                })
            }
            MethodSignature::PatternGenerator(s) => {
                self.write_u8(2);
                self.write_code_function_signature(s, |enc, out| {
                    enc.write_pattern_code_interface(out)
                })
            }
            MethodSignature::DataConsumer(s) => {
                self.write_u8(3);
                self.write_code_function_signature(s, |enc, out| enc.write_term(out))
            }
        }
    }

    pub fn write_associated_contract(&mut self, assoc: &AssociatedContract) -> CodecResult {
        self.write_trait_phase(assoc.phase);
        self.write_declaration_id(assoc.declaration);
        self.write_str(&assoc.name);
        self.write_term(&assoc.ty)?;
        self.write_option(assoc.default.as_ref(), |enc, expr| enc.write_expr(expr))
    }

    pub fn write_method_contract(&mut self, method: &MethodContract) -> CodecResult {
        self.write_source_range(method.source);
        self.write_trait_phase(method.phase);
        let flags = u8::from(method.is_quote)
            | (u8::from(method.is_optional) << 1)
            | (u8::from(method.pure) << 2)
            | (u8::from(method.is_unsafe) << 3)
            | (u8::from(method.by_value_receiver) << 4)
            | (u8::from(method.by_reference_receiver) << 5)
            | (u8::from(method.is_spec) << 6);
        self.write_u8(flags);
        self.write_slice(&method.type_arguments, |enc, t| enc.write_term(t))?;
        self.write_slice(&method.type_parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_slice(&method.capabilities, |enc, c| {
            enc.write_trait_requirement(c)
        })?;
        self.write_program_contract(&method.program)?;
        self.write_slice(&method.parameter_bindings, |enc, id| {
            enc.write_local_id(*id);
            Ok(())
        })?;
        self.write_declaration_id(method.declaration);
        self.write_str(&method.name);
        self.write_method_signature(&method.signature)?;
        self.write_slice(&method.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_option(method.default.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })
    }

    pub fn write_trait(&mut self, tr: &Trait) -> CodecResult {
        self.write_bool(tr.comptime_only);
        self.write_slice(&tr.parameter_types, |enc, t| enc.write_term(t))?;
        self.write_slice(&tr.associated, |enc, a| enc.write_associated_contract(a))?;
        self.write_slice(&tr.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_slice(&tr.capabilities, |enc, c| enc.write_trait_requirement(c))?;
        self.write_slice(&tr.type_parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_declaration_id(tr.declaration);
        self.write_slice(&tr.parents, |enc, p| enc.write_interface_instance(p))?;
        self.write_declaration_id(tr.self_parameter);
        self.write_str(&tr.name);
        self.write_slice(&tr.methods, |enc, m| enc.write_method_contract(m))
    }

    pub fn write_implementation(&mut self, imp: &Implementation) -> CodecResult {
        self.write_implementation_phases(imp.phases);
        self.write_slice(&imp.parameter_types, |enc, t| enc.write_term(t))?;
        self.write_slice(&imp.associated, |enc, (id, expr)| {
            enc.write_declaration_id(*id);
            enc.write_expr(expr)
        })?;
        self.write_slice(&imp.associated_initializers, |enc, (id, init)| {
            enc.write_declaration_id(*id);
            enc.write_expr(init.expression())
        })?;
        self.write_slice(&imp.interface_arguments, |enc, t| enc.write_term(t))?;
        self.write_slice(&imp.capabilities, |enc, c| enc.write_trait_requirement(c))?;
        self.write_slice(&imp.type_parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_slice(&imp.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_declaration_id(imp.declaration);
        self.write_term(&imp.subject)?;
        self.write_option(imp.interface.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_slice(&imp.methods, |enc, (name, body)| {
            enc.write_str(name);
            enc.write_declaration_id(*body);
            Ok(())
        })
    }

    pub fn write_struct(&mut self, def: &Struct) -> CodecResult {
        self.write_slice(&def.parameter_types, |enc, t| enc.write_term(t))?;
        self.write_slice(&def.capabilities, |enc, c| enc.write_trait_requirement(c))?;
        self.write_slice(&def.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_slice(&def.type_parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_declaration_id(def.declaration);
        self.write_str(&def.name);
        self.write_slice(&def.fields, |enc, (name, ty)| {
            enc.write_str(name);
            enc.write_term(ty)
        })?;
        self.write_packed_mode(def.packed);
        Ok(())
    }

    pub fn write_enum(&mut self, def: &Enum) -> CodecResult {
        self.write_bool(def.is_intrinsic);
        self.write_slice(&def.parameter_types, |enc, t| enc.write_term(t))?;
        self.write_slice(&def.capabilities, |enc, c| enc.write_trait_requirement(c))?;
        self.write_slice(&def.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_slice(&def.type_parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_declaration_id(def.declaration);
        self.write_str(&def.name);
        self.write_slice(&def.variants, |enc, v| {
            enc.write_str(&v.name);
            match &v.shape {
                VariantShape::Unit => enc.write_u8(0),
                VariantShape::Tuple => enc.write_u8(1),
                VariantShape::Named(names) => {
                    enc.write_u8(2);
                    enc.write_slice(names, |enc, name| {
                        enc.write_str(name);
                        Ok(())
                    })?;
                }
            }
            enc.write_slice(&v.fields, |enc, ty| enc.write_term(ty))
        })?;
        self.write_slice(&def.groups, |enc, g| {
            enc.write_str(g);
            Ok(())
        })?;
        self.write_option(def.encoding.as_ref(), |enc, repr| {
            enc.write_option(repr.base_type.as_ref(), |enc, prim| {
                enc.write_primitive(*prim);
                Ok(())
            })?;
            enc.write_usize(repr.width());
            enc.write_slice(repr.variants(), |enc, v| {
                enc.write_str(v.name());
                enc.write_comptime_bitvec(v.fixed_mask());
                enc.write_comptime_bitvec(v.fixed_value());
                enc.write_slice(v.fields(), |enc, f| {
                    enc.write_str(&f.name);
                    enc.write_usize(f.start);
                    enc.write_usize(f.width);
                    Ok(())
                })
            })
        })?;
        self.write_option(def.symbol_encoding.as_ref(), |enc, repr| {
            enc.write_slice(repr.variants(), |enc, v| {
                enc.write_str(&v.name);
                enc.write_str(&v.value);
                Ok(())
            })
        })
    }

    pub fn write_newtype(&mut self, def: &Newtype) -> CodecResult {
        self.write_declaration_id(def.declaration);
        self.write_str(&def.name);
        self.write_slice(&def.type_parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_slice(&def.parameter_types, |enc, t| enc.write_term(t))?;
        self.write_usize(def.capture_count);
        self.write_slice(&def.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_slice(&def.capabilities, |enc, c| enc.write_trait_requirement(c))?;
        self.write_term(&def.representation)
    }

    pub fn write_alias_contract(&mut self, contract: &type_aliases::Contract) -> CodecResult {
        self.write_declaration_id(contract.declaration);
        self.write_slice(&contract.parameters, |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_slice(&contract.parameter_types, |enc, t| enc.write_term(t))?;
        self.write_slice(&contract.requirements, |enc, p| enc.write_type_predicate(p))?;
        self.write_slice(&contract.capabilities, |enc, c| {
            enc.write_trait_requirement(c)
        })
    }

    pub fn write_static(&mut self, def: &Static) -> CodecResult {
        self.write_declaration_id(def.declaration);
        self.write_str(&def.name);
        self.write_term(&def.ty)?;
        self.write_option(def.initializer.as_ref(), |enc, e| enc.write_expr(e))
    }

    pub fn write_definition_attributes(&mut self, attrs: &DefinitionAttributes) -> CodecResult {
        match attrs {
            DefinitionAttributes::Empty => {
                self.write_u8(0);
                Ok(())
            }
            DefinitionAttributes::Pending(ids) => {
                self.write_u8(1);
                self.write_usize(ids.len());
                for &id in ids.iter() {
                    self.write_declaration_id(id);
                }
                Ok(())
            }
            DefinitionAttributes::Frozen(map) => {
                self.write_u8(2);
                self.write_usize(map.len());
                for (&id, term) in map.iter() {
                    self.write_declaration_id(id);
                    self.write_term(term)?;
                }
                Ok(())
            }
        }
    }

    pub fn write_member_attributes(&mut self, attrs: &MemberAttributes) -> CodecResult {
        self.write_usize(attrs.struct_fields.len());
        for (&id, fields) in &attrs.struct_fields {
            self.write_declaration_id(id);
            self.write_usize(fields.len());
            for term in fields {
                self.write_term(term)?;
            }
        }
        self.write_usize(attrs.enum_variants.len());
        for (&id, variants) in &attrs.enum_variants {
            self.write_declaration_id(id);
            self.write_usize(variants.len());
            for term in variants {
                self.write_term(term)?;
            }
        }
        Ok(())
    }

    pub fn write_volatile_storage(&mut self, storage: &VolatileStorage) {
        self.write_usize(storage.declarations.len());
        for &id in &storage.declarations {
            self.write_declaration_id(id);
        }
        self.write_usize(storage.fields.len());
        for (&id, indices) in &storage.fields {
            self.write_declaration_id(id);
            self.write_usize(indices.len());
            for &idx in indices {
                self.write_usize(idx);
            }
        }
    }

    pub fn write_layout_alignments(&mut self, alignments: &LayoutAlignments) {
        self.write_usize(alignments.declarations.len());
        for (&id, &align) in &alignments.declarations {
            self.write_declaration_id(id);
            self.write_var_u64(align);
        }
        self.write_usize(alignments.fields.len());
        for (&(id, field), &align) in &alignments.fields {
            self.write_declaration_id(id);
            self.write_usize(field);
            self.write_var_u64(align);
        }
    }

    pub fn write_reflection_spans(&mut self, spans: &ReflectionSpans) {
        self.write_usize(spans.structs.len());
        for (&id, &range) in &spans.structs {
            self.write_declaration_id(id);
            self.write_source_range(range);
        }
        self.write_usize(spans.struct_fields.len());
        for (&id, ranges) in &spans.struct_fields {
            self.write_declaration_id(id);
            self.write_usize(ranges.len());
            for &r in ranges {
                self.write_source_range(r);
            }
        }
        self.write_usize(spans.record_fields.len());
        for (names, ranges) in &spans.record_fields {
            self.write_usize(names.len());
            for n in names {
                self.write_str(n);
            }
            self.write_usize(ranges.len());
            for &r in ranges {
                self.write_source_range(r);
            }
        }
        self.write_usize(spans.enums.len());
        for (&id, &range) in &spans.enums {
            self.write_declaration_id(id);
            self.write_source_range(range);
        }
        self.write_usize(spans.enum_variants.len());
        for (&id, ranges) in &spans.enum_variants {
            self.write_declaration_id(id);
            self.write_usize(ranges.len());
            for &r in ranges {
                self.write_source_range(r);
            }
        }
        self.write_usize(spans.enum_variant_fields.len());
        for (&id, variant_ranges) in &spans.enum_variant_fields {
            self.write_declaration_id(id);
            self.write_usize(variant_ranges.len());
            for ranges in variant_ranges {
                self.write_usize(ranges.len());
                for &r in ranges {
                    self.write_source_range(r);
                }
            }
        }
    }

    pub fn write_safety_contracts(&mut self, contracts: &SafetyContracts) -> CodecResult {
        self.write_usize(contracts.levels.len());
        for (&id, &level) in &contracts.levels {
            self.write_declaration_id(id);
            self.write_safety_level(level);
        }
        self.write_usize(contracts.decreases.len());
        for (&id, exprs) in &contracts.decreases {
            self.write_declaration_id(id);
            self.write_slice(exprs, |enc, e| enc.write_expr(e))?;
        }
        self.write_usize(contracts.predicate_roles.len());
        for (&range, &role) in &contracts.predicate_roles {
            self.write_source_range(range);
            self.write_predicate_role(role);
        }
        self.write_usize(contracts.predicate_labels.len());
        for (&range, label) in &contracts.predicate_labels {
            self.write_source_range(range);
            self.write_str(label);
        }
        Ok(())
    }

    pub fn write_match_plans(&mut self, plans: &MatchPlans) -> CodecResult {
        self.write_usize(plans.plans.len());
        for (&key, plan) in plans.plans.iter() {
            self.write_match_plan_key(key);
            self.write_match_plan(plan)?;
        }
        Ok(())
    }
}

impl Decoder<'_> {
    pub fn read_declaration_parameter(&mut self) -> CodecResult<DeclarationParameter> {
        let declaration = self.read_declaration_id()?;
        let sort = self.read_sort()?;
        Ok(DeclarationParameter { declaration, sort })
    }

    pub fn read_packed_mode(&mut self) -> CodecResult<PackedMode> {
        match self.read_u8()? {
            0 => Ok(PackedMode::None),
            1 => Ok(PackedMode::Byte),
            2 => Ok(PackedMode::Bit),
            tag => Err(CodecError::InvalidTag("PackedMode", u32::from(tag))),
        }
    }

    pub fn read_trait_phase(&mut self) -> CodecResult<TraitPhase> {
        match self.read_u8()? {
            0 => Ok(TraitPhase::Runtime),
            1 => Ok(TraitPhase::Comptime),
            tag => Err(CodecError::InvalidTag("TraitPhase", u32::from(tag))),
        }
    }

    pub fn read_implementation_phases(&mut self) -> CodecResult<ImplementationPhases> {
        let bits = self.read_u8()?;
        if (bits & !0x03) != 0 {
            return Err(CodecError::InvalidValue("ImplementationPhases"));
        }
        Ok(ImplementationPhases {
            runtime: (bits & 0x01) != 0,
            comptime: (bits & 0x02) != 0,
        })
    }

    pub fn read_contract_boundary(&mut self) -> CodecResult<ContractBoundary> {
        match self.read_u8()? {
            0 => Ok(ContractBoundary::Private),
            1 => Ok(ContractBoundary::Public),
            2 => Ok(ContractBoundary::CaseDef),
            3 => Ok(ContractBoundary::TraitMethod),
            tag => Err(CodecError::InvalidTag("ContractBoundary", u32::from(tag))),
        }
    }

    pub fn read_outcome_case(&mut self) -> CodecResult<OutcomeCase> {
        let label = self.read_option(|dec| dec.read_string())?;
        let condition = self.read_option(|dec| dec.read_expr())?;
        let effect = self.read_expr()?;
        let source = self.read_source_range()?;
        Ok(OutcomeCase {
            label,
            condition,
            effect,
            source,
        })
    }

    pub fn read_outcome_contract(&mut self) -> CodecResult<OutcomeContract> {
        match self.read_u8()? {
            0 => Ok(OutcomeContract::Unconditional {
                effect: self.read_expr()?,
                source: self.read_source_range()?,
            }),
            1 => Ok(OutcomeContract::Conditional {
                cases: self.read_vec(2, |dec| dec.read_outcome_case())?,
                source: self.read_source_range()?,
            }),
            tag => Err(CodecError::InvalidTag("OutcomeContract", u32::from(tag))),
        }
    }

    pub fn read_reachability_target(&mut self) -> CodecResult<ReachabilityTarget> {
        let view = self.read_expr()?;
        let source = self.read_source_range()?;
        Ok(ReachabilityTarget { view, source })
    }

    pub fn read_program_contract(&mut self) -> CodecResult<ProgramContract> {
        let preconditions = self.read_vec(1, |dec| dec.read_expr())?;
        let postconditions = self.read_vec(1, |dec| dec.read_expr())?;
        let outcomes = self.read_option(|dec| dec.read_outcome_contract())?;
        let result_reachability = self.read_vec(2, |dec| dec.read_reachability_target())?;
        let result_binding = self.read_option(|dec| dec.read_local_id())?;
        let entry_snapshots = self.read_vec(4, |dec| dec.read_entry_snapshot())?;
        Ok(ProgramContract {
            preconditions,
            postconditions,
            outcomes,
            result_reachability,
            result_binding,
            entry_snapshots,
        })
    }

    pub fn read_expression_code_interface(&mut self) -> CodecResult<ExpressionCodeInterface> {
        let infer_context = self.read_bool()?;
        let ctx_len = self.read_bounded_len(3)?;
        let mut context = BTreeMap::new();
        for _ in 0..ctx_len {
            let binding = self.read_local_id()?;
            let ty = self.read_term()?;
            context.insert(binding, ty);
        }
        let ports_len = self.read_bounded_len(3)?;
        let mut ports = BTreeMap::new();
        for _ in 0..ports_len {
            let name = self.read_string()?;
            let binding = self.read_local_id()?;
            ports.insert(name, binding);
        }
        let defaults_len = self.read_bounded_len(4)?;
        let mut defaults = BTreeMap::new();
        for _ in 0..defaults_len {
            let port = self.read_local_id()?;
            let actual = self.read_local_id()?;
            defaults.insert(port, actual);
        }
        let result = self.read_term()?;
        Ok(ExpressionCodeInterface {
            infer_context,
            context,
            ports,
            defaults,
            result,
        })
    }

    pub fn read_pattern_code_interface(&mut self) -> CodecResult<PatternCodeInterface> {
        let subject = self.read_term()?;
        let out_len = self.read_bounded_len(2)?;
        let mut outputs = BTreeMap::new();
        for _ in 0..out_len {
            let name = self.read_string()?;
            let ty = self.read_term()?;
            outputs.insert(name, ty);
        }
        Ok(PatternCodeInterface { subject, outputs })
    }

    pub fn read_code_input(&mut self) -> CodecResult<CodeInput> {
        match self.read_u8()? {
            0 => Ok(CodeInput::Data(self.read_term()?)),
            1 => Ok(CodeInput::Code(self.read_expression_code_interface()?)),
            2 => Ok(CodeInput::Pattern(self.read_pattern_code_interface()?)),
            tag => Err(CodecError::InvalidTag("CodeInput", u32::from(tag))),
        }
    }

    pub fn read_pattern_code(&mut self) -> CodecResult<crate::code_values::PatternCode> {
        let subject = self.read_term()?;
        let out_len = self.read_bounded_len(3)?;
        let mut outputs = BTreeMap::new();
        for _ in 0..out_len {
            let name = self.read_string()?;
            let id = self.read_local_id()?;
            let ty = self.read_term()?;
            outputs.insert(name, (id, ty));
        }
        let body = self.read_option(|dec| dec.read_pattern())?;
        Ok(crate::code_values::PatternCode {
            subject,
            outputs,
            body,
        })
    }

    pub fn read_code_function_signature<O>(
        &mut self,
        read_output: impl FnOnce(&mut Self) -> CodecResult<O>,
    ) -> CodecResult<CodeFunctionSignature<O>> {
        let clause_domains = self.read_vec(1, |dec| dec.read_term())?;
        let binders_len = self.read_bounded_len(3)?;
        let mut input_binders = BTreeMap::new();
        for _ in 0..binders_len {
            let slot = self.read_usize()?;
            let param = self.read_declaration_parameter()?;
            input_binders.insert(slot, param);
        }
        let inputs = self.read_vec(3, |dec| {
            let id = dec.read_local_id()?;
            let input = dec.read_code_input()?;
            Ok((id, input))
        })?;
        let output = read_output(self)?;
        Ok(CodeFunctionSignature {
            clause_domains,
            input_binders,
            inputs,
            output,
        })
    }

    pub fn read_method_signature(&mut self) -> CodecResult<MethodSignature> {
        match self.read_u8()? {
            0 => Ok(MethodSignature::Callable(self.read_term()?)),
            1 => Ok(MethodSignature::Generator(
                self.read_code_function_signature(|dec| dec.read_expression_code_interface())?,
            )),
            2 => Ok(MethodSignature::PatternGenerator(
                self.read_code_function_signature(|dec| dec.read_pattern_code_interface())?,
            )),
            3 => Ok(MethodSignature::DataConsumer(
                self.read_code_function_signature(|dec| dec.read_term())?,
            )),
            tag => Err(CodecError::InvalidTag("MethodSignature", u32::from(tag))),
        }
    }

    pub fn read_associated_contract(&mut self) -> CodecResult<AssociatedContract> {
        let phase = self.read_trait_phase()?;
        let declaration = self.read_declaration_id()?;
        let name = self.read_string()?;
        let ty = self.read_term()?;
        let default = self.read_option(|dec| dec.read_expr())?;
        Ok(AssociatedContract {
            phase,
            declaration,
            name,
            ty,
            default,
        })
    }

    pub fn read_method_contract(&mut self) -> CodecResult<MethodContract> {
        let source = self.read_source_range()?;
        let phase = self.read_trait_phase()?;
        let flags = self.read_u8()?;
        if (flags & !0x7f) != 0 {
            return Err(CodecError::InvalidValue("MethodContract flags"));
        }
        let type_arguments = self.read_vec(1, |dec| dec.read_term())?;
        let type_parameters = self.read_vec(2, |dec| dec.read_declaration_id())?;
        let capabilities = self.read_vec(2, |dec| dec.read_trait_requirement())?;
        let program = self.read_program_contract()?;
        let parameter_bindings = self.read_vec(2, |dec| dec.read_local_id())?;
        let declaration = self.read_declaration_id()?;
        let name = self.read_string()?;
        let signature = self.read_method_signature()?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let default = self.read_option(|dec| dec.read_declaration_id())?;
        Ok(MethodContract {
            source,
            phase,
            is_quote: (flags & 0x01) != 0,
            is_optional: (flags & 0x02) != 0,
            pure: (flags & 0x04) != 0,
            is_unsafe: (flags & 0x08) != 0,
            is_spec: (flags & 0x40) != 0,
            by_value_receiver: (flags & 0x10) != 0,
            by_reference_receiver: (flags & 0x20) != 0,
            type_arguments,
            type_parameters,
            capabilities,
            program,
            parameter_bindings,
            declaration,
            name,
            signature,
            requirements,
            default,
        })
    }

    pub fn read_trait(&mut self) -> CodecResult<Trait> {
        let comptime_only = self.read_bool()?;
        let parameter_types = self.read_vec(1, |dec| dec.read_term())?;
        let associated = self.read_vec(4, |dec| dec.read_associated_contract())?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let capabilities = self.read_vec(2, |dec| dec.read_trait_requirement())?;
        let type_parameters = self.read_vec(2, |dec| dec.read_declaration_id())?;
        let declaration = self.read_declaration_id()?;
        let parents = self.read_vec(2, |dec| dec.read_interface_instance())?;
        let self_parameter = self.read_declaration_id()?;
        let name = self.read_string()?;
        let methods = self.read_vec(8, |dec| dec.read_method_contract())?;
        Ok(Trait {
            comptime_only,
            parameter_types,
            associated,
            requirements,
            capabilities,
            type_parameters,
            declaration,
            parents,
            self_parameter,
            name,
            methods,
        })
    }

    pub fn read_implementation(&mut self) -> CodecResult<Implementation> {
        let phases = self.read_implementation_phases()?;
        let parameter_types = self.read_vec(1, |dec| dec.read_term())?;
        let associated = self.read_vec(3, |dec| {
            let id = dec.read_declaration_id()?;
            let expr = dec.read_expr()?;
            Ok((id, expr))
        })?;
        let associated_initializers = self.read_vec(3, |dec| {
            let id = dec.read_declaration_id()?;
            let expr = dec.read_expr()?;
            let mut fuel = 1_000_000usize;
            let init = AssociatedInitializer::new(expr, &mut fuel)
                .map_err(|_| CodecError::InvalidValue("AssociatedInitializer"))?;
            Ok((id, init))
        })?;
        let interface_arguments = self.read_vec(1, |dec| dec.read_term())?;
        let capabilities = self.read_vec(2, |dec| dec.read_trait_requirement())?;
        let type_parameters = self.read_vec(2, |dec| dec.read_declaration_id())?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let declaration = self.read_declaration_id()?;
        let subject = self.read_term()?;
        let interface = self.read_option(|dec| dec.read_declaration_id())?;
        let methods = self.read_vec(3, |dec| {
            let name = dec.read_string()?;
            let body = dec.read_declaration_id()?;
            Ok((name, body))
        })?;
        Ok(Implementation {
            phases,
            parameter_types,
            associated,
            associated_initializers,
            interface_arguments,
            capabilities,
            type_parameters,
            requirements,
            declaration,
            subject,
            interface,
            methods,
        })
    }

    pub fn read_struct(&mut self) -> CodecResult<Struct> {
        let parameter_types = self.read_vec(1, |dec| dec.read_term())?;
        let capabilities = self.read_vec(2, |dec| dec.read_trait_requirement())?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let type_parameters = self.read_vec(2, |dec| dec.read_declaration_id())?;
        let declaration = self.read_declaration_id()?;
        let name = self.read_string()?;
        let fields = self.read_vec(2, |dec| {
            let name = dec.read_string()?;
            let ty = dec.read_term()?;
            Ok((name, ty))
        })?;
        let packed = self.read_packed_mode()?;
        Ok(Struct {
            parameter_types,
            capabilities,
            requirements,
            type_parameters,
            declaration,
            name,
            fields,
            packed,
        })
    }

    pub fn read_enum(&mut self) -> CodecResult<Enum> {
        let is_intrinsic = self.read_bool()?;
        let parameter_types = self.read_vec(1, |dec| dec.read_term())?;
        let capabilities = self.read_vec(2, |dec| dec.read_trait_requirement())?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let type_parameters = self.read_vec(2, |dec| dec.read_declaration_id())?;
        let declaration = self.read_declaration_id()?;
        let name = self.read_string()?;
        let variants = self.read_vec(3, |dec| {
            let name = dec.read_string()?;
            let shape = match dec.read_u8()? {
                0 => VariantShape::Unit,
                1 => VariantShape::Tuple,
                2 => VariantShape::Named(dec.read_vec(1, |dec| dec.read_string())?),
                tag => return Err(CodecError::InvalidTag("VariantShape", u32::from(tag))),
            };
            let fields = dec.read_vec(1, |dec| dec.read_term())?;
            Ok(Variant {
                name,
                shape,
                fields,
            })
        })?;
        let groups = self.read_vec(1, |dec| dec.read_string())?;
        let encoding = self.read_option(|dec| {
            let base_type = dec.read_option(|dec| dec.read_primitive())?;
            let width = dec.read_usize()?;
            let mut budget = comptime_runtime::Budget {
                steps: 10_000_000,
                ..Default::default()
            };
            let enc_variants = dec.read_vec(4, |dec| {
                let vname = dec.read_string()?;
                let mask = dec.read_comptime_bitvec()?;
                let value = dec.read_comptime_bitvec()?;
                let fields = dec.read_vec(3, |dec| {
                    let fname = dec.read_string()?;
                    let start = dec.read_usize()?;
                    let fwidth = dec.read_usize()?;
                    Ok(enum_encoding::Field {
                        name: fname,
                        start,
                        width: fwidth,
                    })
                })?;
                enum_encoding::Variant::new(vname, mask, value, fields, &mut budget)
                    .map_err(|_| CodecError::InvalidValue("enum_encoding::Variant"))
            })?;
            let layout = enum_encoding::Layout::new(width, enc_variants, &mut budget)
                .map_err(|_| CodecError::InvalidValue("enum_encoding::Layout"))?;
            Ok(enum_encoding::Representation { base_type, layout })
        })?;
        let symbol_encoding = self.read_option(|dec| {
            let mut budget = comptime_runtime::Budget {
                steps: 10_000_000,
                ..Default::default()
            };
            let sym_variants = dec.read_vec(2, |dec| {
                let name = dec.read_string()?;
                let value = dec.read_string()?;
                Ok(enum_encoding::SymbolVariant { name, value })
            })?;
            enum_encoding::SymbolRepresentation::new(sym_variants, &mut budget)
                .map_err(|_| CodecError::InvalidValue("SymbolRepresentation"))
        })?;
        Ok(Enum {
            is_intrinsic,
            parameter_types,
            capabilities,
            requirements,
            type_parameters,
            declaration,
            name,
            variants,
            groups,
            encoding,
            symbol_encoding,
        })
    }

    pub fn read_newtype(&mut self) -> CodecResult<Newtype> {
        let declaration = self.read_declaration_id()?;
        let name = self.read_string()?;
        let type_parameters = self.read_vec(2, |dec| dec.read_declaration_id())?;
        let parameter_types = self.read_vec(1, |dec| dec.read_term())?;
        let capture_count = self.read_usize()?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let capabilities = self.read_vec(2, |dec| dec.read_trait_requirement())?;
        let representation = self.read_term()?;
        Ok(Newtype {
            declaration,
            name,
            type_parameters,
            parameter_types,
            capture_count,
            requirements,
            capabilities,
            representation,
        })
    }

    pub fn read_alias_contract(&mut self) -> CodecResult<type_aliases::Contract> {
        let declaration = self.read_declaration_id()?;
        let parameters = self.read_vec(2, |dec| dec.read_declaration_id())?;
        let parameter_types = self.read_vec(1, |dec| dec.read_term())?;
        let requirements = self.read_vec(1, |dec| dec.read_type_predicate())?;
        let capabilities = self.read_vec(2, |dec| dec.read_trait_requirement())?;
        Ok(type_aliases::Contract {
            declaration,
            parameters,
            parameter_types,
            requirements,
            capabilities,
        })
    }

    pub fn read_static(&mut self) -> CodecResult<Static> {
        let declaration = self.read_declaration_id()?;
        let name = self.read_string()?;
        let ty = self.read_term()?;
        let initializer = self.read_option(|dec| dec.read_expr())?;
        Ok(Static {
            declaration,
            name,
            ty,
            initializer,
        })
    }

    pub fn read_definition_attributes(&mut self) -> CodecResult<DefinitionAttributes> {
        match self.read_u8()? {
            0 => Ok(DefinitionAttributes::Empty),
            1 => {
                let len = self.read_bounded_len(2)?;
                let mut set = BTreeSet::new();
                for _ in 0..len {
                    set.insert(self.read_declaration_id()?);
                }
                Ok(DefinitionAttributes::Pending(Arc::new(set)))
            }
            2 => {
                let len = self.read_bounded_len(3)?;
                let mut map = BTreeMap::new();
                for _ in 0..len {
                    let id = self.read_declaration_id()?;
                    let term = Arc::new(self.read_term()?);
                    map.insert(id, term);
                }
                Ok(DefinitionAttributes::Frozen(Arc::new(map)))
            }
            tag => Err(CodecError::InvalidTag(
                "DefinitionAttributes",
                u32::from(tag),
            )),
        }
    }

    pub fn read_member_attributes(&mut self) -> CodecResult<MemberAttributes> {
        let sf_len = self.read_bounded_len(3)?;
        let mut struct_fields = BTreeMap::new();
        for _ in 0..sf_len {
            let id = self.read_declaration_id()?;
            let fields = self.read_vec(2, |dec| Ok(Arc::new(dec.read_term()?)))?;
            struct_fields.insert(id, fields);
        }
        let ev_len = self.read_bounded_len(3)?;
        let mut enum_variants = BTreeMap::new();
        for _ in 0..ev_len {
            let id = self.read_declaration_id()?;
            let variants = self.read_vec(2, |dec| Ok(Arc::new(dec.read_term()?)))?;
            enum_variants.insert(id, variants);
        }
        Ok(MemberAttributes {
            struct_fields,
            enum_variants,
        })
    }

    pub fn read_volatile_storage(&mut self) -> CodecResult<VolatileStorage> {
        let decl_len = self.read_bounded_len(2)?;
        let mut declarations = BTreeSet::new();
        for _ in 0..decl_len {
            declarations.insert(self.read_declaration_id()?);
        }
        let field_len = self.read_bounded_len(3)?;
        let mut fields = BTreeMap::new();
        for _ in 0..field_len {
            let id = self.read_declaration_id()?;
            let idx_len = self.read_bounded_len(1)?;
            let mut set = BTreeSet::new();
            for _ in 0..idx_len {
                set.insert(self.read_usize()?);
            }
            fields.insert(id, set);
        }
        Ok(VolatileStorage {
            declarations,
            fields,
        })
    }

    pub fn read_layout_alignments(&mut self) -> CodecResult<LayoutAlignments> {
        let decl_len = self.read_bounded_len(3)?;
        let mut declarations = BTreeMap::new();
        for _ in 0..decl_len {
            let id = self.read_declaration_id()?;
            let align = self.read_var_u64()?;
            declarations.insert(id, align);
        }
        let field_len = self.read_bounded_len(4)?;
        let mut fields = BTreeMap::new();
        for _ in 0..field_len {
            let id = self.read_declaration_id()?;
            let idx = self.read_usize()?;
            let align = self.read_var_u64()?;
            fields.insert((id, idx), align);
        }
        Ok(LayoutAlignments {
            declarations,
            fields,
        })
    }

    pub fn read_reflection_spans(&mut self) -> CodecResult<ReflectionSpans> {
        let structs_len = self.read_bounded_len(4)?;
        let mut structs = BTreeMap::new();
        for _ in 0..structs_len {
            let id = self.read_declaration_id()?;
            let range = self.read_source_range()?;
            structs.insert(id, range);
        }
        let sf_len = self.read_bounded_len(3)?;
        let mut struct_fields = BTreeMap::new();
        for _ in 0..sf_len {
            let id = self.read_declaration_id()?;
            let ranges = self.read_vec(2, |dec| dec.read_source_range())?;
            struct_fields.insert(id, ranges);
        }
        let rf_len = self.read_bounded_len(2)?;
        let mut record_fields = BTreeMap::new();
        for _ in 0..rf_len {
            let names = self.read_vec(1, |dec| dec.read_string())?;
            let ranges = self.read_vec(2, |dec| dec.read_source_range())?;
            record_fields.insert(names, ranges);
        }
        let enums_len = self.read_bounded_len(4)?;
        let mut enums = BTreeMap::new();
        for _ in 0..enums_len {
            let id = self.read_declaration_id()?;
            let range = self.read_source_range()?;
            enums.insert(id, range);
        }
        let ev_len = self.read_bounded_len(3)?;
        let mut enum_variants = BTreeMap::new();
        for _ in 0..ev_len {
            let id = self.read_declaration_id()?;
            let ranges = self.read_vec(2, |dec| dec.read_source_range())?;
            enum_variants.insert(id, ranges);
        }
        let evf_len = self.read_bounded_len(3)?;
        let mut enum_variant_fields = BTreeMap::new();
        for _ in 0..evf_len {
            let id = self.read_declaration_id()?;
            let v_ranges =
                self.read_vec(1, |dec| dec.read_vec(2, |dec| dec.read_source_range()))?;
            enum_variant_fields.insert(id, v_ranges);
        }
        Ok(ReflectionSpans {
            structs,
            struct_fields,
            record_fields,
            enums,
            enum_variants,
            enum_variant_fields,
        })
    }

    pub fn read_safety_contracts(&mut self) -> CodecResult<SafetyContracts> {
        let levels_len = self.read_bounded_len(3)?;
        let mut levels = BTreeMap::new();
        for _ in 0..levels_len {
            let id = self.read_declaration_id()?;
            let level = self.read_safety_level()?;
            levels.insert(id, level);
        }
        let dec_len = self.read_bounded_len(3)?;
        let mut decreases = BTreeMap::new();
        for _ in 0..dec_len {
            let id = self.read_declaration_id()?;
            let exprs = self.read_vec(1, |dec| dec.read_expr())?;
            decreases.insert(id, exprs);
        }
        let roles_len = self.read_bounded_len(3)?;
        let mut predicate_roles = BTreeMap::new();
        for _ in 0..roles_len {
            let range = self.read_source_range()?;
            let role = self.read_predicate_role()?;
            predicate_roles.insert(range, role);
        }
        let labels_len = self.read_bounded_len(3)?;
        let mut predicate_labels = BTreeMap::new();
        for _ in 0..labels_len {
            let range = self.read_source_range()?;
            let label = self.read_string()?;
            predicate_labels.insert(range, label);
        }
        Ok(SafetyContracts {
            levels,
            decreases,
            predicate_roles,
            predicate_labels,
        })
    }

    pub fn read_match_plans(&mut self) -> CodecResult<MatchPlans> {
        let len = self.read_bounded_len(3)?;
        let mut plans = MatchPlans::default();
        for _ in 0..len {
            let key = self.read_match_plan_key()?;
            let plan = self.read_match_plan()?;
            plans.insert(key, plan);
        }
        Ok(plans)
    }
}
