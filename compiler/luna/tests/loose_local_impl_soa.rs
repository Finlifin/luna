//! End-to-end tests for loose-normalization comptime-local `struct`/`enum`/`newtype`/`impl`
//! publication, including `PairOf(T)`, ideal Struct-of-Arrays (`SoA(T)`), trait impl dispatch,
//! native LLVM codegen + execution, and coherence/orphan rejection.
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
        path
    }

    fn run_sysroot(&self, args: &[&str]) -> Output {
        let library = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
        Command::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .env("NO_COLOR", "1")
            .args(args)
            .args(["--build-target", "x86_64", "linux", "64", "--sysroot"])
            .arg(library)
            .output()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn pair_of_local_struct_inherent_and_trait_impl_runs_natively() {
    let sandbox = Sandbox::new("loose-pair-of");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

trait Tag {
    fn tag(*self) -> u32;
}

comptime fn PairOf(T: Type, tag_value: u32) -> Type {
    struct Pair {
        first: T,
        second: T,
    }

    impl Pair {
        pub fn get_first(*self) -> T {
            self.first.*
        }

        pub fn swapped(self) -> Self {
            Self {
                first: self.second,
                second: self.first,
            }
        }
    }

    impl Tag for Pair {
        fn tag(*self) -> u32 {
            tag_value
        }
    }

    Pair
}

typealias U32Pair = PairOf(u32, 11u32);
typealias BoolPair = PairOf(bool, 22u32);

fn main() -> i32 {
    let p = U32Pair { first: 10u32, second: 32u32 };
    if p.get_first() != 10u32 {
        return 1i32;
    }
    if p.as(Tag).tag() != 11u32 {
        return 2i32;
    }
    let swapped = p.swapped();
    if swapped.get_first() != 32u32 {
        return 3i32;
    }

    let b = BoolPair { first: false, second: true };
    if b.get_first() {
        return 4i32;
    }
    if b.as(Tag).tag() != 22u32 {
        return 5i32;
    }
    let b_swapped = b.swapped();
    if not b_swapped.get_first() {
        return 6i32;
    }

    0i32
}
"#,
    );

    let bin = sandbox.0.join("pair_of_bin");
    let build = sandbox.run_sysroot(&["build", "main.fl", "-o", bin.to_str().unwrap()]);
    assert!(
        build.status.success(),
        "build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin).output().unwrap();
    assert!(
        run.status.success(),
        "binary exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn ideal_soa_with_struct_builder_and_local_impls_runs_natively() {
    let sandbox = Sandbox::new("loose-soa");
    sandbox.write(
        "main.fl",
        r#"
use std.prelude.*;

struct Column where T {
    first: T,
    second: T,
}

trait FieldCount {
    fn field_count(*self) -> usize;
}

comptime fn SoA(T: Type) -> Type {
    let names = T.struct_field_names();
    let types = T.struct_field_types().map(|field| Column<field>);
    let count = meta.to_usize(names.length());

    var builder = meta.StructBuilder.new(.name = .SoAStorage);
    let added = builder.add_fields(names, types);
    assumes added;
    let Storage = builder.Build();

    impl Storage {
        pub fn column_count(*self) -> usize {
            count
        }
    }

    impl FieldCount for Storage {
        fn field_count(*self) -> usize {
            count
        }
    }

    Storage
}

struct Point {
    x: u32,
    y: u32,
}

struct Color {
    r: u8,
    g: u8,
    b: u8,
}

typealias PointSoA = SoA(Point);
typealias ColorSoA = SoA(Color);

fn main() -> i32 {
    let pts = PointSoA {
        x: Column<u32> { first: 1u32, second: 2u32 },
        y: Column<u32> { first: 10u32, second: 20u32 },
    };
    if pts.column_count() != 2usize {
        return 1i32;
    }
    if pts.as(FieldCount).field_count() != 2usize {
        return 2i32;
    }
    if pts.x.first != 1u32 or pts.y.second != 20u32 {
        return 3i32;
    }

    let cols = ColorSoA {
        r: Column<u8> { first: 255u8, second: 0u8 },
        g: Column<u8> { first: 128u8, second: 64u8 },
        b: Column<u8> { first: 0u8, second: 32u8 },
    };
    if cols.column_count() != 3usize {
        return 4i32;
    }
    if cols.as(FieldCount).field_count() != 3usize {
        return 5i32;
    }
    if cols.g.second != 64u8 {
        return 6i32;
    }

    0i32
}
"#,
    );

    let bin = sandbox.0.join("soa_bin");
    let build = sandbox.run_sysroot(&["build", "main.fl", "-o", bin.to_str().unwrap()]);
    assert!(
        build.status.success(),
        "build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin).output().unwrap();
    assert!(
        run.status.success(),
        "binary exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn local_impl_rejects_orphan_and_overlapping_coherence_violations() {
    let orphan_sandbox = Sandbox::new("loose-orphan-err");
    orphan_sandbox.write(
        "main.fl",
        r#"
comptime fn BadOrphan() -> Type {
    impl u32 {
        pub fn bogus(*self) -> u32 {
            0u32
        }
    }
    u32
}

typealias Bad = BadOrphan();

fn main() -> i32 {
    0i32
}
"#,
    );
    let orphan_out = orphan_sandbox.run_sysroot(&["check", "main.fl"]);
    assert!(
        !orphan_out.status.success(),
        "expected orphan local impl to be rejected, got success:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&orphan_out.stdout),
        String::from_utf8_lossy(&orphan_out.stderr)
    );

    let overlap_sandbox = Sandbox::new("loose-overlap-err");
    overlap_sandbox.write(
        "main.fl",
        r#"
trait Marker {
    fn mark(*self) -> u32;
}

comptime fn BadOverlap() -> Type {
    struct Local {
        value: u32,
    }

    impl Marker for Local {
        fn mark(*self) -> u32 {
            1u32
        }
    }

    impl Marker for Local {
        fn mark(*self) -> u32 {
            2u32
        }
    }

    Local
}

typealias Bad = BadOverlap();

fn main() -> i32 {
    0i32
}
"#,
    );
    let overlap_out = overlap_sandbox.run_sysroot(&["check", "main.fl"]);
    assert!(
        !overlap_out.status.success(),
        "expected overlapping local trait impl to be rejected, got success:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&overlap_out.stdout),
        String::from_utf8_lossy(&overlap_out.stderr)
    );
}
