//! Binary codec for [`Term`], PTC type predicates, effect descriptors, and
//! comptime numeric scalars.

use super::{CodecError, CodecResult, Decoder, Encoder};
use crate::effects::{Abi, Operation as EffectOperation};
use crate::program::{InterfaceInstance, TraitRequirement, TypePredicate};
use crate::{
    AssociatedTypeCall, AssociatedTypeOrigin, AssociatedValueProjection, CodeExprType,
    CodePatternType, CompatibilityDomain, ComptimeCall, IntegerTerm, MatchDomain, MatchPattern,
    NominalKind, Parameter, Primitive, SlotSelector, Sort, Term, TraitMethodIdentity, TypeKind,
    TypeQualifier, Universe,
};
use std::sync::Arc;

impl Encoder {
    pub fn write_sort(&mut self, sort: Sort) {
        self.write_u8(match sort {
            Sort::Type => 0,
            Sort::ComptimeValue => 1,
            Sort::Runtime => 2,
        });
    }

    pub fn write_primitive(&mut self, primitive: Primitive) {
        match primitive {
            Primitive::BitVec(width) => {
                self.write_u8(0);
                self.write_usize(width);
            }
            Primitive::Type => self.write_u8(1),
            Primitive::Object => self.write_u8(2),
            Primitive::Bool => self.write_u8(3),
            Primitive::Char => self.write_u8(4),
            Primitive::Str => self.write_u8(5),
            Primitive::Symbol => self.write_u8(6),
            Primitive::Integer => self.write_u8(7),
            Primitive::Float => self.write_u8(8),
            Primitive::Unit => self.write_u8(9),
            Primitive::Void => self.write_u8(10),
            Primitive::Never => self.write_u8(11),
            Primitive::Continuation => self.write_u8(12),
            Primitive::I8 => self.write_u8(13),
            Primitive::I16 => self.write_u8(14),
            Primitive::I32 => self.write_u8(15),
            Primitive::I64 => self.write_u8(16),
            Primitive::I128 => self.write_u8(17),
            Primitive::U8 => self.write_u8(18),
            Primitive::U16 => self.write_u8(19),
            Primitive::U32 => self.write_u8(20),
            Primitive::U64 => self.write_u8(21),
            Primitive::U128 => self.write_u8(22),
            Primitive::Isize => self.write_u8(23),
            Primitive::Usize => self.write_u8(24),
            Primitive::F16 => self.write_u8(25),
            Primitive::Bf16 => self.write_u8(26),
            Primitive::F32 => self.write_u8(27),
            Primitive::F64 => self.write_u8(28),
            Primitive::MemoryView => self.write_u8(29),
            Primitive::MemoryEffect => self.write_u8(30),
        }
    }

    pub fn write_nominal_kind(&mut self, kind: NominalKind) {
        self.write_u8(match kind {
            NominalKind::Struct => 0,
            NominalKind::Enum => 1,
            NominalKind::Newtype => 2,
        });
    }

    pub fn write_type_kind(&mut self, kind: TypeKind) {
        match kind {
            TypeKind::Boolean => self.write_u8(0),
            TypeKind::Char => self.write_u8(1),
            TypeKind::Symbol => self.write_u8(2),
            TypeKind::Integer => self.write_u8(3),
            TypeKind::SignedInteger => self.write_u8(4),
            TypeKind::UnsignedInteger => self.write_u8(5),
            TypeKind::FloatingPoint => self.write_u8(6),
            TypeKind::Nominal(nk) => {
                self.write_u8(7);
                self.write_nominal_kind(nk);
            }
            TypeKind::Record => self.write_u8(8),
            TypeKind::Union => self.write_u8(9),
            TypeKind::Module => self.write_u8(10),
            TypeKind::Tuple => self.write_u8(11),
            TypeKind::Pointer => self.write_u8(12),
            TypeKind::Function => self.write_u8(13),
        }
    }

    pub fn write_effect_abi(&mut self, abi: Abi) {
        self.write_u8(match abi {
            Abi::Direct => 0,
            Abi::DirectPassing => 1,
            Abi::Capturing => 2,
            Abi::Async => 3,
        });
    }

    pub fn write_effect_operation(&mut self, op: &EffectOperation) -> CodecResult {
        self.write_declaration_id(op.declaration);
        self.write_slice(&op.arguments, |enc, t| enc.write_term(t))
    }

    pub fn write_integer_term(&mut self, term: &IntegerTerm) {
        let _ = self.write_option(term.variable.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        });
        self.write_i128(term.offset);
    }

    pub fn write_comptime_integer(&mut self, value: &comptime_runtime::Integer) {
        self.write_bool(value.is_negative());
        let limbs = value.limbs();
        self.write_usize(limbs.len());
        for &limb in limbs {
            self.write_u32(limb);
        }
    }

    pub fn write_comptime_bitvec(&mut self, bv: &comptime_runtime::bitvec::BitVec) {
        self.write_usize(bv.width());
        let words = bv.words();
        self.write_usize(words.len());
        for &word in words {
            self.write_u32(word);
        }
    }

    pub fn write_comptime_decimal(
        &mut self,
        value: &comptime_runtime::decimal::DecimalValue,
    ) -> CodecResult {
        let mut budget = comptime_runtime::Budget::default();
        let literal = value
            .to_literal(&mut budget)
            .map_err(|_| CodecError::LimitExceeded("DecimalValue literal budget"))?;
        self.write_str(&literal);
        Ok(())
    }

    pub fn write_interface_instance(&mut self, instance: &InterfaceInstance) -> CodecResult {
        self.write_declaration_id(instance.declaration);
        self.write_slice(&instance.arguments, |enc, t| enc.write_term(t))
    }

    pub fn write_trait_requirement(&mut self, req: &TraitRequirement) -> CodecResult {
        self.write_declaration_id(req.interface);
        self.write_term(&req.subject)?;
        self.write_slice(&req.interface_arguments, |enc, t| enc.write_term(t))
    }

    pub fn write_trait_method_identity(&mut self, id: &TraitMethodIdentity) -> CodecResult {
        self.write_interface_instance(&id.interface)?;
        self.write_term(&id.subject)?;
        self.write_declaration_id(id.member);
        self.write_slice(&id.method_arguments, |enc, t| enc.write_term(t))
    }

    pub fn write_universe(&mut self, universe: Universe) {
        self.write_u8(match universe {
            Universe::Comptime => 0,
            Universe::Runtime => 1,
            Universe::TypeLevel => 2,
        });
    }

    pub fn write_type_qualifier(&mut self, qualifier: TypeQualifier) {
        self.write_u8(match qualifier {
            TypeQualifier::Optional => 0,
            TypeQualifier::ErrorResult => 1,
            TypeQualifier::Effectful => 2,
            TypeQualifier::Closure => 3,
            TypeQualifier::Lifted => 4,
        });
    }

    pub fn write_slot_selector(&mut self, slot: &SlotSelector) {
        match slot {
            SlotSelector::Field(name) => {
                self.write_u8(0);
                self.write_str(name);
            }
            SlotSelector::Index(index) => {
                self.write_u8(1);
                self.write_usize(*index);
            }
            SlotSelector::Variant(name) => {
                self.write_u8(2);
                self.write_str(name);
            }
        }
    }

    pub fn write_match_domain(&mut self, domain: MatchDomain) {
        self.write_u8(match domain {
            MatchDomain::Type => 0,
            MatchDomain::Value => 1,
        });
    }

    pub fn write_compatibility_domain(&mut self, domain: CompatibilityDomain) {
        self.write_u8(match domain {
            CompatibilityDomain::Type => 0,
            CompatibilityDomain::Value => 1,
        });
    }

    pub fn write_match_pattern(&mut self, pat: &MatchPattern) -> CodecResult {
        self.with_depth(|enc| match pat {
            MatchPattern::Wild => {
                enc.write_u8(0);
                Ok(())
            }
            MatchPattern::Exact(term) => {
                enc.write_u8(1);
                enc.write_term(term)
            }
            MatchPattern::Head(decl) => {
                enc.write_u8(2);
                enc.write_declaration_id(*decl);
                Ok(())
            }
            MatchPattern::Tuple(items) => {
                enc.write_u8(3);
                enc.write_slice(items, |enc, p| enc.write_match_pattern(p))
            }
            MatchPattern::Or(items) => {
                enc.write_u8(4);
                enc.write_slice(items, |enc, p| enc.write_match_pattern(p))
            }
        })
    }

    pub fn write_type_predicate(&mut self, pred: &TypePredicate) -> CodecResult {
        self.with_depth(|enc| match pred {
            TypePredicate::Bool(v) => {
                enc.write_u8(0);
                enc.write_bool(*v);
                Ok(())
            }
            TypePredicate::Trait(req) => {
                enc.write_u8(1);
                enc.write_trait_requirement(req)
            }
            TypePredicate::Equal(a, b) => {
                enc.write_u8(2);
                enc.write_term(a)?;
                enc.write_term(b)
            }
            TypePredicate::IntLe(a, b) => {
                enc.write_u8(3);
                enc.write_integer_term(a);
                enc.write_integer_term(b);
                Ok(())
            }
            TypePredicate::Kind(ty, kind) => {
                enc.write_u8(4);
                enc.write_term(ty)?;
                enc.write_type_kind(*kind);
                Ok(())
            }
            TypePredicate::NotSized(ty) => {
                enc.write_u8(5);
                enc.write_term(ty)
            }
            TypePredicate::HasField { subject, field } => {
                enc.write_u8(6);
                enc.write_term(subject)?;
                enc.write_term(field)
            }
            TypePredicate::InUniverse(ty, universe) => {
                enc.write_u8(7);
                enc.write_term(ty)?;
                enc.write_universe(*universe);
                Ok(())
            }
            TypePredicate::Qualified(ty, qualifier) => {
                enc.write_u8(8);
                enc.write_term(ty)?;
                enc.write_type_qualifier(*qualifier);
                Ok(())
            }
            TypePredicate::HasSlot { subject, slot } => {
                enc.write_u8(9);
                enc.write_term(subject)?;
                enc.write_slot_selector(slot);
                Ok(())
            }
            TypePredicate::Matches {
                domain,
                subject,
                pattern,
            } => {
                enc.write_u8(10);
                enc.write_match_domain(*domain);
                enc.write_term(subject)?;
                enc.write_match_pattern(pattern)
            }
            TypePredicate::Compatible {
                domain,
                left,
                right,
            } => {
                enc.write_u8(11);
                enc.write_compatibility_domain(*domain);
                enc.write_term(left)?;
                enc.write_term(right)
            }
            TypePredicate::Subtype { sub, sup } => {
                enc.write_u8(12);
                enc.write_term(sub)?;
                enc.write_term(sup)
            }
            TypePredicate::BvUnsignedLe { left, right, width } => {
                enc.write_u8(13);
                enc.write_term(left)?;
                enc.write_term(right)?;
                enc.write_var_u32(*width);
                Ok(())
            }
            TypePredicate::BvSignedLe { left, right, width } => {
                enc.write_u8(14);
                enc.write_term(left)?;
                enc.write_term(right)?;
                enc.write_var_u32(*width);
                Ok(())
            }
            TypePredicate::HasHeadShape { subject, head } => {
                enc.write_u8(19);
                enc.write_term(subject)?;
                enc.write_declaration_id(*head);
                Ok(())
            }
            TypePredicate::IntCongruent {
                term,
                remainder,
                modulus,
            } => {
                enc.write_u8(20);
                enc.write_integer_term(term);
                enc.write_i128(*remainder);
                enc.write_i128(*modulus);
                Ok(())
            }
            TypePredicate::RowContains { kind, row, label } => {
                enc.write_u8(21);
                enc.write_u8(match kind {
                    crate::RowKind::Error => 0,
                    crate::RowKind::Effect => 1,
                });
                enc.write_term(row)?;
                match label {
                    crate::RowLabel::Error(ty) => {
                        enc.write_u8(0);
                        enc.write_term(ty)
                    }
                    crate::RowLabel::Effect(op) => {
                        enc.write_u8(1);
                        enc.write_effect_operation(op)
                    }
                }
            }
            TypePredicate::RowSubset { kind, left, right } => {
                enc.write_u8(22);
                enc.write_u8(match kind {
                    crate::RowKind::Error => 0,
                    crate::RowKind::Effect => 1,
                });
                enc.write_term(left)?;
                enc.write_term(right)
            }
            TypePredicate::RowDisjoint { kind, left, right } => {
                enc.write_u8(23);
                enc.write_u8(match kind {
                    crate::RowKind::Error => 0,
                    crate::RowKind::Effect => 1,
                });
                enc.write_term(left)?;
                enc.write_term(right)
            }
            TypePredicate::PredicateCall {
                definition,
                arguments,
            } => {
                enc.write_u8(15);
                enc.write_declaration_id(*definition);
                enc.write_slice(arguments, |enc, t| enc.write_term(t))
            }
            TypePredicate::Not(inner) => {
                enc.write_u8(16);
                enc.write_type_predicate(inner)
            }
            TypePredicate::And(parts) => {
                enc.write_u8(17);
                enc.write_slice(parts, |enc, p| enc.write_type_predicate(p))
            }
            TypePredicate::Or(parts) => {
                enc.write_u8(18);
                enc.write_slice(parts, |enc, p| enc.write_type_predicate(p))
            }
        })
    }

    pub fn write_term(&mut self, term: &Term) -> CodecResult {
        self.with_depth(|enc| match term {
            Term::Primitive(p) => {
                enc.write_u8(0);
                enc.write_primitive(*p);
                Ok(())
            }
            Term::ErrorResult { errors, result } => {
                enc.write_u8(1);
                enc.write_slice(errors, |enc, t| enc.write_term(t))?;
                enc.write_term(result)
            }
            Term::DeferredErrorResult { errors, result } => {
                enc.write_u8(2);
                enc.write_term(errors)?;
                enc.write_term(result)
            }
            Term::FieldType { subject, field } => {
                enc.write_u8(3);
                enc.write_term(subject)?;
                enc.write_term(field)
            }
            Term::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                enc.write_u8(4);
                enc.write_term(subject)?;
                enc.write_term(variant)?;
                enc.write_term(field)
            }
            Term::TupleAppend { tuple, element } => {
                enc.write_u8(5);
                enc.write_term(tuple)?;
                enc.write_term(element)
            }
            Term::Computation { effects, result } => {
                enc.write_u8(6);
                enc.write_slice(effects, |enc, op| enc.write_effect_operation(op))?;
                enc.write_term(result)
            }
            Term::AssociatedType {
                origin,
                arguments,
                subject,
            } => {
                enc.write_u8(7);
                enc.write_declaration_id(origin.interface);
                enc.write_declaration_id(origin.member);
                enc.write_slice(arguments, |enc, t| enc.write_term(t))?;
                enc.write_term(subject)
            }
            Term::AssociatedValue(proj) => {
                enc.write_u8(58);
                enc.write_declaration_id(proj.origin.interface);
                enc.write_declaration_id(proj.origin.member);
                enc.write_slice(&proj.arguments, |enc, t| enc.write_term(t))?;
                enc.write_term(&proj.subject)
            }
            Term::CodeExpr(code) => {
                enc.write_u8(59);
                enc.write_slice(&code.context, |enc, (name, ty)| {
                    enc.write_str(name);
                    enc.write_term(ty)
                })?;
                enc.write_term(&code.result)
            }
            Term::CodePattern(code) => {
                enc.write_u8(60);
                enc.write_term(&code.subject)?;
                enc.write_slice(&code.context, |enc, (name, ty)| {
                    enc.write_str(name);
                    enc.write_term(ty)
                })
            }
            Term::AssociatedTypeCall(call) => {
                enc.write_u8(8);
                enc.write_declaration_id(call.origin.interface);
                enc.write_declaration_id(call.origin.member);
                enc.write_slice(&call.arguments, |enc, t| enc.write_term(t))?;
                enc.write_term(&call.subject)?;
                enc.write_slice(&call.call_arguments, |enc, t| enc.write_term(t))
            }
            Term::ComptimeCall(call) => {
                enc.write_u8(9);
                enc.write_declaration_id(call.declaration);
                enc.write_slice(&call.type_arguments, |enc, t| enc.write_term(t))?;
                enc.write_slice(&call.arguments, |enc, t| enc.write_term(t))?;
                enc.write_term(&call.ty)
            }
            Term::Nominal {
                declaration,
                arguments,
            } => {
                enc.write_u8(10);
                enc.write_declaration_id(*declaration);
                enc.write_slice(arguments, |enc, t| enc.write_term(t))
            }
            Term::TraitObject {
                interface,
                arguments,
            } => {
                enc.write_u8(11);
                enc.write_declaration_id(*interface);
                enc.write_slice(arguments, |enc, t| enc.write_term(t))
            }
            Term::NormalForm {
                head,
                sort,
                arguments,
            } => {
                enc.write_u8(12);
                enc.write_declaration_id(*head);
                enc.write_sort(*sort);
                enc.write_slice(arguments, |enc, t| enc.write_term(t))
            }
            Term::ClosureContextType => {
                enc.write_u8(13);
                Ok(())
            }
            Term::EffectRowType => {
                enc.write_u8(14);
                Ok(())
            }
            Term::ErrorRowType => {
                enc.write_u8(15);
                Ok(())
            }
            Term::ReachabilityType => {
                enc.write_u8(16);
                Ok(())
            }
            Term::AnyType => {
                enc.write_u8(17);
                Ok(())
            }
            Term::ClosureContextValue(items) => {
                enc.write_u8(18);
                enc.write_slice(items, |enc, t| enc.write_term(t))
            }
            Term::ContextualClosure { context, signature } => {
                enc.write_u8(19);
                enc.write_term(context)?;
                enc.write_term(signature)
            }
            Term::Closure {
                environment,
                signature,
            } => {
                enc.write_u8(20);
                enc.write_slice(environment, |enc, t| enc.write_term(t))?;
                enc.write_term(signature)
            }
            Term::Tuple(items) => {
                enc.write_u8(21);
                enc.write_slice(items, |enc, t| enc.write_term(t))
            }
            Term::Record(fields) => {
                enc.write_u8(22);
                enc.write_slice(fields, |enc, (name, ty)| {
                    enc.write_str(name);
                    enc.write_term(ty)
                })
            }
            Term::TupleValue(items) => {
                enc.write_u8(23);
                enc.write_slice(items, |enc, t| enc.write_term(t))
            }
            Term::ListConcat { ty, parts } => {
                enc.write_u8(24);
                enc.write_term(ty)?;
                enc.write_slice(parts, |enc, t| enc.write_term(t))
            }
            Term::RecordValue(fields) => {
                enc.write_u8(25);
                enc.write_slice(fields, |enc, (name, val)| {
                    enc.write_str(name);
                    enc.write_term(val)
                })
            }
            Term::NominalValue {
                ty,
                variant,
                fields,
            } => {
                enc.write_u8(26);
                enc.write_term(ty)?;
                enc.write_option(variant.as_ref(), |enc, v| {
                    enc.write_var_u32(*v);
                    Ok(())
                })?;
                enc.write_slice(fields, |enc, t| enc.write_term(t))
            }
            Term::OptionalValue { ty, value } => {
                enc.write_u8(27);
                enc.write_term(ty)?;
                enc.write_option(value.as_deref(), |enc, v| enc.write_term(v))
            }
            Term::ErrorValue { ty, label, value } => {
                enc.write_u8(28);
                enc.write_term(ty)?;
                enc.write_option(label.as_deref(), |enc, l| enc.write_term(l))?;
                enc.write_term(value)
            }
            Term::Optional(inner) => {
                enc.write_u8(29);
                enc.write_term(inner)
            }
            Term::Pointer(inner) => {
                enc.write_u8(30);
                enc.write_term(inner)
            }
            Term::Lift(inner) => {
                enc.write_u8(31);
                enc.write_term(inner)
            }
            Term::ComptimeFunction(inner) => {
                enc.write_u8(32);
                enc.write_term(inner)
            }
            Term::NormalFormFunction(inner, collected) => {
                enc.write_u8(33);
                enc.write_term(inner)?;
                enc.write_option(collected.as_ref(), |enc, idx| {
                    enc.write_usize(*idx);
                    Ok(())
                })
            }
            Term::UnsafeFunction(inner) => {
                enc.write_u8(34);
                enc.write_term(inner)
            }
            Term::PureFunction(inner) => {
                enc.write_u8(35);
                enc.write_term(inner)
            }
            Term::Function { parameters, result } => {
                enc.write_u8(36);
                enc.write_slice(parameters, |enc, param| {
                    enc.write_sort(param.sort);
                    enc.write_term(&param.ty)
                })?;
                enc.write_term(result)
            }
            Term::Hole { index, sort } => {
                enc.write_u8(37);
                enc.write_usize(*index);
                enc.write_sort(*sort);
                Ok(())
            }
            Term::Bound { depth, index, sort } => {
                enc.write_u8(38);
                enc.write_var_u32(*depth);
                enc.write_usize(*index);
                enc.write_sort(*sort);
                Ok(())
            }
            Term::Rigid { declaration, sort } => {
                enc.write_u8(39);
                enc.write_declaration_id(*declaration);
                enc.write_sort(*sort);
                Ok(())
            }
            Term::Runtime(id) => {
                enc.write_u8(40);
                enc.write_runtime_id(*id);
                Ok(())
            }
            Term::RuntimeField { base, index } => {
                enc.write_u8(41);
                enc.write_term(base)?;
                enc.write_usize(*index);
                Ok(())
            }
            Term::Unit => {
                enc.write_u8(42);
                Ok(())
            }
            Term::Bool(v) => {
                enc.write_u8(43);
                enc.write_bool(*v);
                Ok(())
            }
            Term::Char(c) => {
                enc.write_u8(44);
                enc.write_char(*c);
                Ok(())
            }
            Term::BitVec(bv) => {
                enc.write_u8(45);
                enc.write_comptime_bitvec(bv);
                Ok(())
            }
            Term::Float16(bits) => {
                enc.write_u8(46);
                enc.write_u16(*bits);
                Ok(())
            }
            Term::BFloat16(bits) => {
                enc.write_u8(47);
                enc.write_u16(*bits);
                Ok(())
            }
            Term::Float32(bits) => {
                enc.write_u8(48);
                enc.write_u32(*bits);
                Ok(())
            }
            Term::Float64(bits) => {
                enc.write_u8(49);
                enc.write_u64(*bits);
                Ok(())
            }
            Term::String(s) => {
                enc.write_u8(50);
                enc.write_str(s);
                Ok(())
            }
            Term::Symbol(s) => {
                enc.write_u8(51);
                enc.write_str(s);
                Ok(())
            }
            Term::MethodValue(method) => {
                enc.write_u8(52);
                enc.write_trait_method_identity(method)
            }
            Term::FunctionValue {
                declaration,
                arguments,
            } => {
                enc.write_u8(53);
                enc.write_declaration_id(*declaration);
                enc.write_slice(arguments, |enc, t| enc.write_term(t))
            }
            Term::ClosureSnapshot { factory, arguments } => {
                enc.write_u8(54);
                enc.write_declaration_id(*factory);
                enc.write_slice(arguments, |enc, t| enc.write_term(t))
            }
            Term::ClosureValue { ty, body, captures } => {
                enc.write_u8(55);
                enc.write_term(ty)?;
                enc.write_str(body);
                enc.write_slice(captures, |enc, t| enc.write_term(t))
            }
            Term::Integer(int) => {
                enc.write_u8(56);
                enc.write_comptime_integer(int);
                Ok(())
            }
            Term::Float(dec) => {
                enc.write_u8(57);
                enc.write_comptime_decimal(dec)
            }
            Term::Value { .. } => Err(CodecError::Unserializable("Term::Value")),
        })
    }
}

impl<'a> Decoder<'a> {
    pub fn read_sort(&mut self) -> CodecResult<Sort> {
        match self.read_u8()? {
            0 => Ok(Sort::Type),
            1 => Ok(Sort::ComptimeValue),
            2 => Ok(Sort::Runtime),
            tag => Err(CodecError::InvalidTag("Sort", u32::from(tag))),
        }
    }

    pub fn read_primitive(&mut self) -> CodecResult<Primitive> {
        Ok(match self.read_u8()? {
            0 => Primitive::BitVec(self.read_usize()?),
            1 => Primitive::Type,
            2 => Primitive::Object,
            3 => Primitive::Bool,
            4 => Primitive::Char,
            5 => Primitive::Str,
            6 => Primitive::Symbol,
            7 => Primitive::Integer,
            8 => Primitive::Float,
            9 => Primitive::Unit,
            10 => Primitive::Void,
            11 => Primitive::Never,
            12 => Primitive::Continuation,
            13 => Primitive::I8,
            14 => Primitive::I16,
            15 => Primitive::I32,
            16 => Primitive::I64,
            17 => Primitive::I128,
            18 => Primitive::U8,
            19 => Primitive::U16,
            20 => Primitive::U32,
            21 => Primitive::U64,
            22 => Primitive::U128,
            23 => Primitive::Isize,
            24 => Primitive::Usize,
            25 => Primitive::F16,
            26 => Primitive::Bf16,
            27 => Primitive::F32,
            28 => Primitive::F64,
            29 => Primitive::MemoryView,
            30 => Primitive::MemoryEffect,
            tag => return Err(CodecError::InvalidTag("Primitive", u32::from(tag))),
        })
    }

    pub fn read_nominal_kind(&mut self) -> CodecResult<NominalKind> {
        match self.read_u8()? {
            0 => Ok(NominalKind::Struct),
            1 => Ok(NominalKind::Enum),
            2 => Ok(NominalKind::Newtype),
            tag => Err(CodecError::InvalidTag("NominalKind", u32::from(tag))),
        }
    }

    pub fn read_type_kind(&mut self) -> CodecResult<TypeKind> {
        Ok(match self.read_u8()? {
            0 => TypeKind::Boolean,
            1 => TypeKind::Char,
            2 => TypeKind::Symbol,
            3 => TypeKind::Integer,
            4 => TypeKind::SignedInteger,
            5 => TypeKind::UnsignedInteger,
            6 => TypeKind::FloatingPoint,
            7 => TypeKind::Nominal(self.read_nominal_kind()?),
            8 => TypeKind::Record,
            9 => TypeKind::Union,
            10 => TypeKind::Module,
            11 => TypeKind::Tuple,
            12 => TypeKind::Pointer,
            13 => TypeKind::Function,
            tag => return Err(CodecError::InvalidTag("TypeKind", u32::from(tag))),
        })
    }

    pub fn read_effect_abi(&mut self) -> CodecResult<Abi> {
        match self.read_u8()? {
            0 => Ok(Abi::Direct),
            1 => Ok(Abi::DirectPassing),
            2 => Ok(Abi::Capturing),
            3 => Ok(Abi::Async),
            tag => Err(CodecError::InvalidTag("effects::Abi", u32::from(tag))),
        }
    }

    pub fn read_effect_operation(&mut self) -> CodecResult<EffectOperation> {
        Ok(EffectOperation {
            declaration: self.read_declaration_id()?,
            arguments: self.read_vec(1, |dec| dec.read_term())?,
        })
    }

    pub fn read_integer_term(&mut self) -> CodecResult<IntegerTerm> {
        Ok(IntegerTerm {
            variable: self.read_option(|dec| dec.read_declaration_id())?,
            offset: self.read_i128()?,
        })
    }

    pub fn read_comptime_integer(&mut self) -> CodecResult<comptime_runtime::Integer> {
        let negative = self.read_bool()?;
        let limbs = self.read_vec(4, |dec| dec.read_u32())?;
        Ok(comptime_runtime::Integer::from_sign_and_limbs(
            negative, limbs,
        ))
    }

    pub fn read_comptime_bitvec(&mut self) -> CodecResult<comptime_runtime::bitvec::BitVec> {
        let width = self.read_usize()?;
        let words = self.read_vec(4, |dec| dec.read_u32())?;
        let mut budget = comptime_runtime::Budget::default();
        comptime_runtime::bitvec::BitVec::from_words(width, &words, &mut budget)
            .map_err(|_| CodecError::InvalidValue("BitVec words"))
    }

    pub fn read_comptime_decimal(
        &mut self,
    ) -> CodecResult<comptime_runtime::decimal::DecimalValue> {
        let literal = self.read_str()?;
        let mut budget = comptime_runtime::Budget::default();
        comptime_runtime::decimal::DecimalValue::parse_literal(literal, &mut budget)
            .map_err(|_| CodecError::InvalidValue("DecimalValue literal"))
    }

    pub fn read_interface_instance(&mut self) -> CodecResult<InterfaceInstance> {
        Ok(InterfaceInstance {
            declaration: self.read_declaration_id()?,
            arguments: self.read_vec(1, |dec| dec.read_term())?,
        })
    }

    pub fn read_trait_requirement(&mut self) -> CodecResult<TraitRequirement> {
        let interface = self.read_declaration_id()?;
        let subject = self.read_term()?;
        let interface_arguments = self.read_vec(1, |dec| dec.read_term())?;
        Ok(TraitRequirement {
            interface_arguments,
            subject,
            interface,
        })
    }

    pub fn read_trait_method_identity(&mut self) -> CodecResult<TraitMethodIdentity> {
        Ok(TraitMethodIdentity {
            interface: self.read_interface_instance()?,
            subject: self.read_term()?,
            member: self.read_declaration_id()?,
            method_arguments: self.read_vec(1, |dec| dec.read_term())?,
        })
    }

    pub fn read_universe(&mut self) -> CodecResult<Universe> {
        match self.read_u8()? {
            0 => Ok(Universe::Comptime),
            1 => Ok(Universe::Runtime),
            2 => Ok(Universe::TypeLevel),
            tag => Err(CodecError::InvalidTag("Universe", u32::from(tag))),
        }
    }

    pub fn read_type_qualifier(&mut self) -> CodecResult<TypeQualifier> {
        match self.read_u8()? {
            0 => Ok(TypeQualifier::Optional),
            1 => Ok(TypeQualifier::ErrorResult),
            2 => Ok(TypeQualifier::Effectful),
            3 => Ok(TypeQualifier::Closure),
            4 => Ok(TypeQualifier::Lifted),
            tag => Err(CodecError::InvalidTag("TypeQualifier", u32::from(tag))),
        }
    }

    pub fn read_slot_selector(&mut self) -> CodecResult<SlotSelector> {
        match self.read_u8()? {
            0 => Ok(SlotSelector::Field(Arc::from(self.read_str()?))),
            1 => Ok(SlotSelector::Index(self.read_usize()?)),
            2 => Ok(SlotSelector::Variant(Arc::from(self.read_str()?))),
            tag => Err(CodecError::InvalidTag("SlotSelector", u32::from(tag))),
        }
    }

    pub fn read_match_domain(&mut self) -> CodecResult<MatchDomain> {
        match self.read_u8()? {
            0 => Ok(MatchDomain::Type),
            1 => Ok(MatchDomain::Value),
            tag => Err(CodecError::InvalidTag("MatchDomain", u32::from(tag))),
        }
    }

    pub fn read_compatibility_domain(&mut self) -> CodecResult<CompatibilityDomain> {
        match self.read_u8()? {
            0 => Ok(CompatibilityDomain::Type),
            1 => Ok(CompatibilityDomain::Value),
            tag => Err(CodecError::InvalidTag(
                "CompatibilityDomain",
                u32::from(tag),
            )),
        }
    }

    pub fn read_match_pattern(&mut self) -> CodecResult<MatchPattern> {
        self.with_depth(|dec| match dec.read_u8()? {
            0 => Ok(MatchPattern::Wild),
            1 => Ok(MatchPattern::Exact(dec.read_term()?)),
            2 => Ok(MatchPattern::Head(dec.read_declaration_id()?)),
            3 => Ok(MatchPattern::Tuple(
                dec.read_vec(1, |dec| dec.read_match_pattern())?,
            )),
            4 => Ok(MatchPattern::Or(
                dec.read_vec(1, |dec| dec.read_match_pattern())?,
            )),
            tag => Err(CodecError::InvalidTag("MatchPattern", u32::from(tag))),
        })
    }

    pub fn read_type_predicate(&mut self) -> CodecResult<TypePredicate> {
        self.with_depth(|dec| match dec.read_u8()? {
            0 => Ok(TypePredicate::Bool(dec.read_bool()?)),
            1 => Ok(TypePredicate::Trait(dec.read_trait_requirement()?)),
            2 => Ok(TypePredicate::Equal(dec.read_term()?, dec.read_term()?)),
            3 => Ok(TypePredicate::IntLe(
                dec.read_integer_term()?,
                dec.read_integer_term()?,
            )),
            4 => Ok(TypePredicate::Kind(dec.read_term()?, dec.read_type_kind()?)),
            5 => Ok(TypePredicate::NotSized(dec.read_term()?)),
            6 => Ok(TypePredicate::HasField {
                subject: dec.read_term()?,
                field: dec.read_term()?,
            }),
            7 => Ok(TypePredicate::InUniverse(
                dec.read_term()?,
                dec.read_universe()?,
            )),
            8 => Ok(TypePredicate::Qualified(
                dec.read_term()?,
                dec.read_type_qualifier()?,
            )),
            9 => Ok(TypePredicate::HasSlot {
                subject: dec.read_term()?,
                slot: dec.read_slot_selector()?,
            }),
            10 => Ok(TypePredicate::Matches {
                domain: dec.read_match_domain()?,
                subject: dec.read_term()?,
                pattern: dec.read_match_pattern()?,
            }),
            11 => Ok(TypePredicate::Compatible {
                domain: dec.read_compatibility_domain()?,
                left: dec.read_term()?,
                right: dec.read_term()?,
            }),
            12 => Ok(TypePredicate::Subtype {
                sub: dec.read_term()?,
                sup: dec.read_term()?,
            }),
            13 => Ok(TypePredicate::BvUnsignedLe {
                left: dec.read_term()?,
                right: dec.read_term()?,
                width: dec.read_var_u32()?,
            }),
            14 => Ok(TypePredicate::BvSignedLe {
                left: dec.read_term()?,
                right: dec.read_term()?,
                width: dec.read_var_u32()?,
            }),
            15 => Ok(TypePredicate::PredicateCall {
                definition: dec.read_declaration_id()?,
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            16 => Ok(TypePredicate::Not(Box::new(dec.read_type_predicate()?))),
            17 => Ok(TypePredicate::And(
                dec.read_vec(1, |dec| dec.read_type_predicate())?,
            )),
            18 => Ok(TypePredicate::Or(
                dec.read_vec(1, |dec| dec.read_type_predicate())?,
            )),
            19 => Ok(TypePredicate::HasHeadShape {
                subject: dec.read_term()?,
                head: dec.read_declaration_id()?,
            }),
            20 => Ok(TypePredicate::IntCongruent {
                term: dec.read_integer_term()?,
                remainder: dec.read_i128()?,
                modulus: dec.read_i128()?,
            }),
            21 => {
                let kind = match dec.read_u8()? {
                    0 => crate::RowKind::Error,
                    1 => crate::RowKind::Effect,
                    tag => return Err(CodecError::InvalidTag("RowKind", u32::from(tag))),
                };
                let row = dec.read_term()?;
                let label = match dec.read_u8()? {
                    0 => crate::RowLabel::Error(dec.read_term()?),
                    1 => crate::RowLabel::Effect(dec.read_effect_operation()?),
                    tag => return Err(CodecError::InvalidTag("RowLabel", u32::from(tag))),
                };
                Ok(TypePredicate::RowContains { kind, row, label })
            }
            22 => {
                let kind = match dec.read_u8()? {
                    0 => crate::RowKind::Error,
                    1 => crate::RowKind::Effect,
                    tag => return Err(CodecError::InvalidTag("RowKind", u32::from(tag))),
                };
                Ok(TypePredicate::RowSubset {
                    kind,
                    left: dec.read_term()?,
                    right: dec.read_term()?,
                })
            }
            23 => {
                let kind = match dec.read_u8()? {
                    0 => crate::RowKind::Error,
                    1 => crate::RowKind::Effect,
                    tag => return Err(CodecError::InvalidTag("RowKind", u32::from(tag))),
                };
                Ok(TypePredicate::RowDisjoint {
                    kind,
                    left: dec.read_term()?,
                    right: dec.read_term()?,
                })
            }
            tag => Err(CodecError::InvalidTag("TypePredicate", u32::from(tag))),
        })
    }

    pub fn read_term(&mut self) -> CodecResult<Term> {
        self.with_depth(|dec| match dec.read_u8()? {
            0 => Ok(Term::Primitive(dec.read_primitive()?)),
            1 => Ok(Term::ErrorResult {
                errors: dec.read_vec(1, |dec| dec.read_term())?,
                result: Box::new(dec.read_term()?),
            }),
            2 => Ok(Term::DeferredErrorResult {
                errors: Box::new(dec.read_term()?),
                result: Box::new(dec.read_term()?),
            }),
            3 => Ok(Term::FieldType {
                subject: Box::new(dec.read_term()?),
                field: Box::new(dec.read_term()?),
            }),
            4 => Ok(Term::VariantFieldType {
                subject: Box::new(dec.read_term()?),
                variant: Box::new(dec.read_term()?),
                field: Box::new(dec.read_term()?),
            }),
            5 => Ok(Term::TupleAppend {
                tuple: Box::new(dec.read_term()?),
                element: Box::new(dec.read_term()?),
            }),
            6 => Ok(Term::Computation {
                effects: dec.read_vec(1, |dec| dec.read_effect_operation())?,
                result: Box::new(dec.read_term()?),
            }),
            7 => Ok(Term::AssociatedType {
                origin: Box::new(AssociatedTypeOrigin {
                    interface: dec.read_declaration_id()?,
                    member: dec.read_declaration_id()?,
                }),
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
                subject: Box::new(dec.read_term()?),
            }),
            8 => Ok(Term::AssociatedTypeCall(Box::new(AssociatedTypeCall {
                origin: AssociatedTypeOrigin {
                    interface: dec.read_declaration_id()?,
                    member: dec.read_declaration_id()?,
                },
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
                subject: dec.read_term()?,
                call_arguments: dec.read_vec(1, |dec| dec.read_term())?,
            }))),
            9 => Ok(Term::ComptimeCall(Box::new(ComptimeCall {
                declaration: dec.read_declaration_id()?,
                type_arguments: dec.read_vec(1, |dec| dec.read_term())?,
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
                ty: dec.read_term()?,
            }))),
            10 => Ok(Term::Nominal {
                declaration: dec.read_declaration_id()?,
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            11 => Ok(Term::TraitObject {
                interface: dec.read_declaration_id()?,
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            12 => Ok(Term::NormalForm {
                head: dec.read_declaration_id()?,
                sort: dec.read_sort()?,
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            13 => Ok(Term::ClosureContextType),
            14 => Ok(Term::EffectRowType),
            15 => Ok(Term::ErrorRowType),
            16 => Ok(Term::ReachabilityType),
            17 => Ok(Term::AnyType),
            18 => Ok(Term::ClosureContextValue(
                dec.read_vec(1, |dec| dec.read_term())?,
            )),
            19 => Ok(Term::ContextualClosure {
                context: Box::new(dec.read_term()?),
                signature: Box::new(dec.read_term()?),
            }),
            20 => Ok(Term::Closure {
                environment: dec.read_vec(1, |dec| dec.read_term())?,
                signature: Box::new(dec.read_term()?),
            }),
            21 => Ok(Term::Tuple(dec.read_vec(1, |dec| dec.read_term())?)),
            22 => {
                Ok(Term::Record(dec.read_vec(2, |dec| {
                    Ok((dec.read_string()?, dec.read_term()?))
                })?))
            }
            23 => Ok(Term::TupleValue(dec.read_vec(1, |dec| dec.read_term())?)),
            24 => Ok(Term::ListConcat {
                ty: Box::new(dec.read_term()?),
                parts: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            25 => {
                Ok(Term::RecordValue(dec.read_vec(2, |dec| {
                    Ok((dec.read_string()?, dec.read_term()?))
                })?))
            }
            26 => Ok(Term::NominalValue {
                ty: Box::new(dec.read_term()?),
                variant: dec.read_option(|dec| dec.read_var_u32())?,
                fields: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            27 => Ok(Term::OptionalValue {
                ty: Box::new(dec.read_term()?),
                value: dec.read_option(|dec| Ok(Box::new(dec.read_term()?)))?,
            }),
            28 => Ok(Term::ErrorValue {
                ty: Box::new(dec.read_term()?),
                label: dec.read_option(|dec| Ok(Box::new(dec.read_term()?)))?,
                value: Box::new(dec.read_term()?),
            }),
            29 => Ok(Term::Optional(Box::new(dec.read_term()?))),
            30 => Ok(Term::Pointer(Box::new(dec.read_term()?))),
            31 => Ok(Term::Lift(Box::new(dec.read_term()?))),
            32 => Ok(Term::ComptimeFunction(Box::new(dec.read_term()?))),
            33 => Ok(Term::NormalFormFunction(
                Box::new(dec.read_term()?),
                dec.read_option(|dec| dec.read_usize())?,
            )),
            34 => Ok(Term::UnsafeFunction(Box::new(dec.read_term()?))),
            35 => Ok(Term::PureFunction(Box::new(dec.read_term()?))),
            36 => Ok(Term::Function {
                parameters: dec.read_vec(2, |dec| {
                    Ok(Parameter {
                        sort: dec.read_sort()?,
                        ty: dec.read_term()?,
                    })
                })?,
                result: Box::new(dec.read_term()?),
            }),
            37 => Ok(Term::Hole {
                index: dec.read_usize()?,
                sort: dec.read_sort()?,
            }),
            38 => Ok(Term::Bound {
                depth: dec.read_var_u32()?,
                index: dec.read_usize()?,
                sort: dec.read_sort()?,
            }),
            39 => Ok(Term::Rigid {
                declaration: dec.read_declaration_id()?,
                sort: dec.read_sort()?,
            }),
            40 => Ok(Term::Runtime(dec.read_runtime_id()?)),
            41 => Ok(Term::RuntimeField {
                base: Box::new(dec.read_term()?),
                index: dec.read_usize()?,
            }),
            42 => Ok(Term::Unit),
            43 => Ok(Term::Bool(dec.read_bool()?)),
            44 => Ok(Term::Char(dec.read_char()?)),
            45 => Ok(Term::BitVec(dec.read_comptime_bitvec()?)),
            46 => Ok(Term::Float16(dec.read_u16()?)),
            47 => Ok(Term::BFloat16(dec.read_u16()?)),
            48 => Ok(Term::Float32(dec.read_u32()?)),
            49 => Ok(Term::Float64(dec.read_u64()?)),
            50 => Ok(Term::String(Arc::from(dec.read_str()?))),
            51 => Ok(Term::Symbol(Arc::from(dec.read_str()?))),
            52 => Ok(Term::MethodValue(Box::new(
                dec.read_trait_method_identity()?,
            ))),
            53 => Ok(Term::FunctionValue {
                declaration: dec.read_declaration_id()?,
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            54 => Ok(Term::ClosureSnapshot {
                factory: dec.read_declaration_id()?,
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            55 => Ok(Term::ClosureValue {
                ty: Box::new(dec.read_term()?),
                body: Arc::from(dec.read_str()?),
                captures: dec.read_vec(1, |dec| dec.read_term())?,
            }),
            56 => Ok(Term::Integer(dec.read_comptime_integer()?)),
            57 => Ok(Term::Float(dec.read_comptime_decimal()?)),
            58 => Ok(Term::AssociatedValue(Box::new(AssociatedValueProjection {
                origin: AssociatedTypeOrigin {
                    interface: dec.read_declaration_id()?,
                    member: dec.read_declaration_id()?,
                },
                arguments: dec.read_vec(1, |dec| dec.read_term())?,
                subject: dec.read_term()?,
            }))),
            59 => Ok(Term::CodeExpr(Box::new(CodeExprType {
                context: dec.read_vec(2, |dec| Ok((dec.read_string()?, dec.read_term()?)))?,
                result: dec.read_term()?,
            }))),
            60 => Ok(Term::CodePattern(Box::new(CodePatternType {
                subject: dec.read_term()?,
                context: dec.read_vec(2, |dec| Ok((dec.read_string()?, dec.read_term()?)))?,
            }))),
            tag => Err(CodecError::InvalidTag("Term", u32::from(tag))),
        })
    }
}
