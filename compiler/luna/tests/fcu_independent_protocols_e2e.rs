//! The literal syntax chooses a protocol identity before implementation lookup.
mod common;

use common::{TempDir, shared_cache_dir};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn sysroot() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library")
}

#[test]
fn identical_literal_member_names_select_independent_implementations() {
    let dir = TempDir::new("literal_protocols");
    let entry = dir.join("main.fl");
    let output = dir.join("dual_literal");
    fs::write(
        &entry,
        r#"
struct Size { value: i32 }

comptime impl ComptimeLiteralInto<.px, Size> for Integer {
    pure comptime fn literal_into(comptime value: Integer) -> Size {
        Size { value: 31i32 }
    }
}

impl LiteralInto<.px, Size> for Integer {
    pure fn literal_into(comptime value: Integer) -> Size {
        Size { value: 11i32 }
    }
}

const WIDTH: i32 = comptime {
    let size = 1px;
    size.value
}

pub fn main() -> i32 {
    let size: Size = 1px;
    WIDTH + size.value
}
"#,
    )
    .unwrap();
    build_path_fcu(
        &entry,
        &sysroot(),
        shared_cache_dir(),
        &output,
        FcuBuildOptions {
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .expect("both literal protocols should be usable through the public prelude");
    assert_eq!(Command::new(output).status().unwrap().code(), Some(42));
}

#[test]
fn runtime_literals_cannot_borrow_an_unrelated_or_comptime_implementation() {
    let dir = TempDir::new("missing_literal_protocol");
    for (name, implementation) in [
        (
            "unrelated",
            r#"
trait Conversion where suffix: Symbol, R: Type {
    pure fn literal_into(comptime value: Self) -> R;
}
impl Conversion<.px, Size> for Integer {
    pure fn literal_into(comptime value: Integer) -> Size { Size {} }
}
"#,
        ),
        (
            "comptime_only",
            r#"
comptime impl ComptimeLiteralInto<.px, Size> for Integer {
    pure comptime fn literal_into(comptime value: Integer) -> Size { Size {} }
}
"#,
        ),
    ] {
        let entry = dir.join(format!("{name}.fl"));
        fs::write(
            &entry,
            format!("struct Size {{}}\n{implementation}\npub fn read() -> Size {{ 1px }}\n"),
        )
        .unwrap();
        let diagnostics = match check_path_fcu(&entry, &sysroot(), shared_cache_dir(), 2) {
            Ok(report) => report.diagnostics.join("\n"),
            Err(diagnostics) => diagnostics,
        };
        assert!(
            diagnostics.contains("unknown literal suffix `px`"),
            "{name}: {diagnostics}"
        );
    }
}
