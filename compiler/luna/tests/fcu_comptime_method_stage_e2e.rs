//! Check source method execution phase independently from its enclosing impl phase.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use luna::fcu_driver::check_path_fcu;

fn sysroot() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library")
}

struct Program(PathBuf);

impl Program {
    fn new(src: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "luna-builder-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("main.fl"), src).unwrap();
        Self(dir)
    }

    fn run(&self) {
        let out = Command::new(env!("CARGO_BIN_EXE_luna"))
            .arg("run")
            .arg(self.0.join("main.fl"))
            .arg("--sysroot")
            .arg(sysroot())
            .args(["--no-cache", "-j", "2"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "status={} stdout={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const METHODS: &str = r#"
struct Made { value: i32 }

comptime impl Made {
    pub comptime fn answer(input: i32) -> i32 = input;
    pub pure comptime fn named(.input: i32 = 1i32) -> i32 = input;
    pub comptime fn extract(self) -> i32 = self.value;
}

impl Made {
    pub pure comptime fn twice(input: i32) -> i32 = 2i32 * input;
}

fn runtime_number() -> i32 = 21i32;
"#;

#[test]
fn reject_runtime_inputs_during_check() {
    let p = Program::new(&format!(
        "{METHODS}{}",
        r#"
fn positional(input: i32) -> i32 { Made.answer(input) }
fn named(input: i32) -> i32 { Made.named(.input = input) }
fn receiver(input: Made) -> i32 { input.extract() }
fn other_phase(input: i32) -> i32 { Made.twice(input) }
fn nested() -> i32 { Made.answer(runtime_number()) }
fn main() -> i32 { 0i32 }
"#
    ));
    let r = check_path_fcu(&p.0.join("main.fl"), &sysroot(), &p.0.join("cache"), 2).unwrap();
    let errors = r.diagnostics.join("\n");
    assert_eq!(errors.matches("E2268").count(), 4, "{errors}");
    assert!(
        errors.contains("cannot call runtime function `runtime_number`"),
        "{errors}"
    );
    assert_eq!(r.error_count, 5, "{errors}");
}

#[test]
fn fold_constant_inputs_from_a_runtime_function() {
    Program::new(&format!(
        "{METHODS}{}",
        r#"
fn main() -> i32 {
    let plain = Made.answer(19i32);
    let computed = Made.twice(17i32 + 4i32);
    let named = Made.named(.input = 9i32);
    let receiver = Made { value: 8i32 }.extract();
    plain + computed + named + receiver - 78i32
}
"#
    ))
    .run();
}

#[test]
fn comptime_defaults_check_stage_before_call_site_overrides() {
    let p = Program::new(
        r#"
fn bad(n: i32, comptime .k: i32 = n) -> i32 = k;
fn unused(n: i32, comptime .k: i32 = n + 1) -> i32 = k;
fn valid(comptime n: i32, comptime .k: i32 = n) -> i32 = k;
fn late(n: i32, .k: i32 = n) -> i32 = k;
fn main() -> i32 = bad(1, .k = 2) + valid(3) + late(4);
"#,
    );
    let r = check_path_fcu(&p.0.join("main.fl"), &sysroot(), &p.0.join("cache"), 2).unwrap();
    let errors = r.diagnostics.join("\n");
    assert_eq!(errors.matches("E2268").count(), 2, "{errors}");
    assert_eq!(r.error_count, 2, "{errors}");
}

#[test]
fn named_inputs_preserve_the_parameter_stage_in_runtime_functions() {
    let p = Program::new(
        r#"
fn add(x: i32, implicit comptime y: i32) -> i32 = x + y;
fn optional(x: i32, comptime .y: i32 = 2) -> i32 = x + y;
fn runtime(x: i32, implicit y: i32) -> i32 = x + y;
fn first(z: i32) -> i32 = add(40, .y = z);
fn second(z: i32) -> i32 = optional(40, .y = z + 1);
fn valid(z: i32) -> i32 = runtime(40, .y = z) + add(z, .y = 2);
fn main() -> i32 = 0;
"#,
    );
    let report = check_path_fcu(&p.0.join("main.fl"), &sysroot(), &p.0.join("cache"), 2).unwrap();
    let errors = report.diagnostics.join("\n");
    assert_eq!(errors.matches("E2268").count(), 2, "{errors}");
    assert_eq!(report.error_count, 2, "{errors}");
}

#[test]
fn type_qualified_method_values_preserve_owner_arguments() {
    Program::new(
        r#"
struct Ops where A {}
impl Ops<A> where A {
    fn identity(x: A) -> A { x }
    fn step(x: i32) -> i32 { advance(A, x) }
}
fn advance(comptime A: Type, x: i32) -> i32 {
    inline if A == u8 { x + 1i32 } else { x + 2i32 }
}
struct Callback { call: fn(i32) -> i32 }
fn bind(comptime A: Type) -> Callback {
    Callback { call: Ops<A>.step }
}
pub fn main() -> i32 {
    let narrow: fn(u8) -> u8 = Ops<u8>.identity;
    let wide: fn(u32) -> u32 = Ops<u32>.identity;
    return 1i32 while narrow(99u8) != 99u8 or wide(1000u32) != 1000u32;
    let a = bind(u8).call;
    let b = bind(u32).call;
    return 2i32 while a(40i32) != 41i32 or b(40i32) != 42i32;
    0i32
}
"#,
    )
    .run();
}

#[test]
fn inline_comparisons_preserve_computed_types_and_variadic_inputs() {
    let program = Program::new(
        r#"
const TYPES: meta.List<Type> = [i32, ?i32];

pure comptime fn total(...items: meta.List<i32>) -> i32 {
    var sum = 0i32;
    for item in items {
        sum += item;
    }
    sum
}

pub fn main() -> i32 {
    inline if TYPES[1] != ?TYPES[0] { return 1i32; }
    inline if total(1i32, 2i32) == 3i32 and TYPES[0] != TYPES[1] {
        0i32
    } else {
        2i32
    }
}
"#,
    );
    program.run();
}

#[test]
fn positional_variadics_infer_the_complete_product() {
    let program = Program::new(
        r#"
fn keep_inputs(...items: T) -> T where T { items }
struct Receiver {}
impl Receiver {
    fn keep(*self, comptime name: str, ...args: T) -> T where T { args }
}

pub fn main() -> i32 {
    let (number, enabled, label) = keep_inputs(35i32, true, "ready");
    let empty = keep_inputs();
    var receiver = Receiver {}
    let (a, b) = receiver.keep("row", 3i32, 4i32);
    if enabled and number + a + b == 42i32 { 0i32 } else { 1i32 }
}
"#,
    );
    program.run();
}

#[test]
fn positional_variadics_check_refinements_on_each_field() {
    let program = Program::new(
        r#"
pub fn main() -> i32 {
    let label: str = "ok";
    let answer = std.fmt.format("{}{}", label, 42i32);
    if answer.as_str() == "ok42" { 0i32 } else { 1i32 }
}
"#,
    );
    program.run();
}

#[test]
fn positional_variadics_reject_unsatisfied_field_refinements() {
    let p = Program::new(
        r#"
struct NoFormat {}
pub fn main() -> i32 {
    let answer = std.fmt.format("{}{}", "ok", NoFormat {});
    0i32
}
"#,
    );
    let report = check_path_fcu(&p.0.join("main.fl"), &sysroot(), &p.0.join("cache"), 2).unwrap();
    let errors = report.diagnostics.join("\n");
    assert!(
        errors.contains("E2237") && errors.contains("NoFormat"),
        "{errors}"
    );
}

#[test]
fn quoted_carrier_retains_its_runtime_dependency() {
    let p = Program::new(
        r#"
struct Context { n: i32, }
struct Worker where quote c: *Context { a: u32, }
struct Query where quote c: *Context { w: *Worker<c>, }

fn run() -> i32
where quote c: *Context, quote w: *Worker<c>
{
    let q = Query<c> { w: w }
    q.ref.w.*.a.*.as(i32)
}

pub fn main() -> i32 {
    var c = Context { n: 0i32 }
    var w = Worker<c.ref> { a: 42u32 }
    run<c.ref, w.ref>() - 42i32
}
"#,
    );
    p.run();
}

#[test]
fn quoted_carrier_rejects_another_runtime_dependency() {
    let p = Program::new(
        r#"
struct Context { n: i32, }
struct Worker where quote c: *Context { a: u32, }
struct Query where quote c: *Context { w: *Worker<c>, }

fn wrong() -> i32
where quote c: *Context, quote d: *Context, quote w: *Worker<c>
{
    let q = Query<d> { w: w }
    0i32
}
pub fn main() -> i32 { 0i32 }
"#,
    );
    let report = check_path_fcu(&p.0.join("main.fl"), &sysroot(), &p.0.join("cache"), 2).unwrap();
    let errors = report.diagnostics.join("\n");
    assert!(errors.contains("E2202"), "{errors}");
}

const FORWARD_PREDICATE: &str = r#"
comptime fn forward(value: T, lambda pred: %c comptime fn(T) -> bool) -> bool
where T, c: Type.vars.Closure
{
    evaluate(value, pred)
}
"#;

#[test]
fn forward_comptime_predicates_with_empty_and_captured_contexts() {
    let program = Program::new(&format!(
        r#"
{FORWARD_PREDICATE}
comptime fn evaluate(value: T, lambda pred: %c comptime fn(T) -> bool) -> bool
where T, c: Type.vars.Closure
{{
    pred(value)
}}

comptime fn check() -> bool {{
    let limit: Integer = 5;
    forward(3, |v| v < 4) and not forward(6, |v| v < limit)
}}

pub fn main() -> i32 {{
    const ok = check();
    if ok {{ 0i32 }} else {{ 1i32 }}
}}
"#
    ));
    program.run();
}

#[test]
fn empty_comptime_context_cannot_supply_a_required_capture() {
    let program = Program::new(&format!(
        r#"
{FORWARD_PREDICATE}
comptime fn evaluate(value: T, lambda pred: %{{limit: Integer}} comptime fn(T) -> bool) -> bool
where T
{{
    pred(value)
}}

pub fn main() -> i32 {{
    const ok = forward(3, |v| v < 4);
    if ok {{ 0i32 }} else {{ 1i32 }}
}}
"#
    ));
    let report = check_path_fcu(
        &program.0.join("main.fl"),
        &sysroot(),
        &program.0.join("cache"),
        2,
    )
    .unwrap();
    let errors = report.diagnostics.join("\n");
    assert!(
        errors.contains("E2202") && errors.contains("pred"),
        "{errors}"
    );
}
