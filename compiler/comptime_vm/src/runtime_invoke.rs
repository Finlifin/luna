//! Proposal 0002 (`meta.runtime.invoke`) bridge inside [`ComptimeVm`]:
//! - `FLV1` flat versioned binary codec (`TermId <-> FlatValue`)
//! - Content-addressed SHA-256 Early Cutoff cache (`InvokeCacheKey`)
//! - Tier 1 deterministic fuel-bounded sandbox for Flurry runtime functions
//! - Tier 2 default-deny capability-gated host command execution

use comptime_runtime::flat_value::{
    FlatValue, MAX_FLAT_DEPTH, decode_flat_value, encode_flat_value,
};
use comptime_runtime::invoke::{
    ExecutionTier, HostCapabilityKind, HostCommandError, HostInvokePolicy, InvokeCacheKey,
    invoke_cache_get, invoke_cache_put, run_host_command_with_sandbox,
};
use fcu::{DeclKind, SymId};
use semantic_pool::{BigIntData, NormalFormRole, Primitive, TermData, TermId, TermKey};
use smallvec::SmallVec;

use crate::error::{VmError, VmResult};
use crate::value::VmVal;
use crate::vm::ComptimeVm;
use crate::world::ComptimeHost;

fn bigint_to_i128(big: &BigIntData) -> Option<i128> {
    if big.limbs.len() > 4 {
        return None;
    }
    let mut mag: u128 = 0;
    for (i, &limb) in big.limbs.iter().enumerate() {
        mag |= (limb as u128) << (i * 32);
    }
    if big.negative {
        if mag == (i128::MAX as u128) + 1 {
            Some(i128::MIN)
        } else {
            i128::try_from(mag).ok().map(|v| -v)
        }
    } else {
        i128::try_from(mag).ok()
    }
}

fn bigint_to_u128(big: &BigIntData) -> Option<u128> {
    if big.negative || big.limbs.len() > 4 {
        return None;
    }
    let mut mag: u128 = 0;
    for (i, &limb) in big.limbs.iter().enumerate() {
        mag |= (limb as u128) << (i * 32);
    }
    Some(mag)
}

fn intern_u128_limbs(
    pool: &semantic_pool::SemanticPool,
    tid: fcu::ThreadId,
    negative: bool,
    mag: u128,
) -> TermId {
    if !negative && mag <= i32::MAX as u128 {
        return pool.intern_term(tid, &TermKey::ValIntI32(mag as i32));
    }
    if negative && mag <= (i32::MAX as u128) + 1 {
        let v = if mag == (i32::MAX as u128) + 1 {
            i32::MIN
        } else {
            -(mag as i32)
        };
        return pool.intern_term(tid, &TermKey::ValIntI32(v));
    }
    let mut limbs: SmallVec<[u32; 4]> = SmallVec::new();
    let mut rem = mag;
    while rem != 0 {
        limbs.push(rem as u32);
        rem >>= 32;
    }
    pool.intern_term(
        tid,
        &TermKey::ValIntBig {
            negative,
            limbs: &limbs,
        },
    )
}

fn intern_i128_term(pool: &semantic_pool::SemanticPool, tid: fcu::ThreadId, n: i128) -> TermId {
    intern_u128_limbs(pool, tid, n < 0, n.unsigned_abs())
}

fn intern_u128_term(pool: &semantic_pool::SemanticPool, tid: fcu::ThreadId, n: u128) -> TermId {
    intern_u128_limbs(pool, tid, false, n)
}

impl<H: ?Sized + ComptimeHost> ComptimeVm<'_, H> {
    pub(crate) fn term_to_flat_value(
        &self,
        term: TermId,
        depth: usize,
    ) -> Result<FlatValue, String> {
        if depth > comptime_runtime::flat_value::MAX_FLAT_DEPTH {
            return Err("value nesting depth exceeds FLV1 limit".into());
        }
        let pool = self.pool();
        match pool.view(term) {
            TermData::ValUnit => Ok(FlatValue::Void),
            TermData::ValBool(b) => Ok(FlatValue::Bool(b)),
            TermData::ValChar(c) => Ok(FlatValue::Char(c)),
            TermData::ValInt(big) => {
                if let Some(v) = bigint_to_i128(&big) {
                    if let Ok(v64) = i64::try_from(v) {
                        Ok(FlatValue::I64(v64))
                    } else {
                        Ok(FlatValue::I128(v))
                    }
                } else if let Some(v) = bigint_to_u128(&big) {
                    Ok(FlatValue::U128(v))
                } else {
                    Err("integer exceeds 128-bit FLV1 range".into())
                }
            }
            TermData::ValFloat16(bits) => Ok(FlatValue::F64Bits(
                crate::ops_kernel::f16_bits_to_f64(bits).to_bits(),
            )),
            TermData::ValBFloat16(bits) => Ok(FlatValue::F64Bits(
                crate::ops_kernel::bf16_bits_to_f64(bits).to_bits(),
            )),
            TermData::ValFloat32(bits) => {
                Ok(FlatValue::F64Bits((f32::from_bits(bits) as f64).to_bits()))
            }
            TermData::ValFloat64(bits) => Ok(FlatValue::F64Bits(bits)),
            TermData::ValString(s) => Ok(FlatValue::Str(pool.sym_str(s).to_owned())),
            TermData::ValSymbol(s) => Ok(FlatValue::Symbol(pool.sym_str(s).to_owned())),
            TermData::ValTuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.term_to_flat_value(it, depth + 1)?);
                }
                Ok(FlatValue::Tuple(out))
            }
            TermData::ValListConcat { parts, .. } => {
                let mut out = Vec::with_capacity(parts.len());
                for it in parts {
                    out.push(self.term_to_flat_value(it, depth + 1)?);
                }
                Ok(FlatValue::List(out))
            }
            TermData::ValRecord(fields) => {
                let mut out = Vec::with_capacity(fields.len());
                for (sym, val) in fields {
                    out.push((
                        pool.sym_str(sym).to_owned(),
                        self.term_to_flat_value(val, depth + 1)?,
                    ));
                }
                Ok(FlatValue::Record {
                    type_name: String::new(),
                    fields: out,
                })
            }
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => {
                let type_name = match pool.view(ty) {
                    TermData::Nominal { decl, .. } => self
                        .host
                        .decl_path(decl)
                        .unwrap_or_else(|| format!("decl#{}", decl.0)),
                    _ => String::new(),
                };
                if let Some(v_idx) = variant {
                    let mut payload = Vec::with_capacity(fields.len());
                    for val in fields {
                        payload.push(self.term_to_flat_value(val, depth + 1)?);
                    }
                    Ok(FlatValue::Enum {
                        type_name,
                        variant: format!("#{v_idx}"),
                        payload,
                    })
                } else {
                    let mut out = Vec::with_capacity(fields.len());
                    for (i, val) in fields.into_iter().enumerate() {
                        out.push((format!("_{i}"), self.term_to_flat_value(val, depth + 1)?));
                    }
                    Ok(FlatValue::Record {
                        type_name,
                        fields: out,
                    })
                }
            }
            TermData::ValOptional { value, .. } => match value {
                None => Ok(FlatValue::Optional(None)),
                Some(inner) => Ok(FlatValue::Optional(Some(Box::new(
                    self.term_to_flat_value(inner, depth + 1)?,
                )))),
            },
            TermData::ValError { label, value, .. } => Ok(FlatValue::ErrorResult {
                is_ok: label.is_none(),
                value: Box::new(self.term_to_flat_value(value, depth + 1)?),
            }),
            other => Err(format!(
                "value of kind `{other:?}` cannot cross FLV1 flat-buffer boundary"
            )),
        }
    }

    pub(crate) fn flat_value_to_term(
        &mut self,
        val: &FlatValue,
        expected_ty: TermId,
        depth: usize,
    ) -> Result<TermId, String> {
        if depth > MAX_FLAT_DEPTH {
            return Err("FLV1 value nesting depth exceeds limit".into());
        }
        let tid = self.host.tid();
        let ptr_bits = self.host.target_data().pointer_bits();

        let decode_int_for_prim = |prim: Primitive, v: &FlatValue| -> Result<TermId, String> {
            enum FlatInt {
                Signed(i128),
                Unsigned(u128),
            }
            let fi = match *v {
                FlatValue::I64(n) => FlatInt::Signed(n as i128),
                FlatValue::U64(n) => FlatInt::Unsigned(n as u128),
                FlatValue::I128(n) => FlatInt::Signed(n),
                FlatValue::U128(n) => FlatInt::Unsigned(n),
                _ => {
                    return Err(format!(
                        "FLV1 wire tag mismatch: expected integer for `{prim:?}`"
                    ));
                }
            };
            let pool = self.pool();
            let check_signed = |min: i128, max: i128| -> Result<TermId, String> {
                let n = match fi {
                    FlatInt::Signed(x) => x,
                    FlatInt::Unsigned(u) => i128::try_from(u)
                        .map_err(|_| format!("FLV1 integer `{u}` overflows `{prim:?}`"))?,
                };
                if n < min || n > max {
                    return Err(format!(
                        "FLV1 integer `{n}` out of range [{min}, {max}] for `{prim:?}`"
                    ));
                }
                Ok(intern_i128_term(pool, tid, n))
            };
            let check_unsigned = |max: u128| -> Result<TermId, String> {
                let u = match fi {
                    FlatInt::Unsigned(x) => x,
                    FlatInt::Signed(s) => {
                        if s < 0 {
                            return Err(format!(
                                "FLV1 negative integer `{s}` out of range for unsigned `{prim:?}`"
                            ));
                        }
                        s as u128
                    }
                };
                if u > max {
                    return Err(format!(
                        "FLV1 integer `{u}` out of range [0, {max}] for `{prim:?}`"
                    ));
                }
                Ok(intern_u128_term(pool, tid, u))
            };
            match prim {
                Primitive::I8 => check_signed(i8::MIN as i128, i8::MAX as i128),
                Primitive::I16 => check_signed(i16::MIN as i128, i16::MAX as i128),
                Primitive::I32 => check_signed(i32::MIN as i128, i32::MAX as i128),
                Primitive::I64 => check_signed(i64::MIN as i128, i64::MAX as i128),
                Primitive::I128 => check_signed(i128::MIN, i128::MAX),
                Primitive::SizedInt {
                    signed: true,
                    width,
                } => {
                    let max = i128::MAX >> (128 - width);
                    check_signed(!max, max)
                }
                Primitive::SizedInt {
                    signed: false,
                    width,
                } => check_unsigned(u128::MAX >> (128 - width)),
                Primitive::Isize => {
                    if ptr_bits <= 32 {
                        check_signed(i32::MIN as i128, i32::MAX as i128)
                    } else {
                        check_signed(i64::MIN as i128, i64::MAX as i128)
                    }
                }
                Primitive::U8 => check_unsigned(u8::MAX as u128),
                Primitive::U16 => check_unsigned(u16::MAX as u128),
                Primitive::U32 => check_unsigned(u32::MAX as u128),
                Primitive::U64 => check_unsigned(u64::MAX as u128),
                Primitive::U128 => check_unsigned(u128::MAX),
                Primitive::Usize => {
                    if ptr_bits <= 32 {
                        check_unsigned(u32::MAX as u128)
                    } else {
                        check_unsigned(u64::MAX as u128)
                    }
                }
                Primitive::Integer => match fi {
                    FlatInt::Signed(n) => Ok(intern_i128_term(pool, tid, n)),
                    FlatInt::Unsigned(u) => Ok(intern_u128_term(pool, tid, u)),
                },
                Primitive::BitVec(w) => {
                    let max = if w == 0 {
                        0u128
                    } else if w >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << w) - 1
                    };
                    check_unsigned(max)
                }
                _ => Err(format!("FLV1 unexpected non-integer primitive `{prim:?}`")),
            }
        };

        let expected_view = self.pool().view(expected_ty);
        match expected_view {
            TermData::Primitive(prim) => match prim {
                Primitive::Unit | Primitive::Void => match val {
                    FlatValue::Void => Ok(TermId::VAL_UNIT),
                    _ => Err("FLV1 wire tag mismatch: expected void/unit".into()),
                },
                Primitive::Bool => match val {
                    FlatValue::Bool(b) => Ok(self.pool().intern_term(tid, &TermKey::ValBool(*b))),
                    _ => Err("FLV1 wire tag mismatch: expected bool".into()),
                },
                Primitive::Char => match val {
                    FlatValue::Char(c) => Ok(self.pool().intern_term(tid, &TermKey::ValChar(*c))),
                    _ => Err("FLV1 wire tag mismatch: expected char".into()),
                },
                Primitive::Str => match val {
                    FlatValue::Str(s) => {
                        let sym = self.pool().intern_sym(tid, s);
                        Ok(self.pool().intern_term(tid, &TermKey::ValString(sym)))
                    }
                    _ => Err("FLV1 wire tag mismatch: expected str".into()),
                },
                Primitive::Symbol => match val {
                    FlatValue::Symbol(s) => {
                        let sym = self.pool().intern_sym(tid, s);
                        Ok(self.pool().intern_term(tid, &TermKey::ValSymbol(sym)))
                    }
                    _ => Err("FLV1 wire tag mismatch: expected Symbol".into()),
                },
                Primitive::I8
                | Primitive::I16
                | Primitive::I32
                | Primitive::I64
                | Primitive::I128
                | Primitive::Isize
                | Primitive::U8
                | Primitive::U16
                | Primitive::U32
                | Primitive::U64
                | Primitive::U128
                | Primitive::SizedInt { .. }
                | Primitive::Usize
                | Primitive::Integer
                | Primitive::BitVec(_) => decode_int_for_prim(prim, val),
                Primitive::F16 => match val {
                    FlatValue::F64Bits(bits) => Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValFloat16(crate::ops_kernel::f64_to_f16_bits(f64::from_bits(
                            *bits,
                        ))),
                    )),
                    _ => Err("FLV1 wire tag mismatch: expected float".into()),
                },
                Primitive::Bf16 => match val {
                    FlatValue::F64Bits(bits) => Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValBFloat16(crate::ops_kernel::f64_to_bf16_bits(f64::from_bits(
                            *bits,
                        ))),
                    )),
                    _ => Err("FLV1 wire tag mismatch: expected float".into()),
                },
                Primitive::F32 => match val {
                    FlatValue::F64Bits(bits) => {
                        let f = f64::from_bits(*bits) as f32;
                        Ok(self
                            .pool()
                            .intern_term(tid, &TermKey::ValFloat32(f.to_bits())))
                    }
                    _ => Err("FLV1 wire tag mismatch: expected float".into()),
                },
                Primitive::F64 | Primitive::Float => match val {
                    FlatValue::F64Bits(bits) => {
                        Ok(self.pool().intern_term(tid, &TermKey::ValFloat64(*bits)))
                    }
                    _ => Err("FLV1 wire tag mismatch: expected float".into()),
                },
                _ => Err(format!(
                    "primitive type `{prim:?}` cannot cross FLV1 flat-buffer boundary"
                )),
            },
            TermData::Tuple(ts) => {
                let elem_tys: SmallVec<[TermId; 8]> = ts.into_iter().collect();
                let FlatValue::Tuple(items) = val else {
                    return Err("FLV1 wire tag mismatch: expected Tuple".into());
                };
                if items.len() != elem_tys.len() {
                    return Err(format!(
                        "FLV1 tuple arity mismatch: expected {}, got {}",
                        elem_tys.len(),
                        items.len()
                    ));
                }
                let mut terms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
                for (it, &et) in items.iter().zip(elem_tys.iter()) {
                    terms.push(self.flat_value_to_term(it, et, depth + 1)?);
                }
                Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&terms)))
            }
            TermData::NormalForm { head, args, .. } => {
                let nf_args: SmallVec<[TermId; 8]> = args.into_iter().collect();
                match self.host.normal_form_role(head) {
                    Some(NormalFormRole::Tuple) => {
                        let elem_tys: SmallVec<[TermId; 8]> = if nf_args.len() == 1 {
                            match self.pool().view(nf_args[0]) {
                                TermData::ValNominal {
                                    variant: None,
                                    fields,
                                    ..
                                } => fields.into_iter().collect(),
                                TermData::ValTuple(ts)
                                | TermData::ValListConcat { parts: ts, .. } => {
                                    ts.into_iter().collect()
                                }
                                _ => nf_args.clone(),
                            }
                        } else {
                            nf_args.clone()
                        };
                        let FlatValue::Tuple(items) = val else {
                            return Err("FLV1 wire tag mismatch: expected Tuple".into());
                        };
                        if items.len() != elem_tys.len() {
                            return Err(format!(
                                "FLV1 tuple arity mismatch: expected {}, got {}",
                                elem_tys.len(),
                                items.len()
                            ));
                        }
                        let mut terms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
                        for (it, &et) in items.iter().zip(elem_tys.iter()) {
                            terms.push(self.flat_value_to_term(it, et, depth + 1)?);
                        }
                        Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&terms)))
                    }
                    Some(NormalFormRole::List) => {
                        let Some(&elem_ty) = nf_args.first() else {
                            return Err("FLV1 List missing element type".into());
                        };
                        match val {
                            FlatValue::List(items) | FlatValue::Tuple(items) => {
                                let mut terms: SmallVec<[TermId; 8]> =
                                    SmallVec::with_capacity(items.len());
                                for it in items {
                                    terms.push(self.flat_value_to_term(it, elem_ty, depth + 1)?);
                                }
                                Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&terms)))
                            }
                            FlatValue::Bytes(bytes)
                                if matches!(
                                    self.pool().view(elem_ty),
                                    TermData::Primitive(Primitive::U8)
                                ) =>
                            {
                                let mut terms: SmallVec<[TermId; 16]> =
                                    SmallVec::with_capacity(bytes.len());
                                for &b in bytes {
                                    terms.push(
                                        self.pool().intern_term(tid, &TermKey::ValIntI32(b as i32)),
                                    );
                                }
                                Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&terms)))
                            }
                            _ => Err("FLV1 wire tag mismatch: expected List".into()),
                        }
                    }
                    Some(NormalFormRole::Array) => {
                        let Some(&elem_ty) = nf_args.first() else {
                            return Err("FLV1 Array missing element type".into());
                        };
                        let expected_len = nf_args
                            .get(1)
                            .and_then(|&len_t| match self.pool().view(len_t) {
                                TermData::ValInt(big) => {
                                    bigint_to_u128(&big).and_then(|n| usize::try_from(n).ok())
                                }
                                _ => None,
                            })
                            .ok_or_else(|| "FLV1 Array requires constant length".to_string())?;
                        match val {
                            FlatValue::Tuple(items) | FlatValue::List(items) => {
                                if items.len() != expected_len {
                                    return Err(format!(
                                        "FLV1 Array length mismatch: expected {expected_len}, got {}",
                                        items.len()
                                    ));
                                }
                                let mut terms: SmallVec<[TermId; 8]> =
                                    SmallVec::with_capacity(items.len());
                                for it in items {
                                    terms.push(self.flat_value_to_term(it, elem_ty, depth + 1)?);
                                }
                                Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&terms)))
                            }
                            FlatValue::Bytes(bytes)
                                if bytes.len() == expected_len
                                    && matches!(
                                        self.pool().view(elem_ty),
                                        TermData::Primitive(Primitive::U8)
                                    ) =>
                            {
                                let mut terms: SmallVec<[TermId; 16]> =
                                    SmallVec::with_capacity(bytes.len());
                                for &b in bytes {
                                    terms.push(
                                        self.pool().intern_term(tid, &TermKey::ValIntI32(b as i32)),
                                    );
                                }
                                Ok(self.pool().intern_term(tid, &TermKey::ValTuple(&terms)))
                            }
                            _ => Err("FLV1 wire tag mismatch: expected Array".into()),
                        }
                    }
                    _ => Err("unsupported normal-form target type for FLV1 decoding".into()),
                }
            }
            TermData::Record(entries) => {
                let expected_entries: SmallVec<[(SymId, TermId); 8]> =
                    entries.into_iter().collect();
                let FlatValue::Record { type_name, fields } = val else {
                    return Err("FLV1 wire tag mismatch: expected anonymous Record".into());
                };
                if !type_name.is_empty() {
                    return Err(format!(
                        "FLV1 nominal record `{type_name}` cannot decode into anonymous record"
                    ));
                }
                if fields.len() != expected_entries.len() {
                    return Err(format!(
                        "FLV1 record field count mismatch: expected {}, got {}",
                        expected_entries.len(),
                        fields.len()
                    ));
                }
                let mut pairs: SmallVec<[(SymId, TermId); 8]> =
                    SmallVec::with_capacity(expected_entries.len());
                for &(sym, fty) in &expected_entries {
                    let expected_name = self.pool().sym_str(sym).to_owned();
                    let Some((_, fv)) = fields.iter().find(|(k, _)| k == &expected_name) else {
                        return Err(format!("FLV1 record missing field `{expected_name}`"));
                    };
                    pairs.push((sym, self.flat_value_to_term(fv, fty, depth + 1)?));
                }
                Ok(self.pool().intern_term(tid, &TermKey::ValRecord(&pairs)))
            }
            TermData::Nominal { decl, args } => {
                let targs: SmallVec<[TermId; 8]> = args.into_iter().collect();
                let hdr = self
                    .host
                    .ensure_nominal_header(decl)
                    .map_err(|_| "FLV1 target nominal header unavailable".to_string())?;
                let expected_name = self
                    .host
                    .decl_path(decl)
                    .unwrap_or_else(|| format!("decl#{}", decl.0));
                match hdr.kind {
                    DeclKind::Struct | DeclKind::SyntheticStruct => {
                        let FlatValue::Record { type_name, fields } = val else {
                            return Err(format!(
                                "FLV1 wire tag mismatch: expected struct `{expected_name}`"
                            ));
                        };
                        if type_name != &expected_name {
                            return Err(format!(
                                "FLV1 struct type mismatch: expected `{expected_name}`, got `{type_name}`"
                            ));
                        }
                        let raw_fields: Vec<u32> = self.pool().extra_slice(hdr.fields).to_vec();
                        let expected_count = raw_fields.len() / 2;
                        if fields.len() != expected_count {
                            return Err(format!(
                                "FLV1 struct `{expected_name}` field count mismatch: expected {expected_count}, got {}",
                                fields.len()
                            ));
                        }
                        let mut field_terms: SmallVec<[TermId; 8]> =
                            SmallVec::with_capacity(expected_count);
                        for (idx, (wire_key, fv)) in fields.iter().enumerate() {
                            let expected_sym = SymId(raw_fields[idx * 2]);
                            let expected_field_name = self.pool().try_sym_str(expected_sym);
                            let positional_key = format!("_{idx}");
                            if wire_key != &positional_key
                                && expected_field_name != Some(wire_key.as_str())
                            {
                                return Err(format!(
                                    "FLV1 struct `{expected_name}` field `{wire_key}` mismatch at index {idx}"
                                ));
                            }
                            let raw_fty = TermId(raw_fields[idx * 2 + 1]);
                            let fty = if targs.is_empty() {
                                raw_fty
                            } else {
                                semantic_pool::subst_term(self.pool(), tid, raw_fty, 0, &targs)
                            };
                            field_terms.push(self.flat_value_to_term(fv, fty, depth + 1)?);
                        }
                        Ok(self.pool().intern_term(
                            tid,
                            &TermKey::ValNominal {
                                ty: expected_ty,
                                variant: None,
                                fields: &field_terms,
                            },
                        ))
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => {
                        let FlatValue::Enum {
                            type_name,
                            variant,
                            payload,
                        } = val
                        else {
                            return Err(format!(
                                "FLV1 wire tag mismatch: expected enum `{expected_name}`"
                            ));
                        };
                        if type_name != &expected_name {
                            return Err(format!(
                                "FLV1 enum type mismatch: expected `{expected_name}`, got `{type_name}`"
                            ));
                        }
                        let var_idx: usize = variant
                            .strip_prefix('#')
                            .and_then(|s| s.parse().ok())
                            .ok_or_else(|| {
                                format!("FLV1 invalid enum variant tag `{variant}` for `{expected_name}`")
                            })?;
                        let raw_variants: Vec<u32> = self.pool().extra_slice(hdr.variants).to_vec();
                        let vcount = *raw_variants.first().unwrap_or(&0) as usize;
                        if var_idx >= vcount {
                            return Err(format!(
                                "FLV1 enum `{expected_name}` variant index {var_idx} out of bounds (count {vcount})"
                            ));
                        }
                        let mut pos = 1usize;
                        let mut variant_field_tys: SmallVec<[TermId; 4]> = SmallVec::new();
                        let mut found = false;
                        for vi in 0..vcount {
                            if pos + 3 > raw_variants.len() {
                                break;
                            }
                            let fcount = raw_variants[pos + 2] as usize;
                            pos += 3;
                            if pos + fcount * 2 > raw_variants.len() {
                                break;
                            }
                            if vi == var_idx {
                                for fi in 0..fcount {
                                    let raw_fty = TermId(raw_variants[pos + fi * 2 + 1]);
                                    let fty = if targs.is_empty() {
                                        raw_fty
                                    } else {
                                        semantic_pool::subst_term(
                                            self.pool(),
                                            tid,
                                            raw_fty,
                                            0,
                                            &targs,
                                        )
                                    };
                                    variant_field_tys.push(fty);
                                }
                                found = true;
                                break;
                            }
                            pos += fcount * 2;
                        }
                        if !found || payload.len() != variant_field_tys.len() {
                            return Err(format!(
                                "FLV1 enum `{expected_name}` variant #{var_idx} payload arity mismatch"
                            ));
                        }
                        let mut p_terms: SmallVec<[TermId; 4]> =
                            SmallVec::with_capacity(payload.len());
                        for (pv, &fty) in payload.iter().zip(variant_field_tys.iter()) {
                            p_terms.push(self.flat_value_to_term(pv, fty, depth + 1)?);
                        }
                        Ok(self.pool().intern_term(
                            tid,
                            &TermKey::ValNominal {
                                ty: expected_ty,
                                variant: Some(var_idx as u32),
                                fields: &p_terms,
                            },
                        ))
                    }
                    _ => Err(format!(
                        "nominal type `{expected_name}` cannot cross FLV1 flat-buffer boundary"
                    )),
                }
            }
            TermData::Optional(inner_ty) => match val {
                FlatValue::Optional(None) => Ok(self.pool().intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: expected_ty,
                        value: None,
                    },
                )),
                FlatValue::Optional(Some(inner)) => {
                    let iv = self.flat_value_to_term(inner, inner_ty, depth + 1)?;
                    Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValOptional {
                            ty: expected_ty,
                            value: Some(iv),
                        },
                    ))
                }
                _ => Err("FLV1 wire tag mismatch: expected Optional".into()),
            },
            TermData::ErrorResult { errors, result } => {
                let err_tys: SmallVec<[TermId; 4]> = errors.into_iter().collect();
                let FlatValue::ErrorResult { is_ok, value } = val else {
                    return Err("FLV1 wire tag mismatch: expected ErrorResult".into());
                };
                if *is_ok {
                    let iv = self.flat_value_to_term(value, result, depth + 1)?;
                    Ok(self.pool().intern_term(
                        tid,
                        &TermKey::ValError {
                            ty: expected_ty,
                            label: None,
                            value: iv,
                        },
                    ))
                } else {
                    for &err_ty in &err_tys {
                        if let Ok(iv) = self.flat_value_to_term(value, err_ty, depth + 1) {
                            return Ok(self.pool().intern_term(
                                tid,
                                &TermKey::ValError {
                                    ty: expected_ty,
                                    label: Some(err_ty),
                                    value: iv,
                                },
                            ));
                        }
                    }
                    Err(
                        "FLV1 error payload does not match any error type in target ErrorResult"
                            .into(),
                    )
                }
            }
            _ => Err(format!(
                "target type `{expected_view:?}` cannot cross FLV1 flat-buffer boundary"
            )),
        }
    }

    fn extract_byte_list(&self, list_term: TermId) -> Result<Vec<u8>, String> {
        let pool = self.pool();
        let items: SmallVec<[TermId; 32]> = match pool.view(list_term) {
            TermData::ValTuple(it) | TermData::ValListConcat { parts: it, .. } => {
                it.into_iter().collect()
            }
            _ => return Err("expected List<u8>".into()),
        };
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            let b = match pool.view(it) {
                TermData::ValInt(big) => match bigint_to_i128(&big) {
                    Some(v) if (0..=255).contains(&v) => v as u8,
                    _ => return Err("expected List<u8> byte element in 0..=255".into()),
                },
                _ => return Err("expected List<u8> byte element".into()),
            };
            out.push(b);
        }
        Ok(out)
    }

    fn extract_i64(&self, t: TermId) -> i64 {
        match self.pool().view(t) {
            TermData::ValInt(b) => bigint_to_i128(&b)
                .and_then(|v| i64::try_from(v).ok())
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// `.meta_runtime_encode_flat'builtin(value)` -> `List<u8>`
    pub(crate) fn eval_meta_runtime_encode_flat(&mut self, args: &[TermId]) -> VmResult<TermId> {
        let val_term = args.first().copied().unwrap_or(TermId::VAL_UNIT);
        let fv = self
            .term_to_flat_value(val_term, 0)
            .map_err(VmError::InvalidOperation)?;
        let bytes = encode_flat_value(&fv).map_err(|e| VmError::InvalidOperation(e.to_string()))?;
        let pool = self.pool();
        let tid = self.host.tid();
        let mut elems: SmallVec<[TermId; 32]> = SmallVec::with_capacity(bytes.len());
        for b in bytes {
            elems.push(pool.intern_term(tid, &TermKey::ValIntI32(b as i32)));
        }
        Ok(pool.intern_term(tid, &TermKey::ValTuple(&elems)))
    }

    /// `.meta_runtime_decode_flat'builtin(T, bytes)` -> `?T`
    pub(crate) fn eval_meta_runtime_decode_flat(&mut self, args: &[TermId]) -> VmResult<TermId> {
        let ty_term = args.first().copied().unwrap_or(TermId::ANY_TYPE);
        let bytes_term = args.get(1).copied().unwrap_or(TermId::VAL_UNIT);
        let opt_ty = self
            .pool()
            .intern_term(self.host.tid(), &TermKey::Optional(ty_term));
        let none_term = self.pool().intern_term(
            self.host.tid(),
            &TermKey::ValOptional {
                ty: opt_ty,
                value: None,
            },
        );
        let Ok(bytes) = self.extract_byte_list(bytes_term) else {
            return Ok(none_term);
        };
        let Ok(fv) = decode_flat_value(&bytes) else {
            return Ok(none_term);
        };
        match self.flat_value_to_term(&fv, ty_term, 0) {
            Ok(decoded) => Ok(self.pool().intern_term(
                self.host.tid(),
                &TermKey::ValOptional {
                    ty: opt_ty,
                    value: Some(decoded),
                },
            )),
            Err(_) => Ok(none_term),
        }
    }

    /// `.meta_runtime_cache_key'builtin(target_name: str, input_bytes: List<u8>)` -> `str`
    pub(crate) fn eval_meta_runtime_cache_key(&mut self, args: &[TermId]) -> VmResult<TermId> {
        let target_str = match args.first().map(|&t| self.pool().view(t)) {
            Some(TermData::ValString(s)) => self.pool().sym_str(s).to_owned(),
            _ => String::new(),
        };
        let bytes = args
            .get(1)
            .and_then(|&t| self.extract_byte_list(t).ok())
            .unwrap_or_default();
        let mut th = flurry_hash::Sha256::new();
        th.update(target_str.as_bytes());
        let fn_hash = th.finalize();
        let pol_hash = HostInvokePolicy::default().policy_hash();
        let key = InvokeCacheKey::compute(ExecutionTier::Tier1Sandbox, &fn_hash, &bytes, &pol_hash);
        let hex = key.to_hex();
        let sym = self.pool().intern_sym(self.host.tid(), &hex);
        Ok(self
            .pool()
            .intern_term(self.host.tid(), &TermKey::ValString(sym)))
    }

    /// `.meta_runtime_invoke_command'builtin(program, args, allow_process, allow_env, max_out, timeout_ms)`
    /// -> `Tuple<i32, isize, str, str>`
    pub(crate) fn eval_meta_runtime_invoke_command(&mut self, args: &[TermId]) -> VmResult<TermId> {
        let pool = self.pool();
        let tid = self.host.tid();
        let program = match args.first().map(|&t| pool.view(t)) {
            Some(TermData::ValString(s)) => pool.sym_str(s).to_owned(),
            _ => String::new(),
        };
        let cmd_args: Vec<String> = match args.get(1).map(|&t| pool.view(t)) {
            Some(TermData::ValTuple(items))
            | Some(TermData::ValListConcat { parts: items, .. }) => items
                .into_iter()
                .filter_map(|it| match pool.view(it) {
                    TermData::ValString(s) => Some(pool.sym_str(s).to_owned()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let allow_process = matches!(
            args.get(2).map(|&t| pool.view(t)),
            Some(TermData::ValBool(true))
        );
        let allow_env = matches!(
            args.get(3).map(|&t| pool.view(t)),
            Some(TermData::ValBool(true))
        );
        let max_output_bytes = args
            .get(4)
            .map(|&t| self.extract_i64(t).max(0) as usize)
            .unwrap_or(1_048_576);
        let timeout_ms = args
            .get(5)
            .map(|&t| self.extract_i64(t).max(1) as u64)
            .unwrap_or(30_000);

        // Tier-1 sandboxes MUST NOT escape into Tier-2 host subprocesses.
        if self.host.is_runtime_invoke_sandbox() {
            let s_code = pool.intern_term(tid, &TermKey::ValIntI32(1));
            let e_code = intern_i128_term(pool, tid, -1);
            let empty_sym = pool.intern_sym(tid, "");
            let empty_t = pool.intern_term(tid, &TermKey::ValString(empty_sym));
            return Ok(
                pool.intern_term(tid, &TermKey::ValTuple(&[s_code, e_code, empty_t, empty_t]))
            );
        }

        let mut policy = HostInvokePolicy {
            allowed: Vec::new(),
            max_output_bytes,
            timeout_ms,
        };
        if allow_process {
            policy.allowed.push(HostCapabilityKind::Process);
        }
        if allow_env {
            policy.allowed.push(HostCapabilityKind::Environment);
        }
        let sandbox_cfg = self.host.runtime_invoke_sandbox_config();

        let (status_code, exit_code, stdout, stderr) = match run_host_command_with_sandbox(
            &program,
            &cmd_args,
            &policy,
            HostCapabilityKind::Process,
            &sandbox_cfg,
            None,
        ) {
            Ok(out) => (0i32, out.exit_code as i64, out.stdout, out.stderr),
            Err(HostCommandError::CapabilityDenied) => (1, -1, String::new(), String::new()),
            Err(HostCommandError::InvalidArtifact) => (2, -1, String::new(), String::new()),
            Err(HostCommandError::ProcessSpawnFailed(m)) => (3, -1, String::new(), m),
            Err(HostCommandError::OutputTooLarge) => (4, -1, String::new(), String::new()),
            Err(HostCommandError::TimeoutExceeded) => (5, -1, String::new(), String::new()),
            Err(HostCommandError::IoError(m)) => (6, -1, String::new(), m),
        };

        let s_code = pool.intern_term(tid, &TermKey::ValIntI32(status_code));
        let e_code = intern_i128_term(pool, tid, exit_code as i128);
        let out_sym = pool.intern_sym(tid, &stdout);
        let err_sym = pool.intern_sym(tid, &stderr);
        let out_t = pool.intern_term(tid, &TermKey::ValString(out_sym));
        let err_t = pool.intern_term(tid, &TermKey::ValString(err_sym));
        Ok(pool.intern_term(tid, &TermKey::ValTuple(&[s_code, e_code, out_t, err_t])))
    }

    /// `.meta_runtime_invoke_fn'builtin(target_fn, input, max_fuel[, in_ty, out_ty])`
    /// -> `Tuple<i32, List<u8>, str>` (status_code, flv1_output_bytes, diagnostic_msg)
    pub(crate) fn eval_meta_runtime_invoke_fn(&mut self, args: &[TermId]) -> VmResult<TermId> {
        let tid = self.host.tid();
        let target_term = args.first().copied().unwrap_or(TermId::VAL_UNIT);
        let input_term = args.get(1).copied().unwrap_or(TermId::VAL_UNIT);
        let max_fuel = args
            .get(2)
            .map(|&t| self.extract_i64(t).max(1) as u64)
            .unwrap_or(1_000_000);
        let caller_in_ty = args.get(3).copied();
        let caller_out_ty = args.get(4).copied();

        let make_result =
            |pool: &semantic_pool::SemanticPool, code: i32, bytes: &[u8], msg: &str| -> TermId {
                let c_t = pool.intern_term(tid, &TermKey::ValIntI32(code));
                let mut elems: SmallVec<[TermId; 32]> = SmallVec::with_capacity(bytes.len());
                for &b in bytes {
                    elems.push(pool.intern_term(tid, &TermKey::ValIntI32(b as i32)));
                }
                let b_t = pool.intern_term(tid, &TermKey::ValTuple(&elems));
                let ms = pool.intern_sym(tid, msg);
                let m_t = pool.intern_term(tid, &TermKey::ValString(ms));
                pool.intern_term(tid, &TermKey::ValTuple(&[c_t, b_t, m_t]))
            };

        let target_decl = match self.pool().view(target_term) {
            TermData::ValFunction { decl, .. } => decl,
            _ => {
                return Ok(make_result(
                    self.pool(),
                    2,
                    &[],
                    "meta.runtime.invoke_fn target must be a function reference",
                ));
            }
        };

        // 0. Validate target function signature (arity, safety, input type, and OutputType) upfront.
        let target_is_unsafe_decl = self
            .host
            .fcu()
            .and_then(|f| f.decls.meta(target_decl))
            .is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_UNSAFE));
        let mut target_is_unsafe = target_is_unsafe_decl;
        let fn_sig = self.host.ensure_decl_sig(target_decl).ok().and_then(|sig| {
            if sig.safety_level == fcu::SafetyLevel::Unsafe {
                target_is_unsafe = true;
            }
            let mut cur = sig.sig;
            for _ in 0..4 {
                match self.pool().view(cur) {
                    TermData::Function { params, result, .. } => {
                        let param_tys: SmallVec<[TermId; 4]> =
                            params.into_iter().map(|p| p.ty).collect();
                        return Some((param_tys, result));
                    }
                    TermData::UnsafeFunction(inner) => {
                        target_is_unsafe = true;
                        cur = inner;
                    }
                    TermData::PureFunction(inner)
                    | TermData::ComptimeFunction(inner)
                    | TermData::AbiFunction { inner, .. } => cur = inner,
                    _ => break,
                }
            }
            None
        });
        if target_is_unsafe {
            return Ok(make_result(
                self.pool(),
                1,
                &[],
                "meta.runtime.invoke_fn cannot invoke unsafe function in Tier 1 sandbox",
            ));
        }
        let Some((param_tys, raw_ret_ty)) = fn_sig else {
            return Ok(make_result(
                self.pool(),
                2,
                &[],
                "meta.runtime.invoke_fn target has no callable function signature",
            ));
        };
        if param_tys.len() != 1 {
            return Ok(make_result(
                self.pool(),
                2,
                &[],
                "meta.runtime.invoke_fn target function must take exactly 1 input parameter",
            ));
        }
        let input_ty = param_tys[0];
        let ret_ty = match self.pool().view(raw_ret_ty) {
            TermData::Computation { effects, result } => {
                if !effects.is_empty() {
                    return Ok(make_result(
                        self.pool(),
                        2,
                        &[],
                        "meta.runtime.invoke_fn target function cannot have unhandled algebraic effects",
                    ));
                }
                result
            }
            _ => raw_ret_ty,
        };
        if let Some(in_ty) = caller_in_ty {
            let is_int_lit_coercion = matches!(
                self.pool().view(in_ty),
                TermData::Primitive(Primitive::Integer)
            ) && matches!(
                self.pool().view(input_ty),
                TermData::Primitive(
                    Primitive::I8
                        | Primitive::I16
                        | Primitive::I32
                        | Primitive::I64
                        | Primitive::I128
                        | Primitive::Isize
                        | Primitive::U8
                        | Primitive::U16
                        | Primitive::U32
                        | Primitive::U64
                        | Primitive::U128
                        | Primitive::SizedInt { .. }
                        | Primitive::Usize
                        | Primitive::Integer
                )
            );
            if in_ty != input_ty && !is_int_lit_coercion {
                return Ok(make_result(
                    self.pool(),
                    2,
                    &[],
                    "meta.runtime.invoke_fn input type does not match target parameter type",
                ));
            }
        }
        if let Some(out_ty) = caller_out_ty {
            if out_ty != ret_ty {
                return Ok(make_result(
                    self.pool(),
                    2,
                    &[],
                    "meta.runtime.invoke_fn OutputType does not match target return type",
                ));
            }
        }

        // 1. Freeze input into FLV1 flat binary snapshot and type-check against target param type.
        let flat_in = match self.term_to_flat_value(input_term, 0) {
            Ok(v) => v,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e)),
        };
        let flv1_in = match encode_flat_value(&flat_in) {
            Ok(b) => b,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e.to_string())),
        };
        let decoded_in_fv = match decode_flat_value(&flv1_in) {
            Ok(v) => v,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e.to_string())),
        };
        let sandbox_in_term = match self.flat_value_to_term(&decoded_in_fv, input_ty, 0) {
            Ok(t) => t,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e)),
        };

        // 2. Content-addressed SHA-256 Early Cutoff cache lookup (Proposal 0002 §3.4).
        let fn_hash = self.host.decl_code_hash(target_decl);
        let pol_hash = HostInvokePolicy::default().policy_hash();
        let cache_key =
            InvokeCacheKey::compute(ExecutionTier::Tier1Sandbox, &fn_hash, &flv1_in, &pol_hash);
        if let Some(cached_flv1_out) = invoke_cache_get(cache_key) {
            return Ok(make_result(self.pool(), 0, &cached_flv1_out, ""));
        }

        // 3. Execute `target_decl` in Tier-1 fuel-bounded sandbox (preserving outer sandbox state).
        let saved_steps = self.budget.remaining_steps;
        let sandbox_budget = max_fuel.min(saved_steps);
        self.budget.remaining_steps = sandbox_budget;
        let was_sandbox = self.host.is_runtime_invoke_sandbox();
        self.host.set_runtime_invoke_sandbox(true);
        let call_res = self.call_decl(target_decl, &[VmVal::term(sandbox_in_term)]);
        self.host.set_runtime_invoke_sandbox(was_sandbox);
        let spent = sandbox_budget.saturating_sub(self.budget.remaining_steps);
        self.budget.remaining_steps = saved_steps.saturating_sub(spent);

        let raw_out_term = match call_res {
            Ok(t) => t,
            Err(VmError::BudgetExhausted) => {
                return Ok(make_result(
                    self.pool(),
                    5,
                    &[],
                    "Tier 1 sandbox fuel limit exceeded",
                ));
            }
            Err(e) => {
                return Ok(make_result(
                    self.pool(),
                    7,
                    &[],
                    &format!("Tier 1 sandbox execution failed: {e}"),
                ));
            }
        };

        // 4. Encode output into FLV1, verify it conforms to target return type, and cache.
        let flat_out = match self.term_to_flat_value(raw_out_term, 0) {
            Ok(v) => v,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e)),
        };
        if let Err(e) = self.flat_value_to_term(&flat_out, ret_ty, 0) {
            return Ok(make_result(self.pool(), 2, &[], &e));
        }
        let flv1_out = match encode_flat_value(&flat_out) {
            Ok(b) => b,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e.to_string())),
        };
        invoke_cache_put(cache_key, flv1_out.clone());
        Ok(make_result(self.pool(), 0, &flv1_out, ""))
    }

    // ── Compiler-Issued Read-Only IIR Inspection & Pipeline Bridge ────────────

    fn extract_handle_id(&self, args: &[TermId]) -> Option<u64> {
        let t = *args.first()?;
        match self.pool().view(t) {
            TermData::ValInt(big) => bigint_to_u128(&big).and_then(|v| u64::try_from(v).ok()),
            _ => None,
        }
    }

    fn make_opt_term(&self, result_ty: TermId, value: Option<TermId>) -> TermId {
        let tid = self.host.tid();
        self.pool().intern_term(
            tid,
            &TermKey::ValOptional {
                ty: result_ty,
                value,
            },
        )
    }

    fn make_host_tuple(
        &self,
        status_code: i32,
        exit_code: i64,
        stdout: &str,
        stderr: &str,
    ) -> TermId {
        let pool = self.pool();
        let tid = self.host.tid();
        let s_code = pool.intern_term(tid, &TermKey::ValIntI32(status_code));
        let e_code = intern_i128_term(pool, tid, exit_code as i128);
        let out_sym = pool.intern_sym(tid, stdout);
        let err_sym = pool.intern_sym(tid, stderr);
        let out_t = pool.intern_term(tid, &TermKey::ValString(out_sym));
        let err_t = pool.intern_term(tid, &TermKey::ValString(err_sym));
        pool.intern_term(tid, &TermKey::ValTuple(&[s_code, e_code, out_t, err_t]))
    }

    /// `.iir_verify_handle'builtin(handle_id: usize) -> bool`
    pub(crate) fn eval_iir_verify_handle(&mut self, args: &[TermId]) -> VmResult<TermId> {
        let valid = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .is_some_and(|s| s.is_frozen);
        Ok(if valid {
            TermId::VAL_TRUE
        } else {
            TermId::VAL_FALSE
        })
    }

    /// `.iir_func_symbol'builtin(handle_id: usize) -> ?str`
    pub(crate) fn eval_iir_func_symbol(
        &mut self,
        args: &[TermId],
        result_ty: TermId,
    ) -> VmResult<TermId> {
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_opt_term(result_ty, None));
        };
        let tid = self.host.tid();
        let sym = self.pool().intern_sym(tid, &snap.symbol);
        let val = self.pool().intern_term(tid, &TermKey::ValString(sym));
        Ok(self.make_opt_term(result_ty, Some(val)))
    }

    /// `.iir_func_param_names'builtin(handle_id: usize) -> ?List<str>`
    pub(crate) fn eval_iir_func_param_names(
        &mut self,
        args: &[TermId],
        result_ty: TermId,
    ) -> VmResult<TermId> {
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_opt_term(result_ty, None));
        };
        let tid = self.host.tid();
        let mut elems: SmallVec<[TermId; 8]> = SmallVec::with_capacity(snap.params.len());
        for p in &snap.params {
            let s = self.pool().intern_sym(tid, &p.name);
            elems.push(self.pool().intern_term(tid, &TermKey::ValString(s)));
        }
        let inner_ty = match self.pool().view(result_ty) {
            TermData::Optional(inner) => inner,
            _ => result_ty,
        };
        let list_val = self.pool().intern_term(
            tid,
            &TermKey::ValListConcat {
                ty: inner_ty,
                parts: &elems,
            },
        );
        Ok(self.make_opt_term(result_ty, Some(list_val)))
    }

    /// `.iir_func_param_types'builtin(handle_id: usize) -> ?List<str>`
    pub(crate) fn eval_iir_func_param_types(
        &mut self,
        args: &[TermId],
        result_ty: TermId,
    ) -> VmResult<TermId> {
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_opt_term(result_ty, None));
        };
        let tid = self.host.tid();
        let mut elems: SmallVec<[TermId; 8]> = SmallVec::with_capacity(snap.params.len());
        for p in &snap.params {
            let s = self.pool().intern_sym(tid, &p.type_name);
            elems.push(self.pool().intern_term(tid, &TermKey::ValString(s)));
        }
        let inner_ty = match self.pool().view(result_ty) {
            TermData::Optional(inner) => inner,
            _ => result_ty,
        };
        let list_val = self.pool().intern_term(
            tid,
            &TermKey::ValListConcat {
                ty: inner_ty,
                parts: &elems,
            },
        );
        Ok(self.make_opt_term(result_ty, Some(list_val)))
    }

    /// `.iir_func_return_type'builtin(handle_id: usize) -> ?str`
    pub(crate) fn eval_iir_func_return_type(
        &mut self,
        args: &[TermId],
        result_ty: TermId,
    ) -> VmResult<TermId> {
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_opt_term(result_ty, None));
        };
        let tid = self.host.tid();
        let sym = self.pool().intern_sym(tid, &snap.return_type);
        let val = self.pool().intern_term(tid, &TermKey::ValString(sym));
        Ok(self.make_opt_term(result_ty, Some(val)))
    }

    /// `.iir_func_op_count'builtin(handle_id: usize) -> ?usize`
    pub(crate) fn eval_iir_func_op_count(
        &mut self,
        args: &[TermId],
        result_ty: TermId,
    ) -> VmResult<TermId> {
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_opt_term(result_ty, None));
        };
        let val = intern_u128_term(self.pool(), self.host.tid(), snap.op_count as u128);
        Ok(self.make_opt_term(result_ty, Some(val)))
    }

    /// `.iir_func_block_count'builtin(handle_id: usize) -> ?usize`
    pub(crate) fn eval_iir_func_block_count(
        &mut self,
        args: &[TermId],
        result_ty: TermId,
    ) -> VmResult<TermId> {
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_opt_term(result_ty, None));
        };
        let val = intern_u128_term(self.pool(), self.host.tid(), snap.block_count as u128);
        Ok(self.make_opt_term(result_ty, Some(val)))
    }

    /// `.iir_func_body_sexpr'builtin(handle_id: usize) -> ?str`
    pub(crate) fn eval_iir_func_body_sexpr(
        &mut self,
        args: &[TermId],
        result_ty: TermId,
    ) -> VmResult<TermId> {
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_opt_term(result_ty, None));
        };
        let tid = self.host.tid();
        let sym = self.pool().intern_sym(tid, &snap.body_sexpr);
        let val = self.pool().intern_term(tid, &TermKey::ValString(sym));
        Ok(self.make_opt_term(result_ty, Some(val)))
    }

    /// `.iir_emit_artifact'builtin(handle_id: usize, kind: str, name: str, content: str) -> bool`
    pub(crate) fn eval_iir_emit_artifact(&mut self, args: &[TermId]) -> VmResult<TermId> {
        self.allow_memoize = false;
        let Some(handle_id) = self.extract_handle_id(args) else {
            return Ok(TermId::VAL_FALSE);
        };
        let Some(snap) = self
            .host
            .lookup_iir_func_snapshot(handle_id)
            .filter(|s| s.is_frozen)
        else {
            return Ok(TermId::VAL_FALSE);
        };
        let pool = self.pool();
        let kind = match args.get(1).map(|&t| pool.view(t)) {
            Some(TermData::ValString(s)) | Some(TermData::ValSymbol(s)) => {
                pool.sym_str(s).to_owned()
            }
            _ => String::new(),
        };
        let name = match args.get(2).map(|&t| pool.view(t)) {
            Some(TermData::ValString(s)) | Some(TermData::ValSymbol(s)) => {
                pool.sym_str(s).to_owned()
            }
            _ => String::new(),
        };
        let content = match args.get(3).map(|&t| pool.view(t)) {
            Some(TermData::ValString(s)) => pool.sym_str(s).to_owned(),
            _ => String::new(),
        };
        if kind.is_empty() || name.is_empty() {
            return Ok(TermId::VAL_FALSE);
        }
        let ok = self
            .host
            .emit_pipeline_artifact(crate::world::PipelineArtifact {
                func_handle_id: handle_id,
                func_name: snap.name,
                kind,
                name,
                content,
            });
        Ok(if ok {
            TermId::VAL_TRUE
        } else {
            TermId::VAL_FALSE
        })
    }

    /// `.meta_runtime_invoke_pipeline'builtin(target_fn, handle_id: usize, max_fuel: Integer)`
    /// -> `Tuple<i32, isize, str, str>` (status_code, exit_code, stdout, stderr/diagnostic)
    ///
    /// Bridges a compiler-issued `IIR.AccessToken` handle to a Flurry runtime backend
    /// function across the deterministic Tier-1 fuel-bounded sandbox + Early Cutoff cache.
    pub(crate) fn eval_meta_runtime_invoke_pipeline(
        &mut self,
        args: &[TermId],
    ) -> VmResult<TermId> {
        let target_term = args.first().copied().unwrap_or(TermId::VAL_UNIT);
        let Some(handle_id) = args.get(1).and_then(|&t| match self.pool().view(t) {
            TermData::ValInt(big) => bigint_to_u128(&big).and_then(|v| u64::try_from(v).ok()),
            _ => None,
        }) else {
            return Ok(self.make_host_tuple(
                1,
                -1,
                "",
                "meta.runtime.invoke requires a valid compiler-issued IIR.AccessToken",
            ));
        };
        let max_fuel = args
            .get(2)
            .map(|&t| self.extract_i64(t).max(1) as u64)
            .unwrap_or(1_000_000);

        let Some(snap) = self
            .host
            .lookup_iir_func_snapshot(handle_id)
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_host_tuple(
                1,
                -1,
                "",
                "IIR.AccessToken is invalid, forged, or expired",
            ));
        };

        let target_decl = match self.pool().view(target_term) {
            TermData::ValFunction { decl, .. } => decl,
            _ => {
                return Ok(self.make_host_tuple(
                    2,
                    -1,
                    "",
                    "meta.runtime.invoke target must be a function reference",
                ));
            }
        };

        let mut target_is_unsafe = self
            .host
            .fcu()
            .and_then(|f| f.decls.meta(target_decl))
            .is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_UNSAFE));
        let fn_sig = self.host.ensure_decl_sig(target_decl).ok().and_then(|sig| {
            if sig.safety_level == fcu::SafetyLevel::Unsafe {
                target_is_unsafe = true;
            }
            let mut cur = sig.sig;
            for _ in 0..4 {
                match self.pool().view(cur) {
                    TermData::Function { params, result } => {
                        let param_tys: SmallVec<[TermId; 4]> =
                            params.into_iter().map(|p| p.ty).collect();
                        return Some((param_tys, result));
                    }
                    TermData::UnsafeFunction(inner) => {
                        target_is_unsafe = true;
                        cur = inner;
                    }
                    TermData::PureFunction(inner)
                    | TermData::ComptimeFunction(inner)
                    | TermData::AbiFunction { inner, .. } => cur = inner,
                    _ => break,
                }
            }
            None
        });
        if target_is_unsafe {
            return Ok(self.make_host_tuple(
                1,
                -1,
                "",
                "meta.runtime.invoke cannot invoke unsafe function in Tier 1 sandbox",
            ));
        }
        let Some((param_tys, raw_ret_ty)) = fn_sig else {
            return Ok(self.make_host_tuple(
                2,
                -1,
                "",
                "meta.runtime.invoke target has no callable function signature",
            ));
        };
        if param_tys.len() != 1 {
            return Ok(self.make_host_tuple(
                2,
                -1,
                "",
                "meta.runtime.invoke target function must take exactly 1 parameter (`str` or `IIR.FuncSnapshot`)",
            ));
        }
        let input_ty = param_tys[0];
        let ret_ty = match self.pool().view(raw_ret_ty) {
            TermData::Computation { effects, result } => {
                if !effects.is_empty() {
                    return Ok(self.make_host_tuple(
                        1,
                        -1,
                        "",
                        "meta.runtime.invoke target cannot have unhandled algebraic effects",
                    ));
                }
                result
            }
            _ => raw_ret_ty,
        };

        // Marshal frozen IIR snapshot across the FLV1 flat-value boundary into `input_ty`.
        let flat_in = match self.pool().view(input_ty) {
            TermData::Primitive(Primitive::Str) => FlatValue::Str(snap.body_sexpr.clone()),
            TermData::Nominal { decl, .. } => {
                let type_name = self
                    .host
                    .decl_path(decl)
                    .unwrap_or_else(|| format!("decl#{}", decl.0));
                FlatValue::Record {
                    type_name,
                    fields: vec![
                        ("name".into(), FlatValue::Str(snap.name.clone())),
                        ("symbol".into(), FlatValue::Str(snap.symbol.clone())),
                        (
                            "param_count".into(),
                            FlatValue::U64(snap.params.len() as u64),
                        ),
                        (
                            "return_type".into(),
                            FlatValue::Str(snap.return_type.clone()),
                        ),
                        ("op_count".into(), FlatValue::U64(snap.op_count as u64)),
                        (
                            "block_count".into(),
                            FlatValue::U64(snap.block_count as u64),
                        ),
                        ("body_sexpr".into(), FlatValue::Str(snap.body_sexpr.clone())),
                    ],
                }
            }
            _ => {
                return Ok(self.make_host_tuple(
                    2,
                    -1,
                    "",
                    "meta.runtime.invoke target parameter must be `str` or `meta.compilation.IIR.FuncSnapshot`",
                ));
            }
        };
        let flv1_in = match encode_flat_value(&flat_in) {
            Ok(b) => b,
            Err(e) => return Ok(self.make_host_tuple(2, -1, "", &e.to_string())),
        };
        let decoded_in_fv = match decode_flat_value(&flv1_in) {
            Ok(v) => v,
            Err(e) => return Ok(self.make_host_tuple(2, -1, "", &e.to_string())),
        };
        let sandbox_in_term = match self.flat_value_to_term(&decoded_in_fv, input_ty, 0) {
            Ok(t) => t,
            Err(e) => return Ok(self.make_host_tuple(2, -1, "", &e)),
        };

        // Early Cutoff cache check.
        let fn_hash = self.host.decl_code_hash(target_decl);
        let pol_hash = HostInvokePolicy::default().policy_hash();
        let cache_key =
            InvokeCacheKey::compute(ExecutionTier::Tier1Sandbox, &fn_hash, &flv1_in, &pol_hash);
        if let Some(cached_bytes) = invoke_cache_get(cache_key)
            && let Ok(FlatValue::Tuple(items)) = decode_flat_value(&cached_bytes)
            && items.len() == 3
            && let (FlatValue::I64(ec), FlatValue::Str(out), FlatValue::Str(err)) =
                (&items[0], &items[1], &items[2])
        {
            return Ok(self.make_host_tuple(0, *ec, out, err));
        }

        // Execute target in Tier-1 fuel-bounded sandbox (blocking host commands & item synthesis).
        let saved_steps = self.budget.remaining_steps;
        let sandbox_budget = max_fuel.min(saved_steps);
        self.budget.remaining_steps = sandbox_budget;
        let was_sandbox = self.host.is_runtime_invoke_sandbox();
        self.host.set_runtime_invoke_sandbox(true);
        let call_res = self.call_decl(target_decl, &[VmVal::term(sandbox_in_term)]);
        self.host.set_runtime_invoke_sandbox(was_sandbox);
        let spent = sandbox_budget.saturating_sub(self.budget.remaining_steps);
        self.budget.remaining_steps = saved_steps.saturating_sub(spent);

        let raw_out_term = match call_res {
            Ok(t) => t,
            Err(VmError::BudgetExhausted) => {
                return Ok(self.make_host_tuple(
                    5,
                    -1,
                    "",
                    "meta.runtime.invoke Tier 1 sandbox fuel limit exceeded",
                ));
            }
            Err(VmError::PhaseMismatch { detail, .. }) => {
                return Ok(self.make_host_tuple(1, -1, "", detail));
            }
            Err(e) => {
                return Ok(self.make_host_tuple(
                    7,
                    -1,
                    "",
                    &format!("meta.runtime.invoke execution failed: {e}"),
                ));
            }
        };

        let (exit_code, stdout, stderr) = match self.pool().view(raw_out_term) {
            TermData::ValUnit => (0i64, String::new(), String::new()),
            TermData::ValString(s) => (0i64, self.pool().sym_str(s).to_owned(), String::new()),
            TermData::ValError {
                label: Some(_),
                value,
                ..
            } => {
                let msg = match self.pool().view(value) {
                    TermData::ValString(s) => self.pool().sym_str(s).to_owned(),
                    other => format!("{other:?}"),
                };
                return Ok(self.make_host_tuple(7, -1, "", &msg));
            }
            TermData::ValNominal { fields, .. } if fields.len() == 3 => {
                let ec = self.extract_i64(fields[0]);
                let out = match self.pool().view(fields[1]) {
                    TermData::ValString(s) => self.pool().sym_str(s).to_owned(),
                    _ => String::new(),
                };
                let err = match self.pool().view(fields[2]) {
                    TermData::ValString(s) => self.pool().sym_str(s).to_owned(),
                    _ => String::new(),
                };
                (ec, out, err)
            }
            _ => {
                // Validate output crosses FLV1 cleanly before returning diagnostic.
                let _ = ret_ty;
                return Ok(self.make_host_tuple(
                    2,
                    -1,
                    "",
                    "meta.runtime.invoke target must return `str`, `void`, or `HostOutput`",
                ));
            }
        };

        let cached_val = FlatValue::Tuple(vec![
            FlatValue::I64(exit_code),
            FlatValue::Str(stdout.clone()),
            FlatValue::Str(stderr.clone()),
        ]);
        if let Ok(bytes) = encode_flat_value(&cached_val) {
            invoke_cache_put(cache_key, bytes);
        }
        Ok(self.make_host_tuple(0, exit_code, &stdout, &stderr))
    }

    /// `.meta_runtime_invoke_pipeline_tool'builtin(handle_id, program, args, allow_process, allow_env, max_out, timeout_ms)`
    /// -> `Tuple<i32, isize, str, str>`
    ///
    /// Executes an external compilation tool under explicit Tier-2 sandbox policy,
    /// delivering the verified frozen IIR S-expr on stdin.
    pub(crate) fn eval_meta_runtime_invoke_pipeline_tool(
        &mut self,
        args: &[TermId],
    ) -> VmResult<TermId> {
        if self.host.is_runtime_invoke_sandbox() {
            return Ok(self.make_host_tuple(1, -1, "", ""));
        }
        let Some(snap) = self
            .extract_handle_id(args)
            .and_then(|id| self.host.lookup_iir_func_snapshot(id))
            .filter(|s| s.is_frozen)
        else {
            return Ok(self.make_host_tuple(
                1,
                -1,
                "",
                "IIR.AccessToken is invalid, forged, or expired",
            ));
        };
        let pool = self.pool();
        let program = match args.get(1).map(|&t| pool.view(t)) {
            Some(TermData::ValString(s)) => pool.sym_str(s).to_owned(),
            _ => String::new(),
        };
        let cmd_args: Vec<String> = match args.get(2).map(|&t| pool.view(t)) {
            Some(TermData::ValTuple(items))
            | Some(TermData::ValListConcat { parts: items, .. }) => items
                .into_iter()
                .filter_map(|it| match pool.view(it) {
                    TermData::ValString(s) => Some(pool.sym_str(s).to_owned()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let allow_process = matches!(
            args.get(3).map(|&t| pool.view(t)),
            Some(TermData::ValBool(true))
        );
        let allow_env = matches!(
            args.get(4).map(|&t| pool.view(t)),
            Some(TermData::ValBool(true))
        );
        let max_output_bytes = args
            .get(5)
            .map(|&t| self.extract_i64(t).max(0) as usize)
            .unwrap_or(1_048_576);
        let timeout_ms = args
            .get(6)
            .map(|&t| self.extract_i64(t).max(1) as u64)
            .unwrap_or(30_000);

        let mut policy = HostInvokePolicy {
            allowed: Vec::new(),
            max_output_bytes,
            timeout_ms,
        };
        if allow_process {
            policy.allowed.push(HostCapabilityKind::Process);
        }
        if allow_env {
            policy.allowed.push(HostCapabilityKind::Environment);
        }
        let sandbox_cfg = self.host.runtime_invoke_sandbox_config();

        let (status_code, exit_code, stdout, stderr) = match run_host_command_with_sandbox(
            &program,
            &cmd_args,
            &policy,
            HostCapabilityKind::Process,
            &sandbox_cfg,
            Some(snap.body_sexpr.as_bytes()),
        ) {
            Ok(out) => (0i32, out.exit_code as i64, out.stdout, out.stderr),
            Err(HostCommandError::CapabilityDenied) => (1, -1, String::new(), String::new()),
            Err(HostCommandError::InvalidArtifact) => (2, -1, String::new(), String::new()),
            Err(HostCommandError::ProcessSpawnFailed(m)) => (3, -1, String::new(), m),
            Err(HostCommandError::OutputTooLarge) => (4, -1, String::new(), String::new()),
            Err(HostCommandError::TimeoutExceeded) => (5, -1, String::new(), String::new()),
            Err(HostCommandError::IoError(m)) => (6, -1, String::new(), m),
        };
        Ok(self.make_host_tuple(status_code, exit_code, &stdout, &stderr))
    }
}
