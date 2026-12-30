//! Proposal 0022. Run through the normal check pipeline and actual sysroot.
mod common;

use std::path::Path;

fn check(source: &str, jobs: usize) -> luna::fcu_driver::FcuCheckReport {
    let case = common::TempDir::new("checked_comptime_purity");
    let entry = case.join("main.fl");
    std::fs::write(&entry, source).unwrap();
    luna::fcu_driver::check_path_fcu(
        &entry,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library"),
        common::shared_cache_dir(),
        jobs,
    )
    .unwrap()
}

#[test]
fn checked_local_mutation() {
    let source = r#"
pure comptime fn capacities(primary: u32, fallback: u32) -> meta.List<u32> {
    var choices: meta.List<u32> = [];
    choices.push(primary);
    if fallback != primary {
        choices.push(fallback);
    }
    choices
}
const CHOICES: meta.List<u32> = capacities(20u32, 22u32);
const VERIFIED: bool = comptime {
    if CHOICES.len() != 2 or CHOICES[0] != 20u32 or CHOICES[1] != 22u32 {
        meta.compilation.err("builder lost a write");
    }
    true
}
pub fn main() -> i32 { if VERIFIED { 0i32 } else { 1i32 } }
"#;
    for jobs in [1, 2] {
        let report = check(source, jobs);
        assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    }
}

#[test]
fn disallow_writeback_even_in_an_uninvoked_body() {
    for operation in ["self.enabled = not self.enabled;", "self.change();"] {
        let source = format!(
            r#"
struct Counter {{ enabled: bool, }}
impl Counter {{
    comptime fn change(self) {{
        self.enabled = not self.enabled;
    }}
    pub pure comptime fn toggle(self, cond: bool) {{
        if cond {{ {operation} }}
    }}
}}
pub fn main() -> i32 {{ 0i32 }}
"#
        );
        let report = check(&source, 2);
        let diagnostics = format!("{:?}", report.diagnostics);
        assert!(
            report.error_count > 0 && diagnostics.contains("caller-owned storage"),
            "{diagnostics}"
        );
    }
}

#[test]
fn reject_unproved_callback_and_transitive_diagnostics() {
    for (source, reason) in [
        (
            r#"
pub pure comptime fn apply(lambda f: %c comptime fn() -> u32) -> u32
where c: Type.vars.Closure
{
    f()
}
"#,
            "callback",
        ),
        (
            r#"
comptime fn notify() { meta.compilation.warn("visible"); }
pub pure comptime fn choose(flag: bool) -> u32 {
    if flag { notify(); }
    42u32
}
"#,
            "diagnostic",
        ),
    ] {
        let report = check(&format!("{source}\npub fn main() -> i32 {{ 0i32 }}"), 1);
        let diagnostics = format!("{:?}", report.diagnostics);
        assert!(
            report.error_count > 0
                && diagnostics.contains("pure comptime function")
                && diagnostics.contains(reason),
            "{diagnostics}"
        );
    }
}

#[test]
fn checked_closed_witness_through_nested_list_helpers() {
    let report = check(
        r#"
pure comptime fn require_key(keys: meta.List<Symbol>, wanted: Symbol) -> bool {
    if not keys.contains(wanted) {
        meta.compilation.err("missing required key");
    }
    true
}
const PRESENT: bool = require_key([.primary, .secondary], .secondary);
const VERIFIED: bool = comptime {
    if not PRESENT { meta.compilation.err("unexpected missing key"); }
    true
}
pub fn main() -> i32 { if VERIFIED { 0i32 } else { 1i32 } }
"#,
        1,
    );
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
}

#[test]
fn check_each_helper_instance_without_promoting_the_open_contract() {
    const PRELUDE: &str = r#"
comptime trait Probe {
    comptime fn probe(self) -> bool;
}
struct Quiet { enabled: bool, }
struct Loud { enabled: bool, }
comptime impl Probe for Quiet {
    comptime fn probe(self) -> bool { self.enabled }
}
comptime impl Probe for Loud {
    comptime fn probe(self) -> bool {
        meta.compilation.warn("visible");
        self.enabled
    }
}
comptime fn read_probe(input: T) -> bool
where T :- Probe
{
    input.as(Probe).probe()
}
pub fn main() -> i32 { 0i32 }
"#;
    let report = check(
        &format!(
            "{PRELUDE}\npub pure comptime fn quiet(input: Quiet) -> bool = read_probe(input);"
        ),
        1,
    );
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    for (user, reason) in [
        (
            "pub pure comptime fn both(a: Quiet, b: Loud) -> bool = read_probe(a) and read_probe(b);",
            "diagnostic",
        ),
        (
            "pub pure comptime fn both(a: Quiet, b: Loud) -> bool = read_probe(b) and read_probe(a);",
            "diagnostic",
        ),
        (
            "pub pure comptime fn generic(input: T) -> bool where T :- Probe { read_probe(input) }",
            "trait member without a pure contract",
        ),
    ] {
        let report = check(&format!("{PRELUDE}\n{user}"), 1);
        let diagnostics = report.diagnostics.join("\n");
        assert!(
            report.error_count > 0
                && diagnostics.contains("pure comptime function")
                && diagnostics.contains(reason),
            "{diagnostics}"
        );
    }
}

#[test]
fn only_executed_callback_targets_contribute_to_helper_effects() {
    const FUNCTIONS: &str = r#"
comptime fn silent() -> bool { true }
comptime fn notify() -> bool {
    meta.compilation.warn("called");
    true
}
comptime fn invoke(callback: comptime fn() -> bool) -> bool = callback();
comptime fn keep(callback: comptime fn() -> bool) -> comptime fn() -> bool = callback;
pub fn main() -> i32 { 0i32 }
"#;
    let good = format!(
        "{FUNCTIONS}\npub pure comptime fn quiet() -> bool {{ let saved = keep(notify); invoke(silent) }}"
    );
    let report = check(&good, 1);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    let bad = format!("{FUNCTIONS}\npub pure comptime fn noisy() -> bool = invoke(notify);");
    let report = check(&bad, 1);
    let diagnostics = report.diagnostics.join("\n");
    assert!(
        report.error_count > 0
            && diagnostics.contains("pure comptime function")
            && diagnostics.contains("publishes a diagnostic"),
        "{diagnostics}"
    );
}

#[test]
fn closure_effects_follow_invocations_inside_generic_helpers() {
    const HELPERS: &str = r#"
comptime fn evaluate(value: T, lambda pred: %c comptime fn(T) -> bool) -> bool
where T, c: Type.vars.Closure
{
    pred(value)
}
comptime fn forward(value: T, lambda pred: %c comptime fn(T) -> bool) -> bool
where T, c: Type.vars.Closure
{
    evaluate(value, pred)
}
comptime fn ignore(lambda pred: %c comptime fn(Integer) -> bool) -> bool
where c: Type.vars.Closure
{
    true
}
"#;
    let good = r#"
pure comptime fn check_closures() -> bool {
    let xs: meta.List<Integer> = [10, 20];
    let mapped = xs.map do { _0 + 1 };
    let limit: Integer = 15;
    let latent = ignore(|v| { meta.compilation.warn("never called"); v < limit });
    latent and forward(mapped[0], |v| v < limit) and not forward(mapped[1], |v| v < limit)
}
const VERIFIED: bool = comptime {
    if not check_closures() { meta.compilation.err("incorrect closure result"); }
    true
}
pub fn main() -> i32 { if VERIFIED { 0i32 } else { 1i32 } }
"#;
    let report = check(&format!("{HELPERS}\n{good}"), 1);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    assert!(!report.diagnostics.join("\n").contains("never called"));

    for expression in [
        r#"forward(3, |v| { meta.compilation.warn("visible"); v < limit })"#,
        r#"let mapped = xs.map do { meta.compilation.warn("visible"); _0 + limit }; mapped.len() == 0"#,
    ] {
        let source = format!(
            r#"{HELPERS}
pub pure comptime fn uninvoked() -> bool {{
    let limit: Integer = 5;
    let xs: meta.List<Integer> = [];
    {expression}
}}
pub fn main() -> i32 {{ 0i32 }}
"#
        );
        let report = check(&source, 1);
        let diagnostics = report.diagnostics.join("\n");
        assert!(
            report.error_count > 0
                && diagnostics.contains("pure comptime function")
                && diagnostics.contains("publishes a diagnostic"),
            "{diagnostics}"
        );
    }
}
