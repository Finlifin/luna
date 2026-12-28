//! End-to-end soundness regression tests for Round 2 fixes:
//! - Issue 0032: LLVM `memory(argmem: ...)` miscompilation on nested pointer derefs
//! - Issue 0033: Multi-level Copy field read drop leak & false E7408
//! - Issue 0045 (Defect A): Temporary rvalue projection & `'tag_name` drop leak / Linear E7409
//! - Issue 0022: Cross-boundary `connect(src, dst)`, effect handler escape & higher-order callback escape
//! - Issue 0023: Runtime-dependent `quote` env use-after-scope, drop-after-scope & bare impl Drop

mod common;

use common::TempDir;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::OptimizationLevel;
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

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

fn check_case(dir: &PathBuf, name: &str, src: &str) -> (usize, String) {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    let rep = check_path_fcu(&path, &sysroot, cache_dir, 2).unwrap();
    (rep.error_count, rep.diagnostics.join("\n"))
}

fn build_and_run_case(dir: &PathBuf, name: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_{opt_level:?}_bin"));
    fs::write(&path, src).unwrap();
    let opts = FcuBuildOptions {
        jobs: 2,
        opt_level,
        ..Default::default()
    };
    build_path_fcu(&path, &sysroot, cache_dir, &bin, opts)
        .unwrap_or_else(|e| panic!("expected `{name}` ({opt_level:?}) to build cleanly, got: {e}"));
    let out = Command::new(&bin).output().unwrap();
    out.status.code().unwrap_or(-1)
}

#[test]
fn issue_0032_nested_pointer_argmem_o0_and_o2() {
    let dir = fresh_temp_dir("issue0032");

    // Repro 1: double pointer write `pp.*.* = 7`.
    let repro1 = r#"fn write_through_double_ptr(pp: **i32) {
    pp.*.* = 7;
}
fn main() -> i32 {
    var x: i32 = 0;
    let p: *i32 = x.ref;
    write_through_double_ptr(p.ref);
    x
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "r1", repro1, OptimizationLevel::O0),
        7
    );
    assert_eq!(
        build_and_run_case(&dir, "r1", repro1, OptimizationLevel::O2),
        7
    );

    // Repro 2: `Bomb.drop` writing `self.log.*.*` via by-value aggregate param `take_one(a: Bomb)`.
    let repro2 = r#"struct Bomb {
    id: i32,
    log: *i32,
}
impl Drop for Bomb {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}
fn take_one(a: Bomb) {
}
fn main() -> i32 {
    var log: i32 = 0;
    take_one(Bomb { id: 1, log: log.ref });
    log
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "r2", repro2, OptimizationLevel::O0),
        1
    );
    assert_eq!(
        build_and_run_case(&dir, "r2", repro2, OptimizationLevel::O2),
        1
    );

    // Repro 3: `quote env: lift *Env` method writing `env.out.*.*`.
    let repro3 = r#"struct Env { out: *i32 }
struct Res where quote env: lift *Env { id: i32 }
impl Res<env> where quote env: lift *Env {
    fn touch(*self) {
        env.out.*.* = 9;
    }
}
fn main() -> i32 {
    var log: i32 = 0;
    let e = Env { out: log.ref };
    let r = Res<e.ref> { id: 1 };
    r.touch();
    log
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "r3", repro3, OptimizationLevel::O0),
        9
    );
    assert_eq!(
        build_and_run_case(&dir, "r3", repro3, OptimizationLevel::O2),
        9
    );

    // Repro 4: `^attrs.effects.direct_passing` returning `Bomb` whose drop writes `self.log.*.*`.
    let repro4 = r#"^attrs.effects.direct_passing
effect get_bomb() -> Bomb;
struct Bomb {
    id: i32,
    log: *i32,
}
impl Drop for Bomb {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}
fn run_with_bomb(log: *i32) {
    let b = get_bomb()# {
        get_bomb() => Bomb { id: 3, log: log }
    };
}
fn main() -> i32 {
    var log: i32 = 0;
    run_with_bomb(log.ref);
    log
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "r4", repro4, OptimizationLevel::O0),
        3
    );
    assert_eq!(
        build_and_run_case(&dir, "r4", repro4, OptimizationLevel::O2),
        3
    );
}

#[test]
fn issue_0033_and_0045a_nested_copy_field_and_temp_rvalue_drops() {
    let dir = fresh_temp_dir("issue0033_0045a");

    // Issue 0033 positive: reading `w.inner.id` (Copy leaf) twice + consuming `w` does NOT leak
    // `Inner.drop` and does NOT emit false E7408.
    let nested_ok = r#"struct Inner {
    id: i32,
    log: *i32,
}
impl Drop for Inner {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}
struct Wrap {
    inner: Inner,
}
struct Outer {
    wrap: Wrap,
}
fn eat_wrap(w: Wrap) {}
fn main() -> i32 {
    var log: i32 = 0;
    let w = Wrap { inner: Inner { id: 10, log: log.ref } };
    let a = w.inner.id;
    let b = w.inner.id;
    eat_wrap(w);
    let o = Outer { wrap: Wrap { inner: Inner { id: 5, log: log.ref } } };
    let c = o.wrap.inner.id;
    -- a=10, b=10, c=5, w dropped (+10), o2 dropped at do exit (+5) => 40
    var log2: i32 = 0;
    do {
        let o2 = Outer { wrap: Wrap { inner: Inner { id: 5, log: log2.ref } } };
        let _ = o2.wrap.inner.id;
    };
    a + b + c + log + log2
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "nested_ok", nested_ok, OptimizationLevel::O0),
        40
    );
    assert_eq!(
        build_and_run_case(&dir, "nested_ok", nested_ok, OptimizationLevel::O2),
        40
    );

    // Issue 0033 negative: actually moving non-Copy `w.inner` and then using `w` MUST fail E7408!
    let (n, out) = check_case(
        &dir,
        "nested_partial_move_err",
        r#"struct Inner { id: i32 }
impl Drop for Inner { fn drop(*self) {} }
struct Wrap { inner: Inner }
fn eat_inner(i: Inner) {}
fn eat_wrap(w: Wrap) {}
fn main() -> i32 {
    let w = Wrap { inner: Inner { id: 1 } };
    eat_inner(w.inner);
    eat_wrap(w);
    0
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7408]"), "expected E7408:\n{out}");

    // Issue 0045 Defect A positive: temporary rvalue field projections & `'tag_name` drop properly!
    let temp_proj_ok = r#"struct Trace {
    id: i32,
    log: *i32,
}
impl Drop for Trace {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}
struct Pair {
    first: Trace,
    second: Trace,
}
enum Status {
    ready(Trace),
    empty,
}
fn make(id: i32, log: *i32) -> Trace {
    Trace { id: id, log: log }
}
fn make_pair(a: i32, b: i32, log: *i32) -> Pair {
    Pair { first: Trace { id: a, log: log }, second: Trace { id: b, log: log } }
}
fn take_i32(x: i32) -> i32 { x }
fn main() -> i32 {
    var log: i32 = 0;
    let id1 = make(7, log.ref).id;
    let id2 = take_i32(make(3, log.ref).id);
    let ok1 = true and (make(4, log.ref).id > 0);
    let ok2 = false and (make(100, log.ref).id > 0);
    let tag = Status.ready(Trace { id: 5, log: log.ref })'tag_name;
    var pair_log: i32 = 0;
    do {
        let kept = make_pair(2, 6, pair_log.ref).first;
        -- `second` (6) must have dropped already; `kept` (2) drops at end of `do`.
        let _ = kept.id;
    };
    let bonus = if ok1 and (not ok2) and tag == "ready" { 1 } else { 0 };
    -- log = 7 + 3 + 4 + 5 = 19, pair_log = 6 + 2 = 8, id1+id2 = 10, bonus = 1 => 38
    log + pair_log + id1 + id2 + bonus
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "temp_proj_ok", temp_proj_ok, OptimizationLevel::O0),
        38
    );
    assert_eq!(
        build_and_run_case(&dir, "temp_proj_ok", temp_proj_ok, OptimizationLevel::O2),
        38
    );

    // Issue 0045 Defect A negative: projecting Copy field from temporary `Linear` value -> E7409!
    let (n, out) = check_case(
        &dir,
        "temp_linear_proj_err",
        r#"struct Tok { id: i32 }
impl Linear for Tok {}
fn make_tok() -> Tok { Tok { id: 1 } }
fn main() -> i32 {
    let x = make_tok().id;
    x
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7409]"), "expected E7409:\n{out}");

    // Issue 0045 Defect A negative: `'tag_name` on `Status.ready(make_tok())` -> E7409!
    let (n, out) = check_case(
        &dir,
        "temp_linear_tag_name_err",
        r#"struct Tok { id: i32 }
impl Linear for Tok {}
enum Status { ready(Tok), empty }
fn make_tok() -> Tok { Tok { id: 1 } }
fn main() -> i32 {
    let _ = Status.ready(make_tok())'tag_name;
    0
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7409]"), "expected E7409:\n{out}");
}

#[test]
fn projected_connections_retain_loaded_views_across_forwarding() {
    let dir = fresh_temp_dir("projected_connect");
    let common = r#"pub struct Cursor { item: *u8 }
pub fn store(src: *Cursor, out: **u8)
where outcomes read(src) and write(out) and connect(src.item.*, out)
{
    out.* = src.item.*;
}
pub fn forward(src: *Cursor, out: **u8)
where outcomes read(src) and write(out) and connect(src.item.*, out)
{
    store(src, out);
}
"#;
    let relay = r#"pub fn relay(input: *u8, out: **u8)
where outcomes read(input) and write(out) and connect(input, out)
{
    var src = Cursor { item: input }
    forward(src.ref, out);
}
fn main() -> i32 {
    var byte = 42u8;
    var other = 0u8;
    var output = other.ref;
    relay(byte.ref, output.ref);
    output.*.as(i32)
}
"#;
    let source = format!("{common}{relay}");
    let (n, out) = check_case(&dir, "relay", &source);
    assert_eq!(n, 0, "{out}");
    assert_eq!(
        build_and_run_case(&dir, "relay", &source, OptimizationLevel::O0),
        42
    );

    let leak = r#"pub fn leak(out: **u8)
where outcomes write(out)
{
    var byte = 0u8;
    var src = Cursor { item: byte.ref }
    forward(src.ref, out);
}
"#;
    let (n, out) = check_case(&dir, "relay_local", &format!("{common}{leak}"));
    assert!(
        n > 0 && out.contains("[E7306]") && out.contains("byte"),
        "{out}"
    );

    let leak = r#"fn leak(fallback: *u8) -> &fallback *u8 {
    var byte = 0u8;
    var src = Cursor { item: byte.ref }
    var output = fallback;
    forward(src.ref, output.ref);
    output
}
"#;
    let (n, out) = check_case(&dir, "returned_local", &format!("{common}{leak}"));
    assert!(n > 0 && out.contains("[E7306]"), "{out}");
}

#[test]
fn projected_connections_distinguish_direct_loads_from_their_carrier() {
    let dir = fresh_temp_dir("direct_connect");
    let common = r#"pub fn store(src: **u8, out: **u8)
where outcomes read(src) and write(out) and connect(src.*, out)
{
    out.* = src.*;
}
pub fn forward(src: **u8, out: **u8)
where outcomes read(src) and write(out) and connect(src.*, out)
{
    store(src, out);
}
"#;
    let relay = r#"pub fn relay(input: *u8, out: **u8)
where outcomes read(input) and write(out) and connect(input, out)
{
    var src = input;
    forward(src.ref, out);
}
pub fn main() -> i32 {
    var byte = 42u8;
    var other = 0u8;
    var output = other.ref;
    relay(byte.ref, output.ref);
    output.*.as(i32)
}
"#;
    let source = format!("{common}{relay}");
    let (n, out) = check_case(&dir, "relay", &source);
    assert_eq!(n, 0, "{out}");
    assert_eq!(
        build_and_run_case(&dir, "relay", &source, OptimizationLevel::O0),
        42
    );

    let leak = r#"pub fn leak(out: **u8)
where outcomes write(out)
{
    var byte = 0u8;
    var src = byte.ref;
    forward(src.ref, out);
}
"#;
    let (n, out) = check_case(&dir, "local", &format!("{common}{leak}"));
    assert!(
        n > 0 && out.contains("[E7306]") && out.contains("byte"),
        "{out}"
    );

    let address = r#"pub fn store(src: **u8, out: ***u8)
where outcomes read(src) and write(out) and connect(src.*, out)
{
    out.* = src;
}
"#;
    let (n, out) = check_case(&dir, "address", address);
    assert!(n > 0 && out.contains("[E7301]"), "{out}");
}

#[test]
fn projected_connections_reject_a_field_address_or_unrelated_value() {
    let dir = fresh_temp_dir("projected_connect_source");
    for (name, source) in [
        (
            "address",
            r#"struct Cursor { item: *u8 }
pub fn store(src: *Cursor, out: ***u8)
where outcomes read(src) and write(out) and connect(src.item.*, out)
{
    out.* = src.item;
}
"#,
        ),
        (
            "sibling",
            r#"struct Cursor { item: *u8, other: *u8 }
pub fn store(src: *Cursor, out: **u8)
where outcomes read(src) and write(out) and connect(src.item.*, out)
{
    out.* = src.other.*;
}
"#,
        ),
    ] {
        let (n, out) = check_case(&dir, name, source);
        assert!(n > 0 && out.contains("[E7301]"), "{name}: {out}");
    }
}

#[test]
fn issue_0022_connect_handler_and_callback_escape_matrix() {
    let dir = fresh_temp_dir("issue0022");

    // 1. Private `stash(out, p) { out.* = p; }` storing inner local into outer `stolen` -> E7302.
    let (n, out) = check_case(
        &dir,
        "e22_priv_stash_uaf",
        r#"struct Boxed { v: i32 }
fn stash(out: **Boxed, p: *Boxed) {
    out.* = p;
}
fn main() -> i32 {
    var dummy = Boxed { v: 0 };
    var stolen: *Boxed = dummy.ref;
    do {
        let b = Boxed { v: 111 };
        stash(stolen.ref, b.ref);
    };
    stolen.v.*
}
"#,
    );
    assert!(
        n >= 1 && (out.contains("[E7302]") || out.contains("[E7306]")),
        "expected E7302/E7306:\n{out}"
    );

    // 2. Unannotated `pub fn stash_pub(out: **Boxed, p: *Boxed) { out.* = p; }` -> E7301.
    let (n, out) = check_case(
        &dir,
        "e22_pub_stash_undeclared",
        r#"struct Boxed { v: i32 }
pub fn stash_pub(out: **Boxed, p: *Boxed) {
    out.* = p;
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7301]"), "expected E7301:\n{out}");

    // 3. Explicit `pub fn stash_explicit` with `outcomes write(out) and connect(p, out)` accepts body,
    //    and rejects caller UAF when `b` dies before `stolen.v.*`!
    let (n, out) = check_case(
        &dir,
        "e22_pub_stash_explicit_uaf",
        r#"struct Boxed { v: i32 }
pub fn stash_explicit(out: **Boxed, p: *Boxed)
where outcomes write(out) and connect(p, out)
{
    out.* = p;
}
fn main() -> i32 {
    var dummy = Boxed { v: 0 };
    var stolen: *Boxed = dummy.ref;
    do {
        let b = Boxed { v: 111 };
        stash_explicit(stolen.ref, b.ref);
    };
    stolen.v.*
}
"#,
    );
    assert!(
        n >= 1 && (out.contains("[E7302]") || out.contains("[E7306]")),
        "expected E7302/E7306 on caller of stash_explicit:\n{out}"
    );

    // 4. `pub fn stash_bad_outcomes` with `where outcomes write(out)` (omits `connect`) -> E7301.
    let (n, out) = check_case(
        &dir,
        "e22_pub_stash_missing_connect",
        r#"struct Boxed { v: i32 }
pub fn stash_bad_outcomes(out: **Boxed, p: *Boxed)
where outcomes write(out)
{
    out.* = p;
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7301]"), "expected E7301:\n{out}");

    // 5. E22-A: Effect handler escaping request parameter `p` into outer `var stolen` -> E7306.
    let (n, out) = check_case(
        &dir,
        "e22_a_handler_escape",
        r#"struct Boxed { v: i32 }
effect stash(p: *Boxed);
fn producer() -> #stash void {
    let b = Boxed { v: 111 };
    stash(b.ref)#;
}
fn leak_via_handler() -> i32 {
    var dummy = Boxed { v: 0 };
    var stolen: *Boxed = dummy.ref;
    producer()# {
        stash(p) => { stolen = p; }
    };
    stolen.v.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 6. E22-A inline `do` block handler escaping `p` -> E7306.
    let (n, out) = check_case(
        &dir,
        "e22_a_inline_do_handler_escape",
        r#"struct Boxed { v: i32 }
effect stash(p: *Boxed);
fn main() -> i32 {
    var dummy = Boxed { v: 0 };
    var stolen: *Boxed = dummy.ref;
    do {
        let b = Boxed { v: 111 };
        stash(b.ref)#;
    }# {
        stash(p) => { stolen = p; }
    };
    stolen.v.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 7. E22-B (unannotated effect returning `p`): handler `leak(p) => p` -> E7304.
    let (n, out) = check_case(
        &dir,
        "e22_b_unannotated_effect_return",
        r#"effect leak(p: *i32) -> *i32;
fn main() -> i32 {
    let q = do {
        let x = 77i32;
        leak(x.ref)#
    }# {
        leak(p) => p
    };
    q.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7304]"), "expected E7304:\n{out}");

    // 8. E22-B (annotated `-> &p *i32` effect): requester `q.*` after `x` dies -> E7302.
    let (n, out) = check_case(
        &dir,
        "e22_b_annotated_effect_uaf",
        r#"effect echo(p: *i32) -> &p *i32;
fn bad() -> #echo i32 {
    let q = do {
        let x = 77i32;
        echo(x.ref)#
    };
    q.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 9. E22-C: Higher-order closure callback stashing parameter `p` into outer `st.*` -> E7306.
    let (n, out) = check_case(
        &dir,
        "e22_c_callback_escape",
        r#"struct Boxed { v: i32 }
fn sender(cb: %c fn(*Boxed)) where c: Type.vars.Closure {
    let b = Boxed { v: 222 };
    cb(b.ref);
}
fn main() -> i32 {
    var dummy = Boxed { v: 0 };
    var stolen: *Boxed = dummy.ref;
    let st = stolen.ref;
    sender(|p: *Boxed| { st.* = p; });
    stolen.v.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 10. Real sysroot `OptionalOps.inspect` callback escape -> E7306!
    let (n, out) = check_case(
        &dir,
        "e22_sysroot_optional_inspect_escape",
        r#"struct Boxed { v: i32 }
fn main() -> i32 {
    var dummy = Boxed { v: 0 };
    var stolen: *Boxed = dummy.ref;
    let sp = stolen.ref;
    let opt: ?Boxed = Boxed { v: 99 };
    let _ = opt.inspect(|p| { sp.* = p; });
    stolen.v.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 11. Real sysroot `ErrorResultOps.inspect` callback escape -> E7306!
    let (n, out) = check_case(
        &dir,
        "e22_sysroot_error_inspect_escape",
        r#"enum DummyErr { Bad }
struct Boxed { v: i32 }
fn ok_val() -> !DummyErr Boxed { Boxed { v: 99 } }
fn main() -> i32 {
    var dummy = Boxed { v: 0 };
    var stolen: *Boxed = dummy.ref;
    let sp = stolen.ref;
    let res = ok_val();
    let _ = res.inspect(|p| { sp.* = p; });
    stolen.v.*
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7306]"), "expected E7306:\n{out}");

    // 12. Positive controls (O0 & O2): valid `pub fn safe_write_scalar`, valid `stash_explicit`
    //     when target outlives slot, valid scalar-writing handler, and valid `opt.inspect`!
    let valid_controls = r#"struct Boxed { v: i32 }
effect touch() -> bool;
pub fn safe_write_scalar(out: *i32, v: i32) {
    out.* = v;
}
pub fn stash_explicit(out: **Boxed, p: *Boxed)
where outcomes write(out) and connect(p, out)
{
    out.* = p;
}
fn main() -> i32 {
    var num: i32 = 0;
    safe_write_scalar(num.ref, 10);

    let outer_b = Boxed { v: 12 };
    var dummy = Boxed { v: 0 };
    var slot: *Boxed = dummy.ref;
    stash_explicit(slot.ref, outer_b.ref);

    var flag = false;
    let target = flag.ref;
    let ok = touch()# {
        touch() => do { target.* = true; target.* }
    };

    var sum: i32 = 0;
    let sum_ptr = sum.ref;
    let opt: ?Boxed = Boxed { v: 7 };
    let _ = opt.inspect(|p| {
        let local_copy = p;
        sum_ptr.* = sum_ptr.* + local_copy.v.*;
    });

    let bonus = if ok and flag { 1 } else { 0 };
    num + slot.v.* + sum + bonus
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "e22_valid", valid_controls, OptimizationLevel::O0),
        30
    );
    assert_eq!(
        build_and_run_case(&dir, "e22_valid", valid_controls, OptimizationLevel::O2),
        30
    );
}

#[test]
fn issue_0023_runtime_dependent_quote_escape_and_drop_matrix() {
    let dir = fresh_temp_dir("issue0023");

    // 1. Q23-A: `Res<e.ref>` escapes `do { let e = ...; }`, then `r.read()` -> E7302!
    let (n, out) = check_case(
        &dir,
        "q23_a_use_after_scope",
        r#"struct Env { val: i32 }
struct Res where quote env: lift *Env { id: i32 }
impl Res<env> where quote env: lift *Env {
    fn read(*self) -> i32 { env.val.* }
}
fn main() -> i32 {
    let r = do {
        let e = Env { val: 77 };
        Res<e.ref> { id: 1 }
    };
    r.read()
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 2. Q23-B: `Res<e.ref>` escapes `do { let e = ...; }`, never called, ONLY dropped at outer
    //    block exit -> E7302!
    let (n, out) = check_case(
        &dir,
        "q23_b_drop_after_scope",
        r#"struct Env { out: *i32 }
struct Res where quote env: lift *Env { id: i32 }
impl Drop for Res<env> where quote env: lift *Env {
    fn drop(*self) {
        env.out.*.* = env.out.*.* + self.id.*;
    }
}
fn main() -> i32 {
    var log: i32 = 0;
    do {
        let r = do {
            let e = Env { out: log.ref };
            Res<e.ref> { id: 1 }
        };
    };
    log
}
"#,
    );
    assert!(n >= 1 && out.contains("[E7302]"), "expected E7302:\n{out}");

    // 3. Q23-C: Bare `impl Drop for Res where quote env: lift *Env` (omitting `<env>`) MUST be
    //    rejected at compile time instead of silently emitting an empty `ret void` DropGlue!
    let (n, out) = check_case(
        &dir,
        "q23_c_bare_impl_drop_rejected",
        r#"struct Env { out: *i32 }
struct Res where quote env: lift *Env { id: i32 }
impl Drop for Res where quote env: lift *Env {
    fn drop(*self) {
        env.out.*.* = 1;
    }
}
fn main() -> i32 {
    var log: i32 = 0;
    let e = Env { out: log.ref };
    let r = Res<e.ref> { id: 1 };
    log
}
"#,
    );
    assert!(
        n >= 1 && out.contains("missing required type/quote argument"),
        "expected compile-time error for bare `impl Drop for Res`:\n{out}"
    );

    // 4. Q23-D: Closure capturing `Res<e.ref>` escaping `do { ... }` -> E7302 / E7306!
    let (n, out) = check_case(
        &dir,
        "q23_d_closure_capture_quote_escape",
        r#"struct Env { val: i32 }
struct Res where quote env: lift *Env { id: i32 }
impl Res<env> where quote env: lift *Env {
    fn read(*self) -> i32 { env.val.* }
}
fn main() -> i32 {
    let f = do {
        let e = Env { val: 77 };
        let r = Res<e.ref> { id: 1 };
        || r.read()
    };
    f()
}
"#,
    );
    assert!(
        n >= 1 && (out.contains("[E7302]") || out.contains("[E7306]")),
        "expected E7302/E7306:\n{out}"
    );

    // 5. Q23-E positive (O0 & O2): Same-scope LIFO `let e = ...; let r = Res<e.ref> { ... };`
    //    runs `r.read()` AND executes `Res<env>.drop` cleanly before `e` dies!
    let q23_valid = r#"struct Env { val: i32, out: *i32 }
struct Res where quote env: lift *Env { id: i32 }
impl Res<env> where quote env: lift *Env {
    fn read(*self) -> i32 { env.val.* + self.id.* }
}
impl Drop for Res<env> where quote env: lift *Env {
    fn drop(*self) {
        env.out.*.* = env.out.*.* + self.id.*;
    }
}
fn main() -> i32 {
    var log: i32 = 0;
    let v = do {
        let e = Env { val: 30, out: log.ref };
        let r = Res<e.ref> { id: 5 };
        r.read()
    };
    v + log
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "q23_valid", q23_valid, OptimizationLevel::O0),
        40
    );
    assert_eq!(
        build_and_run_case(&dir, "q23_valid", q23_valid, OptimizationLevel::O2),
        40
    );

    // 6. Q23-F positive (O0 & O2): `std.mem.Box` with `DefaultAllocator.default` (Global atom)
    //    escaping a `do` block produces ZERO false positives!
    let q23_default_alloc = r#"use std.mem.Box;
fn main() -> i32 {
    let b = do {
        Box<i32>.new(42i32)
    };
    b.get()
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "q23_default_alloc",
            q23_default_alloc,
            OptimizationLevel::O0
        ),
        42
    );
    assert_eq!(
        build_and_run_case(
            &dir,
            "q23_default_alloc",
            q23_default_alloc,
            OptimizationLevel::O2
        ),
        42
    );
}

#[test]
fn quote_requires_stable_input_and_preserves_snapshot_for_drop() {
    let dir = fresh_temp_dir("stable-quote");
    let defs = r#"
struct Env { id: i32, log: *i32 }
struct Ticket where quote env: lift *Env { id: i32 }
impl Ticket<env> where quote env: lift *Env {
    fn read(*self) -> i32 { env.id.* }
}
impl Drop for Ticket<env> where quote env: lift *Env {
    fn drop(*self) { env.log.*.* = env.log.*.* + self.id.*; }
}
fn read() -> i32 where quote env: lift *Env { env.id.* }
"#;
    for (name, use_site) in [
        ("construct", "let t = Ticket<p> { id: 3 };"),
        ("named", "let t = Ticket<.env = p> { id: 3 };"),
        ("annotation", "let t: ?Ticket<p> = null;"),
        ("call", "let _ = read<p>();"),
        ("cancel_ref", "let _ = read<p.ref.*>();"),
    ] {
        let src = format!(
            r#"{defs}
fn main() -> i32 {{
    var log: i32 = 0;
    let a = Env {{ id: 7, log: log.ref }};
    var p: *Env = a.ref;
    {use_site}
    0
}}
"#
        );
        let (errors, out) = check_case(&dir, name, &src);
        assert!(
            errors > 0 && out.contains("stable path") && out.contains("let snap = p;"),
            "{name} should explain how to freeze p\n{out}"
        );
    }
    let src = format!(
        r#"{defs}
fn main() -> i32 {{
    var l1: i32 = 0;
    var l2: i32 = 0;
    var a = Env {{ id: 10, log: l1.ref }};
    let b = Env {{ id: 20, log: l2.ref }};
    var p: *Env = a.ref;
    let value = do {{
        let snap = p;
        let t = Ticket<snap> {{ id: 3 }};
        p = b.ref;
        let next = p;
        t.read() + read<next>() + read<a.ref>()
    }};
    value + l1 + 2i32 * l2
}}
"#
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_case(&dir, "snapshot", &src, opt), 43);
    }
}

#[test]
fn quote_proves_stable_record_field_origins_before_delivery() {
    let dir = fresh_temp_dir("record-quote");
    let defs = r#"
struct Sources { left: *i32, right: *i32 }
fn read() -> i32 where quote src: *i32 { src.* }
fn apply(f: %C fn() -> i32) -> i32 where C: Type.vars.Closure { f() }
"#;
    let src = format!(
        r#"{defs}
fn main() -> i32 {{
    let a = 3i32;
    var b = 10i32;
    let pair = Sources {{ right: b.ref, left: a.ref }}
    let left = read<pair.left>();
    b = 13i32;
    left + apply(|| read<pair.right>() * 3i32)
}}
"#
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_case(&dir, "projected", &src, opt), 42);
    }
    for (name, init) in [
        (
            "mutable",
            "var pair = Sources { left: a.ref, right: b.ref }",
        ),
        (
            "aliased",
            "let pair = Sources { left: a.ref, right: b.ref } let alias = pair.ref;",
        ),
        (
            "written_directly",
            "let pair = Sources { left: a.ref, right: b.ref } pair.right = a.ref;",
        ),
        (
            "written",
            "let pair = Sources { left: a.ref, right: b.ref } let old = read<pair.right>(); pair.ref.right.* = a.ref;",
        ),
    ] {
        let src = format!(
            r#"{defs}
fn main() -> i32 {{
    let a = 3i32;
    let b = 7i32;
    {init}
    read<pair.right>()
}}
"#
        );
        let (errors, out) = check_case(&dir, name, &src);
        assert!(errors > 0 && out.contains("stable path"), "{name}: {out}");
    }
}
