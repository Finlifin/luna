//! Integration tests verifying certified purity and memory behavior attributes
//! emitted to LLVM 23.1.4 IR (`memory(...)`, `willreturn`, `nounwind`,
//! `speculatable`, `nosync`, `nofree`, pointer parameter attributes, and
//! indirect callsite attributes) under `-O0` and `-O3` native execution.
use luna::host::{OptimizationLevel, Toolchain};
use std::fs;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct NativeCase(PathBuf);

impl NativeCase {
    fn new(source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-behavior-attrs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("main.fl"), source).unwrap();
        Self(path)
    }

    fn sysroot() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }

    fn emit_llvm(&self) -> Result<String, String> {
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
                "0",
                "--fuel",
                "10000000",
                "--sysroot",
            ])
            .arg(Self::sysroot())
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

impl Drop for NativeCase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn attribute_group_for<'a>(ir: &'a str, define_line: &str) -> Option<&'a str> {
    let group = define_line
        .split('#')
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())?;
    let prefix = format!("attributes #{group} = {{ ");
    ir.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(|rest| rest.strip_suffix(" }"))
}

fn contains_all_tokens(text: &str, required: &[&str]) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    required.iter().all(|needle| tokens.contains(needle))
}

fn contains_any_token(text: &str, forbidden: &[&str]) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    forbidden.iter().any(|needle| tokens.contains(needle))
}

#[test]
fn p5_total_pure_and_p4_loop_enforce_termination_boundary_through_llvm_o3() {
    let source = r#"
        fn total_mix(a: u32, b: u32) -> u32 {
            builtin.math.saturating_add(a, b)
        }

        fn loop_pure(n: u32) -> u32 {
            var i: u32 = 0;
            var acc: u32 = 0;
            while i < n {
                acc = builtin.math.saturating_add(acc, i);
                i = builtin.math.saturating_add(i, 1);
            }
            acc
        }

        fn run() -> u32 {
            var sum: u32 = 0;
            var k: u32 = 0;
            while k < 4 {
                sum = builtin.math.saturating_add(sum, total_mix(10, 20));
                k = builtin.math.saturating_add(k, 1);
            }
            builtin.math.saturating_add(sum, loop_pure(4))
        }
    "#;

    let case = NativeCase::new(source);
    let ir = case.emit_llvm().unwrap();

    // Check both P5 (speculatable + willreturn + memory(none)) and P4 (no willreturn/speculatable) attribute groups exist.
    let p5_group_present = ir.lines().any(|line| {
        line.starts_with("attributes #")
            && contains_all_tokens(
                line,
                &[
                    "nounwind",
                    "willreturn",
                    "nosync",
                    "nofree",
                    "memory(none)",
                    "speculatable",
                ],
            )
    });
    assert!(
        p5_group_present,
        "expected P5 speculatable attribute group in IR:\n{ir}"
    );
    let p4_group_present = ir.lines().any(|line| {
        line.starts_with("attributes #")
            && contains_all_tokens(line, &["nounwind", "nosync", "nofree", "memory(none)"])
            && !contains_any_token(line, &["willreturn", "speculatable"])
    });
    assert!(
        p4_group_present,
        "expected P4 non-terminating group without willreturn/speculatable:\n{ir}"
    );

    let optimized = Toolchain {
        optimization: OptimizationLevel::O3,
        ..Toolchain::default()
    }
    .optimized_ir(&ir)
    .unwrap();
    assert!(!optimized.is_empty());

    for opt in ["0", "3"] {
        assert_success(&case.build(opt));
        let out = case.run();
        assert_success(&out);
        assert_eq!(out.stdout, b"(unsigned-integer 126)\n");
    }
}

#[test]
fn guarded_traps_and_preconditions_forbid_memory_none_and_speculative_hoisting() {
    let source = r#"
        fn checked_div(a: u32, b: u32) -> u32
            where requires b != 0
        {
            a / b
        }

        fn guarded_div(flag: bool, d: u32) -> u32 {
            if flag and d != 0 {
                checked_div(100, d)
            } else {
                77
            }
        }

        fn run() -> u32 {
            guarded_div(false, 0)
        }
    "#;

    let case = NativeCase::new(source);
    let ir = case.emit_llvm().unwrap();
    let mut defines = std::collections::BTreeMap::<String, (String, String)>::new();
    let mut current_fn: Option<(String, String, String)> = None;
    for line in ir.lines() {
        if line.starts_with("define ") {
            if let Some(at_pos) = line.find('@')
                && let Some(paren_pos) = line[at_pos + 1..].find('(')
            {
                let name = line[at_pos + 1..at_pos + 1 + paren_pos].to_string();
                current_fn = Some((name, line.to_string(), String::new()));
            }
        } else if let Some((name, header, mut body)) = current_fn.take() {
            if line == "}" {
                defines.insert(name, (header, body));
            } else {
                body.push_str(line);
                body.push('\n');
                current_fn = Some((name, header, body));
            }
        }
    }
    let mut visited = std::collections::BTreeSet::new();
    let mut queue = std::collections::VecDeque::from([String::from("flurry_entry")]);
    while let Some(name) = queue.pop_front() {
        if !visited.insert(name.clone()) {
            continue;
        }
        if let Some((_, body)) = defines.get(&name) {
            let mut rest = body.as_str();
            while let Some(pos) = rest.find("@flurry_") {
                rest = &rest[pos + 1..];
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                if rest[end..].starts_with('(') {
                    queue.push_back(rest[..end].to_string());
                }
            }
        }
    }
    let checked_flurry_fns = visited
        .iter()
        .filter(|name| {
            name.starts_with("flurry_")
                && name.as_str() != "flurry_entry"
                && !name.starts_with("flurry_task_")
                && !name.starts_with("flurry_output_")
        })
        .count();
    assert!(
        checked_flurry_fns >= 3,
        "expected run -> guarded_div -> checked_div call chain in IR:\n{ir}"
    );
    for name in &visited {
        if let Some((header, _)) = defines.get(name)
            && let Some(group) = attribute_group_for(&ir, header)
        {
            assert!(
                !contains_any_token(group, &["memory(none)", "speculatable"]),
                "trapping precondition call chain must not get memory(none)/speculatable on `{header}`:\n{ir}"
            );
        }
    }

    let optimized = Toolchain {
        optimization: OptimizationLevel::O3,
        ..Toolchain::default()
    }
    .optimized_ir(&ir)
    .unwrap();
    assert!(!optimized.is_empty());

    for opt in ["0", "3"] {
        assert_success(&case.build(opt));
        let out = case.run();
        assert_success(&out);
        assert_eq!(out.stdout, b"(unsigned-integer 77)\n");
    }
}

#[test]
fn pointer_params_indirect_callsites_and_dealloc_attributes_pass_llvm23_opt_o3() {
    let pointer_source = r#"
        fn read_word(p: *u32) -> u32 {
            p.*
        }

        fn write_word(p: *u32, value: u32) {
            p.* = value;
        }

        fn is_even_low_bit(x: u32) -> bool {
            builtin.math.bit_and(x, 1) == 0
        }

        fn run() -> u32 {
            var slot: u32 = 10;
            write_word(slot.ref, 42);
            let cb: fn(u32) -> bool = is_even_low_bit;
            let loaded = read_word(slot.ref);
            if cb(loaded) {
                loaded
            } else {
                0
            }
        }
    "#;

    let case = NativeCase::new(pointer_source);
    let ir = case.emit_llvm().unwrap();
    let has_readonly_ptr_param = ir.lines().any(|line| {
        line.starts_with("define internal i32 @flurry_")
            && line.contains("ptr ")
            && line.contains("readonly")
            && line.contains("noalias")
            && line.contains("captures(none)")
            && line.contains("nonnull")
    });
    assert!(
        has_readonly_ptr_param,
        "expected readonly noalias captures(none) nonnull ptr param for read_word:\n{ir}"
    );
    let has_write_ptr_param = ir.lines().any(|line| {
        line.starts_with("define internal void @flurry_")
            && line.contains("ptr ")
            && !line.contains("readonly")
            && line.contains("noalias")
            && line.contains("captures(none)")
            && line.contains("nonnull")
    });
    assert!(
        has_write_ptr_param,
        "expected non-readonly noalias captures(none) nonnull ptr param for write_word:\n{ir}"
    );
    assert!(
        ir.contains("memory(argmem: read)"),
        "expected memory(argmem: read) for read_word:\n{ir}"
    );
    assert!(
        ir.contains("memory(argmem: readwrite)"),
        "expected memory(argmem: readwrite) for write_word:\n{ir}"
    );
    // Verify indirect callsite in `run` attaches `#<group>`.
    let has_indirect_attr_call = ir
        .lines()
        .any(|line| line.contains("call { i1, ptr } %") && line.contains(" #"));
    assert!(
        has_indirect_attr_call,
        "expected indirect callsite attribute group on `cb(loaded)`:\n{ir}"
    );

    let optimized = Toolchain {
        optimization: OptimizationLevel::O3,
        ..Toolchain::default()
    }
    .optimized_ir(&ir)
    .unwrap();
    assert!(!optimized.is_empty());

    for opt in ["0", "3"] {
        assert_success(&case.build(opt));
        let out = case.run();
        assert_success(&out);
        assert_eq!(out.stdout, b"(unsigned-integer 42)\n");
    }

    // Verify `SystemAllocator.deallocate` (`LinuxDealloc`) is never annotated `nofree` or `memory(none)`.
    let dealloc_source = r#"
        use std.mem.{Allocator, Layout, RawBlock, SystemAllocator};

        fn free_block(block: RawBlock) {
            unsafe {
                SystemAllocator.default.as(Allocator).deallocate(block);
            }
        }

        fn run() -> u32 {
            let layout = Layout.new(64, 8) match {
                found? => found,
                null => return 1,
            };
            let block = SystemAllocator.default.as(Allocator).allocate(layout) match {
                b! => b,
                error _ => return 2,
            };
            free_block(block);
            0
        }
    "#;
    let dealloc_case = NativeCase::new(dealloc_source);
    let dealloc_ir = dealloc_case.emit_llvm().unwrap();
    // Neither `@flurry_entry` nor any deallocating helper may carry `nofree` or `memory(none)`.
    let entry_line = dealloc_ir
        .lines()
        .find(|line| line.starts_with("define ") && line.contains("@flurry_entry("))
        .unwrap_or_else(|| panic!("missing @flurry_entry in IR:\n{dealloc_ir}"));
    if let Some(group) = attribute_group_for(&dealloc_ir, entry_line) {
        assert!(
            !contains_any_token(group, &["nofree", "memory(none)"]),
            "entry calling deallocate must not be marked nofree/memory(none):\n{dealloc_ir}"
        );
    }
    assert!(
        !dealloc_ir.split("\ndefine ").skip(1).any(|fn_block| {
            let header = fn_block.lines().next().unwrap_or("");
            let does_dealloc =
                fn_block.contains("munmap") || fn_block.contains("asm sideeffect \"syscall\"");
            does_dealloc
                && attribute_group_for(&dealloc_ir, header)
                    .is_some_and(|g| contains_any_token(g, &["nofree", "memory(none)"]))
        }),
        "function performing dealloc must not be marked nofree/memory(none):\n{dealloc_ir}"
    );
    assert_success(&dealloc_case.build("3"));
    let out = dealloc_case.run();
    assert_success(&out);
    assert_eq!(out.stdout, b"(unsigned-integer 0)\n");
}

#[test]
fn reloaded_pointer_and_unknown_memory_callee_preserve_mutations_under_o3() {
    let source = r#"
        fn overwrite_via_local_ref(p: *u32) {
            var slot = p;
            let r = slot.ref;
            let q = r.*;
            q.* = 99;
        }

        fn trapping_write(p: *u32, x: u32) where requires x < 1000 {
            p.* = x + 1;
        }

        fn write_through_trapping_callee(p: *u32, x: u32) where requires x < 1000 {
            trapping_write(p, x);
        }

        fn run() -> u32 {
            var a: u32 = 1;
            var b: u32 = 10;
            overwrite_via_local_ref(a.ref);
            write_through_trapping_callee(b.ref, 40);
            builtin.math.saturating_add(a, b)
        }
    "#;

    let case = NativeCase::new(source);
    let ir = case.emit_llvm().unwrap();

    // Neither `overwrite_via_local_ref` nor `write_through_trapping_callee` (whose first
    // pointer parameter is written) may attach `readonly` to that `ptr` parameter in LLVM IR.
    let ptr_defines: Vec<&str> = ir
        .lines()
        .filter(|line| line.starts_with("define internal void @flurry_") && line.contains("ptr "))
        .collect();
    assert!(
        ptr_defines.len() >= 3,
        "expected internal pointer-taking helper definitions in IR:\n{ir}"
    );
    for define_line in ptr_defines {
        assert!(
            !define_line.contains("readonly"),
            "written pointer helper must NOT emit `readonly` on ptr param `{define_line}`:\n{ir}"
        );
    }

    for opt in ["0", "3"] {
        assert_success(&case.build(opt));
        let out = case.run();
        assert_success(&out);
        assert_eq!(out.stdout, b"(unsigned-integer 140)\n");
    }
}

#[test]
fn compilation_hint_attributes_emit_llvm_hints_and_reject_invalid_uses() {
    let source = r#"
        ^attrs.compilation.inline_always
        fn hot_add(a: i64, b: i64) -> i64 {
            a + b
        }

        ^attrs.compilation.inline_never
        fn outlined_mul(a: i64, b: i64) -> i64 {
            a * b
        }

        ^attrs.compilation.cold
        fn cold_fallback(x: i64) -> i64 {
            x - 1
        }

        fn run() -> i64 {
            let a = hot_add(3, 4);
            let b = outlined_mul(a, 5);
            if b > 100 {
                cold_fallback(b)
            } else {
                b
            }
        }
    "#;

    let case = NativeCase::new(source);
    let ir = case.emit_llvm().expect("compilation hints IR should emit");
    // `luna dump --emit llvm` runs `default<O0>`, whose `AlwaysInlinerPass` inlines
    // `alwaysinline` internal callees (`hot_add` -> `flurry_2`) directly into `run`
    // while keeping `noinline` (`outlined_mul`) and `cold noinline` (`cold_fallback`)
    // out-of-line with their attribute groups.
    assert!(
        ir.contains("alwaysinline") || !ir.contains("call { i64, ptr } @flurry_2("),
        "expected `hot_add` to carry `alwaysinline` or be always-inlined at O0:\n{ir}"
    );
    assert!(
        ir.lines()
            .any(|l| l.starts_with("attributes #") && l.contains("noinline") && !l.contains("cold")),
        "expected `noinline` attribute group for `outlined_mul` in IR:\n{ir}"
    );
    assert!(
        ir.lines()
            .any(|l| l.starts_with("attributes #") && l.contains("cold") && l.contains("noinline")),
        "expected `cold` + `noinline` attribute group for `cold_fallback` in IR:\n{ir}"
    );
    for opt in ["0", "3"] {
        assert_success(&case.build(opt));
        let out = case.run();
        assert_success(&out);
        assert_eq!(out.stdout, b"(signed-integer 35)\n");
    }

    let conflict_source = r#"
        ^attrs.compilation.inline_always
        ^attrs.compilation.inline_never
        fn contradictory(x: i64) -> i64 { x }
        fn run() -> i64 { contradictory(1) }
    "#;
    let conflict = NativeCase::new(conflict_source);
    let err = conflict
        .emit_llvm()
        .expect_err("contradictory inline_always + inline_never must be rejected");
    assert!(
        err.contains("inline_always") && err.contains("inline_never"),
        "expected diagnostic naming both attributes, got:\n{err}"
    );

    let bad_target_source = r#"
        ^attrs.compilation.inline_always
        struct NotAFunction { x: i64 }
        fn run() -> i64 { 0 }
    "#;
    let bad_target = NativeCase::new(bad_target_source);
    let err = bad_target
        .emit_llvm()
        .expect_err("inline_always on a struct must be rejected");
    assert!(
        err.contains("function"),
        "expected diagnostic mentioning function target, got:\n{err}"
    );
}
