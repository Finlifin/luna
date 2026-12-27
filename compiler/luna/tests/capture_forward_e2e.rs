//! Capturing misses suspend the parent until the enclosing handler resumes or aborts.
mod common;

use std::{fs, path::Path, process::Command};

use fcu_iir::OptimizationLevel;
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

#[test]
fn capturing_misses_resume_abort_and_rebind() {
    let src = r#"
use builtin.Continuation;

effect step(x: i32, catch k: Continuation) -> i32;
fn source() -> #step i32 {
    let first = step(1i32)#;
    let second = step(first)#;
    step(second)# + 1i32
}
fn inner() -> #step i32 {
    source()# { step(x, k) if x == 11i32 => { resume (x + 20i32); }, }
}
fn middle() -> #step i32 {
    inner()# { step(0i32, k) => { resume 100i32; }, }
}
fn repeated() -> i32 {
    middle()# { step(x, k) => { resume (x + 10i32); }, }
}

struct Trace { log: *i32, digit: i32, }
impl Drop for Trace {
    fn drop(*self) {
        let value = self.log.*.*;
        self.log.*.* = value * 10i32 + self.digit.*;
    }
}
fn body(log: *i32) -> #step i32 {
    let a = Trace { log: log, digit: 1i32 };
    let answer = step(20i32)#;
    answer + a.digit
}
fn guarded(log: *i32) -> #step i32 {
    let b = Trace { log: log, digit: 2i32 };
    let answer = body(log)# { step(x, k) if x < 10i32 => { resume (x + 7i32); }, };
    answer + b.digit
}
fn abandon(log: *i32) -> i32 {
    guarded(log)# { step(x, _) => x + 22i32, }
}

enum Reply { paused(Continuation), done(i32), }
fn suspended() -> #step Reply {
    let x = step(5i32)#;
    let y = step(x)#;
    Reply.done(y + 1i32)
}
fn once() -> #step Reply {
    suspended()# { step(x, k) if x == 40i32 => { resume (x + 1i32); }, }
}
^attrs.compilation.inline_never
fn escape() -> Reply {
    once()# { step(_, k) => Reply.paused(k), }
}
fn reenter() -> i32 {
    let first = escape();
    first match {
        Reply.done(_) => 1i32,
        Reply.paused(k) => {
            var input = 40i32;
            var output = Reply.done(0i32);
            let ctrl = unsafe { k.resume_raw(builtin.mem.ptr_addr(input.ref), builtin.mem.ptr_addr(output.ref)) };
            if ctrl != 0usize { return 2i32; }
            output match {
                Reply.done(value) => value,
                Reply.paused(rest) => { unsafe { rest.abort_raw(); } 3i32 },
            }
        },
    }
}

effect inspect(x: T, catch k: Continuation) -> i32 where T;
fn invoke(counter: *i32) -> #inspect<i32> i32 {
    inspect<i32>(do { counter.* += 1i32; 20i32 })#
}
fn specific(counter: *i32) -> #[inspect<bool>, inspect<i32>] i32 {
    let x = invoke(counter)# {
        inspect<i32>(value, k) if value == 0i32 => { resume 4i32; },
    };
    x + inspect<bool>(true)#
}
fn keyed(counter: *i32) -> i32 {
    specific(counter)# {
        inspect<bool>(_, k) => { resume 22i32; },
        inspect<i32>(x, k) => { resume x; },
    }
}

pub fn main() -> i32 {
    if repeated() != 42i32 { return 1i32; }
    var log = 0i32;
    if abandon(log.ref) != 42i32 { return 2i32; }
    if log != 12i32 { return 3i32; }
    if reenter() != 42i32 { return 4i32; }
    var count = 0i32;
    if keyed(count.ref) != 42i32 or count != 1i32 { return 5i32; }
    0i32
}
"#;
    let root = common::TempDir::new("capture_forward");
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
        .unwrap_or_else(|e| panic!("capturing forwarding build at {opt_level:?} failed: {e}"));
        let output = Command::new(&exe).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{opt_level:?}: {output:?}");
    }
}
