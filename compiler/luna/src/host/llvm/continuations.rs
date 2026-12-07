//! Pooled-stack continuation runtime declarations and intrinsic lowering.
use super::*;

pub(super) fn target_context_switch_ir(
    target_triple: Option<&str>,
) -> Result<String, String> {
    let info = target_triple.map(crate::host::tools::TargetTripleInfo::parse);
    let arch = info.as_ref().map(|i| i.arch).unwrap_or("x86_64");
    let is_windows = info.as_ref().is_some_and(|i| i.is_windows);
    if is_windows {
        return Err(format!(
            "host pooled-stack capturing continuations require POSIX mmap/mprotect and SysV/AAPCS64 ABI; Windows target {target_triple:?} is not yet supported"
        ));
    }
    let is_darwin_or_bsd = target_triple.is_some_and(|t| {
        t.contains("darwin")
            || t.contains("macos")
            || t.contains("ios")
            || t.contains("freebsd")
            || t.contains("netbsd")
            || t.contains("openbsd")
    });
    // MAP_PRIVATE | MAP_ANONYMOUS: 0x02 | 0x20 = 34 on Linux; 0x02 | 0x1000 = 4098 on Darwin/BSD.
    let mmap_anon_flags: i32 = if is_darwin_or_bsd { 4098 } else { 34 };
    // Apple Silicon uses 16 KiB pages; x86_64/Linux uses 4 KiB pages.
    let guard_bytes: u64 = if is_darwin_or_bsd && matches!(arch, "aarch64" | "aarch64_be" | "arm64") {
        16384
    } else {
        4096
    };
    let asm = match arch {
        "x86_64" | "amd64" => X86_64_CTX_SWITCH_IR,
        "aarch64" | "aarch64_be" | "arm64" => AARCH64_CTX_SWITCH_IR,
        other => {
            return Err(format!(
                "host pooled-stack capturing continuations require x86_64 or aarch64 target, got {other:?}"
            ));
        }
    };
    Ok(format!(
        "@flurry_mmap_anon_flags = internal constant i32 {mmap_anon_flags}, align 4\n@flurry_stack_guard_bytes = internal constant i64 {guard_bytes}, align 8\n{asm}"
    ))
}

const X86_64_CTX_SWITCH_IR: &str = r#"module asm ".text"
module asm ".p2align 4"
module asm "flurry_ctx_switch:"
module asm "  push %rbp"
module asm "  push %rbx"
module asm "  push %r12"
module asm "  push %r13"
module asm "  push %r14"
module asm "  push %r15"
module asm "  sub $8, %rsp"
module asm "  stmxcsr (%rsp)"
module asm "  fnstcw 4(%rsp)"
module asm "  mov %rsp, (%rdi)"
module asm "  mov %rsi, %rsp"
module asm "  mov %rdx, %rax"
module asm "  fldcw 4(%rsp)"
module asm "  ldmxcsr (%rsp)"
module asm "  add $8, %rsp"
module asm "  pop %r15"
module asm "  pop %r14"
module asm "  pop %r13"
module asm "  pop %r12"
module asm "  pop %rbx"
module asm "  pop %rbp"
module asm "  ret"
module asm ".p2align 4"
module asm "flurry_ctx_trampoline:"
module asm "  mov %rax, %rdi"
module asm "  jmp *%r12"

define internal ptr @flurry_cont_init_frame(ptr %base, i64 %bytes, ptr %entry_target) {
entry:
  %end = getelementptr i8, ptr %base, i64 %bytes
  %end_i = ptrtoint ptr %end to i64
  %top_i = and i64 %end_i, -16
  %sp_i = sub i64 %top_i, 72
  %sp = inttoptr i64 %sp_i to ptr
  %mxcsr_p = getelementptr i8, ptr %sp, i64 0
  store i32 8064, ptr %mxcsr_p, align 4
  %fcw_p = getelementptr i8, ptr %sp, i64 4
  store i16 895, ptr %fcw_p, align 2
  %pad_p = getelementptr i8, ptr %sp, i64 6
  store i16 0, ptr %pad_p, align 2
  %s1 = getelementptr ptr, ptr %sp, i64 1
  store ptr null, ptr %s1, align 8
  %s2 = getelementptr ptr, ptr %sp, i64 2
  store ptr null, ptr %s2, align 8
  %s3 = getelementptr ptr, ptr %sp, i64 3
  store ptr null, ptr %s3, align 8
  %s4 = getelementptr ptr, ptr %sp, i64 4
  store ptr %entry_target, ptr %s4, align 8
  %s5 = getelementptr ptr, ptr %sp, i64 5
  store ptr null, ptr %s5, align 8
  %s6 = getelementptr ptr, ptr %sp, i64 6
  store ptr null, ptr %s6, align 8
  %s7 = getelementptr ptr, ptr %sp, i64 7
  store ptr @flurry_ctx_trampoline, ptr %s7, align 8
  %s8 = getelementptr ptr, ptr %sp, i64 8
  store ptr null, ptr %s8, align 8
  ret ptr %sp
}
"#;

const AARCH64_CTX_SWITCH_IR: &str = r#"module asm ".text"
module asm ".p2align 4"
module asm "flurry_ctx_switch:"
module asm "  sub sp, sp, #176"
module asm "  stp x19, x20, [sp, #0]"
module asm "  stp x21, x22, [sp, #16]"
module asm "  stp x23, x24, [sp, #32]"
module asm "  stp x25, x26, [sp, #48]"
module asm "  stp x27, x28, [sp, #64]"
module asm "  stp x29, x30, [sp, #80]"
module asm "  stp d8, d9, [sp, #96]"
module asm "  stp d10, d11, [sp, #112]"
module asm "  stp d12, d13, [sp, #128]"
module asm "  stp d14, d15, [sp, #144]"
module asm "  mrs x3, fpcr"
module asm "  str x3, [sp, #160]"
module asm "  mov x3, sp"
module asm "  str x3, [x0]"
module asm "  mov sp, x1"
module asm "  ldr x3, [sp, #160]"
module asm "  msr fpcr, x3"
module asm "  ldp d14, d15, [sp, #144]"
module asm "  ldp d12, d13, [sp, #128]"
module asm "  ldp d10, d11, [sp, #112]"
module asm "  ldp d8, d9, [sp, #96]"
module asm "  ldp x29, x30, [sp, #80]"
module asm "  ldp x27, x28, [sp, #64]"
module asm "  ldp x25, x26, [sp, #48]"
module asm "  ldp x23, x24, [sp, #32]"
module asm "  ldp x21, x22, [sp, #16]"
module asm "  ldp x19, x20, [sp, #0]"
module asm "  add sp, sp, #176"
module asm "  mov x0, x2"
module asm "  ret"
module asm ".p2align 4"
module asm "flurry_ctx_trampoline:"
module asm "  br x19"

define internal ptr @flurry_cont_init_frame(ptr %base, i64 %bytes, ptr %entry_target) {
entry:
  %end = getelementptr i8, ptr %base, i64 %bytes
  %end_i = ptrtoint ptr %end to i64
  %top_i = and i64 %end_i, -16
  %sp_i = sub i64 %top_i, 176
  %sp = inttoptr i64 %sp_i to ptr
  %x19_p = getelementptr i8, ptr %sp, i64 0
  store ptr %entry_target, ptr %x19_p, align 8
  %x30_p = getelementptr i8, ptr %sp, i64 88
  store ptr @flurry_ctx_trampoline, ptr %x30_p, align 8
  %fpcr_p = getelementptr i8, ptr %sp, i64 160
  store i64 0, ptr %fpcr_p, align 8
  ret ptr %sp
}
"#;

impl Emitter<'_> {
    pub(super) fn install_continuation_runtime(&mut self) -> Result<(), String> {
        let triple = self.resolved_target_triple().map(str::to_owned);
        let asm = target_context_switch_ir(triple.as_deref())?;
        self.declarations.insert(asm);
        self.declarations.insert("declare ptr @malloc(i64)".into());
        self.declarations.insert("declare void @free(ptr)".into());
        self.declarations
            .insert("declare ptr @mmap(ptr, i64, i32, i32, i32, i64)".into());
        self.declarations
            .insert("declare i32 @mprotect(ptr, i64, i32)".into());
        self.declarations
            .insert("declare i32 @munmap(ptr, i64)".into());
        self.declarations
            .insert("declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)".into());
        self.declarations
            .insert(include_str!("continuations.ll").into());
        Ok(())
    }

    pub(super) fn continuation_intrinsic(
        &mut self,
        operation: nir::intrinsics::Operation,
        values: &[Value],
        result_ty: Ty,
    ) -> Result<Value, String> {
        use nir::intrinsics::Operation;
        if !self.checked {
            return Err("host Continuation operations require checked resource compilation".into());
        }
        self.install_continuation_runtime()?;
        self.emitted_effects.has_external_or_indirect_call = true;
        self.emitted_effects.has_trap_or_unwind = true;
        match operation {
            Operation::ContinuationResumeRaw => {
                let [cont, arg_addr, out_addr] = values else {
                    return Err("host continuation_resume_raw requires 3 operands".into());
                };
                if cont.ty != Ty::Pointer {
                    return Err("host continuation_resume_raw requires Continuation handle".into());
                }
                let Ty::Int(_, false) = arg_addr.ty else {
                    return Err("host continuation_resume_raw requires usize arg_addr".into());
                };
                if out_addr.ty != arg_addr.ty || result_ty != arg_addr.ty {
                    return Err("host continuation_resume_raw requires usize representation".into());
                }
                let raw = self.instruction(
                    Ty::Int(64, false),
                    format!(
                        "call i64 @flurry_cont_resume_raw(ptr {}, i64 {}, i64 {}, ptr %task)",
                        cont.text, arg_addr.text, out_addr.text
                    ),
                );
                if result_ty == Ty::Int(64, false) {
                    Ok(raw)
                } else {
                    Ok(self.instruction(
                        result_ty.clone(),
                        format!("trunc i64 {} to {}", raw.text, result_ty.llvm()),
                    ))
                }
            }
            Operation::ContinuationAbortRaw => {
                let [cont] = values else {
                    return Err("host continuation_abort_raw requires 1 operand".into());
                };
                if cont.ty != Ty::Pointer || result_ty != Ty::Unit {
                    return Err("host continuation_abort_raw representation mismatch".into());
                }
                self.line(format!(
                    "call void @flurry_cont_abort(ptr {}, ptr %task)",
                    cont.text
                ));
                Ok(Value::unit())
            }
            Operation::ContinuationCrossesCFrame => {
                let [cont_ptr] = values else {
                    return Err("host continuation_crosses_c_frame requires 1 operand".into());
                };
                if cont_ptr.ty != Ty::Pointer || result_ty != Ty::Bool {
                    return Err("host continuation_crosses_c_frame representation mismatch".into());
                }
                let handle = self.instruction(
                    Ty::Pointer,
                    format!("load ptr, ptr {}, align 8", cont_ptr.text),
                );
                Ok(self.instruction(
                    Ty::Bool,
                    format!("call i1 @flurry_cont_crosses_c_frame(ptr {})", handle.text),
                ))
            }
            Operation::ContinuationOriginThreadId => {
                let [cont_ptr] = values else {
                    return Err("host continuation_origin_thread_id requires 1 operand".into());
                };
                if cont_ptr.ty != Ty::Pointer || result_ty != Ty::Int(64, false) {
                    return Err("host continuation_origin_thread_id representation mismatch".into());
                }
                let handle = self.instruction(
                    Ty::Pointer,
                    format!("load ptr, ptr {}, align 8", cont_ptr.text),
                );
                Ok(self.instruction(
                    Ty::Int(64, false),
                    format!(
                        "call i64 @flurry_cont_origin_thread_id(ptr {})",
                        handle.text
                    ),
                ))
            }
            _ => Err("unsupported host continuation intrinsic".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pooled_stack_allows_resume_across_c_frame_and_traps_on_abort_across_c_frame() {
        let asm = target_context_switch_ir(Some("x86_64-pc-linux-gnu")).unwrap();
        let task_ll = include_str!("task_context.ll");
        let cont_ll = include_str!("continuations.ll");

        // Build a native test where a pooled-stack body enters a simulated C-ABI frame
        // (`@flurry_c_frame_depth` incremented), suspends (`crosses_c_frame == true`),
        // resumes cleanly when resumed, and traps when aborted across the C frame.
        let make_ir = |abort_instead_of_resume: bool| {
            let consume = if abort_instead_of_resume {
                "  call void @flurry_cont_abort(ptr %k, ptr %task)\n  ret { {}, ptr } { {} poison, ptr null }"
            } else {
                "  store i8 1, ptr %resumed_out, align 1\n  store i64 7, ptr %y_out, align 8\n  ret { {}, ptr } { {} poison, ptr null }"
            };
            format!(
                r#"declare void @llvm.trap()
declare ptr @malloc(i64)
declare void @free(ptr)
declare ptr @mmap(ptr, i64, i32, i32, i32, i64)
declare i32 @mprotect(ptr, i64, i32)
declare i32 @munmap(ptr, i64)
declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)
{task_ll}
{asm}
{cont_ll}

define internal {{ {{}}, ptr }} @c_framed_handler(ptr %env, ptr %args, ptr %k, ptr %y_out, ptr %b_out, ptr %resumed_out, ptr %task) {{
entry:
  %cross = call i1 @flurry_cont_crosses_c_frame(ptr %k)
  br i1 %cross, label %ok_c, label %fail
fail:
  call void @llvm.trap()
  unreachable
ok_c:
  %tid = call i64 @flurry_cont_origin_thread_id(ptr %k)
  %tid_nz = icmp ne i64 %tid, 0
  br i1 %tid_nz, label %do_consume, label %fail
do_consume:
{consume}
}}

define internal {{ {{}}, ptr }} @c_framed_body(ptr %env, ptr %out_b, ptr %task) {{
entry:
  %d0 = load i64, ptr @flurry_c_frame_depth, align 8
  %d1 = add i64 %d0, 1
  store i64 %d1, ptr @flurry_c_frame_depth, align 8
  %y = alloca i64, align 8
  %aborted = call i8 @flurry_cont_suspend(ptr @c_framed_handler, ptr null, ptr null, ptr %y, i64 8)
  store i64 %d0, ptr @flurry_c_frame_depth, align 8
  %yv = load i64, ptr %y, align 8
  %sum = add i64 %yv, 35
  store i64 %sum, ptr %out_b, align 8
  ret {{ {{}}, ptr }} {{ {{}} poison, ptr null }}
}}

define i32 @main() {{
entry:
  %task = alloca %flurry.task
  call void @flurry_task_init(ptr %task, ptr null)
  %out = alloca i64, align 8
  store i64 0, ptr %out, align 8
  %ctrl = call ptr @flurry_cap_run(ptr @c_framed_body, ptr null, ptr %out, i64 8, ptr %task)
  %ok_ctrl = icmp eq ptr %ctrl, null
  %val = load i64, ptr %out, align 8
  %ok_val = icmp eq i64 %val, 42
  %ok = and i1 %ok_ctrl, %ok_val
  %bad = xor i1 %ok, true
  %code = zext i1 %bad to i32
  ret i32 %code
}}
"#
            )
        };

        let tools = crate::host::Toolchain::default();
        for opt in [
            crate::host::OptimizationLevel::O0,
            crate::host::OptimizationLevel::O3,
        ] {
            let tc = crate::host::Toolchain {
                optimization: opt,
                ..tools.clone()
            };
            let resume_out = tc.execute_test_ir(&make_ir(false)).unwrap();
            assert!(
                resume_out.status.success(),
                "resume across C frame must succeed ({opt:?})"
            );
            let abort_out = tc.execute_test_ir(&make_ir(true)).unwrap();
            assert!(
                !abort_out.status.success(),
                "abort across C frame must trap ({opt:?})"
            );
        }
    }

    #[test]
    fn target_context_switch_rejects_windows_and_selects_os_flags() {
        let win_err = target_context_switch_ir(Some("x86_64-pc-windows-msvc")).unwrap_err();
        assert!(win_err.contains("Windows"), "unexpected error: {win_err}");

        let linux_x64 = target_context_switch_ir(Some("x86_64-pc-linux-gnu")).unwrap();
        assert!(linux_x64.contains("@flurry_mmap_anon_flags = internal constant i32 34"));
        assert!(linux_x64.contains("@flurry_stack_guard_bytes = internal constant i64 4096"));
        assert!(linux_x64.contains("stmxcsr (%rsp)"));
        assert!(linux_x64.contains("fnstcw 4(%rsp)"));

        let darwin_arm64 = target_context_switch_ir(Some("aarch64-apple-darwin")).unwrap();
        assert!(darwin_arm64.contains("@flurry_mmap_anon_flags = internal constant i32 4098"));
        assert!(darwin_arm64.contains("@flurry_stack_guard_bytes = internal constant i64 16384"));
        assert!(darwin_arm64.contains("mrs x3, fpcr"));
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn context_switch_preserves_mxcsr_across_suspend_and_resume() {
        let asm = target_context_switch_ir(Some("x86_64-pc-linux-gnu")).unwrap();
        let task_ll = include_str!("task_context.ll");
        let cont_ll = include_str!("continuations.ll");

        let ir = format!(
            r#"declare void @llvm.trap()
declare ptr @malloc(i64)
declare void @free(ptr)
declare ptr @mmap(ptr, i64, i32, i32, i32, i64)
declare i32 @mprotect(ptr, i64, i32)
declare i32 @munmap(ptr, i64)
declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)
{task_ll}
{asm}
{cont_ll}

define internal i32 @read_mxcsr() {{
entry:
  %slot = alloca i32, align 4
  call void asm sideeffect "stmxcsr $0", "=*m,~{{memory}}"(ptr elementtype(i32) %slot)
  %v = load i32, ptr %slot, align 4
  ret i32 %v
}}

define internal void @write_mxcsr(i32 %v) {{
entry:
  %slot = alloca i32, align 4
  store i32 %v, ptr %slot, align 4
  call void asm sideeffect "ldmxcsr $0", "*m,~{{memory}}"(ptr elementtype(i32) %slot)
  ret void
}}

define internal {{ {{}}, ptr }} @mxcsr_handler(ptr %env, ptr %args, ptr %k, ptr %y_out, ptr %b_out, ptr %resumed_out, ptr %task) {{
entry:
  ; Handler must observe caller's default MXCSR rounding bits (0x0000), not FE_UPWARD (0x4000).
  %cur = call i32 @read_mxcsr()
  %rc_bits = and i32 %cur, 24576
  %is_default = icmp eq i32 %rc_bits, 0
  br i1 %is_default, label %ok, label %fail
fail:
  call void @llvm.trap()
  unreachable
ok:
  store i8 1, ptr %resumed_out, align 1
  store i64 1, ptr %y_out, align 8
  ret {{ {{}}, ptr }} {{ {{}} poison, ptr null }}
}}

define internal {{ {{}}, ptr }} @mxcsr_body(ptr %env, ptr %out_b, ptr %task) {{
entry:
  ; Set MXCSR rounding mode to FE_UPWARD (0x4000 | 0x1F80 = 0x5F80 = 24448).
  call void @write_mxcsr(i32 24448)
  %y = alloca i64, align 8
  %aborted = call i8 @flurry_cont_suspend(ptr @mxcsr_handler, ptr null, ptr null, ptr %y, i64 8)
  %after = call i32 @read_mxcsr()
  %rc_bits = and i32 %after, 24576
  ; Rounding mode inside continuation must still be FE_UPWARD (0x4000 = 16384).
  %ok = icmp eq i32 %rc_bits, 16384
  %val = select i1 %ok, i64 77, i64 0
  store i64 %val, ptr %out_b, align 8
  ret {{ {{}}, ptr }} {{ {{}} poison, ptr null }}
}}

define i32 @main() {{
entry:
  %task = alloca %flurry.task
  call void @flurry_task_init(ptr %task, ptr null)
  %out = alloca i64, align 8
  store i64 0, ptr %out, align 8
  %ctrl = call ptr @flurry_cap_run(ptr @mxcsr_body, ptr null, ptr %out, i64 8, ptr %task)
  %ok_ctrl = icmp eq ptr %ctrl, null
  %val = load i64, ptr %out, align 8
  %ok_val = icmp eq i64 %val, 77
  %after_main = call i32 @read_mxcsr()
  %main_rc = and i32 %after_main, 24576
  %ok_main = icmp eq i32 %main_rc, 0
  %ok0 = and i1 %ok_ctrl, %ok_val
  %ok = and i1 %ok0, %ok_main
  %bad = xor i1 %ok, true
  %code = zext i1 %bad to i32
  ret i32 %code
}}
"#
        );

        let tools = crate::host::Toolchain::default();
        for opt in [
            crate::host::OptimizationLevel::O0,
            crate::host::OptimizationLevel::O3,
        ] {
            let tc = crate::host::Toolchain {
                optimization: opt,
                ..tools.clone()
            };
            let out = tc.execute_test_ir(&ir).unwrap();
            assert!(
                out.status.success(),
                "MXCSR must be isolated and preserved across context switch ({opt:?})"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn custom_stack_pool_vtable_dispatch_and_oom_returns_failure_control() {
        let asm = target_context_switch_ir(Some("x86_64-pc-linux-gnu")).unwrap();
        let task_ll = include_str!("task_context.ll");
        let cont_ll = include_str!("continuations.ll");

        let ir = format!(
            r#"declare void @llvm.trap()
declare ptr @malloc(i64)
declare void @free(ptr)
declare ptr @mmap(ptr, i64, i32, i32, i32, i64)
declare i32 @mprotect(ptr, i64, i32)
declare i32 @munmap(ptr, i64)
declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)
{task_ll}
{asm}
{cont_ll}

; Context struct: {{ i64 acquire_calls, i64 release_calls, i64 last_requested_bytes }}
%pool.ctx = type {{ i64, i64, i64 }}

define internal ptr @custom_acquire(ptr %ctx, i64 %req, ptr %out_bytes) {{
entry:
  %ac_p = getelementptr %pool.ctx, ptr %ctx, i32 0, i32 0
  %ac = load i64, ptr %ac_p, align 8
  %ac1 = add i64 %ac, 1
  store i64 %ac1, ptr %ac_p, align 8
  %req_p = getelementptr %pool.ctx, ptr %ctx, i32 0, i32 2
  store i64 %req, ptr %req_p, align 8
  %mem = call ptr @malloc(i64 %req)
  store i64 %req, ptr %out_bytes, align 8
  ret ptr %mem
}}

define internal void @custom_release(ptr %ctx, ptr %base, i64 %bytes) {{
entry:
  %rc_p = getelementptr %pool.ctx, ptr %ctx, i32 0, i32 1
  %rc = load i64, ptr %rc_p, align 8
  %rc1 = add i64 %rc, 1
  store i64 %rc1, ptr %rc_p, align 8
  call void @free(ptr %base)
  ret void
}}

define internal ptr @oom_acquire(ptr %ctx, i64 %req, ptr %out_bytes) {{
entry:
  store i64 0, ptr %out_bytes, align 8
  ret ptr null
}}

define internal {{ {{}}, ptr }} @simple_body(ptr %env, ptr %out_b, ptr %task) {{
entry:
  store i64 123, ptr %out_b, align 8
  ret {{ {{}}, ptr }} {{ {{}} poison, ptr null }}
}}

define i32 @main() {{
entry:
  ; Part 1: custom pool vtable dispatches acquire + release with requested bounded size (65536).
  %ctx = alloca %pool.ctx, align 8
  store %pool.ctx zeroinitializer, ptr %ctx, align 8
  %vtable = alloca %flurry.stack_pool, align 8
  %f0 = getelementptr %flurry.stack_pool, ptr %vtable, i32 0, i32 0
  store ptr @custom_acquire, ptr %f0, align 8
  %f1 = getelementptr %flurry.stack_pool, ptr %vtable, i32 0, i32 1
  store ptr @custom_release, ptr %f1, align 8
  %f2 = getelementptr %flurry.stack_pool, ptr %vtable, i32 0, i32 2
  store ptr %ctx, ptr %f2, align 8

  %task = alloca %flurry.task
  call void @flurry_task_init(ptr %task, ptr %vtable)
  %out = alloca i64, align 8
  store i64 0, ptr %out, align 8
  %ctrl1 = call ptr @flurry_cap_run_bounded_with_handlers(ptr @simple_body, ptr null, ptr %out, i64 8, ptr null, i64 0, ptr %task)
  %ok_c1 = icmp eq ptr %ctrl1, null
  %val1 = load i64, ptr %out, align 8
  %ok_v1 = icmp eq i64 %val1, 123
  %ac_p = getelementptr %pool.ctx, ptr %ctx, i32 0, i32 0
  %ac = load i64, ptr %ac_p, align 8
  %rc_p = getelementptr %pool.ctx, ptr %ctx, i32 0, i32 1
  %rc = load i64, ptr %rc_p, align 8
  %req_p = getelementptr %pool.ctx, ptr %ctx, i32 0, i32 2
  %req = load i64, ptr %req_p, align 8
  %ok_ac = icmp eq i64 %ac, 1
  %ok_rc = icmp eq i64 %rc, 1
  %ok_req = icmp eq i64 %req, 65536

  ; Part 2: exhausted pool returns FAILURE control sentinel (inttoptr 1) instead of trapping.
  %oom_vt = alloca %flurry.stack_pool, align 8
  %o0 = getelementptr %flurry.stack_pool, ptr %oom_vt, i32 0, i32 0
  store ptr @oom_acquire, ptr %o0, align 8
  %o1 = getelementptr %flurry.stack_pool, ptr %oom_vt, i32 0, i32 1
  store ptr @custom_release, ptr %o1, align 8
  %o2 = getelementptr %flurry.stack_pool, ptr %oom_vt, i32 0, i32 2
  store ptr null, ptr %o2, align 8
  %oom_task = alloca %flurry.task
  call void @flurry_task_init(ptr %oom_task, ptr %oom_vt)
  %ctrl2 = call ptr @flurry_cap_run(ptr @simple_body, ptr null, ptr %out, i64 8, ptr %oom_task)
  %ok_oom = icmp eq ptr %ctrl2, inttoptr (i32 1 to ptr)

  %a0 = and i1 %ok_c1, %ok_v1
  %a1 = and i1 %ok_ac, %ok_rc
  %a2 = and i1 %ok_req, %ok_oom
  %a3 = and i1 %a0, %a1
  %ok = and i1 %a3, %a2
  %bad = xor i1 %ok, true
  %code = zext i1 %bad to i32
  ret i32 %code
}}
"#
        );

        let tools = crate::host::Toolchain::default();
        for opt in [
            crate::host::OptimizationLevel::O0,
            crate::host::OptimizationLevel::O3,
        ] {
            let tc = crate::host::Toolchain {
                optimization: opt,
                ..tools.clone()
            };
            let out = tc.execute_test_ir(&ir).unwrap();
            assert!(
                out.status.success(),
                "custom pool vtable dispatch and OOM FAILURE sentinel must succeed ({opt:?})"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn guard_page_traps_stack_underflow_with_sigsegv() {
        let asm = target_context_switch_ir(Some("x86_64-pc-linux-gnu")).unwrap();
        let task_ll = include_str!("task_context.ll");
        let cont_ll = include_str!("continuations.ll");

        let ir = format!(
            r#"declare void @llvm.trap()
declare ptr @malloc(i64)
declare void @free(ptr)
declare ptr @mmap(ptr, i64, i32, i32, i32, i64)
declare i32 @mprotect(ptr, i64, i32)
declare i32 @munmap(ptr, i64)
declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)
{task_ll}
{asm}
{cont_ll}

define i32 @main() {{
entry:
  %out_bytes = alloca i64, align 8
  %base = call ptr @flurry_stack_acquire(ptr null, i64 65536, ptr %out_bytes)
  %ok = icmp ne ptr %base, null
  br i1 %ok, label %touch_guard, label %fail
fail:
  ret i32 0
touch_guard:
  ; Touching 8 bytes below %base lands in the mprotect(PROT_NONE) guard page and must SIGSEGV.
  %guard_ptr = getelementptr i8, ptr %base, i64 -8
  store volatile i8 42, ptr %guard_ptr, align 1
  ret i32 0
}}
"#
        );

        let tc = crate::host::Toolchain::default();
        let out = tc.execute_test_ir(&ir).unwrap();
        assert!(
            !out.status.success(),
            "touching guard page below stack base must fault via mprotect(PROT_NONE)"
        );
    }
}
