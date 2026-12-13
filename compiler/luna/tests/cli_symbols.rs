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

#[test]
fn rejects_conflicting_or_inapplicable_debug_flags() {
    for args in [
        &["dump", "demo.fl", "--emit", "ast", "-g"][..],
        &["build", "demo.fl", "-o", "demo", "-g", "-g0"],
        &[
            "build",
            "demo.fl",
            "-o",
            "demo",
            "--debug-output",
            "separate",
        ],
        &[
            "dump",
            "demo.fl",
            "--emit",
            "llvm",
            "-g",
            "--debug-output",
            "separate",
        ],
        &["symbolize", "--address", "0x123"],
        &[
            "symbolize",
            "--object",
            "foo",
            "--address",
            "0x123",
            "--lookup",
            "bar",
        ],
        &["build", "demo.fl", "-o", "demo", "--debug-info", "bad"],
        &[
            "build",
            "demo.fl",
            "-o",
            "demo",
            "-g",
            "--remap-path-prefix",
            "a=b",
            "--remap-path-prefix",
            "a=c",
        ],
    ] {
        assert!(
            luna::cli::parse(args.iter().map(Into::into)).is_err(),
            "{args:?}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn source_to_llvm_keeps_fl3_names_and_distinguishes_debug_levels() {
    use std::fs;
    use std::path::Path;
    let root = std::env::temp_dir().join(format!(
        "luna-dwarf-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let src = root.join("demo.fl");
    let code = r#"fn bump(x: u32) -> u32 {
    let y = x +% 1u32;
    y
}

struct Pair {
    left: u8,
    right: u32,
}

fn sum(p: Pair, extra: *u32) -> u32 {
    p.right +% extra.*
}

pub fn main() -> u32 {
    let extra = 1u32;
    let p = Pair { left: 7u8, right: 41u32 }
    bump(sum(p, extra.ref))
}
"#;
    fs::write(&src, code).unwrap();
    let dump = |flags: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_luna"))
            .arg("dump")
            .arg(&src)
            .args(["--emit", "llvm", "--sysroot"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library"))
            .arg("--cache-dir")
            .arg(root.join("cache"))
            .args(["-j", "4"])
            .args(flags)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let name = |ir: &str| {
        ir.lines()
            .filter(|l| l.starts_with("define "))
            .find_map(|l| {
                let s = l.split_once('@')?.1.split_once('(')?.0;
                (fcu_iir::fl3::decode(s).ok()?.name == "demo.bump").then(|| s.to_owned())
            })
            .unwrap()
    };
    let ir = dump(&["-g0"]);
    assert!(!ir.contains("!dbg"));
    let sym = name(&ir);
    let full = dump(&[
        "-g",
        "--remap-path-prefix",
        &format!("{}=/src", root.display()),
    ]);
    assert_eq!(name(&full), sym);
    assert!(!full.contains(root.to_str().unwrap()));
    for marker in [
        r#"!DIFile(filename: "demo.fl", directory: "/src")"#,
        r#"!DISubprogram(name: "demo.bump", linkageName: "_FL3"#,
        r#"DILocalVariable(name: "x", arg: 1"#,
        r#"DILocalVariable(name: "y""#,
        "DILexicalBlock(",
        "#dbg_declare(",
        "#dbg_value(",
        r#"DICompositeType(tag: DW_TAG_structure_type, name: "demo.Pair", size: 64"#,
        "DIDerivedType(tag: DW_TAG_pointer_type",
        "!DILocation(line: 2, column: 13,",
    ] {
        assert!(full.contains(marker), "missing {marker}: {full}");
    }
    assert!(
        full.lines()
            .any(|l| l.contains(r#"DW_TAG_member, name: "right""#) && l.contains("offset: 32")),
        "{full}"
    );
    fs::write(&src, format!("fn unrelated() {{}}\n{code}")).unwrap();
    let lines = dump(&["--debug-info", "lines"]);
    assert_eq!(name(&lines), sym);
    assert!(lines.contains("emissionKind: LineTablesOnly"));
    assert!(lines.contains("!DILocation(line: 3, column: 13,"));
    assert!(!lines.contains("DILocalVariable"));
    let exe = root.join("sample");
    let build = || {
        let out = Command::new(env!("CARGO_BIN_EXE_luna"))
            .arg("build")
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .args(["-g", "--debug-output", "separate", "--remap-path-prefix"])
            .arg(format!("{}=/src", root.display()))
            .arg("--sysroot")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library"))
            .arg("--cache-dir")
            .arg(root.join("cache"))
            .args(["-j", "4"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    build();
    assert!(Command::new(&exe).status().unwrap().success());
    let image = fs::read(&exe).unwrap();
    assert!(image.windows(14).any(|w| w == b".gnu_debuglink"));
    assert!(!image.windows(11).any(|w| w == b".debug_info"));
    let debug = root.join("sample.debug");
    let before = fs::read(&debug).unwrap();
    assert!(before.windows(6).any(|w| w == b"right\0"));
    // Same-length edit, unchanged storage, instruction stream and locations.
    let changed = fs::read_to_string(&src).unwrap().replace("right", "other");
    fs::write(&src, changed).unwrap();
    build();
    let mut info = fs::read(&debug).unwrap();
    assert!(info.windows(6).any(|w| w == b"other\0"));
    assert!(!info.windows(6).any(|w| w == b"right\0"));
    assert!(info.windows(11).any(|w| w == b".debug_info"));
    let query = |flag: &str, needle: &str| {
        Command::new(env!("CARGO_BIN_EXE_luna"))
            .args(["symbolize", "--object"])
            .arg(&exe)
            .args([flag, needle])
            .output()
            .unwrap()
    };
    let lookup = query("--lookup", "demo.bump");
    assert!(lookup.status.success(), "{lookup:?}");
    let text = String::from_utf8(lookup.stdout).unwrap();
    assert!(text.contains(&sym), "{text}");
    let addr = text.strip_prefix('[').unwrap().split_once(',').unwrap().0;
    let entry = query("--address", addr);
    assert!(entry.status.success(), "{entry:?}");
    assert!(
        String::from_utf8_lossy(&entry.stdout).contains("demo.bump  /src/demo.fl:2:"),
        "{entry:?}"
    );
    info.push(0);
    fs::write(&debug, &info).unwrap();
    let bad = query("--address", addr);
    assert!(
        !bad.status.success() && String::from_utf8_lossy(&bad.stderr).contains("does not match"),
        "{bad:?}"
    );
    fs::remove_dir_all(&root).unwrap();
}
