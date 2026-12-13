//! Lexical implementation visibility, publication and selection through the FCU driver.

use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use luna::fcu_driver::check_path_fcu;

struct Cases(PathBuf);

impl Cases {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-impl-scope-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn check(&self, name: &str, source: &str, expected: Option<&str>) {
        let entry = self.0.join(format!("{name}.fl"));
        fs::write(&entry, source).unwrap();
        let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
        let report = check_path_fcu(&entry, &sysroot, &self.0.join("cache"), 2).unwrap();
        let diagnostics = report.diagnostics.join("\n");
        match expected {
            None => assert!(!report.has_errors(), "{name}\n{diagnostics}"),
            Some(code) => assert!(
                report.has_errors() && diagnostics.contains(code),
                "{name} expected {code}\n{diagnostics}"
            ),
        }
    }
}

impl Drop for Cases {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const LOCAL: &str = "comptime impl Token { pub comptime fn answer() -> i32 = 17i32; }";
const MARK: &str = "impl Mark for Token { fn mark(self) -> i32 = 17i32; }";
const SUBJECT: &str = "struct Token {}\ntrait Mark { fn mark(self) -> i32; }";

#[test]
fn inherent_implementations_follow_the_statement_and_lexical_block() {
    let cases = Cases::new();
    for (name, body, expected) in [
        ("inside", format!("{LOCAL}\nToken.answer()"), None),
        (
            "before",
            format!("let n = Token.answer();\n{LOCAL}\nn"),
            Some("E2266"),
        ),
        (
            "after_block",
            format!(
                "let n = if true {{\n{LOCAL}\nToken.answer()\n}} else {{ 0i32 }};\nn + Token.answer()"
            ),
            Some("E2266"),
        ),
    ] {
        cases.check(name, &format!("struct Token {{}}\ncomptime fn evaluate() -> i32 {{\n{body}\n}}\nconst result = evaluate();\nfn main() -> i32 {{ result }}"), expected);
    }
    cases.check(
        "other",
        &format!(
            r#"
struct Token {{}}
comptime fn evaluate() -> i32 {{
    {LOCAL}
    Token.answer()
}}
const created = evaluate();
const result = Token.answer();
fn main() -> i32 {{ result }}
"#
        ),
        Some("E2266"),
    );
}

#[test]
fn local_trait_implementations_are_not_static_candidates() {
    let cases = Cases::new();
    let install = format!("comptime {{ {MARK} }}");
    for (name, body, expected) in [
        ("inside", format!("{install}\ntoken.mark()"), None),
        (
            "before",
            format!("let n = token.mark();\n{install}\nn"),
            Some("E2266"),
        ),
        (
            "duplicate",
            format!("{install}\n{install}\n1i32"),
            Some("E2601"),
        ),
    ] {
        cases.check(
            name,
            &format!("{SUBJECT}\nfn main() -> i32 {{\nlet token = Token {{}}\n{body}\n}}"),
            expected,
        );
    }
    cases.check(
        "other",
        &format!(
            r#"
{SUBJECT}
fn install() -> i32 {{
    {install}
    0i32
}}
fn main() -> i32 {{
    let token = Token {{}}
    token.mark()
}}
"#
        ),
        Some("E2266"),
    );
    cases.check(
        "collision",
        &format!("{SUBJECT}\n{MARK}\nfn main() -> i32 {{\n{install}\n1i32\n}}"),
        Some("E2601"),
    );
}

#[test]
fn duplicate_inherent_definitions_never_win_by_source_order() {
    let cases = Cases::new();
    for (a, b) in [(17, 29), (29, 17)] {
        cases.check(
            &format!("static_{a}"),
            &format!(
                r#"
struct Token {{}}
impl Token {{ pub fn answer() -> i32 = {a}i32; }}
impl Token {{ pub fn answer() -> i32 = {b}i32; }}
fn main() -> i32 {{ 0i32 }}
"#
            ),
            Some("E2601"),
        );
        cases.check(
            &format!("local_{a}"),
            &format!(
                r#"
struct Token {{}}
comptime fn evaluate() -> i32 {{
    comptime impl Token {{ pub comptime fn answer() -> i32 = {a}i32; }}
    comptime impl Token {{ pub comptime fn answer() -> i32 = {b}i32; }}
    Token.answer()
}}
const result = evaluate();
fn main() -> i32 {{ result }}
"#
            ),
            Some("E2601"),
        );
    }
    cases.check(
        "disjoint",
        r#"
struct Token {}
impl Token { pub fn first() -> i32 = 17i32; }
impl Token { pub fn second() -> i32 = 29i32; }
fn main() -> i32 { Token.first() + Token.second() }
"#,
        None,
    );
}

#[test]
fn committed_and_source_members_share_the_same_normalized_slot() {
    let cases = Cases::new();
    cases.check(
        "generated",
        r#"
struct Fallback {}
comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Boxed);
    draft.add_field(.value, i32);
    let ty = draft.Build();
    let block = meta.ImplBuilder.new_inherent(ty);
    let m = meta.FunctionBuilder.new(.answer, i32);
    m.set_body_source("17i32");
    block.add_method(m);
    block.publish() match {
        _! => {},
        error _ => return Fallback,
    }
    ty
}
typealias Made = Make();
impl Made { pub fn answer() -> i32 = 29i32; }
fn main() -> i32 { Made.answer() }
"#,
        Some("E2601"),
    );
}
