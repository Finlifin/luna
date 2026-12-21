//! End-to-end diagnostic quality tests for the pure-FCU pipeline (`ariadne` source rendering,
//! human-readable Flurry `TypePrinter`, multi-error recovery, and PTC/call-argument provenance).

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use luna::fcu_driver::check_path_fcu;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> TempDir {
    TempDir::new(label)
}

fn assert_no_internal_debug_leaks(rendered: &str) {
    for forbidden in [
        "TermId(",
        "DeclId(",
        "Primitive(",
        "Rigid {",
        "[FnBody#",
        "luna: error: Error:",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "diagnostic leaked internal representation `{forbidden}`:\n{rendered}"
        );
    }
}

#[test]
fn inline_if_branch_type_assumption_reports_both_errors_with_ariadne_and_ptc_notes() {
    let dir = fresh_temp_dir("branch_type");
    let src_path = dir.join("branch_diag.fl");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"fn accept_u32(x: u32) -> u32 {
    x + 1u32
}

fn broken_branch_type_assumption(value: T) -> u32 where T {
    inline if T == u32 {
        let _ = accept_u32(value);
    } else {
        return accept_u32(value);
    }

    accept_u32(value)
}
"#;
    fs::write(&src_path, source).unwrap();

    // 1. Direct FCU driver check: must report BOTH independent errors with rich ariadne output.
    let report = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        report.error_count,
        2,
        "expected both else-branch and post-merge errors in one pass, got:\n{}",
        report.diagnostics.join("\n")
    );
    let combined = report.diagnostics.join("\n");
    assert_no_internal_debug_leaks(&combined);

    // Exact source locations (line 9 col 27 for else branch, line 12 col 16 for post-merge).
    assert!(combined.contains(":9:27"), "{combined}");
    assert!(combined.contains(":12:16"), "{combined}");
    assert!(
        combined.contains("type mismatch: expected `u32`, found `T`"),
        "{combined}"
    );
    assert!(
        combined.contains("parameter `x` of `accept_u32` expects `u32`"),
        "{combined}"
    );
    assert!(
        combined.contains("type parameter `T` is declared here"),
        "{combined}"
    );
    assert!(
        combined.contains("in this `else` branch, `T != u32` is known from this condition"),
        "{combined}"
    );
    assert!(
        combined.contains(
            "type refinement `T == u32` only holds inside the `then` branch and is no longer in scope here"
        ),
        "{combined}"
    );

    // 2. Real CLI `luna check`: must print crisp ariadne diagnostics directly to stderr with no double prefix.
    let cli_out = Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("check")
        .arg(&src_path)
        .arg("--sysroot")
        .arg(&sysroot)
        .arg("--cache-dir")
        .arg(&cache_dir)
        .output()
        .unwrap();
    assert!(!cli_out.status.success());
    let stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert_no_internal_debug_leaks(&stderr);
    assert!(stderr.contains("[E2202]"), "{stderr}");
    assert!(stderr.contains(":9:27"), "{stderr}");
    assert!(stderr.contains(":12:16"), "{stderr}");
    assert!(stderr.contains("`T != u32`"), "{stderr}");
    assert!(
        stderr.contains("only holds inside the `then` branch"),
        "{stderr}"
    );
}

#[test]
fn multi_statement_block_recovers_and_reports_all_type_mismatches_with_readable_types() {
    let dir = fresh_temp_dir("multi_stmt");
    let src_path = dir.join("multi_stmt.fl");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"struct Foo { a: u32 }
struct Bar { b: u64 }

fn takes_foo(f: Foo) -> u32 { f.a }
fn takes_str(s: str) -> u32 { 0u32 }

fn multi_err(b: Bar, n: u64) -> u32 {
    let _ = takes_foo(b);
    takes_str(n)
}
"#;
    fs::write(&src_path, source).unwrap();

    let report = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        report.error_count,
        2,
        "expected both statement errors in one pass, got:\n{}",
        report.diagnostics.join("\n")
    );
    let combined = report.diagnostics.join("\n");
    assert_no_internal_debug_leaks(&combined);
    assert!(
        combined.contains("type mismatch: expected `Foo`, found `Bar`"),
        "{combined}"
    );
    assert!(
        combined.contains("type mismatch: expected `str`, found `u64`"),
        "{combined}"
    );
    assert!(
        combined.contains("parameter `f` of `takes_foo` expects `Foo`"),
        "{combined}"
    );
    assert!(
        combined.contains("parameter `s` of `takes_str` expects `str`"),
        "{combined}"
    );
}

#[test]
fn warm_flimg_cache_runs_upstream_comptime_calls_cleanly() {
    let dir = fresh_temp_dir("warm_flimg_comptime");
    let src_path = dir.join("warm_println.fl");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"use std.prelude.*;

fn main() {
    println("hello {}", 42u32)! { _ => builtin.control.runtime_abort() };
}
"#;
    fs::write(&src_path, source).unwrap();

    // 1. Cold check populates `<cache_dir>/flimg/` with upstream sysroot `.flimg`s.
    let cold = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        cold.error_count,
        0,
        "cold check failed:\n{}",
        cold.diagnostics.join("\n")
    );

    // 2. Warm check mounts cached `std.flimg` and still resolves `std.fmt_impl.arguments.Parse`
    //    via demand-paged `FHF1` HIR bodies (never failing with E2502 unresolved-decl).
    let warm = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        warm.error_count,
        0,
        "warm check failed:\n{}",
        warm.diagnostics.join("\n")
    );
    assert!(
        warm.mounted_flimg_packages.iter().any(|p| p == "std"),
        "expected warm check to mount cached std.flimg, got {:?}",
        warm.mounted_flimg_packages
    );
}

#[test]
fn rejects_inline_control_flow_in_comptime_and_inline_post_match() {
    let dir = fresh_temp_dir("comptime_inline_reject");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    // 1. `inline if`, `inline when`, `inline for` inside `pure comptime fn` and `comptime { ... }`
    let ct_src = dir.join("ct_inline.fl");
    fs::write(
        &ct_src,
        r#"pure comptime fn bad_if(flag: bool) -> u32 {
    inline if flag { 1u32 } else { 2u32 }
}

pure comptime fn bad_when(flag: bool) -> u32 {
    inline when {
        flag => 1u32,
        else => 2u32,
    }
}

pure comptime fn bad_for() -> u32 {
    var acc = 0u32;
    inline for _ in 0..3 {
        acc += 1u32;
    }
    acc
}

fn bad_ct_block() -> u32 {
    comptime {
        inline if true { 1u32 } else { 2u32 }
    }
}
"#,
    )
    .unwrap();
    let rep = check_path_fcu(&ct_src, &sysroot, &cache_dir, 2).unwrap();
    assert!(
        rep.error_count >= 4,
        "expected 4 E2231 errors for inline control flow in comptime, got {}:\n{}",
        rep.error_count,
        rep.diagnostics.join("\n")
    );
    let combined = rep.diagnostics.join("\n");
    assert!(combined.contains("[E2231]"), "{combined}");
    assert!(
        combined.contains("not allowed in `comptime` context"),
        "{combined}"
    );

    // 2. Non-standard `inline expr match { ... }` must be rejected with hint to use `inline if expr is do`.
    let pm_src = dir.join("inline_post_match.fl");
    fs::write(
        &pm_src,
        r#"fn bad_match(v: T) -> u32 where T: Type {
    inline T match {
        'u32 => v,
        _ => 0u32,
    }
}
"#,
    )
    .unwrap();
    let pm_res = check_path_fcu(&pm_src, &sysroot, &cache_dir, 2);
    match pm_res {
        Err(msg) => assert!(
            msg.contains("inline if expr is do"),
            "expected inline-if-is-do hint, got: {msg}"
        ),
        Ok(r) => {
            assert!(
                r.error_count > 0,
                "expected `inline T match` to be rejected"
            );
            let txt = r.diagnostics.join("\n");
            assert!(txt.contains("inline if expr is do"), "{txt}");
        }
    }
}

#[test]
fn generic_type_bind_patterns_in_inline_if_is_do_work_natively() {
    let dir = fresh_temp_dir("generic_type_pat_e2e");
    let src_path = dir.join("generic_type_pat.fl");
    let bin_path = dir.join("generic_type_pat_bin");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"use std.mem.{ArenaAllocator, DefaultAllocator, FixedBufferAllocator};

struct Wrap where T: Type {
    val: T,
}

fn classify_alloc() -> u32 where A: Type {
    inline if A is do {
        'DefaultAllocator => 10u32,
        'ArenaAllocator<> => 20u32,
        'FixedBufferAllocator => 30u32,
        'Wrap<U> => Type.size_of(U).as(u32),
        _ => 99u32,
    }
}

pub fn main() -> i32 {
    let a = classify_alloc<DefaultAllocator>();
    let b = classify_alloc<ArenaAllocator<>>();
    let c = classify_alloc<FixedBufferAllocator>();
    let d = classify_alloc<Wrap<u64>>();
    let e = classify_alloc<u32>();
    if a == 10u32 and b == 20u32 and c == 30u32 and d == 8u32 and e == 99u32 {
        0i32
    } else {
        1i32
    }
}
"#;
    fs::write(&src_path, source).unwrap();

    let opts = luna::fcu_driver::FcuBuildOptions {
        jobs: 2,
        ..Default::default()
    };
    luna::fcu_driver::build_path_fcu(&src_path, &sysroot, &cache_dir, &bin_path, opts)
        .expect("build generic_type_pat.fl succeeded");
    let out = Command::new(&bin_path).output().unwrap();
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn forwarded_comptime_type_param_equality_and_size_of_work_natively() {
    let dir = fresh_temp_dir("comptime_type_param_fwd");
    let src_path = dir.join("comptime_type_param_fwd.fl");
    let bin_path = dir.join("comptime_type_param_fwd_bin");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"use std.mem.{ArenaAllocator, DefaultAllocator, FixedBufferAllocator};

fn is_arena_direct(comptime T: Type) -> bool {
    T == ArenaAllocator<>
}

fn classify_via_param(comptime T: Type) -> u32 {
    inline when {
        T == DefaultAllocator => 1u32,
        T == ArenaAllocator<> => 2u32,
        else => 3u32,
    }
}

fn size_via_param(comptime T: Type) -> usize {
    Type.size_of(T)
}

fn forward_is_arena() -> bool where A: Type {
    is_arena_direct(A)
}

fn forward_classify() -> u32 where A: Type {
    classify_via_param(A)
}

fn forward_size() -> usize where A: Type {
    size_via_param(A)
}

pub fn main() -> i32 {
    var code: i32 = 0i32;
    if not forward_is_arena<ArenaAllocator<>>() { code += 1i32; }
    if forward_is_arena<DefaultAllocator>() { code += 2i32; }
    if forward_classify<DefaultAllocator>() != 1u32 { code += 4i32; }
    if forward_classify<ArenaAllocator<>>() != 2u32 { code += 8i32; }
    if forward_classify<FixedBufferAllocator>() != 3u32 { code += 16i32; }
    if forward_size<u64>() != 8usize { code += 32i32; }
    if forward_size<u32>() != 4usize { code += 64i32; }
    code
}
"#;
    fs::write(&src_path, source).unwrap();

    let opts = luna::fcu_driver::FcuBuildOptions {
        jobs: 2,
        ..Default::default()
    };
    luna::fcu_driver::build_path_fcu(&src_path, &sysroot, &cache_dir, &bin_path, opts)
        .expect("build comptime_type_param_fwd.fl succeeded");
    let out = Command::new(&bin_path).output().unwrap();
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn noreturn_let_else_with_view_borrows_and_error_qualified_view_return_verify_cleanly() {
    let dir = fresh_temp_dir("verify_noreturn_and_err_view");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    // 1. Positive: `let ... else { fail() }` after view borrow (Issue 0005 #4) AND
    //    `&view !Err T` error propagation via `!` and explicit `match` (Issue 0005 #12).
    let ok_src = dir.join("ok_verify.fl");
    fs::write(
        &ok_src,
        r#"use std.prelude.*;

enum MyErr {
    Boom,
}

fn fail() -> NoReturn {
    builtin.control.runtime_abort()
}

struct Buf {
    val: u8,
}

impl Buf {
    pub fn view_opt(*self) -> &self ?*u8 {
        self.val
    }

    pub fn ensure_spare(*self, ok: bool) -> &self !MyErr ?*u8 {
        if not ok {
            return error MyErr.Boom;
        }
        self.val
    }
}

fn check_noreturn_let_else(b: *Buf) -> u8 {
    let p? = b.view_opt() else { fail() }
    p.*
}

pub fn propagate_with_bang(b: *Buf) -> !MyErr void {
    let p? = b.ensure_spare(true)! else { return; }
    let _ = p.*;
}

pub fn propagate_with_match(b: *Buf) -> !MyErr void {
    b.ensure_spare(false) match {
        opt! => {
            opt match {
                p? => {
                    let _ = p.*;
                },
                null => {},
            }
        },
        error err => return error err,
    }
}

pub fn main() -> i32 {
    var b = Buf { val: 7u8 };
    let v = check_noreturn_let_else(b.ref);
    propagate_with_bang(b.ref) match {
        _! => {},
        error _ => return 2i32,
    }
    propagate_with_match(b.ref) match {
        _! => return 3i32,
        error _ => {},
    }
    if v == 7u8 { 0i32 } else { 1i32 }
}
"#,
    )
    .unwrap();
    let bin_path = dir.join("ok_verify_bin");
    let opts = luna::fcu_driver::FcuBuildOptions {
        jobs: 2,
        ..Default::default()
    };
    luna::fcu_driver::build_path_fcu(&ok_src, &sysroot, &cache_dir, &bin_path, opts)
        .expect("ok_verify.fl built cleanly");
    let out = Command::new(&bin_path).output().unwrap();
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}",
        out.status
    );

    // 2. Negative: returning the SUCCESS (`Ok`) payload of `&self !MyErr ?*u8` without declaring
    //    `&b` in the caller's return type MUST STILL be rejected with `[E7304]`.
    let bad_src = dir.join("bad_ok_escape.fl");
    fs::write(
        &bad_src,
        r#"enum MyErr {
    Boom,
}

struct Buf {
    val: u8,
}

impl Buf {
    pub fn ensure_spare(*self) -> &self !MyErr ?*u8 {
        self.val
    }
}

pub fn leaks_ok_view(b: *Buf) -> !MyErr ?*u8 {
    let p = b.ensure_spare()!;
    p
}
"#,
    )
    .unwrap();
    let bad_rep = check_path_fcu(&bad_src, &sysroot, &cache_dir, 2).unwrap();
    assert!(
        bad_rep.error_count > 0,
        "expected E7304 when Ok payload view escapes undeclared"
    );
    let bad_txt = bad_rep.diagnostics.join("\n");
    assert!(bad_txt.contains("[E7304]"), "{bad_txt}");
}

#[test]
fn writing_pointer_and_optional_pointer_struct_fields_works_natively() {
    let dir = fresh_temp_dir("ptr_field_write_e2e");
    let src_path = dir.join("ptr_field_write.fl");
    let bin_path = dir.join("ptr_field_write_bin");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"use builtin.fmt.ByteWriter;
use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout, RawBlock};
use std.prelude.*;

struct Cursor {
    cur: *u8,
    end: *u8,
    base: *u8,
}

struct GenericCursor where T: Type {
    cur: *T,
    end: *T,
    base: *T,
}

impl GenericCursor<T> where T: Type {
    pub fn set_cur(*self, p: *T)
    where outcomes write(self) and connect(p, self)
    {
        self.cur.* = p;
    }

    pub unsafe fn set_end_via_write_ptr(*self, p: *T) {
        self.end.write_ptr(p);
    }

    pub unsafe fn advance_bytes(*self, n: usize) {
        self.cur.* = self.cur.*.padding_add(n);
    }

    pub unsafe fn read_cur(*self) -> &self *T {
        self.cur.read_ptr()
    }
}

fn grow_cursor_generic(sink: *Cursor, len: usize, cap: usize) -> bool
where
    A: Type,
    requires A :- Allocator,
    quote .alloc: lift *A = DefaultAllocator.default,
{
    let layout? = Layout.array(u8, cap.as(u64)) else { return false; }
    let block = alloc.as(Allocator).allocate(layout) match {
        b! => b,
        error _ => {
            return false;
        },
    };
    let new_base = unsafe { block.ptr() };
    sink.base.* = new_base;
    sink.cur.* = unsafe { new_base.padding_add(len) };
    sink.end.* = unsafe { new_base.padding_add(cap) };
    true
}

impl Cursor {
    pub fn for_vec(vec: *Vec<u8, .A = A, .allocator = alloc>) -> &vec Self
    where
        A: Type,
        requires A :- Allocator,
        quote alloc: lift *A,
    {
        let len = vec.len();
        let cap = vec.capacity();
        let base = unsafe { vec.as_ptr() };
        Cursor {
            cur: unsafe { base.padding_add(len) },
            end: unsafe { base.padding_add(cap) },
            base: base,
        }
    }

    pub fn set_cur(*self, p: *u8)
    where outcomes write(self) and connect(p, self)
    {
        self.cur.* = p;
    }

    pub unsafe fn set_end_via_write_ptr(*self, p: *u8) {
        self.end.write_ptr(p);
    }

    pub unsafe fn advance(*self, n: usize) {
        self.cur.* = self.cur.*.padding_add(n);
    }

    pub unsafe fn written(*self) -> usize {
        self.cur.*.byte_diff(self.base.*)
    }

    pub unsafe fn read_cur_via_read_ptr(*self) -> &self *u8 {
        self.cur.read_ptr()
    }

    pub unsafe fn try_ensure(*self, additional: usize) -> &self.cur ?*u8 {
        let cur = self.cur.*;
        return cur while self.end.*.byte_diff(cur) >= additional;
        null
    }

    pub unsafe fn write_two_and_bump(*self, a: u8, b: u8) -> bool {
        let dst? = self.try_ensure(2) else { return false; }
        dst.* = a;
        dst.padding_add(1).* = b;
        self.cur.* = dst.padding_add(2);
        true
    }

    pub fn cur_byte(*self) -> u8 {
        self.cur.*.*
    }

    pub fn end_byte(*self) -> u8 {
        self.end.*.*
    }
}

impl ByteWriter for Cursor {
    assoc Err: Type = AllocErr;

    fn write_byte(*self, byte: u8) -> !AllocErr void {
        unsafe {
            let dst? = self.try_ensure(1) else { return error AllocErr.OutOfMemory; }
            dst.* = byte;
            self.advance(1);
        }
    }

    ^attrs.experimental
    unsafe fn reserve_spare(*self, min_bytes: usize) -> !AllocErr bool {
        let _? = self.try_ensure(min_bytes) else { return error AllocErr.OutOfMemory; }
        true
    }

    ^attrs.experimental
    unsafe fn spare_ptr(*self) -> &Self.as(ByteWriter).spare_view(self) ?*u8 {
        self.cur.*
    }

    ^attrs.experimental
    unsafe fn advance_spare(*self, written: usize) -> void {
        self.advance(written);
    }
}

fn sink_set_cur(out: *W, new_cur: ?*u8) where W :- ByteWriter {
    inline if W == Cursor {
        let p? = new_cur else { return; }
        out.set_cur(p);
    }
}

struct OuterCursor {
    inner: Cursor,
}

impl OuterCursor {
    pub fn set_inner_cur(*self, p: *u8)
    where outcomes write(self) and connect(p, self)
    {
        self.inner.cur.* = p;
    }
}

struct OptCursor {
    cur: ?*u8,
}

impl OptCursor {
    pub fn set_cur(*self, p: ?*u8)
    where outcomes write(self) and connect(p'cell, self)
    {
        self.cur.* = p;
    }

    pub unsafe fn set_cur_write_ptr(*self, p: ?*u8) {
        self.cur.write_ptr(p);
    }

    pub fn clear(*self) {
        self.cur.* = null;
    }

    pub unsafe fn read_cur(*self) -> &self ?*u8 {
        self.cur.read_ptr()
    }
}

fn write_opt_ptr(out: *?*u8, p: *u8) {
    out.* = p;
}

unsafe fn write_opt_ptr_via_write_ptr(out: *?*u8, p: ?*u8) {
    out.write_ptr(p);
}

fn set_generic_cur_free(out: *GenericCursor<T>, p: *T) where T: Type {
    out.cur.* = p;
}

pub fn main() -> i32 {
    var buf: Array<u8, 8> = [11u8, 22u8, 33u8, 44u8, 55u8, 66u8, 77u8, 88u8];
    let base_from_arr = unsafe { buf.as_ptr() };
    let base = unsafe { buf.ref.as(*u8) };
    let lit_ptr = unsafe { "abcd".ptr() };
    let end = unsafe { base.padding_add(8) };
    var cur = Cursor { cur: base, end: end, base: base };
    unsafe {
        cur.set_cur(base_from_arr.padding_add(1));
        cur.ref.set_end_via_write_ptr(base.padding_add(6));
        cur.ref.advance(1);
    }
    let pad_u16 = unsafe { cur.cur.read_padding(0, u16, .aligned = false) };
    let _ = pad_u16;
    unsafe {
        cur.ref.cur.*.write_padding<u16>(0, 0x6463u16, .aligned = false);
        let _casted = cur.ref.cur.*.cast_ptr(u32, .align = 1);
        let _as_u32 = cur.ref.cur.*.as(*u32);
    }
    var outer = OuterCursor { inner: Cursor { cur: base, end: end, base: base } };
    outer.ref.set_inner_cur(lit_ptr);
    let outer_ok = outer.inner.cur.* == 97u8;
    let p_via_read = unsafe { cur.ref.read_cur_via_read_ptr() };
    let ok_write = unsafe { cur.ref.write_two_and_bump(99u8, 100u8) };
    let written = unsafe { cur.ref.written() };
    sink_set_cur<Cursor>(cur.ref, unsafe { base.padding_add(4) });

    var gcur = GenericCursor<u8> { cur: base, end: end, base: base };
    unsafe {
        gcur.ref.set_cur(base.padding_add(2));
        gcur.ref.set_end_via_write_ptr(base.padding_add(7));
        gcur.ref.advance_bytes(1);
    }
    let gp = unsafe { gcur.ref.read_cur() };

    var heap_cur = Cursor { cur: base, end: end, base: base };
    let grew = grow_cursor_generic<DefaultAllocator>(heap_cur.ref, 0, 64);

    var ok_bw = false;
    cur.ref.write_byte(101u8) match {
        _! => {
            ok_bw = true;
        },
        error _ => {},
    };
    let sp_ok = unsafe {
        cur.ref.spare_ptr() match {
            p? => p.* == 66u8,
            null => false,
        }
    };

    var direct = Cursor { cur: base, end: end, base: base };
    direct.cur = unsafe { base.padding_add(3) };
    unsafe {
        builtin.mem.write_ptr<*u8>(direct.end.ref, base.padding_add(5));
        direct.base.ref.write_ptr(base.padding_add(1), .aligned = false);
    }
    let direct_unaligned_read = unsafe { direct.base.ref.read_ptr(.aligned = false) };
    let direct_ok = direct.cur.* == 100u8 and direct.end.* == 66u8 and direct.base.* == 22u8 and direct_unaligned_read.* == 22u8;

    var v = Vec<u8>.new();
    v.ref.push(7u8)! { _ => builtin.control.runtime_abort() };
    v.ref.push(8u8)! { _ => builtin.control.runtime_abort() };
    let vp_autoref = unsafe { v.as_ptr() };
    var vcur = Cursor.for_vec<DefaultAllocator, DefaultAllocator.default>(v.ref);
    unsafe {
        vcur.ref.set_cur(vp_autoref);
        vcur.ref.advance(1);
    }
    let v_ok = vcur.ref.cur_byte() == 8u8;

    var local_p: *u8 = base;
    local_p.ref.* = unsafe { base.padding_add(1) };
    unsafe { local_p.ref.write_ptr(base.padding_add(2)); }
    let pp: **u8 = cur.ref.cur;
    pp.* = unsafe { base.padding_add(4) };
    let local_pp_ok = local_p.* == 99u8 and cur.ref.cur_byte() == 101u8;

    var opt_cur_box = Cursor { cur: base, end: end, base: base };
    let maybe_cur: ?*Cursor = opt_cur_box.ref;
    let opt_cur_ok = maybe_cur match {
        c? => {
            c.cur.* = unsafe { base.padding_add(3) };
            c.cur.*.* == 100u8
        },
        null => false,
    };

    var opt_p: ?*u8 = null;
    write_opt_ptr(opt_p.ref, p_via_read);
    let ok_opt1 = opt_p match {
        p? => p.* == 99u8,
        null => false,
    };
    unsafe { write_opt_ptr_via_write_ptr(opt_p.ref, base); }
    let ok_opt2 = opt_p match {
        p? => p.* == 11u8,
        null => false,
    };
    var oc = OptCursor { cur: null };
    oc.ref.set_cur(base);
    let oc_ok1 = oc.cur match {
        p? => p.* == 11u8,
        null => false,
    };
    unsafe { oc.ref.set_cur_write_ptr(base.padding_add(1)); }
    let oc_ok2 = unsafe {
        oc.ref.read_cur() match {
            p? => p.* == 22u8,
            null => false,
        }
    };
    oc.ref.clear();
    let oc_ok3 = oc.cur match {
        _? => false,
        null => true,
    };
    set_generic_cur_free<u8>(gcur.ref, unsafe { base.padding_add(1) });
    let gf_ok = gcur.cur.* == 22u8;
    let ok_opt = ok_opt1 and ok_opt2 and oc_ok1 and oc_ok2 and oc_ok3 and gf_ok;
    if ok_write and ok_bw and sp_ok and direct_ok and v_ok and local_pp_ok and opt_cur_ok and outer_ok and grew and written == 4 and cur.ref.cur_byte() == 101u8 and cur.ref.end_byte() == 77u8 and gp.* == 100u8 and ok_opt {
        0i32
    } else {
        1i32
    }
}
"#;
    fs::write(&src_path, source).unwrap();

    for (label, opt_level) in [
        ("o0", fcu_iir::OptimizationLevel::O0),
        ("o3", fcu_iir::OptimizationLevel::O3),
    ] {
        let bin_opt = dir.join(format!("ptr_field_write_bin_{label}"));
        let opts = luna::fcu_driver::FcuBuildOptions {
            jobs: 2,
            opt_level,
            ..Default::default()
        };
        luna::fcu_driver::build_path_fcu(&src_path, &sysroot, &cache_dir, &bin_opt, opts)
            .unwrap_or_else(|e| panic!("ptr_field_write.fl built cleanly at -{label}: {e}"));
        let out = Command::new(&bin_opt).output().unwrap();
        assert!(
            out.status.success(),
            "expected exit 0 at -{label}, got {:?}, stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = bin_path;
}

#[test]
fn adversarial_runtime_and_comptime_regressions_execute_cleanly() {
    let root = repo_root();
    let sysroot = root.join("library");
    let dir = fresh_temp_dir("adv_runtime_comptime");
    let cache_dir = dir.join("cache");
    let src_path = dir.join("adv_runtime_comptime.fl");

    let source = r#"use std.mem;
use std.string.String;

enum Node {
    leaf(u64),
    link(*u64),
}

enum FirstErr {
    Boom,
}

enum SecondErr {
    Fail,
}

fn may_fail(flag: u64) -> ![FirstErr, SecondErr] u64 {
    if flag == 1 {
        return error FirstErr.Boom;
    }
    if flag == 2 {
        return error SecondErr.Fail;
    }
    42
}

struct Sample {
    a: u64,
    b: u32,
    c: u8,
}

comptime fn build_list_sum(n: u64) -> u64 {
    var xs: meta.List<u64> = meta.List<u64>.empty();
    var i: u64 = 0;
    while i < n {
        xs.append(i);
        i += 1;
    }
    var sum: u64 = 0;
    for v in xs.iter() {
        sum += v;
    }
    sum
}

fn count_fields(comptime T: Type) -> u64 {
    var n: u64 = 0;
    inline for fty in meta.reflection.struct_field_types(T) {
        let _ = fty;
        n += 1;
    }
    n
}

fn main() -> i32 {
    -- Stage 1a: -O3 tagged enum with pointer payload
    var x: u64 = 1234;
    let node = Node.link(x.ref);
    let enum_val: u64 = node match {
        .leaf(v) => v,
        .link(p) => p.*,
    };

    -- Stage 1b: String + ArenaAllocator
    var arena = mem.ArenaAllocator.new();
    var s = String<.A = mem.ArenaAllocator, .allocator = arena.ref>.new();
    let _ = s.ref.push_str("hello");
    let _ = s.ref.push_str("_flurry");
    let str_ok = s.ref.len() == 12;

    -- Stage 1c: multi-error row dispatch
    let e1: u64 = may_fail(1)! {
        FirstErr.Boom => 10,
        SecondErr.Fail => 20,
    };
    let e2: u64 = may_fail(2)! {
        FirstErr.Boom => 10,
        SecondErr.Fail => 20,
    };
    let e0: u64 = may_fail(0)! {
        FirstErr.Boom => 10,
        SecondErr.Fail => 20,
    };

    -- Stage 2: nested optional coercion
    let o1: ??u64 = null;
    let o2: ??u64 = 7u64;
    let inner_none: ?u64 = null;
    let o3: ??u64 = inner_none;
    let opt_ok = (o1 match { null => 1u64, _? => 0u64 }) == 1u64
        and (o2 match { inner? => inner match { v? => v, null => 0u64 }, null => 0u64 }) == 7u64
        and (o3 match { inner? => inner match { _? => 0u64, null => 2u64 }, null => 0u64 }) == 2u64;

    -- Stage 5: comptime List.iter() and inline-for over struct_field_types
    let csum = comptime { build_list_sum(50) };
    let nfields = count_fields(Sample);

    if enum_val == 1234 and str_ok and e1 == 10 and e2 == 20 and e0 == 42 and opt_ok and csum == 1225 and nfields == 3 {
        0i32
    } else {
        1i32
    }
}
"#;
    fs::write(&src_path, source).unwrap();

    for (label, opt_level) in [
        ("o0", fcu_iir::OptimizationLevel::O0),
        ("o3", fcu_iir::OptimizationLevel::O3),
    ] {
        let bin = dir.join(format!("adv_rt_{label}"));
        let opts = luna::fcu_driver::FcuBuildOptions {
            jobs: 2,
            opt_level,
            ..Default::default()
        };
        luna::fcu_driver::build_path_fcu(&src_path, &sysroot, &cache_dir, &bin, opts)
            .unwrap_or_else(|e| panic!("adv_runtime_comptime failed at -{label}: {e}"));
        let out = Command::new(&bin).output().unwrap();
        assert!(
            out.status.success(),
            "expected exit 0 at -{label}, got {:?}, stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn adversarial_soundness_rejects_invalid_programs_cleanly() {
    let root = repo_root();
    let sysroot = root.join("library");
    let dir = fresh_temp_dir("adv_soundness_reject");
    let cache_dir = dir.join("cache");

    // Warm the sysroot .flimg cache once, then check every negative probe against the warm cache.
    let warm_src = dir.join("warm.fl");
    fs::write(&warm_src, "fn main() -> u64 { 0 }\n").unwrap();
    let warm = luna::fcu_driver::check_path_fcu(&warm_src, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        warm.error_count, 0,
        "warm baseline failed: {:?}",
        warm.diagnostics
    );

    let probes: &[(&str, &str)] = &[
        (
            "immut_let_assign",
            "fn f() -> u64 {\n    let x: u64 = 1;\n    x = 2;\n    x\n}\n",
        ),
        (
            "unsafe_fn_outside_unsafe",
            "unsafe fn danger() -> u64 { 1 }\nfn f() -> u64 { danger() }\n",
        ),
        (
            "ptr_as_outside_unsafe",
            "fn f(p: *u8) -> u64 { p.as(u64) }\n",
        ),
        (
            "missing_field",
            "struct S { a: u64 }\nfn f(s: S) -> u64 { s.nope }\n",
        ),
        (
            "non_callable_value",
            "fn f() -> u64 {\n    let x: u64 = 1;\n    x(2)\n}\n",
        ),
        (
            "wrong_arity",
            "fn g(a: u64, b: u64) -> u64 { a + b }\nfn f() -> u64 { g(1) }\n",
        ),
        (
            "wrong_arg_type",
            "fn g(a: u64) -> u64 { a }\nfn f() -> u64 { g(true) }\n",
        ),
        ("ptr_arith", "fn f(p: *u8) -> *u8 { p + 1 }\n"),
        ("dup_struct_field", "struct Bad { a: u64, a: u32 }\n"),
        ("dup_enum_variant", "enum Bad { x, x }\n"),
        (
            "struct_lit_unknown_field",
            "struct S { a: u64 }\nfn f() -> S { S { a: 1, bogus: 2 } }\n",
        ),
        (
            "struct_lit_missing_field",
            "struct S { a: u64, b: u64 }\nfn f() -> S { S { a: 1 } }\n",
        ),
        (
            "incomplete_trait_impl",
            "trait Foo { fn bar(self) -> u64; }\nstruct S {}\nimpl Foo for S {}\n",
        ),
        (
            "unsatisfied_trait_bound",
            "trait Marker {}\nfn need(x: T) -> u64 where T :- Marker { 1 }\nstruct Plain {}\nfn f() -> u64 { need<Plain>(Plain {}) }\n",
        ),
        (
            "error_row_narrowing",
            "enum E1 { A }\nenum E2 { B }\nfn two() -> ![E1, E2] u64 { error E2.B }\nfn one() -> ![E1] u64 { two() }\n",
        ),
        (
            "symbolic_disjunction_type_pat",
            "fn accept_u8(x: u8) -> u8 { x }\nfn bad(v: T) -> u8 where T {\n    inline if T is do {\n        'u8 or 'u16 => accept_u8(v),\n        _ => 0u8,\n    }\n}\n",
        ),
        (
            "capturing_closure_as_plain_fn",
            "fn apply(f: fn(u64) -> u64, x: u64) -> u64 { f(x) }\nfn bad(k: u64) -> u64 {\n    let c = |x: u64| x + k;\n    apply(c, 1)\n}\n",
        ),
        (
            "missing_comptime_list_new_no_raw_id_leak",
            "comptime fn bad() -> u64 {\n    let xs = meta.List<u64>.new();\n    0\n}\nfn main() -> u64 { comptime { bad() } }\n",
        ),
    ];

    for &(name, code) in probes {
        let probe_path = dir.join(format!("{name}.fl"));
        fs::write(&probe_path, code).unwrap();
        let report =
            luna::fcu_driver::check_path_fcu(&probe_path, &sysroot, &cache_dir, 2).unwrap();
        assert!(
            report.error_count > 0,
            "probe `{name}` was unsoundly accepted with 0 errors"
        );
        let joined = report.diagnostics.join("\n");
        assert!(
            !joined.contains("DeclId(") && !joined.contains("TermId("),
            "probe `{name}` leaked internal IDs in diagnostics:\n{joined}"
        );
    }
}

#[test]
fn corrupt_flimg_and_flres_auto_recover_cleanly() {
    use std::io::{Read, Seek, SeekFrom, Write};

    let root = repo_root();
    let sysroot = root.join("library");
    let dir = fresh_temp_dir("corrupt_flimg_recover");
    let cache_dir = dir.join("cache");
    let src_path = dir.join("main.fl");
    fs::write(&src_path, "fn main() -> u64 { 42 }\n").unwrap();

    // 1. Populate cold cache.
    let cold = luna::fcu_driver::check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(cold.error_count, 0);

    let flimg_dir = cache_dir.join("flimg");
    let mut flimgs: Vec<PathBuf> = fs::read_dir(&flimg_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("flimg"))
        .collect();
    flimgs.sort_by_key(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0));
    assert!(!flimgs.is_empty());

    // 2. Truncate smallest .flimg to 16 bytes (< 4 KiB header) -> must auto-evict & rebuild.
    fs::write(&flimgs[0], b"TRUNCATED_16BYTE").unwrap();
    let r1 = luna::fcu_driver::check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        r1.error_count, 0,
        "truncated flimg recovery failed: {:?}",
        r1.diagnostics
    );
    assert!(fs::metadata(&flimgs[0]).unwrap().len() >= 4096);

    // 3. Flip bytes in-place inside the largest .flimg (corrupts hard-linked object too!).
    let largest = flimgs.last().unwrap();
    let sz = fs::metadata(largest).unwrap().len();
    let offset = sz.saturating_sub(64).min(16384);
    {
        let mut f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(largest)
            .unwrap();
        f.seek(SeekFrom::Start(offset)).unwrap();
        let mut buf = [0u8; 8];
        f.read_exact(&mut buf).unwrap();
        for b in &mut buf {
            *b ^= 0x55;
        }
        f.seek(SeekFrom::Start(offset)).unwrap();
        f.write_all(&buf).unwrap();
        f.sync_all().unwrap();
    }
    let r2 = luna::fcu_driver::check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        r2.error_count, 0,
        "midfile bitflip recovery failed: {:?}",
        r2.diagnostics
    );
    // Subsequent warm check must also pass cleanly!
    let r3 = luna::fcu_driver::check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        r3.error_count, 0,
        "warm check after recovery failed: {:?}",
        r3.diagnostics
    );

    // 4. Corrupt .flres file -> must auto-evict & rebuild.
    for entry in fs::read_dir(&flimg_dir).unwrap().flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) == Some("flres") {
            fs::write(&p, b"BAD_FLRES_BYTES").unwrap();
        }
    }
    let r4 = luna::fcu_driver::check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        r4.error_count, 0,
        "corrupt flres recovery failed: {:?}",
        r4.diagnostics
    );
}

fn assert_no_verifier_internal_leaks(rendered: &str) {
    assert_no_internal_debug_leaks(rendered);
    for forbidden in [
        "(write (param",
        "(read (param",
        "(system (root-region",
        "(origin e",
        "killed at e",
        "gen 1 !=",
        "local %",
        "local storage %",
        "local buffer %",
        "param 0",
        "param 1",
        "param 2",
        "&param0",
        "&param1",
        "&param2",
        "separated(p0, p1)",
        "Note: note:",
        "Note 1: note:",
        "Note 2: note:",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "verifier diagnostic leaked internal token `{forbidden}`:\n{rendered}"
        );
    }
}

#[test]
fn memory_effects_and_reachability_diagnostics_have_human_names_spans_and_suggestions() {
    let dir = fresh_temp_dir("mem_reach_diags");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let run_case = |name: &str, source: &str| {
        let p = dir.join(format!("{name}.fl"));
        fs::write(&p, source).unwrap();
        let rep = check_path_fcu(&p, &sysroot, &cache_dir, 2).unwrap();
        let combined = rep.diagnostics.join("\n");
        assert_no_verifier_internal_leaks(&combined);
        (rep.error_count, combined)
    };

    // 1. E7301: write exceeding read-only outcomes + field-level outcomes (`write(self.right)` rejects `self.left`)
    let (n, out) = run_case(
        "e7301_field_and_cond",
        r#"struct Counters {
    left: i32,
    right: i32,
}

impl Counters {
    pub fn ok_right(*self)
    where outcomes write(self.right)
    {
        self.right.* = 0i32;
    }

    pub fn bad_left(*self)
    where outcomes write(self.right)
    {
        self.left.* = 0i32;
    }
}

pub fn cond_bad(allow_write: bool, p: *i32) -> i32
where outcomes
    case:can_write allow_write => modify(p),
    case:ro_branch else => read(p),
{
    if allow_write {
        p.* = 1i32;
        p.*
    } else {
        p.* = 2i32;
        p.*
    }
}
"#,
    );
    assert_eq!(n, 2, "expected 2 E7301 errors, got {n}:\n{out}");
    assert!(out.contains("[E7301]"), "{out}");
    assert!(out.contains("write(self.left)"), "{out}");
    assert!(out.contains("case:ro_branch"), "{out}");
    assert!(out.contains("write(p)"), "{out}");

    // 2. E7301: implicit Drop performing `system()` inside `outcomes empty_effect()`
    let (n, out) = run_case(
        "e7301_implicit_drop",
        r#"struct Trace { id: u32 }
pub fn emit_trace(id: u32) where outcomes system() { let _ = id; }
impl Drop for Trace {
    fn drop(*self) where outcomes read(self) and system() {
        emit_trace(self.id.*);
    }
}
pub fn quiet_body() where outcomes empty_effect() {
    let value = Trace { id: 7u32 };
    let _ = value;
}
"#,
    );
    assert_eq!(n, 1, "expected 1 E7301 drop error, got {n}:\n{out}");
    assert!(out.contains("[E7301]"), "{out}");
    assert!(out.contains("local `value`"), "{out}");
    assert!(out.contains("`Trace`"), "{out}");
    assert!(out.contains("`system()`"), "{out}");

    // 3. E7302: reallocation + loop scope-exit (single deduplicated error with multi-span provenance!)
    let (n, out) = run_case(
        "e7302_realloc_and_loop",
        r#"use std.collections.Vec;
use std.mem.AllocErr;

fn bad_realloc() -> !AllocErr usize {
    var nums = Vec<i32>.new();
    nums.ref.push(1i32)!;
    let old_slice = nums.ref.as_slice();
    nums.ref.push(2i32)!;
    old_slice.len()
}

fn bad_loop() -> i32 {
    var init: i32 = 0i32;
    var p: *i32 = init.ref;
    var i: i32 = 0i32;
    while i < 1i32 {
        var inner_val: i32 = 42i32;
        p = inner_val.ref;
        i += 1i32;
    }
    p.*
}
"#,
    );
    assert_eq!(
        n, 2,
        "expected exactly 2 deduplicated E7302 errors, got {n}:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");
    assert!(out.contains("local `nums`"), "{out}");
    assert!(out.contains("local `inner_val`"), "{out}");
    assert!(out.contains("re-acquire the view from `nums`"), "{out}");
    assert!(
        out.contains("went out of scope and was killed here"),
        "{out}"
    );

    // 4. E7303: enum overwrite invalidating variant payload view
    let (n, out) = run_case(
        "e7303_enum_layout",
        r#"enum Value { num(i32), flag(bool) }
fn bad_enum() -> i32 {
    var v = Value.num(42i32);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .flag(_) => return 0i32,
    };
    v = Value.flag(true);
    p.*
}
"#,
    );
    assert_eq!(n, 1, "expected 1 E7303 error, got {n}:\n{out}");
    assert!(out.contains("[E7303]"), "{out}");
    assert!(out.contains("local `v`"), "{out}");
    assert!(out.contains("overwritten here"), "{out}");

    // 5. E7304: missing & partial return reachability with exact `-> &a &b ...` suggestion
    let (n, out) = run_case(
        "e7304_reachability",
        r#"pub fn longer_missing(a: str, b: str) -> str {
    if a.len() > b.len() { a } else { b }
}

pub fn choose_partial(flag: bool, a: *i32, b: *i32) -> &a *i32 {
    if flag { a } else { b }
}
"#,
    );
    assert_eq!(n, 2, "expected 2 grouped E7304 errors, got {n}:\n{out}");
    assert!(out.contains("[E7304]"), "{out}");
    assert!(out.contains("-> &a &b str"), "{out}");
    assert!(out.contains("-> &a &b *i32"), "{out}");
    assert!(
        out.contains("only declares `&a` reachability here"),
        "{out}"
    );

    // 6. E7305: local reachability mismatch
    let (n, out) = run_case(
        "e7305_local_reach",
        r#"pub fn bad_local_reach(a: *i32, b: *i32) -> i32 {
    let q: &a *i32 = b;
    q.*
}
"#,
    );
    assert_eq!(n, 1, "expected 1 E7305 error, got {n}:\n{out}");
    assert!(out.contains("[E7305]"), "{out}");
    assert!(out.contains("parameter `b`"), "{out}");
    assert!(out.contains("`&a`"), "{out}");
    assert!(out.contains("`&a &b`"), "{out}");

    // 7. E7306: local & temporary escape via return, optional return, and external write
    let (n, out) = run_case(
        "e7306_escapes",
        r#"fn escape_opt() -> ?*i32 {
    var item: i32 = 1i32;
    item.ref
}

fn escape_write(out: **i32) {
    var local: i32 = 7i32;
    out.* = local.ref;
}

fn escape_temp_write(out: **i32) {
    out.* = (1i32 + 2i32).ref;
}
"#,
    );
    assert_eq!(n, 3, "expected 3 E7306 errors, got {n}:\n{out}");
    assert!(out.contains("[E7306]"), "{out}");
    assert!(out.contains("local `item`"), "{out}");
    assert!(out.contains("local `local`"), "{out}");
    assert!(out.contains("parameter `out`"), "{out}");
    assert!(out.contains("temporary value"), "{out}");

    // 8. E7307: separated falsified & unproven with real parameter names
    let (n, out) = run_case(
        "e7307_separated",
        r#"pub fn disjoint_add(a: *i32, b: *i32) -> i32
where
    requires:disjoint separated(a, b),
    outcomes read(a, b) and write(a)
{
    a.* = a.* + b.*;
    a.*
}

fn bad_alias() -> i32 {
    var x = 10i32;
    disjoint_add(x.ref, x.ref)
}

pub fn bad_unproven(left_ptr: *i32, right_ptr: *i32) -> i32 {
    disjoint_add(left_ptr, right_ptr)
}
"#,
    );
    assert_eq!(n, 2, "expected 2 E7307 errors, got {n}:\n{out}");
    assert!(out.contains("[E7307]"), "{out}");
    assert!(out.contains("call to `disjoint_add`"), "{out}");
    assert!(out.contains("local `x`"), "{out}");
    assert!(
        out.contains("requires separated(left_ptr, right_ptr)"),
        "{out}"
    );

    // 9. E2202: non-AsCell scalar in outcomes gets helpful `'cell` hint
    let (n, out) = run_case(
        "e2202_as_cell_hint",
        r#"pub fn bad_scalar_view(x: i32) where outcomes read(x) {}
"#,
    );
    assert!(n >= 1, "expected AsCell error, got {n}:\n{out}");
    assert!(out.contains("AsCell"), "{out}");
    assert!(out.contains("'cell"), "{out}");

    // 10. Parametric element provenance & VariadicCollector reachability:
    //     - `Vec<str>.get(0).unwrap_or("")` tracks `s` (E7302 on `s.push_str`), NOT `v.buffer()` (ok on `v.push`).
    //     - `longest(...strs: Slice<str>)` & `newtype Strs = Vec<str>` propagate `s1`/`s2` via `&args`
    //       (ok when unmutated, E7302 when `s2.push_str`, E7304 when `&strs` is omitted).
    let (n, out) = run_case(
        "parametric_vec_str_valid_after_vec_push",
        r#"use std.prelude.*;
pub fn main() -> void {
    var s = String.from_str("hello world")! { _ => std.process.abort() };
    var v = Vec<str>.new();
    v.push(s.as_str())! { _ => std.process.abort() };
    let r = v.get(0usize).unwrap_or("");
    v.push("other")! { _ => std.process.abort() };
    let _ = r.len();
}
"#,
    );
    assert_eq!(
        n, 0,
        "mutating Vec<str> must not invalidate copied str view:\n{out}"
    );

    let (n, out) = run_case(
        "parametric_vec_str_e7302_after_string_push",
        r#"use std.prelude.*;
pub fn main() -> void {
    var s = String.from_str("hello world")! { _ => std.process.abort() };
    var v = Vec<str>.new();
    v.push(s.as_str())! { _ => std.process.abort() };
    let r = v.get(0usize).unwrap_or("");
    s.push_str("!!!")! { _ => std.process.abort() };
    let _ = r.len();
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected 1 E7302 error for Vec<str>.get after s.push_str, got {n}:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    let (n, out) = run_case(
        "variadic_longest_slice_valid",
        r#"use std.prelude.*;
pub fn longest(...strs: Slice<str>) -> &strs str {
    var best = "";
    var i: usize = 0usize;
    while i < strs.len() {
        let cur = strs.get(i).unwrap_or("");
        if cur.len() > best.len() { best = cur; }
        i = i + 1usize;
    }
    best
}
pub fn main() -> void {
    var s1 = String.from_str("hi")! { _ => std.process.abort() };
    var s2 = String.from_str("hello world")! { _ => std.process.abort() };
    let r = longest(s1.as_str(), s2.as_str());
    let _ = r.len();
}
"#,
    );
    assert_eq!(n, 0, "valid variadic longest(Slice<str>) must pass:\n{out}");

    let (n, out) = run_case(
        "variadic_longest_slice_e7302",
        r#"use std.prelude.*;
pub fn longest(...strs: Slice<str>) -> &strs str {
    var best = "";
    var i: usize = 0usize;
    while i < strs.len() {
        let cur = strs.get(i).unwrap_or("");
        if cur.len() > best.len() { best = cur; }
        i = i + 1usize;
    }
    best
}
pub fn main() -> void {
    var s1 = String.from_str("hi")! { _ => std.process.abort() };
    var s2 = String.from_str("hello world")! { _ => std.process.abort() };
    let r = longest(s1.as_str(), s2.as_str());
    s2.push_str("!!!")! { _ => std.process.abort() };
    let _ = r.len();
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for variadic longest(Slice<str>) after s2.push_str:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    let (n, out) = run_case(
        "variadic_longest_slice_e7304_missing_reach",
        r#"use std.prelude.*;
pub fn longest(...strs: Slice<str>) -> str {
    var best = "";
    var i: usize = 0usize;
    while i < strs.len() {
        let cur = strs.get(i).unwrap_or("");
        if cur.len() > best.len() { best = cur; }
        i = i + 1usize;
    }
    best
}
"#,
    );
    assert_eq!(n, 1, "expected E7304 when longest omits &strs:\n{out}");
    assert!(out.contains("[E7304]"), "{out}");

    let (n, out) = run_case(
        "variadic_longest_newtype_strs_e7302",
        r#"use std.prelude.*;
newtype Strs = Vec<str>;
impl VariadicCollector for Strs {
    assoc Tmp: for<S: Type> Type = |_s: Type| -> Type { void };
    fn variadic_init() -> Tmp<S> where S { () }
    fn variadic_collect(_tmp: *Tmp<S>, args: S) -> Self where S {
        var v = Vec<str>.new();
        inline if Type.predicates.is_tuple(S) {
            inline for (_idx, elem) in args'tuple_indexed {
                inline if elem'type == str {
                    v.push(elem)! { _ => std.process.abort() };
                }
            };
        }
        v.as(Strs)
    }
}
pub fn longest(...strs: Strs) -> &strs str {
    let v = strs.as(Vec<str>);
    var best = "";
    var i: usize = 0usize;
    while i < v.len() {
        let cur = v.get(i).unwrap_or("");
        if cur.len() > best.len() { best = cur; }
        i = i + 1usize;
    }
    best
}
pub fn main() -> void {
    var s1 = String.from_str("hi")! { _ => std.process.abort() };
    var s2 = String.from_str("hello world")! { _ => std.process.abort() };
    let r = longest(s1.as_str(), s2.as_str());
    s2.push_str("!!!")! { _ => std.process.abort() };
    let _ = r.len();
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for newtype Strs variadic longest after s2.push_str:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    // 11. Box<str>.new (!DecideAllocErr DeferredErrorResult) parametric provenance
    let (n, out) = run_case(
        "box_str_new_e7302",
        r#"use std.prelude.*;
pub fn main() {
    var s = String.from_str("hello")! { _ => std.process.abort() };
    let b = Box<str>.new(s.as_str())! { _ => std.process.abort() };
    s.push_str(" world")! { _ => std.process.abort() };
    let _ = b.get().len();
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for Box<str>.new after s.push_str:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    // 12. Cross-pointer-parameter may-alias invalidation on kill
    let (n, out) = run_case(
        "alias_kill_without_separated_e7302",
        r#"use std.prelude.*;
pub fn alias_kill(a: *Vec<i32>, b: *Vec<i32>) -> usize
where
    outcomes modify(a, b) and read(.heap) and write(.heap) and kill(b.buffer()) and kill(.heap) and system(),
{
    let sl = a.as_slice();
    b.push(99i32)! { _ => std.process.abort() };
    sl.len()
}
"#,
    );
    assert_eq!(n, 1, "expected E7302 for unseparated alias_kill:\n{out}");
    assert!(out.contains("[E7302]"), "{out}");

    let (n, out) = run_case(
        "alias_kill_with_separated_e7307",
        r#"use std.prelude.*;
pub fn alias_kill(a: *Vec<i32>, b: *Vec<i32>) -> usize
where
    requires:disjoint separated(a, b),
    outcomes modify(a, b) and read(.heap) and write(.heap) and kill(b.buffer()) and kill(.heap) and system(),
{
    let sl = a.as_slice();
    b.push(99i32)! { _ => std.process.abort() };
    sl.len()
}
pub fn main() {
    var v = Vec<i32>.new();
    v.push(1i32)! { _ => std.process.abort() };
    let _ = alias_kill(v.ref, v.ref);
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7307 when calling separated alias_kill with (v.ref, v.ref):\n{out}"
    );
    assert!(out.contains("[E7307]"), "{out}");

    // 13. Algebraic effect handler reentrancy invalidation (E7302 on conflict, ok when disjoint)
    let (n, out) = run_case(
        "effect_reentrancy_e7302",
        r#"use std.prelude.*;
effect ping() -> void;
fn use_view_across_effect(s: *String) -> #ping usize {
    let v = s.as_str();
    ping()#;
    v.len()
}
pub fn main() {
    var s = String.from_str("hello")! { _ => std.process.abort() };
    let _ = use_view_across_effect(s.ref)# {
        ping() => {
            s.push_str(" reentrant boom!")! { _ => std.process.abort() };
            resume ();
        }
    };
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for effect handler reentrantly mutating s:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    let (n, out) = run_case(
        "effect_reentrancy_disjoint_ok",
        r#"use std.prelude.*;
effect ping() -> void;
fn use_view_across_effect(s: *String) -> #ping usize {
    let v = s.as_str();
    ping()#;
    v.len()
}
pub fn main() {
    var s = String.from_str("hello")! { _ => std.process.abort() };
    var out = Vec<u32>.new();
    let _ = use_view_across_effect(s.ref)# {
        ping() => {
            out.push(42u32)! { _ => std.process.abort() };
            resume ();
        }
    };
}
"#,
    );
    assert_eq!(
        n, 0,
        "disjoint effect handler must not produce false positive:\n{out}"
    );

    // 14. E7401 / E7406 use source variable names rather than internal `%1` / `e28`
    let (n, out) = run_case(
        "e7401_e7406_human_names",
        r#"use std.prelude.*;
fn consume(x: String) {}
pub fn bad_moves(cond: bool) {
    let my_str = String.from_str("hi")! { _ => std.process.abort() };
    if cond { consume(my_str); }
    consume(my_str);

    let loop_str = String.from_str("lo")! { _ => std.process.abort() };
    var i: usize = 0usize;
    while i < 2usize {
        consume(loop_str);
        i = i + 1usize;
    }
}
"#,
    );
    assert_eq!(n, 2, "expected E7401 + E7406, got {n}:\n{out}");
    assert!(out.contains("[E7401]") && out.contains("`my_str`"), "{out}");
    assert!(
        out.contains("[E7406]") && out.contains("`loop_str`"),
        "{out}"
    );
    assert!(!out.contains("%1") && !out.contains("(e"), "{out}");

    // 15. Structural subfield aliasing (`*Wrap` vs `*Vec<i32>` where `struct Wrap { v: Vec<i32> }`)
    let (n, out) = run_case(
        "subfield_alias_kill_e7302",
        r#"use std.prelude.*;
struct Wrap { v: Vec<i32> }
pub fn field_alias_kill(w: *Wrap, v: *Vec<i32>) -> usize
where
    outcomes modify(w, v) and read(.heap) and write(.heap) and kill(v.buffer()) and kill(.heap) and system(),
{
    let sl = w.v.as_slice();
    v.push(99i32)! { _ => std.process.abort() };
    sl.len()
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for unseparated subfield alias_kill:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    let (n, out) = run_case(
        "subfield_alias_kill_separated_e7307",
        r#"use std.prelude.*;
struct Wrap { v: Vec<i32> }
pub fn field_alias_kill(w: *Wrap, v: *Vec<i32>) -> usize
where
    requires:disjoint separated(w, v),
    outcomes modify(w, v) and read(.heap) and write(.heap) and kill(v.buffer()) and kill(.heap) and system(),
{
    let sl = w.v.as_slice();
    v.push(99i32)! { _ => std.process.abort() };
    sl.len()
}
pub fn main() {
    var w = Wrap { v: Vec<i32>.new() };
    w.v.push(1i32)! { _ => std.process.abort() };
    let _ = field_alias_kill(w.ref, w.v.ref);
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7307 when passing (w.ref, w.v.ref) to separated subfield fn:\n{out}"
    );
    assert!(out.contains("[E7307]"), "{out}");

    let (n, out) = run_case(
        "subfield_alias_kill_separated_disjoint_ok",
        r#"use std.prelude.*;
struct Wrap { v: Vec<i32> }
pub fn field_alias_kill(w: *Wrap, v: *Vec<i32>) -> usize
where
    requires:disjoint separated(w, v),
    outcomes modify(w, v) and read(.heap) and write(.heap) and kill(v.buffer()) and kill(.heap) and system(),
{
    let sl = w.v.as_slice();
    v.push(99i32)! { _ => std.process.abort() };
    sl.len()
}
pub fn main() {
    var w1 = Wrap { v: Vec<i32>.new() };
    var w2 = Wrap { v: Vec<i32>.new() };
    w1.v.push(1i32)! { _ => std.process.abort() };
    let _ = field_alias_kill(w1.ref, w2.v.ref);
}
"#,
    );
    assert_eq!(n, 0, "disjoint separated subfield call must pass:\n{out}");

    // 16. Closure pointer reentrancy (impure closure rejects with E7302; pure closure passes)
    let (n, out) = run_case(
        "closure_reentrancy_e7302",
        r#"use std.prelude.*;
fn call_with_view(s: *String, cb: %c fn() -> void) -> usize
where
    c: Type.vars.Closure,
{
    let v = s.as_str();
    cb();
    v.len()
}
pub fn main() {
    var s = String.from_str("hello")! { _ => std.process.abort() };
    let sp = s.ref;
    let _ = call_with_view(s.ref, || {
        sp.push_str(" closure boom!")! { _ => std.process.abort() };
    });
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for impure closure callback reentrancy:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    let (n, out) = run_case(
        "closure_pure_ok",
        r#"use std.prelude.*;
fn call_with_pure(s: *String, cb: %c pure fn() -> usize) -> usize
where
    c: Type.vars.Closure,
{
    let v = s.as_str();
    let n = cb();
    v.len() + n
}
pub fn main() {
    var s = String.from_str("hello")! { _ => std.process.abort() };
    let _ = call_with_pure(s.ref, || 42usize);
}
"#,
    );
    assert_eq!(
        n, 0,
        "pure closure callback must not produce false positive:\n{out}"
    );

    // 17. Indirect function pointer call (impure fn ptr rejects with E7302; pure fn ptr passes)
    let (n, out) = run_case(
        "indirect_fn_ptr_kill_e7302",
        r#"use std.prelude.*;
fn do_push(v: *Vec<i32>) {
    v.push(99i32)! { _ => std.process.abort() };
}
pub fn main() {
    var v = Vec<i32>.new();
    v.push(1i32)! { _ => std.process.abort() };
    let sl = v.as_slice();
    let f: fn(*Vec<i32>) -> void = do_push;
    f(v.ref);
    let _ = sl.len();
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for impure indirect fn pointer call:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    let (n, out) = run_case(
        "indirect_pure_fn_ptr_ok",
        r#"use std.prelude.*;
pure fn noop(v: *Vec<i32>) -> usize { 0usize }
pub fn main() {
    var v = Vec<i32>.new();
    v.push(1i32)! { _ => std.process.abort() };
    let sl = v.as_slice();
    let f: pure fn(*Vec<i32>) -> usize = noop;
    let _ = f(v.ref) + sl.len();
}
"#,
    );
    assert_eq!(n, 0, "pure indirect fn pointer call must pass:\n{out}");

    // 18. Enum overwrite drops nested String buffer (E7302 / E7303) & String overwrite drops buffer
    let (n, out) = run_case(
        "enum_overwrite_nested_string_e7302",
        r#"use std.prelude.*;
enum E {
    S(String),
    N(i32),
}
pub fn main() {
    var e = E.S(String.from_str("hello")! { _ => std.process.abort() });
    let v = e.ref match {
        E.S(s) => s.as_str(),
        E.N(_) => "",
    };
    e = E.N(0i32);
    let _ = v.len();
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302/E7303 for enum overwrite dropping E.S(String):\n{out}"
    );
    assert!(out.contains("[E7302]") || out.contains("[E7303]"), "{out}");

    let (n, out) = run_case(
        "string_overwrite_drops_buffer_e7302",
        r#"use std.prelude.*;
pub fn main() {
    var s = String.from_str("hello")! { _ => std.process.abort() };
    let v = s.as_str();
    s = String.from_str("world")! { _ => std.process.abort() };
    let _ = v.len();
}
"#,
    );
    assert_eq!(
        n, 1,
        "expected E7302 for String overwrite dropping old buffer:\n{out}"
    );
    assert!(out.contains("[E7302]"), "{out}");

    // 19. E7403 closure capture while borrowed uses source variable name and secondary span
    let (n, out) = run_case(
        "e7403_human_name",
        r#"use std.prelude.*;
pub fn main() {
    var my_s = String.from_str("hello")! { _ => std.process.abort() };
    let p = my_s.ref;
    let cb = || { let _ = my_s; };
    let _ = p.len();
    cb();
}
"#,
    );
    assert!(
        n >= 1,
        "expected E7403 for closure moving borrowed local:\n{out}"
    );
    assert!(out.contains("[E7403]") && out.contains("`my_s`"), "{out}");
    assert!(!out.contains("%") && !out.contains("(borrow at e"), "{out}");
}

#[test]
fn visibility_errors_keep_failed_bindings_in_scope_and_explain_the_boundary() {
    let dir = fresh_temp_dir("visibility");
    let src = dir.join("visibility.fl");
    let cache = dir.join("cache");
    let sysroot = repo_root().join("library");
    fs::write(
        &src,
        r#"
use std.collections.Vec;

fn projection() -> usize {
    let v = Vec<u32>.new();
    let x = v.raw_len;
    let y = x;
    let independent: bool = 1usize;
    return y;
}

fn destructure() -> usize {
    let v = Vec<u32>.new();
    let Vec { raw_len, ... } = v;
    return raw_len;
}
"#,
    )
    .unwrap();
    let report = check_path_fcu(&src, &sysroot, &cache, 2).unwrap();
    let diag = report.diagnostics.join("\n");
    assert_eq!(report.error_count, 3, "{diag}");
    assert_eq!(diag.matches("E2271").count(), 2, "{diag}");
    assert!(
        diag.contains("public accessor") && diag.contains("package-private"),
        "{diag}"
    );
    assert!(
        diag.contains("independent") && !diag.contains("E2201"),
        "{diag}"
    );

    // Vec is re-exported, but the path through its defining module is
    // package-private. Report the first inaccessible segment.
    for (source, name, boundary) in [
        (
            "use std.collections.vec.*; fn main() { let _ = slot_address(u32, 0usize, 0usize); }",
            "`vec`",
            "package-private",
        ),
        (
            "fn main() { let _ = std.collections.vec.slot_address(u32, 0usize, 0usize); }",
            "`vec`",
            "package-private",
        ),
        (
            "mod api { private fn hidden() {} } use api.*; fn main() { hidden(); }",
            "`hidden`",
            "private to its declaring module",
        ),
        (
            "mod api { private fn hidden() {} } fn main() { api.hidden(); }",
            "`hidden`",
            "private to its declaring module",
        ),
    ] {
        fs::write(&src, source).unwrap();
        let diag = match check_path_fcu(&src, &sysroot, &cache, 2) {
            Ok(r) => r.diagnostics.join("\n"),
            Err(e) => e,
        };
        assert!(
            diag.contains("E4012") && diag.contains(name) && diag.contains(boundary),
            "{source}: {diag}"
        );
    }
}
