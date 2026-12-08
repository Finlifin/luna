//! Closed error rows are tagged return data, without effect continuations.
use super::*;
use nir::error_results::Conversion;

/// Check whether a single scalar `Ty` fits into one `[N x i{word_bits}]` union
/// word at byte offset 0 of that word with exact memory-layout parity.
/// Returns `(size_bytes, align_bytes)` when eligible.
fn union_scalar_layout(ty: &Ty, word_bytes: u64, pointer_bits: u32) -> Option<(u64, u64)> {
    let pointer_bytes = u64::from(pointer_bits / 8);
    let (size, align) = match ty {
        Ty::Bool => (1, 1),
        Ty::Int(bits @ (8 | 16 | 32 | 64 | 128), _) => {
            let b = u64::from(*bits / 8);
            (b, b)
        }
        Ty::Float16 | Ty::BFloat16 => (2, 2),
        Ty::Float32 => (4, 4),
        Ty::Float64 | Ty::TemplateIdentity(_) => (8, 8),
        Ty::Pointer | Ty::FunctionPointer => (pointer_bytes, pointer_bytes),
        Ty::Enum(layout) => match &layout.repr {
            enums::EnumRepr::Unit {
                width: w @ (8 | 16 | 32 | 64),
            }
            | enums::EnumRepr::FixedBits {
                width: w @ (8 | 16 | 32 | 64),
                ..
            } => {
                let b = u64::from(*w / 8);
                (b, b)
            }
            _ => return None,
        },
        _ => return None,
    };
    if size > word_bytes {
        return None;
    }
    if size < word_bytes && !cfg!(target_endian = "little") {
        return None;
    }
    Some((size, align))
}

/// Compute `(field_index, word_index)` mapping for a flat sequence of fields
/// laid out according to standard struct alignment inside `[word_count x i{word_bits}]`.
/// Returns `None` if any non-Unit field is non-scalar, crosses or misaligns with
/// a word boundary, shares a word with another field, or exceeds `word_count`.
fn plan_union_fields_words(
    fields: &[Ty],
    payload_size: u64,
    payload_align: u64,
    pointer_bits: u32,
) -> Option<Vec<(usize, usize)>> {
    if payload_align == 0 || payload_size == 0 || payload_size % payload_align != 0 {
        return None;
    }
    let word_bytes = payload_align;
    let word_count = usize::try_from(payload_size / payload_align).ok()?;
    let mut plan = Vec::with_capacity(fields.len());
    let mut offset = 0u64;
    let mut last_word: Option<usize> = None;
    for (field_idx, fty) in fields.iter().enumerate() {
        if *fty == Ty::Unit {
            continue;
        }
        let (f_size, f_align) = union_scalar_layout(fty, word_bytes, pointer_bits)?;
        offset = nir::layout::align_up(offset, f_align).ok()?;
        if offset % word_bytes != 0 {
            return None;
        }
        let word_idx = usize::try_from(offset / word_bytes).ok()?;
        if word_idx >= word_count || last_word == Some(word_idx) {
            return None;
        }
        plan.push((field_idx, word_idx));
        last_word = Some(word_idx);
        offset = offset.checked_add(f_size)?;
    }
    Some(plan)
}

impl Emitter<'_> {
    fn pack_scalar_to_union_word(&mut self, val: &Value, word_bits: u32) -> Option<String> {
        let pointer_bits = self.graph.target.map_or(64, |t| t.pointer_bits());
        let word_bytes = u64::from(word_bits / 8);
        let _ = union_scalar_layout(&val.ty, word_bytes, pointer_bits)?;
        let raw_int = match &val.ty {
            Ty::Bool => Some((1u32, val.text.clone())),
            Ty::Int(bits, _) => Some((*bits, val.text.clone())),
            Ty::TemplateIdentity(_) => Some((64, val.text.clone())),
            Ty::BFloat16 => Some((16, val.text.clone())),
            Ty::Float16 => Some((
                16,
                self.instruction(Ty::Int(16, false), format!("bitcast half {} to i16", val.text))
                    .text,
            )),
            Ty::Float32 => Some((
                32,
                self.instruction(Ty::Int(32, false), format!("bitcast float {} to i32", val.text))
                    .text,
            )),
            Ty::Float64 => Some((
                64,
                self.instruction(
                    Ty::Int(64, false),
                    format!("bitcast double {} to i64", val.text),
                )
                .text,
            )),
            Ty::Pointer | Ty::FunctionPointer => Some((
                pointer_bits,
                self.instruction(
                    Ty::Int(pointer_bits, false),
                    format!("ptrtoint ptr {} to i{pointer_bits}", val.text),
                )
                .text,
            )),
            Ty::Enum(layout) => match &layout.repr {
                enums::EnumRepr::Unit { width } | enums::EnumRepr::FixedBits { width, .. } => {
                    Some((*width, val.text.clone()))
                }
                _ => None,
            },
            _ => None,
        }?;
        let (bits, text) = raw_int;
        if bits == word_bits {
            Some(text)
        } else if bits < word_bits {
            Some(
                self.instruction(
                    Ty::Int(word_bits, false),
                    format!("zext i{bits} {text} to i{word_bits}"),
                )
                .text,
            )
        } else {
            None
        }
    }

    fn unpack_scalar_from_union_word(
        &mut self,
        word_text: &str,
        word_bits: u32,
        target_ty: &Ty,
    ) -> Option<Value> {
        let pointer_bits = self.graph.target.map_or(64, |t| t.pointer_bits());
        let word_bytes = u64::from(word_bits / 8);
        let _ = union_scalar_layout(target_ty, word_bytes, pointer_bits)?;
        let narrow = |emitter: &mut Self, bits: u32| -> String {
            if bits == word_bits {
                word_text.to_string()
            } else {
                emitter
                    .instruction(
                        Ty::Int(bits, false),
                        format!("trunc i{word_bits} {word_text} to i{bits}"),
                    )
                    .text
            }
        };
        match target_ty {
            Ty::Bool => Some(self.instruction(
                Ty::Bool,
                format!("trunc i{word_bits} {word_text} to i1"),
            )),
            Ty::Int(bits, _) => {
                let text = narrow(self, *bits);
                Some(Value {
                    ty: target_ty.clone(),
                    text,
                })
            }
            Ty::TemplateIdentity(_) => {
                let text = narrow(self, 64);
                Some(Value {
                    ty: target_ty.clone(),
                    text,
                })
            }
            Ty::BFloat16 => {
                let text = narrow(self, 16);
                Some(Value {
                    ty: Ty::BFloat16,
                    text,
                })
            }
            Ty::Float16 => {
                let bits = narrow(self, 16);
                Some(self.instruction(Ty::Float16, format!("bitcast i16 {bits} to half")))
            }
            Ty::Float32 => {
                let bits = narrow(self, 32);
                Some(self.instruction(Ty::Float32, format!("bitcast i32 {bits} to float")))
            }
            Ty::Float64 => {
                let bits = narrow(self, 64);
                Some(self.instruction(Ty::Float64, format!("bitcast i64 {bits} to double")))
            }
            Ty::Pointer | Ty::FunctionPointer => {
                let bits = narrow(self, pointer_bits);
                Some(self.instruction(
                    target_ty.clone(),
                    format!("inttoptr i{pointer_bits} {bits} to ptr"),
                ))
            }
            Ty::Enum(layout) => match &layout.repr {
                enums::EnumRepr::Unit { width } | enums::EnumRepr::FixedBits { width, .. } => {
                    let text = narrow(self, *width);
                    Some(Value {
                        ty: target_ty.clone(),
                        text,
                    })
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Pack a sequence of variant fields into `{ i{tag_bits}, [N x i{word_bits}] }`
    /// in pure SSA when every field aligns to a distinct union word.
    pub(super) fn try_ssa_union_pack_fields(
        &mut self,
        union_ty: &Ty,
        tag_bits: u32,
        tag_index: usize,
        payload_size: u64,
        payload_align: u64,
        values: &[Value],
    ) -> Option<Value> {
        let pointer_bits = self.graph.target.map_or(64, |t| t.pointer_bits());
        let field_tys: Vec<Ty> = values.iter().map(|v| v.ty.clone()).collect();
        let plan = plan_union_fields_words(&field_tys, payload_size, payload_align, pointer_bits)?;
        let word_bits = (payload_align * 8) as u32;
        let ty_llvm = union_ty.llvm();
        let mut acc = if tag_index == 0 {
            "zeroinitializer".to_string()
        } else {
            self.instruction(
                union_ty.clone(),
                format!("insertvalue {ty_llvm} zeroinitializer, i{tag_bits} {tag_index}, 0"),
            )
            .text
        };
        for (field_idx, word_idx) in plan {
            let word_text = self.pack_scalar_to_union_word(&values[field_idx], word_bits)?;
            acc = self
                .instruction(
                    union_ty.clone(),
                    format!("insertvalue {ty_llvm} {acc}, i{word_bits} {word_text}, 1, {word_idx}"),
                )
                .text;
        }
        Some(Value {
            ty: union_ty.clone(),
            text: acc,
        })
    }

    /// Unpack a single field `target_field` of a variant from `{ i{tag_bits}, [N x i{word_bits}] }`
    /// in pure SSA when that field is a scalar landing on a word boundary.
    pub(super) fn try_ssa_union_unpack_variant_field(
        &mut self,
        union_val: &Value,
        payload_size: u64,
        payload_align: u64,
        variant_fields: &[Ty],
        target_field: usize,
    ) -> Option<Value> {
        if payload_align == 0 || payload_size == 0 || payload_size % payload_align != 0 {
            return None;
        }
        let pointer_bits = self.graph.target.map_or(64, |t| t.pointer_bits());
        let word_bytes = payload_align;
        let word_bits = (payload_align * 8) as u32;
        let word_count = usize::try_from(payload_size / payload_align).ok()?;
        let target_ty = variant_fields.get(target_field)?;
        let (_, target_align) = union_scalar_layout(target_ty, word_bytes, pointer_bits)?;
        let mut offset = 0u64;
        for fty in &variant_fields[..target_field] {
            if *fty == Ty::Unit {
                continue;
            }
            let layout = fty.storage_layout_at(pointer_bits, 0, self.fuel).ok()?;
            offset = nir::layout::align_up(offset, layout.align).ok()?;
            offset = offset.checked_add(layout.size)?;
        }
        offset = nir::layout::align_up(offset, target_align).ok()?;
        if offset % word_bytes != 0 {
            return None;
        }
        let word_idx = usize::try_from(offset / word_bytes).ok()?;
        if word_idx >= word_count {
            return None;
        }
        let word = self.instruction(
            Ty::Int(word_bits, false),
            format!(
                "extractvalue {} {}, 1, {word_idx}",
                union_val.ty.llvm(),
                union_val.text
            ),
        );
        self.unpack_scalar_from_union_word(&word.text, word_bits, target_ty)
    }

    /// Store a value into a union payload slot, zero-extending `i1` to `i8` so
    /// bits 1..7 are never left `undef` (which would block LLVM SROA promotion).
    pub(super) fn store_union_payload(&mut self, slot: &Slot, value: &Value) -> Result<(), String> {
        if value.ty == Ty::Bool {
            let byte = self.instruction(
                Ty::Int(8, false),
                format!("zext i1 {} to i8", value.text),
            );
            self.line(format!("store i8 {}, ptr {}, align 1", byte.text, slot.pointer));
            return Ok(());
        }
        self.store(slot, value)
    }

    pub(super) fn error_index(&self, ty: &Ty, label: Option<&Term>) -> Result<usize, String> {
        let Ty::ErrorResult(layout) = ty else {
            return Err("host error result layout missing".into());
        };
        layout
            .branches
            .iter()
            .position(|(candidate, _)| candidate.as_ref() == label)
            .ok_or("host error label missing".into())
    }

    pub(super) fn error_tag(&mut self, value: &Value) -> Result<Value, String> {
        let Ty::ErrorResult(layout) = &value.ty else {
            return Err("host error result tag requires its layout".into());
        };
        Ok(self.instruction(
            Ty::Int(layout.tag_bits, false),
            format!("extractvalue {} {}, 0", value.ty.llvm(), value.text),
        ))
    }

    pub(super) fn error_payload(&mut self, value: &Value, index: usize) -> Result<Value, String> {
        let Ty::ErrorResult(layout) = &value.ty else {
            return Err("host error payload layout missing".into());
        };
        let branch_ty = layout
            .branches
            .get(index)
            .ok_or("host error tag out of range")?
            .1
            .clone();
        if branch_ty == Ty::Unit {
            return Ok(Value::unit());
        }
        if layout.payload_size == 0 {
            return Ok(Value {
                ty: branch_ty,
                text: "zeroinitializer".into(),
            });
        }
        let payload_size = layout.payload_size;
        let payload_align = layout.payload_align;
        let pointer_bits = self.graph.target.map_or(64, |t| t.pointer_bits());
        let word_bits = (payload_align * 8) as u32;
        // Pure-SSA fast path for scalars, str/Symbol, and word-aligned flat records
        // across single- and multi-word union payloads (`[N x i{word_bits}]`).
        if union_scalar_layout(&branch_ty, payload_align, pointer_bits).is_some() {
            let word = self.instruction(
                Ty::Int(word_bits, false),
                format!("extractvalue {} {}, 1, 0", value.ty.llvm(), value.text),
            );
            if let Some(unpacked) =
                self.unpack_scalar_from_union_word(&word.text, word_bits, &branch_ty)
            {
                return Ok(unpacked);
            }
        } else if matches!(branch_ty, Ty::String | Ty::Symbol)
            && payload_align == 8
            && pointer_bits == 64
            && payload_size >= 16
        {
            let w0 = self.instruction(
                Ty::Int(64, false),
                format!("extractvalue {} {}, 1, 0", value.ty.llvm(), value.text),
            );
            let w1 = self.instruction(
                Ty::Int(64, false),
                format!("extractvalue {} {}, 1, 1", value.ty.llvm(), value.text),
            );
            let ptr = self.instruction(Ty::Pointer, format!("inttoptr i64 {} to ptr", w0.text));
            let s0 = self.instruction(
                branch_ty.clone(),
                format!("insertvalue {{ ptr, i64 }} poison, ptr {}, 0", ptr.text),
            );
            return Ok(self.instruction(
                branch_ty,
                format!("insertvalue {{ ptr, i64 }} {}, i64 {}, 1", s0.text, w1.text),
            ));
        } else if let Ty::Record(fields) = &branch_ty
            && let Some(plan) =
                plan_union_fields_words(fields, payload_size, payload_align, pointer_bits)
        {
            let rec_llvm = branch_ty.llvm();
            let mut acc = "zeroinitializer".to_string();
            let mut ok = true;
            for (field_idx, word_idx) in plan {
                let word = self.instruction(
                    Ty::Int(word_bits, false),
                    format!(
                        "extractvalue {} {}, 1, {word_idx}",
                        value.ty.llvm(),
                        value.text
                    ),
                );
                let Some(fval) =
                    self.unpack_scalar_from_union_word(&word.text, word_bits, &fields[field_idx])
                else {
                    ok = false;
                    break;
                };
                acc = self
                    .instruction(
                        branch_ty.clone(),
                        format!(
                            "insertvalue {rec_llvm} {acc}, {} {}, {field_idx}",
                            fval.ty.llvm(),
                            fval.text
                        ),
                    )
                    .text;
            }
            if ok {
                return Ok(Value {
                    ty: branch_ty,
                    text: acc,
                });
            }
        }
        let slot = self.slot(value.ty.clone());
        self.store(&slot, value)?;
        let payload_ptr = self.instruction(
            Ty::Pointer,
            format!(
                "getelementptr inbounds {}, ptr {}, i32 0, i32 1",
                value.ty.llvm(),
                slot.pointer
            ),
        );
        let payload_slot = Slot::new(
            branch_ty.clone(),
            payload_ptr.text,
            matches!(branch_ty, Ty::PackedRecord(_)).then_some(1),
        );
        Ok(self.load(&payload_slot))
    }

    fn error_pack(&mut self, ty: Ty, index: usize, payload: Value) -> Result<Value, String> {
        let Ty::ErrorResult(layout) = &ty else {
            return Err("host error destination layout missing".into());
        };
        if layout.branches.get(index).map(|(_, ty)| ty) != Some(&payload.ty) {
            return Err("host error payload representation mismatch".into());
        }
        let tag_bits = layout.tag_bits;
        if payload.ty == Ty::Unit || layout.payload_size == 0 {
            return Ok(self.instruction(
                ty.clone(),
                format!(
                    "insertvalue {} zeroinitializer, i{tag_bits} {index}, 0",
                    ty.llvm()
                ),
            ));
        }
        let payload_size = layout.payload_size;
        let payload_align = layout.payload_align;
        let pointer_bits = self.graph.target.map_or(64, |t| t.pointer_bits());
        let word_bits = (payload_align * 8) as u32;
        // Pure-SSA fast path for scalars, str/Symbol, and word-aligned flat records
        // across single- and multi-word union payloads (`[N x i{word_bits}]`).
        if let Some(word_text) = self.pack_scalar_to_union_word(&payload, word_bits) {
            let ty_llvm = ty.llvm();
            let with_tag = if index == 0 {
                "zeroinitializer".to_string()
            } else {
                self.instruction(
                    ty.clone(),
                    format!("insertvalue {ty_llvm} zeroinitializer, i{tag_bits} {index}, 0"),
                )
                .text
            };
            return Ok(self.instruction(
                ty,
                format!("insertvalue {ty_llvm} {with_tag}, i{word_bits} {word_text}, 1, 0"),
            ));
        } else if matches!(payload.ty, Ty::String | Ty::Symbol)
            && payload_align == 8
            && pointer_bits == 64
            && payload_size >= 16
        {
            let ptr = self.instruction(
                Ty::Pointer,
                format!("extractvalue {{ ptr, i64 }} {}, 0", payload.text),
            );
            let len = self.instruction(
                Ty::Int(64, false),
                format!("extractvalue {{ ptr, i64 }} {}, 1", payload.text),
            );
            let w0 = self.instruction(
                Ty::Int(64, false),
                format!("ptrtoint ptr {} to i64", ptr.text),
            );
            let ty_llvm = ty.llvm();
            let with_tag = if index == 0 {
                "zeroinitializer".to_string()
            } else {
                self.instruction(
                    ty.clone(),
                    format!("insertvalue {ty_llvm} zeroinitializer, i{tag_bits} {index}, 0"),
                )
                .text
            };
            let with_w0 = self.instruction(
                ty.clone(),
                format!("insertvalue {ty_llvm} {with_tag}, i64 {}, 1, 0", w0.text),
            );
            return Ok(self.instruction(
                ty,
                format!("insertvalue {ty_llvm} {}, i64 {}, 1, 1", with_w0.text, len.text),
            ));
        } else if let Ty::Record(fields) = &payload.ty
            && let Some(plan) =
                plan_union_fields_words(fields, payload_size, payload_align, pointer_bits)
        {
            let fields = fields.clone();
            let rec_llvm = payload.ty.llvm();
            let ty_llvm = ty.llvm();
            let mut acc = if index == 0 {
                "zeroinitializer".to_string()
            } else {
                self.instruction(
                    ty.clone(),
                    format!("insertvalue {ty_llvm} zeroinitializer, i{tag_bits} {index}, 0"),
                )
                .text
            };
            let mut ok = true;
            for (field_idx, word_idx) in plan {
                let fval = self.instruction(
                    fields[field_idx].clone(),
                    format!("extractvalue {rec_llvm} {}, {field_idx}", payload.text),
                );
                let Some(word_text) = self.pack_scalar_to_union_word(&fval, word_bits) else {
                    ok = false;
                    break;
                };
                acc = self
                    .instruction(
                        ty.clone(),
                        format!(
                            "insertvalue {ty_llvm} {acc}, i{word_bits} {word_text}, 1, {word_idx}"
                        ),
                    )
                    .text;
            }
            if ok {
                return Ok(Value { ty, text: acc });
            }
        }
        let slot = self.slot(ty.clone());
        self.store(
            &slot,
            &Value {
                ty: ty.clone(),
                text: "zeroinitializer".into(),
            },
        )?;
        let tag_ptr = self.instruction(
            Ty::Pointer,
            format!(
                "getelementptr inbounds {}, ptr {}, i32 0, i32 0",
                ty.llvm(),
                slot.pointer
            ),
        );
        self.line(format!("store i{tag_bits} {index}, ptr {}", tag_ptr.text));
        let payload_ptr = self.instruction(
            Ty::Pointer,
            format!(
                "getelementptr inbounds {}, ptr {}, i32 0, i32 1",
                ty.llvm(),
                slot.pointer
            ),
        );
        let payload_slot = Slot::new(
            payload.ty.clone(),
            payload_ptr.text,
            matches!(payload.ty, Ty::PackedRecord(_)).then_some(1),
        );
        self.store_union_payload(&payload_slot, &payload)?;
        Ok(self.load(&slot))
    }

    pub(super) fn error_convert(
        &mut self,
        conversion: Conversion,
        value: Value,
        source: &Term,
        target: &Term,
    ) -> Result<Value, String> {
        let ty = repr(self.graph, target, self.checked)?;
        match conversion {
            Conversion::Success | Conversion::Failure => {
                let label = if conversion == Conversion::Failure {
                    Some(source)
                } else {
                    None
                };
                let index = self.error_index(&ty, label)?;
                self.error_pack(ty, index, value)
            }
            Conversion::Embed => {
                let Ty::ErrorResult(layout) = &value.ty else {
                    return Err("host error embedding source layout missing".into());
                };
                let fields = layout.branches.clone();
                let src_tag_bits = layout.tag_bits;
                let tag = self.error_tag(&value)?;
                let result = self.slot(ty.clone());
                let done = self.fresh();
                for (index, (label, _)) in fields.iter().enumerate() {
                    if index == 0
                        && matches!(source, Term::ErrorResult { result, .. } if **result == Term::Primitive(P::Never))
                    {
                        continue;
                    }
                    let yes = self.fresh();
                    let next = self.fresh();
                    let condition = self.instruction(
                        Ty::Bool,
                        format!("icmp eq i{src_tag_bits} {}, {index}", tag.text),
                    );
                    let prof = if index == 0 {
                        format!(", {}", control::LIKELY)
                    } else {
                        String::new()
                    };
                    self.line(format!(
                        "br i1 {}, label %{yes}, label %{next}{prof}",
                        condition.text
                    ));
                    self.label(&yes);
                    let payload = self.error_payload(&value, index)?;
                    let destination = self.error_index(&ty, label.as_ref())?;
                    let packed = self.error_pack(ty.clone(), destination, payload)?;
                    self.store(&result, &packed)?;
                    self.branch(&done);
                    self.label(&next);
                }
                self.emit_trap();
                self.line("unreachable");
                self.label(&done);
                Ok(self.load(&result))
            }
            Conversion::Product => {
                let graph = self.graph;
                let plan = nir::error_results::transport_plan_with_layouts(
                    source,
                    target,
                    true,
                    self.fuel,
                    &mut |a, b| a == b,
                    &|ty| {
                        graph
                            .normal_forms
                            .iter()
                            .find_map(|head| head.tuple_elements(ty))
                    },
                )
                .map_err(|e| format!("host error product transport: {e}"))?;
                self.error_transport(&plan, value, ty, 0)
            }
        }
    }
}

impl Emitter<'_> {
    fn error_transport(
        &mut self,
        plan: &nir::error_results::RepresentationTransport,
        value: Value,
        target: Ty,
        depth: usize,
    ) -> Result<Value, String> {
        use nir::error_results::RepresentationTransport as T;
        if depth >= 128 || *self.fuel == 0 {
            return Err("host error transport budget exhausted".into());
        }
        *self.fuel -= 1;
        match plan {
            T::Identity => {
                if value.ty != target {
                    return Err("host identity transport changed layout".into());
                }
                Ok(value)
            }
            T::Error {
                source,
                target: destination,
                ..
            } => {
                let result = self.error_convert(Conversion::Embed, value, source, destination)?;
                if result.ty != target {
                    return Err("host error transport destination mismatch".into());
                }
                Ok(result)
            }
            T::Tuple(plans) => self.error_transport_fields(plans.iter(), value, target, depth),
            T::Record(plans) => self.error_transport_fields(
                plans.iter().map(|(_, plan)| plan),
                value,
                target,
                depth,
            ),
        }
    }

    fn error_transport_fields<'a>(
        &mut self,
        plans: impl ExactSizeIterator<Item = &'a nir::error_results::RepresentationTransport>,
        value: Value,
        target: Ty,
        depth: usize,
    ) -> Result<Value, String> {
        if plans.len() == 0 && value.ty == Ty::Unit && target == Ty::Unit {
            return Ok(value);
        }
        let (
            Ty::Record(source_fields) | Ty::PackedRecord(source_fields),
            Ty::Record(target_fields) | Ty::PackedRecord(target_fields),
        ) = (&value.ty, &target)
        else {
            return Err("host product transport requires product layouts".into());
        };
        if plans.len() != target_fields.len() || source_fields.len() != target_fields.len() {
            return Err("host product transport field count mismatch".into());
        }
        let target_fields = target_fields.clone();
        let mut result = Value {
            ty: target.clone(),
            text: "zeroinitializer".into(),
        };
        for (index, (plan, field_ty)) in plans.zip(target_fields.iter()).enumerate() {
            let input = self.record_field(&value, index)?;
            let field = self.error_transport(plan, input, field_ty.clone(), depth + 1)?;
            let (storage, text) = if field.ty == Ty::Unit {
                ("{}".into(), "zeroinitializer".into())
            } else {
                (field.ty.llvm(), field.text)
            };
            result = self.instruction(
                target.clone(),
                format!(
                    "insertvalue {} {}, {storage} {text}, {index}",
                    target.llvm(),
                    result.text
                ),
            );
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_only_success_placeholder_does_not_make_never_storable() {
        let graph = iir::Package::default();
        let never = Term::Primitive(P::Never);
        assert!(repr(&graph, &never, true).is_err());
        assert!(
            repr(
                &graph,
                &Term::Record(vec![("value".into(), never.clone())]),
                true
            )
            .is_err()
        );
        let error_only = Term::ErrorResult {
            errors: vec![Term::Primitive(P::Bool)],
            result: Box::new(never),
        };
        assert!(matches!(
            repr(&graph, &error_only, true).unwrap(),
            Ty::ErrorResult(_)
        ));
    }

    #[test]
    fn native_product_conversion_reorders_nested_error_rows() {
        let graph = iir::Package::default();
        let lambdas = BTreeMap::new();
        let template_identities = callables::TemplateIdentities::default();
        let row = |errors| Term::ErrorResult {
            errors,
            result: Box::new(Term::Primitive(P::Bool)),
        };
        let source_row = row(vec![Term::Primitive(P::Bool), Term::Primitive(P::Char)]);
        let target_row = row(vec![Term::Primitive(P::Char), Term::Primitive(P::Bool)]);
        let wrap = |row| {
            Term::Record(vec![
                ("inner".into(), Term::Record(vec![("result".into(), row)])),
                ("sentinel".into(), Term::Primitive(P::Bool)),
            ])
        };
        let source = wrap(source_row.clone());
        let target = wrap(target_row.clone());
        for tag in [0, 1, 2, 9] {
            let mut declarations = BTreeSet::new();
            let mut fuel = 10_000;
            let mut emitter = Emitter {
                graph: &graph,
                cleanup: None,
                schedules: None,
                resource_unwinds: vec![],
                checked: true,
                function: None,
                function_instance: None,
                symbol_prefix: "",
                closure_body: None,
                failure_result: None,
                effects: vec![],
                effect_resume: None,
                capturing_resume: None,
                native_return: None,
                loop_destinations: Default::default(),
                outlined_return: None,
                outlined_loops: BTreeMap::new(),
                outlined_outer_locals: BTreeSet::new(),
                lambdas: &lambdas,
                template_identities: &template_identities,
                locals: BTreeMap::new(),
                ssa_eligible: BTreeSet::new(),
                ssa_locals: BTreeMap::new(),
                nan_oblivious_locals: BTreeSet::new(),
                unnormalized_float_node: None,
                live: BTreeMap::new(),
                temporaries: BTreeMap::new(),
                temporary_live: BTreeMap::new(),
                prepared: BTreeMap::new(),
                receipt_paths: vec![],
                pattern_orders: BTreeMap::new(),
                temporary_fields: BTreeMap::new(),
                loops: BTreeMap::new(),
                prologue: String::new(),
                body: String::new(),
                emitted_effects: attributes::EmittedBodyEffects::default(),
                has_control_escape: false,
            has_normal_return: false,
            unified_return: None,
                use_fastcc_scalar: false,
                scalar_promoted: None,
                target_triple: None,
                declarations: &mut declarations,
                text_constants: &mut strings::TextConstants::default(),
                attr_table: None,
                bitvec_cache: None,
                safety_contracts: None,
                emit_assumes: true,
                serial: 0,
                terminated: false,
                fuel: &mut fuel,
            };
            let row_ty = repr(&graph, &source_row, true).unwrap();
            let Ty::ErrorResult(row_layout) = &row_ty else {
                panic!("expected error result layout");
            };
            let packed = if tag == 9 {
                emitter.instruction(
                    row_ty.clone(),
                    format!(
                        "insertvalue {} zeroinitializer, i{} 9, 0",
                        row_ty.llvm(),
                        row_layout.tag_bits
                    ),
                )
            } else {
                let payload = if tag == 2 {
                    Value {
                        ty: Ty::Int(32, false),
                        text: "65".into(),
                    }
                } else {
                    Value {
                        ty: Ty::Bool,
                        text: "true".into(),
                    }
                };
                emitter.error_pack(row_ty, tag, payload).unwrap()
            };
            let source_ty = repr(&graph, &source, true).unwrap();
            let nested = emitter.instruction(
                source_ty.clone(),
                format!(
                    "insertvalue {} zeroinitializer, {} {}, 0, 0",
                    source_ty.llvm(),
                    packed.ty.llvm(),
                    packed.text,
                ),
            );
            let input = emitter.instruction(
                source_ty.clone(),
                format!(
                    "insertvalue {} {}, i1 true, 1",
                    source_ty.llvm(),
                    nested.text,
                ),
            );
            // Exercise the backend Product entry directly: source elaboration
            // may canonicalize both rows and eliminate this representation edge.
            let converted = emitter
                .error_convert(Conversion::Product, input, &source, &target)
                .unwrap();
            let sentinel = emitter.record_field(&converted, 1).unwrap();
            emitter.guard(&sentinel).unwrap();
            let nested = emitter.record_field(&converted, 0).unwrap();
            let result = emitter.record_field(&nested, 0).unwrap();
            let expected = match tag {
                0 => 0,
                1 => 2,
                _ => 1,
            };
            let actual = emitter.error_tag(&result).unwrap();
            let Ty::ErrorResult(result_layout) = &result.ty else {
                panic!("expected converted error result layout");
            };
            let equal = emitter.instruction(
                Ty::Bool,
                format!(
                    "icmp eq i{} {}, {expected}",
                    result_layout.tag_bits, actual.text
                ),
            );
            emitter.guard(&equal).unwrap();
            let payload = emitter.error_payload(&result, expected).unwrap();
            let equal = emitter.instruction(
                Ty::Bool,
                format!(
                    "icmp eq {} {}, {}",
                    payload.ty.llvm(),
                    payload.text,
                    if expected == 1 { "65" } else { "true" },
                ),
            );
            emitter.guard(&equal).unwrap();
            emitter.line("ret i32 0");
            let ir = format!(
                "declare void @llvm.trap()\ndefine i32 @main() {{\nentry:\n{}{}}}\n",
                emitter.prologue, emitter.body
            );
            for optimization in [
                crate::host::OptimizationLevel::O0,
                crate::host::OptimizationLevel::O3,
            ] {
                let toolchain = crate::host::Toolchain {
                    optimization,
                    ..Default::default()
                };
                let output = toolchain.execute_test_ir(&ir).unwrap();
                assert_eq!(output.status.success(), tag != 9, "tag {tag}");
            }
        }
    }

    #[test]
    fn sum_type_abi_reduces_error_row_size_and_aligns_llvm_union() {
        let graph = iir::Package::default();
        let u8_u64 = Term::ErrorResult {
            errors: vec![Term::Primitive(P::U8)],
            result: Box::new(Term::Primitive(P::U64)),
        };
        let u8_u64_ty = repr(&graph, &u8_u64, true).unwrap();
        assert_eq!(u8_u64_ty.llvm(), "{ i8, [1 x i64] }");
        assert_eq!(
            u8_u64_ty.storage_layout_at(64, 0, &mut 1000).unwrap(),
            nir::TypeLayout { size: 16, align: 8 }
        );

        let many_u64 = Term::ErrorResult {
            errors: vec![Term::Primitive(P::U64); 4],
            result: Box::new(Term::Primitive(P::U64)),
        };
        let many_u64_ty = repr(&graph, &many_u64, true).unwrap();
        assert_eq!(many_u64_ty.llvm(), "{ i8, [1 x i64] }");
        assert_eq!(
            many_u64_ty.storage_layout_at(64, 0, &mut 1000).unwrap(),
            nir::TypeLayout { size: 16, align: 8 }
        );

        let u128_u8 = Term::ErrorResult {
            errors: vec![Term::Primitive(P::U128)],
            result: Box::new(Term::Primitive(P::U8)),
        };
        let u128_u8_ty = repr(&graph, &u128_u8, true).unwrap();
        assert_eq!(u128_u8_ty.llvm(), "{ i8, [1 x i128] }");
        assert_eq!(
            u128_u8_ty.storage_layout_at(64, 0, &mut 1000).unwrap(),
            nir::TypeLayout {
                size: 32,
                align: 16,
            }
        );

        let void_void = Term::ErrorResult {
            errors: vec![Term::Primitive(P::Void)],
            result: Box::new(Term::Primitive(P::Void)),
        };
        let void_void_ty = repr(&graph, &void_void, true).unwrap();
        assert_eq!(void_void_ty.llvm(), "{ i8, {} }");
        assert_eq!(
            void_void_ty.storage_layout_at(64, 0, &mut 1000).unwrap(),
            nir::TypeLayout { size: 1, align: 1 }
        );

        let packed_9b_layout = Ty::ErrorResult(std::sync::Arc::new(
            ErrorResultLayout::new(
                vec![
                    (None, Ty::Int(64, false)),
                    (
                        Some(Term::Primitive(P::U8)),
                        Ty::PackedRecord(std::sync::Arc::new(vec![
                            Ty::Int(64, false),
                            Ty::Int(8, false),
                        ])),
                    ),
                ],
                64,
            )
            .unwrap(),
        ));
        assert_eq!(packed_9b_layout.llvm(), "{ i8, [2 x i64] }");
        assert_eq!(
            packed_9b_layout
                .storage_layout_at(64, 0, &mut 1000)
                .unwrap(),
            nir::TypeLayout { size: 24, align: 8 }
        );
    }

    #[test]
    fn sum_type_abi_o3_eliminates_alloca_roundtrip() {
        let graph = iir::Package::default();
        let lambdas = BTreeMap::new();
        let template_identities = callables::TemplateIdentities::default();
        let row = Term::ErrorResult {
            errors: vec![Term::Primitive(P::U8)],
            result: Box::new(Term::Primitive(P::U64)),
        };
        let row_ty = repr(&graph, &row, true).unwrap();
        let mut declarations = BTreeSet::new();
        let mut fuel = 10_000;
        let mut emitter = Emitter {
            graph: &graph,
            cleanup: None,
            schedules: None,
            resource_unwinds: vec![],
            checked: true,
            function: None,
            function_instance: None,
            symbol_prefix: "",
            closure_body: None,
            failure_result: None,
            effects: vec![],
            effect_resume: None,
            capturing_resume: None,
            native_return: None,
            loop_destinations: Default::default(),
            outlined_return: None,
            outlined_loops: BTreeMap::new(),
            outlined_outer_locals: BTreeSet::new(),
            lambdas: &lambdas,
            template_identities: &template_identities,
            locals: BTreeMap::new(),
            ssa_eligible: BTreeSet::new(),
            ssa_locals: BTreeMap::new(),
            nan_oblivious_locals: BTreeSet::new(),
            unnormalized_float_node: None,
            live: BTreeMap::new(),
            temporaries: BTreeMap::new(),
            temporary_live: BTreeMap::new(),
            prepared: BTreeMap::new(),
            receipt_paths: vec![],
            pattern_orders: BTreeMap::new(),
            temporary_fields: BTreeMap::new(),
            loops: BTreeMap::new(),
            prologue: String::new(),
            body: String::new(),
            emitted_effects: attributes::EmittedBodyEffects::default(),
            has_control_escape: false,
            has_normal_return: false,
            unified_return: None,
            use_fastcc_scalar: false,
            scalar_promoted: None,
            target_triple: None,
            declarations: &mut declarations,
            text_constants: &mut strings::TextConstants::default(),
            attr_table: None,
            bitvec_cache: None,
            safety_contracts: None,
            emit_assumes: true,
            serial: 0,
            terminated: false,
            fuel: &mut fuel,
        };
        let packed = emitter
            .error_pack(
                row_ty.clone(),
                0,
                Value {
                    ty: Ty::Int(64, false),
                    text: "%x".into(),
                },
            )
            .unwrap();
        let tag = emitter.error_tag(&packed).unwrap();
        let payload = emitter.error_payload(&packed, 0).unwrap();
        let unpacked = emitter
            .error_payload(
                &Value {
                    ty: row_ty.clone(),
                    text: "%v".into(),
                },
                1,
            )
            .unwrap();
        emitter.line(format!("ret {} {}", payload.ty.llvm(), payload.text));
        let ir = format!(
            "define {} @roundtrip(i64 %x, {} %v) {{\nentry:\n{}{}}}\n",
            payload.ty.llvm(),
            row_ty.llvm(),
            emitter.prologue,
            emitter.body
        );
        let _ = (tag, unpacked);
        let toolchain = crate::host::Toolchain {
            optimization: crate::host::OptimizationLevel::O3,
            ..Default::default()
        };
        let optimized = toolchain.optimized_ir(&ir).unwrap();
        assert!(!optimized.contains("alloca"), "{optimized}");
        assert!(optimized.contains("ret i64 %x"), "{optimized}");
    }

    #[test]
    fn multi_word_error_result_packs_bool_and_pair_in_pure_ssa_without_alloca() {
        let graph = iir::Package::default();
        let lambdas = BTreeMap::new();
        let template_identities = callables::TemplateIdentities::default();
        let wide_err = Term::Record(vec![
            ("tag".into(), Term::Primitive(P::U8)),
            ("pos".into(), Term::Primitive(P::U64)),
            ("extra".into(), Term::Primitive(P::U64)),
        ]);
        let bool_row = Term::ErrorResult {
            errors: vec![wide_err.clone()],
            result: Box::new(Term::Primitive(P::Bool)),
        };
        let pair_ty_term = Term::Record(vec![
            ("val".into(), Term::Primitive(P::U64)),
            ("pos".into(), Term::Primitive(P::U64)),
        ]);
        let pair_row = Term::ErrorResult {
            errors: vec![wide_err],
            result: Box::new(pair_ty_term),
        };
        let bool_row_ty = repr(&graph, &bool_row, true).unwrap();
        let pair_row_ty = repr(&graph, &pair_row, true).unwrap();
        let mut declarations = BTreeSet::new();
        let mut fuel = 10_000;
        let mut emitter = Emitter {
            graph: &graph,
            cleanup: None,
            schedules: None,
            resource_unwinds: vec![],
            checked: true,
            function: None,
            function_instance: None,
            symbol_prefix: "",
            closure_body: None,
            failure_result: None,
            effects: vec![],
            effect_resume: None,
            capturing_resume: None,
            native_return: None,
            loop_destinations: Default::default(),
            outlined_return: None,
            outlined_loops: BTreeMap::new(),
            outlined_outer_locals: BTreeSet::new(),
            lambdas: &lambdas,
            template_identities: &template_identities,
            locals: BTreeMap::new(),
            ssa_eligible: BTreeSet::new(),
            ssa_locals: BTreeMap::new(),
            nan_oblivious_locals: BTreeSet::new(),
            unnormalized_float_node: None,
            live: BTreeMap::new(),
            temporaries: BTreeMap::new(),
            temporary_live: BTreeMap::new(),
            prepared: BTreeMap::new(),
            receipt_paths: vec![],
            pattern_orders: BTreeMap::new(),
            temporary_fields: BTreeMap::new(),
            loops: BTreeMap::new(),
            prologue: String::new(),
            body: String::new(),
            emitted_effects: attributes::EmittedBodyEffects::default(),
            has_control_escape: false,
            has_normal_return: false,
            unified_return: None,
            use_fastcc_scalar: false,
            scalar_promoted: None,
            target_triple: None,
            declarations: &mut declarations,
            text_constants: &mut strings::TextConstants::default(),
            attr_table: None,
            bitvec_cache: None,
            safety_contracts: None,
            emit_assumes: true,
            serial: 0,
            terminated: false,
            fuel: &mut fuel,
        };
        let packed_bool = emitter
            .error_pack(
                bool_row_ty.clone(),
                0,
                Value {
                    ty: Ty::Bool,
                    text: "true".into(),
                },
            )
            .unwrap();
        let unpacked_bool = emitter.error_payload(&packed_bool, 0).unwrap();
        let pair_ty = Ty::Record(std::sync::Arc::new(vec![
            Ty::Int(64, false),
            Ty::Int(64, false),
        ]));
        let packed_pair = emitter
            .error_pack(
                pair_row_ty,
                0,
                Value {
                    ty: pair_ty,
                    text: "%p".into(),
                },
            )
            .unwrap();
        let unpacked_pair = emitter.error_payload(&packed_pair, 0).unwrap();
        assert!(
            !emitter.prologue.contains("alloca"),
            "expected zero allocas for multi-word bool/pair error packing, got:\n{}",
            emitter.prologue
        );
        assert!(
            !emitter.body.contains("store i1"),
            "expected no `store i1` SROA hazard, got:\n{}",
            emitter.body
        );
        emitter.line(format!("ret i1 {}", unpacked_bool.text));
        let ir = format!(
            "define i1 @bool_roundtrip({} %p) {{\nentry:\n{}{}}}\n",
            unpacked_pair.ty.llvm(),
            emitter.prologue,
            emitter.body
        );
        let toolchain = crate::host::Toolchain {
            optimization: crate::host::OptimizationLevel::O3,
            ..Default::default()
        };
        let optimized = toolchain.optimized_ir(&ir).unwrap();
        assert!(optimized.contains("ret i1 true"), "{optimized}");
    }

    #[test]
    fn unified_aggregate_return_scalarizes_error_result_across_inlining() {
        let graph = iir::Package::default();
        let lambdas = BTreeMap::new();
        let template_identities = callables::TemplateIdentities::default();
        let wide_err = Term::Record(vec![
            ("tag".into(), Term::Primitive(P::U8)),
            ("pos".into(), Term::Primitive(P::U64)),
            ("extra".into(), Term::Primitive(P::U64)),
        ]);
        let row_term = Term::ErrorResult {
            errors: vec![wide_err],
            result: Box::new(Term::Primitive(P::Bool)),
        };
        let row_ty = repr(&graph, &row_term, true).unwrap();
        let mut fuel = 10_000;
        let mut declarations = BTreeSet::new();
        let mut emitter = Emitter {
            graph: &graph,
            cleanup: None,
            schedules: None,
            resource_unwinds: vec![],
            checked: false,
            function: None,
            function_instance: None,
            symbol_prefix: "",
            closure_body: None,
            failure_result: None,
            effects: vec![],
            effect_resume: None,
            capturing_resume: None,
            native_return: None,
            loop_destinations: Default::default(),
            outlined_return: None,
            outlined_loops: BTreeMap::new(),
            outlined_outer_locals: BTreeSet::new(),
            lambdas: &lambdas,
            template_identities: &template_identities,
            locals: BTreeMap::new(),
            ssa_eligible: BTreeSet::new(),
            ssa_locals: BTreeMap::new(),
            nan_oblivious_locals: BTreeSet::new(),
            unnormalized_float_node: None,
            live: BTreeMap::new(),
            temporaries: BTreeMap::new(),
            temporary_live: BTreeMap::new(),
            prepared: BTreeMap::new(),
            receipt_paths: vec![],
            pattern_orders: BTreeMap::new(),
            temporary_fields: BTreeMap::new(),
            loops: BTreeMap::new(),
            prologue: String::new(),
            body: String::new(),
            emitted_effects: attributes::EmittedBodyEffects::default(),
            has_control_escape: false,
            has_normal_return: false,
            unified_return: Some(control::UnifiedReturn::new(row_ty.clone())),
            use_fastcc_scalar: false,
            scalar_promoted: None,
            target_triple: None,
            declarations: &mut declarations,
            text_constants: &mut strings::TextConstants::default(),
            attr_table: None,
            bitvec_cache: None,
            safety_contracts: None,
            emit_assumes: true,
            serial: 0,
            terminated: false,
            fuel: &mut fuel,
        };
        emitter.line("br i1 %cond, label %err_bb, label %ok_bb");
        emitter.label("err_bb");
        let err_val = Value {
            ty: row_ty.clone(),
            text: "{ i8 1, [3 x i64] [i64 7, i64 0, i64 0] }".into(),
        };
        emitter.machine_return(&err_val, "null");
        emitter.label("ok_bb");
        let ok_val = emitter
            .error_pack(
                row_ty.clone(),
                0,
                Value {
                    ty: Ty::Bool,
                    text: "true".into(),
                },
            )
            .unwrap();
        emitter.machine_return(&ok_val, "null");
        emitter.emit_unified_return_epilogue();
        assert_eq!(
            emitter.body.matches("ret ").count(),
            1,
            "expected a single unified ret instruction, got:\n{}",
            emitter.body
        );
        let row_llvm = row_ty.llvm();
        let ir = format!(
            "declare void @dead_fallback()\n\
             define internal fastcc {row_llvm} @callee(i1 %cond) {{\nentry:\n{}{}}}\n\
             define i64 @caller(i1 %cond) {{\nentry:\n\
               %r = call fastcc {row_llvm} @callee(i1 %cond)\n\
               %tag = extractvalue {row_llvm} %r, 0\n\
               %is_ok = icmp eq i8 %tag, 0\n\
               br i1 %is_ok, label %ok, label %err\n\
             ok:\n\
               %w0 = extractvalue {row_llvm} %r, 1, 0\n\
               %b = trunc i64 %w0 to i1\n\
               br i1 %b, label %done, label %slow\n\
             slow:\n\
               call void @dead_fallback()\n\
               ret i64 0\n\
             done:\n\
               ret i64 42\n\
             err:\n\
               %e0 = extractvalue {row_llvm} %r, 1, 0\n\
               ret i64 %e0\n\
             }}\n",
            emitter.prologue, emitter.body
        );
        let toolchain = crate::host::Toolchain {
            optimization: crate::host::OptimizationLevel::O3,
            ..Default::default()
        };
        let optimized = toolchain.optimized_ir(&ir).unwrap();
        assert!(
            !optimized.contains("@dead_fallback"),
            "expected unified return slot to let LLVM scalarize and eliminate dead branch, got:\n{optimized}"
        );
        assert!(
            !optimized.contains("phi {"),
            "expected no surviving aggregate PHI after inlining, got:\n{optimized}"
        );
    }
}
