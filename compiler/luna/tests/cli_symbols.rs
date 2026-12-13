use std::io::Write;
use std::process::{Command, Stdio};

const BUMP: &str = "_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb";

#[test]
fn demangle_fl3_and_pass_through_other_lines() {
    let out = Command::new(env!("CARGO_BIN_EXE_luna"))
        .args(["demangle", "-v", BUMP, "_FL3F", "_FL4F", "main"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "demo.math.bump [fn, u2lg3vc4ejhe5isyhjcos5aap6ocasxb]\n_FL3F [Malformed]\n_FL4F [UnknownVersion]\nmain [Foreign]\n"
    );
    let mut proc = Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("demangle")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(proc.stdin.take().unwrap(), "main\n{BUMP}\n_FL3F").unwrap();
    let out = proc.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"main\ndemo.math.bump\n_FL3F\n");
}
