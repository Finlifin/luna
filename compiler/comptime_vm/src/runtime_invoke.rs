//! Proposal 0002 (`meta.runtime.invoke`) bridge inside [`ComptimeVm`]:
//! - `FLV1` flat versioned binary codec (`TermId <-> FlatValue`)
//! - Content-addressed SHA-256 Early Cutoff cache (`InvokeCacheKey`)
//! - Tier 1 deterministic fuel-bounded sandbox for Flurry runtime functions
//! - Tier 2 default-deny capability-gated host command execution

use comptime_runtime::flat_value::{FlatValue, decode_flat_value, encode_flat_value};
use comptime_runtime::invoke::{
    ExecutionTier, HostCapabilityKind, HostCommandError, HostInvokePolicy, InvokeCacheKey,
    invoke_cache_get, invoke_cache_put, run_host_command_sandboxed,
};
use semantic_pool::{BigIntData, Primitive, TermData, TermId, TermKey};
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
        &self,
        val: &FlatValue,
        expected_ty: TermId,
    ) -> Result<TermId, String> {
        let pool = self.pool();
        let tid = self.host.tid();
        match val {
            FlatValue::Void => Ok(TermId::VAL_UNIT),
            FlatValue::Bool(b) => Ok(pool.intern_term(tid, &TermKey::ValBool(*b))),
            FlatValue::Char(c) => Ok(pool.intern_term(tid, &TermKey::ValChar(*c))),
            FlatValue::I64(n) => Ok(intern_i128_term(pool, tid, *n as i128)),
            FlatValue::U64(n) => Ok(intern_u128_term(pool, tid, *n as u128)),
            FlatValue::I128(n) => Ok(intern_i128_term(pool, tid, *n)),
            FlatValue::U128(n) => Ok(intern_u128_term(pool, tid, *n)),
            FlatValue::F64Bits(bits) => match pool.view(expected_ty) {
                TermData::Primitive(Primitive::F32) => {
                    let f = f64::from_bits(*bits) as f32;
                    Ok(pool.intern_term(tid, &TermKey::ValFloat32(f.to_bits())))
                }
                _ => Ok(pool.intern_term(tid, &TermKey::ValFloat64(*bits))),
            },
            FlatValue::Str(s) => {
                let sym = pool.intern_sym(tid, s);
                Ok(pool.intern_term(tid, &TermKey::ValString(sym)))
            }
            FlatValue::Symbol(s) => {
                let sym = pool.intern_sym(tid, s);
                Ok(pool.intern_term(tid, &TermKey::ValSymbol(sym)))
            }
            FlatValue::Bytes(bytes) => {
                let mut terms: SmallVec<[TermId; 16]> = SmallVec::with_capacity(bytes.len());
                for &b in bytes {
                    terms.push(pool.intern_term(tid, &TermKey::ValIntI32(b as i32)));
                }
                Ok(pool.intern_term(tid, &TermKey::ValTuple(&terms)))
            }
            FlatValue::List(items) | FlatValue::Tuple(items) => {
                let elem_tys: SmallVec<[TermId; 8]> = match pool.view(expected_ty) {
                    TermData::Tuple(ts) => ts.into_iter().collect(),
                    TermData::NormalForm { args, .. } | TermData::Nominal { args, .. } => {
                        let e = args.first().copied().unwrap_or(TermId::ANY_TYPE);
                        smallvec::smallvec![e; items.len()]
                    }
                    _ => SmallVec::new(),
                };
                let mut terms: SmallVec<[TermId; 8]> = SmallVec::with_capacity(items.len());
                for (i, it) in items.iter().enumerate() {
                    let et = elem_tys.get(i).copied().unwrap_or(TermId::ANY_TYPE);
                    terms.push(self.flat_value_to_term(it, et)?);
                }
                Ok(pool.intern_term(tid, &TermKey::ValTuple(&terms)))
            }
            FlatValue::Record { fields, .. } => {
                if matches!(pool.view(expected_ty), TermData::Nominal { .. }) {
                    let mut field_terms: SmallVec<[TermId; 8]> =
                        SmallVec::with_capacity(fields.len());
                    for (_, fv) in fields {
                        field_terms.push(self.flat_value_to_term(fv, TermId::ANY_TYPE)?);
                    }
                    return Ok(pool.intern_term(
                        tid,
                        &TermKey::ValNominal {
                            ty: expected_ty,
                            variant: None,
                            fields: &field_terms,
                        },
                    ));
                }
                let mut pairs: SmallVec<[(fcu::SymId, TermId); 8]> =
                    SmallVec::with_capacity(fields.len());
                for (k, fv) in fields {
                    let sym = pool.intern_sym(tid, k);
                    pairs.push((sym, self.flat_value_to_term(fv, TermId::ANY_TYPE)?));
                }
                Ok(pool.intern_term(tid, &TermKey::ValRecord(&pairs)))
            }
            FlatValue::Enum {
                variant, payload, ..
            } => {
                let var_idx: u32 = variant
                    .strip_prefix('#')
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let mut p_terms: SmallVec<[TermId; 4]> = SmallVec::with_capacity(payload.len());
                for pv in payload {
                    p_terms.push(self.flat_value_to_term(pv, TermId::ANY_TYPE)?);
                }
                if matches!(pool.view(expected_ty), TermData::Nominal { .. }) {
                    Ok(pool.intern_term(
                        tid,
                        &TermKey::ValNominal {
                            ty: expected_ty,
                            variant: Some(var_idx),
                            fields: &p_terms,
                        },
                    ))
                } else {
                    Err("decoding FLV1 Enum requires a nominal enum expected type".into())
                }
            }
            FlatValue::Optional(None) => Ok(pool.intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: expected_ty,
                    value: None,
                },
            )),
            FlatValue::Optional(Some(inner)) => {
                let inner_ty = match pool.view(expected_ty) {
                    TermData::Optional(t) => t,
                    _ => TermId::ANY_TYPE,
                };
                let iv = self.flat_value_to_term(inner, inner_ty)?;
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValOptional {
                        ty: expected_ty,
                        value: Some(iv),
                    },
                ))
            }
            FlatValue::ErrorResult { is_ok, value } => {
                let (inner_ty, err_label) = match pool.view(expected_ty) {
                    TermData::ErrorResult { errors, result } => {
                        if *is_ok {
                            (result, None)
                        } else {
                            let lbl = errors.first().copied().unwrap_or(TermId::ANY_TYPE);
                            (lbl, Some(lbl))
                        }
                    }
                    _ => (
                        TermId::ANY_TYPE,
                        if *is_ok { None } else { Some(TermId::ANY_TYPE) },
                    ),
                };
                let iv = self.flat_value_to_term(value, inner_ty)?;
                Ok(pool.intern_term(
                    tid,
                    &TermKey::ValError {
                        ty: expected_ty,
                        label: err_label,
                        value: iv,
                    },
                ))
            }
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
        match self.flat_value_to_term(&fv, ty_term) {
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

        let (status_code, exit_code, stdout, stderr) = match run_host_command_sandboxed(
            &program,
            &cmd_args,
            &policy,
            HostCapabilityKind::Process,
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

    /// `.meta_runtime_invoke_fn'builtin(target_fn, input, max_fuel)`
    /// -> `Tuple<i32, List<u8>, str>` (status_code, flv1_output_bytes, diagnostic_msg)
    pub(crate) fn eval_meta_runtime_invoke_fn(&mut self, args: &[TermId]) -> VmResult<TermId> {
        let tid = self.host.tid();
        let target_term = args.first().copied().unwrap_or(TermId::VAL_UNIT);
        let input_term = args.get(1).copied().unwrap_or(TermId::VAL_UNIT);
        let max_fuel = args
            .get(2)
            .map(|&t| self.extract_i64(t).max(1) as u64)
            .unwrap_or(1_000_000);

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

        // 1. Freeze input into FLV1 flat binary snapshot (Proposal 0002 §3.1).
        let flat_in = match self.term_to_flat_value(input_term, 0) {
            Ok(v) => v,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e)),
        };
        let flv1_in = match encode_flat_value(&flat_in) {
            Ok(b) => b,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e.to_string())),
        };

        // 2. Content-addressed SHA-256 Early Cutoff cache lookup (Proposal 0002 §3.4).
        let fn_hash = self.host.decl_code_hash(target_decl);
        let pol_hash = HostInvokePolicy::default().policy_hash();
        let cache_key =
            InvokeCacheKey::compute(ExecutionTier::Tier1Sandbox, &fn_hash, &flv1_in, &pol_hash);
        if let Some(cached_flv1_out) = invoke_cache_get(cache_key) {
            return Ok(make_result(self.pool(), 0, &cached_flv1_out, ""));
        }

        // 3. Round-trip input through FLV1 before handing to isolated sandbox.
        let decoded_in_fv = match decode_flat_value(&flv1_in) {
            Ok(v) => v,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e.to_string())),
        };
        let input_ty = self
            .host
            .ensure_decl_sig(target_decl)
            .ok()
            .and_then(|sig| {
                let mut cur = sig.sig;
                for _ in 0..4 {
                    match self.pool().view(cur) {
                        TermData::Function { params, .. } => {
                            return params.first().map(|p| p.ty);
                        }
                        TermData::PureFunction(inner)
                        | TermData::UnsafeFunction(inner)
                        | TermData::ComptimeFunction(inner)
                        | TermData::AbiFunction { inner, .. } => cur = inner,
                        _ => break,
                    }
                }
                None
            })
            .unwrap_or(TermId::ANY_TYPE);
        let sandbox_in_term = match self.flat_value_to_term(&decoded_in_fv, input_ty) {
            Ok(t) => t,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e)),
        };

        // 4. Execute `target_decl` in Tier-1 fuel-bounded sandbox.
        let saved_steps = self.budget.remaining_steps;
        let sandbox_budget = max_fuel.min(saved_steps);
        self.budget.remaining_steps = sandbox_budget;
        self.host.set_runtime_invoke_sandbox(true);
        let call_res = self.call_decl(target_decl, &[VmVal::term(sandbox_in_term)]);
        self.host.set_runtime_invoke_sandbox(false);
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

        // 5. Encode output into FLV1 and populate Early Cutoff cache.
        let flat_out = match self.term_to_flat_value(raw_out_term, 0) {
            Ok(v) => v,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e)),
        };
        let flv1_out = match encode_flat_value(&flat_out) {
            Ok(b) => b,
            Err(e) => return Ok(make_result(self.pool(), 2, &[], &e.to_string())),
        };
        invoke_cache_put(cache_key, flv1_out.clone());
        Ok(make_result(self.pool(), 0, &flv1_out, ""))
    }
}
