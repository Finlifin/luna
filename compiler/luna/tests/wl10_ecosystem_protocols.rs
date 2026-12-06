//! End-to-end Wishlist 10 & Tier 2 Ecosystem Protocol integration tests against
//! the real built-in packages (`--sysroot library`):
//! - `WL-10-01`: parameterized `Symbol` traits, shorthand member calls, and
//!   `.as(View)` foreign-type `newtype` adaptation.
//! - `WL-10-02`: `derive Serialize<.json>.use(strategy) for Data;`, plus
//!   compile-fail rejections for orphan `impl` on external types and orphan
//!   `^attrs.derivation.default` on open `Symbol` traits.
//! - `WL-10-04`: runtime-dependent `allocator` env propagation across trait
//!   methods and derived `impl`s, plus distinct allocator identity rejection.
//! - `WL-10-05`: dual-phase `trait` + `pure comptime trait` selection, plus
//!   rejections for comptime `*self` pointers and `dyn ComptimeTrait`.
//! - Tier 1 `std.time`: `Instant`, `SystemTime`, `TimeErr`, `UNIX_EPOCH`, `sleep`.
//! - `program_verification`: `*str` borrowed-parameter text provenance,
//!   unhandled `str`-returning effect requests, and P4 purity for suffixed
//!   literals (`1u8`) & static `str` literals (with negative tests for impure
//!   `comptime fn` callees).
//! - Borrowed `ref <variant>` patterns on non-`Copy` generic enums (`PollState<T>`)
//!   with exact exhaustiveness and preserved `let ref x = p` non-`Copy` checks.
//! - `luna check --sysroot library` without `--build-target`, `package.fl`
//!   dependency discovery, `luna packages check --sysroot library`, and real
//!   `ecosystem/` Tier 2 package verification.
#[path = "support/sysroot_execution.rs"]
#[allow(dead_code)]
mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

use comptime_interpretor::Value;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn library_dir() -> PathBuf {
    workspace_root().join("library")
}

fn temp_dir(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "luna-wl10-{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_luna(args: &[&str], cwd: Option<&Path>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_luna"));
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(args).output().expect("spawn luna")
}

fn compile_native_and_run(prefix: &str, source: &str) -> Output {
    let dir = temp_dir(prefix);
    let src = dir.join("main.fl");
    let bin = dir.join("program");
    fs::write(&src, source).unwrap();
    let lib = library_dir();
    let build = run_luna(
        &[
            "build",
            src.to_str().unwrap(),
            "--entry",
            "run",
            "--output",
            bin.to_str().unwrap(),
            "--opt-level",
            "0",
            "--fuel",
            "10000000",
            "--sysroot",
            lib.to_str().unwrap(),
        ],
        Some(&dir),
    );
    assert!(
        build.status.success(),
        "native build ({prefix}) failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let exec = Command::new(&bin).output().expect("run compiled binary");
    let _ = fs::remove_dir_all(&dir);
    exec
}

#[test]
fn wl10_01_parameterized_symbol_trait_and_newtype_view_adaptation() {
    let source = r#"
        use builtin.{Slice, Symbol, u64, u8}

        pub trait Serialize where format: Symbol {
            fn format_tag(*self) -> u64;
        }

        pub newtype JsonBytes = Slice<u8>;

        impl Serialize<.json> for JsonBytes {
            fn format_tag(*self) -> u64 {
                101u64
            }
        }

        impl Serialize<.cbor> for JsonBytes {
            fn format_tag(*self) -> u64 {
                202u64
            }
        }

        fn inspect_view(bytes: Slice<u8>.as(JsonBytes)) -> u64 {
            bytes.format_tag<.json>() + bytes.format_tag<.cbor>()
        }

        pub fn run() -> u64 {
            let empty: Slice<u8> = Slice<u8>.empty();
            inspect_view(empty)
        }
    "#;
    assert_eq!(support::run(source), Value::UnsignedInteger(303));
}

#[test]
fn wl10_02_derive_symbol_trait_use_strategy_and_orphan_rejections() {
    let dir = temp_dir("wl10-02");
    let lib = library_dir();
    let lib_str = lib.to_str().unwrap();

    // 1. Positive: Tier 2 `serialization` + Tier 3 `json_lib` explicit strategy
    //    + user `app` using `derive Serialize<.json>.use(json_lib.without_allocation) for Data;`.
    let ser_fl = dir.join("serialization.fl");
    let json_fl = dir.join("json_lib.fl");
    let app_fl = dir.join("app.fl");

    fs::write(
        &ser_fl,
        r#"
            use builtin.{Symbol, u64}

            pub trait Serialize where format: Symbol {
                fn wire_code(*self) -> u64;
            }
        "#,
    )
    .unwrap();
    fs::write(
        &json_fl,
        r#"
            use builtin.u64;
            use serialization.Serialize;

            pub derive fn without_allocation for Serialize<.json> {
                fn wire_code(*self) -> u64 {
                    77u64
                }
            }
        "#,
    )
    .unwrap();
    fs::write(
        &app_fl,
        r#"
            use builtin.u64;
            use json_lib;
            use serialization.Serialize;

            pub struct Data {
                id: u64,
            }

            derive Serialize<.json>.use(json_lib.without_allocation) for Data;

            pub fn run() -> u64 {
                let d = Data { id: 9u64 }
                d.ref.wire_code<.json>()
            }
        "#,
    )
    .unwrap();

    let ok = run_luna(
        &[
            "packages",
            "check",
            "--sysroot",
            lib_str,
            "--no-cache",
            "--package",
            "1",
            "101",
            "app",
            app_fl.to_str().unwrap(),
            "--package",
            "2",
            "202",
            "serialization",
            ser_fl.to_str().unwrap(),
            "--package",
            "3",
            "303",
            "json_lib",
            json_fl.to_str().unwrap(),
            "--dependency",
            "3",
            "serialization",
            "2",
            "--dependency",
            "1",
            "serialization",
            "2",
            "--dependency",
            "1",
            "json_lib",
            "3",
            "--primary",
            "1",
        ],
        Some(&dir),
    );
    assert!(
        ok.status.success(),
        "valid cross-package derive .use() failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );

    // 2. Negative A: orphan `impl serialization.Serialize<.json> for Slice<u8>` in Tier 3 `json_lib`.
    let orphan_impl_fl = dir.join("orphan_impl.fl");
    fs::write(
        &orphan_impl_fl,
        r#"
            use builtin.{Slice, u64, u8}
            use serialization.Serialize;

            impl Serialize<.json> for Slice<u8> {
                fn wire_code(*self) -> u64 {
                    0u64
                }
            }
        "#,
    )
    .unwrap();
    let orphan_impl = run_luna(
        &[
            "packages",
            "check",
            "--sysroot",
            lib_str,
            "--no-cache",
            "--package",
            "1",
            "101",
            "json_lib",
            orphan_impl_fl.to_str().unwrap(),
            "--package",
            "2",
            "202",
            "serialization",
            ser_fl.to_str().unwrap(),
            "--dependency",
            "1",
            "serialization",
            "2",
            "--primary",
            "1",
        ],
        Some(&dir),
    );
    assert!(
        !orphan_impl.status.success(),
        "orphan impl on foreign Serialize<.json> for Slice<u8> must be rejected"
    );
    let orphan_stderr = String::from_utf8_lossy(&orphan_impl.stderr);
    assert!(
        orphan_stderr.contains("orphan") || orphan_stderr.contains("ownership"),
        "expected orphan/ownership diagnostic, got:\n{orphan_stderr}"
    );

    // 3. Negative B: orphan `^attrs.derivation.default` on foreign open `Symbol` trait `Serialize<.json>`.
    let orphan_default_fl = dir.join("orphan_default.fl");
    fs::write(
        &orphan_default_fl,
        r#"
            use builtin.u64;
            use serialization.Serialize;

            ^attrs.derivation.default
            pub derive fn hijack_json for Serialize<.json> {
                fn wire_code(*self) -> u64 {
                    1u64
                }
            }
        "#,
    )
    .unwrap();
    let orphan_default = run_luna(
        &[
            "packages",
            "check",
            "--sysroot",
            lib_str,
            "--no-cache",
            "--package",
            "1",
            "101",
            "json_lib",
            orphan_default_fl.to_str().unwrap(),
            "--package",
            "2",
            "202",
            "serialization",
            ser_fl.to_str().unwrap(),
            "--dependency",
            "1",
            "serialization",
            "2",
            "--primary",
            "1",
        ],
        Some(&dir),
    );
    assert!(
        !orphan_default.status.success(),
        "orphan ^attrs.derivation.default on external Serialize<.json> must be rejected"
    );
    let default_stderr = String::from_utf8_lossy(&orphan_default.stderr);
    assert!(
        default_stderr.contains("default derivation strategy") || default_stderr.contains("orphan"),
        "expected default derivation strategy ownership diagnostic, got:\n{default_stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wl10_04_allocator_env_propagation_and_identity_isolation() {
    let positive = r#"
        use builtin.{Symbol, Type, u64, u8}
        use std.collections.Vec;
        use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout, RawBlock, ReallocErr}

        struct LocalAlloc {
            tag: u64,
        }

        impl Allocator for LocalAlloc {
            fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
                DefaultAllocator.default.as(Allocator).allocate(layout)
            }

            fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
                DefaultAllocator.default.as(Allocator).allocate_zeroed(layout)
            }

            unsafe fn deallocate(*self, block: RawBlock) {
                DefaultAllocator.default.as(Allocator).deallocate(block);
            }

            unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !ReallocErr RawBlock {
                DefaultAllocator.default.as(Allocator).reallocate(block, new_layout)
            }
        }

        pub trait Serialize where format: Symbol {
            fn encode_len(*self) -> u64;
            fn make_buf(*self) -> !AllocErr Vec<u8, .A = A, .allocator = allocator>
            where
                .A: Type = DefaultAllocator,
                requires A :- Allocator,
                quote .allocator: lift *A = DefaultAllocator.default;
        }

        pub struct Packet
        where
            .A: Type = DefaultAllocator,
            requires A :- Allocator,
            quote .allocator: lift *A = DefaultAllocator.default,
        {
            bytes: Vec<u8, .A = A, .allocator = allocator>,
        }

        pub derive fn packet_json for Serialize<.json> {
            fn encode_len(*self) -> u64 {
                self.bytes.len().as(u64)
            }

            fn make_buf(*self) -> !AllocErr Vec<u8, .A = A, .allocator = allocator>
            where
                .A: Type = DefaultAllocator,
                requires A :- Allocator,
                quote .allocator: lift *A = DefaultAllocator.default,
            {
                Vec<u8, .A = A, .allocator = allocator>.new()
            }
        }

        derive Serialize<.json>.use(packet_json) for Packet<.A = A, .allocator = alloc>
        where
            A: Type,
            requires A :- Allocator,
            quote alloc: lift *A;

        pub fn run() -> u8 {
            let local = LocalAlloc { tag: 1u64 }
            let pkt = Packet<.A = LocalAlloc, .allocator = local.ref> {
                bytes: Vec<u8, .A = LocalAlloc, .allocator = local.ref>.new(),
            }
            let n = pkt.ref.encode_len<.json>();
            let out = pkt.ref.as(Serialize<.json>).make_buf<.A = LocalAlloc, .allocator = local.ref>()! {
                catch _ => return 99u8,
            }
            if n + out.len().as(u64) == 0u64 {
                0u8
            } else {
                1u8
            }
        }
    "#;
    let exec = compile_native_and_run("wl10-04-alloc", positive);
    assert_eq!(exec.status.code(), Some(0), "native exec failed: {exec:?}");

    // Negative: distinct runtime allocator instances must not unify in type identity.
    let mismatched = r#"
        use builtin.u8;
        use std.collections.Vec;
        use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout, RawBlock, ReallocErr}

        struct LocalAlloc {
            tag: u64,
        }

        impl Allocator for LocalAlloc {
            fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
                DefaultAllocator.default.as(Allocator).allocate(layout)
            }

            fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
                DefaultAllocator.default.as(Allocator).allocate_zeroed(layout)
            }

            unsafe fn deallocate(*self, block: RawBlock) {
                DefaultAllocator.default.as(Allocator).deallocate(block);
            }

            unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !ReallocErr RawBlock {
                DefaultAllocator.default.as(Allocator).reallocate(block, new_layout)
            }
        }

        pub fn bad() {
            let a1 = LocalAlloc { tag: 1u64 }
            let a2 = LocalAlloc { tag: 2u64 }
            let v1 = Vec<u8, .A = LocalAlloc, .allocator = a1.ref>.new();
            let v2: Vec<u8, .A = LocalAlloc, .allocator = a2.ref> = v1;
            let _ = v2;
        }
    "#;
    assert!(
        support::compile(mismatched).is_err(),
        "mismatched runtime allocator identities must be rejected"
    );
}

#[test]
fn wl10_05_dual_phase_pure_comptime_trait_selection_and_rejections() {
    let source = r#"
        use builtin.{Symbol, u64}

        pub trait Serialize where format: Symbol {
            fn serialize(*self) -> u64;
        }

        pub pure comptime trait ComptimeSerialize where format: Symbol {
            comptime fn serialize(self) -> u64;
        }

        pub struct Item {
            value: u64,
        }

        impl Serialize<.json> for Item {
            fn serialize(*self) -> u64 {
                self.value.* + 10u64
            }
        }

        comptime impl ComptimeSerialize<.json> for Item {
            comptime fn serialize(self) -> u64 {
                self.value + 100u64
            }
        }

        pub comptime fn ct_run() -> u64 {
            let item = Item { value: 5u64 }
            item.serialize<.json>()
        }

        pub fn run() -> u64 {
            let item = Item { value: 5u64 }
            item.ref.serialize<.json>()
        }
    "#;
    assert_eq!(
        support::invoke(source, "ct_run").unwrap(),
        Value::UnsignedInteger(105)
    );
    assert_eq!(support::run(source), Value::UnsignedInteger(15));

    // Negative A: `pure comptime trait` cannot use `*self` pointer receiver.
    let bad_ptr = r#"
        use builtin.{Symbol, u64}

        pub pure comptime trait BadComptime where format: Symbol {
            comptime fn serialize(*self) -> u64;
        }
    "#;
    assert!(
        support::compile(bad_ptr).is_err(),
        "pure comptime trait with *self pointer must be rejected"
    );

    // Negative B: `pure comptime trait` cannot form runtime `dyn Trait`.
    let bad_dyn = r#"
        use builtin.{Symbol, u64}

        pub pure comptime trait ComptimeOnly where format: Symbol {
            comptime fn serialize(self) -> u64;
        }

        pub fn bad(x: *dyn ComptimeOnly<.json>) -> u64 {
            let _ = x;
            0u64
        }
    "#;
    let err = support::compile(bad_dyn).unwrap_err();
    assert!(
        err.contains("pure comptime trait cannot form a runtime dyn Trait"),
        "expected dyn comptime trait error, got:\n{err}"
    );
}

#[test]
fn wl10_std_time_instant_system_time_and_time_err_e2e() {
    let source = r#"
        use builtin.{bool, u64, u8}
        use std.time.{Duration, Instant, SystemTime, TimeErr, UNIX_EPOCH, sleep}

        pub fn run() -> u8 {
            let t0 = Instant.now();
            let step = Duration.from_nanos(100u64);
            let t1 = t0.checked_add(step) match {
                next? => next,
                null => return 1u8,
            }
            let diff = t1.checked_duration_since(t0) match {
                d? => d,
                null => return 2u8,
            }
            let back = t1.checked_sub(step) match {
                prev? => prev,
                null => return 3u8,
            }
            let epoch = UNIX_EPOCH;
            let sys_epoch = SystemTime.UNIX_EPOCH;
            let epoch_ok = epoch.eq(sys_epoch.ref);
            let now = SystemTime.now();
            let since_epoch = now.duration_since(UNIX_EPOCH)! {
                catch _ => return 4u8,
            }
            let non_monotonic = UNIX_EPOCH.duration_since(now) match {
                error TimeErr.NonMonotonic(_) => Duration.from_nanos(0u64),
                _ => return 5u8,
            }
            let _elapsed = t0.elapsed();
            sleep(Duration.from_nanos(0u64));
            if diff.as_nanos() == 100u128
                and back.eq(t0.ref)
                and epoch_ok
                and since_epoch.as_nanos() >= 0u128
                and non_monotonic.as_nanos() == 0u128
            {
                0u8
            } else {
                6u8
            }
        }
    "#;
    let exec = compile_native_and_run("wl10-std-time", source);
    assert_eq!(exec.status.code(), Some(0), "native exec failed: {exec:?}");
}

#[test]
fn wl10_program_verification_text_provenance_and_purity_fixes() {
    let positive = r#"
        use builtin.{Clone, Copy, Eq, bool, str, u8}

        pub enum MsgErr {
            Empty,
            Custom(str),
        }

        impl Clone for MsgErr {
            spec fn clone_view(*self) -> builtin.MemoryView {
                self.* match {
                    .Empty => builtin.empty_view(),
                    .Custom(msg) => msg,
                }
            }

            fn clone(*self) -> Self {
                self.* match {
                    .Empty => .Empty,
                    .Custom(msg) => .Custom(msg),
                }
            }
        }

        impl Copy for MsgErr {}

        impl Eq for MsgErr {
            fn eq(*self, other: *Self) -> bool {
                self.* match {
                    .Empty => other.* match {
                        .Empty => true,
                        _ => false,
                    },
                    .Custom(a) => other.* match {
                        .Custom(b) => a == b,
                        _ => false,
                    },
                }
            }
        }

        pub effect config_get(key: str) -> ?str;

        pub fn fetch_or_default(key: str, fallback: str) -> #config_get &fallback str {
            config_get(key)# match {
                value? => value,
                null => fallback,
            }
        }

        pub pure fn rank_byte(flag: bool) -> u8 {
            if flag { 1u8 } else { 0u8 }
        }

        pub pure fn rank_label(flag: bool) -> str {
            if flag { "ONE" } else { "ZERO" }
        }

        pub fn run() -> u8 {
            let a = MsgErr.Custom("ok");
            let b = a.clone();
            if a.eq(b.ref)
                and rank_byte(true) == 1u8
                and rank_label(true) == "ONE"
            {
                0u8
            } else {
                1u8
            }
        }
    "#;
    assert!(
        support::compile(positive).is_ok(),
        "unhandled text effect + *str Clone/Eq + pure 1u8/str must check cleanly: {:?}",
        support::compile(positive).err()
    );
    let exec = compile_native_and_run("wl10-text-purity", positive);
    assert_eq!(exec.status.code(), Some(0), "native exec failed: {exec:?}");

    // Negative A: handled text effect arm transmitting `str` must remain fail-closed
    // under full `luna check --sysroot library` text-region verification.
    let dir = temp_dir("wl10-text-purity-neg");
    let lib = library_dir();
    let lib_str = lib.to_str().unwrap();
    let handled_fl = dir.join("handled_text_effect.fl");
    fs::write(
        &handled_fl,
        r#"
            use builtin.str;
            pub effect config_get(key: str) -> ?str;
            pub fn bad() -> str {
                config_get("k")# {
                    config_get(_k) => "v",
                } match {
                    v? => v,
                    null => "fallback",
                }
            }
        "#,
    )
    .unwrap();
    let handled_out = run_luna(
        &[
            "check",
            handled_fl.to_str().unwrap(),
            "--sysroot",
            lib_str,
            "--no-cache",
        ],
        Some(&dir),
    );
    assert!(
        !handled_out.status.success(),
        "handled text effect transmitting str must fail closed"
    );
    let err = String::from_utf8_lossy(&handled_out.stderr);
    assert!(
        err.contains("text effect handler cannot transmit text or callables"),
        "expected fail-closed text handler diagnostic, got:\n{err}"
    );

    // Negative B: runtime `pure fn` calling a non-`pure` `comptime fn` via staged wrapper must fail P4.
    let impure_fl = dir.join("impure_comptime.fl");
    fs::write(
        &impure_fl,
        r#"
            use builtin.u8;

            comptime fn impure_ct(x: u8) -> u8 { x }

            trait BadLit {
                fn convert(comptime x: u8) -> u8;
            }

            impl BadLit for u8 {
                fn convert(comptime x: u8) -> u8 {
                    impure_ct(x)
                }
            }

            pub pure fn bad() -> u8 {
                u8.as(BadLit).convert(1u8)
            }
        "#,
    )
    .unwrap();
    let impure_out = run_luna(
        &[
            "check",
            impure_fl.to_str().unwrap(),
            "--sysroot",
            lib_str,
            "--no-cache",
        ],
        Some(&dir),
    );
    let _ = fs::remove_dir_all(&dir);
    assert!(
        !impure_out.status.success(),
        "runtime pure fn calling non-pure comptime fn must be rejected by P4"
    );
    let err = String::from_utf8_lossy(&impure_out.stderr);
    assert!(
        err.contains("lacks P4 evidence"),
        "expected P4 rejection for non-pure comptime callee, got:\n{err}"
    );
}

#[test]
fn wl10_borrowed_ref_enum_pattern_positive_and_negative() {
    // Positive: `ref <variant>` on pointer to non-Copy generic enum.
    let positive = r#"
        use builtin.{Drop, bool, u64, u8}

        pub struct OwnedToken {
            value: u64,
        }

        impl Drop for OwnedToken {
            fn drop(*self) {}
        }

        pub enum PollState where T {
            ready(T),
            pending,
        }

        impl PollState<T> where T {
            pub fn is_ready(*self) -> bool {
                self match {
                    ref .ready(_) => true,
                    ref .pending => false,
                }
            }
        }

        pub fn run() -> u8 {
            let a = PollState<OwnedToken>.ready(OwnedToken { value: 42u64 });
            let b = PollState<OwnedToken>.pending;
            if a.ref.is_ready() and not b.ref.is_ready() {
                0u8
            } else {
                1u8
            }
        }
    "#;
    assert!(
        support::compile(positive).is_ok(),
        "borrowed ref enum match must compile cleanly: {:?}",
        support::compile(positive).err()
    );
    let exec = compile_native_and_run("borrowed-ref-enum-native", positive);
    assert_eq!(exec.status.code(), Some(0), "native exec failed: {exec:?}");

    // Negative A: omitting a variant in `ref` enum match must fail exhaustiveness.
    let non_exhaustive = r#"
        use builtin.{Drop, bool, u64, u8}

        pub struct OwnedToken {
            value: u64,
        }

        impl Drop for OwnedToken {
            fn drop(*self) {}
        }

        pub enum PollState where T {
            ready(T),
            pending,
        }

        pub fn bad(state: *PollState<OwnedToken>) -> bool {
            state match {
                ref .ready(_) => true,
            }
        }
    "#;
    let err = support::compile(non_exhaustive).unwrap_err();
    assert!(
        err.contains("non-exhaustive") || err.contains("exhaustive"),
        "expected non-exhaustive match error, got:\n{err}"
    );

    // Negative B: plain `let ref x = p;` on non-Copy pointer must remain rejected.
    let bad_let_ref = r#"
        use builtin.{Drop, u64}

        pub struct OwnedToken {
            value: u64,
        }

        impl Drop for OwnedToken {
            fn drop(*self) {}
        }

        pub fn bad(p: *OwnedToken) -> u64 {
            let ref x = p;
            x.value
        }
    "#;
    assert!(
        support::compile(bad_let_ref).is_err(),
        "plain `let ref x = p` on non-Copy pointer must remain rejected"
    );
}

#[test]
fn wl10_cli_package_fl_dependency_resolution_and_sysroot_without_target() {
    let dir = temp_dir("pkg-deps");
    let lib = library_dir();
    let lib_str = lib.to_str().unwrap();

    // Two-package layout matching `ecosystem/` `package.fl` conventions.
    let dep_src = dir.join("alpha/src");
    let app_src = dir.join("beta/src");
    fs::create_dir_all(&dep_src).unwrap();
    fs::create_dir_all(&app_src).unwrap();

    fs::write(
        dir.join("alpha/package.fl"),
        r#"
            pub const PACKAGE = {
                name: "alpha",
                entry: "src/lib.fl",
            }
        "#,
    )
    .unwrap();
    fs::write(
        dep_src.join("lib.fl"),
        r#"
            use builtin.u64;
            pub pure fn answer() -> u64 { 42u64 }
        "#,
    )
    .unwrap();

    fs::write(
        dir.join("beta/package.fl"),
        r#"
            pub const PACKAGE = {
                namespace: "lang.flurry",
                name: "beta",
                version: "0.1.0",
                entry: "src/lib.fl",
                implicit_prelude: false,
                description: "Test package depending on alpha",
                dependencies: {
                    alpha: {
                        namespace: "lang.flurry",
                        version: "0.1.0",
                        path: "../alpha",
                    },
                },
            }
        "#,
    )
    .unwrap();
    fs::write(
        app_src.join("lib.fl"),
        r#"
            use alpha.answer;
            use builtin.u64;

            pub pure fn check_dep() -> u64 {
                answer()
            }
        "#,
    )
    .unwrap();

    // Run `luna check` WITHOUT `--build-target`: both host target fallback and
    // `package.fl` dependency discovery must succeed seamlessly.
    let out = run_luna(
        &[
            "check",
            app_src.join("lib.fl").to_str().unwrap(),
            "--sysroot",
            lib_str,
            "--no-cache",
        ],
        Some(&dir),
    );
    assert!(
        out.status.success(),
        "luna check with package.fl dependency resolution failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wl10_ecosystem_tier2_packages_check_with_sysroot_no_build_target() {
    let root = workspace_root();
    let lib = library_dir();
    let lib_str = lib.to_str().unwrap();

    // All Tier 2 packages currently unblocked by WL-10 compiler & Tier 1 std fixes
    // (14/27, up from 5/27 baseline; verified WITHOUT `--build-target`).
    let expected_passing = [
        "cli",
        "compression",
        "config",
        "database",
        "datetime",
        "encoding",
        "ffi_bridge",
        "numerics",
        "schema",
        "serialization",
        "telemetry",
        "unicode_protocol",
        "validation",
        "wire",
    ];
    for pkg in expected_passing {
        let entry = root.join("ecosystem").join(pkg).join("src/lib.fl");
        let out = run_luna(
            &["check", entry.to_str().unwrap(), "--sysroot", lib_str],
            Some(&root),
        );
        assert!(
            out.status.success(),
            "ecosystem/{pkg} failed `luna check --sysroot library`:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
