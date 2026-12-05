//! Integration tests for parameterized trait member shorthand (`expr.member<trait_args>(...)`),
//! explicit method arity diagnostics, and `[E6009]` interface argument formatting.
#[path = "support/execution.rs"]
#[allow(dead_code)]
mod support;

use comptime_interpretor::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const PRIMITIVES: &str = "typealias Type = .Type'builtin;\ntypealias Symbol = .Symbol'builtin;\ntypealias str = .str'builtin;\ntypealias u32 = .u32'builtin;\n";

fn with_primitives(source: &str) -> String {
    format!("{PRIMITIVES}{source}")
}

fn compile_err(source: &str) -> String {
    support::compile_with_protocols(&with_primitives(source), &Default::default())
        .expect_err("expected elaboration error")
}

fn run_iir(source: &str, entry: &str) -> Value {
    support::run_iir(&with_primitives(source), entry, vec![])
}

struct SysrootCase(PathBuf);

impl SysrootCase {
    fn new(source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-param-trait-shorthand-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("main.fl"), source).unwrap();
        Self(path)
    }

    fn library_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }

    fn build(&self) -> Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args([
                "build",
                "main.fl",
                "--output",
                "program",
                "--discard-result",
                "--sysroot",
                Self::library_dir().to_str().unwrap(),
                "--cache-dir",
                "/tmp/luna-cache",
            ])
            .output()
            .unwrap()
    }

    fn run_binary(&self) -> Output {
        ProcessCommand::new(self.0.join("program"))
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

impl Drop for SysrootCase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn single_and_multi_instance_parameterized_trait_member_shorthand() {
    let source = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }

        struct Record { id: u32 }
        struct SensorNode { channel: u32 }

        impl FormatLabel<.json> for Record {
            fn label(*self) -> str { "json" }
        }
        impl FormatLabel<.text> for Record {
            fn label(*self) -> str { "text" }
        }
        impl FormatLabel<.text> for SensorNode {
            fn label(*self) -> str { "sensor-node" }
        }

        fn run_json() -> str {
            let record = Record { id: 7 };
            record.label<.json>()
        }

        fn run_text() -> str {
            let record = Record { id: 7 };
            record.label<.text>()
        }

        fn run_sensor() -> str {
            let node = SensorNode { channel: 1 };
            node.label<.text>()
        }
    "#;
    assert_eq!(run_iir(source, "run_json"), Value::String("json".into()));
    assert_eq!(run_iir(source, "run_text"), Value::String("text".into()));
    assert_eq!(
        run_iir(source, "run_sensor"),
        Value::String("sensor-node".into())
    );
}

#[test]
fn named_and_default_parameterized_trait_shorthand() {
    let source = r#"
        trait FormatLabel
        where .format: Symbol = .text
        {
            fn label(*self) -> str;
        }

        struct Record {}

        impl FormatLabel<.format = .json> for Record {
            fn label(*self) -> str { "json" }
        }
        impl FormatLabel<.format = .text> for Record {
            fn label(*self) -> str { "text" }
        }

        fn run_named() -> str {
            let r = Record {};
            r.label<.format = .json>()
        }

        fn run_default() -> str {
            let r = Record {};
            r.label<>()
        }
    "#;
    assert_eq!(run_iir(source, "run_named"), Value::String("json".into()));
    assert_eq!(run_iir(source, "run_default"), Value::String("text".into()));
}

#[test]
fn open_parameter_blanket_impl_supports_shorthand() {
    let source = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> Symbol;
        }

        struct Node {}

        impl FormatLabel<F> for Node
        where F: Symbol
        {
            fn label(*self) -> Symbol { F }
        }

        fn run() -> bool {
            let n = Node {};
            n.label<.alpha>() == .alpha and n.label<.beta>() == .beta
        }
    "#;
    assert_eq!(run_iir(source, "run"), Value::Bool(true));
}

#[test]
fn subject_only_capability_excludes_unrelated_blanket_trait() {
    let source = r#"
        trait Marker {}
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }
        trait OtherLabel
        where tag: Symbol
        {
            fn label(*self) -> str;
        }

        struct Node {}

        impl FormatLabel<.text> for Node {
            fn label(*self) -> str { "node-text" }
        }
        impl OtherLabel<K> for T
        where T :- Marker, K: Symbol
        {
            fn label(*self) -> str { "other" }
        }

        fn run() -> str {
            let n = Node {};
            n.label<.text>()
        }
    "#;
    assert_eq!(run_iir(source, "run"), Value::String("node-text".into()));
}

#[test]
fn parameterized_trait_with_generic_method_layering_and_inference() {
    let source = r#"
        trait Codec
        where format: Symbol
        {
            fn encode(*self, value: T) -> T where T;
            fn decode(*self, fallback: T) -> T where T;
        }

        struct Wire {}

        impl Codec<.json> for Wire {
            fn encode(*self, value: T) -> T where T { value }
            fn decode(*self, fallback: T) -> T where T { fallback }
        }
        impl Codec<.text> for Wire {
            fn encode(*self, value: T) -> T where T { value }
            fn decode(*self, fallback: T) -> T where T { fallback }
        }

        fn run() -> bool {
            let w = Wire {};
            let a = w.encode<.json>(true);
            let b = w.decode<.text><bool>(true);
            let c = w.as(Codec<.json>).decode<bool>(true);
            a and b and c
        }
    "#;
    assert_eq!(run_iir(source, "run"), Value::Bool(true));
}

#[test]
fn generic_context_capabilities_with_parameterized_trait_shorthand() {
    let source = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }

        struct Record {}
        impl FormatLabel<.json> for Record {
            fn label(*self) -> str { "json" }
        }
        impl FormatLabel<.text> for Record {
            fn label(*self) -> str { "text" }
        }

        fn show_both(x: *T) -> bool
        where T :- FormatLabel<.json> + FormatLabel<.text>
        {
            x.label<.json>() == "json" and x.label<.text>() == "text"
        }

        fn show_single(x: *T) -> str
        where T :- FormatLabel<.text>
        {
            x.label<.text>()
        }

        fn run() -> bool {
            let r = Record {};
            show_both(r.ref) and show_single(r.ref) == "text"
        }
    "#;
    assert_eq!(run_iir(source, "run"), Value::Bool(true));

    let missing_cap = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }
        fn bad(x: *T) -> str
        where T :- FormatLabel<.text>
        {
            x.label<.json>()
        }
    "#;
    let err = compile_err(missing_cap);
    assert!(
        err.contains("FormatLabel<'json>") && err.contains("not uniquely established"),
        "{err}"
    );
}

#[test]
fn receiver_adaptation_pointers_and_static_method_values() {
    let source = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }

        struct Record {}
        impl FormatLabel<.json> for Record {
            fn label(*self) -> str { "json" }
        }
        impl FormatLabel<.text> for Record {
            fn label(*self) -> str { "text" }
        }

        fn run() -> bool {
            let r = Record {};
            let p = r.ref;
            let pp = p.ref;
            let f: fn(*Record) -> str = Record.label<.json>;
            p.label<.text>() == "text"
                and pp.label<.json>() == "json"
                and Record.label<.text>(r.ref) == "text"
                and f(r.ref) == "json"
        }
    "#;
    assert_eq!(run_iir(source, "run"), Value::Bool(true));
}

#[test]
fn comptime_pure_trait_priority_with_parameterized_trait_shorthand() {
    let source = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(self) -> bool;
        }

        pure comptime trait ComptimeFormatLabel
        where format: Symbol
        {
            comptime fn label(self) -> bool;
        }

        struct Item {}

        impl FormatLabel<.json> for Item {
            fn label(self) -> bool { false }
        }
        comptime impl ComptimeFormatLabel<.json> for Item {
            comptime fn label(self) -> bool { true }
        }
        comptime impl ComptimeFormatLabel<.text> for Item {
            comptime fn label(self) -> bool { false }
        }

        comptime fn run() -> bool {
            Item {}.label<.json>() and not Item {}.label<.text>()
        }
    "#;
    let package = support::compile(&with_primitives(source));
    assert_eq!(
        luna::invocation::invoke(&package, "run", 100_000).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn associated_type_shorthand_on_parameterized_trait() {
    let source = r#"
        trait Tagged
        where tag: Symbol
        {
            assoc Output: Type;
        }

        struct Item {}
        impl Tagged<.flag> for Item {
            assoc Output: Type = bool;
        }
        impl Tagged<.text> for Item {
            assoc Output: Type = str;
        }

        fn run() -> bool {
            let a: Item.Output<.flag> = true;
            let b: Item.Output<.text> = "ok";
            a and b == "ok"
        }
    "#;
    assert_eq!(run_iir(source, "run"), Value::Bool(true));
}

#[test]
fn distinct_traits_never_disambiguate_by_trial_filling_clause_args() {
    let source = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }
        trait NumericLabel
        where code: u32
        {
            fn label(*self) -> str;
        }

        struct Record {}
        impl FormatLabel<.json> for Record {
            fn label(*self) -> str { "json" }
        }
        impl NumericLabel<1> for Record {
            fn label(*self) -> str { "one" }
        }

        fn run() -> str {
            let r = Record {};
            r.label<.json>()
        }
    "#;
    let err = compile_err(source);
    assert!(err.contains("ambiguous visible trait member"), "{err}");
}

#[test]
fn missing_instance_and_wrong_domain_and_non_generic_method_diagnostics() {
    let missing_instance = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }
        struct SensorNode {}
        impl FormatLabel<.text> for SensorNode {
            fn label(*self) -> str { "sensor-node" }
        }
        fn run() -> str {
            let node = SensorNode {};
            node.label<.xml>()
        }
    "#;
    let err = compile_err(missing_instance);
    assert!(
        err.contains("FormatLabel<'xml>") && err.contains("not uniquely established"),
        "{err}"
    );

    let wrong_domain = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }
        struct SensorNode {}
        impl FormatLabel<.text> for SensorNode {
            fn label(*self) -> str { "sensor-node" }
        }
        fn run() -> str {
            let node = SensorNode {};
            node.label<true>()
        }
    "#;
    let err = compile_err(wrong_domain);
    assert!(
        err.contains("Symbol") && !err.contains("not yet implemented"),
        "{err}"
    );

    let non_generic_inherent = r#"
        struct Plain {}
        impl Plain {
            fn label(*self) -> str { "plain" }
        }
        fn run() -> str {
            let p = Plain {};
            p.label<.text>()
        }
    "#;
    let err = compile_err(non_generic_inherent);
    assert!(
        err.contains("explicit instantiation requires a generic method")
            && !err.contains("type expression requires comptime elaboration not yet implemented"),
        "{err}"
    );

    let non_generic_trait_method_with_extra_args = r#"
        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }
        struct SensorNode {}
        impl FormatLabel<.text> for SensorNode {
            fn label(*self) -> str { "sensor-node" }
        }
        fn run() -> str {
            let node = SensorNode {};
            node.as(FormatLabel<.text>).label<.text>()
        }
    "#;
    let err = compile_err(non_generic_trait_method_with_extra_args);
    assert!(
        err.contains("method type argument count mismatch")
            && !err.contains("type expression requires comptime elaboration not yet implemented"),
        "{err}"
    );
}

#[test]
fn sysroot_derive_fn_and_stdlib_into_from_shorthand_execute_natively() {
    let source = r#"
        use std.prelude.*;

        trait FormatLabel
        where format: Symbol
        {
            fn label(*self) -> str;
        }

        derive fn json_label for FormatLabel<.json> {
            fn label(*self) -> str { "json" }
        }

        derive fn label_from_text(text: str) for FormatLabel<.text> {
            fn label(*self) -> str { text }
        }

        struct Record { id: u32 }
        struct SensorNode { channel: u32 }

        derive FormatLabel<.json>.use(json_label) for Record;
        derive FormatLabel<.text>.use(label_from_text("record-text")) for Record;
        derive FormatLabel<.text>.use(label_from_text("sensor-node")) for SensorNode;

        struct Wrapper { inner: SensorNode }
        impl Deref for Wrapper {
            assoc Target: Type = SensorNode;
            fn deref(*self) -> *SensorNode { self.inner }
        }

        fn main() {
            let node = SensorNode { channel: 1u32 }
            let record = Record { id: 7u32 }
            let wrapper = Wrapper { inner: SensorNode { channel: 2u32 } }
            let raw: u32 = 42u32;
            let wide: u64 = raw.into<u64>();
            let wide_via_ptr: u64 = raw.ref.into<u64>();
            let from_val: u64 = u64.from<u32>(9u32);
            let p = node.ref;
            println(
                "{}|{}|{}|{}|{}|{}|{}|{}",
                node.label<.text>(),
                p.label<.text>(),
                wrapper.label<.text>(),
                record.label<.json>(),
                record.label<.text>(),
                wide,
                wide_via_ptr,
                from_val
            );
        }
    "#;
    let case = SysrootCase::new(source);
    let build = case.build();
    assert!(
        build.status.success(),
        "build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = case.run_binary();
    assert!(
        run.status.success(),
        "binary failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "sensor-node|sensor-node|sensor-node|json|record-text|42|42|9"
    );
}
