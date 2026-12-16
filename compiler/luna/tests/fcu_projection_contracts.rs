//! Cross-boundary projection tests. Private calls use inferred summaries and
//! public calls can only use guarantees from the signature.

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::{fs, path::Path};

use luna::fcu_driver::check_path_fcu;

#[test]
fn projection_contracts_preserve_the_root_and_every_field() {
    let dir = TempDir::new("projection");
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let check = |name: &str, source: &str, n: usize, expected: &[&str]| {
        let path = dir.join(format!("{name}.fl"));
        fs::write(&path, source).unwrap();
        let report = check_path_fcu(&path, &sysroot, &dir.join("cache"), 2).unwrap();
        let diagnostics = report.diagnostics.join("\n");
        assert_eq!(report.error_count as usize, n, "{name}\n{diagnostics}");
        for needle in expected {
            assert!(
                diagnostics.contains(needle),
                "{name}: missing {needle}\n{diagnostics}"
            );
        }
    };

    let named_view = r#"
struct Leaf { n: i32, m: i32 }
impl Leaf {
    pub fn get(*self) -> i32
    where outcomes read(self.value_view())
    {
        self.n.*
    }
    pub spec fn value_view(*self) -> MemoryView { self.n'refcell }
}
"#;
    check("named_view", named_view, 0, &[]);
    check(
        "named_view_sibling",
        &named_view.replace("self.n.*", "self.m.*"),
        1,
        &["[E7301]", "read(self.m)"],
    );

    check(
        "nested",
        r#"struct Leaf { tag: i32, number: i32 }
struct Pair { a: Leaf, b: Leaf }
pub fn allowed(p: *Pair) -> &p.b *i32
where outcomes write(p.b)
{
    p.b.number.* = 9i32;
    p.b.number
}
pub fn sibling(p: *Pair) -> &p.a.number *i32
where outcomes write(p.a.number)
{
    p.b.number.* = 9i32;
    p.b.number
}
pub fn peer(p: *Pair)
where outcomes write(p.a)
{
    p.b.number.* = 9i32;
}
pub fn same_parent(p: *Pair) -> &p.b.tag *i32 {
    p.b.number
}
"#,
        4,
        &["[E7301]", "write(p.b.number)", "[E7304]", "&p.b.number"],
    );

    check(
        "synthetic_nominal",
        r#"comptime fn Make() -> Type {
    let draft = meta.StructBuilder.new(.name = .Pair);
    draft.add_field(.left, i32);
    draft.add_field(.right, i32);
    draft.Build()
}
typealias Pair = Make();
pub fn project(p: *Pair) -> &p.left *i32 {
    p.right
}
impl Pair {
    pub fn select(*self) -> &self.left *i32 {
        self.right
    }
}
fn main() -> i32 {
    let pair = Pair { left: 11i32, right: 22i32 }
    project(pair.ref).* + Pair.select(pair.ref).*
}
"#,
        2,
        &["[E7304]", "&self.right", "&p.right"],
    );

    let public = r#"struct Leaf { tag: i32, number: i32 }
struct Pair { a: Leaf, b: Leaf }
pub fn point(p: *Leaf) -> &p.number *i32 {
    p.number
}
pub fn select(p: *Pair) -> &p.b.number *i32 {
    point(p.b)
}
pub fn set(p: *Leaf)
where outcomes write(p.number)
{
    p.number.* = 9i32;
}
pub fn update(p: *Pair)
where outcomes write(p.b.number)
{
    set(p.b);
}
pub fn get(p: *Leaf) -> i32
where outcomes read(p.number)
{
    p.number.*
}
pub fn read_back(p: *Pair) -> i32
where outcomes read(p.b)
{
    get(p.b)
}
"#;
    let private = public
        .replace(
            "pub fn point(p: *Leaf) -> &p.number",
            "fn point(p: *Leaf) ->",
        )
        .replace(
            "pub fn set(p: *Leaf)\nwhere outcomes write(p.number)",
            "fn set(p: *Leaf)",
        )
        .replace(
            "pub fn get(p: *Leaf) -> i32\nwhere outcomes read(p.number)",
            "fn get(p: *Leaf) -> i32",
        );

    for (kind, source) in [("public", public), ("private", private.as_str())] {
        check(kind, source, 0, &[]);
        let wrong = source
            .replace("p.b.number", "p.a.number")
            .replace("read(p.b)", "read(p.a)");
        check(
            &format!("{kind}_wrong"),
            &wrong,
            3,
            &[
                "[E7301]",
                "write(p.b.number)",
                "read(p.b.number)",
                "[E7304]",
                "&p.b.number",
            ],
        );
    }
}
