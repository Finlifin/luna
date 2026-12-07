//! Binary codec for [`Expr`], [`ExprKind`], [`Pattern`], and all expression-level
//! NIR descriptors.

use super::{CodecError, CodecResult, Decoder, Encoder};
use crate::TypeLayoutQuery;
use crate::error_results::Conversion;
use crate::intrinsics::{
    Checked as CheckedIntrinsic, Operation as IntrinsicOp, Signature as IntrinsicSignature,
    Tag as IntrinsicTag,
};
use crate::program::{
    ArgumentPassing, AtomicMemoryEffectKind, BitSelection, CallArgument, Capture, ClauseOperands,
    ContextualLiteral, DescriptionLiteral, DynCall, DynCast, EffectHandler, EnumBitQuery,
    EnumStructureQuery, Expr, ExprKind, FieldOwner, FloatOp, ImplicitQueryKind, IntegerOp, Literal,
    MatchArm, MemoryRootKind, NormalFormArgument, NormalFormInputPlan, NormalFormPreparation,
    NormalMatchArm, ObjectEditKind, ObjectQueryKind, Pattern, Place, TextQueryKind, TypeComponent,
    TypeProjections,
};
use std::collections::BTreeMap;
use std::sync::Arc;

fn intrinsic_op_tag(op: IntrinsicOp) -> u16 {
    use IntrinsicOp as O;
    match op {
        O::FusedMultiplyAdd => 0,
        O::SquareRoot => 1,
        O::CopySign => 2,
        O::Floor => 3,
        O::Ceiling => 4,
        O::Truncate => 5,
        O::RoundEven => 6,
        O::RoundAway => 7,
        O::AbsoluteValue => 8,
        O::Sine => 9,
        O::Cosine => 10,
        O::Exponential => 11,
        O::Exponential2 => 12,
        O::NaturalLog => 13,
        O::Log2 => 14,
        O::Log10 => 15,
        O::Power => 16,
        O::IntegerPower => 17,
        O::ScaleByPowerOfTwo => 18,
        O::Minimum => 19,
        O::Maximum => 20,
        O::MinimumNumber => 21,
        O::MaximumNumber => 22,
        O::ByteSwap => 23,
        O::BitReverse => 24,
        O::BitAnd => 25,
        O::BitOr => 26,
        O::BitXor => 27,
        O::PopulationCount => 28,
        O::LeadingZeros => 29,
        O::TrailingZeros => 30,
        O::FunnelShiftLeft => 31,
        O::FunnelShiftRight => 32,
        O::IsNan => 33,
        O::IsInfinite => 34,
        O::IsFinite => 35,
        O::IsNormal => 36,
        O::IsSubnormal => 37,
        O::SignBit => 38,
        O::SaturatingAdd => 39,
        O::SaturatingSubtract => 40,
        O::IntegerMinimum => 41,
        O::IntegerMaximum => 42,
        O::WrappingAbsoluteValue => 43,
        O::LinuxWrite => 44,
        O::LinuxWriteByte => 45,
        O::LinuxReadByte => 46,
        O::LinuxOpen => 47,
        O::LinuxClose => 48,
        O::LinuxUnlink => 49,
        O::LinuxGetPid => 50,
        O::LinuxAlloc => 51,
        O::LinuxDealloc => 52,
        O::LinuxWriteRaw => 53,
        O::LinuxReadRaw => 54,
        O::MemRawRead => 55,
        O::MemRawWrite => 56,
        O::MemRawPtr => 57,
        O::MemCopy => 58,
        O::MemCopyNonOverlapping => 59,
        O::MemSetBytes => 60,
        O::MemCompareBytes => 61,
        O::MemBorrowStr => 62,
        O::MemPtrAddr => 63,
        O::MemUninit => 64,
        O::MemZeroed => 65,
        O::MemManuallyDropWrap => 66,
        O::MemManuallyDropUnwrap => 67,
        O::AtomicLoad => 68,
        O::AtomicStore => 69,
        O::AtomicSwap => 70,
        O::AtomicCompareExchange => 71,
        O::AtomicCompareExchangeWeak => 72,
        O::AtomicFetchAdd => 73,
        O::AtomicFetchSub => 74,
        O::AtomicFetchAnd => 75,
        O::AtomicFetchOr => 76,
        O::AtomicFetchXor => 77,
        O::AtomicFetchMax => 78,
        O::AtomicFetchMin => 79,
        O::AtomicFence => 80,
        O::AtomicCompilerFence => 81,
        O::RuntimePanic => 82,
        O::RuntimeAbort => 83,
        O::ContinuationResumeRaw => 84,
        O::ContinuationAbortRaw => 85,
        O::ContinuationCrossesCFrame => 86,
        O::ContinuationOriginThreadId => 87,
        O::Tan => 88,
        O::Asin => 89,
        O::Acos => 90,
        O::Atan => 91,
        O::Atan2 => 92,
        O::Sinh => 93,
        O::Cosh => 94,
        O::Tanh => 95,
        O::Asinh => 96,
        O::Acosh => 97,
        O::Atanh => 98,
        O::Cbrt => 99,
        O::Hypot => 100,
        O::Expm1 => 101,
        O::Log1p => 102,
        O::Fdim => 103,
        O::NextAfter => 104,
        O::Erf => 105,
        O::Erfc => 106,
        O::Tgamma => 107,
        O::Lgamma => 108,
        O::LgammaSign => 109,
        O::RemQuoRem => 110,
        O::RemQuoQuo => 111,
        O::WrappingAdd => 112,
        O::WrappingSub => 113,
        O::WrappingMul => 114,
        O::AddOverflow => 115,
        O::SubOverflow => 116,
        O::MulOverflow => 117,
        O::WrappingShl => 118,
        O::WrappingShr => 119,
        O::MulHigh => 120,
        O::MemVolatileRead => 121,
        O::MemVolatileWrite => 122,
        O::MemReadUnaligned => 123,
        O::MemWriteUnaligned => 124,
        O::MemPtrRead => 125,
        O::MemPtrWrite => 126,
        O::X86Syscall0 => 127,
        O::X86Syscall1 => 128,
        O::X86Syscall2 => 129,
        O::X86Syscall3 => 130,
        O::X86Syscall4 => 131,
        O::X86Syscall5 => 132,
        O::X86Syscall6 => 133,
        O::X86Pause => 134,
        O::X86Rdtsc => 135,
        O::X86Lfence => 136,
        O::X86Sfence => 137,
        O::X86Mfence => 138,
        O::X86PrefetchT0 => 139,
        O::X86Sse2Loadu128 => 140,
        O::X86Sse2Loada128 => 141,
        O::X86Sse2Storeu128 => 142,
        O::X86Sse2Storea128 => 143,
        O::X86Sse2SplatEpi8 => 144,
        O::X86Sse2SplatEpi32 => 145,
        O::X86Sse2SplatEpi64 => 146,
        O::X86Sse2Pcmpeqb => 147,
        O::X86Sse2Pcmpgtb => 148,
        O::X86Sse2Pcmpltu8 => 149,
        O::X86Sse2Pand => 150,
        O::X86Sse2Por => 151,
        O::X86Sse2Pxor => 152,
        O::X86Sse2Pandn => 153,
        O::X86Sse2Paddb => 154,
        O::X86Sse2Psubb => 155,
        O::X86Sse2Pminub => 156,
        O::X86Sse2Pmaxub => 157,
        O::X86Sse2Pmovmskb => 158,
        O::X86Sse2PsrlNibble => 159,
        O::X86Sse2Paddd => 160,
        O::X86Sse2Psubd => 161,
        O::X86Sse2Addpd => 162,
        O::X86Sse2Subpd => 163,
        O::X86Sse2Mulpd => 164,
        O::X86Sse2Divpd => 165,
        O::X86Ssse3Pshufb => 166,
        O::X86PclmulClmulPrefixXor => 167,
        O::X86PclmulPclmulqdq => 168,
        O::X86Avx2Loadu256 => 169,
        O::X86Avx2Loada256 => 170,
        O::X86Avx2Storeu256 => 171,
        O::X86Avx2Storea256 => 172,
        O::X86Avx2SplatEpi8 => 173,
        O::X86Avx2SplatEpi32 => 174,
        O::X86Avx2SplatEpi64 => 175,
        O::X86Avx2Vpcmpeqb => 176,
        O::X86Avx2Vpcmpgtb => 177,
        O::X86Avx2Vpcmpltu8 => 178,
        O::X86Avx2Vpand => 179,
        O::X86Avx2Vpor => 180,
        O::X86Avx2Vpxor => 181,
        O::X86Avx2Vpandn => 182,
        O::X86Avx2Vpaddb => 183,
        O::X86Avx2Vpsubb => 184,
        O::X86Avx2Vpminub => 185,
        O::X86Avx2Vpmaxub => 186,
        O::X86Avx2Vpshufb => 187,
        O::X86Avx2Vpmovmskb => 188,
        O::X86Avx2VpsrlNibble => 189,
        O::X86Avx2Vpaddd => 190,
        O::X86Avx2Vpsubd => 191,
        O::X86Avx2Vaddpd => 192,
        O::X86Avx2Vsubpd => 193,
        O::X86Avx2Vmulpd => 194,
        O::X86Avx2Vdivpd => 195,
        O::X86Avx512Loadu512 => 196,
        O::X86Avx512Loada512 => 197,
        O::X86Avx512Storeu512 => 198,
        O::X86Avx512Storea512 => 199,
        O::X86Avx512SplatEpi8 => 200,
        O::X86Avx512SplatEpi32 => 201,
        O::X86Avx512SplatEpi64 => 202,
        O::X86Avx512VpcmpeqbMask => 203,
        O::X86Avx512Vpcmpltu8Mask => 204,
        O::X86Avx512Vpcmpgtu8Mask => 205,
        O::X86Avx512VpcmpgtbMask => 206,
        O::X86Avx512Vpandq => 207,
        O::X86Avx512Vporq => 208,
        O::X86Avx512Vpxorq => 209,
        O::X86Avx512Vpaddb => 210,
        O::X86Avx512Vpsubb => 211,
        O::X86Avx512Vpminub => 212,
        O::X86Avx512Vpmaxub => 213,
        O::X86Avx512Vpshufb => 214,
        O::X86Avx512Vmovb2m => 215,
        O::X86Avx512VpsrlNibble => 216,
        O::X86Avx512Vpaddd => 217,
        O::X86Avx512Vpsubd => 218,
        O::X86Avx512Vaddpd => 219,
        O::X86Avx512Vsubpd => 220,
        O::X86Avx512Vmulpd => 221,
        O::X86Avx512Vdivpd => 222,
        O::X86Bmi1Tzcnt64 => 223,
        O::X86Bmi1Blsr64 => 224,
        O::X86Bmi1Blsi64 => 225,
        O::X86Bmi2Pext64 => 226,
        O::X86Bmi2Pdep64 => 227,
    }
}

fn intrinsic_op_from_tag(tag: u16) -> CodecResult<IntrinsicOp> {
    IntrinsicOp::ALL
        .get(usize::from(tag))
        .copied()
        .filter(|&op| intrinsic_op_tag(op) == tag)
        .ok_or_else(|| CodecError::InvalidTag("intrinsics::Operation", u32::from(tag)))
}

impl Encoder {
    fn write_described_application(
        &mut self,
        app: &crate::described_applications::DescribedApplication,
    ) -> CodecResult {
        self.with_depth(|enc| {
            let (prefix, head, inputs, depth) = app.raw_parts();
            enc.write_option(prefix.as_ref(), |enc, slot| {
                enc.write_usize(*slot);
                Ok(())
            })?;
            enc.write_declaration_id(head);
            enc.write_usize(depth);
            enc.write_slice(inputs, |enc, arg| {
                let (template, fields) = arg.raw_parts();
                enc.write_term(template)?;
                enc.write_slice(fields, |enc, field| enc.write_description_literal(field))
            })
        })
    }

    pub fn write_refinements(
        &mut self,
        refinements: &crate::refinements::Refinements,
    ) -> CodecResult {
        self.set_refinements(Some(refinements.clone()));
        self.write_usize(refinements.len());
        for (_, binder, requirement, origin, parent, application) in refinements.raw_entries() {
            self.write_declaration_parameter(binder);
            self.write_type_predicate(requirement)?;
            self.write_source_range(origin);
            self.write_option(parent.as_ref(), |enc, p| {
                enc.write_usize(*p);
                Ok(())
            })?;
            self.write_option(application, |enc, app| enc.write_described_application(app))?;
        }
        Ok(())
    }

    pub fn write_description_literal(&mut self, lit: &DescriptionLiteral) -> CodecResult {
        match lit {
            DescriptionLiteral::Any => {
                self.write_u8(0);
                Ok(())
            }
            DescriptionLiteral::Refined(r) => {
                if self
                    .refinement_world
                    .as_ref()
                    .is_some_and(|w| w.contains_refinement(r))
                {
                    self.write_u8(1);
                    self.write_usize(r.slot());
                    Ok(())
                } else {
                    Err(CodecError::Unserializable("DescriptionLiteral::Refined"))
                }
            }
            DescriptionLiteral::Application(app) => {
                if self
                    .refinement_world
                    .as_ref()
                    .is_some_and(|w| w.contains(lit))
                {
                    self.write_u8(2);
                    self.write_described_application(app)
                } else {
                    Err(CodecError::Unserializable(
                        "DescriptionLiteral::Application",
                    ))
                }
            }
        }
    }

    fn write_literal(&mut self, lit: &Literal) -> CodecResult {
        match lit {
            Literal::Description(desc) => {
                self.write_u8(0);
                self.write_description_literal(desc)
            }
            Literal::PendingInteger { spelling, negative } => {
                self.write_u8(1);
                self.write_str(spelling);
                self.write_bool(*negative);
                Ok(())
            }
            Literal::PendingFloat { spelling, negative } => {
                self.write_u8(2);
                self.write_str(spelling);
                self.write_bool(*negative);
                Ok(())
            }
            Literal::BitVec { width, words } => {
                self.write_u8(3);
                self.write_usize(*width);
                self.write_usize(words.len());
                for &w in words {
                    self.write_u32(w);
                }
                Ok(())
            }
            Literal::Float16(v) => {
                self.write_u8(4);
                self.write_u16(*v);
                Ok(())
            }
            Literal::BFloat16(v) => {
                self.write_u8(5);
                self.write_u16(*v);
                Ok(())
            }
            Literal::Float32(v) => {
                self.write_u8(6);
                self.write_u32(*v);
                Ok(())
            }
            Literal::Float64(v) => {
                self.write_u8(7);
                self.write_u64(*v);
                Ok(())
            }
            Literal::SignedInteger(v) => {
                self.write_u8(8);
                self.write_i128(*v);
                Ok(())
            }
            Literal::UnsignedInteger(v) => {
                self.write_u8(9);
                self.write_u128(*v);
                Ok(())
            }
            Literal::Bool(v) => {
                self.write_u8(10);
                self.write_bool(*v);
                Ok(())
            }
            Literal::Char(c) => {
                self.write_u8(11);
                self.write_char(*c);
                Ok(())
            }
            Literal::String(s) => {
                self.write_u8(12);
                self.write_str(s);
                Ok(())
            }
            Literal::Symbol(s) => {
                self.write_u8(13);
                self.write_str(s);
                Ok(())
            }
            Literal::Integer(s) => {
                self.write_u8(14);
                self.write_str(s);
                Ok(())
            }
            Literal::Float(s) => {
                self.write_u8(15);
                self.write_str(s);
                Ok(())
            }
        }
    }

    fn write_contextual_literal(&mut self, lit: &ContextualLiteral) {
        match lit {
            ContextualLiteral::Null => self.write_u8(0),
            ContextualLiteral::Unit => self.write_u8(1),
            ContextualLiteral::Symbol(name) => {
                self.write_u8(2);
                self.write_str(name);
            }
            ContextualLiteral::Integer { spelling, negative } => {
                self.write_u8(3);
                self.write_str(spelling);
                self.write_bool(*negative);
            }
            ContextualLiteral::Float { spelling, negative } => {
                self.write_u8(4);
                self.write_str(spelling);
                self.write_bool(*negative);
            }
        }
    }

    fn write_bit_selection(&mut self, sel: &BitSelection) -> CodecResult {
        match sel {
            BitSelection::Static { start, end } => {
                self.write_u8(0);
                self.write_usize(*start);
                self.write_usize(*end);
                Ok(())
            }
            BitSelection::Index(expr) => {
                self.write_u8(1);
                self.write_expr(expr)
            }
            BitSelection::Window { start, end, width } => {
                self.write_u8(2);
                self.write_expr(start)?;
                self.write_expr(end)?;
                self.write_usize(*width);
                Ok(())
            }
        }
    }

    fn write_clause_operands(&mut self, ops: &ClauseOperands) -> CodecResult {
        self.write_usize(ops.observations.len());
        for (&slot, term) in &ops.observations {
            self.write_usize(slot);
            self.write_term(term)?;
        }
        self.write_slice(&ops.statements, |enc, e| enc.write_expr(e))?;
        self.write_slice(&ops.arguments, |enc, e| enc.write_expr(e))
    }

    fn write_normal_form_preparation(&mut self, prep: &NormalFormPreparation) -> CodecResult {
        self.write_usize(prep.before);
        self.write_expr(&prep.expression)
    }

    fn write_normal_form_input_plan(&mut self, plan: &NormalFormInputPlan) -> CodecResult {
        self.write_slice(&plan.order, |enc, idx| {
            enc.write_usize(*idx);
            Ok(())
        })?;
        self.write_slice(&plan.bindings, |enc, id| {
            enc.write_local_id(*id);
            Ok(())
        })?;
        self.write_slice(&plan.preparations, |enc, prep| {
            enc.write_normal_form_preparation(prep)
        })
    }

    fn write_normal_form_argument(&mut self, arg: &NormalFormArgument) -> CodecResult {
        self.with_depth(|enc| match arg {
            NormalFormArgument::List { source, items } => {
                enc.write_u8(0);
                enc.write_source_range(*source);
                enc.write_slice(items, |enc, a| enc.write_normal_form_argument(a))
            }
            NormalFormArgument::Value(expr) => {
                enc.write_u8(1);
                enc.write_expr(expr)
            }
            NormalFormArgument::ListSpread(expr) => {
                enc.write_u8(2);
                enc.write_expr(expr)
            }
            NormalFormArgument::Literal { source, value } => {
                enc.write_u8(3);
                enc.write_source_range(*source);
                enc.write_contextual_literal(value);
                Ok(())
            }
            NormalFormArgument::If {
                source,
                condition,
                then_input,
                else_input,
            } => {
                enc.write_u8(4);
                enc.write_source_range(*source);
                enc.write_expr(condition)?;
                enc.write_normal_form_argument(then_input)?;
                enc.write_normal_form_argument(else_input)
            }
            NormalFormArgument::Block {
                source,
                statements,
                result,
            } => {
                enc.write_u8(5);
                enc.write_source_range(*source);
                enc.write_slice(statements, |enc, e| enc.write_expr(e))?;
                enc.write_option(result.as_deref(), |enc, a| {
                    enc.write_normal_form_argument(a)
                })
            }
            NormalFormArgument::Tuple { source, items } => {
                enc.write_u8(6);
                enc.write_source_range(*source);
                enc.write_slice(items, |enc, a| enc.write_normal_form_argument(a))
            }
            NormalFormArgument::Match {
                source,
                value,
                arms,
            } => {
                enc.write_u8(7);
                enc.write_source_range(*source);
                enc.write_expr(value)?;
                enc.write_slice(arms, |enc, arm| {
                    enc.write_pattern(&arm.pattern)?;
                    enc.write_option(arm.guard.as_ref(), |enc, g| enc.write_expr(g))?;
                    enc.write_normal_form_argument(&arm.body)
                })
            }
        })
    }

    fn write_field_owner(&mut self, owner: FieldOwner) {
        match owner {
            FieldOwner::Nominal(id) => {
                self.write_u8(0);
                self.write_declaration_id(id);
            }
            FieldOwner::Anonymous => self.write_u8(1),
        }
    }

    fn write_place(&mut self, place: &Place) {
        self.write_local_id(place.root);
        self.write_usize(place.fields.len());
        for &(owner, index) in &place.fields {
            self.write_field_owner(owner);
            self.write_usize(index);
        }
    }

    fn write_argument_passing(&mut self, passing: ArgumentPassing) {
        self.write_u8(match passing {
            ArgumentPassing::Value => 0,
            ArgumentPassing::ComptimeReference => 1,
            ArgumentPassing::ComptimeReferenceNoRebind => 2,
        });
    }

    fn write_call_argument(&mut self, arg: &CallArgument) -> CodecResult {
        self.write_argument_passing(arg.passing);
        self.write_usize(arg.parameter);
        self.write_bool(arg.is_default);
        self.write_expr(&arg.value)
    }

    fn write_capture(&mut self, cap: &Capture) -> CodecResult {
        self.write_local_id(cap.binding);
        self.write_term(&cap.ty)?;
        self.write_option(cap.value.as_deref(), |enc, e| enc.write_expr(e))
    }

    fn write_match_arm(&mut self, arm: &MatchArm) -> CodecResult {
        self.write_pattern(&arm.pattern)?;
        self.write_option(arm.guard.as_ref(), |enc, g| enc.write_expr(g))?;
        self.write_expr(&arm.body)
    }

    fn write_effect_handler(&mut self, handler: &EffectHandler) -> CodecResult {
        self.write_effect_operation(&handler.operation)?;
        self.write_effect_abi(handler.abi);
        self.write_term(&handler.signature)?;
        self.write_slice(&handler.arms, |enc, arm| enc.write_match_arm(arm))?;
        self.write_option(handler.fallback.as_ref(), |enc, idx| {
            enc.write_usize(*idx);
            Ok(())
        })
    }

    fn write_type_projections(&mut self, proj: &TypeProjections) {
        self.write_usize(proj.0.len());
        for (&slot, path) in &proj.0 {
            self.write_usize(slot);
            self.write_usize(path.len());
            for &comp in path {
                self.write_u8(match comp {
                    TypeComponent::OptionalPayload => 0,
                    TypeComponent::Pointee => 1,
                });
            }
        }
    }

    fn write_checked_intrinsic(&mut self, checked: &CheckedIntrinsic) -> CodecResult {
        let (comptime, tag, operation, signature) = checked.codec_parts();
        self.write_bool(comptime);
        self.write_declaration_id(tag.family);
        self.write_usize(tag.variant);
        self.write_u16(intrinsic_op_tag(operation));
        match signature {
            IntrinsicSignature::Concrete(prim) => {
                self.write_u8(0);
                self.write_primitive(*prim);
                Ok(())
            }
            IntrinsicSignature::Pending(term) => {
                self.write_u8(1);
                self.write_term(term)
            }
            IntrinsicSignature::Payload(term) => {
                self.write_u8(2);
                self.write_term(term)
            }
        }
    }

    pub fn write_pattern(&mut self, pat: &Pattern) -> CodecResult {
        self.with_depth(|enc| match pat {
            Pattern::OptionalPresent(inner) => {
                enc.write_u8(0);
                enc.write_pattern(inner)
            }
            Pattern::OptionalAbsent => {
                enc.write_u8(1);
                Ok(())
            }
            Pattern::ErrorResult { label, inner } => {
                enc.write_u8(2);
                enc.write_option(label.as_ref(), |enc, t| enc.write_term(t))?;
                enc.write_pattern(inner)
            }
            Pattern::CodeEvidence { outputs } => {
                enc.write_u8(3);
                enc.write_slice(outputs, |enc, (id, ty)| {
                    enc.write_local_id(*id);
                    enc.write_term(ty)
                })
            }
            Pattern::NominalType {
                declaration,
                fields,
            } => {
                enc.write_u8(4);
                enc.write_declaration_id(*declaration);
                enc.write_slice(fields, |enc, p| enc.write_pattern(p))
            }
            Pattern::Observe { binding, inner } => {
                enc.write_u8(5);
                enc.write_local_id(*binding);
                enc.write_pattern(inner)
            }
            Pattern::Then { first, value, next } => {
                enc.write_u8(6);
                enc.write_pattern(first)?;
                enc.write_expr(value)?;
                enc.write_pattern(next)
            }
            Pattern::Guard { pattern, condition } => {
                enc.write_u8(7);
                enc.write_pattern(pattern)?;
                enc.write_expr(condition)
            }
            Pattern::Remap { pattern, bindings } => {
                enc.write_u8(8);
                enc.write_pattern(pattern)?;
                enc.write_slice(bindings, |enc, (a, b)| {
                    enc.write_local_id(*a);
                    enc.write_local_id(*b);
                    Ok(())
                })
            }
            Pattern::AnonymousRecord { names, fields } => {
                enc.write_u8(9);
                enc.write_slice(names, |enc, s| {
                    enc.write_str(s);
                    Ok(())
                })?;
                enc.write_slice(fields, |enc, p| enc.write_pattern(p))
            }
            Pattern::Record {
                declaration,
                fields,
            } => {
                enc.write_u8(10);
                enc.write_declaration_id(*declaration);
                enc.write_slice(fields, |enc, p| enc.write_pattern(p))
            }
            Pattern::Tuple(fields) => {
                enc.write_u8(11);
                enc.write_slice(fields, |enc, p| enc.write_pattern(p))
            }
            Pattern::TypeTuple(fields) => {
                enc.write_u8(12);
                enc.write_slice(fields, |enc, p| enc.write_pattern(p))
            }
            Pattern::NormalForm { head, arguments } => {
                enc.write_u8(13);
                enc.write_declaration_id(*head);
                enc.write_slice(arguments, |enc, p| enc.write_pattern(p))
            }
            Pattern::Wild => {
                enc.write_u8(14);
                Ok(())
            }
            Pattern::Unit => {
                enc.write_u8(15);
                Ok(())
            }
            Pattern::Variant {
                declaration,
                index,
                fields,
            } => {
                enc.write_u8(16);
                enc.write_declaration_id(*declaration);
                enc.write_usize(*index);
                enc.write_slice(fields, |enc, p| enc.write_pattern(p))
            }
            Pattern::Literal(lit) => {
                enc.write_u8(17);
                enc.write_literal(lit)
            }
            Pattern::Binding { binding, inner } => {
                enc.write_u8(18);
                enc.write_local_id(*binding);
                enc.write_pattern(inner)
            }
            Pattern::Or(alternatives) => {
                enc.write_u8(19);
                enc.write_slice(alternatives, |enc, p| enc.write_pattern(p))
            }
        })
    }

    pub fn write_expr(&mut self, expr: &Expr) -> CodecResult {
        self.with_depth(|enc| {
            enc.write_term(&expr.ty)?;
            enc.write_source_range(expr.source);
            enc.write_expr_kind(&expr.kind)
        })
    }

    fn write_expr_kind(&mut self, kind: &ExprKind) -> CodecResult {
        match kind {
            ExprKind::OptionalPresent(e) => {
                self.write_u8(0);
                self.write_expr(e)
            }
            ExprKind::OptionalAbsent => {
                self.write_u8(1);
                Ok(())
            }
            ExprKind::OptionalType(e) => {
                self.write_u8(2);
                self.write_expr(e)
            }
            ExprKind::TraitObjectType {
                interface,
                arguments,
            } => {
                self.write_u8(3);
                self.write_declaration_id(*interface);
                self.write_slice(arguments, |enc, e| enc.write_expr(e))
            }
            ExprKind::DynCast(cast) => {
                self.write_u8(4);
                self.write_interface_instance(&cast.interface)?;
                self.write_term(&cast.subject)?;
                self.write_bool(cast.by_pointer);
                self.write_expr(&cast.value)?;
                self.write_slice(&cast.env_arguments, |enc, e| enc.write_expr(e))?;
                self.write_slice(&cast.env_identities, |enc, t| enc.write_term(t))
            }
            ExprKind::DynCall(call) => {
                self.write_u8(5);
                self.write_interface_instance(&call.interface)?;
                self.write_declaration_id(call.member);
                self.write_expr(&call.receiver)?;
                self.write_bool(call.by_value_receiver);
                self.write_slice(&call.arguments, |enc, a| enc.write_call_argument(a))?;
                self.write_slice(&call.parameter_bindings, |enc, id| {
                    enc.write_local_id(*id);
                    Ok(())
                })
            }
            ExprKind::ErrorConvert { conversion, value } => {
                self.write_u8(6);
                self.write_u8(match conversion {
                    Conversion::Success => 0,
                    Conversion::Failure => 1,
                    Conversion::Embed => 2,
                    Conversion::Product => 3,
                });
                self.write_expr(value)
            }
            ExprKind::EffectResume(e) => {
                self.write_u8(7);
                self.write_expr(e)
            }
            ExprKind::EffectHandle {
                computation,
                handlers,
                outer,
            } => {
                self.write_u8(8);
                self.write_expr(computation)?;
                self.write_slice(handlers, |enc, h| enc.write_effect_handler(h))?;
                self.write_slice(outer, |enc, op| enc.write_effect_operation(op))
            }
            ExprKind::EffectRun { computation, slots } => {
                self.write_u8(9);
                self.write_expr(computation)?;
                self.write_slice(slots, |enc, idx| {
                    enc.write_usize(*idx);
                    Ok(())
                })
            }
            ExprKind::EffectComputation { effects, body } => {
                self.write_u8(10);
                self.write_slice(effects, |enc, op| enc.write_effect_operation(op))?;
                self.write_expr(body)
            }
            ExprKind::EffectRequest {
                operation,
                abi,
                allowed_index,
                signature,
                arguments,
            } => {
                self.write_u8(11);
                self.write_effect_operation(operation)?;
                self.write_effect_abi(*abi);
                self.write_usize(*allowed_index);
                self.write_term(signature)?;
                self.write_slice(arguments, |enc, e| enc.write_expr(e))
            }
            ExprKind::TypeValue(t) => {
                self.write_u8(12);
                self.write_term(t)
            }
            ExprKind::ComptimeValue(t) => {
                self.write_u8(13);
                self.write_term(t)
            }
            ExprKind::StagedValue(t) => {
                self.write_u8(14);
                self.write_term(t)
            }
            ExprKind::BuildMetadata {
                owner,
                selector,
                entries,
            } => {
                self.write_u8(15);
                self.write_u64(*owner);
                self.write_expr(selector)?;
                self.write_slice(entries, |enc, (name, key, ty)| {
                    enc.write_str(name);
                    enc.write_u64(*key);
                    enc.write_option(ty.as_ref(), |enc, t| enc.write_term(t))
                })
            }
            ExprKind::TypeList(items) => {
                self.write_u8(16);
                self.write_slice(items, |enc, e| enc.write_expr(e))
            }
            ExprKind::Array(items) => {
                self.write_u8(17);
                self.write_slice(items, |enc, e| enc.write_expr(e))
            }
            ExprKind::TypeListIndex(list, idx) => {
                self.write_u8(18);
                self.write_expr(list)?;
                self.write_expr(idx)
            }
            ExprKind::ListLength(e) => {
                self.write_u8(19);
                self.write_expr(e)
            }
            ExprKind::TupleLen(e) => {
                self.write_u8(20);
                self.write_expr(e)
            }
            ExprKind::TupleElem(e) => {
                self.write_u8(21);
                self.write_expr(e)
            }
            ExprKind::CompileError(e) => {
                self.write_u8(22);
                self.write_expr(e)
            }
            ExprKind::EmitDiagnostic(e) => {
                self.write_u8(23);
                self.write_expr(e)
            }
            ExprKind::BoundedStackBytes(e) => {
                self.write_u8(24);
                self.write_expr(e)
            }
            ExprKind::NewtypeRepresentation(e) => {
                self.write_u8(25);
                self.write_expr(e)
            }
            ExprKind::DefinitionAttributes(e) => {
                self.write_u8(26);
                self.write_expr(e)
            }
            ExprKind::StructFieldTypes(e) => {
                self.write_u8(27);
                self.write_expr(e)
            }
            ExprKind::StructFieldNames(e) => {
                self.write_u8(28);
                self.write_expr(e)
            }
            ExprKind::RecordFieldTypes(e) => {
                self.write_u8(29);
                self.write_expr(e)
            }
            ExprKind::RecordFieldNames(e) => {
                self.write_u8(30);
                self.write_expr(e)
            }
            ExprKind::ReflectCallable(e) => {
                self.write_u8(31);
                self.write_expr(e)
            }
            ExprKind::TypeId(e) => {
                self.write_u8(32);
                self.write_expr(e)
            }
            ExprKind::TypeName(e) => {
                self.write_u8(150);
                self.write_expr(e)
            }
            ExprKind::VariantFieldType {
                subject,
                variant,
                field,
            } => {
                self.write_u8(151);
                self.write_expr(subject)?;
                self.write_expr(variant)?;
                self.write_expr(field)
            }
            ExprKind::ImplicitQuery { kind, operand } => {
                self.write_u8(33);
                self.write_u8(match kind {
                    ImplicitQueryKind::Caller => 0,
                    ImplicitQueryKind::Module => 1,
                    ImplicitQueryKind::Package => 2,
                    ImplicitQueryKind::File => 3,
                    ImplicitQueryKind::Line => 4,
                    ImplicitQueryKind::SourceSpan => 5,
                });
                self.write_expr(operand)
            }
            ExprKind::TypeHasField { subject, field } => {
                self.write_u8(34);
                self.write_expr(subject)?;
                self.write_expr(field)
            }
            ExprKind::TypeFieldType { subject, field } => {
                self.write_u8(35);
                self.write_expr(subject)?;
                self.write_expr(field)
            }
            ExprKind::StructFieldType { subject, field } => {
                self.write_u8(36);
                self.write_expr(subject)?;
                self.write_expr(field)
            }
            ExprKind::FieldPtr { pointer, field } => {
                self.write_u8(37);
                self.write_expr(pointer)?;
                self.write_expr(field)
            }
            ExprKind::FieldValue { value, field } => {
                self.write_u8(38);
                self.write_expr(value)?;
                self.write_expr(field)
            }
            ExprKind::ComptimeFieldEntry { value, field, ty } => {
                self.write_u8(39);
                self.write_expr(value)?;
                self.write_expr(field)?;
                self.write_expr(ty)
            }
            ExprKind::NamedField { value, name } => {
                self.write_u8(40);
                self.write_expr(value)?;
                self.write_str(name);
                Ok(())
            }
            ExprKind::ConstructStruct { fields } => {
                self.write_u8(41);
                self.write_expr(fields)
            }
            ExprKind::ConstructEnum { variant, fields } => {
                self.write_u8(42);
                self.write_expr(variant)?;
                self.write_expr(fields)
            }
            ExprKind::EnumVariantIndex(e) => {
                self.write_u8(43);
                self.write_expr(e)
            }
            ExprKind::EnumVariantFieldPtr {
                pointer,
                variant,
                field,
            } => {
                self.write_u8(44);
                self.write_expr(pointer)?;
                self.write_expr(variant)?;
                self.write_expr(field)
            }
            ExprKind::TupleAppend { tuple, element } => {
                self.write_u8(45);
                self.write_expr(tuple)?;
                self.write_expr(element)
            }
            ExprKind::StructFieldSpans(e) => {
                self.write_u8(46);
                self.write_expr(e)
            }
            ExprKind::RecordFieldSpans(e) => {
                self.write_u8(47);
                self.write_expr(e)
            }
            ExprKind::DeclarationSpan(e) => {
                self.write_u8(48);
                self.write_expr(e)
            }
            ExprKind::EnumVariantSpans(e) => {
                self.write_u8(49);
                self.write_expr(e)
            }
            ExprKind::EnumVariantFieldSpans(e) => {
                self.write_u8(50);
                self.write_expr(e)
            }
            ExprKind::ComptimeEnumVariantIndex(e) => {
                self.write_u8(51);
                self.write_expr(e)
            }
            ExprKind::ComptimeEnumVariantFieldValues(e) => {
                self.write_u8(52);
                self.write_expr(e)
            }
            ExprKind::BuildStruct(e) => {
                self.write_u8(53);
                self.write_expr(e)
            }
            ExprKind::BuildNewtype(e) => {
                self.write_u8(54);
                self.write_expr(e)
            }
            ExprKind::BuildEnum(e) => {
                self.write_u8(55);
                self.write_expr(e)
            }
            ExprKind::EnumStructure { subject, query } => {
                self.write_u8(56);
                self.write_expr(subject)?;
                match query {
                    EnumStructureQuery::GroupPaths => self.write_u8(0),
                    EnumStructureQuery::VariantPaths => self.write_u8(1),
                    EnumStructureQuery::Shapes => self.write_u8(2),
                    EnumStructureQuery::FieldNames => self.write_u8(3),
                    EnumStructureQuery::FieldTypes => self.write_u8(4),
                    EnumStructureQuery::SymbolValues => self.write_u8(5),
                    EnumStructureQuery::BitEncoding(bq) => {
                        self.write_u8(6);
                        self.write_u8(match bq {
                            EnumBitQuery::Width => 0,
                            EnumBitQuery::BaseType => 1,
                            EnumBitQuery::Masks => 2,
                            EnumBitQuery::Values => 3,
                            EnumBitQuery::Offsets => 4,
                        });
                    }
                }
                Ok(())
            }
            ExprKind::ComptimeFunctionInstance {
                declaration,
                inputs,
            } => {
                self.write_u8(57);
                self.write_declaration_id(*declaration);
                self.write_clause_operands(inputs)
            }
            ExprKind::PlannedFunctionInstance {
                declaration,
                arguments,
                plan,
            } => {
                self.write_u8(58);
                self.write_declaration_id(*declaration);
                self.write_slice(arguments, |enc, a| enc.write_normal_form_argument(a))?;
                self.write_option(plan.as_ref(), |enc, p| enc.write_normal_form_input_plan(p))
            }
            ExprKind::ObjectEdit { subject, operation } => {
                self.write_u8(59);
                self.write_expr(subject)?;
                self.write_u8(match operation {
                    ObjectEditKind::Slice => 0,
                    ObjectEditKind::Concat => 1,
                    ObjectEditKind::Append => 2,
                    ObjectEditKind::Replace => 3,
                    ObjectEditKind::Remove => 4,
                });
                Ok(())
            }
            ExprKind::ObjectQuery { subject, query } => {
                self.write_u8(60);
                self.write_expr(subject)?;
                self.write_u8(match query {
                    ObjectQueryKind::Length => 0,
                    ObjectQueryKind::Key => 1,
                    ObjectQueryKind::EntryType => 2,
                    ObjectQueryKind::Value => 3,
                    ObjectQueryKind::NamedValue => 4,
                });
                Ok(())
            }
            ExprKind::ListConcat(a, b) => {
                self.write_u8(61);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::AssociatedValue {
                interface,
                member,
                subject,
            } => {
                self.write_u8(62);
                self.write_interface_instance(interface)?;
                self.write_declaration_id(*member);
                self.write_term(subject)
            }
            ExprKind::BitVecType(e) => {
                self.write_u8(63);
                self.write_expr(e)
            }
            ExprKind::TypeEqual(a, b) => {
                self.write_u8(64);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::TypeKind { kind, operand } => {
                self.write_u8(65);
                self.write_type_kind(*kind);
                self.write_expr(operand)
            }
            ExprKind::TypeNotSized { operand } => {
                self.write_u8(66);
                self.write_expr(operand)
            }
            ExprKind::TypeLayout { query, operand } => {
                self.write_u8(67);
                self.write_u8(match query {
                    TypeLayoutQuery::SizeOf => 0,
                    TypeLayoutQuery::AlignOf => 1,
                    TypeLayoutQuery::StrideOf => 2,
                    TypeLayoutQuery::BitWidthOf => 3,
                    TypeLayoutQuery::FieldOffset => 4,
                    TypeLayoutQuery::VariantTagOffset => 5,
                    TypeLayoutQuery::HasNiche => 6,
                    TypeLayoutQuery::NeedsDrop => 7,
                });
                self.write_expr(operand)
            }
            ExprKind::ScalarEqual(a, b) => {
                self.write_u8(68);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::TemplateEqual(a, b) => {
                self.write_u8(69);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::ScalarLessEqual(a, b) => {
                self.write_u8(70);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::ScalarLess(a, b) => {
                self.write_u8(71);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::ScalarGreater(a, b) => {
                self.write_u8(72);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::ScalarGreaterEqual(a, b) => {
                self.write_u8(73);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::NominalType {
                preparations,
                bindings,
                order,
                declaration,
                arguments,
            } => {
                self.write_u8(74);
                self.write_slice(preparations, |enc, p| enc.write_normal_form_preparation(p))?;
                self.write_option(bindings.as_ref(), |enc, ids| {
                    enc.write_slice(ids, |enc, id| {
                        enc.write_local_id(*id);
                        Ok(())
                    })
                })?;
                self.write_option(order.as_ref(), |enc, ord| {
                    enc.write_slice(ord, |enc, idx| {
                        enc.write_usize(*idx);
                        Ok(())
                    })
                })?;
                self.write_declaration_id(*declaration);
                self.write_slice(arguments, |enc, a| enc.write_normal_form_argument(a))
            }
            ExprKind::WithTypeInputs {
                projections,
                preparations,
                parameters,
                arguments,
                body,
            } => {
                self.write_u8(75);
                self.write_type_projections(projections);
                self.write_slice(preparations, |enc, p| enc.write_normal_form_preparation(p))?;
                self.write_slice(parameters, |enc, id| {
                    enc.write_declaration_id(*id);
                    Ok(())
                })?;
                self.write_slice(arguments, |enc, a| enc.write_normal_form_argument(a))?;
                self.write_expr(body)
            }
            ExprKind::CheckTypeAlias {
                declaration,
                preparations,
                bindings,
                order,
                arguments,
                body,
            } => {
                self.write_u8(76);
                self.write_declaration_id(*declaration);
                self.write_slice(preparations, |enc, p| enc.write_normal_form_preparation(p))?;
                self.write_option(bindings.as_ref(), |enc, ids| {
                    enc.write_slice(ids, |enc, id| {
                        enc.write_local_id(*id);
                        Ok(())
                    })
                })?;
                self.write_option(order.as_ref(), |enc, ord| {
                    enc.write_slice(ord, |enc, idx| {
                        enc.write_usize(*idx);
                        Ok(())
                    })
                })?;
                self.write_slice(arguments, |enc, a| enc.write_normal_form_argument(a))?;
                self.write_option(body.as_deref(), |enc, e| enc.write_expr(e))
            }
            ExprKind::PointerType(e) => {
                self.write_u8(77);
                self.write_expr(e)
            }
            ExprKind::AddressOf(e) => {
                self.write_u8(78);
                self.write_expr(e)
            }
            ExprKind::ConstAddress { declaration, value } => {
                self.write_u8(79);
                self.write_declaration_id(*declaration);
                self.write_expr(value)
            }
            ExprKind::StaticAddress(decl) => {
                self.write_u8(80);
                self.write_declaration_id(*decl);
                Ok(())
            }
            ExprKind::ReadPointer(e) => {
                self.write_u8(81);
                self.write_expr(e)
            }
            ExprKind::PointerAnonymousField {
                pointer,
                name,
                index,
            } => {
                self.write_u8(82);
                self.write_expr(pointer)?;
                self.write_str(name);
                self.write_usize(*index);
                Ok(())
            }
            ExprKind::PointerField {
                pointer,
                declaration,
                index,
            } => {
                self.write_u8(83);
                self.write_expr(pointer)?;
                self.write_declaration_id(*declaration);
                self.write_usize(*index);
                Ok(())
            }
            ExprKind::WritePointer { pointer, value } => {
                self.write_u8(84);
                self.write_expr(pointer)?;
                self.write_expr(value)
            }
            ExprKind::ClosureType {
                environment,
                signature,
            } => {
                self.write_u8(85);
                self.write_slice(environment, |enc, e| enc.write_expr(e))?;
                self.write_expr(signature)
            }
            ExprKind::FunctionType {
                comptime,
                comptime_parameters,
                parameters,
            } => {
                self.write_u8(86);
                self.write_bool(*comptime);
                self.write_slice(comptime_parameters, |enc, b| {
                    enc.write_bool(*b);
                    Ok(())
                })?;
                self.write_slice(parameters, |enc, e| enc.write_expr(e))
            }
            ExprKind::FunctionResultType { signature, result } => {
                self.write_u8(87);
                self.write_expr(signature)?;
                self.write_expr(result)
            }
            ExprKind::NormalFormType {
                head,
                arguments,
                plan,
            } => {
                self.write_u8(88);
                self.write_declaration_id(*head);
                self.write_slice(arguments, |enc, a| enc.write_normal_form_argument(a))?;
                self.write_option(plan.as_ref(), |enc, p| enc.write_normal_form_input_plan(p))
            }
            ExprKind::ApplyNormalForm {
                callee,
                input_ids,
                arguments,
                plan,
            } => {
                self.write_u8(89);
                self.write_expr(callee)?;
                self.write_slice(input_ids, |enc, id| {
                    enc.write_declaration_id(*id);
                    Ok(())
                })?;
                self.write_slice(arguments, |enc, a| enc.write_normal_form_argument(a))?;
                self.write_option(plan.as_ref(), |enc, p| enc.write_normal_form_input_plan(p))
            }
            ExprKind::FloatNegate(e) => {
                self.write_u8(90);
                self.write_expr(e)
            }
            ExprKind::FloatBinary { op, left, right } => {
                self.write_u8(91);
                self.write_u8(match op {
                    FloatOp::Add => 0,
                    FloatOp::Subtract => 1,
                    FloatOp::Multiply => 2,
                    FloatOp::Divide => 3,
                    FloatOp::Remainder => 4,
                });
                self.write_expr(left)?;
                self.write_expr(right)
            }
            ExprKind::IntegerNegate(e) => {
                self.write_u8(92);
                self.write_expr(e)
            }
            ExprKind::IntegerBinary { op, left, right } => {
                self.write_u8(93);
                self.write_u8(match op {
                    IntegerOp::Add => 0,
                    IntegerOp::Subtract => 1,
                    IntegerOp::Multiply => 2,
                    IntegerOp::DivideTrunc => 3,
                    IntegerOp::RemainderTrunc => 4,
                    IntegerOp::Equal => 5,
                    IntegerOp::NotEqual => 6,
                    IntegerOp::Less => 7,
                    IntegerOp::LessEqual => 8,
                    IntegerOp::Greater => 9,
                    IntegerOp::GreaterEqual => 10,
                });
                self.write_expr(left)?;
                self.write_expr(right)
            }
            ExprKind::Literal(lit) => {
                self.write_u8(94);
                self.write_literal(lit)
            }
            ExprKind::Local(id) => {
                self.write_u8(95);
                self.write_local_id(*id);
                Ok(())
            }
            ExprKind::Function(decl) => {
                self.write_u8(96);
                self.write_declaration_id(*decl);
                Ok(())
            }
            ExprKind::TraitMethod {
                method_arguments,
                interface_arguments,
                interface,
                member,
                subject,
            } => {
                self.write_u8(97);
                self.write_slice(method_arguments, |enc, t| enc.write_term(t))?;
                self.write_slice(interface_arguments, |enc, t| enc.write_term(t))?;
                self.write_declaration_id(*interface);
                self.write_declaration_id(*member);
                self.write_term(subject)
            }
            ExprKind::FunctionInstance {
                declaration,
                arguments,
            } => {
                self.write_u8(98);
                self.write_declaration_id(*declaration);
                self.write_slice(arguments, |enc, t| enc.write_term(t))
            }
            ExprKind::Closure {
                parameters,
                captures,
                body,
            } => {
                self.write_u8(99);
                self.write_slice(parameters, |enc, id| {
                    enc.write_local_id(*id);
                    Ok(())
                })?;
                self.write_slice(captures, |enc, c| enc.write_capture(c))?;
                self.write_expr(body)
            }
            ExprKind::Unit => {
                self.write_u8(100);
                Ok(())
            }
            ExprKind::Variant {
                declaration,
                index,
                fields,
            } => {
                self.write_u8(101);
                self.write_declaration_id(*declaration);
                self.write_usize(*index);
                self.write_slice(fields, |enc, e| enc.write_expr(e))
            }
            ExprKind::Tuple(items) => {
                self.write_u8(102);
                self.write_slice(items, |enc, e| enc.write_expr(e))
            }
            ExprKind::AnonymousRecord { fields } => {
                self.write_u8(103);
                self.write_slice(fields, |enc, e| enc.write_expr(e))
            }
            ExprKind::Object { names, fields } => {
                self.write_u8(104);
                self.write_slice(names, |enc, name| {
                    enc.write_option(name.as_ref(), |enc, s| {
                        enc.write_str(s);
                        Ok(())
                    })
                })?;
                self.write_slice(fields, |enc, e| enc.write_expr(e))
            }
            ExprKind::Record {
                declaration,
                fields,
            } => {
                self.write_u8(105);
                self.write_declaration_id(*declaration);
                self.write_slice(fields, |enc, e| enc.write_expr(e))
            }
            ExprKind::Field {
                value,
                declaration,
                index,
            } => {
                self.write_u8(106);
                self.write_expr(value)?;
                self.write_declaration_id(*declaration);
                self.write_usize(*index);
                Ok(())
            }
            ExprKind::AnonymousField { value, name, index } => {
                self.write_u8(107);
                self.write_expr(value)?;
                self.write_str(name);
                self.write_usize(*index);
                Ok(())
            }
            ExprKind::Match { value, arms } => {
                self.write_u8(108);
                self.write_expr(value)?;
                self.write_slice(arms, |enc, arm| enc.write_match_arm(arm))
            }
            ExprKind::Block { statements, result } => {
                self.write_u8(109);
                self.write_slice(statements, |enc, e| enc.write_expr(e))?;
                self.write_option(result.as_deref(), |enc, e| enc.write_expr(e))
            }
            ExprKind::CallPreparation { statements, result } => {
                self.write_u8(110);
                self.write_slice(statements, |enc, e| enc.write_expr(e))?;
                self.write_option(result.as_deref(), |enc, e| enc.write_expr(e))
            }
            ExprKind::Let { binding, value } => {
                self.write_u8(111);
                self.write_local_id(*binding);
                self.write_expr(value)
            }
            ExprKind::LetPattern {
                pattern,
                value,
                guard,
                otherwise,
            } => {
                self.write_u8(112);
                self.write_pattern(pattern)?;
                self.write_expr(value)?;
                self.write_option(guard.as_deref(), |enc, e| enc.write_expr(e))?;
                self.write_option(otherwise.as_deref(), |enc, e| enc.write_expr(e))
            }
            ExprKind::BitWritePointer {
                pointer,
                selections,
                value,
            } => {
                self.write_u8(113);
                self.write_expr(pointer)?;
                self.write_slice(selections, |enc, s| enc.write_bit_selection(s))?;
                self.write_expr(value)
            }
            ExprKind::BitUpdate {
                place,
                storage_type,
                selections,
                value,
            } => {
                self.write_u8(114);
                self.write_place(place);
                self.write_term(storage_type)?;
                self.write_slice(selections, |enc, s| enc.write_bit_selection(s))?;
                self.write_expr(value)
            }
            ExprKind::BitAssign {
                place,
                storage_type,
                start,
                end,
                value,
            } => {
                self.write_u8(115);
                self.write_place(place);
                self.write_term(storage_type)?;
                self.write_usize(*start);
                self.write_usize(*end);
                self.write_expr(value)
            }
            ExprKind::Assign { place, value } => {
                self.write_u8(116);
                self.write_place(place);
                self.write_expr(value)
            }
            ExprKind::Loop { identity, body } => {
                self.write_u8(117);
                self.write_local_id(*identity);
                self.write_expr(body)
            }
            ExprKind::Break(id) => {
                self.write_u8(118);
                self.write_local_id(*id);
                Ok(())
            }
            ExprKind::Continue(id) => {
                self.write_u8(119);
                self.write_local_id(*id);
                Ok(())
            }
            ExprKind::RequirePredicate(e) => {
                self.write_u8(120);
                self.write_expr(e)
            }
            ExprKind::EnsurePredicate(e) => {
                self.write_u8(121);
                self.write_expr(e)
            }
            ExprKind::CheckPredicate(e) => {
                self.write_u8(122);
                self.write_expr(e)
            }
            ExprKind::UnsafeScope(e) => {
                self.write_u8(123);
                self.write_expr(e)
            }
            ExprKind::Intrinsic {
                tag,
                binding,
                inputs,
            } => {
                self.write_u8(124);
                self.write_declaration_id(tag.family);
                self.write_usize(tag.variant);
                self.write_option(binding.as_ref(), |enc, b| enc.write_checked_intrinsic(b))?;
                self.write_slice(inputs, |enc, e| enc.write_expr(e))
            }
            ExprKind::Discard(e) => {
                self.write_u8(125);
                self.write_expr(e)
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.write_u8(126);
                self.write_expr(condition)?;
                self.write_expr(then_branch)?;
                self.write_option(else_branch.as_deref(), |enc, e| enc.write_expr(e))
            }
            ExprKind::Return(val) => {
                self.write_u8(127);
                self.write_option(val.as_deref(), |enc, e| enc.write_expr(e))
            }
            ExprKind::Call {
                callee,
                arguments,
                parameter_bindings,
                env_arguments,
            } => {
                self.write_u8(128);
                self.write_expr(callee)?;
                self.write_slice(arguments, |enc, a| enc.write_call_argument(a))?;
                self.write_slice(parameter_bindings, |enc, id| {
                    enc.write_local_id(*id);
                    Ok(())
                })?;
                self.write_slice(env_arguments, |enc, e| enc.write_expr(e))
            }
            ExprKind::BitIndex(a, b) => {
                self.write_u8(129);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::BitWindow { value, start, end } => {
                self.write_u8(130);
                self.write_expr(value)?;
                self.write_expr(start)?;
                self.write_expr(end)
            }
            ExprKind::BitSlice { value, start, end } => {
                self.write_u8(131);
                self.write_expr(value)?;
                self.write_usize(*start);
                self.write_usize(*end);
                Ok(())
            }
            ExprKind::BitConvert(e) => {
                self.write_u8(132);
                self.write_expr(e)
            }
            ExprKind::NewtypeConvert(e) => {
                self.write_u8(133);
                self.write_expr(e)
            }
            ExprKind::BitEqual(a, b) => {
                self.write_u8(134);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::Snapshot(e) => {
                self.write_u8(135);
                self.write_expr(e)
            }
            ExprKind::TakeBits(e) => {
                self.write_u8(136);
                self.write_expr(e)
            }
            ExprKind::SymbolName(e) => {
                self.write_u8(137);
                self.write_expr(e)
            }
            ExprKind::IntegerRepresentation(e) => {
                self.write_u8(138);
                self.write_expr(e)
            }
            ExprKind::TryIntegerConvert(e) => {
                self.write_u8(139);
                self.write_expr(e)
            }
            ExprKind::PrimitiveConvert(e) => {
                self.write_u8(140);
                self.write_expr(e)
            }
            ExprKind::ComptimeIntegerConvert(e) => {
                self.write_u8(141);
                self.write_expr(e)
            }
            ExprKind::TextQuery { subject, query } => {
                self.write_u8(142);
                self.write_expr(subject)?;
                self.write_u8(match query {
                    TextQueryKind::ByteLength => 0,
                    TextQueryKind::Byte => 1,
                    TextQueryKind::SymbolByteLength => 2,
                    TextQueryKind::SymbolByte => 3,
                    TextQueryKind::Slice => 4,
                    TextQueryKind::Concat => 5,
                    TextQueryKind::FromChar => 6,
                });
                Ok(())
            }
            ExprKind::EnumName(e) => {
                self.write_u8(143);
                self.write_expr(e)
            }
            ExprKind::Not(e) => {
                self.write_u8(144);
                self.write_expr(e)
            }
            ExprKind::BitConcat(a, b) => {
                self.write_u8(145);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::And(a, b) => {
                self.write_u8(146);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::Or(a, b) => {
                self.write_u8(147);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::PublishLocalDef { template, captures } => {
                self.write_u8(148);
                self.write_declaration_id(*template);
                self.write_slice(captures, |enc, (id, e)| {
                    enc.write_local_id(*id);
                    enc.write_expr(e)
                })
            }
            ExprKind::ComptimeFloatConvert(e) => {
                self.write_u8(149);
                self.write_expr(e)
            }
            ExprKind::MemoryCellView(v) => {
                self.write_u8(152);
                self.write_expr(v)
            }
            ExprKind::MemoryRefCellView { target, range } => {
                self.write_u8(153);
                self.write_expr(target)?;
                self.write_option(range.as_deref(), |enc, r| enc.write_expr(r))
            }
            ExprKind::MemoryViewRoot(root) => {
                self.write_u8(154);
                self.write_u8(match root {
                    MemoryRootKind::Constant => 0,
                    MemoryRootKind::Heap => 1,
                    MemoryRootKind::Local => 2,
                    MemoryRootKind::Global => 3,
                    MemoryRootKind::Tls => 4,
                    MemoryRootKind::External => 5,
                });
                Ok(())
            }
            ExprKind::MemoryViewUnion(views) => {
                self.write_u8(155);
                self.write_slice(views, |enc, v| enc.write_expr(v))
            }
            ExprKind::MemoryViewEmpty => {
                self.write_u8(156);
                Ok(())
            }
            ExprKind::MemoryStrView(v) => {
                self.write_u8(157);
                self.write_expr(v)
            }
            ExprKind::MemoryEffectAtomic { kind, view, target } => {
                self.write_u8(158);
                self.write_u8(match kind {
                    AtomicMemoryEffectKind::Read => 0,
                    AtomicMemoryEffectKind::Write => 1,
                    AtomicMemoryEffectKind::Kill => 2,
                    AtomicMemoryEffectKind::Move => 3,
                    AtomicMemoryEffectKind::Connect => 4,
                    AtomicMemoryEffectKind::System => 5,
                    AtomicMemoryEffectKind::Empty => 6,
                });
                self.write_option(view.as_deref(), |enc, v| enc.write_expr(v))?;
                self.write_option(target.as_deref(), |enc, t| enc.write_expr(t))
            }
            ExprKind::MemoryEffectJoin(a, b) => {
                self.write_u8(159);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::MemorySeparated(a, b) => {
                self.write_u8(160);
                self.write_expr(a)?;
                self.write_expr(b)
            }
            ExprKind::AssertReachability { value, targets } => {
                self.write_u8(161);
                self.write_expr(value)?;
                self.write_slice(targets, |enc, t| enc.write_expr(t))
            }
            ExprKind::MemoryAddrPtr(v) => {
                self.write_u8(162);
                self.write_expr(v)
            }
            ExprKind::StructFieldAttributes(e) => {
                self.write_u8(163);
                self.write_expr(e)
            }
            ExprKind::EnumVariantAttributes(e) => {
                self.write_u8(164);
                self.write_expr(e)
            }
            ExprKind::TypeQualified { qualifier, operand } => {
                self.write_u8(165);
                self.write_type_qualifier(*qualifier);
                self.write_expr(operand)
            }
        }
    }
}

impl<'a> Decoder<'a> {
    fn read_described_application(
        &mut self,
    ) -> CodecResult<crate::described_applications::DescribedApplication> {
        self.with_depth(|dec| {
            let prefix_slot = dec.read_option(|dec| dec.read_usize())?;
            let head = dec.read_declaration_id()?;
            let depth = dec.read_usize()?;
            let inputs = dec.read_vec(2, |dec| {
                let template = dec.read_term()?;
                let fields = dec.read_vec(1, |dec| dec.read_description_literal())?;
                Ok(crate::described_applications::DataArgument::new(
                    template, fields,
                ))
            })?;
            let world = dec
                .refinements
                .as_ref()
                .ok_or(CodecError::InvalidValue("missing refinement world"))?;
            let prefix = match prefix_slot {
                Some(slot) => Some(
                    world
                        .handle(slot)
                        .ok_or(CodecError::InvalidValue("invalid refinement prefix slot"))?,
                ),
                None => None,
            };
            Ok(
                crate::described_applications::DescribedApplication::from_raw_parts(
                    world.world_token(),
                    prefix,
                    head,
                    inputs,
                    depth,
                ),
            )
        })
    }

    pub fn read_refinements(&mut self) -> CodecResult<crate::refinements::Refinements> {
        let len = self.read_bounded_len(4)?;
        let mut refinements = crate::refinements::Refinements::default();
        self.set_refinements(Some(refinements.clone()));
        for _ in 0..len {
            let binder = self.read_declaration_parameter()?;
            let requirement = self.read_type_predicate()?;
            let origin = self.read_source_range()?;
            let parent = self.read_option(|dec| dec.read_usize())?;
            let application = self.read_option(|dec| dec.read_described_application())?;
            refinements
                .push_decoded(binder, requirement, origin, parent, application)
                .map_err(CodecError::InvalidValue)?;
            self.set_refinements(Some(refinements.clone()));
        }
        Ok(refinements)
    }

    pub fn read_description_literal(&mut self) -> CodecResult<DescriptionLiteral> {
        match self.read_u8()? {
            0 => Ok(DescriptionLiteral::Any),
            1 => {
                let slot = self.read_usize()?;
                let handle = self
                    .refinements
                    .as_ref()
                    .and_then(|w| w.handle(slot))
                    .ok_or(CodecError::InvalidValue("invalid refinement handle slot"))?;
                Ok(DescriptionLiteral::Refined(handle))
            }
            2 => self
                .read_described_application()
                .map(DescriptionLiteral::Application),
            tag => Err(CodecError::InvalidTag("DescriptionLiteral", u32::from(tag))),
        }
    }

    fn read_literal(&mut self) -> CodecResult<Literal> {
        Ok(match self.read_u8()? {
            0 => Literal::Description(self.read_description_literal()?),
            1 => Literal::PendingInteger {
                spelling: self.read_string()?,
                negative: self.read_bool()?,
            },
            2 => Literal::PendingFloat {
                spelling: self.read_string()?,
                negative: self.read_bool()?,
            },
            3 => Literal::BitVec {
                width: self.read_usize()?,
                words: self.read_vec(4, |dec| dec.read_u32())?,
            },
            4 => Literal::Float16(self.read_u16()?),
            5 => Literal::BFloat16(self.read_u16()?),
            6 => Literal::Float32(self.read_u32()?),
            7 => Literal::Float64(self.read_u64()?),
            8 => Literal::SignedInteger(self.read_i128()?),
            9 => Literal::UnsignedInteger(self.read_u128()?),
            10 => Literal::Bool(self.read_bool()?),
            11 => Literal::Char(self.read_char()?),
            12 => Literal::String(self.read_string()?),
            13 => Literal::Symbol(self.read_string()?),
            14 => Literal::Integer(self.read_string()?),
            15 => Literal::Float(self.read_string()?),
            tag => return Err(CodecError::InvalidTag("Literal", u32::from(tag))),
        })
    }

    fn read_contextual_literal(&mut self) -> CodecResult<ContextualLiteral> {
        Ok(match self.read_u8()? {
            0 => ContextualLiteral::Null,
            1 => ContextualLiteral::Unit,
            2 => ContextualLiteral::Symbol(self.read_string()?),
            3 => ContextualLiteral::Integer {
                spelling: self.read_string()?,
                negative: self.read_bool()?,
            },
            4 => ContextualLiteral::Float {
                spelling: self.read_string()?,
                negative: self.read_bool()?,
            },
            tag => return Err(CodecError::InvalidTag("ContextualLiteral", u32::from(tag))),
        })
    }

    fn read_bit_selection(&mut self) -> CodecResult<BitSelection> {
        Ok(match self.read_u8()? {
            0 => BitSelection::Static {
                start: self.read_usize()?,
                end: self.read_usize()?,
            },
            1 => BitSelection::Index(Box::new(self.read_expr()?)),
            2 => BitSelection::Window {
                start: Box::new(self.read_expr()?),
                end: Box::new(self.read_expr()?),
                width: self.read_usize()?,
            },
            tag => return Err(CodecError::InvalidTag("BitSelection", u32::from(tag))),
        })
    }

    fn read_clause_operands(&mut self) -> CodecResult<ClauseOperands> {
        let obs_len = self.read_bounded_len(2)?;
        let mut observations = BTreeMap::new();
        for _ in 0..obs_len {
            let slot = self.read_usize()?;
            let term = self.read_term()?;
            observations.insert(slot, term);
        }
        let statements = self.read_vec(1, |dec| dec.read_expr())?;
        let arguments = self.read_vec(1, |dec| dec.read_expr())?;
        Ok(ClauseOperands {
            observations,
            statements,
            arguments,
        })
    }

    fn read_normal_form_preparation(&mut self) -> CodecResult<NormalFormPreparation> {
        Ok(NormalFormPreparation {
            before: self.read_usize()?,
            expression: self.read_expr()?,
        })
    }

    fn read_normal_form_input_plan(&mut self) -> CodecResult<NormalFormInputPlan> {
        Ok(NormalFormInputPlan {
            order: self.read_vec(1, |dec| dec.read_usize())?,
            bindings: self.read_vec(2, |dec| dec.read_local_id())?,
            preparations: self.read_vec(1, |dec| dec.read_normal_form_preparation())?,
        })
    }

    fn read_normal_form_argument(&mut self) -> CodecResult<NormalFormArgument> {
        self.with_depth(|dec| match dec.read_u8()? {
            0 => Ok(NormalFormArgument::List {
                source: dec.read_source_range()?,
                items: dec.read_vec(1, |dec| dec.read_normal_form_argument())?,
            }),
            1 => Ok(NormalFormArgument::Value(dec.read_expr()?)),
            2 => Ok(NormalFormArgument::ListSpread(dec.read_expr()?)),
            3 => Ok(NormalFormArgument::Literal {
                source: dec.read_source_range()?,
                value: dec.read_contextual_literal()?,
            }),
            4 => Ok(NormalFormArgument::If {
                source: dec.read_source_range()?,
                condition: dec.read_expr()?,
                then_input: Box::new(dec.read_normal_form_argument()?),
                else_input: Box::new(dec.read_normal_form_argument()?),
            }),
            5 => Ok(NormalFormArgument::Block {
                source: dec.read_source_range()?,
                statements: dec.read_vec(1, |dec| dec.read_expr())?,
                result: dec.read_option(|dec| Ok(Box::new(dec.read_normal_form_argument()?)))?,
            }),
            6 => Ok(NormalFormArgument::Tuple {
                source: dec.read_source_range()?,
                items: dec.read_vec(1, |dec| dec.read_normal_form_argument())?,
            }),
            7 => Ok(NormalFormArgument::Match {
                source: dec.read_source_range()?,
                value: dec.read_expr()?,
                arms: dec.read_vec(1, |dec| {
                    Ok(NormalMatchArm {
                        pattern: dec.read_pattern()?,
                        guard: dec.read_option(|dec| dec.read_expr())?,
                        body: dec.read_normal_form_argument()?,
                    })
                })?,
            }),
            tag => Err(CodecError::InvalidTag("NormalFormArgument", u32::from(tag))),
        })
    }

    fn read_field_owner(&mut self) -> CodecResult<FieldOwner> {
        match self.read_u8()? {
            0 => Ok(FieldOwner::Nominal(self.read_declaration_id()?)),
            1 => Ok(FieldOwner::Anonymous),
            tag => Err(CodecError::InvalidTag("FieldOwner", u32::from(tag))),
        }
    }

    fn read_place(&mut self) -> CodecResult<Place> {
        Ok(Place {
            root: self.read_local_id()?,
            fields: self.read_vec(2, |dec| Ok((dec.read_field_owner()?, dec.read_usize()?)))?,
        })
    }

    fn read_argument_passing(&mut self) -> CodecResult<ArgumentPassing> {
        match self.read_u8()? {
            0 => Ok(ArgumentPassing::Value),
            1 => Ok(ArgumentPassing::ComptimeReference),
            2 => Ok(ArgumentPassing::ComptimeReferenceNoRebind),
            tag => Err(CodecError::InvalidTag("ArgumentPassing", u32::from(tag))),
        }
    }

    fn read_call_argument(&mut self) -> CodecResult<CallArgument> {
        Ok(CallArgument {
            passing: self.read_argument_passing()?,
            parameter: self.read_usize()?,
            is_default: self.read_bool()?,
            value: self.read_expr()?,
        })
    }

    fn read_capture(&mut self) -> CodecResult<Capture> {
        Ok(Capture {
            binding: self.read_local_id()?,
            ty: self.read_term()?,
            value: self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?,
        })
    }

    fn read_match_arm(&mut self) -> CodecResult<MatchArm> {
        Ok(MatchArm {
            pattern: self.read_pattern()?,
            guard: self.read_option(|dec| dec.read_expr())?,
            body: self.read_expr()?,
        })
    }

    fn read_effect_handler(&mut self) -> CodecResult<EffectHandler> {
        Ok(EffectHandler {
            operation: self.read_effect_operation()?,
            abi: self.read_effect_abi()?,
            signature: self.read_term()?,
            arms: self.read_vec(1, |dec| dec.read_match_arm())?,
            fallback: self.read_option(|dec| dec.read_usize())?,
        })
    }

    fn read_type_projections(&mut self) -> CodecResult<TypeProjections> {
        let len = self.read_bounded_len(2)?;
        let mut map = BTreeMap::new();
        for _ in 0..len {
            let slot = self.read_usize()?;
            let path = self.read_vec(1, |dec| match dec.read_u8()? {
                0 => Ok(TypeComponent::OptionalPayload),
                1 => Ok(TypeComponent::Pointee),
                tag => Err(CodecError::InvalidTag("TypeComponent", u32::from(tag))),
            })?;
            map.insert(slot, path);
        }
        Ok(TypeProjections(map))
    }

    fn read_checked_intrinsic(&mut self) -> CodecResult<CheckedIntrinsic> {
        let comptime = self.read_bool()?;
        let tag = IntrinsicTag {
            family: self.read_declaration_id()?,
            variant: self.read_usize()?,
        };
        let operation = intrinsic_op_from_tag(self.read_u16()?)?;
        let signature = match self.read_u8()? {
            0 => IntrinsicSignature::Concrete(self.read_primitive()?),
            1 => IntrinsicSignature::Pending(self.read_term()?),
            2 => IntrinsicSignature::Payload(self.read_term()?),
            tag => {
                return Err(CodecError::InvalidTag(
                    "intrinsics::Signature",
                    u32::from(tag),
                ));
            }
        };
        Ok(CheckedIntrinsic::from_codec_parts(
            comptime, tag, operation, signature,
        ))
    }

    pub fn read_pattern(&mut self) -> CodecResult<Pattern> {
        self.with_depth(|dec| match dec.read_u8()? {
            0 => Ok(Pattern::OptionalPresent(Box::new(dec.read_pattern()?))),
            1 => Ok(Pattern::OptionalAbsent),
            2 => Ok(Pattern::ErrorResult {
                label: dec.read_option(|dec| dec.read_term())?,
                inner: Box::new(dec.read_pattern()?),
            }),
            3 => Ok(Pattern::CodeEvidence {
                outputs: dec.read_vec(3, |dec| Ok((dec.read_local_id()?, dec.read_term()?)))?,
            }),
            4 => Ok(Pattern::NominalType {
                declaration: dec.read_declaration_id()?,
                fields: dec.read_vec(1, |dec| dec.read_pattern())?,
            }),
            5 => Ok(Pattern::Observe {
                binding: dec.read_local_id()?,
                inner: Box::new(dec.read_pattern()?),
            }),
            6 => Ok(Pattern::Then {
                first: Box::new(dec.read_pattern()?),
                value: Box::new(dec.read_expr()?),
                next: Box::new(dec.read_pattern()?),
            }),
            7 => Ok(Pattern::Guard {
                pattern: Box::new(dec.read_pattern()?),
                condition: Box::new(dec.read_expr()?),
            }),
            8 => Ok(Pattern::Remap {
                pattern: Box::new(dec.read_pattern()?),
                bindings: dec
                    .read_vec(4, |dec| Ok((dec.read_local_id()?, dec.read_local_id()?)))?,
            }),
            9 => Ok(Pattern::AnonymousRecord {
                names: dec.read_vec(1, |dec| dec.read_string())?,
                fields: dec.read_vec(1, |dec| dec.read_pattern())?,
            }),
            10 => Ok(Pattern::Record {
                declaration: dec.read_declaration_id()?,
                fields: dec.read_vec(1, |dec| dec.read_pattern())?,
            }),
            11 => Ok(Pattern::Tuple(dec.read_vec(1, |dec| dec.read_pattern())?)),
            12 => Ok(Pattern::TypeTuple(
                dec.read_vec(1, |dec| dec.read_pattern())?,
            )),
            13 => Ok(Pattern::NormalForm {
                head: dec.read_declaration_id()?,
                arguments: dec.read_vec(1, |dec| dec.read_pattern())?,
            }),
            14 => Ok(Pattern::Wild),
            15 => Ok(Pattern::Unit),
            16 => Ok(Pattern::Variant {
                declaration: dec.read_declaration_id()?,
                index: dec.read_usize()?,
                fields: dec.read_vec(1, |dec| dec.read_pattern())?,
            }),
            17 => Ok(Pattern::Literal(dec.read_literal()?)),
            18 => Ok(Pattern::Binding {
                binding: dec.read_local_id()?,
                inner: Box::new(dec.read_pattern()?),
            }),
            19 => Ok(Pattern::Or(dec.read_vec(1, |dec| dec.read_pattern())?)),
            tag => Err(CodecError::InvalidTag("Pattern", u32::from(tag))),
        })
    }

    pub fn read_expr(&mut self) -> CodecResult<Expr> {
        self.with_depth(|dec| {
            let ty = dec.read_term()?;
            let source = dec.read_source_range()?;
            let kind = dec.read_expr_kind()?;
            Ok(Expr { ty, source, kind })
        })
    }

    fn read_expr_kind(&mut self) -> CodecResult<ExprKind> {
        Ok(match self.read_u8()? {
            0 => ExprKind::OptionalPresent(Box::new(self.read_expr()?)),
            1 => ExprKind::OptionalAbsent,
            2 => ExprKind::OptionalType(Box::new(self.read_expr()?)),
            3 => ExprKind::TraitObjectType {
                interface: self.read_declaration_id()?,
                arguments: self.read_vec(1, |dec| dec.read_expr())?,
            },
            4 => ExprKind::DynCast(Box::new(DynCast {
                interface: self.read_interface_instance()?,
                subject: self.read_term()?,
                by_pointer: self.read_bool()?,
                value: Box::new(self.read_expr()?),
                env_arguments: self.read_vec(1, |dec| dec.read_expr())?,
                env_identities: self.read_vec(1, |dec| dec.read_term())?,
            })),
            5 => ExprKind::DynCall(Box::new(DynCall {
                interface: self.read_interface_instance()?,
                member: self.read_declaration_id()?,
                receiver: Box::new(self.read_expr()?),
                by_value_receiver: self.read_bool()?,
                arguments: self.read_vec(1, |dec| dec.read_call_argument())?,
                parameter_bindings: self.read_vec(2, |dec| dec.read_local_id())?,
            })),
            6 => ExprKind::ErrorConvert {
                conversion: match self.read_u8()? {
                    0 => Conversion::Success,
                    1 => Conversion::Failure,
                    2 => Conversion::Embed,
                    3 => Conversion::Product,
                    tag => {
                        return Err(CodecError::InvalidTag(
                            "error_results::Conversion",
                            u32::from(tag),
                        ));
                    }
                },
                value: Box::new(self.read_expr()?),
            },
            7 => ExprKind::EffectResume(Box::new(self.read_expr()?)),
            8 => ExprKind::EffectHandle {
                computation: Box::new(self.read_expr()?),
                handlers: self.read_vec(1, |dec| dec.read_effect_handler())?,
                outer: self.read_vec(1, |dec| dec.read_effect_operation())?,
            },
            9 => ExprKind::EffectRun {
                computation: Box::new(self.read_expr()?),
                slots: self.read_vec(1, |dec| dec.read_usize())?,
            },
            10 => ExprKind::EffectComputation {
                effects: self.read_vec(1, |dec| dec.read_effect_operation())?,
                body: Box::new(self.read_expr()?),
            },
            11 => ExprKind::EffectRequest {
                operation: self.read_effect_operation()?,
                abi: self.read_effect_abi()?,
                allowed_index: self.read_usize()?,
                signature: Box::new(self.read_term()?),
                arguments: self.read_vec(1, |dec| dec.read_expr())?,
            },
            12 => ExprKind::TypeValue(self.read_term()?),
            13 => ExprKind::ComptimeValue(self.read_term()?),
            14 => ExprKind::StagedValue(self.read_term()?),
            15 => ExprKind::BuildMetadata {
                owner: self.read_u64()?,
                selector: Box::new(self.read_expr()?),
                entries: self.read_vec(10, |dec| {
                    Ok((
                        dec.read_string()?,
                        dec.read_u64()?,
                        dec.read_option(|dec| dec.read_term())?,
                    ))
                })?,
            },
            16 => ExprKind::TypeList(self.read_vec(1, |dec| dec.read_expr())?),
            17 => ExprKind::Array(self.read_vec(1, |dec| dec.read_expr())?),
            18 => ExprKind::TypeListIndex(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            19 => ExprKind::ListLength(Box::new(self.read_expr()?)),
            20 => ExprKind::TupleLen(Box::new(self.read_expr()?)),
            21 => ExprKind::TupleElem(Box::new(self.read_expr()?)),
            22 => ExprKind::CompileError(Box::new(self.read_expr()?)),
            23 => ExprKind::EmitDiagnostic(Box::new(self.read_expr()?)),
            24 => ExprKind::BoundedStackBytes(Box::new(self.read_expr()?)),
            25 => ExprKind::NewtypeRepresentation(Box::new(self.read_expr()?)),
            26 => ExprKind::DefinitionAttributes(Box::new(self.read_expr()?)),
            27 => ExprKind::StructFieldTypes(Box::new(self.read_expr()?)),
            28 => ExprKind::StructFieldNames(Box::new(self.read_expr()?)),
            29 => ExprKind::RecordFieldTypes(Box::new(self.read_expr()?)),
            30 => ExprKind::RecordFieldNames(Box::new(self.read_expr()?)),
            31 => ExprKind::ReflectCallable(Box::new(self.read_expr()?)),
            32 => ExprKind::TypeId(Box::new(self.read_expr()?)),
            33 => ExprKind::ImplicitQuery {
                kind: match self.read_u8()? {
                    0 => ImplicitQueryKind::Caller,
                    1 => ImplicitQueryKind::Module,
                    2 => ImplicitQueryKind::Package,
                    3 => ImplicitQueryKind::File,
                    4 => ImplicitQueryKind::Line,
                    5 => ImplicitQueryKind::SourceSpan,
                    tag => {
                        return Err(CodecError::InvalidTag("ImplicitQueryKind", u32::from(tag)));
                    }
                },
                operand: Box::new(self.read_expr()?),
            },
            34 => ExprKind::TypeHasField {
                subject: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
            },
            35 => ExprKind::TypeFieldType {
                subject: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
            },
            36 => ExprKind::StructFieldType {
                subject: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
            },
            37 => ExprKind::FieldPtr {
                pointer: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
            },
            38 => ExprKind::FieldValue {
                value: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
            },
            39 => ExprKind::ComptimeFieldEntry {
                value: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
                ty: Box::new(self.read_expr()?),
            },
            40 => ExprKind::NamedField {
                value: Box::new(self.read_expr()?),
                name: self.read_string()?,
            },
            41 => ExprKind::ConstructStruct {
                fields: Box::new(self.read_expr()?),
            },
            42 => ExprKind::ConstructEnum {
                variant: Box::new(self.read_expr()?),
                fields: Box::new(self.read_expr()?),
            },
            43 => ExprKind::EnumVariantIndex(Box::new(self.read_expr()?)),
            44 => ExprKind::EnumVariantFieldPtr {
                pointer: Box::new(self.read_expr()?),
                variant: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
            },
            45 => ExprKind::TupleAppend {
                tuple: Box::new(self.read_expr()?),
                element: Box::new(self.read_expr()?),
            },
            46 => ExprKind::StructFieldSpans(Box::new(self.read_expr()?)),
            47 => ExprKind::RecordFieldSpans(Box::new(self.read_expr()?)),
            48 => ExprKind::DeclarationSpan(Box::new(self.read_expr()?)),
            49 => ExprKind::EnumVariantSpans(Box::new(self.read_expr()?)),
            50 => ExprKind::EnumVariantFieldSpans(Box::new(self.read_expr()?)),
            51 => ExprKind::ComptimeEnumVariantIndex(Box::new(self.read_expr()?)),
            52 => ExprKind::ComptimeEnumVariantFieldValues(Box::new(self.read_expr()?)),
            53 => ExprKind::BuildStruct(Box::new(self.read_expr()?)),
            54 => ExprKind::BuildNewtype(Box::new(self.read_expr()?)),
            55 => ExprKind::BuildEnum(Box::new(self.read_expr()?)),
            56 => ExprKind::EnumStructure {
                subject: Box::new(self.read_expr()?),
                query: match self.read_u8()? {
                    0 => EnumStructureQuery::GroupPaths,
                    1 => EnumStructureQuery::VariantPaths,
                    2 => EnumStructureQuery::Shapes,
                    3 => EnumStructureQuery::FieldNames,
                    4 => EnumStructureQuery::FieldTypes,
                    5 => EnumStructureQuery::SymbolValues,
                    6 => EnumStructureQuery::BitEncoding(match self.read_u8()? {
                        0 => EnumBitQuery::Width,
                        1 => EnumBitQuery::BaseType,
                        2 => EnumBitQuery::Masks,
                        3 => EnumBitQuery::Values,
                        4 => EnumBitQuery::Offsets,
                        tag => return Err(CodecError::InvalidTag("EnumBitQuery", u32::from(tag))),
                    }),
                    tag => {
                        return Err(CodecError::InvalidTag("EnumStructureQuery", u32::from(tag)));
                    }
                },
            },
            57 => ExprKind::ComptimeFunctionInstance {
                declaration: self.read_declaration_id()?,
                inputs: self.read_clause_operands()?,
            },
            58 => ExprKind::PlannedFunctionInstance {
                declaration: self.read_declaration_id()?,
                arguments: self.read_vec(1, |dec| dec.read_normal_form_argument())?,
                plan: self.read_option(|dec| dec.read_normal_form_input_plan())?,
            },
            59 => ExprKind::ObjectEdit {
                subject: Box::new(self.read_expr()?),
                operation: match self.read_u8()? {
                    0 => ObjectEditKind::Slice,
                    1 => ObjectEditKind::Concat,
                    2 => ObjectEditKind::Append,
                    3 => ObjectEditKind::Replace,
                    4 => ObjectEditKind::Remove,
                    tag => return Err(CodecError::InvalidTag("ObjectEditKind", u32::from(tag))),
                },
            },
            60 => ExprKind::ObjectQuery {
                subject: Box::new(self.read_expr()?),
                query: match self.read_u8()? {
                    0 => ObjectQueryKind::Length,
                    1 => ObjectQueryKind::Key,
                    2 => ObjectQueryKind::EntryType,
                    3 => ObjectQueryKind::Value,
                    4 => ObjectQueryKind::NamedValue,
                    tag => return Err(CodecError::InvalidTag("ObjectQueryKind", u32::from(tag))),
                },
            },
            61 => ExprKind::ListConcat(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            62 => ExprKind::AssociatedValue {
                interface: self.read_interface_instance()?,
                member: self.read_declaration_id()?,
                subject: self.read_term()?,
            },
            63 => ExprKind::BitVecType(Box::new(self.read_expr()?)),
            64 => ExprKind::TypeEqual(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            65 => ExprKind::TypeKind {
                kind: self.read_type_kind()?,
                operand: Box::new(self.read_expr()?),
            },
            66 => ExprKind::TypeNotSized {
                operand: Box::new(self.read_expr()?),
            },
            67 => ExprKind::TypeLayout {
                query: match self.read_u8()? {
                    0 => TypeLayoutQuery::SizeOf,
                    1 => TypeLayoutQuery::AlignOf,
                    2 => TypeLayoutQuery::StrideOf,
                    3 => TypeLayoutQuery::BitWidthOf,
                    4 => TypeLayoutQuery::FieldOffset,
                    5 => TypeLayoutQuery::VariantTagOffset,
                    6 => TypeLayoutQuery::HasNiche,
                    7 => TypeLayoutQuery::NeedsDrop,
                    tag => return Err(CodecError::InvalidTag("TypeLayoutQuery", u32::from(tag))),
                },
                operand: Box::new(self.read_expr()?),
            },
            68 => ExprKind::ScalarEqual(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            69 => ExprKind::TemplateEqual(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            70 => {
                ExprKind::ScalarLessEqual(Box::new(self.read_expr()?), Box::new(self.read_expr()?))
            }
            71 => ExprKind::ScalarLess(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            72 => ExprKind::ScalarGreater(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            73 => ExprKind::ScalarGreaterEqual(
                Box::new(self.read_expr()?),
                Box::new(self.read_expr()?),
            ),
            74 => ExprKind::NominalType {
                preparations: self.read_vec(1, |dec| dec.read_normal_form_preparation())?,
                bindings: self.read_option(|dec| dec.read_vec(2, |dec| dec.read_local_id()))?,
                order: self.read_option(|dec| dec.read_vec(1, |dec| dec.read_usize()))?,
                declaration: self.read_declaration_id()?,
                arguments: self.read_vec(1, |dec| dec.read_normal_form_argument())?,
            },
            75 => ExprKind::WithTypeInputs {
                projections: self.read_type_projections()?,
                preparations: self.read_vec(1, |dec| dec.read_normal_form_preparation())?,
                parameters: self.read_vec(9, |dec| dec.read_declaration_id())?,
                arguments: self.read_vec(1, |dec| dec.read_normal_form_argument())?,
                body: Box::new(self.read_expr()?),
            },
            76 => ExprKind::CheckTypeAlias {
                declaration: self.read_declaration_id()?,
                preparations: self.read_vec(1, |dec| dec.read_normal_form_preparation())?,
                bindings: self.read_option(|dec| dec.read_vec(2, |dec| dec.read_local_id()))?,
                order: self.read_option(|dec| dec.read_vec(1, |dec| dec.read_usize()))?,
                arguments: self.read_vec(1, |dec| dec.read_normal_form_argument())?,
                body: self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?,
            },
            77 => ExprKind::PointerType(Box::new(self.read_expr()?)),
            78 => ExprKind::AddressOf(Box::new(self.read_expr()?)),
            79 => ExprKind::ConstAddress {
                declaration: self.read_declaration_id()?,
                value: Box::new(self.read_expr()?),
            },
            80 => ExprKind::StaticAddress(self.read_declaration_id()?),
            81 => ExprKind::ReadPointer(Box::new(self.read_expr()?)),
            82 => ExprKind::PointerAnonymousField {
                pointer: Box::new(self.read_expr()?),
                name: self.read_string()?,
                index: self.read_usize()?,
            },
            83 => ExprKind::PointerField {
                pointer: Box::new(self.read_expr()?),
                declaration: self.read_declaration_id()?,
                index: self.read_usize()?,
            },
            84 => ExprKind::WritePointer {
                pointer: Box::new(self.read_expr()?),
                value: Box::new(self.read_expr()?),
            },
            85 => ExprKind::ClosureType {
                environment: self.read_vec(1, |dec| dec.read_expr())?,
                signature: Box::new(self.read_expr()?),
            },
            86 => ExprKind::FunctionType {
                comptime: self.read_bool()?,
                comptime_parameters: self.read_vec(1, |dec| dec.read_bool())?,
                parameters: self.read_vec(1, |dec| dec.read_expr())?,
            },
            87 => ExprKind::FunctionResultType {
                signature: Box::new(self.read_expr()?),
                result: Box::new(self.read_expr()?),
            },
            88 => ExprKind::NormalFormType {
                head: self.read_declaration_id()?,
                arguments: self.read_vec(1, |dec| dec.read_normal_form_argument())?,
                plan: self.read_option(|dec| dec.read_normal_form_input_plan())?,
            },
            89 => ExprKind::ApplyNormalForm {
                callee: Arc::new(self.read_expr()?),
                input_ids: self.read_vec(9, |dec| dec.read_declaration_id())?,
                arguments: self.read_vec(1, |dec| dec.read_normal_form_argument())?,
                plan: self.read_option(|dec| dec.read_normal_form_input_plan())?,
            },
            90 => ExprKind::FloatNegate(Box::new(self.read_expr()?)),
            91 => ExprKind::FloatBinary {
                op: match self.read_u8()? {
                    0 => FloatOp::Add,
                    1 => FloatOp::Subtract,
                    2 => FloatOp::Multiply,
                    3 => FloatOp::Divide,
                    4 => FloatOp::Remainder,
                    tag => return Err(CodecError::InvalidTag("FloatOp", u32::from(tag))),
                },
                left: Box::new(self.read_expr()?),
                right: Box::new(self.read_expr()?),
            },
            92 => ExprKind::IntegerNegate(Box::new(self.read_expr()?)),
            93 => ExprKind::IntegerBinary {
                op: match self.read_u8()? {
                    0 => IntegerOp::Add,
                    1 => IntegerOp::Subtract,
                    2 => IntegerOp::Multiply,
                    3 => IntegerOp::DivideTrunc,
                    4 => IntegerOp::RemainderTrunc,
                    5 => IntegerOp::Equal,
                    6 => IntegerOp::NotEqual,
                    7 => IntegerOp::Less,
                    8 => IntegerOp::LessEqual,
                    9 => IntegerOp::Greater,
                    10 => IntegerOp::GreaterEqual,
                    tag => return Err(CodecError::InvalidTag("IntegerOp", u32::from(tag))),
                },
                left: Box::new(self.read_expr()?),
                right: Box::new(self.read_expr()?),
            },
            94 => ExprKind::Literal(self.read_literal()?),
            95 => ExprKind::Local(self.read_local_id()?),
            96 => ExprKind::Function(self.read_declaration_id()?),
            97 => ExprKind::TraitMethod {
                method_arguments: self.read_vec(1, |dec| dec.read_term())?,
                interface_arguments: self.read_vec(1, |dec| dec.read_term())?,
                interface: self.read_declaration_id()?,
                member: self.read_declaration_id()?,
                subject: self.read_term()?,
            },
            98 => ExprKind::FunctionInstance {
                declaration: self.read_declaration_id()?,
                arguments: self.read_vec(1, |dec| dec.read_term())?,
            },
            99 => ExprKind::Closure {
                parameters: self.read_vec(2, |dec| dec.read_local_id())?,
                captures: self.read_vec(1, |dec| dec.read_capture())?,
                body: Arc::new(self.read_expr()?),
            },
            100 => ExprKind::Unit,
            101 => ExprKind::Variant {
                declaration: self.read_declaration_id()?,
                index: self.read_usize()?,
                fields: self.read_vec(1, |dec| dec.read_expr())?,
            },
            102 => ExprKind::Tuple(self.read_vec(1, |dec| dec.read_expr())?),
            103 => ExprKind::AnonymousRecord {
                fields: self.read_vec(1, |dec| dec.read_expr())?,
            },
            104 => ExprKind::Object {
                names: self.read_vec(1, |dec| dec.read_option(|dec| dec.read_string()))?,
                fields: self.read_vec(1, |dec| dec.read_expr())?,
            },
            105 => ExprKind::Record {
                declaration: self.read_declaration_id()?,
                fields: self.read_vec(1, |dec| dec.read_expr())?,
            },
            106 => ExprKind::Field {
                value: Box::new(self.read_expr()?),
                declaration: self.read_declaration_id()?,
                index: self.read_usize()?,
            },
            107 => ExprKind::AnonymousField {
                value: Box::new(self.read_expr()?),
                name: self.read_string()?,
                index: self.read_usize()?,
            },
            108 => ExprKind::Match {
                value: Box::new(self.read_expr()?),
                arms: self.read_vec(1, |dec| dec.read_match_arm())?,
            },
            109 => ExprKind::Block {
                statements: self.read_vec(1, |dec| dec.read_expr())?,
                result: self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?,
            },
            110 => ExprKind::CallPreparation {
                statements: self.read_vec(1, |dec| dec.read_expr())?,
                result: self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?,
            },
            111 => ExprKind::Let {
                binding: self.read_local_id()?,
                value: Box::new(self.read_expr()?),
            },
            112 => ExprKind::LetPattern {
                pattern: self.read_pattern()?,
                value: Box::new(self.read_expr()?),
                guard: self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?,
                otherwise: self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?,
            },
            113 => ExprKind::BitWritePointer {
                pointer: Box::new(self.read_expr()?),
                selections: self.read_vec(1, |dec| dec.read_bit_selection())?,
                value: Box::new(self.read_expr()?),
            },
            114 => ExprKind::BitUpdate {
                place: self.read_place()?,
                storage_type: self.read_term()?,
                selections: self.read_vec(1, |dec| dec.read_bit_selection())?,
                value: Box::new(self.read_expr()?),
            },
            115 => ExprKind::BitAssign {
                place: self.read_place()?,
                storage_type: self.read_term()?,
                start: self.read_usize()?,
                end: self.read_usize()?,
                value: Box::new(self.read_expr()?),
            },
            116 => ExprKind::Assign {
                place: self.read_place()?,
                value: Box::new(self.read_expr()?),
            },
            117 => ExprKind::Loop {
                identity: self.read_local_id()?,
                body: Box::new(self.read_expr()?),
            },
            118 => ExprKind::Break(self.read_local_id()?),
            119 => ExprKind::Continue(self.read_local_id()?),
            120 => ExprKind::RequirePredicate(Box::new(self.read_expr()?)),
            121 => ExprKind::EnsurePredicate(Box::new(self.read_expr()?)),
            122 => ExprKind::CheckPredicate(Box::new(self.read_expr()?)),
            123 => ExprKind::UnsafeScope(Box::new(self.read_expr()?)),
            124 => ExprKind::Intrinsic {
                tag: IntrinsicTag {
                    family: self.read_declaration_id()?,
                    variant: self.read_usize()?,
                },
                binding: self.read_option(|dec| dec.read_checked_intrinsic())?,
                inputs: self.read_vec(1, |dec| dec.read_expr())?,
            },
            125 => ExprKind::Discard(Box::new(self.read_expr()?)),
            126 => ExprKind::If {
                condition: Box::new(self.read_expr()?),
                then_branch: Box::new(self.read_expr()?),
                else_branch: self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?,
            },
            127 => ExprKind::Return(self.read_option(|dec| Ok(Box::new(dec.read_expr()?)))?),
            128 => ExprKind::Call {
                callee: Box::new(self.read_expr()?),
                arguments: self.read_vec(1, |dec| dec.read_call_argument())?,
                parameter_bindings: self.read_vec(2, |dec| dec.read_local_id())?,
                env_arguments: self.read_vec(1, |dec| dec.read_expr())?,
            },
            129 => ExprKind::BitIndex(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            130 => ExprKind::BitWindow {
                value: Box::new(self.read_expr()?),
                start: Box::new(self.read_expr()?),
                end: Box::new(self.read_expr()?),
            },
            131 => ExprKind::BitSlice {
                value: Box::new(self.read_expr()?),
                start: self.read_usize()?,
                end: self.read_usize()?,
            },
            132 => ExprKind::BitConvert(Box::new(self.read_expr()?)),
            133 => ExprKind::NewtypeConvert(Box::new(self.read_expr()?)),
            134 => ExprKind::BitEqual(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            135 => ExprKind::Snapshot(Box::new(self.read_expr()?)),
            136 => ExprKind::TakeBits(Box::new(self.read_expr()?)),
            137 => ExprKind::SymbolName(Box::new(self.read_expr()?)),
            138 => ExprKind::IntegerRepresentation(Box::new(self.read_expr()?)),
            139 => ExprKind::TryIntegerConvert(Box::new(self.read_expr()?)),
            140 => ExprKind::PrimitiveConvert(Box::new(self.read_expr()?)),
            141 => ExprKind::ComptimeIntegerConvert(Box::new(self.read_expr()?)),
            142 => ExprKind::TextQuery {
                subject: Box::new(self.read_expr()?),
                query: match self.read_u8()? {
                    0 => TextQueryKind::ByteLength,
                    1 => TextQueryKind::Byte,
                    2 => TextQueryKind::SymbolByteLength,
                    3 => TextQueryKind::SymbolByte,
                    4 => TextQueryKind::Slice,
                    5 => TextQueryKind::Concat,
                    6 => TextQueryKind::FromChar,
                    tag => return Err(CodecError::InvalidTag("TextQueryKind", u32::from(tag))),
                },
            },
            143 => ExprKind::EnumName(Box::new(self.read_expr()?)),
            144 => ExprKind::Not(Box::new(self.read_expr()?)),
            145 => ExprKind::BitConcat(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            146 => ExprKind::And(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            147 => ExprKind::Or(Box::new(self.read_expr()?), Box::new(self.read_expr()?)),
            148 => ExprKind::PublishLocalDef {
                template: self.read_declaration_id()?,
                captures: self.read_vec(3, |dec| Ok((dec.read_local_id()?, dec.read_expr()?)))?,
            },
            149 => ExprKind::ComptimeFloatConvert(Box::new(self.read_expr()?)),
            150 => ExprKind::TypeName(Box::new(self.read_expr()?)),
            151 => ExprKind::VariantFieldType {
                subject: Box::new(self.read_expr()?),
                variant: Box::new(self.read_expr()?),
                field: Box::new(self.read_expr()?),
            },
            152 => ExprKind::MemoryCellView(Box::new(self.read_expr()?)),
            153 => ExprKind::MemoryRefCellView {
                target: Box::new(self.read_expr()?),
                range: self.read_option(|dec| dec.read_expr().map(Box::new))?,
            },
            154 => ExprKind::MemoryViewRoot(match self.read_u8()? {
                0 => MemoryRootKind::Constant,
                1 => MemoryRootKind::Heap,
                2 => MemoryRootKind::Local,
                3 => MemoryRootKind::Global,
                4 => MemoryRootKind::Tls,
                5 => MemoryRootKind::External,
                tag => return Err(CodecError::InvalidTag("MemoryRootKind", u32::from(tag))),
            }),
            155 => ExprKind::MemoryViewUnion(self.read_vec(1, |dec| dec.read_expr())?),
            156 => ExprKind::MemoryViewEmpty,
            157 => ExprKind::MemoryStrView(Box::new(self.read_expr()?)),
            158 => ExprKind::MemoryEffectAtomic {
                kind: match self.read_u8()? {
                    0 => AtomicMemoryEffectKind::Read,
                    1 => AtomicMemoryEffectKind::Write,
                    2 => AtomicMemoryEffectKind::Kill,
                    3 => AtomicMemoryEffectKind::Move,
                    4 => AtomicMemoryEffectKind::Connect,
                    5 => AtomicMemoryEffectKind::System,
                    6 => AtomicMemoryEffectKind::Empty,
                    tag => {
                        return Err(CodecError::InvalidTag(
                            "AtomicMemoryEffectKind",
                            u32::from(tag),
                        ));
                    }
                },
                view: self.read_option(|dec| dec.read_expr().map(Box::new))?,
                target: self.read_option(|dec| dec.read_expr().map(Box::new))?,
            },
            159 => {
                ExprKind::MemoryEffectJoin(Box::new(self.read_expr()?), Box::new(self.read_expr()?))
            }
            160 => {
                ExprKind::MemorySeparated(Box::new(self.read_expr()?), Box::new(self.read_expr()?))
            }
            161 => ExprKind::AssertReachability {
                value: Box::new(self.read_expr()?),
                targets: self.read_vec(1, |dec| dec.read_expr())?,
            },
            162 => ExprKind::MemoryAddrPtr(Box::new(self.read_expr()?)),
            163 => ExprKind::StructFieldAttributes(Box::new(self.read_expr()?)),
            164 => ExprKind::EnumVariantAttributes(Box::new(self.read_expr()?)),
            165 => ExprKind::TypeQualified {
                qualifier: self.read_type_qualifier()?,
                operand: Box::new(self.read_expr()?),
            },
            tag => return Err(CodecError::InvalidTag("ExprKind", u32::from(tag))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intrinsic_operation_tags_match_all_table() {
        for (idx, &op) in IntrinsicOp::ALL.iter().enumerate() {
            let tag = intrinsic_op_tag(op);
            assert_eq!(usize::from(tag), idx);
            assert_eq!(intrinsic_op_from_tag(tag).unwrap(), op);
        }
    }
}
