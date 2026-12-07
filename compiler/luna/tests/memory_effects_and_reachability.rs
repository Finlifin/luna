//! End-to-end real-sysroot acceptance tests for Flurry's memory views,
//! memory effects (`outcomes`), reachability types (`&r T`), `AsCell`
//! target-guided adaptation, `separated(a, b)` -> LLVM `noalias`, and
//! zero-cost spec erasure under `-O0` and `-O2` native execution.
use std::fs;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Output};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

struct Case(PathBuf);

impl Case {
    fn sysroot() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }

    /// Warm a process-local `.flpkg` cache once so parallel test cases share
    /// the compiled 6-package sysroot without redundant full-sysroot builds,
    /// while also exercising cached `AsCell` protocol reload end-to-end.
    fn cache_dir() -> &'static PathBuf {
        static CACHE: OnceLock<PathBuf> = OnceLock::new();
        CACHE.get_or_init(|| {
            let cache = std::env::temp_dir()
                .join(format!("luna-memory-effects-cache-{}", std::process::id()));
            let _ = fs::remove_dir_all(&cache);
            fs::create_dir_all(&cache).unwrap();

            let warm = std::env::temp_dir()
                .join(format!("luna-memory-effects-warm-{}", std::process::id()));
            let _ = fs::remove_dir_all(&warm);
            fs::create_dir_all(&warm).unwrap();
            fs::write(warm.join("main.fl"), "fn run() -> i32 { 0 }\n").unwrap();
            let output = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
                .current_dir(&warm)
                .args(["check", "main.fl", "--sysroot"])
                .arg(Self::sysroot())
                .arg("--cache-dir")
                .arg(&cache)
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(&warm);
            assert!(
                output.status.success(),
                "cache warmup failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            cache
        })
    }

    fn new(source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-memory-effects-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("main.fl"), source).unwrap();
        Self(path)
    }

    fn check(&self) -> Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args(["check", "main.fl", "--sysroot"])
            .arg(Self::sysroot())
            .arg("--cache-dir")
            .arg(Self::cache_dir())
            .output()
            .unwrap()
    }

    fn check_err(&self) -> String {
        let output = self.check();
        assert!(
            !output.status.success(),
            "expected `luna check` to fail, but it succeeded.\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    fn emit_llvm(&self, opt_level: &str) -> Result<String, String> {
        let output = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args([
                "dump",
                "main.fl",
                "--entry",
                "run",
                "--emit",
                "llvm",
                "--opt-level",
                opt_level,
                "--fuel",
                "10000000",
                "--sysroot",
            ])
            .arg(Self::sysroot())
            .arg("--cache-dir")
            .arg(Self::cache_dir())
            .output()
            .unwrap();
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    fn build(&self, opt_level: &str) -> Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args([
                "build",
                "main.fl",
                "--entry",
                "run",
                "--output",
                "program",
                "--opt-level",
                opt_level,
                "--fuel",
                "10000000",
                "--sysroot",
            ])
            .arg(Self::sysroot())
            .arg("--cache-dir")
            .arg(Self::cache_dir())
            .output()
            .unwrap()
    }

    fn run(&self) -> Output {
        ProcessCommand::new(self.0.join("program"))
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn doc_positive_examples_verify_and_run_natively() {
    let source = r#"
        use std.collections.Vec;
        use std.mem.AllocErr;
        use std.string.String;

        -- 1. Precise field footprint across call boundary (memory-views.md)
        struct Counters {
            left: i32,
            right: i32,

            pub fn clear_right(*self)
            where outcomes write(self.right)
            {
                self.right.* = 0;
            }
        }

        fn preserve_left(counters: *Counters) -> i32 {
            let left = counters.left;
            counters.clear_right();
            left.*
        }

        -- 2. Static cell view vs pointer target (memory-views.md)
        static total: i32 = 10;

        pub fn bump_total() -> i32
        where outcomes read(total'cell) and write(total'cell)
        {
            total += 5;
            total
        }

        -- 3. `modify(target)` combinator (memory-effects.md)
        pub fn set_if_zero(target: *i32, value: i32)
        where outcomes modify(target)
        {
            if target.* == 0 {
                target.* = value;
            }
        }

        -- 4. Pointer slot vs pointee reachability (memory-effects.md)
        struct PointerBox {
            pointer: *i32,

            pub fn pointer_value(*self) -> &self.pointer.* *i32
            where outcomes read(self.pointer)
            {
                self.pointer.*
            }
        }

        -- 5. Explicit multi-target reachability (`&a &b` and `&(a, b)`) and
        --    private body-inferred reachability (reachability.md)
        pub fn longer(a: str, b: str) -> &a &b str {
            if a.len() > b.len() { a } else { b }
        }

        pub fn longer_grouped(a: str, b: str) -> &(a, b) str {
            if a.len() > b.len() { a } else { b }
        }

        fn longer_private(a: str, b: str) -> str {
            if a.len() > b.len() { a } else { b }
        }

        -- 6. Local `&r T` reachability binding
        pub fn local_reach(a: *i32) -> &a *i32 {
            let p: &a *i32 = a;
            p
        }

        -- 7. Scalar values leaving local storage & heap container of scalars
        fn make_values() -> !AllocErr Vec<i32> {
            var values = Vec<i32>.new();
            let local = 23i32;
            values.ref.push(local)!;
            values.ref.push(19i32)!;
            values
        }

        -- 8. Moving container preserves heap view (`Vec` and `String`)
        fn move_string_keeps_view() -> !AllocErr usize {
            var text = String.from_str("hello")!;
            let view = do {
                let first = text.ref.as_str();
                let second = first;
                second
            };
            let moved = text;
            let len = view.len();
            let _ = moved;
            len
        }

        -- 9. Fresh view after `String.push_str` and `Vec.push` / `Vec.clear`
        fn fresh_views_after_growth() -> !AllocErr usize {
            var text = String.from_str("hi")!;
            text.ref.push_str(" there")!;
            let current = text.ref.as_str();
            let s_len = current.len();

            var nums = Vec<i32>.with_capacity(4)!;
            nums.ref.push(1)!;
            nums.ref.push(2)!;
            let sl = nums.ref.as_slice();
            let v_len = sl.len();
            nums.ref.clear();
            let moved_nums = nums;
            let _ = moved_nums;
            s_len + v_len
        }

        -- 10. Scalar overwrite preserves `Alive` pointer
        fn scalar_overwrite_alive() -> i32 {
            var x = 42i32;
            let p = x.ref;
            x = 99i32;
            p.*
        }

        -- 11. Proven-disjoint `separated(a, b)` precondition
        pub fn disjoint_add(a: *i32, b: *i32) -> i32
        where
            requires:disjoint separated(a, b),
            outcomes read(a, b) and write(a)
        {
            a.* = a.* + b.*;
            a.*
        }

        -- 12. Trait with associated `spec fn` view & effect
        pub trait Reader {
            spec fn read_view(*self) -> MemoryView;
            fn peek(*self) -> i32
            where outcomes read(self.read_view());
        }

        struct BoxedInt {
            value: i32,
        }

        impl Reader for BoxedInt {
            spec fn read_view(*self) -> MemoryView {
                self.value
            }

            fn peek(*self) -> i32
            where outcomes read(self.read_view())
            {
                self.value.*
            }
        }

        fn run_inner() -> !AllocErr i32 {
            var c = Counters { left: 7, right: 3 };
            let r1 = preserve_left(c.ref);
            let r2 = bump_total();

            var z = 0i32;
            set_if_zero(z.ref, 4);

            let num = 6i32;
            let holder = PointerBox { pointer: num.ref };
            let ptr = holder.ref.pointer_value();
            let r3 = ptr.*;

            let s1 = longer("ab", "wxyz").len();
            let s2 = longer_grouped("hello", "no").len();
            let s3 = longer_private("cat", "bird").len();

            let r4 = local_reach(num.ref).*;
            let vs = make_values()!;
            let r5 = vs.ref.len();

            let r6 = move_string_keeps_view()!;
            let r7 = fresh_views_after_growth()!;
            let r8 = scalar_overwrite_alive();

            var a = 10i32;
            var b = 20i32;
            let r9 = disjoint_add(a.ref, b.ref);

            let bi = BoxedInt { value: 8 };
            let r10 = bi.ref.as(Reader).peek();

            -- Verify every length/value precisely:
            -- s1=4, s2=5, s3=4, r5=2, r6=5, r7=10 (sum = 30)
            let len_check = if s1 == 4 and s2 == 5 and s3 == 4 and r5 == 2 and r6 == 5 and r7 == 10 {
                30i32
            } else {
                -1000i32
            };
            -- 7 + 15 + 4 + 6 + 6 + 99 + 30 + 8 + 30 = 205
            r1 + r2 + z + r3 + r4 + r8 + r9 + r10 + len_check
        }

        fn run() -> i32 {
            run_inner()! {
                catch _ => -1,
            }
        }
    "#;

    let case = Case::new(source);
    for opt in ["0", "2"] {
        let build = case.build(opt);
        assert!(
            build.status.success(),
            "native build (-O{opt}) failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        let run = case.run();
        assert!(
            run.status.success(),
            "native execution (-O{opt}) failed:\nstderr: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            "(signed-integer 205)",
            "unexpected result at -O{opt}"
        );
    }
}

#[test]
fn llvm_ir_zero_cost_spec_erasure_and_separated_noalias() {
    let source = r#"
        struct Pair {
            first: i32,
            second: i32,

            pub spec fn custom_pair_view(*self) -> MemoryView {
                self.first
            }
        }

        pub spec fn custom_pair_effect(a: MemoryView, b: MemoryView) -> MemoryEffect {
            read(a, b) and write(a)
        }

        pub trait SpecOnlyTrait {
            spec fn spec_trait_view(*self) -> MemoryView;
            fn read_first(*self) -> i32
            where outcomes read(self.spec_trait_view());
        }

        impl SpecOnlyTrait for Pair {
            spec fn spec_trait_view(*self) -> MemoryView {
                self.custom_pair_view()
            }

            fn read_first(*self) -> i32
            where outcomes read(self.spec_trait_view())
            {
                self.first.*
            }
        }

        pub fn copy_separated(dst: *i32, src: *i32) -> i32
        where
            requires:disjoint separated(dst, src),
            outcomes read(src) and modify(dst)
        {
            dst.* = src.*;
            dst.*
        }

        pub fn add_separated(a: *i32, b: *i32) -> i32
        where
            requires:disjoint separated(a, b),
            outcomes custom_pair_effect(a, b)
        {
            let p: &a *i32 = a;
            let q: &b *i32 = b;
            p.* = p.* + q.*;
            p.*
        }

        fn run() -> i32 {
            var p = Pair { first: 11, second: 31 };
            let r1 = add_separated(p.ref.first, p.ref.second);
            var dst = 0i32;
            let r_copy = copy_separated(dst.ref, p.ref.second);
            let r2 = p.ref.as(SpecOnlyTrait).read_first();
            r1 + r2 + r_copy
        }
    "#;

    let case = Case::new(source);
    let ir_o0 = case
        .emit_llvm("0")
        .expect("LLVM IR emission at -O0 should succeed");

    // 1. Zero-cost spec erasure: no spec fn, MemoryView, MemoryEffect, AsCell,
    //    separated, or reachability artifacts may appear in emitted LLVM IR.
    for forbidden in [
        "custom_pair_view",
        "custom_pair_effect",
        "spec_trait_view",
        "as_cell",
        "MemoryView",
        "MemoryEffect",
        "AssertReachability",
        "separated",
    ] {
        assert!(
            !ir_o0.contains(forbidden),
            "spec-only symbol `{forbidden}` leaked into emitted LLVM IR:\n{ir_o0}"
        );
    }

    // 2. Certified `separated(a, b)` must emit LLVM `noalias` on BOTH pointer
    //    parameters of BOTH 2-pointer-param definitions (`add_separated` and
    //    `copy_separated`), and trap-free `copy_separated` preserves
    //    `memory(argmem: readwrite)`.
    let two_ptr_defines: Vec<&str> = ir_o0
        .lines()
        .filter(|line| {
            (line.starts_with("define internal i32 @flurry_")
                || line.starts_with("define internal { i32, ptr } @flurry_"))
                && line.split_once('(').is_some_and(|(_, params)| {
                    params.contains("%arg0")
                        && params.contains("%arg1")
                        && params.matches("ptr ").count() >= 2
                })
        })
        .collect();
    assert!(
        two_ptr_defines.len() >= 2,
        "expected at least 2 two-pointer definitions (`add_separated` and `copy_separated`) in:\n{ir_o0}"
    );
    for def in &two_ptr_defines {
        let noalias_count = def.matches("noalias").count();
        assert!(
            noalias_count >= 2,
            "expected `noalias` on both pointer params (found {noalias_count}):\n{def}"
        );
    }
    assert!(
        ir_o0.contains("memory(argmem: readwrite)"),
        "expected `memory(argmem: readwrite)` for trap-free `copy_separated`:\n{ir_o0}"
    );

    // 3. Build and execute cleanly at both -O0 and -O2.
    for opt in ["0", "2"] {
        let build = case.build(opt);
        assert!(
            build.status.success(),
            "build (-O{opt}) failed:\nstderr: {}",
            String::from_utf8_lossy(&build.stderr)
        );
        let run = case.run();
        assert!(run.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            "(signed-integer 115)"
        );
    }
}

#[test]
fn rejects_footprint_exceeded_and_implicit_drop_e7301() {
    // 1. Explicit `read(target)` cannot hide an actual write (`memory-effects.md`).
    let write_under_read = Case::new(
        r#"
        pub fn wrong_read_only(target: *i32)
        where outcomes read(target)
        {
            target.* = 0;
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err1 = write_under_read.check_err();
    assert!(
        err1.contains("E7301"),
        "expected E7301 for write under read-only outcomes, got:\n{err1}"
    );

    // 2. Implicit `Drop` cleanup `system()` violates `outcomes empty_effect()` (`memory-effects.md`).
    let implicit_drop = Case::new(
        r#"
        struct Trace {
            id: u32,
        }

        pub fn emit_trace(id: u32)
        where outcomes system()
        {
            let _ = id;
        }

        impl Drop for Trace {
            fn drop(*self)
            where outcomes read(self) and system()
            {
                emit_trace(self.id.*);
            }
        }

        pub fn quiet_body()
        where outcomes empty_effect()
        {
            let value = Trace { id: 7 };
            let _ = value;
        }

        fn run() -> i32 { 0 }
        "#,
    );
    let err2 = implicit_drop.check_err();
    assert!(
        err2.contains("E7301"),
        "expected E7301 for implicit Drop system() under empty_effect(), got:\n{err2}"
    );
}

#[test]
fn rejects_vec_and_string_use_after_reallocation_e7302() {
    // 1. `String.as_str()` invalidated by `String.push_str(...)` (`reachability.md`).
    let string_growth = Case::new(
        r#"
        use std.mem.AllocErr;
        use std.string.String;

        fn read_after_growth() -> !AllocErr usize {
            var text = String.from_str("hello")!;
            let old_view = text.ref.as_str();
            text.ref.push_str(" more")!;
            old_view.len()
        }

        fn run() -> i32 { 0 }
        "#,
    );
    let err_str = string_growth.check_err();
    assert!(
        err_str.contains("E7302"),
        "expected E7302 for String view use after push_str reallocation, got:\n{err_str}"
    );

    // 2. `Vec.as_slice()` invalidated by `Vec.push(...)` potential reallocation (`memory-effects.md`).
    let vec_growth = Case::new(
        r#"
        use std.collections.Vec;
        use std.mem.AllocErr;

        fn read_vec_after_push() -> !AllocErr usize {
            var nums = Vec<i32>.new();
            nums.ref.push(1)!;
            let old_slice = nums.ref.as_slice();
            nums.ref.push(2)!;
            old_slice.len()
        }

        fn run() -> i32 { 0 }
        "#,
    );
    let err_vec = vec_growth.check_err();
    assert!(
        err_vec.contains("E7302"),
        "expected E7302 for Vec slice view use after push reallocation, got:\n{err_vec}"
    );
}

#[test]
fn rejects_enum_overwrite_layout_invalidation_e7303() {
    let enum_overwrite = Case::new(
        r#"
        use std.mem.AllocErr;
        use std.string.String;

        enum Value {
            num(i32),
            text(String),
        }

        fn read_stale_variant_payload() -> !AllocErr i32 {
            var v = Value.num(42);
            let p: *i32 = v match {
                .num(n) => n.ref,
                .text(_) => return 0,
            };
            v = Value.text(String.from_str("hello")!);
            p.*
        }

        fn run() -> i32 { 0 }
        "#,
    );
    let err = enum_overwrite.check_err();
    assert!(
        err.contains("E7303"),
        "expected E7303 for reading variant payload pointer after whole-enum overwrite, got:\n{err}"
    );
}

#[test]
fn rejects_missing_public_reachability_and_suggests_fixit_e7304() {
    // 1. `pub fn longer_missing(a: str, b: str) -> str` must fail with E7304
    //    and suggest `&a` / `&b`.
    let longer_missing = Case::new(
        r#"
        pub fn longer_missing(a: str, b: str) -> str {
            if a.len() > b.len() { a } else { b }
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err1 = longer_missing.check_err();
    assert!(
        err1.contains("E7304"),
        "expected E7304 for pub fn missing return reachability, got:\n{err1}"
    );
    assert!(
        err1.contains("&a") && err1.contains("&b"),
        "expected actionable fix-it suggesting `&a` and `&b`, got:\n{err1}"
    );

    // 2. No implicit single-parameter `&self` elision on `pub fn` (`reachability.md`).
    let single_param_missing = Case::new(
        r#"
        use std.string.String;

        pub fn bad_as_str(s: *String) -> str {
            s.as_str()
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err2 = single_param_missing.check_err();
    assert!(
        err2.contains("E7304"),
        "expected E7304 when single-param pub fn omits return reachability, got:\n{err2}"
    );
}

#[test]
fn rejects_local_reachability_mismatch_e7305_and_local_escape_e7306() {
    // 1. Local `let q: &a *i32 = b` rejected with E7305.
    let local_mismatch = Case::new(
        r#"
        pub fn bad_local_reach(a: *i32, b: *i32) -> i32 {
            let q: &a *i32 = b;
            q.*
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_e7305 = local_mismatch.check_err();
    assert!(
        err_e7305.contains("E7305"),
        "expected E7305 for local reachability mismatch, got:\n{err_e7305}"
    );

    // 2. Direct local address escape rejected with E7306 (`reachability.md`).
    let escape_local = Case::new(
        r#"
        fn escape_address() -> *i32 {
            let local = 23i32;
            local.ref
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_e7306_direct = escape_local.check_err();
    assert!(
        err_e7306_direct.contains("E7306"),
        "expected E7306 for returning local address, got:\n{err_e7306_direct}"
    );

    // 3. Local address stored inside heap `Vec<*i32>` still rejected E7306 (`reachability.md`).
    let escape_via_vec = Case::new(
        r#"
        use std.collections.Vec;
        use std.mem.AllocErr;

        fn make_addresses() -> !AllocErr Vec<*i32> {
            var values = Vec<*i32>.new();
            let local = 23i32;
            values.ref.push(local.ref)!;
            values
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_e7306_vec = escape_via_vec.check_err();
    assert!(
        err_e7306_vec.contains("E7306"),
        "expected E7306 for local address escaping via Vec<*i32>, got:\n{err_e7306_vec}"
    );
}

#[test]
fn rejects_unproven_or_aliased_separated_e7307_and_non_as_cell_scalar() {
    // 1. Aliased call to `requires separated(a, b)` rejected with E7307.
    let aliased_sep = Case::new(
        r#"
        pub fn disjoint_add(a: *i32, b: *i32) -> i32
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
        fn run() -> i32 { 0 }
        "#,
    );
    let err_alias = aliased_sep.check_err();
    assert!(
        err_alias.contains("E7307"),
        "expected E7307 for aliased separated(a, b) call, got:\n{err_alias}"
    );

    // 2. Unproven arbitrary pointer params passed to `requires separated(a, b)` rejected E7307.
    let unproven_sep = Case::new(
        r#"
        pub fn disjoint_add(a: *i32, b: *i32) -> i32
        where
            requires:disjoint separated(a, b),
            outcomes read(a, b) and write(a)
        {
            a.* = a.* + b.*;
            a.*
        }

        pub fn bad_unproven(p: *i32, q: *i32) -> i32 {
            disjoint_add(p, q)
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_unproven = unproven_sep.check_err();
    assert!(
        err_unproven.contains("E7307"),
        "expected E7307 for unproven separated(a, b) call, got:\n{err_unproven}"
    );

    // 3. Non-`AsCell` scalar static without explicit `'cell` rejected (`memory-views.md`).
    let missing_cell = Case::new(
        r#"
        static total: i32 = 0;

        pub fn bad_static_view()
        where outcomes write(total)
        {
            total = 1;
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_cell = missing_cell.check_err();
    assert!(
        err_cell.contains("AsCell") || err_cell.contains("'cell"),
        "expected AsCell / 'cell diagnostic for scalar view without 'cell, got:\n{err_cell}"
    );
}

#[test]
fn subview_separation_does_not_emit_noalias_and_pure_bool_spec_fn_erases() {
    // Regression test for ACT-P0-01:
    // 1. `separated(a.first_view(), b.second_view())` separates disjoint field
    //    sub-views of two `*Pair` parameters that MAY alias the same `Pair`
    //    allocation (`update_subview(p.ref, p.ref)`). `extract_separated_param_pairs`
    //    must NOT collapse arbitrary 1-arg calls to their pointer parameter slots
    //    and must NOT emit LLVM `noalias` on `a` or `b`.
    // 2. A pure `bool` `spec fn` (without `MemoryView`/`MemoryEffect` types) in
    //    `requires` / `asserts` must be erased cleanly before LLVM IR emission.
    let source = r#"
        struct Pair {
            first: i32,
            second: i32,

            pub spec fn first_view(*self) -> MemoryView {
                self.first
            }

            pub spec fn second_view(*self) -> MemoryView {
                self.second
            }
        }

        pub spec fn pure_bool_spec_ok(x: i32) -> bool {
            let y = x;
            y >= 0
        }

        pub trait PureBoolSpecTrait {
            spec fn is_always_valid(*self) -> bool;
        }

        impl PureBoolSpecTrait for Pair {
            spec fn is_always_valid(*self) -> bool {
                true
            }
        }

        pub fn update_subview(a: *Pair, b: *Pair) -> i32
        where
            requires:disjoint_fields separated(a.first_view(), b.second_view()),
            outcomes read(b.second_view()) and modify(a.first_view())
        {
            a.first.* = a.first.* + b.second.*;
            a.first.*
        }

        pub fn with_pure_bool_spec(x: i32, p: *Pair) -> i32
        where
            requires pure_bool_spec_ok(x),
            outcomes read(p)
        {
            asserts pure_bool_spec_ok(x);
            asserts p.as(PureBoolSpecTrait).is_always_valid();
            x + 1
        }

        fn run() -> i32 {
            var p = Pair { first: 10, second: 32 };
            let r1 = update_subview(p.ref, p.ref);
            let r2 = with_pure_bool_spec(5, p.ref);
            r1 + r2
        }
    "#;

    let case = Case::new(source);
    let ir_o0 = case
        .emit_llvm("0")
        .expect("LLVM IR emission at -O0 should succeed");

    // Pure bool spec fn and sub-view spec fns must all be erased cleanly.
    for forbidden in [
        "pure_bool_spec_ok",
        "is_always_valid",
        "first_view",
        "second_view",
        "MemoryView",
        "MemoryEffect",
        "separated",
    ] {
        assert!(
            !ir_o0.contains(forbidden),
            "spec-only symbol `{forbidden}` leaked into emitted LLVM IR:\n{ir_o0}"
        );
    }

    // `update_subview` has two pointer parameters (`*Pair, *Pair`) that legally
    // alias in `update_subview(p.ref, p.ref)` — NEITHER may carry LLVM `noalias`.
    let two_ptr_defines: Vec<&str> = ir_o0
        .lines()
        .filter(|line| {
            (line.starts_with("define internal i32 @flurry_")
                || line.starts_with("define internal { i32, ptr } @flurry_"))
                && line.split_once('(').is_some_and(|(_, params)| {
                    params.contains("%arg0")
                        && params.contains("%arg1")
                        && params.matches("ptr ").count() >= 2
                })
        })
        .collect();
    assert_eq!(
        two_ptr_defines.len(),
        1,
        "expected exactly 1 two-pointer definition (`update_subview`) in:\n{ir_o0}"
    );
    assert!(
        !two_ptr_defines[0].contains("noalias"),
        "field sub-view separation MUST NOT emit LLVM `noalias` on enclosing `*Pair` params:\n{}",
        two_ptr_defines[0]
    );

    // Build and execute cleanly at both -O0 and -O2.
    for opt in ["0", "2"] {
        let build = case.build(opt);
        assert!(
            build.status.success(),
            "build (-O{opt}) failed:\nstderr: {}",
            String::from_utf8_lossy(&build.stderr)
        );
        let run = case.run();
        assert!(run.status.success());
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            "(signed-integer 48)"
        );
    }
}

#[test]
fn act_p0_02_two_graph_and_contracts_soundness() {
    // 1. Unannotated `pub fn` taking `*Vec<i32>` must conservatively invalidate
    //    previously borrowed container element views (`E7302`).
    let unannotated_vec_kill = Case::new(
        r#"
        use std.collections.Vec;
        use std.mem.AllocErr;

        pub fn unannotated_mutate(v: *Vec<i32>) -> !AllocErr void {
            v.push(99)!;
        }

        fn bad_unannotated_uaf() -> !AllocErr usize {
            var v = Vec<i32>.new();
            v.ref.push(1)!;
            let old_slice = v.ref.as_slice();
            unannotated_mutate(v.ref)!;
            old_slice.len()
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_uaf = unannotated_vec_kill.check_err();
    assert!(
        err_uaf.contains("E7302"),
        "expected E7302 when using Vec slice view after unannotated pub fn(*Vec) call, got:\n{err_uaf}"
    );

    // 2. Trait impl omitting `outcomes` whose body exceeds trait `outcomes`
    //    must be rejected (`E7301` when inherited or `E7308` on contract check),
    //    and a conditional impl `outcomes` exceeding trait `outcomes` must be
    //    rejected with `E7308`.
    let omitted_impl_outcomes = Case::new(
        r#"
        struct Cell {
            v: i32,
        }

        pub trait Reader {
            fn peek(*self) -> i32
            where outcomes read(self);
        }

        impl Reader for Cell {
            fn peek(*self) -> i32 {
                self.v.* = 42;
                self.v.*
            }
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_omitted = omitted_impl_outcomes.check_err();
    assert!(
        err_omitted.contains("E7301") || err_omitted.contains("E7308"),
        "expected E7301/E7308 when trait impl omits `outcomes` and mutates beyond trait `read(self)`, got:\n{err_omitted}"
    );

    let conditional_impl_outcomes = Case::new(
        r#"
        struct Cell {
            v: i32,
        }

        pub trait Reader {
            fn peek(*self) -> i32
            where outcomes read(self);
        }

        impl Reader for Cell {
            fn peek(*self) -> i32
            where
                outcomes
                    case:always self.v.* == 0 => modify(self),
                    case:fallback else => read(self),
            {
                self.v.*
            }
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_cond = conditional_impl_outcomes.check_err();
    assert!(
        err_cond.contains("E7308"),
        "expected E7308 when conditional impl `outcomes` exceeds trait `read(self)`, got:\n{err_cond}"
    );

    // 3. Dangling view used inside a closure body must be caught (`E7302`).
    let closure_body_uaf = Case::new(
        r#"
        use std.collections.Vec;
        use std.mem.AllocErr;

        fn bad_closure_uaf() -> !AllocErr usize {
            var v = Vec<i32>.new();
            v.ref.push(7)!;
            let old_slice = v.ref.as_slice();
            v.ref.push(8)!;
            let f = || old_slice.len();
            let _ = f;
            0usize
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_closure = closure_body_uaf.check_err();
    assert!(
        err_closure.contains("E7302"),
        "expected E7302 for dangling view used inside closure body, got:\n{err_closure}"
    );

    // 4. Loop that kills container heap across backedge must invalidate
    //    a pre-loop view read on the next iteration (`E7302`).
    let loop_backedge_uaf = Case::new(
        r#"
        use std.collections.Vec;
        use std.mem.AllocErr;

        fn bad_loop_uaf(n: i32) -> !AllocErr usize {
            var v = Vec<i32>.new();
            v.ref.push(1)!;
            let old_slice = v.ref.as_slice();
            var i = 0i32;
            var acc = 0usize;
            while i < n {
                acc = acc + old_slice.len();
                v.ref.push(i)!;
                i = i + 1;
            }
            acc
        }
        fn run() -> i32 { 0 }
        "#,
    );
    let err_loop = loop_backedge_uaf.check_err();
    assert!(
        err_loop.contains("E7302"),
        "expected E7302 for pre-loop view invalidated across loop backedge, got:\n{err_loop}"
    );
}

#[test]
fn moved_error_union_temporary_with_drop_read_skips_dead_cleanup_origin_e7101() {
    // Regression for `cleanup_memory.rs::prepare_cleanup_origins`:
    // matching an error-union temporary (`!PoisonErr<Guard> Guard`) where
    // `Guard.drop` performs a read-value access through a borrowed pointer
    // parameter (`*Lock`) must not fail with E7101 after the error arm moves
    // the payload out of the scrutinee temporary.
    let case = Case::new(
        r#"
        use std.sync.{AtomicOrdering, AtomicU32, PoisonErr, WaitTimeoutResult};

        struct Lock {
            state: AtomicU32,
            poisoned: bool,
        }

        struct Guard {
            lock: *Lock,
        }

        impl Lock {
            fn unlock_raw(*self) {
                let _ = self.state.swap(0u32, AtomicOrdering.release);
            }

            fn lock(*self) -> &self !PoisonErr<Guard> Guard {
                let g = Guard { lock: self };
                if self.poisoned.* {
                    return error PoisonErr<Guard>.new(g);
                }
                g
            }
        }

        impl Drop for Guard {
            fn drop(*self) {
                let p = self.lock.*;
                p.unlock_raw();
            }
        }

        pub fn wait_pair(
            m: *Lock,
            flag: bool,
        ) -> &m !PoisonErr<Tuple<Guard, WaitTimeoutResult>> Tuple<Guard, WaitTimeoutResult> {
            let wr = WaitTimeoutResult.new(flag);
            m.lock() match {
                g! => (g, wr),
                error err => error PoisonErr<Tuple<Guard, WaitTimeoutResult>>.new(
                    (err.into_inner(), wr),
                ),
            }
        }

        fn run() -> i32 {
            var lock = Lock {
                state: AtomicU32.new(0u32),
                poisoned: false,
            };
            let _ = wait_pair(lock.ref, true);
            0
        }
        "#,
    );
    let check = case.check();
    assert!(
        check.status.success(),
        "check failed:\nstderr: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    let build = case.build("0");
    assert!(
        build.status.success(),
        "build failed:\nstderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = case.run();
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "(signed-integer 0)"
    );
}
