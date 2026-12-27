//! Guarded providers select evidence at installation, including before a suspend.
mod common;

use std::{fs, path::Path, process::Command};

use fcu_iir::OptimizationLevel;
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

#[test]
fn guarded_direct_passing_installation() {
    let src = r#"
^attrs.effects.direct_passing
effect setting() -> i32;
fn twice() -> #setting i32 { setting()# + setting()# }
fn choose(enabled: bool) -> #setting i32 {
    twice()# { setting() if enabled => 3i32, }
}
fn source() -> #setting i32 {
    choose(false)# + choose(true)# + setting()#
}
fn record(checks: *i32, value: bool) -> bool { checks.* += 1i32; value }
fn ordered(which: i32) -> i32 {
    var checks = 0i32;
    var runs = 0i32;
    let sum = twice()# {
        setting() if record(checks.ref, which == 1i32) => { runs += 1i32; 4i32 },
        setting() if record(checks.ref, which == 2i32) => { runs += 1i32; 5i32 },
        setting() => { runs += 1i32; 6i32 },
    };
    sum + 10i32 * checks + 100i32 * runs
}

^attrs.effects.direct_passing
effect ping();
fn touch() -> #ping i32 {
    ping()#;
    ping()#;
    0i32
}
fn inner(enabled: bool) -> #ping i32 {
    var count = 0i32;
    let _ = touch()# { ping() if enabled => { count += 1i32; }, };
    count
}
fn pings() -> #ping i32 { inner(false)# * 10i32 + inner(true)# }

struct Counter { drops: i32, }
struct Tracked { ctr: *Counter, }
impl Drop for Tracked {
    fn drop(*self) { self.ctr.*.drops.* = self.ctr.*.drops.* + 1i32; }
}
^attrs.effects.direct_passing
effect acquire() -> Tracked;
fn request(consume: bool) -> #acquire i32 {
    if consume {
        let t = acquire()#;
        let _ = t;
    }
    0i32
}
fn maybe(c: *Counter, enabled: bool, consume: bool) -> #acquire i32 {
    request(consume)# { acquire() if enabled => Tracked { ctr: c }, }
}
fn drops(enabled: bool, consume: bool) -> i32 {
    var outer = Counter { drops: 0i32 };
    var local = Counter { drops: 0i32 };
    let _ = maybe(local.ref, enabled, consume)# {
        acquire() => Tracked { ctr: outer.ref },
    };
    outer.drops * 10i32 + local.drops
}

fn early(enabled: bool) -> i32 {
    twice()# {
        setting() if enabled => return 9i32,
        setting() => 4i32,
    }
}
effect ask(catch k: builtin.Continuation) -> i32;
fn suspended() -> #[ask, setting] i32 {
    let before = setting()#;
    let pause = ask()#;
    before + pause + setting()#
}
fn dynamic(enabled: bool) -> #[ask, setting] i32 {
    suspended()# { setting() if enabled => 5i32, }
}
fn resumed(enabled: bool) -> i32 {
    dynamic(enabled)# {
        setting() => 11i32,
        ask(k) => resume 1i32,
    }
}

pub fn main() -> i32 {
    var installed = 0i32;
    let total = source()# { setting() => { installed += 1i32; 12i32 }, };
    if total != 42i32 or installed != 1i32 { return 1i32; }
    if ordered(1i32) != 118i32 or ordered(2i32) != 130i32 or ordered(3i32) != 132i32 { return 2i32; }
    let count = pings()# { ping() => { installed += 1i32; }, };
    if count != 1i32 or installed != 2i32 { return 3i32; }
    if drops(false, false) != 10i32 or drops(false, true) != 10i32 { return 4i32; }
    if drops(true, false) != 11i32 or drops(true, true) != 11i32 { return 5i32; }
    if early(false) != 8i32 or early(true) != 9i32 { return 6i32; }
    if resumed(false) != 23i32 or resumed(true) != 11i32 { return 7i32; }
    0i32
}
"#;
    let root = common::TempDir::new("dp_guard");
    let entry = root.join("main.fl");
    fs::write(&entry, src).unwrap();
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../library")
        .canonicalize()
        .unwrap();
    for opt_level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let exe = root.join(format!("prog_{opt_level:?}"));
        build_path_fcu(
            &entry,
            &sysroot,
            common::native_cache_dir(),
            &exe,
            FcuBuildOptions {
                opt_level,
                jobs: 1,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        )
        .unwrap_or_else(|e| panic!("direct_passing build at {opt_level:?} failed: {e}"));
        let output = Command::new(&exe).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{opt_level:?}: {output:?}");
    }
}
