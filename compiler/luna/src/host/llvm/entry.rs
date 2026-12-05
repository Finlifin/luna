//! Development entry printer for structural products. This is not a language ABI.
use super::*;

pub(super) fn product_main(
    graph: &iir::Package,
    logical: &Term,
    physical: &Ty,
    target: &str,
    checked: bool,
    fuel: &mut usize,
) -> Result<String, String> {
    let mut printer = Printer {
        graph,
        checked,
        fuel,
        serial: 0,
        prologue: String::new(),
        body: String::new(),
        args: Vec::new(),
        globals: String::new(),
        strings: false,
        wide: false,
        widths: BTreeSet::new(),
    };
    printer.value(logical, physical, "%value", 0)?;
    printer.print("\n")?;
    let mut module = String::from(
        "@bool_true = private constant [5 x i8] c\"true\\00\"\n@bool_false = private constant [6 x i8] c\"false\\00\"\n",
    );
    if printer.wide {
        module.push_str(include_str!("../print_i128.ll"));
    }
    if !printer.widths.is_empty() {
        module.push_str(include_str!("../print_big_integer.ll"));
        for width in &printer.widths {
            module.push_str(&decimal::definition(*width, printer.fuel)?);
        }
    }
    if printer.strings {
        module.push_str(include_str!("../print_string.ll"));
    }
    module.push_str(&printer.globals);
    let call = if *physical == Ty::Unit {
        format!("call void @{target}()")
    } else {
        format!("%value = call {} @{target}()", physical.llvm())
    };
    module.push_str(&format!(
        "define i32 @main() {{\nentry:\n{}  {call}\n{}  %status = call i32 @flurry_output_finish()\n  ret i32 %status\n}}\n",
        printer.prologue, printer.body
    ));
    Ok(module)
}

struct Printer<'a> {
    graph: &'a iir::Package,
    checked: bool,
    fuel: &'a mut usize,
    serial: usize,
    prologue: String,
    body: String,
    args: Vec<String>,
    globals: String,
    strings: bool,
    wide: bool,
    widths: BTreeSet<u32>,
}

fn append_escaped_c_string(globals: &mut String, name: &str, text: &str) {
    use std::fmt::Write;
    let mut escaped = String::new();
    for byte in text.bytes() {
        write!(&mut escaped, "\\{byte:02X}").expect("writing to a String cannot fail");
    }
    globals.push_str(&format!(
        "@{name} = private constant [{} x i8] c\"{escaped}\\00\"\n",
        text.len() + 1
    ));
}

fn append_dprintf_constant(
    globals: &mut String,
    name: &str,
    raw: &str,
    fuel: &mut usize,
) -> Result<(), String> {
    let format = raw.replace('%', "%%");
    *fuel = fuel
        .checked_sub(format.len().saturating_add(1))
        .ok_or("host test entry diagnostic budget exhausted")?;
    append_escaped_c_string(globals, name, &format);
    Ok(())
}

/// Emit shared diagnostic format strings used by checked native tests.
pub(super) fn batched_test_shared_constants(
    checked: bool,
    fuel: &mut usize,
) -> Result<String, String> {
    let mut module = String::new();
    if checked {
        append_dprintf_constant(
            &mut module,
            "flurry_test_msg_failure",
            "(test-failure (reason runtime-failure))\n",
            fuel,
        )?;
        append_dprintf_constant(
            &mut module,
            "flurry_test_msg_cancelled",
            "(test-failure (reason cancelled))\n",
            fuel,
        )?;
        append_dprintf_constant(
            &mut module,
            "flurry_test_msg_effect",
            "(test-failure (reason unhandled-effect))\n",
            fuel,
        )?;
    }
    Ok(module)
}

#[allow(clippy::too_many_arguments)]
fn emit_test_runner_body(
    module: &mut String,
    fn_header: &str,
    entry_symbol: &str,
    err_prefix: &str,
    result: &Ty,
    checked: bool,
    error_descriptions: Option<&[String]>,
) {
    use std::fmt::Write;
    let _ = writeln!(module, "{fn_header} {{\nentry:");
    if checked {
        let packet = control::packet(result).llvm();
        module.push_str("  %task = alloca %flurry.task\n");
        module.push_str("  call void @flurry_task_init(ptr %task, ptr null)\n");
        let _ = writeln!(
            module,
            "  %result = call {packet} @{entry_symbol}(ptr %task)"
        );
        let _ = writeln!(module, "  %ctrl = extractvalue {packet} %result, 1");
        module.push_str("  %ok = icmp eq ptr %ctrl, null\n");
        let _ = writeln!(
            module,
            "  br i1 %ok, label %complete, label %abnormal, {}",
            control::LIKELY
        );
        let _ = writeln!(
            module,
            "abnormal:\n  %failed = icmp eq ptr %ctrl, {}\n  br i1 %failed, label %runtime_failure, label %check_cancel",
            control::FAILURE
        );
        module.push_str(
            "check_cancel:\n  %cancelled = icmp eq ptr %ctrl, %task\n  br i1 %cancelled, label %task_cancelled, label %unhandled_effect\n",
        );
        module.push_str(
            "runtime_failure:\n  call i32 (i32, ptr, ...) @dprintf(i32 2, ptr @flurry_test_msg_failure)\n  call i32 @fflush(ptr null)\n  ret i32 101\n",
        );
        module.push_str(
            "task_cancelled:\n  call i32 (i32, ptr, ...) @dprintf(i32 2, ptr @flurry_test_msg_cancelled)\n  call i32 @fflush(ptr null)\n  ret i32 102\n",
        );
        module.push_str(
            "unhandled_effect:\n  call i32 (i32, ptr, ...) @dprintf(i32 2, ptr @flurry_test_msg_effect)\n  call i32 @fflush(ptr null)\n  ret i32 103\n",
        );
        module.push_str("complete:\n");
        if error_descriptions.is_some() {
            let _ = writeln!(
                module,
                "  %tag = extractvalue {packet} %result, 0\n  br label %check_tag"
            );
        } else {
            module.push_str("  %status = call i32 @flurry_output_finish()\n  ret i32 %status\n");
        }
    } else if error_descriptions.is_some() {
        let _ = writeln!(
            module,
            "  %tag = call i32 @{entry_symbol}()\n  br label %check_tag"
        );
    } else {
        let _ = writeln!(
            module,
            "  call void @{entry_symbol}()\n  %status = call i32 @flurry_output_finish()\n  ret i32 %status"
        );
    }

    if let Some(descriptions) = error_descriptions {
        module.push_str("check_tag:\n  switch i32 %tag, label %bad_tag [ i32 0, label %passed");
        for index in 0..descriptions.len() {
            let tag = index + 1;
            let _ = write!(module, " i32 {tag}, label %err_{index}");
        }
        module.push_str(" ]\n");
        module.push_str(
            "passed:\n  %pass_status = call i32 @flurry_output_finish()\n  ret i32 %pass_status\n",
        );
        for index in 0..descriptions.len() {
            let _ = writeln!(
                module,
                "err_{index}:\n  call i32 (i32, ptr, ...) @dprintf(i32 2, ptr @{err_prefix}{index})\n  call i32 @fflush(ptr null)\n  ret i32 104"
            );
        }
        module.push_str("bad_tag:\n  call void @llvm.trap()\n  unreachable\n");
    }

    module.push_str("}\n");
}

/// Emit `@main` for native `void` or `!E void` source tests, surfacing
/// structured diagnostics on stderr before exiting non-zero on failure.
pub(super) fn test_main(
    root: usize,
    result: &Ty,
    checked: bool,
    error_descriptions: Option<&[String]>,
    fuel: &mut usize,
) -> Result<String, String> {
    match error_descriptions {
        None if *result != Ty::Unit => {
            return Err("host void test entry requires a unit result".into());
        }
        Some(_) if *result != Ty::Int(32, false) => {
            return Err("host error test entry requires a u32 tag result".into());
        }
        _ => {}
    }

    let mut module = batched_test_shared_constants(checked, fuel)?;
    if let Some(descriptions) = error_descriptions {
        for (index, desc) in descriptions.iter().enumerate() {
            append_dprintf_constant(
                &mut module,
                &format!("flurry_test_err_{index}"),
                &format!("(test-failure (reason error-result) (branch (error {index})) {desc})\n"),
                fuel,
            )?;
        }
    }

    let entry_symbol = if checked {
        "flurry_task_entry".to_owned()
    } else {
        format!("flurry_{root}")
    };
    emit_test_runner_body(
        &mut module,
        "define i32 @main()",
        &entry_symbol,
        "flurry_test_err_",
        result,
        checked,
        error_descriptions,
    );
    Ok(module)
}

/// Emit one isolated internal test entrypoint `@__flurry_test_{slot}()` (and its
/// checked `@flurry_{symbol_prefix}task_entry` wrapper when `checked`) for use
/// inside a batched multi-test harness module.
#[allow(clippy::too_many_arguments)]
pub(super) fn batched_test_unit(
    slot: usize,
    root: usize,
    symbol_prefix: &str,
    result: &Ty,
    checked: bool,
    error_descriptions: Option<&[String]>,
    fuel: &mut usize,
) -> Result<String, String> {
    use std::fmt::Write;
    match error_descriptions {
        None if *result != Ty::Unit => {
            return Err("host void test entry requires a unit result".into());
        }
        Some(_) if *result != Ty::Int(32, false) => {
            return Err("host error test entry requires a u32 tag result".into());
        }
        _ => {}
    }

    let mut out = String::with_capacity(512);
    let err_prefix = format!("flurry_test_{slot}_err_");
    if let Some(descriptions) = error_descriptions {
        for (index, desc) in descriptions.iter().enumerate() {
            append_dprintf_constant(
                &mut out,
                &format!("{err_prefix}{index}"),
                &format!("(test-failure (reason error-result) (branch (error {index})) {desc})\n"),
                fuel,
            )?;
        }
    }

    let entry_symbol = if checked {
        let packet = control::packet(result).llvm();
        let task_entry = format!("flurry_{symbol_prefix}task_entry");
        let _ = writeln!(
            out,
            "define internal {packet} @{task_entry}(ptr nonnull %task) {{\nentry:\n  %ctrl = call ptr @flurry_task_poll(ptr %task)\n  %ready = icmp eq ptr %ctrl, null\n  br i1 %ready, label %start, label %cancel, {}\ncancel:\n  %stopped = insertvalue {packet} zeroinitializer, ptr %ctrl, 1\n  ret {packet} %stopped\nstart:\n  %result = call {packet} @flurry_{symbol_prefix}{root}(ptr %task)\n  ret {packet} %result\n}}\n",
            control::LIKELY
        );
        task_entry
    } else {
        format!("flurry_{symbol_prefix}{root}")
    };

    emit_test_runner_body(
        &mut out,
        &format!("define internal i32 @__flurry_test_{slot}()"),
        &entry_symbol,
        &err_prefix,
        result,
        checked,
        error_descriptions,
    );
    out.push('\n');
    Ok(out)
}

/// Emit a C-ABI `main(i32 %argc, ptr %argv)` dispatcher that parses `argv[1]`
/// as an unsigned decimal index in `0..slots.len()` and invokes `@__flurry_test_{slot}()`.
pub(super) fn batched_test_dispatch_main(slots: &[usize]) -> String {
    use std::fmt::Write;
    let count = slots.len();
    let mut out = String::with_capacity(1024 + count * 64);
    let _ = writeln!(
        out,
        "define i32 @main(i32 %argc, ptr %argv) {{\n\
entry:\n\
  %has_arg = icmp sge i32 %argc, 2\n\
  br i1 %has_arg, label %load_arg, label %bad_index\n\
load_arg:\n\
  %arg_slot = getelementptr ptr, ptr %argv, i64 1\n\
  %arg_ptr = load ptr, ptr %arg_slot\n\
  %not_null = icmp ne ptr %arg_ptr, null\n\
  br i1 %not_null, label %check_nonempty, label %bad_index\n\
check_nonempty:\n\
  %first = load i8, ptr %arg_ptr\n\
  %nonempty = icmp ne i8 %first, 0\n\
  br i1 %nonempty, label %parse_loop, label %bad_index\n\
parse_loop:\n\
  %p = phi ptr [ %arg_ptr, %check_nonempty ], [ %p_next, %parse_step ]\n\
  %acc = phi i64 [ 0, %check_nonempty ], [ %acc_next, %parse_step ]\n\
  %ch = load i8, ptr %p\n\
  %is_nul = icmp eq i8 %ch, 0\n\
  br i1 %is_nul, label %dispatch, label %parse_digit\n\
parse_digit:\n\
  %d8 = sub i8 %ch, 48\n\
  %is_digit = icmp ule i8 %d8, 9\n\
  br i1 %is_digit, label %parse_step, label %bad_index\n\
parse_step:\n\
  %d64 = zext i8 %d8 to i64\n\
  %mul = mul i64 %acc, 10\n\
  %acc_next = add i64 %mul, %d64\n\
  %in_range = icmp ult i64 %acc_next, {count}\n\
  %p_next = getelementptr i8, ptr %p, i64 1\n\
  br i1 %in_range, label %parse_loop, label %bad_index\n\
dispatch:\n\
  switch i64 %acc, label %bad_index ["
    );
    for arg_idx in 0..count {
        let _ = writeln!(out, "    i64 {arg_idx}, label %run_{arg_idx}");
    }
    out.push_str("  ]\n");
    for (arg_idx, &slot) in slots.iter().enumerate() {
        let _ = writeln!(
            out,
            "run_{arg_idx}:\n  %r{arg_idx} = call i32 @__flurry_test_{slot}()\n  ret i32 %r{arg_idx}"
        );
    }
    out.push_str("bad_index:\n  ret i32 105\n}\n");
    out
}

impl Printer<'_> {
    fn print(&mut self, format: &str) -> Result<(), String> {
        *self.fuel = self
            .fuel
            .checked_sub(format.len().saturating_add(1))
            .ok_or("host entry format budget exhausted")?;
        let name = format!("flurry_display_format{}", self.serial);
        self.serial += 1;
        append_escaped_c_string(&mut self.globals, &name, format);
        let args = std::mem::take(&mut self.args)
            .into_iter()
            .map(|a| format!(", {a}"))
            .collect::<String>();
        let result = self.instruction(format!("call i32 (ptr, ...) @printf(ptr @{name}{args})"));
        self.body.push_str(&format!(
            "  call void @flurry_output_record(i32 {result})\n"
        ));
        Ok(())
    }

    fn instruction(&mut self, code: String) -> String {
        let name = format!("%display{}", self.serial);
        self.serial += 1;
        self.body.push_str(&format!("  {name} = {code}\n"));
        name
    }

    fn value(
        &mut self,
        logical: &Term,
        physical: &Ty,
        value: &str,
        depth: usize,
    ) -> Result<(), String> {
        if depth >= 128 || *self.fuel == 0 {
            return Err("host entry display budget exhausted".into());
        }
        *self.fuel -= 1;
        if let Term::ErrorResult { errors, result } = logical {
            nir::type_computations::charge_term(logical, self.fuel)
                .map_err(|_| "host entry error type budget exhausted")?;
            let Ty::ErrorResult(layout) = physical else {
                return Err("host entry error result layout mismatch".into());
            };
            if repr(self.graph, logical, self.checked)? != *physical {
                return Err("host entry error result layout mismatch".into());
            }
            *self.fuel = self
                .fuel
                .checked_sub(layout.branches.len())
                .ok_or("host entry error row budget exhausted")?;
            self.print(&format!("(error-result (type {logical}) ").replace('%', "%%"))?;
            let tag_bits = layout.tag_bits;
            let tag = self.instruction(format!("extractvalue {} {value}, 0", physical.llvm()));
            let payload_slot = if layout.payload_size > 0 {
                let slot = format!("%display_err_slot{}", self.serial);
                self.serial += 1;
                let align_suffix = physical
                    .explicit_align()
                    .map_or(String::new(), |a| format!(", align {a}"));
                self.prologue.push_str(&format!(
                    "  {slot} = alloca {}{align_suffix}\n",
                    physical.llvm()
                ));
                self.body.push_str(&format!(
                    "  store {} {value}, ptr {slot}\n",
                    physical.llvm()
                ));
                Some(slot)
            } else {
                None
            };
            let base = self.serial;
            self.serial += 1;
            let end = format!("display_error_end{base}");
            let bad = format!("display_error_bad{base}");
            let branches = std::iter::once(result.as_ref())
                .chain(errors.iter())
                .zip(layout.branches.iter())
                .enumerate()
                .filter(|(index, (ty, _))| *index != 0 || **ty != Term::Primitive(P::Never))
                .collect::<Vec<_>>();
            self.body
                .push_str(&format!("  switch i{tag_bits} {tag}, label %{bad} ["));
            for (index, _) in &branches {
                self.body.push_str(&format!(
                    " i{tag_bits} {index}, label %display_error_{base}_{index}"
                ));
            }
            self.body.push_str(" ]\n");
            for (index, (ty, (_, field))) in branches {
                self.body
                    .push_str(&format!("display_error_{base}_{index}:\n"));
                if index == 0 {
                    self.print("(branch success) (value ")?;
                } else {
                    self.print(&format!("(branch (error {})) (value ", index - 1))?;
                }
                let payload = if *field == Ty::Unit {
                    String::new()
                } else if let Some(slot) = &payload_slot {
                    let ptr = self.instruction(format!(
                        "getelementptr {}, ptr {slot}, i32 0, i32 1",
                        physical.llvm()
                    ));
                    let align_suffix = if matches!(field, Ty::PackedRecord(_)) {
                        ", align 1"
                    } else {
                        ""
                    };
                    self.instruction(format!("load {}, ptr {ptr}{align_suffix}", field.llvm()))
                } else {
                    "zeroinitializer".into()
                };
                self.value(ty, field, &payload, depth + 1)?;
                self.print("))")?;
                self.body.push_str(&format!("  br label %{end}\n"));
            }
            self.body.push_str(&format!(
                "{bad}:\n  call void @llvm.trap()\n  unreachable\n{end}:\n"
            ));
            return Ok(());
        }
        // Admit logical structural products only. Nominal ownership cannot be
        // discarded merely because its physical layout looks like a record.
        let fields = match logical {
            Term::Record(fields) => Some((
                "anonymous-record (fields",
                fields
                    .iter()
                    .map(|(name, ty)| (Some(name.as_str()), ty))
                    .collect::<Vec<_>>(),
            )),
            Term::Tuple(fields) => Some(("tuple", fields.iter().map(|ty| (None, ty)).collect())),
            Term::NormalForm { .. } => {
                if let Some(fields) = self
                    .graph
                    .normal_forms
                    .iter()
                    .find_map(|head| head.tuple_elements(logical))
                {
                    Some(("tuple", fields.iter().map(|ty| (None, ty)).collect()))
                } else if let Ty::Array { elem, len, .. } = physical {
                    let is_array = |id| {
                        self.graph.normal_forms.iter().any(|head| {
                            head.declaration == id && head.role == nir::normal_forms::Role::Array
                        })
                    };
                    if let Some((elem_term, term_len)) =
                        nir::normal_forms::array_element_and_len_with(logical, &is_array)
                        && term_len == *len
                    {
                        nir::type_computations::charge_term(logical, self.fuel)
                            .map_err(|e| e.to_string())?;
                        self.print("(array")?;
                        for index in 0..*len {
                            let child = if **elem == Ty::Unit {
                                String::new()
                            } else {
                                self.instruction(format!(
                                    "extractvalue {} {value}, {index}",
                                    physical.llvm()
                                ))
                            };
                            self.print(" ")?;
                            self.value(&elem_term, elem, &child, depth + 1)?;
                        }
                        self.print(")")?;
                        return Ok(());
                    }
                    None
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((tag, fields)) = fields {
            // Match the interpreter's logical value display, including the
            // explicit fields container for anonymous records.
            let close = if matches!(logical, Term::Record(_)) {
                "))"
            } else {
                ")"
            };
            if fields.is_empty() && *physical == Ty::Unit {
                self.print(&format!("({tag}{close}"))?;
                return Ok(());
            }
            let (layout_fields, llvm_indices): (&[Ty], Option<&[usize]>) = match physical {
                Ty::Record(layout) | Ty::PackedRecord(layout) => (layout.as_slice(), None),
                Ty::AlignedRecord(layout) => (
                    layout.fields.as_slice(),
                    Some(layout.field_llvm_indices.as_slice()),
                ),
                _ => return Err("host entry product layout mismatch".into()),
            };
            if fields.len() != layout_fields.len() {
                return Err("host entry product field count mismatch".into());
            }
            self.print(&format!("({tag}"))?;
            for (index, ((name, ty), field)) in
                fields.into_iter().zip(layout_fields.iter()).enumerate()
            {
                let llvm_index = llvm_indices.map_or(index, |m| m[index]);
                let child = if *field == Ty::Unit {
                    String::new()
                } else {
                    self.instruction(format!(
                        "extractvalue {} {value}, {llvm_index}",
                        physical.llvm()
                    ))
                };
                if let Some(name) = name {
                    *self.fuel = self
                        .fuel
                        .checked_sub(name.len().saturating_add(1))
                        .ok_or("host entry field name budget exhausted")?;
                    let name = Literal::String(name.to_owned())
                        .to_string()
                        .replace('%', "%%");
                    self.print(&format!(" (field {name} "))?;
                } else {
                    self.print(" ")?;
                }
                self.value(ty, field, &child, depth + 1)?;
                if name.is_some() {
                    self.print(")")?;
                }
            }
            self.print(close)?;
            return Ok(());
        }
        if !matches!(logical, Term::Primitive(_))
            || repr(self.graph, logical, self.checked)? != *physical
        {
            return Err("host entry product printer requires structural products with primitive leaves; owned nominal values need an entry cleanup adapter".into());
        }
        if matches!(physical, Ty::String | Ty::Symbol) {
            let printer = if *physical == Ty::Symbol {
                "flurry_print_symbol"
            } else {
                "flurry_print_string"
            };
            self.strings = true;
            self.body
                .push_str(&format!("  call void @{printer}({{ ptr, i64 }} {value})\n"));
            return Ok(());
        }
        let format: String = match physical {
            Ty::Unit => "(unit)".into(),
            Ty::Bool => {
                let text = self.instruction(format!(
                    "select i1 {value}, ptr @bool_true, ptr @bool_false"
                ));
                self.args.push(format!("ptr {text}"));
                "(bool %s)".into()
            }
            Ty::Int(32, false) if *logical == Term::Primitive(P::Char) => {
                self.args.push(format!("i32 {value}"));
                "(char %u)".into()
            }
            Ty::Int(0, false) => "(unsigned-integer 0)".into(),
            Ty::Int(bits, signed) if *bits <= 64 => {
                let wide = if *bits < 64 {
                    self.instruction(format!(
                        "{} i{bits} {value} to i64",
                        if *signed { "sext" } else { "zext" }
                    ))
                } else {
                    value.to_owned()
                };
                self.args.push(format!("i64 {wide}"));
                if *signed {
                    "(signed-integer %lld)"
                } else {
                    "(unsigned-integer %llu)"
                }
                .into()
            }
            Ty::Int(128, signed) => {
                self.wide = true;
                let buffer = self.instruction("alloca [41 x i8]".into());
                let text = self.instruction(format!(
                    "call ptr @flurry_decimal_i128(i128 {value}, i1 {signed}, ptr {buffer})"
                ));
                self.args.push(format!("ptr {text}"));
                if *signed {
                    "(signed-integer %s)"
                } else {
                    "(unsigned-integer %s)"
                }
                .into()
            }
            Ty::Int(bits, signed) if *bits > 64 && *bits <= bits::MAX_BIT_WIDTH => {
                self.widths.insert(*bits);
                let buffer =
                    self.instruction(format!("alloca [{} x i8]", decimal::buffer_size(*bits)));
                let text = self.instruction(format!(
                    "call ptr @flurry_decimal_i{bits}(i{bits} {value}, i1 {signed}, ptr {buffer})"
                ));
                self.args.push(format!("ptr {text}"));
                if *signed {
                    "(signed-integer %s)"
                } else {
                    "(unsigned-integer %s)"
                }
                .into()
            }
            Ty::Float16 | Ty::BFloat16 => {
                let bits = if *physical == Ty::BFloat16 {
                    value.to_string()
                } else {
                    self.instruction(format!("bitcast {} {value} to i16", physical.llvm()))
                };
                let wide = self.instruction(format!("zext i16 {bits} to i32"));
                self.args.push(format!("i32 {wide}"));
                if *physical == Ty::Float16 {
                    "(float16 (bits %04x))"
                } else {
                    "(bfloat16 (bits %04x))"
                }
                .into()
            }
            Ty::Float32 | Ty::Float64 => {
                let width = if *physical == Ty::Float32 { 32 } else { 64 };
                let bits =
                    self.instruction(format!("bitcast {} {value} to i{width}", physical.llvm()));
                self.args.push(format!("i{width} {bits}"));
                if width == 32 {
                    "(float32 (bits %08x))"
                } else {
                    "(float64 (bits %016llx))"
                }
                .into()
            }
            _ => return Err("host entry product has an unsupported primitive leaf".into()),
        };
        self.print(&format)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_product_names_require_budget_and_recover() {
        let graph = iir::Package::default();
        let name = "field".repeat(1024);
        let logical = Term::Record(vec![(name.clone(), Term::Primitive(P::Bool))]);
        let physical = Ty::Record(std::sync::Arc::new(vec![Ty::Bool]));
        let error = product_main(&graph, &logical, &physical, "run", false, &mut 1000).unwrap_err();
        assert_eq!(error, "host entry field name budget exhausted");
        let output = product_main(&graph, &logical, &physical, "run", false, &mut 100000).unwrap();
        assert_eq!(
            product_main(&graph, &logical, &physical, "run", false, &mut 100000).unwrap(),
            output
        );
        assert!(output.contains("extractvalue { i1 } %value, 0"));
    }

    #[test]
    fn escaped_product_names_are_data_not_printf_directives() {
        let graph = iir::Package::default();
        let logical = Term::Record(vec![("%s\n\"中".into(), Term::Primitive(P::Bool))]);
        let physical = Ty::Record(std::sync::Arc::new(vec![Ty::Bool]));
        let output = product_main(&graph, &logical, &physical, "run", false, &mut 10000).unwrap();
        assert!(output.contains("\\25\\25\\73"));
        assert!(output.contains("\\5C\\6E"));
        assert!(output.contains("\\E4\\B8\\AD"));
    }

    #[test]
    fn test_main_escapes_dprintf_directives_and_checks_budget() {
        let descriptions = vec!["(error-type \"Pct%sErr\")".to_owned()];
        let err =
            test_main(0, &Ty::Int(32, false), true, Some(&descriptions), &mut 50).unwrap_err();
        assert_eq!(err, "host test entry diagnostic budget exhausted");

        let checked_err = test_main(
            0,
            &Ty::Int(32, false),
            true,
            Some(&descriptions),
            &mut 10_000,
        )
        .unwrap();
        assert!(checked_err.contains("\\25\\25\\73"));
        assert!(checked_err.contains("call { i32, ptr } @flurry_task_entry(ptr %task)"));
        assert!(checked_err.contains("ret i32 101"));
        assert!(checked_err.contains("ret i32 102"));
        assert!(checked_err.contains("ret i32 103"));
        assert!(checked_err.contains("ret i32 104"));

        let unchecked_void = test_main(3, &Ty::Unit, false, None, &mut 10_000).unwrap();
        assert!(unchecked_void.contains("call void @flurry_3()"));
        assert!(unchecked_void.contains("call i32 @flurry_output_finish()"));

        let checked_void = test_main(2, &Ty::Unit, true, None, &mut 10_000).unwrap();
        assert!(checked_void.contains("call { {}, ptr } @flurry_task_entry(ptr %task)"));
        assert!(checked_void.contains("@flurry_test_msg_failure"));
        assert!(!checked_void.contains("ret i32 104"));
    }

    #[test]
    fn batched_test_unit_and_dispatch_main_emit_isolated_entries_and_argv_switch() {
        let shared = batched_test_shared_constants(true, &mut 10_000).unwrap();
        assert!(shared.contains("@flurry_test_msg_failure"));
        assert!(shared.contains("@flurry_test_msg_cancelled"));
        assert!(shared.contains("@flurry_test_msg_effect"));
        assert!(
            batched_test_shared_constants(false, &mut 10_000)
                .unwrap()
                .is_empty()
        );

        let descriptions = vec!["(error-type \"Pct%sErr\")".to_owned()];
        let unit0 = batched_test_unit(0, 4, "t0_", &Ty::Unit, true, None, &mut 10_000).unwrap();
        assert!(
            unit0.contains("define internal { {}, ptr } @flurry_t0_task_entry(ptr nonnull %task)")
        );
        assert!(unit0.contains("call { {}, ptr } @flurry_t0_4(ptr %task)"));
        assert!(unit0.contains("define internal i32 @__flurry_test_0()"));
        assert!(unit0.contains("call { {}, ptr } @flurry_t0_task_entry(ptr %task)"));

        let unit2 = batched_test_unit(
            2,
            1,
            "t2_",
            &Ty::Int(32, false),
            true,
            Some(&descriptions),
            &mut 10_000,
        )
        .unwrap();
        assert!(unit2.contains("@flurry_test_2_err_0"));
        assert!(unit2.contains("\\25\\25\\73"));
        assert!(unit2.contains("define internal i32 @__flurry_test_2()"));
        assert!(unit2.contains("ret i32 104"));

        let dispatch = batched_test_dispatch_main(&[0, 2]);
        assert!(dispatch.contains("define i32 @main(i32 %argc, ptr %argv)"));
        assert!(dispatch.contains("icmp ult i64 %acc_next, 2"));
        assert!(dispatch.contains("i64 0, label %run_0"));
        assert!(dispatch.contains("i64 1, label %run_1"));
        assert!(dispatch.contains("call i32 @__flurry_test_0()"));
        assert!(dispatch.contains("call i32 @__flurry_test_2()"));
        assert!(dispatch.contains("ret i32 105"));
    }
}
