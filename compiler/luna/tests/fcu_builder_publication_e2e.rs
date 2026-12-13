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
    m.set_stage(meta.FunctionStage.comptime_fn);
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
