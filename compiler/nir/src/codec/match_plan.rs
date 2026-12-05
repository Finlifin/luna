//! Binary codec for [`MatchPlan`] and `pattern_automata` decision DAGs.

use super::{CodecError, CodecResult, Decoder, Encoder};
use crate::match_plan::{CaseViewOps, ListObservationMode, ListViewOps, MatchPlan, MatchPlanKey};
use pattern_automata::{
    Binding, BitInterval, BitValue, CharInterval, CompileStats, DagNode, DecisionDag, EnumType,
    ErrorRowType, ErrorTag, FiniteInt, IntInterval, IntType, LenInterval, LowerPoint, NodeId,
    Place, PlaceStep, SwitchKind, TypeDesc, UpperPoint, VariantPayloadType, VariantSchema,
    VariantTag,
};
use std::collections::BTreeMap;

impl Encoder {
    pub fn write_match_plan_key(&mut self, key: MatchPlanKey) {
        let _ = self.write_option(key.function.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        });
        self.write_source_range(key.source);
    }

    pub fn write_match_plan(&mut self, plan: &MatchPlan) -> CodecResult {
        self.write_source_range(plan.source);
        self.write_term(&plan.scrutinee_type)?;
        self.write_type_desc(&plan.type_desc)?;
        self.write_decision_dag(&plan.dag)?;
        self.write_usize(plan.list_views.len());
        for (place, ops) in &plan.list_views {
            self.write_pa_place(place)?;
            self.write_list_view_ops(ops)?;
        }
        self.write_slice(&plan.case_views, |enc, ops| enc.write_case_view_ops(ops))?;
        self.write_slice(&plan.unreachable_arms, |enc, arm| {
            enc.write_usize(*arm);
            Ok(())
        })?;
        let flags = u8::from(plan.is_exhaustive)
            | (u8::from(plan.exact) << 1)
            | (u8::from(plan.structural_exact) << 2);
        self.write_u8(flags);
        self.write_usize(plan.stats.steps_used);
        self.write_usize(plan.stats.allocated_nodes);
        self.write_usize(plan.stats.final_nodes);
        self.write_usize(plan.stats.memo_hits);
        Ok(())
    }

    fn write_list_view_ops(&mut self, ops: &ListViewOps) -> CodecResult {
        self.write_declaration_id(ops.protocol);
        self.write_u8(match ops.mode {
            ListObservationMode::Comptime => 0,
            ListObservationMode::PureMethods => 1,
            ListObservationMode::StableProtocol => 2,
        });
        self.write_u8(u8::from(ops.endless) | (u8::from(ops.by_value) << 1));
        self.write_term(&ops.size_type)?;
        self.write_term(&ops.element_type)?;
        self.write_option(ops.rest_type.as_ref(), |enc, t| enc.write_term(t))?;
        self.write_option(ops.length_method.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_option(ops.element_method.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })?;
        self.write_option(ops.rest_method.as_ref(), |enc, id| {
            enc.write_declaration_id(*id);
            Ok(())
        })
    }

    fn write_case_view_ops(&mut self, ops: &CaseViewOps) -> CodecResult {
        self.write_var_u32(ops.id);
        self.write_pa_place(&ops.place)?;
        self.write_declaration_id(ops.declaration);
        self.write_slice(&ops.bindings, |enc, id| {
            enc.write_local_id(*id);
            Ok(())
        })?;
        self.write_bool(ops.is_predicate);
        self.write_term(&ops.payload_type)
    }

    fn write_variant_tag(&mut self, tag: &VariantTag) {
        match tag {
            VariantTag::Named(name) => {
                self.write_u8(0);
                self.write_str(name);
            }
            VariantTag::Discrete(code) => {
                self.write_u8(1);
                self.write_i128(*code);
            }
        }
    }

    fn write_type_desc(&mut self, desc: &TypeDesc) -> CodecResult {
        self.with_depth(|enc| match desc {
            TypeDesc::Bool => {
                enc.write_u8(0);
                Ok(())
            }
            TypeDesc::Char => {
                enc.write_u8(1);
                Ok(())
            }
            TypeDesc::Int(it) => {
                enc.write_u8(2);
                match it {
                    IntType::SignedBits(bits) => {
                        enc.write_u8(0);
                        enc.write_u8(*bits);
                    }
                    IntType::UnsignedBits(bits) => {
                        enc.write_u8(1);
                        enc.write_u8(*bits);
                    }
                    IntType::OpenSigned => enc.write_u8(2),
                    IntType::OpenUnsigned => enc.write_u8(3),
                }
                Ok(())
            }
            TypeDesc::Optional(inner) => {
                enc.write_u8(3);
                enc.write_type_desc(inner)
            }
            TypeDesc::ErrorRow(row) => {
                enc.write_u8(4);
                enc.write_type_desc(&row.ok_type)?;
                enc.write_bool(row.is_open);
                enc.write_usize(row.error_tags.len());
                for (tag, ty) in &row.error_tags {
                    enc.write_str(&tag.0);
                    enc.write_type_desc(ty)?;
                }
                Ok(())
            }
            TypeDesc::Enum(en) => {
                enc.write_u8(5);
                enc.write_str(&en.name);
                enc.write_bool(en.is_open);
                enc.write_usize(en.variants.len());
                for (tag, schema) in &en.variants {
                    enc.write_variant_tag(tag);
                    enc.write_option(schema.discrete_code.as_ref(), |enc, code| {
                        enc.write_i128(*code);
                        Ok(())
                    })?;
                    match &schema.payload {
                        VariantPayloadType::Unit => enc.write_u8(0),
                        VariantPayloadType::Tuple(fields) => {
                            enc.write_u8(1);
                            enc.write_slice(fields, |enc, ty| enc.write_type_desc(ty))?;
                        }
                        VariantPayloadType::Record(fields) => {
                            enc.write_u8(2);
                            enc.write_usize(fields.len());
                            for (name, ty) in fields {
                                enc.write_str(name);
                                enc.write_type_desc(ty)?;
                            }
                        }
                    }
                }
                Ok(())
            }
            TypeDesc::Tuple(items) => {
                enc.write_u8(6);
                enc.write_slice(items, |enc, ty| enc.write_type_desc(ty))
            }
            TypeDesc::Record(fields) => {
                enc.write_u8(7);
                enc.write_usize(fields.len());
                for (name, ty) in fields {
                    enc.write_str(name);
                    enc.write_type_desc(ty)?;
                }
                Ok(())
            }
            TypeDesc::List(elem) => {
                enc.write_u8(8);
                enc.write_type_desc(elem)
            }
            TypeDesc::EndlessList(elem) => {
                enc.write_u8(9);
                enc.write_type_desc(elem)
            }
            TypeDesc::BitVec(width) => {
                enc.write_u8(10);
                enc.write_var_u32(*width);
                Ok(())
            }
            TypeDesc::Any => {
                enc.write_u8(11);
                Ok(())
            }
        })
    }

    fn write_pa_place(&mut self, place: &Place) -> CodecResult {
        self.write_slice(&place.steps, |enc, step| match step {
            PlaceStep::TupleField(idx) => {
                enc.write_u8(0);
                enc.write_usize(*idx);
                Ok(())
            }
            PlaceStep::RecordField(name) => {
                enc.write_u8(1);
                enc.write_str(name);
                Ok(())
            }
            PlaceStep::OptionalInner => {
                enc.write_u8(2);
                Ok(())
            }
            PlaceStep::ErrorOkInner => {
                enc.write_u8(3);
                Ok(())
            }
            PlaceStep::ErrorErrInner => {
                enc.write_u8(4);
                Ok(())
            }
            PlaceStep::VariantTupleField { tag, index } => {
                enc.write_u8(5);
                enc.write_variant_tag(tag);
                enc.write_usize(*index);
                Ok(())
            }
            PlaceStep::VariantRecordField { tag, field } => {
                enc.write_u8(6);
                enc.write_variant_tag(tag);
                enc.write_str(field);
                Ok(())
            }
            PlaceStep::ListElem(idx) => {
                enc.write_u8(7);
                enc.write_usize(*idx);
                Ok(())
            }
            PlaceStep::ListRest(from) => {
                enc.write_u8(8);
                enc.write_usize(*from);
                Ok(())
            }
            PlaceStep::BitSlice { lo, hi, ty } => {
                enc.write_u8(9);
                enc.write_var_u32(*lo);
                enc.write_var_u32(*hi);
                enc.write_type_desc(ty)
            }
            PlaceStep::CasePayload(id) => {
                enc.write_u8(10);
                enc.write_var_u32(*id);
                Ok(())
            }
        })
    }

    fn write_pa_binding(&mut self, binding: &Binding) -> CodecResult {
        self.write_str(&binding.name);
        self.write_pa_place(&binding.place)
    }

    fn write_finite_int(&mut self, value: FiniteInt) {
        self.write_i64(value.high);
        self.write_u128(value.low);
    }

    fn write_int_interval(&mut self, iv: IntInterval) {
        match iv.lo {
            LowerPoint::NegInf => self.write_u8(0),
            LowerPoint::Finite(v) => {
                self.write_u8(1);
                self.write_finite_int(v);
            }
        }
        match iv.hi {
            UpperPoint::PosInf => self.write_u8(0),
            UpperPoint::Finite(v) => {
                self.write_u8(1);
                self.write_finite_int(v);
            }
        }
    }

    fn write_bit_value(&mut self, bv: &BitValue) {
        self.write_var_u32(bv.width());
        let words = bv.words();
        self.write_usize(words.len());
        for &w in words {
            self.write_u64(w);
        }
    }

    fn write_decision_dag(&mut self, dag: &DecisionDag) -> CodecResult {
        self.write_usize(dag.root.0);
        self.write_slice(&dag.nodes, |enc, node| match node {
            DagNode::Switch { place, kind } => {
                enc.write_u8(0);
                enc.write_pa_place(place)?;
                enc.write_switch_kind(kind)
            }
            DagNode::Bind {
                arm_index,
                bindings,
                next,
            } => {
                enc.write_u8(1);
                enc.write_usize(*arm_index);
                enc.write_slice(bindings, |enc, b| enc.write_pa_binding(b))?;
                enc.write_usize(next.0);
                Ok(())
            }
            DagNode::GuardCheck {
                guard_id,
                bindings,
                on_pass,
                on_fail,
            } => {
                enc.write_u8(2);
                enc.write_usize(*guard_id);
                enc.write_slice(bindings, |enc, b| enc.write_pa_binding(b))?;
                enc.write_usize(on_pass.0);
                enc.write_usize(on_fail.0);
                Ok(())
            }
            DagNode::Leaf {
                arm_index,
                bindings,
            } => {
                enc.write_u8(3);
                enc.write_usize(*arm_index);
                enc.write_slice(bindings, |enc, b| enc.write_pa_binding(b))
            }
            DagNode::Fail => {
                enc.write_u8(4);
                Ok(())
            }
        })
    }

    fn write_switch_kind(&mut self, kind: &SwitchKind) -> CodecResult {
        match kind {
            SwitchKind::Bool { on_false, on_true } => {
                self.write_u8(0);
                self.write_usize(on_false.0);
                self.write_usize(on_true.0);
            }
            SwitchKind::Optional {
                on_null,
                on_present,
            } => {
                self.write_u8(1);
                self.write_usize(on_null.0);
                self.write_usize(on_present.0);
            }
            SwitchKind::Error {
                on_ok,
                cases,
                default_err,
            } => {
                self.write_u8(2);
                self.write_usize(on_ok.0);
                self.write_usize(cases.len());
                for (tag, target) in cases {
                    self.write_str(&tag.0);
                    self.write_usize(target.0);
                }
                self.write_option(default_err.as_ref(), |enc, id| {
                    enc.write_usize(id.0);
                    Ok(())
                })?;
            }
            SwitchKind::Enum { cases, default } => {
                self.write_u8(3);
                self.write_usize(cases.len());
                for (tag, target) in cases {
                    self.write_variant_tag(tag);
                    self.write_usize(target.0);
                }
                self.write_option(default.as_ref(), |enc, id| {
                    enc.write_usize(id.0);
                    Ok(())
                })?;
            }
            SwitchKind::Int { cases, default } => {
                self.write_u8(4);
                self.write_usize(cases.len());
                for &(iv, target) in cases {
                    self.write_int_interval(iv);
                    self.write_usize(target.0);
                }
                self.write_option(default.as_ref(), |enc, id| {
                    enc.write_usize(id.0);
                    Ok(())
                })?;
            }
            SwitchKind::Char { cases, default } => {
                self.write_u8(5);
                self.write_usize(cases.len());
                for &(iv, target) in cases {
                    self.write_char(iv.lo);
                    self.write_char(iv.hi);
                    self.write_usize(target.0);
                }
                self.write_option(default.as_ref(), |enc, id| {
                    enc.write_usize(id.0);
                    Ok(())
                })?;
            }
            SwitchKind::ListLen { cases, default } => {
                self.write_u8(6);
                self.write_usize(cases.len());
                for &(iv, target) in cases {
                    self.write_usize(iv.min);
                    self.write_option(iv.max_inclusive.as_ref(), |enc, max| {
                        enc.write_usize(*max);
                        Ok(())
                    })?;
                    self.write_usize(target.0);
                }
                self.write_option(default.as_ref(), |enc, id| {
                    enc.write_usize(id.0);
                    Ok(())
                })?;
            }
            SwitchKind::BitSlice {
                lo,
                hi,
                cases,
                default,
            } => {
                self.write_u8(7);
                self.write_var_u32(*lo);
                self.write_var_u32(*hi);
                self.write_usize(cases.len());
                for (iv, target) in cases {
                    self.write_bit_value(&iv.lo);
                    self.write_bit_value(&iv.hi);
                    self.write_usize(target.0);
                }
                self.write_option(default.as_ref(), |enc, id| {
                    enc.write_usize(id.0);
                    Ok(())
                })?;
            }
            SwitchKind::Case {
                id,
                is_predicate,
                on_miss,
                on_hit,
            } => {
                self.write_u8(8);
                self.write_var_u32(*id);
                self.write_bool(*is_predicate);
                self.write_usize(on_miss.0);
                self.write_usize(on_hit.0);
            }
        }
        Ok(())
    }
}

impl<'a> Decoder<'a> {
    pub fn read_match_plan_key(&mut self) -> CodecResult<MatchPlanKey> {
        Ok(MatchPlanKey {
            function: self.read_option(|dec| dec.read_declaration_id())?,
            source: self.read_source_range()?,
        })
    }

    pub fn read_match_plan(&mut self) -> CodecResult<MatchPlan> {
        let source = self.read_source_range()?;
        let scrutinee_type = self.read_term()?;
        let type_desc = self.read_type_desc()?;
        let dag = self.read_decision_dag()?;
        let lv_len = self.read_bounded_len(2)?;
        let mut list_views = BTreeMap::new();
        for _ in 0..lv_len {
            let place = self.read_pa_place()?;
            let ops = self.read_list_view_ops()?;
            list_views.insert(place, ops);
        }
        let case_views = self.read_vec(1, |dec| dec.read_case_view_ops())?;
        let unreachable_arms = self.read_vec(1, |dec| dec.read_usize())?;
        let flags = self.read_u8()?;
        if (flags & !0x07) != 0 {
            return Err(CodecError::InvalidValue("MatchPlan flags"));
        }
        let stats = CompileStats {
            steps_used: self.read_usize()?,
            allocated_nodes: self.read_usize()?,
            final_nodes: self.read_usize()?,
            memo_hits: self.read_usize()?,
        };
        Ok(MatchPlan {
            source,
            scrutinee_type,
            type_desc,
            dag,
            list_views,
            case_views,
            unreachable_arms,
            is_exhaustive: (flags & 0x01) != 0,
            exact: (flags & 0x02) != 0,
            structural_exact: (flags & 0x04) != 0,
            stats,
        })
    }

    fn read_list_view_ops(&mut self) -> CodecResult<ListViewOps> {
        let protocol = self.read_declaration_id()?;
        let mode = match self.read_u8()? {
            0 => ListObservationMode::Comptime,
            1 => ListObservationMode::PureMethods,
            2 => ListObservationMode::StableProtocol,
            tag => {
                return Err(CodecError::InvalidTag(
                    "ListObservationMode",
                    u32::from(tag),
                ));
            }
        };
        let flags = self.read_u8()?;
        if (flags & !0x03) != 0 {
            return Err(CodecError::InvalidValue("ListViewOps flags"));
        }
        Ok(ListViewOps {
            protocol,
            mode,
            endless: (flags & 0x01) != 0,
            by_value: (flags & 0x02) != 0,
            size_type: self.read_term()?,
            element_type: self.read_term()?,
            rest_type: self.read_option(|dec| dec.read_term())?,
            length_method: self.read_option(|dec| dec.read_declaration_id())?,
            element_method: self.read_option(|dec| dec.read_declaration_id())?,
            rest_method: self.read_option(|dec| dec.read_declaration_id())?,
        })
    }

    fn read_case_view_ops(&mut self) -> CodecResult<CaseViewOps> {
        Ok(CaseViewOps {
            id: self.read_var_u32()?,
            place: self.read_pa_place()?,
            declaration: self.read_declaration_id()?,
            bindings: self.read_vec(2, |dec| dec.read_local_id())?,
            is_predicate: self.read_bool()?,
            payload_type: self.read_term()?,
        })
    }

    fn read_variant_tag(&mut self) -> CodecResult<VariantTag> {
        match self.read_u8()? {
            0 => Ok(VariantTag::Named(self.read_string()?)),
            1 => Ok(VariantTag::Discrete(self.read_i128()?)),
            tag => Err(CodecError::InvalidTag("VariantTag", u32::from(tag))),
        }
    }

    fn read_type_desc(&mut self) -> CodecResult<TypeDesc> {
        self.with_depth(|dec| match dec.read_u8()? {
            0 => Ok(TypeDesc::Bool),
            1 => Ok(TypeDesc::Char),
            2 => Ok(TypeDesc::Int(match dec.read_u8()? {
                0 => IntType::SignedBits(dec.read_u8()?),
                1 => IntType::UnsignedBits(dec.read_u8()?),
                2 => IntType::OpenSigned,
                3 => IntType::OpenUnsigned,
                tag => return Err(CodecError::InvalidTag("IntType", u32::from(tag))),
            })),
            3 => Ok(TypeDesc::Optional(Box::new(dec.read_type_desc()?))),
            4 => {
                let ok_type = Box::new(dec.read_type_desc()?);
                let is_open = dec.read_bool()?;
                let len = dec.read_bounded_len(2)?;
                let mut error_tags = BTreeMap::new();
                for _ in 0..len {
                    let tag = ErrorTag(dec.read_string()?);
                    let ty = dec.read_type_desc()?;
                    error_tags.insert(tag, ty);
                }
                Ok(TypeDesc::ErrorRow(ErrorRowType {
                    ok_type,
                    error_tags,
                    is_open,
                }))
            }
            5 => {
                let name = dec.read_string()?;
                let is_open = dec.read_bool()?;
                let len = dec.read_bounded_len(2)?;
                let mut variants = BTreeMap::new();
                for _ in 0..len {
                    let tag = dec.read_variant_tag()?;
                    let discrete_code = dec.read_option(|dec| dec.read_i128())?;
                    let payload = match dec.read_u8()? {
                        0 => VariantPayloadType::Unit,
                        1 => {
                            VariantPayloadType::Tuple(dec.read_vec(1, |dec| dec.read_type_desc())?)
                        }
                        2 => {
                            let flen = dec.read_bounded_len(2)?;
                            let mut fields = BTreeMap::new();
                            for _ in 0..flen {
                                fields.insert(dec.read_string()?, dec.read_type_desc()?);
                            }
                            VariantPayloadType::Record(fields)
                        }
                        tag => {
                            return Err(CodecError::InvalidTag(
                                "VariantPayloadType",
                                u32::from(tag),
                            ));
                        }
                    };
                    variants.insert(
                        tag,
                        VariantSchema {
                            discrete_code,
                            payload,
                        },
                    );
                }
                Ok(TypeDesc::Enum(EnumType {
                    name,
                    variants,
                    is_open,
                }))
            }
            6 => Ok(TypeDesc::Tuple(
                dec.read_vec(1, |dec| dec.read_type_desc())?,
            )),
            7 => {
                let len = dec.read_bounded_len(2)?;
                let mut fields = BTreeMap::new();
                for _ in 0..len {
                    fields.insert(dec.read_string()?, dec.read_type_desc()?);
                }
                Ok(TypeDesc::Record(fields))
            }
            8 => Ok(TypeDesc::List(Box::new(dec.read_type_desc()?))),
            9 => Ok(TypeDesc::EndlessList(Box::new(dec.read_type_desc()?))),
            10 => Ok(TypeDesc::BitVec(dec.read_var_u32()?)),
            11 => Ok(TypeDesc::Any),
            tag => Err(CodecError::InvalidTag("TypeDesc", u32::from(tag))),
        })
    }

    fn read_pa_place(&mut self) -> CodecResult<Place> {
        let steps = self.read_vec(1, |dec| match dec.read_u8()? {
            0 => Ok(PlaceStep::TupleField(dec.read_usize()?)),
            1 => Ok(PlaceStep::RecordField(dec.read_string()?)),
            2 => Ok(PlaceStep::OptionalInner),
            3 => Ok(PlaceStep::ErrorOkInner),
            4 => Ok(PlaceStep::ErrorErrInner),
            5 => Ok(PlaceStep::VariantTupleField {
                tag: dec.read_variant_tag()?,
                index: dec.read_usize()?,
            }),
            6 => Ok(PlaceStep::VariantRecordField {
                tag: dec.read_variant_tag()?,
                field: dec.read_string()?,
            }),
            7 => Ok(PlaceStep::ListElem(dec.read_usize()?)),
            8 => Ok(PlaceStep::ListRest(dec.read_usize()?)),
            9 => Ok(PlaceStep::BitSlice {
                lo: dec.read_var_u32()?,
                hi: dec.read_var_u32()?,
                ty: dec.read_type_desc()?,
            }),
            10 => Ok(PlaceStep::CasePayload(dec.read_var_u32()?)),
            tag => Err(CodecError::InvalidTag("PlaceStep", u32::from(tag))),
        })?;
        Ok(Place { steps })
    }

    fn read_pa_binding(&mut self) -> CodecResult<Binding> {
        Ok(Binding {
            name: self.read_string()?,
            place: self.read_pa_place()?,
        })
    }

    fn read_finite_int(&mut self) -> CodecResult<FiniteInt> {
        Ok(FiniteInt {
            high: self.read_i64()?,
            low: self.read_u128()?,
        })
    }

    fn read_int_interval(&mut self) -> CodecResult<IntInterval> {
        let lo = match self.read_u8()? {
            0 => LowerPoint::NegInf,
            1 => LowerPoint::Finite(self.read_finite_int()?),
            tag => return Err(CodecError::InvalidTag("LowerPoint", u32::from(tag))),
        };
        let hi = match self.read_u8()? {
            0 => UpperPoint::PosInf,
            1 => UpperPoint::Finite(self.read_finite_int()?),
            tag => return Err(CodecError::InvalidTag("UpperPoint", u32::from(tag))),
        };
        Ok(IntInterval { lo, hi })
    }

    fn read_bit_value(&mut self) -> CodecResult<BitValue> {
        let width = self.read_var_u32()?;
        let words = self.read_vec(8, |dec| dec.read_u64())?;
        BitValue::from_words(width, words).map_err(|_| CodecError::InvalidValue("BitValue words"))
    }

    fn read_decision_dag(&mut self) -> CodecResult<DecisionDag> {
        let root = NodeId(self.read_usize()?);
        let nodes = self.read_vec(1, |dec| match dec.read_u8()? {
            0 => Ok(DagNode::Switch {
                place: dec.read_pa_place()?,
                kind: dec.read_switch_kind()?,
            }),
            1 => Ok(DagNode::Bind {
                arm_index: dec.read_usize()?,
                bindings: dec.read_vec(1, |dec| dec.read_pa_binding())?,
                next: NodeId(dec.read_usize()?),
            }),
            2 => Ok(DagNode::GuardCheck {
                guard_id: dec.read_usize()?,
                bindings: dec.read_vec(1, |dec| dec.read_pa_binding())?,
                on_pass: NodeId(dec.read_usize()?),
                on_fail: NodeId(dec.read_usize()?),
            }),
            3 => Ok(DagNode::Leaf {
                arm_index: dec.read_usize()?,
                bindings: dec.read_vec(1, |dec| dec.read_pa_binding())?,
            }),
            4 => Ok(DagNode::Fail),
            tag => Err(CodecError::InvalidTag("DagNode", u32::from(tag))),
        })?;
        if root.0 >= nodes.len() {
            return Err(CodecError::InvalidValue("DecisionDag root out of bounds"));
        }
        Ok(DecisionDag { root, nodes })
    }

    fn read_switch_kind(&mut self) -> CodecResult<SwitchKind> {
        Ok(match self.read_u8()? {
            0 => SwitchKind::Bool {
                on_false: NodeId(self.read_usize()?),
                on_true: NodeId(self.read_usize()?),
            },
            1 => SwitchKind::Optional {
                on_null: NodeId(self.read_usize()?),
                on_present: NodeId(self.read_usize()?),
            },
            2 => {
                let on_ok = NodeId(self.read_usize()?);
                let len = self.read_bounded_len(2)?;
                let mut cases = BTreeMap::new();
                for _ in 0..len {
                    cases.insert(ErrorTag(self.read_string()?), NodeId(self.read_usize()?));
                }
                let default_err = self.read_option(|dec| Ok(NodeId(dec.read_usize()?)))?;
                SwitchKind::Error {
                    on_ok,
                    cases,
                    default_err,
                }
            }
            3 => {
                let len = self.read_bounded_len(2)?;
                let mut cases = BTreeMap::new();
                for _ in 0..len {
                    cases.insert(self.read_variant_tag()?, NodeId(self.read_usize()?));
                }
                let default = self.read_option(|dec| Ok(NodeId(dec.read_usize()?)))?;
                SwitchKind::Enum { cases, default }
            }
            4 => SwitchKind::Int {
                cases: self.read_vec(3, |dec| {
                    Ok((dec.read_int_interval()?, NodeId(dec.read_usize()?)))
                })?,
                default: self.read_option(|dec| Ok(NodeId(dec.read_usize()?)))?,
            },
            5 => SwitchKind::Char {
                cases: self.read_vec(3, |dec| {
                    let lo = dec.read_char()?;
                    let hi = dec.read_char()?;
                    Ok((CharInterval { lo, hi }, NodeId(dec.read_usize()?)))
                })?,
                default: self.read_option(|dec| Ok(NodeId(dec.read_usize()?)))?,
            },
            6 => SwitchKind::ListLen {
                cases: self.read_vec(3, |dec| {
                    let min = dec.read_usize()?;
                    let max_inclusive = dec.read_option(|dec| dec.read_usize())?;
                    Ok((
                        LenInterval { min, max_inclusive },
                        NodeId(dec.read_usize()?),
                    ))
                })?,
                default: self.read_option(|dec| Ok(NodeId(dec.read_usize()?)))?,
            },
            7 => SwitchKind::BitSlice {
                lo: self.read_var_u32()?,
                hi: self.read_var_u32()?,
                cases: self.read_vec(3, |dec| {
                    let lo = dec.read_bit_value()?;
                    let hi = dec.read_bit_value()?;
                    if lo.width() != hi.width() || lo > hi {
                        return Err(CodecError::InvalidValue("BitInterval bounds"));
                    }
                    Ok((BitInterval { lo, hi }, NodeId(dec.read_usize()?)))
                })?,
                default: self.read_option(|dec| Ok(NodeId(dec.read_usize()?)))?,
            },
            8 => SwitchKind::Case {
                id: self.read_var_u32()?,
                is_predicate: self.read_bool()?,
                on_miss: NodeId(self.read_usize()?),
                on_hit: NodeId(self.read_usize()?),
            },
            tag => return Err(CodecError::InvalidTag("SwitchKind", u32::from(tag))),
        })
    }
}
