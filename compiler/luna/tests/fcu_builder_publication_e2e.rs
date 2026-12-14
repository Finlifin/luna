//! Verify generated definitions through the public meta builders and real sysroot.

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

const ECHO: &str = r#"
struct Fallback { alternate: i32 }

comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Boxed);
    draft.add_field(.generated, i32);
    let ty = draft.Build();
    let block = meta.ImplBuilder.new_inherent(ty);
    let m = meta.FunctionBuilder.new(.echo, *i32);
    m.set_visibility(meta.Visibility.public);
    m.add_param(meta.ParamSpec.new(.input, *i32));
    m.set_body_source("input");
    block.add_method(m);
    block.publish() match {
        _! => {},
        error _ => return Fallback,
    }
    ty
}

typealias Made = Make();
"#;

#[test]
fn uncalled_public_method_requires_a_return_source() {
    let p = Program::new(&format!("{ECHO}\nfn main() -> i32 {{ 0i32 }}"));
    for jobs in [1, 4] {
        let r = check_path_fcu(
            &p.0.join("main.fl"),
            &sysroot(),
            &p.0.join(format!("cache-{jobs}")),
            jobs,
        )
        .unwrap();
        assert_eq!(r.error_count, 1, "{:?}", r.diagnostics);
        assert!(
            r.diagnostics.iter().any(|d| d.contains("7304")),
            "{:?}",
            r.diagnostics
        );
    }
}

#[test]
fn package_method_can_infer_a_return_source() {
    let mut src = ECHO.replace("m.set_visibility(meta.Visibility.public);", "");
    src.push_str(
        r#"
fn main() -> i32 {
    let v = Made { generated: 19i32 }
    Made.echo(v.generated.ref).* - 19i32
}
"#,
    );
    Program::new(&src).run();
}

#[test]
fn rejected_batches_leave_the_first_method_and_allow_retry() {
    Program::new(
        r#"
struct Fallback { alternate: i32 }

comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Boxed);
    draft.add_field(.generated, i32);
    draft.set_repr(meta.TypeRepr.custom_aligned(3usize));
    draft.TryBuild() match {
        error meta.BuildErr.InvalidLayout => {},
        _ => return Fallback,
    }
    draft.set_repr(meta.TypeRepr.custom_aligned(32usize));
    let ty = draft.Build();

    let first = meta.ImplBuilder.new_inherent(ty);
    let a = meta.FunctionBuilder.new(.answer, i32);
    a.set_body_source("17i32");
    first.add_method(a);
    first.publish() match {
        _! => {},
        error _ => return Fallback,
    }

    let overlap = meta.ImplBuilder.new_inherent(ty);
    let b = meta.FunctionBuilder.new(.extra, i32);
    b.set_body_source("29i32");
    overlap.add_method(b);
    overlap.add_method(a);
    overlap.publish() match {
        error meta.BuildErr.ConflictingImpl => {},
        _ => return Fallback,
    }

    let retry = meta.ImplBuilder.new_inherent(ty);
    retry.add_method(b);
    retry.publish() match {
        _! => {},
        error _ => return Fallback,
    }
    ty
}

typealias Made = Make();

struct Pair { a: Made, b: Made }

fn main() -> i32 {
    if Type.align_of(Made) != 32usize or Type.size_of(Made) != 32usize {
        return 1i32;
    }
    var p = Pair { a: Made { generated: 17i32 }, b: Made { generated: 29i32 } }
    let left = unsafe { builtin.mem.ptr_addr(p.a.ref) }
    let right = unsafe { builtin.mem.ptr_addr(p.b.ref) }
    if right - left != 32usize or left % 32usize != 0usize {
        return 2i32;
    }
    Made.answer() + Made.extra() - 46i32
}
"#,
    )
    .run();
}

#[test]
fn unsupported_stage_and_foreign_target_report_distinct_errors() {
    Program::new(
        r#"
struct Record { value: i32 }

comptime fn status() -> i32 {
    let foreign = meta.ImplBuilder.new_inherent(i32);
    let m = meta.FunctionBuilder.new(.probe, i32);
    m.set_body_source("17i32");
    foreign.add_method(m);
    foreign.publish() match {
        error meta.BuildErr.OrphanViolation => {},
        _ => return 1i32,
    }
    let local = meta.ImplBuilder.new_inherent(Record);
    m.set_stage(meta.FunctionStage.quote_fn);
    local.add_method(m);
    local.publish() match {
        error meta.BuildErr.InvalidStage => 0i32,
        _ => 2i32,
    }
}

const code = status();
fn main() -> i32 { code }
"#,
    )
    .run();
}

#[test]
fn frozen_and_runtime_layout_queries_match_nested_storage() {
    Program::new(
        r#"
struct Trio { x: u64, y: u64, z: u64 }
typealias Wide = BitVec<257>;
struct Pair { a: Wide, b: Wide }
struct Wrap where T { item: T }

comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Aligned);
    draft.add_field(.item, u32);
    draft.set_repr(meta.TypeRepr.custom_aligned(32usize));
    draft.Build()
}
typealias Aligned = Make();

pure comptime fn measure() -> i32 {
    if Type.size_of(Trio) != 24usize or Type.size_of(Wrap<Trio>) != 24usize {
        return 1i32;
    }
    if Type.stride_of(BitVec<257>) != 48usize or Type.size_of(Wide) != 48usize {
        return 2i32;
    }
    if Type.bit_width_of(Wide) != 257usize or Type.field_offset_of(Pair, .b) != 48usize {
        return 3i32;
    }
    if Type.align_of(Aligned) != 32usize or Type.size_of(Aligned) != 32usize {
        return 4i32;
    }
    0i32
}

const frozen: i32 = measure();

fn main() -> i32 {
    if frozen != 0i32 {
        return frozen;
    }
    var pair = Pair { a: 0, b: 0 }
    let first = unsafe { builtin.mem.ptr_addr(pair.a.ref) }
    let second = unsafe { builtin.mem.ptr_addr(pair.b.ref) }
    let step = second - first;
    if step != Type.stride_of(Wide) or step != Type.stride_of(BitVec<257>) {
        return 5i32;
    }
    if step != Type.field_offset_of(Pair, .b) or Type.size_of(Pair) != 2usize * step {
        return 6i32;
    }
    if Type.bit_width_of(BitVec<257>) != 257usize or Type.size_of(Trio) != 24usize {
        return 7i32;
    }
    0i32
}
"#,
    )
    .run();
}

#[test]
fn meta_01_public_method_return_reachability_positive_and_negative() {
    // 1. Public generated method with explicit `add_return_reach(.input)` passes and runs natively.
    Program::new(
        r#"
struct Fallback { alternate: i32 }

comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Boxed);
    draft.add_field(.generated, i32);
    let ty = draft.Build();
    let block = meta.ImplBuilder.new_inherent(ty);

    let m = meta.FunctionBuilder.new(.echo, *i32);
    m.set_visibility(meta.Visibility.public);
    m.add_param(meta.ParamSpec.new(.input, *i32));
    m.add_return_reach(.input);
    m.set_body_source("input");
    block.add_method(m);

    let pick = meta.FunctionBuilder.new(.pick_first, *i32);
    pick.set_visibility(meta.Visibility.public);
    pick.add_param(meta.ParamSpec.new(.first, *i32));
    pick.add_param(meta.ParamSpec.new(.second, *i32));
    pick.add_return_reach(.first);
    pick.set_body_source("first");
    block.add_method(pick);

    -- Referencing a nonexistent parameter name must fail with `InvalidReachParam`.
    let bad = meta.FunctionBuilder.new(.bad_reach, *i32);
    bad.set_visibility(meta.Visibility.public);
    bad.add_param(meta.ParamSpec.new(.input, *i32));
    bad.add_return_reach(.missing);
    bad.set_body_source("input");
    bad.validate() match {
        error meta.BuildErr.InvalidReachParam => {},
        _ => return Fallback,
    }

    block.publish() match {
        _! => {},
        error _ => return Fallback,
    }
    ty
}

typealias Made = Make();

fn main() -> i32 {
    let a = Made { generated: 19i32 }
    let b = Made { generated: 7i32 }
    let r1 = Made.echo(a.generated.ref).*;
    let r2 = Made.pick_first(a.generated.ref, b.generated.ref).*;
    if r1 == 19i32 and r2 == 19i32 { 0i32 } else { 1i32 }
}
"#,
    )
    .run();

    // 2. Two same-typed pointer params: declaring `&first` but returning `second` must fail E7304.
    let p = Program::new(
        r#"
struct Fallback { alternate: i32 }

comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Boxed);
    draft.add_field(.generated, i32);
    let ty = draft.Build();
    let block = meta.ImplBuilder.new_inherent(ty);
    let pick = meta.FunctionBuilder.new(.wrong_pick, *i32);
    pick.set_visibility(meta.Visibility.public);
    pick.add_param(meta.ParamSpec.new(.first, *i32));
    pick.add_param(meta.ParamSpec.new(.second, *i32));
    pick.add_return_reach(.first);
    pick.set_body_source("second");
    block.add_method(pick);
    block.publish() match {
        _! => {},
        error _ => return Fallback,
    }
    ty
}

typealias Made = Make();
fn main() -> i32 { 0i32 }
"#,
    );
    let r = check_path_fcu(&p.0.join("main.fl"), &sysroot(), &p.0.join("cache"), 2).unwrap();
    assert!(
        r.error_count >= 1 && r.diagnostics.iter().any(|d| d.contains("7304")),
        "expected E7304 when returning undeclared param `second`, got: {:?}",
        r.diagnostics
    );
}

#[test]
fn meta_02_comptime_and_pure_comptime_method_publication() {
    const GEN_COMPTIME_METHODS: &str = r#"
struct Fallback { alternate: i32 }

comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Made);
    draft.add_field(.value, i32);
    let ty = draft.Build();

    let block = meta.ImplBuilder.new_inherent(ty);

    let answer = meta.FunctionBuilder.new(.answer, i32);
    answer.set_visibility(meta.Visibility.public);
    answer.set_stage(meta.FunctionStage.comptime_fn);
    answer.add_param(meta.ParamSpec.new(.input, i32));
    answer.set_body_source("input");
    block.add_method(answer);

    let named = meta.FunctionBuilder.new(.named, i32);
    named.set_visibility(meta.Visibility.public);
    named.set_stage(meta.FunctionStage.pure_comptime_fn);
    named.add_param(meta.ParamSpec.new(.input, i32, .is_named_optional = true, .default_source = "1i32"));
    named.set_body_source("input");
    block.add_method(named);

    let extract = meta.FunctionBuilder.new(.extract, i32);
    extract.set_visibility(meta.Visibility.public);
    extract.set_stage(meta.FunctionStage.comptime_fn);
    extract.add_param(meta.ParamSpec.new(meta.str_to_symbol("self"), ty));
    extract.set_body_source("self.value");
    block.add_method(extract);

    let twice = meta.FunctionBuilder.new(.twice, i32);
    twice.set_visibility(meta.Visibility.public);
    twice.set_stage(meta.FunctionStage.pure_comptime_fn);
    twice.add_param(meta.ParamSpec.new(.input, i32));
    twice.set_body_source("2i32 * input");
    block.add_method(twice);

    block.publish() match {
        _! => {},
        error _ => return Fallback,
    }
    ty
}

typealias Made = Make();
fn runtime_number() -> i32 = 21i32;
"#;

    // 1. Constant positional, named (explicit & default), and receiver inputs fold in runtime fn.
    Program::new(&format!(
        "{GEN_COMPTIME_METHODS}{}",
        r#"
fn main() -> i32 {
    let plain = Made.answer(19i32);
    let computed = Made.twice(17i32 + 4i32);
    let named = Made.named(.input = 9i32);
    let defaulted = Made.named();
    let receiver = Made { value: 8i32 }.extract();
    plain + computed + named + defaulted + receiver - 79i32
}
"#
    ))
    .run();

    // 2. Runtime-only inputs fail during check with E2268 across positional, named, and receiver.
    let p = Program::new(&format!(
        "{GEN_COMPTIME_METHODS}{}",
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
fn meta_03_trait_impl_publication_with_assoc_type_and_conflict_rollback() {
    Program::new(
        r#"
trait Measure {
    assoc Out: Type;
    fn measure(*self) -> Out;
}

struct Boxed { value: i32 }

comptime fn install_measure() -> i32 {
    -- Assoc binding on an inherent impl reports UnsupportedDeclaration (distinct from ConflictingImpl).
    let bad_inherent = meta.ImplBuilder.new_inherent(Boxed);
    bad_inherent.set_assoc_type(.Out, i32);
    bad_inherent.publish() match {
        error meta.BuildErr.UnsupportedDeclaration => {},
        _ => return 1i32,
    }

    -- Publish first trait impl for (Boxed, Measure) with `assoc Out = i32`.
    let first = meta.ImplBuilder.new_trait(Boxed, Measure);
    first.set_assoc_type(.Out, i32);
    let m1 = meta.FunctionBuilder.new(.measure, i32);
    m1.set_visibility(meta.Visibility.public);
    m1.add_param(meta.ParamSpec.new(meta.str_to_symbol("self"), *Boxed));
    m1.set_body_source("self.value.* + 10i32");
    first.add_method(m1);
    first.publish() match {
        _! => {},
        error _ => return 2i32,
    }

    -- Submitting a conflicting second trait impl must fail with ConflictingImpl and preserve first.
    let conflict = meta.ImplBuilder.new_trait(Boxed, Measure);
    conflict.set_assoc_type(.Out, i32);
    let m2 = meta.FunctionBuilder.new(.measure, i32);
    m2.set_visibility(meta.Visibility.public);
    m2.add_param(meta.ParamSpec.new(meta.str_to_symbol("self"), *Boxed));
    m2.set_body_source("999i32");
    conflict.add_method(m2);
    conflict.publish() match {
        error meta.BuildErr.ConflictingImpl => {},
        _ => return 3i32,
    }

    0i32
}

const installed: i32 = install_measure();

fn run_measure(x: *T) -> T.as(Measure).Out
where
    T,
    requires T :- Measure,
{
    x.measure()
}

fn main() -> i32 {
    if installed != 0i32 {
        return installed;
    }
    let b = Boxed { value: 32i32 }
    let res: i32 = run_measure(b.ref);
    res - 42i32
}
"#,
    )
    .run();
}
