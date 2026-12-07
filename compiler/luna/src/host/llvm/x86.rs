//! x86-64 low-level assembly, Linux syscall, and SIMD/BMI intrinsic lowering for LLVM IR.
use super::*;
use std::fmt::Write as _;

fn vec_elem_llvm(elem: &Ty) -> Result<(&'static str, u64), String> {
    match elem {
        Ty::Int(8, _) => Ok(("i8", 1)),
        Ty::Int(16, _) | Ty::BFloat16 => Ok(("i16", 2)),
        Ty::Int(32, _) => Ok(("i32", 4)),
        Ty::Int(64, _) => Ok(("i64", 8)),
        Ty::Float16 => Ok(("half", 2)),
        Ty::Float32 => Ok(("float", 4)),
        Ty::Float64 => Ok(("double", 8)),
        _ => Err(format!(
            "x86 SIMD vector requires scalar primitive element type, got {}",
            elem.llvm()
        )),
    }
}

fn vec_shape(ty: &Ty, expected_bytes: u64) -> Result<(String, &'static str, usize, u64), String> {
    let Ty::Array { elem, len, .. } = ty else {
        return Err(format!(
            "x86 SIMD intrinsic requires Array<T, N> representation, got {}",
            ty.llvm()
        ));
    };
    let (elem_llvm, elem_bytes) = vec_elem_llvm(elem)?;
    let total_bytes = elem_bytes
        .checked_mul(*len as u64)
        .ok_or("x86 SIMD vector byte width overflow")?;
    if total_bytes != expected_bytes {
        return Err(format!(
            "x86 SIMD intrinsic requires {expected_bytes}-byte vector, got {total_bytes} bytes ({})",
            ty.llvm()
        ));
    }
    Ok((format!("<{len} x {elem_llvm}>"), elem_llvm, *len, total_bytes))
}

fn splat_const_vector(elem_llvm: &str, len: usize, literal: &str) -> String {
    let mut out = String::with_capacity(len * (elem_llvm.len() + literal.len() + 3) + 2);
    out.push('<');
    for i in 0..len {
        if i != 0 {
            out.push_str(", ");
        }
        out.push_str(elem_llvm);
        out.push(' ');
        out.push_str(literal);
    }
    out.push('>');
    out
}

impl Emitter<'_> {
    fn raw_ssa(&mut self, rhs: impl AsRef<str>) -> String {
        self.serial += 1;
        let serial = self.serial;
        let _ = writeln!(&mut self.body, "  %v{serial} = {}", rhs.as_ref());
        format!("%v{serial}")
    }

    fn vec_alloca(&mut self, vec_ty: &str, align: u64) -> String {
        self.serial += 1;
        let serial = self.serial;
        let _ = writeln!(
            &mut self.prologue,
            "  %v{serial} = alloca {vec_ty}, align {align}"
        );
        format!("%v{serial}")
    }

    fn array_to_vec(&mut self, val: &Value, vec_ty: &str, align: u64) -> String {
        let tmp = self.vec_alloca(vec_ty, align);
        self.line(format!(
            "store {} {}, ptr {tmp}, align {align}",
            val.ty.llvm(),
            val.text
        ));
        self.raw_ssa(format!("load {vec_ty}, ptr {tmp}, align {align}"))
    }

    fn vec_to_array(&mut self, vec_ssa: &str, vec_ty: &str, result_ty: Ty, align: u64) -> Value {
        let tmp = self.vec_alloca(vec_ty, align);
        self.line(format!("store {vec_ty} {vec_ssa}, ptr {tmp}, align {align}"));
        let llvm_ty = result_ty.llvm();
        self.instruction(
            result_ty,
            format!("load {llvm_ty}, ptr {tmp}, align {align}"),
        )
    }

    fn x86_check_target(&mut self) -> Result<(), String> {
        if self.graph.target.is_some_and(|t| t.pointer_bits() != 64) {
            return Err("x86-64 intrinsics require a 64-bit target layout".into());
        }
        if let Some(triple) = self.resolved_target_triple() {
            let info = crate::host::tools::TargetTripleInfo::parse(triple);
            if !matches!(info.arch, "x86_64" | "amd64") {
                return Err(format!(
                    "x86-64 intrinsics require an x86_64 target triple, got {triple:?}"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn x86_intrinsic(
        &mut self,
        operation: nir::intrinsics::Operation,
        values: &[Value],
        result_ty: Ty,
    ) -> Result<Value, String> {
        use nir::intrinsics::Operation as Op;
        self.x86_check_target()?;

        // 1. Linux x86-64 direct inline-asm syscalls.
        if operation.is_x86_syscall() {
            self.emitted_effects.has_external_or_indirect_call = true;
            let constraints = match operation {
                Op::X86Syscall0 => "={rax},{rax},~{rcx},~{r11},~{memory}",
                Op::X86Syscall1 => "={rax},{rax},{rdi},~{rcx},~{r11},~{memory}",
                Op::X86Syscall2 => "={rax},{rax},{rdi},{rsi},~{rcx},~{r11},~{memory}",
                Op::X86Syscall3 => "={rax},{rax},{rdi},{rsi},{rdx},~{rcx},~{r11},~{memory}",
                Op::X86Syscall4 => {
                    "={rax},{rax},{rdi},{rsi},{rdx},{r10},~{rcx},~{r11},~{memory}"
                }
                Op::X86Syscall5 => {
                    "={rax},{rax},{rdi},{rsi},{rdx},{r10},{r8},~{rcx},~{r11},~{memory}"
                }
                Op::X86Syscall6 => {
                    "={rax},{rax},{rdi},{rsi},{rdx},{r10},{r8},{r9},~{rcx},~{r11},~{memory}"
                }
                _ => unreachable!(),
            };
            let args = values
                .iter()
                .map(|v| format!("i64 {}", v.text))
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(self.instruction(
                Ty::Int(64, true),
                format!("call i64 asm sideeffect \"syscall\", \"{constraints}\"({args})"),
            ));
        }

        // 2. Scalar architectural instructions and fences.
        match operation {
            Op::X86Pause => {
                self.declarations
                    .insert("declare void @llvm.x86.sse2.pause()".into());
                self.line("call void @llvm.x86.sse2.pause()");
                return Ok(Value::unit());
            }
            Op::X86Rdtsc => {
                self.declarations
                    .insert("declare i64 @llvm.readcyclecounter()".into());
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    "call i64 @llvm.readcyclecounter()".into(),
                ));
            }
            Op::X86Lfence => {
                self.declarations
                    .insert("declare void @llvm.x86.sse2.lfence()".into());
                self.line("call void @llvm.x86.sse2.lfence()");
                return Ok(Value::unit());
            }
            Op::X86Sfence => {
                self.declarations
                    .insert("declare void @llvm.x86.sse.sfence()".into());
                self.line("call void @llvm.x86.sse.sfence()");
                return Ok(Value::unit());
            }
            Op::X86Mfence => {
                self.declarations
                    .insert("declare void @llvm.x86.sse2.mfence()".into());
                self.line("call void @llvm.x86.sse2.mfence()");
                return Ok(Value::unit());
            }
            Op::X86PrefetchT0 => {
                let [addr] = values else {
                    return Err("x86 prefetch_t0 requires 1 argument".into());
                };
                self.declarations
                    .insert("declare void @llvm.prefetch.p0(ptr, i32, i32, i32)".into());
                let ptr = self.instruction(
                    Ty::Pointer,
                    format!("inttoptr {} {} to ptr", addr.ty.llvm(), addr.text),
                );
                self.line(format!(
                    "call void @llvm.prefetch.p0(ptr {}, i32 0, i32 3, i32 1)",
                    ptr.text
                ));
                return Ok(Value::unit());
            }
            Op::X86Bmi1Tzcnt64 => {
                let [x] = values else {
                    return Err("x86 tzcnt64 requires 1 argument".into());
                };
                self.declarations
                    .insert("declare i64 @llvm.cttz.i64(i64, i1 immarg)".into());
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!("call i64 @llvm.cttz.i64(i64 {}, i1 false)", x.text),
                ));
            }
            Op::X86Bmi1Blsr64 => {
                let [x] = values else {
                    return Err("x86 blsr64 requires 1 argument".into());
                };
                let dec = self.raw_ssa(format!("add i64 {}, -1", x.text));
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!("and i64 {}, {dec}", x.text),
                ));
            }
            Op::X86Bmi1Blsi64 => {
                let [x] = values else {
                    return Err("x86 blsi64 requires 1 argument".into());
                };
                let neg = self.raw_ssa(format!("sub i64 0, {}", x.text));
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!("and i64 {}, {neg}", x.text),
                ));
            }
            Op::X86Bmi2Pext64 => {
                let [src, mask] = values else {
                    return Err("x86 pext64 requires 2 arguments".into());
                };
                self.declarations
                    .insert("declare i64 @llvm.x86.bmi.pext.64(i64, i64)".into());
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!(
                        "call i64 @llvm.x86.bmi.pext.64(i64 {}, i64 {})",
                        src.text, mask.text
                    ),
                ));
            }
            Op::X86Bmi2Pdep64 => {
                let [src, mask] = values else {
                    return Err("x86 pdep64 requires 2 arguments".into());
                };
                self.declarations
                    .insert("declare i64 @llvm.x86.bmi.pdep.64(i64, i64)".into());
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!(
                        "call i64 @llvm.x86.bmi.pdep.64(i64 {}, i64 {})",
                        src.text, mask.text
                    ),
                ));
            }
            Op::X86PclmulClmulPrefixXor => {
                let [mask] = values else {
                    return Err("x86 clmul_prefix_xor requires 1 argument".into());
                };
                self.declarations.insert(
                    "declare <2 x i64> @llvm.x86.pclmulqdq(<2 x i64>, <2 x i64>, i8 immarg)".into(),
                );
                let v0 = self.raw_ssa(format!(
                    "insertelement <2 x i64> zeroinitializer, i64 {}, i32 0",
                    mask.text
                ));
                let prod = self.raw_ssa(format!(
                    "call <2 x i64> @llvm.x86.pclmulqdq(<2 x i64> {v0}, <2 x i64> <i64 -1, i64 0>, i8 0)"
                ));
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!("extractelement <2 x i64> {prod}, i32 0"),
                ));
            }
            _ => {}
        }

        // 3. Polymorphic 128/256/512-bit SIMD loads and stores.
        if operation.is_x86_simd_load() {
            let [addr] = values else {
                return Err("x86 SIMD load requires 1 argument".into());
            };
            let (expected_bytes, aligned) = match operation {
                Op::X86Sse2Loadu128 => (16u64, false),
                Op::X86Sse2Loada128 => (16u64, true),
                Op::X86Avx2Loadu256 => (32u64, false),
                Op::X86Avx2Loada256 => (32u64, true),
                Op::X86Avx512Loadu512 => (64u64, false),
                Op::X86Avx512Loada512 => (64u64, true),
                _ => unreachable!(),
            };
            let (vec_ty, _, _, total_bytes) = vec_shape(&result_ty, expected_bytes)?;
            let load_align = if aligned { total_bytes } else { 1 };
            let ptr = self.instruction(
                Ty::Pointer,
                format!("inttoptr {} {} to ptr", addr.ty.llvm(), addr.text),
            );
            let vec = self.raw_ssa(format!("load {vec_ty}, ptr {}, align {load_align}", ptr.text));
            return Ok(self.vec_to_array(&vec, &vec_ty, result_ty, total_bytes));
        }
        if operation.is_x86_simd_store() {
            let [addr, val] = values else {
                return Err("x86 SIMD store requires 2 arguments".into());
            };
            let (expected_bytes, aligned) = match operation {
                Op::X86Sse2Storeu128 => (16u64, false),
                Op::X86Sse2Storea128 => (16u64, true),
                Op::X86Avx2Storeu256 => (32u64, false),
                Op::X86Avx2Storea256 => (32u64, true),
                Op::X86Avx512Storeu512 => (64u64, false),
                Op::X86Avx512Storea512 => (64u64, true),
                _ => unreachable!(),
            };
            let (vec_ty, _, _, total_bytes) = vec_shape(&val.ty, expected_bytes)?;
            let store_align = if aligned { total_bytes } else { 1 };
            let vec = self.array_to_vec(val, &vec_ty, total_bytes);
            let ptr = self.instruction(
                Ty::Pointer,
                format!("inttoptr {} {} to ptr", addr.ty.llvm(), addr.text),
            );
            self.line(format!(
                "store {vec_ty} {vec}, ptr {}, align {store_align}",
                ptr.text
            ));
            return Ok(Value::unit());
        }

        // 4. Splats.
        if matches!(
            operation,
            Op::X86Sse2SplatEpi8
                | Op::X86Sse2SplatEpi32
                | Op::X86Sse2SplatEpi64
                | Op::X86Avx2SplatEpi8
                | Op::X86Avx2SplatEpi32
                | Op::X86Avx2SplatEpi64
                | Op::X86Avx512SplatEpi8
                | Op::X86Avx512SplatEpi32
                | Op::X86Avx512SplatEpi64
        ) {
            let [scalar] = values else {
                return Err("x86 SIMD splat requires 1 argument".into());
            };
            let expected_bytes = match operation {
                Op::X86Sse2SplatEpi8 | Op::X86Sse2SplatEpi32 | Op::X86Sse2SplatEpi64 => 16,
                Op::X86Avx2SplatEpi8 | Op::X86Avx2SplatEpi32 | Op::X86Avx2SplatEpi64 => 32,
                _ => 64,
            };
            let (vec_ty, elem_llvm, len, total_bytes) = vec_shape(&result_ty, expected_bytes)?;
            let v0 = self.raw_ssa(format!(
                "insertelement {vec_ty} poison, {elem_llvm} {}, i32 0",
                scalar.text
            ));
            let vec = self.raw_ssa(format!(
                "shufflevector {vec_ty} {v0}, {vec_ty} poison, <{len} x i32> zeroinitializer"
            ));
            return Ok(self.vec_to_array(&vec, &vec_ty, result_ty, total_bytes));
        }

        // 5. PCLMULQDQ 128-bit vector multiply.
        if operation == Op::X86PclmulPclmulqdq {
            let [a, b, imm] = values else {
                return Err("x86 pclmulqdq requires 3 arguments".into());
            };
            self.declarations.insert(
                "declare <2 x i64> @llvm.x86.pclmulqdq(<2 x i64>, <2 x i64>, i8 immarg)".into(),
            );
            let va = self.array_to_vec(a, "<2 x i64>", 16);
            let vb = self.array_to_vec(b, "<2 x i64>", 16);
            let res_vec = if let Ok(imm_val) = imm.text.parse::<u8>() {
                self.raw_ssa(format!(
                    "call <2 x i64> @llvm.x86.pclmulqdq(<2 x i64> {va}, <2 x i64> {vb}, i8 {imm_val})"
                ))
            } else {
                // `immarg` requires a compile-time immediate; dispatch the 4 effective selector bits (0x00, 0x01, 0x10, 0x11).
                let slot = self.vec_alloca("<2 x i64>", 16);
                let masked = self.raw_ssa(format!("and i8 {}, 17", imm.text));
                let bb0 = self.fresh();
                let bb1 = self.fresh();
                let bb16 = self.fresh();
                let bb17 = self.fresh();
                let done = self.fresh();
                self.line(format!(
                    "switch i8 {masked}, label %{bb0} [ i8 1, label %{bb1} i8 16, label %{bb16} i8 17, label %{bb17} ]"
                ));
                for (bb, k) in [(&bb0, 0u8), (&bb1, 1), (&bb16, 16), (&bb17, 17)] {
                    self.label(bb);
                    let r = self.raw_ssa(format!(
                        "call <2 x i64> @llvm.x86.pclmulqdq(<2 x i64> {va}, <2 x i64> {vb}, i8 {k})"
                    ));
                    self.line(format!("store <2 x i64> {r}, ptr {slot}, align 16"));
                    self.branch(&done);
                }
                self.label(&done);
                self.raw_ssa(format!("load <2 x i64>, ptr {slot}, align 16"))
            };
            return Ok(self.vec_to_array(&res_vec, "<2 x i64>", result_ty, 16));
        }

        // 6. Mask extraction & AVX-512 mask comparisons.
        match operation {
            Op::X86Sse2Pmovmskb => {
                let [a] = values else {
                    return Err("x86 pmovmskb requires 1 argument".into());
                };
                self.declarations
                    .insert("declare i32 @llvm.x86.sse2.pmovmskb.128(<16 x i8>)".into());
                let va = self.array_to_vec(a, "<16 x i8>", 16);
                return Ok(self.instruction(
                    Ty::Int(32, false),
                    format!("call i32 @llvm.x86.sse2.pmovmskb.128(<16 x i8> {va})"),
                ));
            }
            Op::X86Avx2Vpmovmskb => {
                let [a] = values else {
                    return Err("x86 vpmovmskb requires 1 argument".into());
                };
                self.declarations
                    .insert("declare i32 @llvm.x86.avx2.pmovmskb(<32 x i8>)".into());
                let va = self.array_to_vec(a, "<32 x i8>", 32);
                return Ok(self.instruction(
                    Ty::Int(32, false),
                    format!("call i32 @llvm.x86.avx2.pmovmskb(<32 x i8> {va})"),
                ));
            }
            Op::X86Avx512Vmovb2m => {
                let [a] = values else {
                    return Err("x86 vmovb2m requires 1 argument".into());
                };
                let va = self.array_to_vec(a, "<64 x i8>", 64);
                let cmp = self.raw_ssa(format!("icmp slt <64 x i8> {va}, zeroinitializer"));
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!("bitcast <64 x i1> {cmp} to i64"),
                ));
            }
            Op::X86Avx512VpcmpeqbMask
            | Op::X86Avx512Vpcmpltu8Mask
            | Op::X86Avx512Vpcmpgtu8Mask
            | Op::X86Avx512VpcmpgtbMask => {
                let [a, b] = values else {
                    return Err("x86 avx512 compare mask requires 2 arguments".into());
                };
                let pred = match operation {
                    Op::X86Avx512VpcmpeqbMask => "eq",
                    Op::X86Avx512Vpcmpltu8Mask => "ult",
                    Op::X86Avx512Vpcmpgtu8Mask => "ugt",
                    Op::X86Avx512VpcmpgtbMask => "sgt",
                    _ => unreachable!(),
                };
                let va = self.array_to_vec(a, "<64 x i8>", 64);
                let vb = self.array_to_vec(b, "<64 x i8>", 64);
                let cmp = self.raw_ssa(format!("icmp {pred} <64 x i8> {va}, {vb}"));
                return Ok(self.instruction(
                    Ty::Int(64, false),
                    format!("bitcast <64 x i1> {cmp} to i64"),
                ));
            }
            _ => {}
        }

        // 7. Unary nibble shift (`psrl_nibble` / `vpsrl_nibble`).
        if matches!(
            operation,
            Op::X86Sse2PsrlNibble | Op::X86Avx2VpsrlNibble | Op::X86Avx512VpsrlNibble
        ) {
            let [a] = values else {
                return Err("x86 psrl_nibble requires 1 argument".into());
            };
            let len: usize = match operation {
                Op::X86Sse2PsrlNibble => 16,
                Op::X86Avx2VpsrlNibble => 32,
                Op::X86Avx512VpsrlNibble => 64,
                _ => unreachable!(),
            };
            let align = len as u64;
            let vec_ty = format!("<{len} x i8>");
            let va = self.array_to_vec(a, &vec_ty, align);
            let four = splat_const_vector("i8", len, "4");
            let res = self.raw_ssa(format!("lshr {vec_ty} {va}, {four}"));
            return Ok(self.vec_to_array(&res, &vec_ty, result_ty, align));
        }

        // 8. Binary vector operations (byte, i32, f64 across SSE2 / SSSE3 / AVX2 / AVX-512).
        let [a, b] = values else {
            return Err(format!(
                "x86 SIMD operation `{}` requires 2 arguments",
                operation.name()
            ));
        };
        let (vec_ty, elem_llvm, len, align): (String, &str, usize, u64) = match operation {
            Op::X86Sse2Pcmpeqb
            | Op::X86Sse2Pcmpgtb
            | Op::X86Sse2Pcmpltu8
            | Op::X86Sse2Pand
            | Op::X86Sse2Por
            | Op::X86Sse2Pxor
            | Op::X86Sse2Pandn
            | Op::X86Sse2Paddb
            | Op::X86Sse2Psubb
            | Op::X86Sse2Pminub
            | Op::X86Sse2Pmaxub
            | Op::X86Ssse3Pshufb => ("<16 x i8>".into(), "i8", 16, 16),
            Op::X86Sse2Paddd | Op::X86Sse2Psubd => ("<4 x i32>".into(), "i32", 4, 16),
            Op::X86Sse2Addpd | Op::X86Sse2Subpd | Op::X86Sse2Mulpd | Op::X86Sse2Divpd => {
                ("<2 x double>".into(), "double", 2, 16)
            }
            Op::X86Avx2Vpcmpeqb
            | Op::X86Avx2Vpcmpgtb
            | Op::X86Avx2Vpcmpltu8
            | Op::X86Avx2Vpand
            | Op::X86Avx2Vpor
            | Op::X86Avx2Vpxor
            | Op::X86Avx2Vpandn
            | Op::X86Avx2Vpaddb
            | Op::X86Avx2Vpsubb
            | Op::X86Avx2Vpminub
            | Op::X86Avx2Vpmaxub
            | Op::X86Avx2Vpshufb => ("<32 x i8>".into(), "i8", 32, 32),
            Op::X86Avx2Vpaddd | Op::X86Avx2Vpsubd => ("<8 x i32>".into(), "i32", 8, 32),
            Op::X86Avx2Vaddpd | Op::X86Avx2Vsubpd | Op::X86Avx2Vmulpd | Op::X86Avx2Vdivpd => {
                ("<4 x double>".into(), "double", 4, 32)
            }
            Op::X86Avx512Vpandq
            | Op::X86Avx512Vporq
            | Op::X86Avx512Vpxorq
            | Op::X86Avx512Vpaddb
            | Op::X86Avx512Vpsubb
            | Op::X86Avx512Vpminub
            | Op::X86Avx512Vpmaxub
            | Op::X86Avx512Vpshufb => ("<64 x i8>".into(), "i8", 64, 64),
            Op::X86Avx512Vpaddd | Op::X86Avx512Vpsubd => ("<16 x i32>".into(), "i32", 16, 64),
            Op::X86Avx512Vaddpd
            | Op::X86Avx512Vsubpd
            | Op::X86Avx512Vmulpd
            | Op::X86Avx512Vdivpd => ("<8 x double>".into(), "double", 8, 64),
            _ => {
                return Err(format!(
                    "unhandled x86 intrinsic operation `{}`",
                    operation.name()
                ));
            }
        };

        let va = self.array_to_vec(a, &vec_ty, align);
        let vb = self.array_to_vec(b, &vec_ty, align);

        let res = match operation {
            Op::X86Sse2Pcmpeqb | Op::X86Avx2Vpcmpeqb => {
                let c = self.raw_ssa(format!("icmp eq {vec_ty} {va}, {vb}"));
                self.raw_ssa(format!("sext <{len} x i1> {c} to {vec_ty}"))
            }
            Op::X86Sse2Pcmpgtb | Op::X86Avx2Vpcmpgtb => {
                let c = self.raw_ssa(format!("icmp sgt {vec_ty} {va}, {vb}"));
                self.raw_ssa(format!("sext <{len} x i1> {c} to {vec_ty}"))
            }
            Op::X86Sse2Pcmpltu8 | Op::X86Avx2Vpcmpltu8 => {
                let c = self.raw_ssa(format!("icmp ult {vec_ty} {va}, {vb}"));
                self.raw_ssa(format!("sext <{len} x i1> {c} to {vec_ty}"))
            }
            Op::X86Sse2Pand | Op::X86Avx2Vpand | Op::X86Avx512Vpandq => {
                self.raw_ssa(format!("and {vec_ty} {va}, {vb}"))
            }
            Op::X86Sse2Por | Op::X86Avx2Vpor | Op::X86Avx512Vporq => {
                self.raw_ssa(format!("or {vec_ty} {va}, {vb}"))
            }
            Op::X86Sse2Pxor | Op::X86Avx2Vpxor | Op::X86Avx512Vpxorq => {
                self.raw_ssa(format!("xor {vec_ty} {va}, {vb}"))
            }
            Op::X86Sse2Pandn | Op::X86Avx2Vpandn => {
                let ones = splat_const_vector(elem_llvm, len, "-1");
                let not_a = self.raw_ssa(format!("xor {vec_ty} {va}, {ones}"));
                self.raw_ssa(format!("and {vec_ty} {not_a}, {vb}"))
            }
            Op::X86Sse2Paddb
            | Op::X86Avx2Vpaddb
            | Op::X86Avx512Vpaddb
            | Op::X86Sse2Paddd
            | Op::X86Avx2Vpaddd
            | Op::X86Avx512Vpaddd => self.raw_ssa(format!("add {vec_ty} {va}, {vb}")),
            Op::X86Sse2Psubb
            | Op::X86Avx2Vpsubb
            | Op::X86Avx512Vpsubb
            | Op::X86Sse2Psubd
            | Op::X86Avx2Vpsubd
            | Op::X86Avx512Vpsubd => self.raw_ssa(format!("sub {vec_ty} {va}, {vb}")),
            Op::X86Sse2Pminub | Op::X86Avx2Vpminub | Op::X86Avx512Vpminub => {
                let sym = format!("llvm.umin.v{len}i8");
                self.declarations
                    .insert(format!("declare {vec_ty} @{sym}({vec_ty}, {vec_ty})"));
                self.raw_ssa(format!("call {vec_ty} @{sym}({vec_ty} {va}, {vec_ty} {vb})"))
            }
            Op::X86Sse2Pmaxub | Op::X86Avx2Vpmaxub | Op::X86Avx512Vpmaxub => {
                let sym = format!("llvm.umax.v{len}i8");
                self.declarations
                    .insert(format!("declare {vec_ty} @{sym}({vec_ty}, {vec_ty})"));
                self.raw_ssa(format!("call {vec_ty} @{sym}({vec_ty} {va}, {vec_ty} {vb})"))
            }
            Op::X86Ssse3Pshufb => {
                self.declarations.insert(
                    "declare <16 x i8> @llvm.x86.ssse3.pshuf.b.128(<16 x i8>, <16 x i8>)".into(),
                );
                self.raw_ssa(format!(
                    "call <16 x i8> @llvm.x86.ssse3.pshuf.b.128(<16 x i8> {va}, <16 x i8> {vb})"
                ))
            }
            Op::X86Avx2Vpshufb => {
                self.declarations.insert(
                    "declare <32 x i8> @llvm.x86.avx2.pshuf.b(<32 x i8>, <32 x i8>)".into(),
                );
                self.raw_ssa(format!(
                    "call <32 x i8> @llvm.x86.avx2.pshuf.b(<32 x i8> {va}, <32 x i8> {vb})"
                ))
            }
            Op::X86Avx512Vpshufb => {
                self.declarations.insert(
                    "declare <64 x i8> @llvm.x86.avx512.pshuf.b.512(<64 x i8>, <64 x i8>)".into(),
                );
                self.raw_ssa(format!(
                    "call <64 x i8> @llvm.x86.avx512.pshuf.b.512(<64 x i8> {va}, <64 x i8> {vb})"
                ))
            }
            Op::X86Sse2Addpd | Op::X86Avx2Vaddpd | Op::X86Avx512Vaddpd => {
                self.raw_ssa(format!("fadd {vec_ty} {va}, {vb}"))
            }
            Op::X86Sse2Subpd | Op::X86Avx2Vsubpd | Op::X86Avx512Vsubpd => {
                self.raw_ssa(format!("fsub {vec_ty} {va}, {vb}"))
            }
            Op::X86Sse2Mulpd | Op::X86Avx2Vmulpd | Op::X86Avx512Vmulpd => {
                self.raw_ssa(format!("fmul {vec_ty} {va}, {vb}"))
            }
            Op::X86Sse2Divpd | Op::X86Avx2Vdivpd | Op::X86Avx512Vdivpd => {
                self.raw_ssa(format!("fdiv {vec_ty} {va}, {vb}"))
            }
            _ => unreachable!(),
        };

        Ok(self.vec_to_array(&res, &vec_ty, result_ty, align))
    }
}
