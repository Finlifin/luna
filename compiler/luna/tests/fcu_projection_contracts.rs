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

    // Passing a borrowed key to a lookup must not attach the key to the
    // table. A real insertion with the same key still carries that view.
    let probes = r#"use std.collections.HashMap;
fn lookup(table: *HashMap<str, usize>, key: str) -> ?usize
where
    outcomes modify(table) and read(key'reach) and io_effect(),
{
    table.get_ref(key.ref)
}
"#;
    check("borrowed_probe", probes, 0, &[]);
    check(
        "stored_key",
        &probes.replace("table.get_ref(key.ref)", "table.insert(key, 1usize)"),
        1,
        &["E7301", "connect(key, table)"],
    );

    let decoded = r#"^attrs.layout.base_type(u8)
^attrs.layout.width(8usize)
^attrs.layout.discrete_tag
enum ByteClass {
    low: 0b0 (bits: BitVec<7>),
    high: 0b1 (bits: BitVec<7>),
}

pub fn decode(p: *ByteClass) -> ?BitVec<7> {
    let .high { bits } = p else { return null; }
    bits
}
"#;
    check("decoded_value", decoded, 0, &[]);
    let address = decoded
        .replace("?BitVec<7>", "&p ?*BitVec<7>")
        .replace("    bits\n", "    bits.ref\n");
    check("decoded_local", &address, 1, &["E7306"]);

    let product = r#"use std.prelude.*;
struct Table { rows: Vec<u32>, current: ?*u32, }
struct State { borrowed: *u32, owned: Table, other: *u32, }
struct Out { owned: Table, count: u32, }
struct Wrapper { inner: State, sibling: *u32, }
fn first(s: State) -> *u32 { s.borrowed }
fn finish(s: State) -> Out { Out { owned: s.owned, count: s.borrowed.* } }
pub fn run(left: *u32, right: *u32) -> RETURN_TYPE {
    var s = State {
        borrowed: left,
        owned: Table { rows: Vec<u32>.new(), current: null },
        other: right,
    };
    BODY
}
"#;
    for (name, result, body, error) in [
        (
            "owned",
            "Out",
            "Out { owned: s.owned, count: s.borrowed.* }",
            None,
        ),
        ("owned_call", "Out", "finish(s)", None),
        ("borrow", "&left *u32", "s.borrowed", None),
        ("borrow_call", "&left *u32", "first(s)", None),
        (
            "borrow_nested",
            "&left *u32",
            "let w = Wrapper { inner: s, sibling: right }; w.inner.borrowed",
            None,
        ),
        ("borrow_sibling", "&left *u32", "s.other", Some("E7304")),
        (
            "borrow_sibling_call",
            "&right *u32",
            "first(s)",
            Some("E7304"),
        ),
        (
            "borrow_write",
            "&left *u32",
            "s.borrowed = right; s.borrowed",
            Some("E7304"),
        ),
        (
            "borrow_local",
            "&left *u32",
            "var x = 42u32; s.borrowed = x.ref; s.borrowed",
            Some("E7306"),
        ),
        (
            "borrow_local_sibling",
            "&left *u32",
            "var x = 42u32; s.other = x.ref; s.borrowed",
            None,
        ),
    ] {
        let src = product.replace("RETURN_TYPE", result).replace("BODY", body);
        check(name, &src, usize::from(error.is_some()), error.as_slice());
    }

    // The abstract allocator state in realloc_effect can force a fallback
    // for read/write projections. It cannot add connections between the
    // two graphs merely because they could hold each other's pointers.
    let graphs = r#"use std.prelude.*;
use std.mem.realloc_effect;
struct Graph { data: Vec<u32>, borrowed: *u32, }
impl Graph {
    pub spec fn mutate_outcomes(*self) -> MemoryEffect =
        realloc_effect(self, self.data.buffer(), DefaultAllocator.default);
}
struct Frame { graph: Graph, }
pub fn edit(lhs: *Graph, rhs: *Graph)
where outcomes lhs.mutate_outcomes() and rhs.mutate_outcomes()
{
    lhs.data.push(3u32);
    rhs.data.push(4u32);
}
pub fn run(left: *Frame, right: *Frame)
where outcomes left.graph.mutate_outcomes() and right.graph.mutate_outcomes() and modify(left, right)
{
    edit(left.graph, right.graph);
}
"#;
    check("independent_graphs", graphs, 0, &[]);
    check(
        "declared_graph_connection",
        &graphs.replace(
            "and rhs.mutate_outcomes()",
            "and rhs.mutate_outcomes() and connect(lhs, rhs)",
        ),
        1,
        &["E7301", "connect(left, right)"],
    );
    check(
        "undeclared_graph_connection",
        &graphs.replace("lhs.data.push(3u32);", "lhs.borrowed.* = rhs.borrowed.*;"),
        1,
        &["E7301", "connect(rhs.borrowed.*, lhs)"],
    );

    let cache = r#"use std.prelude.*;
struct Plane { pixels: Vec<u8> }
struct Cache { plane: Plane, index: Vec<u8> }
impl Cache {
    pub fn bytes(*self) -> &self.plane.pixels.buffer() Slice<u8> = self.plane.pixels.as_slice();
}
fn read_after_growth(p: *Cache) -> u8 {
    let s = p.bytes();
    p.index.push(1u8);
    s[0usize].*
}
"#;
    let loaded = r#"use std.prelude.*;
struct Pair { a: Vec<u8>, b: *Vec<u8> }
pub fn first(p: *Pair) -> &p.a.buffer() Slice<u8> = p.a.as_slice();
pub fn change(p: *Pair)
where outcomes modify(p) and kill(.heap) and write(.heap) and read(.heap) and kill(p.b.buffer()) and system(),
{ p.b.push(1u8); }
fn run(p: *Pair) -> u8 {
    let s = first(p);
    change(p);
    s[0usize].*
}
"#;
    for _ in 0..2 {
        check("allocation_sibling", cache, 0, &[]);
        check(
            "allocation_stale",
            &cache.replace("p.index.push", "p.plane.pixels.push"),
            1,
            &["E7302"],
        );
        check(
            "allocation_wrong",
            &cache.replace("self.plane.pixels.as_slice", "self.index.as_slice"),
            1,
            &["E7304", "self.index"],
        );
        check("allocation_loaded_kill", loaded, 1, &["E7302"]);
        check(
            "allocation_loaded_view",
            &loaded.replace("a: Vec<u8>", "a: *Vec<u8>"),
            1,
            &["E7302"],
        );
    }

    let globals = r#"
static first: i32 = 1;
static var second: i32 = 2;
fn fetch() -> i32
where outcomes read(.global)
{
    first
}
fn update()
where outcomes write(.global)
{
    unsafe { second = 42; }
}
"#;
    check("global_root", globals, 0, &[]);
    // DR-0016 treats initialized immutable data as constant storage.
    // A wrong read root requires an actual mutable global read.
    check(
        "global_root_immutable",
        &globals.replace("read(.global)", "read(second'cell)"),
        0,
        &[],
    );
    check(
        "global_root_wrong",
        &globals
            .replace("static first:", "static var first:")
            .replace("    first\n", "    unsafe { first }\n")
            .replace("read(.global)", "read(second'cell)")
            .replace("write(.global)", "read(.global)"),
        2,
        &["read(first'cell)", "write(second'cell)"],
    );

    let storage = r#"use std.prelude.*;
pub fn pack(...xs: Slice<i32>) -> &xs Slice<i32> { xs }
fn main() -> i32 { let xs = pack(1, 2); xs.len().as(i32) }
"#;
    check("variadic_storage", storage, 0, &[]);
    check(
        "variadic_storage_escape",
        &format!("{storage}fn escape() -> Slice<i32> {{ pack(1, 2) }}"),
        1,
        &["cannot return"],
    );

    let qualified = r#"
trait State {
    spec fn region(*self) -> MemoryView { self }
    fn ptr(*self) -> &Self.as(State).region(self) *i32;
}
struct Data { n: i32, m: i32 }
impl State for Data {
    spec fn region(*self) -> MemoryView { self.n'refcell }
    fn ptr(*self) -> &Self.as(State).region(self) *i32 { self.m }
}
pub fn fetch(p: *A) -> &A.as(State).region(p) *i32 where A :- State { p.ptr() }
fn main() -> i32 { let d = Data { n: 42, m: 0 } fetch(d.ref).* }
"#;
    check("qualified_return", qualified, 1, &["self.m"]);
    check(
        "qualified_return_ok",
        &qualified.replace("{ self.m }", "{ self.n }"),
        0,
        &[],
    );

    let capacity = r#"
struct Buffer { len: usize, cap: usize }
impl Buffer {
    spec fn length(*self) -> usize = self.len.*;
    spec fn capacity(*self) -> usize = self.cap.*;
    pub fn grow(*self, additional: usize) -> i32
    where outcomes
        case:fits self.length() + additional <= self.capacity() => read(self),
        case:grow else => modify(self),
    {
        let size = self.len.*;
        if size + additional <= self.cap.* { self.cap.* = 0usize; 41 } else { self.cap.* = size + additional; 42 }
    }
}
fn main() -> i32 { var buf = Buffer { len: 1usize, cap: 2usize } buf.grow(2usize) }
"#;
    check("write_in_read_case", capacity, 1, &["[E7301]", "case:fits"]);
    check(
        "write_in_else",
        &capacity.replace("self.cap.* = 0usize; ", ""),
        0,
        &[],
    );

    let nested = capacity
        .replace("struct Buffer { len: usize,", "struct Size { len: usize } impl Size { spec fn get(*self) -> usize = self.len.*; } struct Buffer { size: Size,")
        .replace("length(*self) -> usize = self.len.*", "length(*self) -> usize = self.size.get()")
        .replace("let size = self.len.*", "let size = self.size.len.*")
        .replace("len: 1usize", "size: Size { len: 1usize }");
    check("nested_read_case", &nested, 1, &["[E7301]", "case:fits"]);
    check(
        "nested_write_case",
        &nested.replace("self.cap.* = 0usize; ", ""),
        0,
        &[],
    );

    let after_join = capacity.replace(
        "if size + additional <= self.cap.* { self.cap.* = 0usize; 41 } else { self.cap.* = size + additional; 42 }",
        "let result = if size + additional <= self.cap.* { 41 } else { 42 } self.cap.* = size; result",
    );
    check(
        "write_after_join",
        &after_join,
        1,
        &["[E7301]", "case:fits"],
    );

    let indexed = r#"
struct Buffer { data: *i32 }
impl Buffer {
    spec fn at(*self, index: usize) -> MemoryView { self.data.*'refcell(index) }
    spec fn sub(*self, start: usize, end: usize) -> MemoryView { self.data.*'refcell(start..end) }
    pub fn get(*self, i: usize) -> i32 where outcomes read(self.at(i), self.sub(0usize, 2usize)) { 42 }
}
pub fn relay(i: usize, b: *Buffer) -> i32 where outcomes read(b.at(i), b.sub(0usize, 2usize)) { b.get(i) }
"#;
    check("indexed_read", indexed, 0, &[]);
    check(
        "indexed_write",
        &indexed.replace("read(self.at", "write(self.at"),
        1,
        &["[E7301]", "write(b)"],
    );

    let scalar = r#"
struct Size { n: usize }
impl Size {
    spec fn length(*self) -> usize { self.n.* }
    pub fn get(*self) -> usize where outcomes read(self, self.length()) { self.n.* }
}
"#;
    check("scalar_spec", scalar, 1, &["[E2202]", "AsCell"]);
    check(
        "field_view",
        &scalar.replace("self.length()", "self.n"),
        0,
        &[],
    );
    check(
        "generic_view",
        "pub fn f(x: T) where T :- AsCell, outcomes read(x) and x'drop_outcomes {}",
        0,
        &[],
    );
    check(
        "generic_view_without_cleanup",
        "pub fn f(x: T) where T :- AsCell, outcomes read(x) {}",
        1,
        &["[E7301]", "x'drop_outcomes"],
    );

    check(
        "scalar_view_result",
        "spec fn scalar(p: *i32) -> i32 { 2 } spec fn view(p: *i32) -> MemoryView { scalar(p) }",
        1,
        &["[E2202]", "AsCell"],
    );
    check(
        "bound_view_result",
        "spec fn view(x: T) -> MemoryView where T :- AsCell { x }",
        0,
        &[],
    );

    let helper = r#"
struct Data { n: i32, m: i32 }
spec fn project(p: *Data) -> &p *i32 { p.n }
impl Data {
    pub spec fn region(*self) -> MemoryView { project(self)'refcell }
    pub fn get(*self) -> i32 where outcomes read(self.region()) { self.n.* }
}
fn main() -> i32 { let d = Data { n: 42, m: 0 } d.get() }
"#;
    check("pointer_projection", helper, 0, &[]);
    check(
        "pointer_projection_sibling",
        &helper.replace("self.n.*", "self.m.*"),
        1,
        &["[E7301]", "read(self.m)"],
    );

    let trait_view = r#"
trait State {
    spec fn region(*self) -> MemoryView { self }
    fn get(*self) -> i32 where outcomes read(Self.region(self));
}
struct Data { n: i32, m: i32 }
impl State for Data {
    spec fn region(*self) -> MemoryView { self.n'refcell }
    fn get(*self) -> i32 { self.n.* }
}
fn fetch(p: *A) -> i32
where A: Type, requires A :- State, outcomes read(A.as(State).region(p))
{ p.get() }
fn main() -> i32 { let d = Data { n: 42, m: 0 } fetch(d.ref) }
"#;
    check("trait_view", trait_view, 0, &[]);
    check(
        "trait_view_sibling",
        &trait_view.replace("self.n.*", "self.m.*"),
        1,
        &["[E7308]", "read(self.m)"],
    );

    let union = trait_view.replace(
        "self.n'refcell",
        "union_view(self.n'refcell, self.m'refcell)",
    );
    check(
        "trait_union",
        &union.replace("self.n.*", "self.m.*"),
        0,
        &[],
    );
    check(
        "trait_union_sibling",
        &union
            .replace("m: i32", "m: i32, z: i32")
            .replace("m: 0", "m: 0, z: 1")
            .replace("self.n.*", "self.z.*"),
        1,
        &["[E7308]", "read(self.z)"],
    );

    let method = r#"
trait Inspect {
    fn inspect(*self, other: *i32) -> i32 where outcomes read(self) and write(other);
}
struct Data { n: i32 }
impl Inspect for Data {
    fn inspect(*self, dst: *i32) -> i32 { dst.* = 1; self.n.* }
}
fn main() -> i32 { let d = Data { n: 42 } let x = 0; d.inspect(x.ref) }
"#;
    check("trait_access", method, 0, &[]);
    check(
        "trait_access_write",
        &method.replace("dst.* = 1", "self.n.* = 1"),
        1,
        &["[E7308]", "write(self.n)", "revise the trait method"],
    );
    check(
        "trait_access_read",
        &method.replace("self.n.*", "dst.*"),
        1,
        &["[E7308]", "read(dst)"],
    );
    check(
        "trait_empty",
        &method
            .replace("read(self) and write(other)", "empty_effect()")
            .replace("dst.* = 1; ", ""),
        1,
        &["[E7308]", "read(self.n)"],
    );

    let quoted = r#"
trait State {
    spec fn region(*self) -> MemoryView;
    fn get(*self) -> i32
    where outcomes read(Self.region(self));
}
struct Wrap where T, requires T :- State, quote p: lift *T, quote q: lift *T { x: i32 }
impl Wrap<T, p, q> where T, requires T :- State, quote p: lift *T, quote q: lift *T {
    spec fn region(*self) -> MemoryView { union_view(self, T.region(q)) }
    fn test_value(*self) -> i32
    where outcomes read(self.region())
    {
        q.get()
    }
}
"#;
    check("quoted", quoted, 0, &[]);
    check(
        "quoted_other",
        &quoted.replace("q.get()", "p.get()"),
        1,
        &["[E7301]", "read(env #0)"],
    );

    let union = r#"
struct Data { n: i32, m: i32, z: i32 }
spec fn pair(a: *Data, b: *Data) -> MemoryView {
    union_view(a.n'refcell, union_view(empty_view(), b.m'refcell))
}
impl Data {
    spec fn region(*self) -> MemoryView { pair(self, self) }
    pub fn get(*self) -> i32
    where outcomes read(self.region())
    {
        self.n.* + self.m.*
    }
}
"#;
    check("union", union, 0, &[]);
    check(
        "union_sibling",
        &union.replace("self.m.*", "self.z.*"),
        1,
        &["[E7301]", "read(self.z)"],
    );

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
    let value_view = named_view
        .replace("value_view(*self)", "value_view(self)")
        .replace("self.n'refcell", "self.n'cell");
    check("value_view", &value_view, 0, &[]);
    check(
        "value_view_sibling",
        &value_view.replace("self.n.*", "self.m.*"),
        1,
        &["[E7301]", "read(self.m)"],
    );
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

    let borrowed_record = r#"struct Leaf { tag: i32, number: i32 }
struct Pair { a: Leaf, b: Leaf }
pub fn select(p: *Pair) -> &p.b.number *i32 {
    p match { { b: { number, ... }, ... } => number }
}
pub fn unpack(p: *Leaf) -> &p.tag *i32 {
    let { tag, ... } = p;
    tag
}
"#;
    check("borrowed_record", borrowed_record, 0, &[]);
    check(
        "borrowed_record_sibling",
        &borrowed_record
            .replace("&p.b.number", "&p.a.number")
            .replace("&p.tag", "&p.number"),
        2,
        &["[E7304]", "&p.b.number", "&p.tag"],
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

    // Relocating `EnvParam` footprints of implicit `Drop.drop(*self)`:
    // 1. DefaultAllocator is stateless and must never leak `EnvParam(0)` onto an unrelated local.
    // 2. Custom `quote` runtime allocator on a caller stack local stays internal.
    // 3. Custom `quote` runtime allocator on a caller parameter relocates to `Param(alloc)`.
    let drop_env_ok = r#"
use std.prelude.*;

pub struct Counter {
    drops: i32,
}

pub struct Guard
where
    quote alloc: lift *Counter,
{
    tag: i32,
}

impl Drop for Guard<.alloc = alloc>
where
    quote alloc: lift *Counter,
{
    fn drop(*self) {
        alloc.drops.* = alloc.drops.* + 1i32;
    }
}

pub fn drop_default_vec(x: i32) -> i32
where
    outcomes read(.heap) and write(.heap) and kill(.heap) and system(),
{
    let unrelated = x + 1i32;
    var items = Vec<i32>.new();
    items.push(unrelated);
    items.len().as(i32)
}

pub fn drop_local_env() -> i32
where
    outcomes empty_effect(),
{
    var local_counter = Counter { drops: 0i32 };
    let guard = Guard<.alloc = local_counter.ref> { tag: 1i32 };
    guard.tag
}

pub fn drop_param_env_ok(alloc: *Counter) -> i32
where
    outcomes modify(alloc),
{
    let guard = Guard<.alloc = alloc> { tag: 2i32 };
    guard.tag
}
"#;
    check("drop_env_relocation_ok", drop_env_ok, 0, &[]);

    let drop_env_missing = r#"
pub struct Counter {
    drops: i32,
}

pub struct Guard
where
    quote alloc: lift *Counter,
{
    tag: i32,
}

impl Drop for Guard<.alloc = alloc>
where
    quote alloc: lift *Counter,
{
    fn drop(*self) {
        alloc.drops.* = alloc.drops.* + 1i32;
    }
}

pub fn drop_param_env_bad(alloc: *Counter) -> i32
where
    outcomes empty_effect(),
{
    let guard = Guard<.alloc = alloc> { tag: 3i32 };
    guard.tag
}
"#;
    check(
        "drop_env_relocation_bad",
        drop_env_missing,
        2,
        &["[E7301]", "read(alloc.drops)", "write(alloc.drops)"],
    );
}

#[test]
fn opaque_call_kills_follow_direct_inline_arguments() {
    let dir = TempDir::new("callback-projection");
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let source = r#"use std.prelude.*;
struct Pane { lines: Vec<i32>, other: Vec<i32> }
struct Editor { pane: Pane, extra: Vec<i32> }
pub fn dispatch(state: *Editor, change: fn(*Vec<i32>))
where
    outcomes modify(state) and kill(state.pane.lines.buffer()) and modify(.heap) and kill(.heap) and system(),
{
    change(state.pane.lines);
}
"#;
    let stale = r#"
fn stale(state: *Editor, change: fn(*Vec<i32>)) -> usize {
    let before = state.pane.lines.as_slice();
    dispatch(state, change);
    before.len()
}
"#;
    let loaded = r#"use std.prelude.*;
struct Proxy { link: *Vec<i32>, data: Vec<i32> }
pub fn dispatch(s: *Proxy, change: fn(*Vec<i32>))
where
    outcomes modify(s) and kill(s.data.buffer()) and modify(.heap) and kill(.heap) and system(),
{
    change(s.link.*);
}
"#;
    for (name, input, expected) in [
        ("direct", source.to_owned(), None),
        ("loaded", loaded.to_owned(), Some("kill(s.buffer())")),
        (
            "sibling",
            source.replace("kill(state.pane.lines", "kill(state.pane.other"),
            Some("E7301"),
        ),
        ("stale", format!("{source}{stale}"), Some("E7302")),
    ] {
        let path = dir.join(format!("{name}.fl"));
        fs::write(&path, input).unwrap();
        for _ in 0..2 {
            let report = check_path_fcu(&path, &sysroot, &dir.join("cache"), 2).unwrap();
            let diagnostics = report.diagnostics.join("\n");
            if let Some(code) = expected {
                assert!(diagnostics.contains(code), "{name}: {diagnostics}");
            } else {
                assert_eq!(report.error_count, 0, "{name}: {diagnostics}");
            }
        }
    }
}

#[test]
fn quoted_owner_of_a_stored_ticket_is_distinct_from_the_destination_buffer() {
    let dir = TempDir::new("quote-ticket");
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let source = r#"use std.prelude.*;
struct Ticket where T, quote owner: *T { id: usize }
struct Queue
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    data: Vec<usize, .A = A, .allocator = allocator>,
}
impl Queue<.A = A, .allocator = a> where A :- Allocator, quote a: lift *A {
    fn ticket(*self) -> ?Ticket<Self, owner> where quote owner: *Self {
        Ticket<Self, owner> { id: self.data.len() }
    }

    fn work() -> !AllocErr void {
        let q = Self { data: Vec<usize, .A = A, .allocator = a>.new() }
        let other = Self { data: Vec<usize, .A = A, .allocator = a>.new() }
        let tickets = Vec<?Ticket<Queue<.A = A, .allocator = a>, q.ref>, .A = A, .allocator = a>.try_with_capacity(1usize)!;
        tickets.try_push(null)!;
        let held = tickets.as_slice();
        tickets[0usize].* = q.ticket<q.ref>();
        other.data.try_push(5usize)!;
        assert(held.len() == 1usize);
    }
}
pub fn main() -> i32 {
    let arena = std.mem.ArenaAllocator.with_initial_capacity(4096usize);
    Queue<.A = std.mem.ArenaAllocator, .allocator = arena.ref>.work().unwrap();
    0i32
}
"#;
    for (name, src, code) in [
        ("same_owner", source.to_owned(), None),
        (
            "other_owner",
            source.replace("q.ticket<q.ref>", "other.ticket<other.ref>"),
            Some("E2202"),
        ),
        (
            "same_buffer",
            source.replace("other.data.try_push(5usize)", "tickets.try_push(null)"),
            Some("E7302"),
        ),
    ] {
        let path = dir.join(format!("{name}.fl"));
        fs::write(&path, src).unwrap();
        let report = check_path_fcu(&path, &sysroot, &dir.join("cache"), 2).unwrap();
        let diagnostics = report.diagnostics.join("\n");
        if let Some(code) = code {
            assert!(diagnostics.contains(code), "{name}: {diagnostics}");
        } else {
            assert_eq!(report.error_count, 0, "{name}: {diagnostics}");
        }
    }
}

#[test]
fn private_reach_distinguishes_a_field_address_from_a_buffer_view() {
    let dir = TempDir::new("field_slot");
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let source = r#"use std.prelude.*;
struct Table { data: Vec<u32>, }
struct Session { table: Table, }
struct Info { table: *Table, }
fn snapshot(s: *Session) -> &s Info { Info { table: s.table } }
fn append(s: *Session) { s.table.data.push(42u32); }
fn count(info: *Info) -> usize { info.table.*.data.len() }
fn run(s: *Session) -> usize {
    let result = snapshot(s);
    append(s);
    count(result.ref)
}
"#;
    let quote = |code: &str| {
        code.replace(
            "fn run(s: *Session) -> usize {",
            "fn run() -> usize\nwhere quote s: *Session\n{\n    let marker = 1u32;",
        )
    };
    let buffer = source
        .replace("table: *Table", "table: Slice<u32>")
        .replace("table: s.table", "table: s.table.data.as_slice()")
        .replace("info.table.*.data.len()", "info.table.*.len()");
    let mixed = source
        .replace("table: *Table,", "table: *Table, body: Slice<u32>,")
        .replace(
            "Info { table: s.table }",
            "Info { table: s.table, body: s.table.data.as_slice() }",
        );
    let wrong = source
        .replace("struct Session {", "struct Session { other: Table,")
        .replace("&s Info", "&s.other Info");
    let dead = format!(
        "{source}\n{}",
        r#"
fn stale() -> Info {
    var s = Session { table: Table { data: Vec<u32>.new() } };
    snapshot(s.ref)
}
"#
    );
    for (name, code, error) in [
        ("slot", source.to_owned(), None),
        ("quoted_slot", quote(source), None),
        ("inferred_slot", source.replace("&s Info", "Info"), None),
        ("quoted_buffer", quote(&buffer), Some("E7302")),
        ("buffer", buffer, Some("E7302")),
        ("mixed", mixed, Some("E7302")),
        ("wrong_field", wrong, Some("E7304")),
        ("dead", dead, Some("E7306")),
    ] {
        let path = dir.join(format!("{name}.fl"));
        fs::write(&path, code).unwrap();
        let report = check_path_fcu(&path, &sysroot, &dir.join("cache"), 2).unwrap();
        let diagnostics = report.diagnostics.join("\n");
        assert_eq!(
            report.error_count as usize,
            usize::from(error.is_some()),
            "{name}\n{diagnostics}"
        );
        if let Some(code) = error {
            assert!(diagnostics.contains(code), "{name}\n{diagnostics}");
        }
        if name == "quoted_buffer" {
            assert!(
                diagnostics.contains("environment parameter `s`"),
                "{diagnostics}"
            );
        }
    }
}

#[test]
fn refcell_signatures_expose_only_checked_inline_addresses() {
    let dir = TempDir::new("explicit_refcell");
    let sysroot = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let src = r#"
use std.prelude.*;
struct Table { data: Vec<u32>, }
struct Session { table: Table, }
struct Info { table: *Table, }
pub fn snapshot(s: *Session) -> &s.table'refcell Info { Info { table: s.table } }
fn run(s: *Session) -> usize {
    let result = snapshot(s);
    s.table.data.push(42u32);
    result.table.data.len()
}
"#;
    let bad = src
        .replace("table: *Table", "table: Slice<u32>")
        .replace("table: s.table", "table: s.table.data.as_slice()")
        .replace("result.table.data.len()", "result.table.len()");
    let relay = src
        .replace(
            "fn run",
            "pub fn relay(s: *Session) -> &s.table'refcell Info { snapshot(s) }\nfn run",
        )
        .replace("let result = snapshot(s);", "let result = relay(s);");
    let mixed = src
        .replace("table: *Table,", "table: *Table, body: Slice<u32>,")
        .replace(
            "Info { table: s.table }",
            "Info { table: s.table, body: s.table.data.as_slice() }",
        );
    for (name, source, error) in [
        ("inline", src.to_owned(), None),
        ("forwarded", relay, None),
        ("mixed", mixed, Some("E7304")),
        ("buffer", bad.clone(), Some("E7304")),
        (
            "borrowed",
            bad.replace("table'refcell", "table.data.buffer()"),
            Some("E7302"),
        ),
    ] {
        let path = dir.join(format!("{name}.fl"));
        fs::write(&path, source).unwrap();
        let report = check_path_fcu(&path, &sysroot, &dir.join("cache"), 2).unwrap();
        let diagnostics = report.diagnostics.join("\n");
        assert_eq!(
            report.error_count as usize,
            usize::from(error.is_some()),
            "{name}\n{diagnostics}"
        );
        if let Some(code) = error {
            assert!(diagnostics.contains(code), "{name}\n{diagnostics}");
        }
    }
}
