//! End-to-end soundness regression tests for Round 4 fixes:
//! - Issue 0050: Multi-hop (`>= 2`) pointer indirection & `Connect` transitive `local_deps` closure (`E7302`/`E7306`)
//! - Issue 0026: Conditional partial move per-field dynamic drop flags (`D26-A`) and partial-init `!` error-path `Drop` cleanup (`D26-B`)
//! - Issue 0040 (Defects B & C): `Linear` generic `fn() -> T` (`E2237`), `Any` parameter (`E2237`), and `^attrs.packed.bit` `Linear`/`Drop` rejection (`E2101`)
//! - Issue 0057: `Primitive::Continuation` non-`Copy` (`E7402`) and drop-requiring classification

mod common;

use common::TempDir;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::OptimizationLevel;
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> TempDir {
    TempDir::new(label)
}

fn check_case(dir: &PathBuf, name: &str, src: &str) -> (usize, String) {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    let rep = check_path_fcu(&path, &sysroot, cache_dir, 2).unwrap();
    (rep.error_count, rep.diagnostics.join("\n"))
}

fn build_and_run_case(dir: &PathBuf, name: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let sysroot = repo_root().join("library");
    let cache_dir = common::shared_cache_dir();
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_{opt_level:?}_bin"));
    fs::write(&path, src).unwrap();
    let opts = FcuBuildOptions {
        jobs: 2,
        opt_level,
        ..Default::default()
    };
    build_path_fcu(&path, &sysroot, cache_dir, &bin, opts)
        .unwrap_or_else(|e| panic!("expected `{name}` ({opt_level:?}) to build cleanly, got: {e}"));
    let out = Command::new(&bin).output().unwrap();
    out.status.code().unwrap_or(-1)
}

#[test]
fn trait_default_associated_calls_keep_the_member_contract() {
    let dir = fresh_temp_dir("trait-default-associated-call");
    let source = r#"use std.prelude.*;

pub trait Lookup {
    fn by_name(name: str) -> usize
    where
        outcomes read(name);

    fn by_tag(comptime field: Symbol) -> usize
    where
        outcomes empty_effect(),
    {
        Self.by_name(field'tag_name)
    }

    fn forward(input: str) -> usize
    where
        outcomes read(input),
    {
        Self.by_name(input)
    }
}
"#;
    let (errors, diagnostics) = check_case(&dir, "observe", source);
    assert_eq!(errors, 0, "{diagnostics}");

    let system = source.replace("read(name)", "system()");
    let (errors, diagnostics) = check_case(&dir, "system", &system);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("system()"),
        "{diagnostics}"
    );

    let omitted = source.replace("read(input)", "empty_effect()");
    let (errors, diagnostics) = check_case(&dir, "missing_read", &omitted);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("read(input)"),
        "{diagnostics}"
    );
}

#[test]
fn typed_range_params_track_the_killed_buffer_projection() {
    let dir = fresh_temp_dir("typed-range-params");
    let pair = "use std.prelude.*;\nstruct Pair { left: Vec<u32>, right: Vec<u32> }\n";
    let custom = r#"struct CellWindow where Tag, T {
    element: *T,
}
impl builtin.mem.MemoryView for CellWindow<Tag, T>
where Tag, T
{
    assoc Element: Type = T;
    fn view_range(*self) -> Tuple<usize, usize> {
        (unsafe { builtin.mem.ptr_addr(self.element.*) }, Type.size_of(T))
    }
}
impl AsCell for CellWindow<Tag, T>
where Tag, T
{
    spec fn as_cell(self) -> MemoryView { self.element'refcell }
}
"#;
    let combined = r#"impl Pair {
    spec fn both(*self) -> MemoryView = union_view(self.left.buffer(), self.right.buffer());
    spec fn grow_outcomes(*self) -> MemoryEffect = modify(self) and kill(self.both()) and io_effect();
    pub fn grow(*self)
    where outcomes self.grow_outcomes()
    {
        self.left.reserve(1usize);
    }
}
"#;
    let forwarded = r#"
spec fn grow_plan(receiver: *Pair, storage: MemoryView) -> MemoryEffect {
    modify(receiver) and kill(storage) and io_effect()
}
impl Pair {
    pub fn wrapped_grow(*self)
    where outcomes grow_plan(self, self.both())
    {
        self.left.reserve(1usize);
    }
}
"#;
    let invalid = [
        (
            "range_other_cells",
            r#"
struct Store { data: Vec<u32>, marker: *u32 }
impl Store {
    spec fn region(*self) -> MemoryView = self.data.buffer();
    spec fn other(*self) -> MemoryView = self.marker.*'refcell;
    pub fn grow(*self)
    where outcomes modify(self) and kill(self.region()) and io_effect()
    {
        self.data.reserve(1usize);
    }
}
fn invalid(dst: *Store, src: Slice<u32>) -> u32
where requires separated(src, dst.other())
{
    dst.grow();
    src[0usize].*
}
"#,
        ),
        (
            "range_clear_nested",
            r#"
fn observe(dst: *Vec<Vec<u32>>, src: Slice<u32>) -> u32 {
    dst.clear();
    src[0usize].*
}"#,
        ),
        (
            "range_clear_outer_only",
            r#"
fn observe(dst: *Vec<Vec<u32>>, src: Slice<u32>) -> u32
where requires separated(src, dst.buffer())
{
    dst.clear();
    src[0usize].*
}"#,
        ),
        (
            "range_pointer_variable",
            r#"
fn observe(dst: *Vec<*T>, src: Slice<*u64>) -> u64
where T
{
    dst.reserve(1usize);
    src[0usize].*.*
}"#,
        ),
        (
            "range_nested_payload",
            r#"
struct Data where K, V { key: K, value: V }
struct Rows where T { table: Vec<Data<usize, T>> }
fn observe(dst: *Rows<u32>, src: Slice<u32>) -> u32 {
    dst.table.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_view_argument_invalid",
            r#"
fn observe(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(dst.left.buffer(), src)
{
    dst.wrapped_grow();
    src[0usize].*
}"#,
        ),
        (
            "range_partial_union",
            r#"fn invalid(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(dst.left.buffer(), src)
{
    dst.grow();
    src[0usize].*
}
"#,
        ),
        (
            "range_own_slot",
            r#"
spec fn unrelated_view(dst: *Vec<u32>) -> MemoryView {
    dst.ref'refcell
}
fn observe(dst: *Vec<u32>, src: Slice<u32>) -> u32
where requires separated(unrelated_view(dst), src)
{
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_type_variable",
            r#"
fn observe(dst: *Vec<T>, src: Slice<u32>) -> u32
where T
{
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_partial",
            r#"
fn observe(dst: *Vec<u32>, src: Slice<u32>) -> u32
where requires separated(dst.sub_view(0usize, 1usize), src)
{
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_pointer_cells",
            r#"
fn observe(dst: *Vec<*u32>, src: Slice<*u32>) -> u32 {
    dst.reserve(1usize);
    src[0usize].*.*
}"#,
        ),
        (
            "range_custom_overlap",
            r#"
fn observe(dst: *Vec<u32>, src: CellWindow<u64, u32>) -> u32 {
    dst.reserve(1usize);
    src.element.*
}"#,
        ),
        (
            "range_overlap",
            r#"
fn observe(dst: *Vec<u32>, src: Slice<u32>) -> u32 {
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_sibling",
            r#"
fn observe(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(dst.left.buffer(), src)
{
    dst.right.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_second",
            r#"
fn observe(dst: *Vec<u32>, src: Slice<u32>, other: Slice<u32>) -> u32
where requires separated(src, dst.buffer())
{
    dst.reserve(1usize);
    other[0usize].*
}"#,
        ),
        (
            "range_generic",
            r#"
fn observe(dst: *Vec<T>, src: Slice<T>) -> T
where T :- Copy
{
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
    ];
    let valid = [
        (
            "range_grow_nested",
            r#"
fn observe(dst: *Vec<Vec<u32>>, src: Slice<u32>) -> u32 {
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_nested_unit",
            r#"
struct Data where K, V { key: K, value: V }
struct Rows where T { table: Vec<Data<usize, T>> }
fn observe(dst: *Rows<void>, src: Slice<u32>) -> u32 {
    dst.table.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_view_argument_valid",
            r#"
fn observe(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(dst.both(), src)
{
    dst.wrapped_grow();
    src[0usize].*
}"#,
        ),
        (
            "range_whole_union",
            r#"fn valid(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(dst.both(), src)
{
    dst.grow();
    src[0usize].*
}
fn direct(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(dst.both(), src)
{
    dst.left.reserve(1usize);
    src[0usize].*
}
"#,
        ),
        (
            "range_custom_distinct",
            r#"
fn observe(dst: *Vec<u32>, src: CellWindow<u32, u64>) -> u64 {
    dst.reserve(1usize);
    src.element.*
}"#,
        ),
        (
            "range_separated",
            r#"
fn observe(dst: *Vec<u32>, src: Slice<u32>) -> u32
where requires separated(src, dst.buffer())
{
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_matching",
            r#"
fn observe(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(dst.left.buffer(), src)
{
    dst.left.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_distinct",
            r#"
fn observe(dst: *Vec<u32>, src: Slice<u64>) -> u64 {
    dst.reserve(1usize);
    src[0usize].*
}"#,
        ),
        (
            "range_finished",
            r#"
fn observe(dst: *Vec<u32>, src: Slice<u32>) -> u32 {
    let item = src[0usize].*;
    dst.reserve(1usize);
    item
}"#,
        ),
    ];
    for (name, function) in invalid {
        let (errors, diagnostics) = check_case(
            &dir,
            name,
            &format!("{pair}{custom}{combined}{forwarded}{function}"),
        );
        assert!(
            errors > 0 && diagnostics.contains("E7302"),
            "{name}: {diagnostics}"
        );
    }
    for (name, function) in valid {
        let (errors, diagnostics) = check_case(
            &dir,
            name,
            &format!("{pair}{custom}{combined}{forwarded}{function}"),
        );
        assert_eq!(errors, 0, "{name}: {diagnostics}");
    }
}

#[test]
fn typed_range_separation_follows_the_required_receiver_path() {
    let dir = fresh_temp_dir("typed-range-forwarding");
    let base = r#"use std.prelude.*;
struct Pair { left: Vec<u32>, right: Vec<u32> }
fn insert(dst: *Vec<u32>, src: Slice<u32>) -> u32
where requires separated(src, dst.buffer())
{
    dst.reserve(1usize);
    src[0usize].*
}
fn consume(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(src, dst.left.buffer())
{
    insert(dst.left, src)
}
"#;
    let good = r#"
fn local(dst: *Vec<u32>) -> u32 {
    var data = Vec<u32>.new();
    data.push(4u32);
    insert(dst, data.as_slice())
}
fn sibling(dst: *Pair) -> u32 {
    insert(dst.left, dst.right.as_slice())
}
fn nested() -> u32 {
    var data = Pair { left: Vec<u32>.new(), right: Vec<u32>.new() };
    data.right.push(5u32);
    insert(data.left.ref, data.right.as_slice())
}
fn forward(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(src, dst.left.buffer())
{
    consume(dst, src)
}"#;
    let (errors, diagnostics) = check_case(&dir, "owning_fields", &format!("{base}{good}"));
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "overlap",
            "fn alias(dst: *Pair) -> u32 { insert(dst.left, dst.left.as_slice()) }",
        ),
        (
            "different_receiver",
            r#"fn bad(dst: *Pair, src: Slice<u32>) -> u32
where requires separated(src, dst.right.buffer())
{
    consume(dst, src)
}"#,
        ),
        (
            "unproved",
            "fn bad(dst: *Pair, src: Slice<u32>) -> u32 { consume(dst, src) }",
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &format!("{base}{invalid}"));
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn direct_range_separation_preserves_the_declared_receiver() {
    let dir = fresh_temp_dir("direct-range-separation");
    let base = r#"use std.prelude.*;
struct Pair { left: String, right: String, }
fn sink(src: str, dst: *T) where T, requires separated(src, dst) {}
fn bytes(src: Slice<u8>, dst: *T) where T, requires separated(src, dst) {}
fn raw(src: *u8, dst: *T) where T, requires separated(src, dst) {}
"#;
    let valid = r#"
fn pass(text: str, dst: *T) where T, requires separated(text, dst) {
    sink(text, dst);
    if text.byte_length() != 0u64 {
        unsafe { raw(text.ptr(), dst); }
    }
}
fn project(pair: *Pair, dst: *T) where T, requires separated(pair.left.buffer(), dst) {
    sink(pair.left.as_str(), dst);
    bytes(pair.left.as_bytes(), dst);
}
fn forward(src: Slice<u8>, dst: *T) where T, requires separated(src, dst) {
    bytes(src, dst);
}
fn literal() {
    var n = 0u8;
    sink("static", n.ref);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "valid", &format!("{base}{valid}"));
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "sibling",
            "fn bad(p: *Pair, dst: *T) where T, requires separated(p.left.buffer(), dst) { sink(p.right.as_str(), dst); }",
        ),
        (
            "receiver",
            "fn bad(p: *Pair, dst: *T) where T, requires separated(p.left, dst) { sink(p.left.as_str(), dst); }",
        ),
        ("same", "fn bad(src: *String) { sink(src.as_str(), src); }"),
        (
            "loaded",
            "fn bad(src: Slice<*u8>, dst: *T) where T, requires separated(src, dst) { raw(src[0usize].*, dst); }",
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &format!("{base}{invalid}"));
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn range_borrow_from_allocation_preserves_every_writer_region() {
    let dir = fresh_temp_dir("allocation-range-borrow");
    let source = r#"use builtin.fmt.ByteWriter;
use std.string.String;

fn emit(data: *u8, writer: *W)
where
    W :- ByteWriter,
    requires separated(data, writer),
    requires separated(data, W.as(ByteWriter).spare_view(writer)),
{}

fn forward(owner: *String, out: *W)
where
    W :- ByteWriter,
    requires separated(owner.buffer(), out),
    requires separated(owner.buffer(), W.as(ByteWriter).spare_view(out)),
{
    let text = owner.as_str();
    let copy = text;
    unsafe { emit(copy.ptr(), out); }
}
"#;
    let (errors, notes) = check_case(&dir, "both", source);
    assert_eq!(errors, 0, "{notes}");
    for (name, missing) in [
        ("missing_slot", "requires separated(owner.buffer(), out),"),
        (
            "missing_spare",
            "requires separated(owner.buffer(), W.as(ByteWriter).spare_view(out)),",
        ),
    ] {
        let (errors, notes) = check_case(&dir, name, &source.replace(missing, ""));
        assert!(errors > 0 && notes.contains("E7307"), "{notes}");
    }
}

#[test]
fn range_borrow_through_nested_allocation_keeps_the_exact_owner() {
    let dir = fresh_temp_dir("nested-allocation-range");
    let source = r#"use builtin.fmt.ByteWriter;
use std.string.String;

fn emit(data: str, writer: *W)
where
    W :- ByteWriter,
    requires separated(data, writer),
    requires separated(data, W.as(ByteWriter).spare_view(writer)),
{}

struct Payload {
    inner: String,
    sibling: String,
}

impl Payload {
    fn maybe(*self) -> &self.inner.buffer() ?str {
        self.inner.as_str()
    }
    fn forward(*self, out: *W)
    where
        W :- ByteWriter,
        requires separated(self.inner.buffer(), out),
        requires separated(self.inner.buffer(), W.as(ByteWriter).spare_view(out)),
    {
        let text? = self.maybe() else { return; }
        emit(text, out);
    }
}
"#;
    let (errors, notes) = check_case(&dir, "nested", source);
    assert_eq!(errors, 0, "{notes}");
    for (name, region) in [
        ("slot", "out"),
        ("spare", "W.as(ByteWriter).spare_view(out)"),
    ] {
        let wrong = source.replace(
            &format!("separated(self.inner.buffer(), {region})"),
            &format!("separated(self.sibling.buffer(), {region})"),
        );
        let (errors, notes) = check_case(&dir, name, &wrong);
        assert!(errors > 0 && notes.contains("E7307"), "{notes}");
    }
}

#[test]
fn range_borrows_follow_immutable_copies_and_explicit_descriptor_reach() {
    let dir = fresh_temp_dir("loaded-range-separation");
    let base = r#"use std.prelude.*;
fn raw(src: *u8, dst: *u8) where requires separated(src, dst) {}
fn sink(src: str, dst: *u8) where requires separated(src, dst) {}
"#;
    let valid = r#"
fn copied(text: str, dst: *u8)
where requires separated(text, dst)
{
    let s = text;
    if s.byte_length() != 0u64 {
        unsafe { raw(s.ptr(), dst); }
    }
}
fn loaded(text: *str, dst: *u8)
where
    requires separated(text, dst),
    requires separated(text.*'reach, dst),
{
    let s = text.*;
    sink(s, dst);
    if s.byte_length() != 0u64 {
        unsafe { raw(s.ptr(), dst); }
    }
}
"#;
    let (errors, diagnostics) = check_case(&dir, "valid", &format!("{base}{valid}"));
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "slot_only",
            "fn bad(text: *str, dst: *u8) where requires separated(text, dst) { let s = text.*; unsafe { raw(s.ptr(), dst); } }",
        ),
        (
            "wrong_receiver",
            "fn bad(text: *str, dst: *u8, other: *u8) where requires separated(text.*'reach, other) { sink(text.*, dst); }",
        ),
        (
            "replaced_descriptor",
            "fn bad(text: *str, other: str, dst: *u8) where requires separated(text.*'reach, dst) { text.* = other; sink(text.*, dst); }",
        ),
        (
            "extra_result_region",
            "fn choose(text: str) -> &text &.external *u8 { unsafe { text.ptr() } } fn bad(text: str, dst: *u8) where requires separated(text, dst) { raw(choose(text), dst); }",
        ),
        (
            "loaded_extra_result_region",
            "fn choose(text: str) -> &text &.global *u8 { unsafe { text.ptr() } } fn bad(text: *str, dst: *u8) where requires separated(text.*'reach, dst) { raw(choose(text.*), dst); }",
        ),
        (
            "copied_pointer_element",
            "fn bad(text: Slice<*u8>, dst: *u8) where requires separated(text, dst) { let s = text; raw(s[0usize].*, dst); }",
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &format!("{base}{invalid}"));
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn carried_local_allocation_preserves_the_provenance_of_its_elements() {
    let dir = fresh_temp_dir("carried-buffer-elements");
    let independent = r#"use std.prelude.*;

struct Sink { calls: usize, }
struct Label { message: ?str, }
struct Report { labels: Slice<Label>, }
derive Clone, Copy for Label;
derive Clone, Copy for Report;

fn write(report: Report, out: *Sink)
where requires separated(report'reach, out)
{
    out.calls.* += report.labels.len();
}

pub fn main() {
    let one = Label { message: "ok" }
    let labels = [one];
    var report = Report { labels: labels.as_slice() }
    var writer = Sink { calls: 0usize }
    write(report, writer.ref);
    var many = Vec<Label>.new();
    for i in 0usize..8usize { many.push(one); }
    report.labels = many.as_slice();
    write(report, writer.ref);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "independent", independent);
    assert_eq!(errors, 0, "{diagnostics}");
    // A connected literal must not need a stale direct dependency
    // from a previous assignment of the same report field.
    let fresh = independent
        .replace("    var report = Report { labels: labels.as_slice() }", "")
        .replace(
            "    write(report, writer.ref);\n    var many",
            "    var many",
        )
        .replace(
            "report.labels = many.as_slice();",
            "let report = Report { labels: many.as_slice() }",
        );
    let (errors, diagnostics) = check_case(&dir, "fresh", &fresh);
    assert_eq!(errors, 0, "{diagnostics}");
    let borrowed = r#"use std.prelude.*;

struct Sink { calls: usize, }
struct Label { message: *Sink, }
struct Report { labels: Slice<Label>, }

fn write(report: Report, out: *Sink)
where requires separated(report'reach, out)
{
    out.calls.* += report.labels.len();
}

pub fn main() {
    var writer = Sink { calls: 0usize }
    var many = Vec<Label>.new();
    many.push(Label { message: writer.ref });
    let report = Report { labels: many.as_slice() }
    write(report, writer.ref);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "borrowed", borrowed);
    assert!(
        errors > 0 && diagnostics.contains("E7307") && diagnostics.contains("same local `writer`"),
        "{diagnostics}"
    );
}

#[test]
fn carried_local_projected_allocation_requires_distinct_owners() {
    let dir = fresh_temp_dir("carried-projected-allocation");
    let source = r#"use std.prelude.*;

struct Value { text: str }
struct Batch { values: Slice<Value> }
fn append(batch: Batch, out: *String)
where requires separated(batch'reach, out)
{
    out.push_str(batch.values[0usize].text.*);
}
pub fn replay() {
    var sink = String.from_str("borrowed");
    let input: Value = Value { text: sink.as_str() }
    let items = [input];
    var dest = String.new();
    append(Batch { values: items.as_slice() }, dest.ref);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "independent", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let alias = source.replace("dest.ref", "sink.ref");
    let (errors, diagnostics) = check_case(&dir, "alias", &alias);
    assert!(
        errors > 0 && diagnostics.contains("E7307") && diagnostics.contains("same local `sink`"),
        "{diagnostics}"
    );
}

#[test]
fn carried_local_forwarding_requires_the_buffer_path_and_slot_capability() {
    let dir = fresh_temp_dir("carried-project-forwarding");
    let source = r#"use std.prelude.*;

struct Pair { left: String, right: String, }
struct Payload { text: str, tag: str, }
fn send(input: Payload, out: *T)
where T, requires separated(input'reach, out)
{}
fn forward(pair: *Pair, out: *T)
where
    T,
    requires separated(pair.left.buffer(), out),
    requires out.ghost.mutability == .writable,
{
    send(Payload { text: pair.left.as_str(), tag: "x" }, out);
}
"#;
    // The usual shared cache is already warm. Retain the declared
    // allocation path even if verifying the sysroot evicted a body.
    let entry = dir.join("forward.fl");
    let cache = dir.join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(&entry, source).unwrap();
    for phase in ["cold", "warm"] {
        let result = check_path_fcu(&entry, &repo_root().join("library"), &cache, 2).unwrap();
        assert_eq!(result.error_count, 0, "{phase}: {:?}", result.diagnostics);
    }
    for (name, invalid) in [
        (
            "sibling",
            source.replace("text: pair.left", "text: pair.right"),
        ),
        (
            "receiver",
            source.replace("pair.left.buffer()", "pair.left"),
        ),
        (
            "no_capability",
            source.replace("requires out.ghost.mutability == .writable,", ""),
        ),
        ("read_only", source.replace(".writable", ".read_only")),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn carried_local_quote_witness_does_not_replace_the_output_pointer() {
    let dir = fresh_temp_dir("separated-pointer-quote");
    let source = r#"use std.prelude.*;
use std.mem.{Allocator, ArenaAllocator, DecideAllocErr}

fn render(output: *String<.A = A, .allocator = alloc>) -> !DecideAllocErr(alloc) void
where A :- Allocator, quote alloc: lift *A
{
    std.fmt.format_into(output, "({}:{})", 3usize, 1usize)
}

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    var output = String<.A = ArenaAllocator, .allocator = arena.ref>.new();
    render(output.ref).unwrap();
    std.panic.assert_eq(output.as_str(), "(3:1)");
    0
}
"#;
    let cache = dir.join("cache");
    fs::create_dir_all(&cache).unwrap();
    let entry = dir.join("format.fl");
    let bin = dir.join("format");
    fs::write(&entry, source).unwrap();
    for phase in ["cold", "warm"] {
        let opts = FcuBuildOptions {
            jobs: 2,
            opt_level: OptimizationLevel::O0,
            ..Default::default()
        };
        build_path_fcu(&entry, &repo_root().join("library"), &cache, &bin, opts)
            .unwrap_or_else(|e| panic!("{phase}: {e}"));
        assert!(Command::new(&bin).status().unwrap().success(), "{phase}");
    }
    let alias = source.replace(
        "render(output.ref).unwrap();",
        r#"std.fmt.format_into(output.ref, "{}", output.as_str()).unwrap();"#,
    );
    let (errors, diagnostics) = check_case(&dir, "alias", &alias);
    assert!(
        errors > 0 && diagnostics.contains("E7307") && diagnostics.contains("same local `output`"),
        "{diagnostics}"
    );
}

#[test]
fn forwarded_allocation_element_excludes_loaded_pointer_fields() {
    let dir = fresh_temp_dir("separated-element-address");
    let source = r#"use std.prelude.*;
struct Field { address: *u8 }
struct Pair { left: Vec<Field>, right: Vec<Field>, }
fn sink(value: *Field, out: *T)
where T, requires separated(value, out)
{}
fn forward(pair: *Pair, out: *T)
where T, requires separated(pair.left.buffer(), out)
{
    let field? = pair.left.get_ref(0usize) else { return; }
    sink(field, out);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "field", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "sibling",
            source.replace("pair.left.get_ref", "pair.right.get_ref"),
        ),
        (
            "descriptor",
            source.replace("pair.left.buffer()", "pair.left"),
        ),
        (
            "loaded",
            source
                .replace("value: *Field", "value: *u8")
                .replace("sink(field, out)", "sink(field.address.*, out)"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn forwarded_allocation_of_by_value_formal_keeps_its_entry_path() {
    let dir = fresh_temp_dir("separated-inline-value");
    let source = r#"use std.prelude.*;

struct Pair { left: String, right: String, }
struct Payload { text: str, tag: str, }
fn send(input: Payload, out: *T)
where T, requires separated(input'reach, out)
{}
fn forward(pair: Pair, out: *T)
where
    T,
    requires separated(pair.left.buffer(), out),
    requires out.ghost.mutability == .writable,
{
    send(Payload { text: pair.left.as_str(), tag: "x" }, out);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "owned", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let alias = source.replace("text: pair.left", "text: pair.right");
    let (errors, diagnostics) = check_case(&dir, "sibling", &alias);
    assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
}

#[test]
fn forwarded_allocation_element_requires_its_own_nested_buffer() {
    let dir = fresh_temp_dir("separated-nested-element");
    let source = r#"use std.prelude.*;

struct Row { labels: Vec<u8>, notes: Vec<u8>, }
struct Table { rows: Vec<Row>, other: Vec<Row>, }

fn write(row: *Row, out: *T)
where
    T,
    requires separated(row.labels, out),
    requires separated(row.labels.buffer(), out),
{}

fn emit(table: *Table, out: *T)
where
    T,
    requires separated(table.rows.buffer(), out),
    requires separated(table.rows.elements().labels.buffer(), out),
{
    let item? = table.rows.get_ref(0usize) else { return; }
    write(item, out);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "both", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "outer_only",
            source.replace(
                "requires separated(table.rows.elements().labels.buffer(), out),",
                "",
            ),
        ),
        (
            "inner_only",
            source.replace("requires separated(table.rows.buffer(), out),", ""),
        ),
        (
            "wrong_member",
            source.replace("elements().labels", "elements().notes"),
        ),
        (
            "wrong_owner",
            source.replace("rows.elements()", "other.elements()"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn forwarded_allocation_connected_elements_keep_both_owner_paths() {
    let dir = fresh_temp_dir("separated-connected-elements");
    let source = r#"use std.prelude.*;

struct Item {
    message: String,
    sibling: String,
}

pub struct Input {
    notes: Vec<Item>,
    ignored: Vec<Item>,
}

struct Scratch {
    entries: Vec<str>,
}

impl Scratch {
    fn flush(self, out: *String)
    where
        requires separated(self'reach, out),
        requires separated(self.entries.buffer(), out),
        requires out.ghost.mutability == .writable,
    {
        for i in 0usize..self.entries.len() {
            out.push_str(self.entries.get_ref(i).unwrap().*);
        }
    }
}

fn render(src: *Input, out: *String)
where
    requires separated(src, out),
    requires separated(src.notes.buffer(), out),
    requires separated(src.notes.elements().message.buffer(), out),
    requires separated(.constant, out),
    requires out.ghost.mutability == .writable,
{
    var entries = Vec<str>.new();
    for i in 0usize..src.notes.len() {
        entries.push(src.notes.get_ref(i).unwrap().message.as_str());
    }
    entries.push("constant");
    let scratch = Scratch { entries: entries }
    scratch.flush(out);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "valid", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "outer_only",
            source.replace(
                "requires separated(src.notes.elements().message.buffer(), out),",
                "",
            ),
        ),
        (
            "inner_only",
            source.replace("requires separated(src.notes.buffer(), out),", ""),
        ),
        (
            "wrong_member",
            source.replace("elements().message", "elements().sibling"),
        ),
        (
            "wrong_owner",
            source.replace("src.notes.buffer()", "src.ignored.buffer()"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn reflected_scalar_copy_drops_the_source_borrow_only_after_reading() {
    let dir = fresh_temp_dir("reflected-scalar-copy");
    let source = r#"use std.prelude.*;
struct Delta { amount: i64, }
struct Writer { text: String, }
impl Writer {
    fn write(*self, piece: str) { self.text.push_str(piece); }
    fn param(*self, v: *V)
    where V, outcomes read(v)
    {}
}
fn assignments(w: *Writer, values: *P) where P {
    const fields = meta.reflection.record_field_names(P);
    inline for i in 0..fields.len() {
        const sym: Symbol = fields[i];
        let v = meta.structs.field_ptr(values, sym);
        inline if meta.structs.FieldType(P, sym) == Delta {
            let amount: i64 = v.amount.*;
            w.write("n");
            w.param(amount.ref);
        }
    }
}
"#;
    let (errors, diagnostics) = check_case(&dir, "copied", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "pointer",
            source.replace("let amount: i64 = v.amount.*;", "let amount = v.amount;"),
        ),
        (
            "stale",
            source.replace(
                "let amount: i64 = v.amount.*;",
                r#"w.write("m"); let amount: i64 = v.amount.*;"#,
            ),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7302"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn owned_element_allocations_are_disjoint_from_a_distinct_local_slot() {
    let dir = fresh_temp_dir("owned-element-direct-slot");
    let source = r#"use std.prelude.*;

struct Item { value: String, }
struct Row { slots: Vec<Item>, notes: Vec<String>, }
struct Batch { rows: Vec<Row>, }

fn emit(row: *Row, out: *W)
where
    W,
    requires separated(.constant, out),
    requires separated(row, out),
    requires separated(row.slots.buffer(), out),
    requires separated(row.slots.elements().value.buffer(), out),
    requires separated(row.notes.buffer(), out),
    requires separated(row.notes.elements().buffer(), out),
{}

fn run(batch: Batch) {
    var writer = String.new();
    let row = batch.rows.get_ref(0usize).unwrap();
    emit(row, writer.ref);
}
"#;
    let indexed = source.replace("batch.rows.get_ref(0usize).unwrap()", "batch.rows[0usize]");
    for (name, case) in [("borrow", source), ("index", indexed.as_str())] {
        let (errors, diagnostics) = check_case(&dir, name, case);
        assert_eq!(errors, 0, "{name}: {diagnostics}");
    }
    for (name, invalid) in [
        (
            "alias",
            source.replace("writer.ref", "row.notes.get_ref(0usize).unwrap()"),
        ),
        (
            "pointer_member",
            source
                .replace("value: String", "value: *String")
                .replace("value.buffer()", "value.*.buffer()"),
        ),
        (
            "other_region",
            source
                .replace("out: *W", "out: *String")
                .replace("    W,", "")
                .replace(
                    "notes.elements().buffer(), out",
                    "notes.elements().buffer(), out.buffer()",
                ),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn projected_range_requires_an_independent_inline_owner() {
    let dir = fresh_temp_dir("projected-range-separation");
    let base = r#"use std.prelude.*;
struct Target { bytes: Vec<u8> }
fn consume(dst: *Target, src: Slice<u8>)
where requires separated(src, dst.bytes.storage_view())
{
    dst.bytes.clear();
    for i in 0usize..src.len() {
        dst.bytes.push(src[i].*);
    }
}
"#;
    let good = r#"
fn copy(dst: *Target, split: usize) {
    let text = String.from_str("ab");
    consume(dst, text.as_bytes());
    consume(dst, text.as_bytes().slice(0usize, split).unwrap());
}
"#;
    let (errors, diagnostics) = check_case(&dir, "projected", &format!("{base}{good}"));
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "same_storage",
            "fn bad(dst: *Target) { consume(dst, dst.bytes.as_slice()); }",
        ),
        (
            "loaded_pointer",
            r#"struct Holder { ptr: *Target, bytes: Vec<u8> }
fn bad(dst: *Target, holder: *Holder) {
    consume(dst, holder.ptr.*.bytes.as_slice());
}"#,
        ),
        (
            "merged_alias",
            r#"fn bad(dst: *Target, choose: bool) {
    let text = String.from_str("ab");
    let bytes = if choose { text.as_bytes() } else { dst.bytes.as_slice() }
    consume(dst, bytes);
}"#,
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &format!("{base}{invalid}"));
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn explicit_empty_result_discharges_only_carried_separation() {
    let dir = fresh_temp_dir("empty-carried-call");
    let source = r#"use std.prelude.*;
fn deliver(rows: Slice<Slice<u8>>, out: *Vec<u8>)
where requires separated(rows'reach, out.buffer())
{}
fn absent() -> &empty_view() Slice<Slice<u8>> {
    Slice<Slice<u8>>.empty()
}
fn caller(out: *Vec<u8>) {
    deliver(absent(), out);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "empty", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let direct = source.replace("rows'reach", "rows");
    let (errors, diagnostics) = check_case(&dir, "descriptor", &direct);
    assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");

    let opaque = source.replace("&empty_view() ", "");
    let (errors, diagnostics) = check_case(&dir, "unspecified", &opaque);
    assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");

    let invalid = r#"use std.prelude.*;
fn retain(rows: Slice<Slice<u8>>) -> &empty_view() Slice<Slice<u8>> {
    rows
}
"#;
    let (errors, diagnostics) = check_case(&dir, "invalid_bound", invalid);
    assert!(errors > 0 && diagnostics.contains("E7304"), "{diagnostics}");
}

#[test]
fn a_returned_payload_borrows_the_current_variant_until_the_next_overwrite() {
    let dir = fresh_temp_dir("returned-layout");
    let inline = r#"use std.prelude.*;

struct Holder { slab: ?u32, count: u64 }

fn step(p: *u32) -> &p *u32 {
    p.* += 1u32;
    p
}

impl Holder {
    fn get(*self) -> &self.slab *u32 {
        if self.slab is owner? do {
            return owner;
        }
        std.panic.panic("no owner")
    }

    fn submit(*self) -> u32 {
        if self.slab is null do { self.slab.* = 4u32; }
        let result = step(self.get());
        self.count.* += 1u64;
        result.*
    }
}
"#;
    let boxed = inline
        .replace("slab: ?u32", "slab: ?Box<u32>")
        .replace("return owner;", "return owner.as_ptr();")
        .replace("self.slab.* = 4u32", "self.slab.* = Box<u32>.new(4u32)");
    for (name, source) in [("inline", inline), ("boxed", &boxed)] {
        let (errors, diagnostics) = check_case(&dir, name, source);
        assert_eq!(errors, 0, "{diagnostics}");
        for (tag, use_view) in [("read", "result.*"), ("relay", "step(result).*")] {
            let stale = source.replace("result.*", &format!("self.slab.* = null; {use_view}"));
            let (errors, diagnostics) = check_case(&dir, &format!("{name}_{tag}"), &stale);
            assert!(
                errors > 0 && (diagnostics.contains("E7303") || diagnostics.contains("E7302")),
                "{name} {tag}: {diagnostics}"
            );
        }
    }
}

#[test]
fn separated_pointer_loads_follow_stored_addresses_through_updates() {
    let dir = fresh_temp_dir("separated-pointer-loads");
    let source = r#"use std.prelude.*;
struct Value { borrowed: *u32 }
struct Context { target: *Value, sibling: *Value }
fn render(ctx: *Context, source: ?*Value)
where requires separated(source'reach, ctx.target.*'reach)
{}
fn run(input: *u32) {
    var dst = Value { borrowed: input }
    var ctx = Context { target: dst.ref, sibling: dst.ref }
    let src = Value { borrowed: input }
    UPDATE
    render(ctx.ref, src.ref);
}
"#;
    for (label, update, valid) in [
        ("distinct", "", true),
        ("sibling", "ctx.sibling = src.ref;", true),
        ("direct", "ctx.target = src.ref;", false),
        (
            "branch",
            "if input.* != 0u32 { ctx.target = src.ref; }",
            false,
        ),
        (
            "overwrite",
            "ctx.target = src.ref; ctx.target = dst.ref;",
            true,
        ),
        ("indirect", "let p = ctx.ref; p.target.* = src.ref;", false),
        (
            "indirect_sibling",
            "let p = ctx.ref; p.sibling.* = src.ref;",
            true,
        ),
        (
            "indirect_overwrite",
            "let p = ctx.ref; p.target.* = src.ref; p.target.* = dst.ref;",
            true,
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, label, &source.replace("UPDATE", update));
        if valid {
            assert_eq!(errors, 0, "{label}: {diagnostics}");
        } else {
            assert!(
                errors > 0 && diagnostics.contains("E7307"),
                "{label}: {diagnostics}"
            );
        }
    }
    let plain = source
        .replace("UPDATE", "")
        .replace("?*Value", "*Value")
        .replace("'reach", "")
        .replace("ctx.ref, src.ref", "ctx.ref, dst.ref");
    let (errors, diagnostics) = check_case(&dir, "plain", &plain);
    assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
    let nested = source
        .replace("UPDATE", "")
        .replace("?*Value", "Value")
        .replace("ctx.ref, src.ref", "ctx.ref, src")
        .replace("ctx.target.*'reach", "ctx.target.*.borrowed.*'reach");
    let (errors, diagnostics) = check_case(&dir, "nested", &nested);
    assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
    let distinct = nested.replace(
        "let src = Value { borrowed: input }",
        "var local = 0u32; let src = Value { borrowed: local.ref }",
    );
    let (errors, diagnostics) = check_case(&dir, "distinct_nested", &distinct);
    assert_eq!(errors, 0, "{diagnostics}");
}

#[test]
fn aggregate_loans_follow_projection_and_scope_exit() {
    let dir = fresh_temp_dir("aggregate_loan_scope");
    let source = r#"use std.prelude.*;
struct Unit { data: Vec<u32>, result: ?u32 = null }
struct State { unit: *Unit, value: ?u32, other: *Unit }
struct Wrap { payload: State }
fn build() -> Unit {
    var scratch = Unit { data: Vec<u32>.new() }
    var sibling = Unit { data: Vec<u32>.new() }
    let keep = do {
        let unit = scratch.ref;
        var state = State { unit: unit, value: unit.result.*, other: sibling.ref }
        state.other
    }
    let out = scratch;
    let _ = keep.data.len();
    out
}
"#;
    let (errors, diagnostics) = check_case(&dir, "sibling_only", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (label, value) in [
        ("pointer", "state.unit"),
        (
            "nested",
            "let wrap = Wrap { payload: state } wrap.payload.unit",
        ),
    ] {
        let src = source.replace("state.other", value);
        let (errors, diagnostics) = check_case(&dir, label, &src);
        assert!(
            errors > 0 && diagnostics.contains("E7403"),
            "{label}: {diagnostics}"
        );
    }
}

#[test]
fn separation_survives_typed_sibling_stores_but_not_pointer_replacement() {
    let dir = fresh_temp_dir("separation-slot-stores");
    let source = r#"use std.prelude.*;
struct Value { id: u32 }
struct State { world: *Value, result: ?*?u32 }
fn emit(module: *State, debug: ?*Value)
where requires separated(debug'reach, module.world.*'reach)
{}
fn definitions(module: *State, session: ?*Value)
where requires separated(session'reach, module.world.*'reach)
{
    for i in 0usize..2usize {
        if module.result.* is out? do {
            out.* = 1u32;
        }
        emit(module, session);
    }
}
"#;
    let (errors, diagnostics) = check_case(&dir, "scalar", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let invalid = source
        .replace("?*Value", "*Value")
        .replace("?*?u32", "?**Value")
        .replace("out.* = 1u32;", "out.* = session;");
    let (errors, diagnostics) = check_case(&dir, "pointer_alias", &invalid);
    assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
}

#[test]
fn separated_pointer_paths_can_share_a_formal_slot() {
    let dir = fresh_temp_dir("same-formal-pointer-paths");
    let source = r#"use std.prelude.*;
struct Context { left: *u32, right: *u32 }
fn touch(ctx: *Context)
where requires separated(ctx.left.*, ctx.right.*)
{}
fn caller() {
    var a = 0u32;
    var b = 0u32;
    var ctx = Context { left: a.ref, right: b.ref }
    touch(ctx.ref);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "distinct", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (label, invalid) in [
        ("initial", source.replace("right: b.ref", "right: a.ref")),
        ("repeated", source.replace("ctx.right.*", "ctx.left.*")),
        (
            "store",
            source.replace("touch(ctx.ref);", "ctx.left = b.ref; touch(ctx.ref);"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, label, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{label}: {diagnostics}"
        );
    }
    // Precondition erasure is diagnosed during function coercion,
    // before argument alias checks.
    let erased = source.replace("touch(ctx.ref);", "let f = touch; f(ctx.ref);");
    let (errors, diagnostics) = check_case(&dir, "erased", &erased);
    assert!(errors > 0 && diagnostics.contains("E2268"), "{diagnostics}");
}

#[test]
fn separated_pointer_load_forwarding_requires_unchanged_paths() {
    let dir = fresh_temp_dir("separated-pointer-forwarding");
    let source = r#"use std.prelude.*;
struct Context { target: *u32, sibling: *u32 }
fn render(ctx: *Context, source: *u32)
where requires separated(source, ctx.target.*)
{}
fn relay(ctx: *Context, source: *u32)
where requires separated(ctx.target.*, source)
{
    render(ctx, source);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "exact", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (label, invalid) in [
        (
            "sibling",
            source.replace("ctx.target.*, source", "ctx.sibling.*, source"),
        ),
        (
            "root",
            source.replace("ctx.target.*, source", "ctx, source"),
        ),
        (
            "write",
            source.replace(
                "render(ctx, source);",
                "ctx.target.* = source; render(ctx, source);",
            ),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, label, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{label}: {diagnostics}"
        );
    }
}

#[test]
fn pointer_separation_survives_pointee_updates_but_not_rebinding() {
    let dir = fresh_temp_dir("loaded_pointer_loop");
    let original = r#"use std.prelude.*;
struct World { cached: Vec<u32>, id: usize }
struct State { world: *World, failed: ?*?u32, serial: usize }
fn emit(i: usize, module: *State, .debug: ?*World = null)
where
    requires separated(debug'reach, module.world.*'reach),
{
    module.serial.* += 1usize;
    if debug is s? do { s.id.* += i; }
    module.world.*.cached.push(3u32);
}
fn definitions(module: *State, session: ?*World)
where
    requires separated(session'reach, module.world.*'reach),
{
    for i in 0usize..2usize {
        if module.failed.* is out? do { out.* = 1u32; }
        emit(i, module, .debug = session);
    }
}
"#;
    let (errors, diagnostics) = check_case(&dir, "pointees", original);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, source) in [
        (
            "direct",
            original.replace(
                "emit(i, module,",
                "if session is s? do { module.world.* = s; } emit(i, module,",
            ),
        ),
        (
            "through_sibling",
            original
                .replace("?*?u32", "?**World")
                .replace("out.* = 1u32;", "if session is s? do { out.* = s; }"),
        ),
        (
            "through_peer",
            original
                .replace("cached: Vec<u32>,", "cached: Vec<u32>, slot: **World,")
                .replace("s.id.* += i;", "s.slot.*.* = s;"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &source);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn inline_slot_reborrows_distinguish_the_storage_from_its_content() {
    let dir = fresh_temp_dir("inline-slot-reborrows");
    let setup = r#"use meta;
use builtin.mem.MaybeUninit;
use std.prelude.*;

pub struct Payload {
    target: *u8,
    count: usize,
}

pub struct Holder {
    item: Payload,
}

impl Holder {
    pub fn slot(*self) -> &self.item'refcell *Payload
    where
        outcomes empty_effect(),
    {
        self.item
    }
}

"#;
    let local = r#"pub fn local_access(value: Payload) -> usize
where
    outcomes system(),
{
    var holder = Holder { item: value }
    let ptr = holder.slot();
    ptr.count.* = 9usize;
    ptr.count.*
}

pub fn raw_count(value: Payload) -> usize
where
    outcomes system(),
{
    var wrapped = MaybeUninit<Payload>.new(value);
    let pointer = unsafe { wrapped.ref.as_ptr() }
    let field = meta.structs.field_ptr(pointer, .count);
    unsafe { builtin.mem.read(field) }
}
"#;
    let (errors, diagnostics) = check_case(&dir, "slot", &format!("{setup}{local}"));
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, code, body) in [
        (
            "indirect",
            "E7301",
            r#"pub fn indirect(value: Payload) -> u8
where
    outcomes system(),
{
    var holder = Holder { item: value }
    let ptr = holder.slot();
    let target = ptr.target.*;
    target.*
}
"#,
        ),
        (
            "raw_load",
            "E7301",
            r#"pub fn raw_load(value: Payload) -> u8
where
    outcomes system(),
{
    var wrapped = MaybeUninit<Payload>.new(value);
    let pointer = unsafe { wrapped.ref.as_ptr() }
    let field = meta.structs.field_ptr(pointer, .target);
    let target = unsafe { builtin.mem.read(field) }
    target.*
}
"#,
        ),
        (
            "escape",
            "E7306",
            r#"pub fn escape() -> *u8 {
    let local = 4u8;
    var holder = Holder { item: Payload { target: local.ref, count: 1usize } }
    let ptr = holder.slot();
    ptr.target.*
}
"#,
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &format!("{setup}{body}"));
        assert!(
            errors > 0 && diagnostics.contains(code),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn forwarded_allocation_uses_known_members_of_a_mixed_view() {
    let dir = fresh_temp_dir("mixed-allocation-union");
    let source = r#"use std.prelude.*;
struct Pair { left: Vec<u8>, right: Vec<u8>, marker: *u32 }
impl Pair {
    spec fn storage(*self) -> MemoryView {
        union_view(self.marker.*'refcell, self.right.buffer())
    }
}
fn accept(view: Slice<u8>, dst: *Vec<u8>)
where requires separated(dst.buffer(), view)
{}
fn relay(src: *Pair, dst: *Pair)
where requires separated(dst.left.buffer(), src.storage())
{
    accept(src.right.as_slice(), dst.left);
}
"#;
    for (name, valid) in [
        ("after", source.to_string()),
        (
            "before",
            source.replace(
                "self.marker.*'refcell, self.right.buffer()",
                "self.right.buffer(), self.marker.*'refcell",
            ),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &valid);
        assert_eq!(errors, 0, "{name}: {diagnostics}");
    }
    for (name, invalid) in [
        (
            "sibling",
            source.replace("src.right.as_slice()", "src.left.as_slice()"),
        ),
        (
            "destination",
            source.replace("as_slice(), dst.left", "as_slice(), dst.right"),
        ),
        (
            "partial",
            source.replace("self.right.buffer()", "self.right.sub_view(1usize, 2usize)"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn forwarded_allocation_proof_is_specific_to_both_field_paths() {
    let dir = fresh_temp_dir("owned-buffer-relay");
    let source = r#"use std.prelude.*;
struct Pair { left: Vec<u8>, right: Vec<u8> }
fn accept(view: Slice<u8>, dst: *Vec<u8>)
where requires separated(dst.buffer(), view)
{}
fn relay(src: *Pair, dst: *Pair)
where requires separated(dst.left.buffer(), src.right.buffer())
{
    let bytes = src.right.as_slice();
    let part? = bytes.slice(0usize, 1usize) else { return; }
    accept(part, dst.left);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "corresponding", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        (
            "source",
            source.replace("src.right.as_slice()", "src.left.as_slice()"),
        ),
        (
            "destination",
            source.replace("part, dst.left", "part, dst.right"),
        ),
        ("alias", source.replace("part, dst.left", "part, src.right")),
        (
            "partial",
            source.replace("src.right.buffer()", "src.right.sub_view(1usize, 2usize)"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn nested_owned_batches_require_every_connected_origin() {
    let dir = fresh_temp_dir("nested-owned-batches");
    let source = r#"use std.prelude.*;
fn accept(rows: Slice<Slice<u32>>, dst: *Vec<u32>) -> void
where requires separated(rows'reach, dst.buffer())
{}
fn batch() {
    var dst = Vec<u32>.new();
    var inputs = Vec<Vec<u32>>.new();
    inputs.push(Vec<u32>.new());
    var views = Vec<Slice<u32>>.new();
    for i in 0usize..inputs.len() {
        views.push(inputs.get_ref(i).unwrap().as_slice());
    }
    accept(views.as_slice(), dst.ref);
    let fixed = [Vec<u32>.new(), Vec<u32>.new()];
    let items = [fixed[0usize].as_slice(), fixed[1usize].as_slice()];
    accept(items.as_slice(), dst.ref);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "independent", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let param = source
        .replace(
            "fn batch() {\n    var dst = Vec<u32>.new();",
            "fn batch(dst: *Vec<u32>) {",
        )
        .replace("dst.ref", "dst");
    let (errors, diagnostics) = check_case(&dir, "parameter", &param);
    assert_eq!(errors, 0, "{diagnostics}");
    let mixed = param.replace(
        "    accept(views",
        "    views.push(dst.as_slice());\n    accept(views",
    );
    let (errors, diagnostics) = check_case(&dir, "parameter_alias", &mixed);
    assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
    for (name, invalid) in [
        (
            "connected",
            source.replace(
                "    accept(views",
                "    views.push(dst.as_slice());\n    accept(views",
            ),
        ),
        (
            "fixed",
            source.replace("fixed[1usize].as_slice()", "dst.as_slice()"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
    }
}

#[test]
fn nested_range_separation_checks_each_element_owner() {
    let dir = fresh_temp_dir("nested-range-owner");
    let source = r#"use std.prelude.*;
fn accept(rows: Slice<Slice<u32>>, dst: *Vec<u32>) -> void
where requires separated(rows'reach, dst.buffer())
{}
fn independent() -> void {
    var src = Vec<u32>.new();
    var dst = Vec<u32>.new();
    accept([src.as_slice(), src.as_slice()].as_slice(), dst.ref);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "independent", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let named = source.replace(
        "accept([src.as_slice(), src.as_slice()].as_slice(), dst.ref);",
        "let batch = [src.as_slice(), src.as_slice()]; accept(batch.as_slice(), dst.ref);",
    );
    let (errors, diagnostics) = check_case(&dir, "named", &named);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, input) in [("inline_alias", source), ("named_alias", named.as_str())] {
        let alias = input.replace("src.as_slice()]", "dst.as_slice()]");
        let (errors, diagnostics) = check_case(&dir, name, &alias);
        assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
    }
}

#[test]
fn forwarded_range_needs_the_reach_of_nested_elements() {
    let dir = fresh_temp_dir("nested-range-forwarding");
    let source = r#"use std.prelude.*;
struct Pair { left: Vec<u32>, right: Vec<u32> }
fn insert(dst: *Vec<u32>, src: Slice<u32>) -> u32
where requires separated(src, dst.buffer())
{
    dst.reserve(1usize);
    src[0usize].*
}
fn relay(dst: *Pair, rows: Slice<Slice<u32>>) -> u32
where requires separated(rows'reach, dst.left.buffer())
{
    insert(dst.left, rows[0usize].*)
}
"#;
    let (errors, diagnostics) = check_case(&dir, "carried", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, invalid) in [
        ("outer_only", source.replace("rows'reach", "rows")),
        (
            "sibling",
            source.replace("dst.left.buffer()", "dst.right.buffer()"),
        ),
        (
            "wrong_source",
            source
                .replace(
                    "rows: Slice<Slice<u32>>",
                    "other: Slice<Slice<u32>>, rows: Slice<Slice<u32>>",
                )
                .replace("rows'reach", "other'reach"),
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn interface_write_does_not_store_into_every_owner_of_a_view() {
    let dir = fresh_temp_dir("container-owner");
    let source = r#"struct Parent { p: *i32 }
impl Drop for Parent { fn drop(*self) { let _ = self.p.*.*; } }
struct Child { p: *Parent }
struct Link { p: *Child }
derive Clone, Copy for Link;
struct Holder { link: Link }
pub fn observe(h: *Holder, x: Link) { let _ = h.link.*; let _ = x; }
fn main() -> i32 {
    let n = 42;
    let parent = Parent { p: n.ref }
    let child = Child { p: parent.ref }
    let link = Link { p: child.ref }
    let h = Holder { link: link }
    observe(h.ref, link);
    42
}
"#;
    let (errors, diagnostics) = check_case(&dir, "owner", source);
    assert_eq!(errors, 0, "{diagnostics}");

    let temporary = source.replace(
        "observe(h.ref, link);",
        "observe(Holder { link: link }.ref, link);",
    );
    let (errors, diagnostics) = check_case(&dir, "temporary", &temporary);
    assert_eq!(errors, 0, "{diagnostics}");
}

#[test]
fn repeated_owner_fields_do_not_turn_local_writes_into_connections() {
    let dir = fresh_temp_dir("repeated-owner");
    let mut source = String::from("use std.prelude.*;\nstruct Node0 { value: i32 }\n");
    for n in 1..=10 {
        let prev = n - 1;
        source.push_str(&format!(
            "struct Node{n} {{ a: *Node{prev}, b: *Node{prev} }}\n"
        ));
    }
    source.push_str(
        r#"struct Link { left: *Node10, right: *i32 }
derive Clone, Copy for Link;
pub fn collect(a: *Node10, b: *i32) {
    let items = Vec<?Link>.new();
    items.push(null);
    var i = 0;
    while i < 2 {
        items[0usize].* = Link { left: a, right: b }
        i += 1;
    }
}
"#,
    );
    let (errors, diagnostics) = check_case(&dir, "shared", &source);
    assert_eq!(errors, 0, "{diagnostics}");

    // A later field can still reach the destination after a shared subtree.
    let external = source.replace("b: *Node9", "b: *?Link").replace(
        "items[0usize].* =",
        "let slot = if i == 0 { items[0usize] } else { a.b.* }\n        slot.* =",
    );
    let (errors, diagnostics) = check_case(&dir, "external", &external);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("connect(b, a)"),
        "{diagnostics}"
    );
}

#[test]
fn indexed_overwrite_preserves_view_sources_without_connecting_their_owners() {
    let dir = fresh_temp_dir("element-owner");
    let local = r#"use std.prelude.*;
struct Link { left: *i32, right: *i32 }
derive Clone, Copy for Link;
pub fn collect(a: *i32, b: *i32) -> i32 {
    let items = Vec<?Link>.new();
    items.push(null);
    var i = 0;
    while i < 2 {
        items[0usize].* = Link { left: a, right: b }
        i += 1;
    }
    42
}
fn main() -> i32 { let x = 1; let y = 2; collect(x.ref, y.ref) }
"#;
    let (errors, diagnostics) = check_case(&dir, "local", local);
    assert_eq!(errors, 0, "{diagnostics}");

    let external = r#"use std.prelude.*;
struct Link { left: *i32, right: *i32 }
derive Clone, Copy for Link;
pub fn collect(a: *i32, b: *i32, dest: *?Link, local: bool) {
    let items = Vec<?Link>.new();
    items.push(null);
    let slot = if local { items[0usize] } else { dest }
    slot.* = Link { left: a, right: b }
}
"#;
    let (errors, diagnostics) = check_case(&dir, "external", external);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("connect(a, dest)"),
        "{diagnostics}"
    );
}

#[test]
fn issue_0050_multihop_pointer_and_connect_soundness() {
    let dir = fresh_temp_dir("issue0050");

    // d01: direct 3-hop write `p2.*.* = local.ref` (no helper) -> E7302.
    let d01 = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    var p1: **Boxed = slot.ref;
    var p2: ***Boxed = p1.ref;
    do {
        let local = Boxed { v: 42 };
        p2.*.* = local.ref;
    };
    slot.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "d01", d01);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "d01 direct 3-hop write must fail with E7302, got errs={errs}: {diags}"
    );

    // d06c: direct struct-wrapped 3-hop write `hp.pp.*.* = local.ref` -> E7302.
    let d06c = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
struct Holder { pp: **Boxed }
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    var h = Holder { pp: slot.ref };
    var hp: *Holder = h.ref;
    do {
        let local = Boxed { v: 42 };
        hp.pp.*.* = local.ref;
    };
    slot.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "d06c", d06c);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "d06c struct 3-hop write must fail with E7302, got errs={errs}: {diags}"
    );

    // w2b_22a: 3-hop Connect helper `stash_deep(p1.ref, local.ref)` -> E7302.
    let w2b_22a = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
fn stash_deep(out: ***Boxed, p: *Boxed) { out.*.* = p; }
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    var p1: **Boxed = slot.ref;
    do {
        let local = Boxed { v: 42 };
        stash_deep(p1.ref, local.ref);
    };
    slot.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "w2b_22a", w2b_22a);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "w2b_22a 3-hop Connect helper must fail with E7302, got errs={errs}: {diags}"
    );

    // d06b: struct Connect helper `stash_h(h.ref, local.ref)` -> E7302.
    let d06b = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
struct Holder { pp: **Boxed }
fn stash_h(hp: *Holder, p: *Boxed) { hp.pp.*.* = p; }
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    var h = Holder { pp: slot.ref };
    do {
        let local = Boxed { v: 42 };
        stash_h(h.ref, local.ref);
    };
    slot.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "d06b", d06b);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "d06b struct Connect helper must fail with E7302, got errs={errs}: {diags}"
    );

    // d26: cross-function direct 3-hop escape into param `slot: **Boxed` -> E7306.
    let d26 = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
fn leak_direct(slot: **Boxed) {
    var p1: **Boxed = slot;
    var p2: ***Boxed = p1.ref;
    let local = Boxed { v: 42 };
    p2.*.* = local.ref;
}
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    leak_direct(slot.ref);
    slot.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "d26", d26);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "d26 cross-fn direct 3-hop escape must fail with E7306, got errs={errs}: {diags}"
    );

    // d07: cross-function 3-hop Connect escape into param `slot: **Boxed` -> E7306.
    let d07 = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
fn stash_deep(out: ***Boxed, p: *Boxed) { out.*.* = p; }
fn leak_into(slot: **Boxed) {
    var p1: **Boxed = slot;
    let local = Boxed { v: 42 };
    stash_deep(p1.ref, local.ref);
}
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    leak_into(slot.ref);
    slot.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "d07", d07);
    assert!(
        errs > 0 && diags.contains("E7306"),
        "d07 cross-fn 3-hop Connect escape must fail with E7306, got errs={errs}: {diags}"
    );

    // d03: direct 3-hop read of dead inner_slot & local -> E7302.
    let d03 = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var dslot: *Boxed = dummy.ref;
    var p1: **Boxed = dslot.ref;
    var p2: ***Boxed = p1.ref;
    do {
        let local = Boxed { v: 42 };
        var inner_slot: *Boxed = local.ref;
        p1 = inner_slot.ref;
    };
    let loaded: *Boxed = p2.*.*;
    loaded.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "d03", d03);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "d03 direct 3-hop dead-slot read must fail with E7302, got errs={errs}: {diags}"
    );

    // 4-hop write `p3.*.*.* = local.ref` -> E7302.
    let hop4 = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    var p1: **Boxed = slot.ref;
    var p2: ***Boxed = p1.ref;
    var p3: ****Boxed = p2.ref;
    do {
        let local = Boxed { v: 42 };
        p3.*.*.* = local.ref;
    };
    slot.v.*
}
"#;
    let (errs, diags) = check_case(&dir, "hop4", hop4);
    assert!(
        errs > 0 && diags.contains("E7302"),
        "4-hop write must fail with E7302, got errs={errs}: {diags}"
    );

    // Cyclic self-referential pointer graph terminates cleanly with no infinite loop.
    let cyclic_ok = r#"struct Node { v: i32, next: ?*Node }
fn link(dst: *Node, src: *Node) { dst.next.* = src; }
fn main() -> i32 {
    var a = Node { v: 42, next: null };
    link(a.ref, a.ref);
    a.next match {
        p? => p.v.*,
        null => 0,
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "cyclic_ok", cyclic_ok, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "cyclic_ok", cyclic_ok, OptimizationLevel::O2),
        42
    );

    // Valid positive control: 3-hop write to outer-alive object succeeds at O0 & O2.
    let valid_3hop = r#"struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }
fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var alive = Boxed { v: 42 };
    var slot: *Boxed = dummy.ref;
    var p1: **Boxed = slot.ref;
    var p2: ***Boxed = p1.ref;
    do {
        p2.*.* = alive.ref;
    };
    slot.v.*
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "valid_3hop", valid_3hop, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "valid_3hop", valid_3hop, OptimizationLevel::O2),
        42
    );
}

#[test]
fn mixed_field_and_whole_moves_keep_the_right_destructors() {
    let dir = fresh_temp_dir("mixed_moves");
    let src = r#"struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
struct Pair { a: Trace, b: Trace, log: *i32 }
impl Drop for Pair {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + 4i32; }
}
fn pair(log: *i32) -> Pair {
    Pair { a: Trace { id: 1i32, log: log }, b: Trace { id: 2i32, log: log }, log: log }
}
fn choose(p: Pair, left: bool, right: bool, log: *i32) -> Pair {
    if left {
        Pair { a: p.a, b: Trace { id: 3i32, log: log }, log: log }
    } else {
        if right {
            p
        } else {
            Pair { a: Trace { id: 3i32, log: log }, b: p.b, log: log }
        }
    }
}
fn run(left: bool, right: bool) -> i32 {
    var log = 0i32;
    var before = 0i32;
    do {
        let q = choose(pair(log.ref), left, right, log.ref);
        before = log;
    };
    before * 100000i32 + log
}
fn eat(p: Pair) {}
fn eat_field(t: Trace) {}
fn overwrite(whole: bool, field: bool) -> i32 {
    var log = 0i32;
    do {
        var p = pair(log.ref);
        if whole { eat(p); } else { if field { eat_field(p.a); } }
        p = pair(log.ref);
    };
    log
}
fn main() -> i32 {
    if run(true, false) == 4242431 and run(false, true) == 421
        and run(false, false) == 4141423 and overwrite(true, false) == 421421
        and overwrite(false, true) == 142421 and overwrite(false, false) == 421421
    { 42 } else { 0 }
}
"#;
    for level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_case(&dir, "mixed", src, level), 42);
    }
    let invalid = src.replace("+ 4i32;", "+ self.a.id.*;");
    let (errors, diagnostics) = check_case(&dir, "reads_moved", &invalid);
    assert!(
        errors > 0 && diagnostics.contains("accesses moved-out field"),
        "{diagnostics}"
    );
}

#[test]
fn issue_0026_conditional_partial_move_and_partial_init_drops() {
    let dir = fresh_temp_dir("issue0026");

    // D26-A: conditional partial move `if flag { eat(p.a); }` on both `false` (21) and `true` (12).
    let d26_a = r#"struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
struct Pair { a: Trace, b: Trace }
fn eat(t: Trace) { let _ = t.id; }

fn run(flag: bool) -> i32 {
    var log = 0i32;
    do {
        let p = Pair {
            a: Trace { id: 1i32, log: log.ref },
            b: Trace { id: 2i32, log: log.ref },
        };
        if flag { eat(p.a); }
    };
    log
}
fn main() -> i32 {
    let r_false = run(false);
    let r_true = run(true);
    if r_false == 21 and r_true == 12 { 42 } else { r_false }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "d26_a", d26_a, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "d26_a", d26_a, OptimizationLevel::O2),
        42
    );

    // D26-A symmetric branches: `if flag { eat(p.a); } else { eat(p.b); }` -> true=12, false=21.
    let d26_a_sym = r#"struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
struct Pair { a: Trace, b: Trace }
fn eat(t: Trace) { let _ = t.id; }

fn run(flag: bool) -> i32 {
    var log = 0i32;
    do {
        let p = Pair {
            a: Trace { id: 1i32, log: log.ref },
            b: Trace { id: 2i32, log: log.ref },
        };
        if flag { eat(p.a); } else { eat(p.b); }
    };
    log
}
fn main() -> i32 {
    let r_true = run(true);
    let r_false = run(false);
    if r_true == 12 and r_false == 21 { 42 } else { r_true * 100 + r_false }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "d26_a_sym", d26_a_sym, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "d26_a_sym", d26_a_sym, OptimizationLevel::O2),
        42
    );

    // D26-B: call arg, struct literal (with custom Drop NOT run), tuple literal, array literal,
    // and 3-arg LIFO partial-init `!` error cleanup + success path no double-drop.
    let d26_b = r#"struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
struct Bundle { first: Trace, second: Trace, log: *i32 }
impl Drop for Bundle {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + 9i32; }
}
enum E { Fail }
fn mk(id: i32, log: *i32, fail: bool) -> !E Trace {
    if fail { error E.Fail } else { Trace { id: id, log: log } }
}
fn take2(a: Trace, b: Trace) -> i32 { a.id + b.id }
fn take3(a: Trace, b: Trace, c: Trace) -> i32 { a.id + b.id + c.id }

fn call_fail(log: *i32) -> !E i32 {
    take2(mk(1i32, log, false)!, mk(2i32, log, true)!)
}
fn call_fail3(log: *i32) -> !E i32 {
    take3(mk(1i32, log, false)!, mk(2i32, log, false)!, mk(3i32, log, true)!)
}
fn call_ok(log: *i32) -> !E i32 {
    take2(mk(1i32, log, false)!, mk(2i32, log, false)!)
}
fn struct_fail(log: *i32) -> !E i32 {
    let b = Bundle { first: mk(1i32, log, false)!, second: mk(2i32, log, true)!, log: log };
    b.first.id
}
fn tuple_fail(log: *i32) -> !E i32 {
    let t = (mk(1i32, log, false)!, mk(2i32, log, true)!);
    let (first, _) = t;
    first.id
}
fn array_fail(log: *i32) -> !E i32 {
    let a = [mk(1i32, log, false)!, mk(2i32, log, true)!];
    a[0].id.*
}

fn main() -> i32 {
    var l_call = 0i32;
    let _ = call_fail(l_call.ref)! { .Fail => 0i32 };
    var l_call3 = 0i32;
    let _ = call_fail3(l_call3.ref)! { .Fail => 0i32 };
    var l_ok = 0i32;
    let _ = call_ok(l_ok.ref)! { .Fail => 0i32 };
    var l_struct = 0i32;
    let _ = struct_fail(l_struct.ref)! { .Fail => 0i32 };
    var l_tuple = 0i32;
    let _ = tuple_fail(l_tuple.ref)! { .Fail => 0i32 };
    var l_arr = 0i32;
    let _ = array_fail(l_arr.ref)! { .Fail => 0i32 };

    if l_call == 1
        and l_call3 == 21
        and l_ok == 21
        and l_struct == 1
        and l_tuple == 1
        and l_arr == 1
    {
        42
    } else {
        l_call * 10000 + l_struct * 1000 + l_tuple * 100 + l_arr * 10 + l_ok
    }
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "d26_b", d26_b, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "d26_b", d26_b, OptimizationLevel::O2),
        42
    );
}

#[test]
fn issue_0040_bc_linear_fn_any_and_bitpacked_soundness() {
    let dir = fresh_temp_dir("issue0040bc");

    // f3_2d: generic `fn call_and_drop(f: fn() -> T) where T` called with `make_tok` -> E2237.
    let f3_2d = r#"struct Tok { id: i32 }
impl Linear for Tok {}
fn make_tok() -> Tok { Tok { id: 9 } }
fn call_and_drop(f: fn() -> T) -> i32 where T { let _ = f(); 42 }
fn main() -> i32 {
    call_and_drop(make_tok)
}
"#;
    let (errs, diags) = check_case(&dir, "f3_2d", f3_2d);
    assert!(
        errs > 0 && diags.contains("E2237"),
        "f3_2d must reject fn() -> Linear into affine generic T with E2237, got errs={errs}: {diags}"
    );

    // f3_2e: `fn sink_any(x: Any)` called with `Tok` -> E2237.
    let f3_2e = r#"struct Tok { id: i32 }
impl Linear for Tok {}
fn sink_any(x: Any) -> i32 { 42 }
fn main() -> i32 {
    sink_any(Tok { id: 7 })
}
"#;
    let (errs, diags) = check_case(&dir, "f3_2e", f3_2e);
    assert!(
        errs > 0 && diags.contains("E2237"),
        "f3_2e must reject Linear argument to Any parameter with E2237, got errs={errs}: {diags}"
    );

    // f3_2g: closure `|x: Any| -> i32 { 42 }` called with `Tok` -> rejected at closure def (`E2268`,
    // Issue 0056) or at call site (`E2237`, Issue 0040B).
    let f3_2g = r#"struct Tok { id: i32 }
impl Linear for Tok {}
fn main() -> i32 {
    let f = |x: Any| -> i32 { 42 };
    f(Tok { id: 7 })
}
"#;
    let (errs, diags) = check_case(&dir, "f3_2g", f3_2g);
    assert!(
        errs > 0 && (diags.contains("E2268") || diags.contains("E2237")),
        "f3_2g must reject Linear/Any closure with E2268 or E2237, got errs={errs}: {diags}"
    );

    // f3_2f: `^attrs.packed.bit` containing `Linear` newtype -> E2101.
    let f3_2f = r#"newtype LinU8 = u8;
impl Linear for LinU8 {}
^attrs.packed.bit
struct BadLin { x: LinU8 }
fn main() -> i32 {
    let b = BadLin { x: LinU8(7u8) };
    let bv = b'bitvec;
    bv.as(u8).as(i32)
}
"#;
    let (errs, diags) = check_case(&dir, "f3_2f", f3_2f);
    assert!(
        errs > 0 && diags.contains("E2101"),
        "f3_2f must reject Linear newtype in ^attrs.packed.bit with E2101, got errs={errs}: {diags}"
    );

    // Drop newtype inside `^attrs.packed.bit` -> E2101.
    let bad_drop_bp = r#"newtype DropU8 = u8;
impl Drop for DropU8 { fn drop(*self) {} }
^attrs.packed.bit
struct BadDrop { x: DropU8 }
fn main() -> i32 {
    let b = BadDrop { x: DropU8(7u8) };
    let bv = b'bitvec;
    bv.as(u8).as(i32)
}
"#;
    let (errs, diags) = check_case(&dir, "bad_drop_bp", bad_drop_bp);
    assert!(
        errs > 0 && diags.contains("E2101"),
        "Drop newtype in ^attrs.packed.bit must fail with E2101, got errs={errs}: {diags}"
    );

    // Positive control: POD newtype inside `^attrs.packed.bit` works cleanly at O0 & O2.
    let good_pod_bp = r#"newtype PodU8 = u8;
^attrs.packed.bit
struct GoodPod { x: PodU8 }
fn main() -> i32 {
    let b = GoodPod { x: PodU8(42u8) };
    let bv = b'bitvec;
    bv.as(u8).as(i32)
}
"#;
    assert_eq!(
        build_and_run_case(&dir, "good_pod_bp", good_pod_bp, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_case(&dir, "good_pod_bp", good_pod_bp, OptimizationLevel::O2),
        42
    );
}

#[test]
fn issue_0057_opt_continuation_not_copy_rejection() {
    let dir = fresh_temp_dir("issue_0057_opt_cont");

    // w3f_43_opt_cont_copy_duplicate_bypass: copying `?builtin.Continuation` twice in safe code
    // must be rejected with E7402.
    let w3f_opt = r#"effect suspend(catch k: builtin.Continuation) -> i32;
fn worker() -> #[suspend] i32 { suspend()# }
fn main() -> i32 {
    var k1: ?builtin.Continuation = null;
    var k2: ?builtin.Continuation = null;
    let _ = worker()# {
        suspend(k) => {
            let opt: ?builtin.Continuation = k;
            k1 = opt;
            k2 = opt;
            0
        },
    };
    42
}
"#;
    let (errs, diags) = check_case(&dir, "w3f_opt_cont", w3f_opt);
    assert!(
        errs > 0 && diags.contains("E7402"),
        "w3f_opt_cont must reject copying `?builtin.Continuation` with E7402, got errs={errs}: {diags}"
    );

    // Tuple wrapping `builtin.Continuation` must also be non-Copy (E7402).
    let tup_cont = r#"effect suspend(catch k: builtin.Continuation) -> i32;
fn worker() -> #[suspend] i32 { suspend()# }
fn main() -> i32 {
    let _ = worker()# {
        suspend(k) => {
            let pair = (k, 1);
            let a = pair;
            let b = pair;
            let (_, n1) = a;
            let (_, n2) = b;
            n1 + n2
        },
    };
    0
}
"#;
    let (errs, diags) = check_case(&dir, "tup_cont", tup_cont);
    assert!(
        errs > 0 && diags.contains("E7402"),
        "Tuple containing `builtin.Continuation` must reject double move with E7402, got errs={errs}: {diags}"
    );

    // Error-qualified `!SimpleErr builtin.Continuation` must also be non-Copy (E7402).
    let err_cont = r#"struct SimpleErr {}
effect suspend(catch k: builtin.Continuation) -> i32;
fn worker() -> #[suspend] i32 { suspend()# }
fn main() -> i32 {
    let _ = worker()# {
        suspend(k) => {
            let res: !SimpleErr builtin.Continuation = k;
            let a = res;
            let b = res;
            0
        },
    };
    0
}
"#;
    let (errs, diags) = check_case(&dir, "err_cont", err_cont);
    assert!(
        errs > 0 && diags.contains("E7402"),
        "Error-qualified `builtin.Continuation` must reject double move with E7402, got errs={errs}: {diags}"
    );
}

#[test]
fn issue_0013_single_call_oneshot_closure_move_and_linear_guards() {
    let dir = fresh_temp_dir("issue0013_oneshot");

    // 1. Passing a local oneshot closure twice to a single-call `%c fn` parameter must be rejected.
    let double_single_call = r#"struct Token { id: i32 }
impl Drop for Token { fn drop(*self) {} }
fn eat(t: Token) -> i32 { t.id }
fn call_once(f: %c fn(*i32) -> i32, x: *i32) -> i32 where c: Type.vars.Closure { f(x) }
fn main() -> i32 {
    let tok = Token { id: 7 };
    let cl = |x: *i32| -> i32 { eat(tok) + x.* };
    var n = 10i32;
    let a = call_once(cl, n.ref);
    let b = call_once(cl, n.ref);
    a + b
}
"#;
    let (errs, diags) = check_case(&dir, "double_single_call", double_single_call);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "passing local oneshot closure twice to single-call param must fail with E7401/E7402, got errs={errs}: {diags}"
    );

    // 2. Aliasing a local oneshot closure via `let cl2 = cl` must move `cl`.
    let alias_oneshot = r#"struct Token { id: i32 }
impl Drop for Token { fn drop(*self) {} }
fn eat(t: Token) -> i32 { t.id }
fn main() -> i32 {
    let tok = Token { id: 7 };
    let cl = || -> i32 { eat(tok) };
    let cl2 = cl;
    cl() + cl2()
}
"#;
    let (errs, diags) = check_case(&dir, "alias_oneshot", alias_oneshot);
    assert!(
        errs > 0 && (diags.contains("E7401") || diags.contains("E7402")),
        "aliasing and calling both copies of a oneshot closure must fail with E7401/E7402, got errs={errs}: {diags}"
    );

    // 3. Transitive multi-call (`call_twice_indirect` calls `call_once(f, x)` twice) must reject oneshot closure.
    let transitive_multi = r#"struct Token { id: i32 }
impl Drop for Token { fn drop(*self) {} }
fn eat(t: Token) -> i32 { t.id }
fn call_once(f: %c fn(*i32) -> i32, x: *i32) -> i32 where c: Type.vars.Closure { f(x) }
fn call_twice_indirect(f: %c fn(*i32) -> i32, x: *i32) -> i32 where c: Type.vars.Closure {
    call_once(f, x) + call_once(f, x)
}
fn main() -> i32 {
    let tok = Token { id: 7 };
    var n = 10i32;
    call_twice_indirect(|x: *i32| -> i32 { eat(tok) + x.* }, n.ref)
}
"#;
    let (errs, diags) = check_case(&dir, "transitive_multi", transitive_multi);
    assert!(
        errs > 0 && diags.contains("E7401"),
        "transitive multi-call param must reject oneshot closure with E7401, got errs={errs}: {diags}"
    );

    // 4. Passing a `Linear`-capturing closure to a single-call param without exact-once guarantee -> E7409.
    let linear_in_single_call = r#"struct MustCommit { v: i32 }
impl builtin.Linear for MustCommit {}
fn commit(m: MustCommit) -> i32 {
    let MustCommit { v } = m;
    v
}
fn maybe_call(cond: bool, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    if cond { f() } else { 0i32 }
}
fn main() -> i32 {
    let m = MustCommit { v: 42i32 };
    maybe_call(false, || -> i32 { commit(m) })
}
"#;
    let (errs, diags) = check_case(&dir, "linear_in_single_call", linear_in_single_call);
    assert!(
        errs > 0 && diags.contains("E7409"),
        "passing Linear-capturing closure to optional single-call param must fail with E7409, got errs={errs}: {diags}"
    );

    // 5. Positive control: passing a local oneshot closure ONCE to a single-call param succeeds at O0 & O2.
    let single_call_ok = r#"struct Token { id: i32, log: *i32 }
impl Drop for Token {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
fn eat(t: Token) -> i32 { t.id }
fn call_once(f: %c fn(*i32) -> i32, x: *i32) -> i32 where c: Type.vars.Closure { f(x) }
fn main() -> i32 {
    var drops = 0i32;
    let tok = Token { id: 30i32, log: drops.ref };
    let cl = |x: *i32| -> i32 { eat(tok) + x.* };
    var n = 11i32;
    let res = call_once(cl, n.ref);
    res + drops
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "single_call_ok",
            single_call_ok,
            OptimizationLevel::O0
        ),
        42
    );
    assert_eq!(
        build_and_run_case(
            &dir,
            "single_call_ok",
            single_call_ok,
            OptimizationLevel::O2
        ),
        42
    );

    // 6. Borrowing (non-consuming) closure called twice drops its captured Drop value ONCE at scope exit.
    let borrow_twice_ok = r#"struct Token { id: i32, log: *i32 }
impl Drop for Token {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
fn main() -> i32 {
    var drops = 0i32;
    var sum = 0i32;
    do {
        let tok = Token { id: 10i32, log: drops.ref };
        let cl = |x: *i32| -> i32 { tok.id + x.* };
        var n = 5i32;
        sum = cl(n.ref) + cl(n.ref) + drops * 100i32;
    };
    sum + drops * 10i32
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "borrow_twice_ok",
            borrow_twice_ok,
            OptimizationLevel::O0
        ),
        40
    );
    assert_eq!(
        build_and_run_case(
            &dir,
            "borrow_twice_ok",
            borrow_twice_ok,
            OptimizationLevel::O2
        ),
        40
    );

    // 7. Conditional single-call helper (`if cond { f() } else { 0 }`) drops oneshot closure capture
    //    EXACTLY ONCE on both `cond == true` (inside f) and `cond == false` (on scope exit).
    let maybe_call_oneshot_ok = r#"struct Token { id: i32, log: *i32 }
impl Drop for Token {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
fn eat(t: Token) -> i32 { t.id }
fn maybe_call(cond: bool, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    if cond { f() } else { 0i32 }
}
fn main() -> i32 {
    var d1 = 0i32;
    var d2 = 0i32;
    let d1p = d1.ref;
    let r1 = maybe_call(true, || -> i32 {
        let t = Token { id: 10i32, log: d1p };
        eat(t)
    });
    let t_outer1 = Token { id: 20i32, log: d1.ref };
    let r2 = maybe_call(true, || -> i32 { eat(t_outer1) });
    let t_outer2 = Token { id: 30i32, log: d2.ref };
    let r3 = maybe_call(false, || -> i32 { eat(t_outer2) });
    -- d1 == 2 (t + t_outer1), d2 == 1 (t_outer2 dropped uncalled), r1+r2+r3 == 30
    r1 + r2 + r3 + d1 * 10i32 + d2
}
"#;
    assert_eq!(
        build_and_run_case(
            &dir,
            "maybe_call_oneshot_ok",
            maybe_call_oneshot_ok,
            OptimizationLevel::O0
        ),
        51
    );
    assert_eq!(
        build_and_run_case(
            &dir,
            "maybe_call_oneshot_ok",
            maybe_call_oneshot_ok,
            OptimizationLevel::O2
        ),
        51
    );
}

#[test]
fn issue_0385_cold_vs_warm_mutex_field_and_soundness() {
    let dir = fresh_temp_dir("issue-0385-cold-mutex-field");
    let sysroot = repo_root().join("library");
    // Use a dedicated fresh cache directory so Run 1 is genuinely cold (builds sysroot `.flimg`)
    // and Run 2 is genuinely warm (mounts sysroot `.flimg` from disk).
    let fresh_cache = dir.join("cache");
    fs::create_dir_all(&fresh_cache).unwrap();

    // 1. Disjoint sibling field (`self.gate.lock()` + `self.items.push(value)`) MUST pass
    //    identically on both cold cache (Run 1) and warm cache (Run 2).
    let disjoint_ok_src = r#"use std.prelude.*;
use std.sync.Mutex;

pub struct Queue {
    gate: Mutex<u8>,
    items: Vec<u32>,
}

impl Queue {
    pub fn send(*self, value: u32)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        let guard = self.gate.lock();
        self.items.push(value);
    }
}
"#;
    let ok_path = dir.join("repro_ok.fl");
    fs::write(&ok_path, disjoint_ok_src).unwrap();

    let cold_ok = check_path_fcu(&ok_path, &sysroot, &fresh_cache, 1).expect("cold check");
    assert_eq!(
        cold_ok.error_count,
        0,
        "Issue 0385 cold cache must accept disjoint Mutex/Vec fields, got:\n{}",
        cold_ok.diagnostics.join("\n")
    );

    let warm_ok = check_path_fcu(&ok_path, &sysroot, &fresh_cache, 1).expect("warm check");
    assert_eq!(
        warm_ok.error_count,
        0,
        "Issue 0385 warm cache must accept disjoint Mutex/Vec fields, got:\n{}",
        warm_ok.diagnostics.join("\n")
    );

    // 2. Negative soundness check (warm & cold): holding a `MutexGuard` whose backing
    //    `Mutex` lives in a `Vec` buffer and then calling `v.push(...)` MUST be rejected
    //    with `E7302` at implicit `MutexGuard.drop` on BOTH warm and cold caches.
    let bad_mutex_in_vec_src = r#"use std.prelude.*;
use std.sync.Mutex;

pub fn bad_mutex_in_vec(v: *Vec<Mutex<u8>>, extra: Mutex<u8>)
where
    outcomes modify(v) and read(.heap) and write(.heap) and kill(v.buffer(), .heap) and system(),
{
    let guard = unsafe { v.as_ptr() }.lock();
    v.push(extra);
}
"#;
    let bad_vec_path = dir.join("bad_mutex_in_vec.fl");
    fs::write(&bad_vec_path, bad_mutex_in_vec_src).unwrap();

    // Warm cache check (reuses `fresh_cache` populated above, where `MutexGuard.drop` is demand-paged).
    let warm_bad =
        check_path_fcu(&bad_vec_path, &sysroot, &fresh_cache, 1).expect("warm bad check");
    let warm_bad_diag = warm_bad.diagnostics.join("\n");
    assert!(
        warm_bad.error_count > 0 && warm_bad_diag.contains("E7302"),
        "Issue 0385 warm cache must NOT skip MutexGuard dropck E7302, got (errors={}):\n{warm_bad_diag}",
        warm_bad.error_count
    );

    // 3. Negative soundness check: killing the SAME field (`self.items.push`) while holding a
    //    slice into `self.items` MUST still emit `E7302`.
    let bad_same_field_src = r#"use std.prelude.*;
use std.sync.Mutex;

pub struct Queue {
    gate: Mutex<u8>,
    items: Vec<u32>,
}

impl Queue {
    pub fn bad_same_field(*self, value: u32) -> usize
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap),
    {
        let s = self.items.as_slice();
        self.items.push(value);
        s.len()
    }
}
"#;
    let bad_same_path = dir.join("bad_same_field.fl");
    fs::write(&bad_same_path, bad_same_field_src).unwrap();

    let same_bad =
        check_path_fcu(&bad_same_path, &sysroot, &fresh_cache, 1).expect("same field check");
    let same_bad_diag = same_bad.diagnostics.join("\n");
    assert!(
        same_bad.error_count > 0 && same_bad_diag.contains("E7302"),
        "Issue 0385 must still reject same-field kill with E7302, got (errors={}):\n{same_bad_diag}",
        same_bad.error_count
    );
}

#[test]
fn issue_0386_projected_kill_and_rwlock_guard_push_soundness() {
    let dir = fresh_temp_dir("issue-0386-projected-kill");
    let sysroot = repo_root().join("library");
    let fresh_cache = dir.join("cache");
    fs::create_dir_all(&fresh_cache).unwrap();

    // 1. Projected kill through helper method call (both private and `pub` boundary):
    //    `append` declares `kill(self.items.buffer(), .heap)`, which is disjoint from `self.gate`.
    let repro_ok_src = r#"use std.prelude.*;
use std.sync.Mutex;

pub struct Queue {
    gate: Mutex<u8>,
    items: Vec<u32>,
}

impl Queue {
    fn append(*self, value: u32)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        self.items.push(value);
    }

    pub fn append_pub(*self, value: u32)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        self.items.push(value);
    }

    pub fn send(*self, value: u32)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        let guard = self.gate.lock();
        self.append(value);
        self.append_pub(value);
    }
}
"#;
    let repro_path = dir.join("repro_ok.fl");
    fs::write(&repro_path, repro_ok_src).unwrap();
    for label in ["cold", "warm"] {
        let rep = check_path_fcu(&repro_path, &sysroot, &fresh_cache, 1).expect("repro check");
        assert_eq!(
            rep.error_count,
            0,
            "Issue 0386 repro ({label}) must accept projected kill through call, got:\n{}",
            rep.diagnostics.join("\n")
        );
    }

    // 2. Pushing to a Vec inside an inline RwLock via its write guard (`guard.as_ptr().push(n)`).
    let guard_ok_src = r#"use std.prelude.*;
use std.sync.RwLock;

pub struct Store {
    data: RwLock<Vec<u32>>,
}

impl Store {
    fn append(*self, n: u32) {
        let guard = self.data.write();
        guard.as_ptr().push(n);
        guard.as_ptr().push(n + 1u32);
    }
}
"#;
    let guard_path = dir.join("guard_ok.fl");
    fs::write(&guard_path, guard_ok_src).unwrap();
    let guard_rep = check_path_fcu(&guard_path, &sysroot, &fresh_cache, 1).expect("guard check");
    assert_eq!(
        guard_rep.error_count,
        0,
        "Issue 0386 guard.fl must allow Vec.push through RwLockWriteGuard, got:\n{}",
        guard_rep.diagnostics.join("\n")
    );

    // 3. Negative soundness: projected kill through `self.append(value)` STILL invalidates
    //    views into the SAME field `self.items` (`E7302`).
    let bad_proj_same_src = r#"use std.prelude.*;
use std.sync.Mutex;

pub struct Queue {
    gate: Mutex<u8>,
    items: Vec<u32>,
}

impl Queue {
    pub fn append(*self, value: u32)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        self.items.push(value);
    }

    pub fn bad_same(*self, value: u32) -> usize
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        let s = self.items.as_slice();
        self.append(value);
        s.len()
    }
}
"#;
    let bad_proj_path = dir.join("bad_proj_same.fl");
    fs::write(&bad_proj_path, bad_proj_same_src).unwrap();
    let rep = check_path_fcu(&bad_proj_path, &sysroot, &fresh_cache, 1).expect("bad proj check");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "projected kill through call must still invalidate same-field slice (E7302), got:\n{diag}"
    );

    // 4. Negative soundness: holding a slice into `guard.as_ptr()` across `guard.as_ptr().push(n)`
    //    MUST still emit `E7302`.
    let bad_guard_slice_src = r#"use std.prelude.*;
use std.sync.RwLock;

pub struct Store {
    data: RwLock<Vec<u32>>,
}

impl Store {
    fn bad_slice(*self, n: u32) -> usize {
        let guard = self.data.write();
        let s = guard.as_ptr().as_slice();
        guard.as_ptr().push(n);
        s.len()
    }
}
"#;
    let bad_gs_path = dir.join("bad_guard_slice.fl");
    fs::write(&bad_gs_path, bad_guard_slice_src).unwrap();
    let rep = check_path_fcu(&bad_gs_path, &sysroot, &fresh_cache, 1).expect("bad guard slice");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "slice into RwLock<Vec> across push must still emit E7302, got:\n{diag}"
    );

    // 5. Negative soundness: RwLock stored INSIDE a Vec buffer — reallocating the Vec while
    //    holding a write guard MUST still emit `E7302`.
    let bad_rwlock_in_vec_src = r#"use std.prelude.*;
use std.sync.RwLock;

pub fn bad_rwlock_in_vec(v: *Vec<RwLock<u8>>, extra: RwLock<u8>)
where
    outcomes modify(v) and read(.heap) and write(.heap) and kill(v.buffer(), .heap) and system(),
{
    let guard = unsafe { v.as_ptr() }.write();
    v.push(extra);
}
"#;
    let bad_rv_path = dir.join("bad_rwlock_in_vec.fl");
    fs::write(&bad_rv_path, bad_rwlock_in_vec_src).unwrap();
    let rep = check_path_fcu(&bad_rv_path, &sysroot, &fresh_cache, 1).expect("bad rwlock in vec");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "RwLock inside Vec buffer across push must still emit E7302, got:\n{diag}"
    );

    // 6. Negative soundness: overwriting the RwLock slot itself while holding a write guard
    //    MUST still emit `E7302`.
    let bad_overwrite_lock_src = r#"use std.prelude.*;
use std.sync.RwLock;

pub struct Store {
    data: RwLock<Vec<u32>>,
}

pub fn bad_overwrite(fresh: RwLock<Vec<u32>>, init: RwLock<Vec<u32>>) {
    var st = Store { data: init };
    let guard = st.data.write();
    st.data = fresh;
}
"#;
    let bad_ow_path = dir.join("bad_overwrite_lock.fl");
    fs::write(&bad_ow_path, bad_overwrite_lock_src).unwrap();
    let rep = check_path_fcu(&bad_ow_path, &sysroot, &fresh_cache, 1).expect("bad overwrite lock");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "overwriting RwLock<Vec> slot while write guard is live must still emit E7302, got:\n{diag}"
    );
}

#[test]
fn issue_0387_0388_0389_condvar_aggregate_overwrite_and_sibling_vec_guard() {
    let dir = fresh_temp_dir("issue-0387-0389");
    let sysroot = repo_root().join("library");
    let fresh_cache = dir.join("cache");
    fs::create_dir_all(&fresh_cache).unwrap();

    // 1. Issue 0387 positive (cold + warm): generic `Mutex<T>` through `Condvar.wait_while`.
    let repro_0387 = r#"use std.sync.{Condvar, Mutex, Send}

struct Gate where T :- Send {
    state: Mutex<T>,
    ready: Condvar,
}

impl Gate<T> where T :- Send {
    fn wait(*self) {
        let guard = self.ready.wait_while(self.state.lock(), |value| false);
        let state = guard.as_ptr();
    }
}
"#;
    let p_0387 = dir.join("repro_0387.fl");
    fs::write(&p_0387, repro_0387).unwrap();
    for label in ["cold", "warm"] {
        let rep = check_path_fcu(&p_0387, &sysroot, &fresh_cache, 1).expect("0387 check");
        assert_eq!(
            rep.error_count,
            0,
            "Issue 0387 ({label}) must accept returned generic Condvar guard, got:\n{}",
            rep.diagnostics.join("\n")
        );
    }

    // 2. Issue 0387 negative soundness: using a pointer obtained BEFORE `wait_while` MUST fail `E7302`.
    let bad_0387 = r#"use std.sync.{Condvar, Mutex, Send}

struct Gate where T :- Send {
    state: Mutex<T>,
    ready: Condvar,
}

impl Gate<T> where T :- Send {
    fn bad_stale_ptr(*self) -> *T {
        let g0 = self.state.lock();
        let stale = g0.as_ptr();
        let _g1 = self.ready.wait_while(g0, |value| false);
        stale
    }
}
"#;
    let p_bad_0387 = dir.join("bad_0387.fl");
    fs::write(&p_bad_0387, bad_0387).unwrap();
    let rep = check_path_fcu(&p_bad_0387, &sysroot, &fresh_cache, 1).expect("bad 0387 check");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0387 must still reject pre-wait_while pointer with E7302, got:\n{diag}"
    );

    // 3. Issue 0388 positive (cold + warm): whole-aggregate overwrite satisfies per-field kill outcomes.
    let repro_0388 = r#"use std.prelude.*;

struct Pair {
    left: Vec<u32>,
    right: Vec<u32>,
}

impl Pair {
    pub fn reset(*self)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.left.buffer(), self.right.buffer(), .heap) and system(),
    {
        self.* = Pair { left: Vec<u32>.new(), right: Vec<u32>.new() }
    }
}
"#;
    let p_0388 = dir.join("repro_0388.fl");
    fs::write(&p_0388, repro_0388).unwrap();
    let rep = check_path_fcu(&p_0388, &sysroot, &fresh_cache, 1).expect("0388 check");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0388 must accept per-field kill outcomes on aggregate overwrite, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 4. Issue 0388 negative A: missing `self.right.buffer()` MUST still fail `E7301`.
    let bad_0388_missing = r#"use std.prelude.*;

struct Pair {
    left: Vec<u32>,
    right: Vec<u32>,
}

impl Pair {
    pub fn reset(*self)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.left.buffer(), .heap) and system(),
    {
        self.* = Pair { left: Vec<u32>.new(), right: Vec<u32>.new() }
    }
}
"#;
    let p_bad_0388_m = dir.join("bad_0388_missing.fl");
    fs::write(&p_bad_0388_m, bad_0388_missing).unwrap();
    let rep = check_path_fcu(&p_bad_0388_m, &sysroot, &fresh_cache, 1).expect("bad 0388 missing");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7301") && diag.contains("right"),
        "Issue 0388 missing field kill must emit E7301 mentioning right, got:\n{diag}"
    );

    // 5. Issue 0388 negative B: pre-existing buffer slice across aggregate overwrite MUST fail `E7302`.
    let bad_0388_stale = r#"use std.prelude.*;

struct Pair {
    left: Vec<u32>,
    right: Vec<u32>,
}

impl Pair {
    pub fn bad_reset(*self) -> usize
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.left.buffer(), self.right.buffer(), .heap) and system(),
    {
        let s = self.left.as_slice();
        self.* = Pair { left: Vec<u32>.new(), right: Vec<u32>.new() };
        s.len()
    }
}
"#;
    let p_bad_0388_s = dir.join("bad_0388_stale.fl");
    fs::write(&p_bad_0388_s, bad_0388_stale).unwrap();
    let rep = check_path_fcu(&p_bad_0388_s, &sysroot, &fresh_cache, 1).expect("bad 0388 stale");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0388 slice across aggregate overwrite must emit E7302, got:\n{diag}"
    );

    // 6. Issue 0389 positive: lock borrowed from `self.gates` buffer via `get_ref().unwrap().lock()`
    //    is disjoint from `self.items.push(value)`.
    let repro_0389 = r#"use std.prelude.*;
use std.sync.Mutex;

struct Store {
    gates: Vec<Mutex<u32>>,
    items: Vec<u32>,
}

impl Store {
    fn append(*self, value: u32) {
        let gate = self.gates.get_ref(0usize).unwrap();
        let guard = gate.lock();
        self.items.push(value);
    }
}
"#;
    let p_0389 = dir.join("repro_0389.fl");
    fs::write(&p_0389, repro_0389).unwrap();
    let rep = check_path_fcu(&p_0389, &sysroot, &fresh_cache, 1).expect("0389 check");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0389 repro must accept sibling Vec push while holding element lock guard, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 7. Issue 0389 negative A (`same.fl`): pushing to `self.gates` while holding a guard from
    //    `self.gates` MUST fail `E7302`.
    let same_0389 = r#"use std.prelude.*;
use std.sync.Mutex;

struct Store {
    gates: Vec<Mutex<u32>>,
    items: Vec<u32>,
}

impl Store {
    fn append(*self, value: u32) {
        let gate = self.gates.get_ref(0usize).unwrap();
        let guard = gate.lock();
        self.gates.push(Mutex<u32>.new(value));
    }
}
"#;
    let p_same_0389 = dir.join("same_0389.fl");
    fs::write(&p_same_0389, same_0389).unwrap();
    let rep = check_path_fcu(&p_same_0389, &sysroot, &fresh_cache, 1).expect("same 0389 check");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0389 same.fl must still reject push on same Vec with E7302, got:\n{diag}"
    );

    // 8. Issue 0389 negative B: loaded pointer fields (`PairPtr { a: *Vec<Mutex<u32>>, b: *Vec<u32> }`)
    //    may alias and MUST still reject with `E7302`.
    let bad_0389_alias = r#"use std.prelude.*;
use std.sync.Mutex;

struct PairPtr {
    a: *Vec<Mutex<u32>>,
    b: *Vec<u32>,
}

fn bad_alias(p: *PairPtr, value: u32) {
    let gate = p.a.*.get_ref(0usize).unwrap();
    let guard = gate.lock();
    p.b.*.push(value);
}
"#;
    let p_bad_0389_a = dir.join("bad_0389_alias.fl");
    fs::write(&p_bad_0389_a, bad_0389_alias).unwrap();
    let rep = check_path_fcu(&p_bad_0389_a, &sysroot, &fresh_cache, 1).expect("bad 0389 alias");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0389 aliased pointer fields must still emit E7302, got:\n{diag}"
    );
}

#[test]
fn issue_0390_0391_0392_nested_guard_condvar_sibling_and_ptr_column() {
    let dir = fresh_temp_dir("issue-0390-0392");
    let sysroot = repo_root().join("library");
    let fresh_cache = dir.join("cache");
    fs::create_dir_all(&fresh_cache).unwrap();

    // 1. Issue 0390 positive (cold + warm): both `self.lanes[i].lock()` and
    //    `self.lanes.get_ref(i).unwrap().lock()` followed by `guard.as_ptr().push(value)`.
    let repro_0390 = r#"use std.prelude.*;
use std.sync.Mutex;

struct Queue {
    lanes: Vec<Mutex<Vec<u32>>>,
}

impl Queue {
    fn push_index(*self, i: usize, value: u32) {
        let guard = self.lanes[i].lock();
        guard.as_ptr().push(value);
    }

    fn push_get_ref(*self, i: usize, value: u32) {
        let guard = self.lanes.get_ref(i).unwrap().lock();
        guard.as_ptr().push(value);
    }
}
"#;
    let p_0390 = dir.join("repro_0390.fl");
    fs::write(&p_0390, repro_0390).unwrap();
    for label in ["cold", "warm"] {
        let rep = check_path_fcu(&p_0390, &sysroot, &fresh_cache, 1).expect("0390 check");
        assert_eq!(
            rep.error_count,
            0,
            "Issue 0390 ({label}) must allow pushing to inner Vec through outer-Vec element lock, got:\n{}",
            rep.diagnostics.join("\n")
        );
    }

    // 2. Issue 0390 negative A: slice into the INNER Vec across `guard.as_ptr().push(value)` MUST fail `E7302`.
    let bad_0390_inner = r#"use std.prelude.*;
use std.sync.Mutex;

struct Queue {
    lanes: Vec<Mutex<Vec<u32>>>,
}

impl Queue {
    fn bad_inner_slice(*self, i: usize, value: u32) -> usize {
        let guard = self.lanes[i].lock();
        let s = guard.as_ptr().as_slice();
        guard.as_ptr().push(value);
        s.len()
    }
}
"#;
    let p_bad_0390_i = dir.join("bad_0390_inner.fl");
    fs::write(&p_bad_0390_i, bad_0390_inner).unwrap();
    let rep = check_path_fcu(&p_bad_0390_i, &sysroot, &fresh_cache, 1).expect("bad 0390 inner");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0390 inner Vec slice across push must still emit E7302, got:\n{diag}"
    );

    // 3. Issue 0390 negative B: pushing to OUTER `self.lanes` while holding `guard` MUST fail `E7302`.
    let bad_0390_outer = r#"use std.prelude.*;
use std.sync.Mutex;

struct Queue {
    lanes: Vec<Mutex<Vec<u32>>>,
}

impl Queue {
    fn bad_outer_push(*self, i: usize, extra: Mutex<Vec<u32>>) {
        let guard = self.lanes[i].lock();
        self.lanes.push(extra);
    }
}
"#;
    let p_bad_0390_o = dir.join("bad_0390_outer.fl");
    fs::write(&p_bad_0390_o, bad_0390_outer).unwrap();
    let rep = check_path_fcu(&p_bad_0390_o, &sysroot, &fresh_cache, 1).expect("bad 0390 outer");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0390 outer Vec push while holding element guard must still emit E7302, got:\n{diag}"
    );

    // 4. Issue 0391 positive: `ready.wait_while(self.lock.lock(), ...)` followed by `self.items.push(1u32)`.
    let repro_0391 = r#"use std.prelude.*;
use std.sync.{Condvar, Mutex}

struct Queue {
    lock: Mutex<u32>,
    items: Vec<u32>,
}

impl Queue {
    fn append(*self, ready: *Condvar) {
        let held = ready.wait_while(self.lock.lock(), |_state| false);
        self.items.push(1u32);
    }
}
"#;
    let p_0391 = dir.join("repro_0391.fl");
    fs::write(&p_0391, repro_0391).unwrap();
    let rep = check_path_fcu(&p_0391, &sysroot, &fresh_cache, 1).expect("0391 check");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0391 must accept sibling Vec.push after Condvar.wait_while, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 5. Issue 0391 negative: view acquired BEFORE `wait_while` MUST still fail `E7302`.
    let bad_0391 = r#"use std.prelude.*;
use std.sync.{Condvar, Mutex}

struct Queue {
    lock: Mutex<u32>,
    items: Vec<u32>,
}

impl Queue {
    fn bad_stale(*self, ready: *Condvar) -> u32 {
        let g0 = self.lock.lock();
        let old = g0.as_ptr();
        let _held = ready.wait_while(g0, |_state| false);
        old.*
    }
}
"#;
    let p_bad_0391 = dir.join("bad_0391.fl");
    fs::write(&p_bad_0391, bad_0391).unwrap();
    let rep = check_path_fcu(&p_bad_0391, &sysroot, &fresh_cache, 1).expect("bad 0391 check");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0391 pre-wait_while pointer must still emit E7302, got:\n{diag}"
    );

    // 6. Issue 0392 positive: `RwLock<Rows>` with unrelated `other: Vec<*u32>` column.
    let repro_0392 = r#"use std.prelude.*;
use std.sync.{RwLock, Send, Sync}

struct Rows {
    other: Vec<*u32>,
    items: Vec<u32>,
}

unsafe impl Send for Rows {}
unsafe impl Sync for Rows {}

impl Rows {
    fn append(*self, value: u32)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        self.items.push(value);
    }
}

struct Store {
    data: RwLock<Rows>,
}

impl Store {
    fn append(*self, n: u32) {
        let guard = self.data.write();
        guard.as_ptr().append(n);
    }
}
"#;
    let p_0392 = dir.join("repro_0392.fl");
    fs::write(&p_0392, repro_0392).unwrap();
    let rep = check_path_fcu(&p_0392, &sysroot, &fresh_cache, 1).expect("0392 check");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0392 must accept RwLock<Rows> with unrelated Vec<*u32> field, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 7. Issue 0392 negative: slice into `guard.as_ptr().items` across `append(n)` MUST still fail `E7302`.
    let bad_0392 = r#"use std.prelude.*;
use std.sync.{RwLock, Send, Sync}

struct Rows {
    other: Vec<*u32>,
    items: Vec<u32>,
}

unsafe impl Send for Rows {}
unsafe impl Sync for Rows {}

impl Rows {
    fn append(*self, value: u32)
    where
        outcomes modify(self) and read(.heap) and write(.heap) and kill(self.items.buffer(), .heap) and system(),
    {
        self.items.push(value);
    }
}

struct Store {
    data: RwLock<Rows>,
}

impl Store {
    fn bad_slice(*self, n: u32) -> usize {
        let guard = self.data.write();
        let s = guard.as_ptr().items.as_slice();
        guard.as_ptr().append(n);
        s.len()
    }
}
"#;
    let p_bad_0392 = dir.join("bad_0392.fl");
    fs::write(&p_bad_0392, bad_0392).unwrap();
    let rep = check_path_fcu(&p_bad_0392, &sysroot, &fresh_cache, 1).expect("bad 0392 check");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0392 slice across guarded append must still emit E7302, got:\n{diag}"
    );
}

#[test]
fn issue_0393_0394_0399_0406_0407_0408_verify_and_closure_soundness() {
    let dir = TempDir::new("luna_issue_0393_0408");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Issue 0393 positive: replacing inner Vec through outer Vec element MutexGuard must pass.
    let ok_0393 = r#"use std.prelude.*;
use std.sync.Mutex;

struct Queue {
    lanes: Vec<Mutex<Vec<u32>>>,
}

impl Queue {
    fn replace(*self, i: usize, value: Vec<u32>) {
        let guard = self.lanes[i].lock();
        guard.as_ptr().* = value;
    }
}
"#;
    let p_0393 = dir.join("ok_0393.fl");
    fs::write(&p_0393, ok_0393).unwrap();
    let rep = check_path_fcu(&p_0393, &sysroot, &fresh_cache, 1).expect("0393 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0393 inner vector replacement must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 2. Issue 0393 negative: inner slice taken before `guard.as_ptr().* = value` MUST fail E7302.
    let bad_0393 = r#"use std.prelude.*;
use std.sync.Mutex;

struct Queue {
    lanes: Vec<Mutex<Vec<u32>>>,
}

impl Queue {
    fn bad_replace(*self, i: usize, value: Vec<u32>) -> usize {
        let guard = self.lanes[i].lock();
        let s = guard.as_ptr().as_slice();
        guard.as_ptr().* = value;
        s.len()
    }
}
"#;
    let p_bad_0393 = dir.join("bad_0393.fl");
    fs::write(&p_bad_0393, bad_0393).unwrap();
    let rep = check_path_fcu(&p_bad_0393, &sysroot, &fresh_cache, 1).expect("0393 bad");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0393 inner slice across replacement must emit E7302, got:\n{diag}"
    );

    // 3. Issue 0394: quote pointer separation must reject aliasing (`E7307`) and accept disjoint local.
    let bad_0394 = r#"fn consume(x: *u32)
where
    quote p: lift *u32,
    requires separated(x, p),
{}

pub fn relay(x: *u32) {
    consume<x>(x);
}
"#;
    let p_bad_0394 = dir.join("bad_0394.fl");
    fs::write(&p_bad_0394, bad_0394).unwrap();
    let rep = check_path_fcu(&p_bad_0394, &sysroot, &fresh_cache, 1).expect("0394 bad");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7307"),
        "Issue 0394 aliased quote pointer must emit E7307, got:\n{diag}"
    );

    let ok_0394 = r#"fn consume(x: *u32)
where
    quote p: lift *u32,
    requires separated(x, p),
{}

pub fn relay(x: *u32) {
    var local = 0u32;
    consume<local.ref>(x);
}
"#;
    let p_ok_0394 = dir.join("ok_0394.fl");
    fs::write(&p_ok_0394, ok_0394).unwrap();
    let rep = check_path_fcu(&p_ok_0394, &sysroot, &fresh_cache, 1).expect("0394 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0394 disjoint quote pointer must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 4. Issue 0399: associated `spec fn -> MemoryEffect` override must allow `modify` and reject write under `read`.
    let ok_0399 = r#"struct Holder { value: u32 }
trait Sink {
    spec fn bound(*self) -> MemoryEffect { read(self) }
    fn mutate(*self) where outcomes Self.as(Sink).bound(self);
}
impl Sink for Holder {
    spec fn bound(*self) -> MemoryEffect { modify(self) }
    fn mutate(*self) where outcomes Self.as(Sink).bound(self) {
        self.value.* = 9u32;
    }
}
"#;
    let p_ok_0399 = dir.join("ok_0399.fl");
    fs::write(&p_ok_0399, ok_0399).unwrap();
    let rep = check_path_fcu(&p_ok_0399, &sysroot, &fresh_cache, 1).expect("0399 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0399 associated spec fn override modify must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    let bad_0399 = r#"struct Holder { value: u32 }
trait Sink {
    spec fn bound(*self) -> MemoryEffect { read(self) }
    fn mutate(*self) where outcomes Self.as(Sink).bound(self);
}
impl Sink for Holder {
    spec fn bound(*self) -> MemoryEffect { read(self) }
    fn mutate(*self) where outcomes Self.as(Sink).bound(self) {
        self.value.* = 9u32;
    }
}
"#;
    let p_bad_0399 = dir.join("bad_0399.fl");
    fs::write(&p_bad_0399, bad_0399).unwrap();
    let rep = check_path_fcu(&p_bad_0399, &sysroot, &fresh_cache, 1).expect("0399 bad");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7301"),
        "Issue 0399 read-only associated spec fn must reject write with E7301, got:\n{diag}"
    );

    // 5. Issue 0406: returned `&h.buffer() *u32` after `append(wrap(v.ref))` must pass,
    //    while pre-call pointer `old` MUST still fail `E7302`.
    let ok_0406 = r#"use std.collections.Vec;
enum Handle { wrap(*Vec<u32>) }
impl Handle {
    spec fn owner(self) -> MemoryView { self match { .wrap(v) => v } }
    spec fn buffer(self) -> MemoryView { self match { .wrap(v) => v.buffer() } }
}
fn wrap(v: *Vec<u32>) -> &v &v.buffer() Handle { Handle.wrap(v) }
fn append(h: Handle) -> &h.buffer() *u32
where
    outcomes modify(h.owner()) and read(.heap) and write(.heap) and kill(h.buffer()) and kill(.heap) and system(),
{
    h match {
        .wrap(v) => {
            v.push(42u32);
            v.get_ref(0usize).unwrap()
        },
    }
}
pub fn main() -> i32 {
    var v = Vec<u32>.new();
    let p = append(wrap(v.ref));
    p.*.as(i32)
}
"#;
    let p_ok_0406 = dir.join("ok_0406.fl");
    fs::write(&p_ok_0406, ok_0406).unwrap();
    let rep = check_path_fcu(&p_ok_0406, &sysroot, &fresh_cache, 1).expect("0406 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0406 returned buffer after enum handle push must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    let bad_0406 = format!(
        "{}\n{}",
        ok_0406.split("pub fn main()").next().unwrap(),
        r#"pub fn main() -> i32 {
    var v = Vec<u32>.new();
    v.push(1u32);
    let old = v.get_ref(0usize).unwrap();
    let _ = append(wrap(v.ref));
    old.*.as(i32)
}
"#
    );
    let p_bad_0406 = dir.join("bad_0406.fl");
    fs::write(&p_bad_0406, bad_0406).unwrap();
    let rep = check_path_fcu(&p_bad_0406, &sysroot, &fresh_cache, 1).expect("0406 bad");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7302"),
        "Issue 0406 pre-call element pointer must still emit E7302, got:\n{diag}"
    );

    // 6. Issue 0407: identical `spec fn` precondition in trait & impl must pass; impl-only must fail E2202.
    let ok_0407 = r#"spec fn permitted(f: bool) -> bool { f }
trait Apply {
    fn apply(self, f: bool) -> bool where requires permitted(f);
}
struct Holder {}
impl Apply for Holder {
    fn apply(self, f: bool) -> bool where requires permitted(f) { f }
}
"#;
    let p_ok_0407 = dir.join("ok_0407.fl");
    fs::write(&p_ok_0407, ok_0407).unwrap();
    let rep = check_path_fcu(&p_ok_0407, &sysroot, &fresh_cache, 1).expect("0407 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0407 identical spec fn precondition must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    let bad_0407 = r#"spec fn permitted(f: bool) -> bool { f }
trait Apply {
    fn apply(self, f: bool) -> bool;
}
struct Holder {}
impl Apply for Holder {
    fn apply(self, f: bool) -> bool where requires permitted(f) { f }
}
"#;
    let p_bad_0407 = dir.join("bad_0407.fl");
    fs::write(&p_bad_0407, bad_0407).unwrap();
    let rep = check_path_fcu(&p_bad_0407, &sysroot, &fresh_cache, 1).expect("0407 bad");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E2202"),
        "Issue 0407 strengthened impl precondition must still emit E2202, got:\n{diag}"
    );

    // 7. Issue 0408: `pub fn wrap` transferring one-shot closure must pass once,
    //    reject double call (`make() + make()`), and reject `pub fn twice` without `requires repeatable(f)`.
    let ok_0408 = r#"struct Ticket { number: i32 }
fn consume(t: Ticket) -> i32 { t.number }
struct Task where c: Type.vars.Closure { make: %c fn() -> i32 }
pub fn wrap(f: %c fn() -> i32) -> Task<c> where c: Type.vars.Closure { Task<c> { make: f } }
pub fn main() -> i32 {
    let t = Ticket { number: 42i32 }
    let task = wrap(|| consume(t));
    let make = task.make;
    make()
}
"#;
    let p_ok_0408 = dir.join("ok_0408.fl");
    fs::write(&p_ok_0408, ok_0408).unwrap();
    let rep = check_path_fcu(&p_ok_0408, &sysroot, &fresh_cache, 1).expect("0408 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0408 pub closure transfer called once must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    let bad_0408_double = r#"struct Ticket { number: i32 }
fn consume(t: Ticket) -> i32 { t.number }
struct Task where c: Type.vars.Closure { make: %c fn() -> i32 }
pub fn wrap(f: %c fn() -> i32) -> Task<c> where c: Type.vars.Closure { Task<c> { make: f } }
pub fn main() -> i32 {
    let t = Ticket { number: 42i32 }
    let task = wrap(|| consume(t));
    let make = task.make;
    make() + make()
}
"#;
    let p_bad_0408_double = dir.join("bad_0408_double.fl");
    fs::write(&p_bad_0408_double, bad_0408_double).unwrap();
    let rep = check_path_fcu(&p_bad_0408_double, &sysroot, &fresh_cache, 1).expect("0408 double");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && (diag.contains("E7401") || diag.contains("E7402")),
        "Issue 0408 calling transferred one-shot closure twice must emit E7401/E7402, got:\n{diag}"
    );

    let bad_0408_pub_multi = r#"pub fn twice(f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    f() + f()
}
"#;
    let p_bad_0408_pub_multi = dir.join("bad_0408_pub_multi.fl");
    fs::write(&p_bad_0408_pub_multi, bad_0408_pub_multi).unwrap();
    let rep =
        check_path_fcu(&p_bad_0408_pub_multi, &sysroot, &fresh_cache, 1).expect("0408 pub multi");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7401"),
        "Issue 0408 pub fn calling closure twice without requires repeatable must emit E7401, got:\n{diag}"
    );
}

#[test]
fn issue_0395_0396_0397_0398_0405_trait_self_assoc_derive_and_type_pred() {
    let dir = TempDir::new("luna_issue_0395_0405");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Issue 0395: `Tuple<Self, Self>` in trait method return type substitutes `Self -> T`.
    let src_0395 = r#"use builtin.Tuple;
trait Split {
    fn split(self) -> Tuple<Self, Self>;
}
fn pair(x: T) -> Tuple<T, T> where T :- Split {
    x.as(Split).split()
}
"#;
    let p_0395 = dir.join("ok_0395.fl");
    fs::write(&p_0395, src_0395).unwrap();
    let rep = check_path_fcu(&p_0395, &sysroot, &fresh_cache, 1).expect("0395");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0395 Tuple<Self, Self> must substitute Self, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 2. Issue 0396: default trait method `Wrapper<Self> { item: self }` specializes `Self -> Item`.
    let src_0396 = r#"struct Wrapper where T { item: T }
trait Wrap {
    fn wrap(self) -> Wrapper<Self> {
        Wrapper<Self> { item: self }
    }
}
struct Item { id: i32 }
impl Wrap for Item {}
pub fn main() -> i32 {
    let item = Item { id: 42i32 }
    let wrapper = item.as(Wrap).wrap();
    wrapper.item.id
}
"#;
    let p_0396 = dir.join("ok_0396.fl");
    fs::write(&p_0396, src_0396).unwrap();
    let rep = check_path_fcu(&p_0396, &sysroot, &fresh_cache, 1).expect("0396");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0396 default trait method Self constructor must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 3. Issue 0397: named pure comptime fn assigned to `assoc Out = Width;` reduces cleanly.
    let src_0397 = r#"pure comptime fn Width(w: Integer) -> Type {
    if w <= 8 { u8 } else { u16 }
}
trait Sized {
    assoc Out: pure comptime fn(w: Integer) -> Type = Width;
    fn make() -> Out(W) where W: Integer;
}
impl Sized for u32 {
    assoc Out: pure comptime fn(w: Integer) -> Type = Width;
    fn make() -> Out(W) where W: Integer {
        inline when {
            W <= 8 => 1u8,
            else => 2u16,
        }
    }
}
fn small() -> u8 {
    u32.as(Sized).make<6>()
}
"#;
    let p_0397 = dir.join("ok_0397.fl");
    fs::write(&p_0397, src_0397).unwrap();
    let rep = check_path_fcu(&p_0397, &sysroot, &fresh_cache, 1).expect("0397");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0397 named assoc comptime fn must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 4. Issue 0398: `derive fn` with `const width = Width(Self)` using `Type.size_of(T)` in bit slice.
    let src_0398 = r#"pub pure comptime fn Width(T: Type) -> Integer {
    if Type.size_of(T) == 1usize { 8 } else { 32 }
}
trait Narrow {
    fn narrow(n: u32) -> Self;
}
^attrs.derivation.default
pub derive fn narrow_by_width for Narrow {
    fn narrow(n: u32) -> Self {
        const width: Integer = Width(Self);
        n'bitvec[0..width].as(Self)
    }
}
derive Narrow for u8;
pub fn check_call() -> u8 {
    u8.as(Narrow).narrow(511u32)
}
"#;
    let p_0398 = dir.join("ok_0398.fl");
    fs::write(&p_0398, src_0398).unwrap();
    let rep = check_path_fcu(&p_0398, &sysroot, &fresh_cache, 1).expect("0398");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0398 derived bitvec slice width must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 5. Issue 0405: `requires Type.predicates.is_function(F)` rejects struct `Item` (cold & warm)
    //    and accepts a real function value!
    let bad_0405 = r#"trait Callable {}
impl Callable for F where F, requires Type.predicates.is_function(F) {}
struct Item { value: i32 }
fn accept(x: T) where T :- Callable {}
pub fn main() -> i32 {
    accept(Item { value: 7i32 });
    0i32
}
"#;
    let p_bad_0405 = dir.join("bad_0405.fl");
    fs::write(&p_bad_0405, bad_0405).unwrap();
    let rep = check_path_fcu(&p_bad_0405, &sysroot, &fresh_cache, 1).expect("0405 bad");
    assert!(
        rep.error_count > 0,
        "Issue 0405 must reject Item for Callable impl requiring is_function(F), got 0 errors"
    );

    let ok_0405 = r#"trait Callable {}
impl Callable for F where F, requires Type.predicates.is_function(F) {}
fn accept(x: T) where T :- Callable {}
fn sample(v: i32) -> i32 { v }
pub fn main() -> i32 {
    accept(sample);
    0i32
}
"#;
    let p_ok_0405 = dir.join("ok_0405.fl");
    fs::write(&p_ok_0405, ok_0405).unwrap();
    let rep = check_path_fcu(&p_ok_0405, &sysroot, &fresh_cache, 1).expect("0405 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0405 must accept real function for Callable impl requiring is_function(F), got:\n{}",
        rep.diagnostics.join("\n")
    );
}

#[test]
fn issue_0400_0403_0404_conversion_code_variadic_and_slice_collector() {
    let dir = TempDir::new("luna_issue_0400_0404");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Issue 0400: `Into<Value>` & `TryInto<Value>` / `TryInto<i32>` check & codegen cleanly.
    let src_0400 = r#"use builtin.{Into, TryInto}

struct Value { n: i32 }

pub fn check_into() -> i32 {
    let x = Value { n: 42i32 }
    x.as(Into<Value>).into().n
}

pub fn check_try_into() -> i32 {
    let x = Value { n: 42i32 }
    let y = x.as(TryInto<Value>).try_into()! {
        _ => return 1i32,
    }
    let z = 42i32.as(TryInto<i32>).try_into()! {
        _ => return 2i32,
    }
    if y.n == z { 42i32 } else { 3i32 }
}
"#;
    let p_0400 = dir.join("ok_0400.fl");
    fs::write(&p_0400, src_0400).unwrap();
    let rep = check_path_fcu(&p_0400, &sysroot, &fresh_cache, 1).expect("0400");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0400 Into/TryInto check must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 2. Issue 0403: code generator with empty variadic `meta.List< < |- i32 > >`.
    let src_0403 = r#"pure comptime fn pick(first: < |- i32 >, ...rest: meta.List< < |- i32 > >) -> < |- i32 > {
    rest.last() match {
        code? => code,
        null => first,
    }
}

pub fn main() -> i32 {
    const result = pick('(42i32));
    ~<result>
}
"#;
    let p_0403 = dir.join("ok_0403.fl");
    fs::write(&p_0403, src_0403).unwrap();
    let rep = check_path_fcu(&p_0403, &sysroot, &fresh_cache, 1).expect("0403");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0403 code variadic collector must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 3. Issue 0404: runtime `Slice<i32>` variadic collector.
    let src_0404 = r#"use builtin.mem.Slice;

fn count(...xs: Slice<i32>) -> i32 {
    xs.len().as(i32)
}

pub fn main() -> i32 {
    count(17i32, 25i32)
}
"#;
    let p_0404 = dir.join("ok_0404.fl");
    fs::write(&p_0404, src_0404).unwrap();
    let rep = check_path_fcu(&p_0404, &sysroot, &fresh_cache, 1).expect("0404");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0404 runtime Slice variadic collector must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );
}

#[test]
fn issue_0401_0409_0410_comptime_enum_type_name_and_refinement() {
    let dir = TempDir::new("luna_issue_0401_0410");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Issue 0401: comptime match on exhaustive discrete-tag bit-pattern enum from u8 & BitVec<8>.
    let src_0401 = r#"^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
pub enum Color {
    green: 0b0 (x: BitVec<7>),
    red: 0b1 (x: BitVec<7>),
}

pure comptime fn word_u8() -> u8 {
    let c = 170u8.as(Color);
    c match {
        .green { x } => 1u8,
        .red { x } => x.as(u8),
    }
}

pure comptime fn word_bv() -> u8 {
    let c = (170u8'bitvec).as(Color);
    c match {
        .green { x } => 1u8,
        .red { x } => x.as(u8),
    }
}

pub fn main() -> i32 {
    const a: u8 = word_u8();
    const b: u8 = word_bv();
    inline if a == 42u8 and b == 42u8 { 42i32 } else { 1i32 }
}
"#;
    let p_0401 = dir.join("ok_0401.fl");
    fs::write(&p_0401, src_0401).unwrap();
    let rep = check_path_fcu(&p_0401, &sysroot, &fresh_cache, 1).expect("0401");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0401 comptime discrete-tag pattern enum match must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 2. Issue 0409: `meta.type_short_name(Sample)` returns `"Sample"` at comptime.
    let src_0409 = r#"struct Sample {}

pure comptime fn short_of(T: Type) -> str {
    meta.type_short_name(T)
}

pub fn main() -> i32 {
    const s1: str = meta.type_short_name(Sample);
    const s2: str = short_of(Sample);
    inline if s1 == "Sample" and s2 == "Sample" { 0i32 } else { 1i32 }
}
"#;
    let p_0409 = dir.join("ok_0409.fl");
    fs::write(&p_0409, src_0409).unwrap();
    let rep = check_path_fcu(&p_0409, &sysroot, &fresh_cache, 1).expect("0409");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0409 meta.type_short_name(Sample) must equal Sample, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 3. Issue 0410: `refines { itself != 0u32 } u32` parses, elaborates, and enforces precondition
    //    on `verified fn` callers, while unbound `itself` outside refinement is rejected.
    let ok_0410 = r#"pub fn identity(value: refines { itself != 0u32 } u32) -> u32 {
    value
}

verified fn caller_ok(x: u32) -> u32 {
    if x != 0u32 {
        identity(x)
    } else {
        1u32
    }
}
"#;
    let p_ok_0410 = dir.join("ok_0410.fl");
    fs::write(&p_ok_0410, ok_0410).unwrap();
    let rep = check_path_fcu(&p_ok_0410, &sysroot, &fresh_cache, 1).expect("0410 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0410 value refinement must check cleanly, got:\n{}",
        rep.diagnostics.join("\n")
    );

    let bad_0410_unbound = r#"pub fn bad() -> u32 {
    itself
}
"#;
    let p_bad_0410_unbound = dir.join("bad_0410_unbound.fl");
    fs::write(&p_bad_0410_unbound, bad_0410_unbound).unwrap();
    let rep = check_path_fcu(&p_bad_0410_unbound, &sysroot, &fresh_cache, 1).expect("0410 unbound");
    assert!(
        rep.error_count > 0,
        "Issue 0410 unbound `itself` outside refinement must fail, got 0 errors"
    );

    let bad_0410_verified = r#"pub fn identity(value: refines { itself != 0u32 } u32) -> u32 {
    value
}

verified fn caller_bad() -> u32 {
    identity(0u32)
}
"#;
    let p_bad_0410_verified = dir.join("bad_0410_verified.fl");
    fs::write(&p_bad_0410_verified, bad_0410_verified).unwrap();
    let rep =
        check_path_fcu(&p_bad_0410_verified, &sysroot, &fresh_cache, 1).expect("0410 verified");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7504"),
        "Issue 0410 verified caller passing 0u32 must emit E7504, got:\n{diag}"
    );
}

#[test]
fn issue_0411_returning_loop_callback_cfg_reachability() {
    let dir = TempDir::new("luna_issue_0411");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Positive (exact repro): calling `f()` only inside `return f();` within a `while` loop
    //    can never reach the loop header again, so one-shot consuming closures are valid.
    let ok_return_in_loop = r#"struct Ticket {
    value: i32,
}

fn consume(t: Ticket) -> i32 {
    t.value
}

fn retry(limit: u32, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    var left = limit;
    while left > 0u32 {
        left -= 1u32;
        if left > 0u32 {
            continue;
        }
        return f();
    }
    0i32
}

pub fn run(limit: u32, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    retry(limit, f)
}

pub fn main() -> i32 {
    let t = Ticket { value: 42i32 }
    run(2u32, || consume(t))
}
"#;
    let p_ok = dir.join("ok_0411_return.fl");
    fs::write(&p_ok, ok_return_in_loop).unwrap();
    let rep = check_path_fcu(&p_ok, &sysroot, &fresh_cache, 1).expect("0411 ok return");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0411 returning call inside while loop must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 2. Positive: calling `f()` right before `break` also cannot reach the loop header again.
    let ok_break_in_loop = r#"struct Ticket {
    value: i32,
}

fn consume(t: Ticket) -> i32 {
    t.value
}

pub fn run_break(limit: u32, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    var left = limit;
    var out = 0i32;
    while left > 0u32 {
        left -= 1u32;
        if left > 0u32 {
            continue;
        }
        out = f();
        break;
    }
    out
}

pub fn main() -> i32 {
    let t = Ticket { value: 42i32 }
    run_break(2u32, || consume(t))
}
"#;
    let p_break = dir.join("ok_0411_break.fl");
    fs::write(&p_break, ok_break_in_loop).unwrap();
    let rep = check_path_fcu(&p_break, &sysroot, &fresh_cache, 1).expect("0411 ok break");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0411 break immediately after call inside loop must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 3. Negative: real looping call (fallthrough reaches loop header) MUST still emit E7401.
    let bad_fallthrough = r#"struct Ticket {
    value: i32,
}

fn consume(t: Ticket) -> i32 {
    t.value
}

pub fn run_loop(limit: u32, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    var left = limit;
    var acc = 0i32;
    while left > 0u32 {
        left -= 1u32;
        acc += f();
    }
    acc
}

pub fn main() -> i32 {
    let t = Ticket { value: 42i32 }
    run_loop(2u32, || consume(t))
}
"#;
    let p_bad_fall = dir.join("bad_0411_fallthrough.fl");
    fs::write(&p_bad_fall, bad_fallthrough).unwrap();
    let rep = check_path_fcu(&p_bad_fall, &sysroot, &fresh_cache, 1).expect("0411 bad fallthrough");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && (diag.contains("E7401") || diag.contains("E7402")),
        "Issue 0411 fallthrough looping call must emit E7401/E7402, got:\n{diag}"
    );

    // 4. Negative: explicit `continue` after calling `f()` reaches loop header -> E7401/E7402.
    let bad_continue = r#"pub fn run_cont(limit: u32, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    var left = limit;
    var acc = 0i32;
    while left > 0u32 {
        left -= 1u32;
        acc += f();
        if left > 0u32 {
            continue;
        }
        return acc;
    }
    acc
}
"#;
    let p_bad_cont = dir.join("bad_0411_continue.fl");
    fs::write(&p_bad_cont, bad_continue).unwrap();
    let rep = check_path_fcu(&p_bad_cont, &sysroot, &fresh_cache, 1).expect("0411 bad continue");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && (diag.contains("E7401") || diag.contains("E7402")),
        "Issue 0411 continue after call must emit E7401/E7402, got:\n{diag}"
    );

    // 5. Negative: nested loop where `break` only exits the inner loop -> outer loop can repeat!
    let bad_nested = r#"pub fn run_nested(limit: u32, f: %c fn() -> i32) -> i32 where c: Type.vars.Closure {
    var outer = limit;
    var acc = 0i32;
    while outer > 0u32 {
        outer -= 1u32;
        while true {
            acc += f();
            break;
        }
    }
    acc
}
"#;
    let p_bad_nested = dir.join("bad_0411_nested.fl");
    fs::write(&p_bad_nested, bad_nested).unwrap();
    let rep = check_path_fcu(&p_bad_nested, &sysroot, &fresh_cache, 1).expect("0411 bad nested");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && (diag.contains("E7401") || diag.contains("E7402")),
        "Issue 0411 inner break inside outer loop must emit E7401/E7402, got:\n{diag}"
    );
}

#[test]
fn closure_buffer_arguments_are_not_fresh_stack_slots() {
    let dir = fresh_temp_dir("closure-buffer-separation");
    let source = r#"use std.prelude.*;
struct Counter { value: u64 }
struct Entry { addr: usize, version: u64 }
struct Log { entries: Vec<Entry> }
fn snapshot(counter: *Counter, log: *Log)
where requires separated(counter, log.entries.buffer())
{}
fn apply(log: *Log, f: %c fn(*Log))
where c: Type.vars.Closure, requires nonescaping_args(f)
{
    f(log);
}
fn run(log: *Log, counter: *Counter) {
    apply(log, |transaction: *Log| {
        snapshot(counter, transaction);
    });
}
"#;
    let (errors, diagnostics) = check_case(&dir, "independent", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let nested = source.replace(
        "snapshot(counter, transaction);",
        "apply(transaction, |other: *Log| { snapshot(counter, other); });",
    );
    let (errors, diagnostics) = check_case(&dir, "independent_nested", &nested);
    assert_eq!(errors, 0, "{diagnostics}");
    let helper = nested
        .replace("requires separated(counter, log.entries.buffer())", "requires log.accepts(counter)")
        .replace(
            "fn snapshot",
            "impl Log { spec fn accepts(*self, value: MemoryView) -> bool = separated(value, self.entries.buffer()); }\nfn snapshot",
        );
    let (errors, diagnostics) = check_case(&dir, "independent_spec", &helper);
    assert_eq!(errors, 0, "{diagnostics}");
    let equal = source.replace("Vec<Entry>", "Vec<Counter>");
    let example = format!(
        r#"{equal}
fn example() {{
    var entries = Vec<Counter>.new();
    entries.push(Counter {{ value: 42u64 }});
    var log = Log {{ entries: entries }}
    let counter = log.ref.entries[0usize];
    run(log.ref, counter);
}}
"#
    );
    let captured_local = equal.replace(
        "fn run(log: *Log, counter: *Counter) {",
        "fn run(log: *Log) { let counter = log.entries[0usize];",
    );
    for (label, invalid) in [
        ("same", equal),
        ("helper", helper.replace("Vec<Entry>", "Vec<Counter>")),
        ("captured_borrow", captured_local),
        ("nested", nested.replace("Vec<Entry>", "Vec<Counter>")),
        (
            "embedded",
            source.replace("version: u64", "counter: Counter"),
        ),
        ("observed", example),
    ] {
        let (errors, diagnostics) = check_case(&dir, label, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{label}: {diagnostics}"
        );
    }
}

#[test]
fn callback_escape_checks_only_connected_sources() {
    let dir = fresh_temp_dir("connected-callback-sources");
    let shared = r#"fn use_worker(f: %c fn(*u32) -> u32) -> u32
where
    c: Type.vars.Closure,
    requires nonescaping_args(f),
{
    var worker = 11u32;
    f(worker.ref)
}
fn select(worker: *u32, dst: **u32, source: *u32) -> u32
where
    outcomes read(worker) and write(dst) and connect(source, dst),
{
    dst.* = source;
    worker.*
}
fn call(dst: **u32, keep: *u32) -> u32 {
    use_worker(|worker| BODY)
}
"#;
    let good = shared.replace("BODY", "select(worker, dst, keep)");
    let (errors, diagnostics) = check_case(&dir, "read_only_worker", &good);
    assert_eq!(errors, 0, "{diagnostics}");

    for (name, body) in [
        ("forwarded", "select(keep, dst, worker)"),
        ("both", "select(worker, dst, worker)"),
        (
            "via_local",
            "do { let alias = worker; select(keep, dst, alias) }",
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &shared.replace("BODY", body));
        assert!(
            errors > 0 && diagnostics.contains("E7306") && diagnostics.contains("nonescaping_args"),
            "{name}: {diagnostics}"
        );
    }
}

#[test]
fn issue_0412_refined_callback_field_guarantees() {
    let dir = TempDir::new("luna_issue_0412");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Negative (exact repro): constructing `Task` with `make: refines { repeatable(itself) }`
    //    without `requires repeatable(f)` MUST reject with E7401.
    let bad_repro = r#"struct Ticket {
    value: i32,
}

pub struct Task where c: Type.vars.Closure {
    make: refines { repeatable(itself) } (%c fn() -> i32),
}

fn consume(t: Ticket) -> i32 {
    t.value
}

pub fn wrap(f: %c fn() -> i32) -> Task<c> where c: Type.vars.Closure {
    Task<c> { make: f }
}

pub fn main() -> i32 {
    let t = Ticket { value: 42i32 }
    let task = wrap(|| consume(t));
    task.make()
}
"#;
    let p_bad = dir.join("bad_0412_repro.fl");
    fs::write(&p_bad, bad_repro).unwrap();
    let rep = check_path_fcu(&p_bad, &sysroot, &fresh_cache, 1).expect("0412 bad repro");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7401"),
        "Issue 0412 unverified repeatable field construction must emit E7401, got:\n{diag}"
    );

    // 2. Negative control: adding `requires repeatable(f)` rejects `wrap(|| consume(t))` at call site.
    let bad_caller = r#"struct Ticket {
    value: i32,
}

pub struct Task where c: Type.vars.Closure {
    make: refines { repeatable(itself) } (%c fn() -> i32),
}

fn consume(t: Ticket) -> i32 {
    t.value
}

pub fn wrap(f: %c fn() -> i32) -> Task<c>
where
    c: Type.vars.Closure,
    requires repeatable(f),
{
    Task<c> { make: f }
}

pub fn main() -> i32 {
    let t = Ticket { value: 42i32 }
    let task = wrap(|| consume(t));
    task.make()
}
"#;
    let p_bad_caller = dir.join("bad_0412_caller.fl");
    fs::write(&p_bad_caller, bad_caller).unwrap();
    let rep = check_path_fcu(&p_bad_caller, &sysroot, &fresh_cache, 1).expect("0412 bad caller");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7401"),
        "Issue 0412 calling wrap with one-shot closure must emit E7401, got:\n{diag}"
    );

    // 3. Positive control: `requires repeatable(f)` + repeatable closure `|| 42i32` passes,
    //    and calling `task.make()` twice through storage is accepted.
    let ok_repeatable = r#"pub struct Task where c: Type.vars.Closure {
    make: refines { repeatable(itself) } (%c fn() -> i32),
}

pub fn wrap(f: %c fn() -> i32) -> Task<c>
where
    c: Type.vars.Closure,
    requires repeatable(f),
{
    Task<c> { make: f }
}

pub fn run_twice(task: Task<c>) -> i32 where c: Type.vars.Closure {
    let a = task.make();
    let b = task.make();
    a + b
}

pub fn main() -> i32 {
    let task = wrap(|| 21i32);
    run_twice(task)
}
"#;
    let p_ok = dir.join("ok_0412_repeatable.fl");
    fs::write(&p_ok, ok_repeatable).unwrap();
    let rep = check_path_fcu(&p_ok, &sysroot, &fresh_cache, 1).expect("0412 ok");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0412 verified repeatable callback field must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 4. Negative: `nonescaping_args(itself)` on refined field must be proven on construction.
    let bad_nonescaping = r#"pub struct Runner where c: Type.vars.Closure {
    step: refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(*u32) -> u32),
}

pub fn make_runner(f: %c fn(*u32) -> u32) -> Runner<c>
where
    c: Type.vars.Closure,
    requires repeatable(f),
{
    Runner<c> { step: f }
}
"#;
    let p_bad_ne = dir.join("bad_0412_nonescaping.fl");
    fs::write(&p_bad_ne, bad_nonescaping).unwrap();
    let rep = check_path_fcu(&p_bad_ne, &sysroot, &fresh_cache, 1).expect("0412 bad nonescaping");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7306"),
        "Issue 0412 missing nonescaping_args proof on refined field must emit E7306, got:\n{diag}"
    );

    // 5. Positive: combined `repeatable(itself) and nonescaping_args(itself)` verified and used
    //    with a short-lived local stack address inside a loop.
    let ok_nonescaping = r#"pub struct Runner where c: Type.vars.Closure {
    step: refines { repeatable(itself) and nonescaping_args(itself) } (%c fn(*u32) -> u32),
}

pub fn make_runner(f: %c fn(*u32) -> u32) -> Runner<c>
where
    c: Type.vars.Closure,
    requires repeatable(f),
    requires nonescaping_args(f),
{
    Runner<c> { step: f }
}

pub fn apply_local(r: Runner<c>) -> u32 where c: Type.vars.Closure {
    var total = 0u32;
    var i = 0u32;
    while i < 2u32 {
        let local = i + 20u32;
        total += r.step(local.ref);
        i += 1u32;
    }
    total
}

pub fn main() -> u32 {
    let r = make_runner(|p: *u32| p.*);
    apply_local(r)
}
"#;
    let p_ok_ne = dir.join("ok_0412_nonescaping.fl");
    fs::write(&p_ok_ne, ok_nonescaping).unwrap();
    let rep = check_path_fcu(&p_ok_ne, &sysroot, &fresh_cache, 1).expect("0412 ok nonescaping");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0412 combined repeatable + nonescaping_args field must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );
}

#[test]
fn issue_0413_carried_view_separation_contracts() {
    let dir = TempDir::new("luna_issue_0413");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Positive (exact repro): scalar `1u32` has provably empty carried external dependencies.
    let ok_scalar = r#"pub fn pair(x: u32, p: *u32) -> u32
where
    requires separated(carried_view(x), p),
{
    x + p.*
}

pub fn main() -> u32 {
    let y = 2u32;
    pair(1u32, y.ref)
}
"#;
    let p_ok = dir.join("ok_0413_scalar.fl");
    fs::write(&p_ok, ok_scalar).unwrap();
    let rep = check_path_fcu(&p_ok, &sysroot, &fresh_cache, 1).expect("0413 ok scalar");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0413 scalar carried_view separation must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 2. Negative control: aliasing `*u32` actuals `pair(y.ref, y.ref)` MUST emit E7307.
    let bad_alias = r#"pub fn pair(x: *u32, p: *u32) -> u32
where
    requires separated(carried_view(x), p),
{
    x.* + p.*
}

pub fn main() -> u32 {
    let y = 2u32;
    pair(y.ref, y.ref)
}
"#;
    let p_bad_alias = dir.join("bad_0413_alias.fl");
    fs::write(&p_bad_alias, bad_alias).unwrap();
    let rep = check_path_fcu(&p_bad_alias, &sysroot, &fresh_cache, 1).expect("0413 bad alias");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7307"),
        "Issue 0413 aliasing carried_view(y.ref) vs y.ref must emit E7307, got:\n{diag}"
    );

    // 3. Positive control: disjoint pointer actuals `pair(a.ref, b.ref)` pass.
    let ok_disjoint = r#"pub fn pair(x: *u32, p: *u32) -> u32
where
    requires separated(carried_view(x), p),
{
    x.* + p.*
}

pub fn main() -> u32 {
    let a = 1u32;
    let b = 2u32;
    pair(a.ref, b.ref)
}
"#;
    let p_ok_disj = dir.join("ok_0413_disjoint.fl");
    fs::write(&p_ok_disj, ok_disjoint).unwrap();
    let rep = check_path_fcu(&p_ok_disj, &sysroot, &fresh_cache, 1).expect("0413 ok disjoint");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0413 disjoint carried_view(a.ref) vs b.ref must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 4. Negative soundness control: unproven abstract generic `x: T` must NOT be assumed empty.
    let bad_abstract = r#"pub fn pair(x: T, p: *u32) -> u32
where
    T,
    requires separated(carried_view(x), p),
{
    p.*
}

pub fn caller(x: T, p: *u32) -> u32 where T {
    pair(x, p)
}
"#;
    let p_bad_abs = dir.join("bad_0413_abstract.fl");
    fs::write(&p_bad_abs, bad_abstract).unwrap();
    let rep = check_path_fcu(&p_bad_abs, &sysroot, &fresh_cache, 1).expect("0413 bad abstract");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7307"),
        "Issue 0413 unproven generic T carried_view must emit E7307, got:\n{diag}"
    );

    // 5. Negative soundness control: opaque callback parameter `f: %c fn()` must NOT be assumed empty.
    let bad_callback = r#"pub fn pair(f: %c fn() -> u32, p: *u32) -> u32
where
    c: Type.vars.Closure,
    requires separated(carried_view(f), p),
{
    p.*
}

pub fn caller(f: %c fn() -> u32, p: *u32) -> u32 where c: Type.vars.Closure {
    pair(f, p)
}
"#;
    let p_bad_cb = dir.join("bad_0413_callback.fl");
    fs::write(&p_bad_cb, bad_callback).unwrap();
    let rep = check_path_fcu(&p_bad_cb, &sysroot, &fresh_cache, 1).expect("0413 bad callback");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7307"),
        "Issue 0413 opaque callback carried_view must emit E7307, got:\n{diag}"
    );
}

#[test]
fn issue_0414_abstract_view_override_across_trait_bounds() {
    let dir = TempDir::new("luna_issue_0414");
    let sysroot = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let fresh_cache = dir.join("cache");

    // 1. Negative (exact repro): `Wrapper.get` declares `T.as(Access).view(self.left)` (via local
    //    binding `let selected = ...`) but returns `T.as(Access).alt(self.left)` (`other`).
    let bad_repro = r#"pub trait Access {
    spec fn view(*self) -> MemoryView {
        empty_view()
    }

    spec fn other(*self) -> MemoryView {
        empty_view()
    }

    fn get(*self) -> &Self.as(Access).view(self) ?*u32;

    fn alt(*self) -> &Self.as(Access).other(self) ?*u32;
}

pub struct Wrapper where T :- Access {
    left: T,
    right: T,
}

impl Access for Wrapper<T> where T :- Access {
    spec fn view(*self) -> MemoryView {
        let selected = T.as(Access).view(self.left);
        selected
    }

    spec fn other(*self) -> MemoryView {
        T.as(Access).other(self.right)
    }

    fn get(*self) -> ?*u32 {
        T.as(Access).alt(self.left)
    }

    fn alt(*self) -> ?*u32 {
        T.as(Access).alt(self.right)
    }
}
"#;
    let p_bad = dir.join("bad_0414_repro.fl");
    fs::write(&p_bad, bad_repro).unwrap();
    let rep = check_path_fcu(&p_bad, &sysroot, &fresh_cache, 1).expect("0414 bad repro");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7304"),
        "Issue 0414 returning alternate abstract view must emit E7304, got:\n{diag}"
    );

    // 2. Positive control: returning `T.as(Access).get(self.left)` matches `view(self.left)`.
    let ok_repro = bad_repro.replace("T.as(Access).alt(self.left)", "T.as(Access).get(self.left)");
    let p_ok = dir.join("ok_0414_control.fl");
    fs::write(&p_ok, &ok_repro).unwrap();
    let rep = check_path_fcu(&p_ok, &sysroot, &fresh_cache, 1).expect("0414 ok control");
    assert_eq!(
        rep.error_count,
        0,
        "Issue 0414 matching abstract trait view must pass, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // 3. Negative control: sibling receiver field `self.right` instead of `self.left` MUST reject.
    let bad_sibling = bad_repro.replace(
        "T.as(Access).alt(self.left)",
        "T.as(Access).get(self.right)",
    );
    let p_sib = dir.join("bad_0414_sibling.fl");
    fs::write(&p_sib, &bad_sibling).unwrap();
    let rep = check_path_fcu(&p_sib, &sysroot, &fresh_cache, 1).expect("0414 bad sibling");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7304"),
        "Issue 0414 sibling receiver field must emit E7304, got:\n{diag}"
    );

    // 4. Negative control: overwritten local binding in `spec fn view` (`self.left` overwritten by
    //    `self.right`) MUST NOT authorize returning `self.left`.
    let bad_overwrite = r#"pub trait Access {
    spec fn view(*self) -> MemoryView {
        empty_view()
    }

    spec fn other(*self) -> MemoryView {
        empty_view()
    }

    fn get(*self) -> &Self.as(Access).view(self) ?*u32;

    fn alt(*self) -> &Self.as(Access).other(self) ?*u32;
}

pub struct Wrapper where T :- Access {
    left: T,
    right: T,
}

impl Access for Wrapper<T> where T :- Access {
    spec fn view(*self) -> MemoryView {
        var selected = T.as(Access).view(self.left);
        selected = T.as(Access).view(self.right);
        selected
    }

    spec fn other(*self) -> MemoryView {
        T.as(Access).other(self.right)
    }

    fn get(*self) -> ?*u32 {
        T.as(Access).get(self.left)
    }

    fn alt(*self) -> ?*u32 {
        T.as(Access).alt(self.right)
    }
}
"#;
    let p_ow = dir.join("bad_0414_overwrite.fl");
    fs::write(&p_ow, bad_overwrite).unwrap();
    let rep = check_path_fcu(&p_ow, &sysroot, &fresh_cache, 1).expect("0414 bad overwrite");
    let diag = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && diag.contains("E7304"),
        "Issue 0414 overwritten spec view binding must reject old receiver with E7304, got:\n{diag}"
    );
}

#[test]
fn deferred_tuple_keeps_input_origin_for_separation() {
    let dir = fresh_temp_dir("deferred-tuple-origin");
    let src = r#"use std.prelude.*;
fn separated_write(dst: *u8, comptime fmt: str, args: defer std.fmt.Parse(fmt))
where requires separated(dst, args'reach)
{
    dst.* = 1u8;
}
fn relay(comptime fmt: str, args: std.fmt.Parse(fmt)) -> u8 {
    var dst = 0u8;
    separated_write(dst.ref, fmt, args);
    dst
}
pub fn main() -> i32 {
    relay("{}", (1u32,)).as(i32)
}
"#;
    let (errors, diag) = check_case(&dir, "fresh_target", src);
    assert_eq!(
        errors, 0,
        "a fresh local cannot alias the incoming tuple:\n{diag}"
    );
}

#[test]
fn handler_frame_reachability_honors_checked_empty_result_contracts() {
    let dir = fresh_temp_dir("handler_frame_result");
    let owned = r#"use std.prelude.*;
pub effect report(n: u32);
pub enum BuildErr { Failed }
pub struct Unit {
    parked: ?builtin.Continuation = null,
    items: Vec<u32>,
}
pub fn build() -> #report &empty_view() !BuildErr Unit {
    var out = Unit { items: Vec<u32>.new() }
    out.items.push(7u32);
    report(1u32)#;
    out
}
fn consume() -> usize {
    let checked = build()# {
        report(_) => {},
    }
    var unit = checked! { _ => std.panic.panic("no"), }
    unit.ref.items.len()
}
"#;
    let (errors, diagnostics) = check_case(&dir, "owned_result", owned);
    assert_eq!(errors, 0, "{diagnostics}");

    let unknown = owned.replace("&empty_view() ", "");
    let (errors, diagnostics) = check_case(&dir, "opaque_result", &unknown);
    assert!(errors > 0 && diagnostics.contains("E7302"), "{diagnostics}");

    let captured = r#"use std.prelude.*;
effect paused(catch k: builtin.Continuation) -> u32;
pub fn issue() -> &empty_view() ?builtin.Continuation {
    do {
        let _ = paused()#;
        null
    }# {
        paused(k) => k,
    }
}
"#;
    for (label, src) in [
        ("direct_capture", captured.to_owned()),
        ("private_capture", captured.replace("pub fn", "fn")),
        (
            "forward_capture",
            captured.replace("pub fn issue() -> &empty_view() ", "pub fn source() -> ")
                + "pub fn issue() -> &empty_view() ?builtin.Continuation { source() }",
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, label, &src);
        assert!(
            errors > 0 && diagnostics.contains("E7304"),
            "{label}: {diagnostics}"
        );
    }
}

#[test]
fn nested_callback_carried_pointer_is_checked_against_input_elements() {
    let dir = fresh_temp_dir("nested_callback_alias");
    let source = r#"use std.prelude.*;
struct Counter where T { address: usize, len: usize }
struct Entry { address: usize, version: u64 }
struct Log { entries: Vec<Entry> }
fn apply(log: *Log, f: %c fn(*Log))
where
    c: Type.vars.Closure,
    requires nonescaping_args(f),
{
    f(log);
}
fn inner(log: *Log, f: %c fn(*Log))
where
    c: Type.vars.Closure,
    requires nonescaping_args(f),
    requires separated(f'reach, log.entries.buffer()),
{
    f(log);
}
fn run(log: *Log, counter: *Counter<u64>) {
    apply(log, |outer: *Log| {
        inner(outer, |nested: *Log| { let _ = counter.len.*; });
    });
}
"#;
    let (errors, diagnostics) = check_case(&dir, "disjoint", source);
    assert_eq!(errors, 0, "{diagnostics}");
    let local = source.replace(
        "fn run(log: *Log, counter: *Counter<u64>) {",
        "fn run(log: *Log) { let owner = Counter<u64> { address: 0usize, len: 0usize } let counter = owner.ref;",
    );
    let (errors, diagnostics) = check_case(&dir, "local_capture", &local);
    assert_eq!(errors, 0, "{diagnostics}");
    let paired = local
        .replace("fn inner(log: *Log, f: %c fn(*Log))", "fn inner(log: *Log, f: %c fn(*Log), g: %d fn(*Log))")
        .replace("requires separated(f'reach", "d: Type.vars.Closure, requires nonescaping_args(g), requires separated(g'reach, log.entries.buffer()), requires separated(f'reach")
        .replace("counter.len.*; });", "counter.len.*; }, |other: *Log| { let _ = counter.address.*; });");
    let (errors, diagnostics) = check_case(&dir, "two_callbacks", &paired);
    assert_eq!(errors, 0, "{diagnostics}");
    for (label, ty) in [("equal", "Counter<u64>"), ("inside", "EntryWithCounter")] {
        let invalid = source
            .replace(
                "struct Log",
                "struct EntryWithCounter { counter: Counter<u64>, version: u64 }\nstruct Log",
            )
            .replace("Vec<Entry>", &format!("Vec<{ty}>"));
        let (errors, diagnostics) = check_case(&dir, label, &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E7307"),
            "{label}: {diagnostics}"
        );
    }
}

#[test]
fn deferred_derive_calls_check_known_effects_and_replay_dispatch() {
    let dir = fresh_temp_dir("deferred-member");
    let input = r#"
trait Visit {
    fn touch(*self, dst: *u8)
    where outcomes read(self) and read(dst);
}

struct Cell {
    value: u8,
}

impl Cell {
    fn copy_to(*self, dst: *u8)
    where outcomes read(self) and write(dst),
    {
        dst.* = self.value.*;
    }
}

pub derive fn fields for Visit {
    fn touch(*self, dst: *u8)
    where outcomes read(self) and read(dst),
    {
        self.a.copy_to(dst);
    }
}

struct Record {
    a: Cell,
}
derive Visit.use(fields) for Record;
fn instantiate(row: *Record, dst: *u8) {
    row.touch(dst);
}
"#;
    let ok = input.replace("and read(dst)", "and write(dst)");
    let (errors, diagnostics) = check_case(&dir, "writer", &ok);
    assert_eq!(errors, 0, "{diagnostics}");

    let (errors, diagnostics) = check_case(&dir, "missing_write", input);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("write(dst)"),
        "{diagnostics}"
    );

    // No instantiation, but an independent store in the template is still invalid.
    let generated = input.split("fn instantiate").next().unwrap();
    let (errors, diagnostics) = check_case(&dir, "generated", generated);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("write(dst)"),
        "{diagnostics}"
    );

    let uncalled = input.split("struct Record").next().unwrap();
    let (errors, diagnostics) = check_case(&dir, "template", uncalled);
    assert_eq!(errors, 0, "{diagnostics}");
    let bad = uncalled.replace("self.a.copy_to(dst);", "self.a.copy_to(dst); dst.* = 0u8;");
    let (errors, diagnostics) = check_case(&dir, "store", &bad);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("write(dst)"),
        "{diagnostics}"
    );

    // Ordinary indirect calls in the very same template stay opaque.
    let callback = uncalled
        .replace(
            "touch(*self, dst: *u8)",
            "touch(*self, dst: *u8, run: fn(*u8) -> void)",
        )
        .replace("self.a.copy_to(dst);", "self.a.copy_to(dst); run(dst);");
    let (errors, diagnostics) = check_case(&dir, "callback", &callback);
    assert!(
        errors > 0 && diagnostics.contains("E7301") && diagnostics.contains("system()"),
        "{diagnostics}"
    );
}

#[test]
fn derived_byte_writer_forwards_a_bound_effect_through_field_reflection() {
    let dir = fresh_temp_dir("deferred-writer");
    let (errors, diagnostics) = check_case(
        &dir,
        "emit",
        r#"
use builtin.fmt.ByteWriter;
use std.collections.Vec;

trait Encode {
    fn emit(*self, writer: *W) -> !W.Err void
    where
        W :- ByteWriter,
        outcomes read(self) and modify(writer) and heap_effect() and W.as(ByteWriter).sink_effect(writer);
}

impl Encode for u8 {
    fn emit(*self, writer: *W) -> !W.Err void
    where
        W :- ByteWriter,
        outcomes read(self) and modify(writer) and heap_effect() and W.as(ByteWriter).sink_effect(writer),
    {
        writer.write_byte(self.*)
    }
}

pub pure comptime fn field_at(fields: meta.List<meta.FieldOf<S>>, idx: Integer) -> meta.FieldOf<S> where S: Type {
    fields[idx]
}

pub derive fn fields for Encode {
    fn emit(*self, writer: *W) -> !W.Err void
    where
        W :- ByteWriter,
        outcomes read(self) and modify(writer) and heap_effect() and W.as(ByteWriter).sink_effect(writer),
    {
        const all = Self.fields(.include_private = true);
        inline for i in 0..all.len() {
            const f = field_at(all, i);
            f.ptr(self).emit(writer)!;
        }
    }
}

struct Pair {
    a: u8,
    b: u8,
}

derive Encode.use(fields) for Pair;

fn invoke() {
    let p = Pair { a: 1u8, b: 2u8 };
    var sink = Vec<u8>.new();
    let _ = p.emit(sink.ref);
}
"#,
    );
    assert_eq!(errors, 0, "{diagnostics}");
}

#[test]
fn abstract_member_keeps_slot_and_projected_writer_requirements() {
    let dir = fresh_temp_dir("abstract-declared-regions");
    let source = r#"use builtin.fmt.ByteWriter;
use std.collections.Vec;

trait Emit {
    fn emit(*self, out: *W)
    where
        W :- ByteWriter,
        requires separated(self, out),
        requires separated(self, W.as(ByteWriter).spare_view(out));
}

fn forward(values: *Vec<T>, out: *W)
where
    T :- Emit,
    W :- ByteWriter,
    requires separated(values.buffer(), out),
    requires separated(values.buffer(), W.as(ByteWriter).spare_view(out)),
{
    let item? = values.get_ref(0usize) else { return; }
    item.emit(out);
}
"#;
    let (errors, diagnostics) = check_case(&dir, "both", source);
    assert_eq!(errors, 0, "{diagnostics}");
    for (name, missing) in [
        ("slot", "requires separated(values.buffer(), out),"),
        (
            "spare",
            "requires separated(values.buffer(), W.as(ByteWriter).spare_view(out)),",
        ),
    ] {
        let (errors, diagnostics) = check_case(&dir, name, &source.replace(missing, ""));
        assert!(errors > 0 && diagnostics.contains("E7307"), "{diagnostics}");
    }
}
