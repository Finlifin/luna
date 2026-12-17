"""Compare native object behavior with Rust Luna on the shared language subset."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]


def dependency(body, version="^1.0.0"):
    return {
        "package.fl": 'pub const PACKAGE = { name: "app", dependencies: { calc: { package: "arith", version: "' + version + '", path: "math" } } }',
        "src/main.fl": "use calc.answer; fn main() -> i32 = answer();",
        "math/package.fl": 'pub const PACKAGE = { name: "arith", version: "1.2.3" }',
        "math/src/lib.fl": body,
    }


def staged_clause(decl, application):
    return decl + f" fn read(x: {application}) -> i32 {{ x }} fn main() -> i32 {{ read(42) }}"


def affine(body):
    return (
        "enum Tag { a, b } "
        "fn f(t: Tag) -> i32 { t match { .a => 1, .b => 2 } } "
        "fn twice(x: Tag, c: bool) -> i32 { " + body + " } "
        "fn main() -> i32 = twice(.a, true);"
    )


def nested(expr):
    return (
        "struct Pair { a: Leaf, b: Leaf } struct Leaf { n: i32 } "
        "fn read(x: Leaf) -> i32 = x.n; "
        "fn sum(p: Pair) -> i32 = " + expr + "; "
        "fn main() -> i32 = sum(Pair { b: Leaf { n: 2 }, a: Leaf { n: 40 } });"
    )


def reader(method, call="42"):
    return (
        "trait Read { fn get(*self) -> i32; } struct Count { n: i32 } "
        "impl Read for Count { " + method + " } "
        "fn main() -> i32 { let a = Count { n: 42 } " + call + " }"
    )


def competing(call):
    return reader("fn get(*self) -> i32 = self.n.*;", call) + (
        " trait Alt { fn get(*self) -> i32; } impl Alt for Count { fn get(*self) -> i32 = 1; }"
    )


def derived(request, *, default=False, method="fn get(*self) -> i32 = self.n.*;", call="a.get()"):
    return (
        "trait Read { fn get(*self) -> i32; } struct Count { n: i32 } "
        + ("^attrs.derivation.default " if default else "")
        + "derive fn by_field for Read { " + method + " } "
        + request + " fn main() -> i32 { let a = Count { n: 42 } " + call + " }"
    )


def indexed(domain, formal, actual):
    return (
        f"struct Key where N: {domain} {{ n: i32 }} "
        f"fn read(x: Key<{formal}>) -> i32 = x.n; "
        f"fn main() -> i32 = read(Key<{actual}> {{ n: 42 }});"
    )


def named_pair(actual):
    return (
        "struct Pair where A, B { a: A, b: B } "
        "fn read(x: Pair<bool, i32>) -> i32 = x.b; "
        f"fn main() -> i32 = read(Pair<{actual}> {{ a: true, b: 42 }});"
    )


def optional_call(actual, fallback="2"):
    return (
        f"fn add(a: i32, .b: i32 = {fallback}, .neg: bool = false) -> i32 "
        "{ if neg { a - b } else { a + b } } "
        f"fn main() -> i32 = add({actual});"
    )


def bounded(body="x.get()", clause="T :- Read", *, implementation=True, extra=""):
    return (
        "trait Read { fn get(*self) -> i32; } struct Count { n: i32 } "
        + ("impl Read for Count { fn get(*self) -> i32 = self.n.*; } " if implementation else "")
        + extra + f" fn read(x: T) -> i32 where {clause} = {body}; "
        "fn main() -> i32 = read(Count { n: 42 });"
    )


OTHER = "trait Other { fn get(*self) -> i32; } impl Other for Count { fn get(*self) -> i32 = 0; }"


EVENTS = "enum Event { off, a.{ on, inner.{ data(i32), done }, }, ab.{ on }, } "

PLUS = "fn plus(n: i32) -> i32 = n + 2; "

CELL = "struct Cell where T { value: T } "
CELL_GET = CELL + "impl Cell<T> where T { fn get(self) -> T = self.value; } "

G_READ = "trait Read { fn get(self) -> i32; } " + CELL
G_LEAF = "struct Leaf { x: i32 } impl Read for Leaf { fn get(self) -> i32 = self.x; } "
G_RECUR = "impl Read for Cell<T> where T :- Read { fn get(self) -> i32 = self.value.get(); } "
G_BASE = "impl Read for Cell<T> where T { fn get(self) -> i32 = 3; } "
G_SPEC = "impl Read for Cell<i32> { fn get(self) -> i32 = self.value; } "
G_MAIN = "fn main() -> i32 { let c = Cell<i32> { value: 42 } c.get() }"

PAIR_HEAD = "trait Kind {} struct Pair where A, B { a: A, b: B } "
PICK = "trait Pick { fn pick(self, x: A) -> A where A; } "
PICK_CELL = PICK + CELL + "impl Pick for Cell<T> where T { fn pick(self, x: U) -> U where U = x; } "
PICK_MAIN = "fn main() -> i32 { let c = Cell<bool> { value: true } c.pick(42) }"

RAW = "unsafe fn raw(x: i32) -> i32 = x + 2; "
HAZARD = "trait Read { unsafe fn get(self) -> i32; } struct Count { x: i32 } "

TAGGED_CELL = "trait Tag {} struct Leaf { n: i32 } struct Cell where T, requires T :- Tag { x: T } "
TICKET = """struct Owner { n: i32 }
struct Ticket where quote owner: lift *Owner { bias: i32 }
impl Ticket<p> where quote p: lift *Owner {
    fn get(self) -> i32 = p.n.* + self.bias;
}
"""


GLOBAL_QUOTE = """const N: i32 = 40;
const P: *i32 = N.ref;
struct Ticket where quote .p: lift *i32 = P { n: i32 }
impl Ticket<p> where quote p: lift *i32 {
    fn get(self) -> i32 = p.* + self.n;
}
"""


STORAGE = """struct Values {
    const N: i32 = 42;
    pub const ptr: *i32 = N.ref;
}
"""


IDENTITY = "pure comptime fn Identity(t: Type) -> Type { t } "


SIZE = "struct Mark where N: i8 { x: i32 } pure comptime fn size(n: i8) -> i8 { n } "


def effect_case(bound, body="p.*", helpers=""):
    return (
        helpers + "fn get(p: *i32, q: *i32) -> i32\n"
        f"where outcomes {bound}\n"
        "{ " + body + " } "
        "fn main() -> i32 { let a = 42; let b = 0; get(a.ref, b.ref) }"
    )


SWAP_READ = "fn second(a: *i32, b: *i32) -> i32 = b.*; "
REC_READ = "fn walk(p: *i32, n: i32) -> i32 { if n == 0 { p.* } else { walk(p, n - 1) } } "
PUBLIC_READ = "pub fn inspect(a: *i32) -> i32\nwhere outcomes read(a)\n{ a.* } "


PAIR_VIEW = "struct Leaf { n: i32, m: i32 } struct Pair { a: Leaf, b: Leaf } "
PAIR_MAIN = (
    "fn main() -> i32 { let pair = Pair { a: Leaf { n: 1, m: 2 }, b: Leaf { n: 42, m: 3 } } "
    "select(pair.ref).* }"
)


def projected(view, body, helper=""):
    return PAIR_VIEW + helper + f"pub fn select(p: *Pair) -> &{view} *i32 = {body}; " + PAIR_MAIN


def field_read(view, body="p.b.n.*", helper=""):
    return (
        PAIR_VIEW + helper + "pub fn select(p: *Pair) -> i32\n"
        f"where outcomes {view}\n"
        "{ " + body + " } " + PAIR_MAIN.replace(").*", ")")
    )


GET_N = "pub fn get_n(x: *Leaf) -> i32\nwhere outcomes read(x.n)\n{ x.n.* } "


def field_write(view, body="p.b.n.* = 42;", helper=""):
    return (
        PAIR_VIEW + helper + "pub fn put(p: *Pair)\n"
        f"where outcomes {view}\n"
        "{ " + body + " } "
        "fn main() -> i32 { let pair = Pair { a: Leaf { n: 1, m: 2 }, b: Leaf { n: 40, m: 3 } } "
        "put(pair.ref); pair.b.n }"
    )


PUT_N = "pub fn put_n(x: *Leaf)\nwhere outcomes write(x.n)\n{ x.n.* = 42; } "


CONST_POINTER = "const N: i32 = 42; const P: *i32 = N.ref; "
SET_QUOTE = "fn set() where quote p: lift *i32 { p.* = 17; } "
RELAY_SET = SET_QUOTE + "fn relay() where quote a: lift *i32, quote b: lift *i32 { set<b>(); } "


CAPACITY = """struct Buffer { len: usize, cap: usize }
impl Buffer {
    spec fn length(*self) -> usize = self.len.*;
    spec fn capacity(*self) -> usize = self.cap.*;
    pub fn grow(*self, additional: usize) -> i32
    where outcomes
        case:fits self.length() + additional <= self.capacity() => read(self),
        case:grow else => modify(self),
    {
        let size = self.len.*;
        if size + additional <= self.cap.* { 41 } else { self.cap.* = size + additional; 42 }
    }
}
fn main() -> i32 { var buf = Buffer { len: 1usize, cap: 2usize } buf.grow(2usize) }
"""

WRAPPED_CAPACITY = (
    CAPACITY.replace("struct Buffer { len: usize, cap: usize }", "struct Size { len: usize } impl Size { spec fn get(*self) -> usize = self.len.*; } struct Buffer { size: Size, cap: usize }")
    .replace("length(*self) -> usize = self.len.*", "length(*self) -> usize = self.size.get()")
    .replace("let size = self.len.*", "let size = self.size.len.*")
    .replace("len: 1usize", "size: Size { len: 1usize }")
)

COND = """pub fn change(p: *i32, flag: bool) -> i32
where outcomes
    case:readonly flag => read(p),
    case:changed else => modify(p),
{
    if flag { p.* } else { p.* = p.* + 1; p.* }
}
fn main() -> i32 { var n = 41; change(n.ref, false) }
"""

INDEX_VIEW = """struct Buffer { data: *i32 }
impl Buffer {
    spec fn at(*self, index: usize) -> MemoryView { self.data.*'refcell(index) }
    spec fn sub(*self, start: usize, end: usize) -> MemoryView { self.data.*'refcell(start..end) }
    pub fn get(*self) -> i32 where outcomes read(self.at(0usize), self.sub(0usize, 2usize)) { 42 }
}
fn main() -> i32 { let n = 42; let buf = Buffer { data: n.ref } buf.get() }
"""

OBSERVED_INDEX = INDEX_VIEW.replace("data: *i32", "data: *i32, len: usize").replace("data: n.ref", "data: n.ref, len: 1usize").replace("impl Buffer {", "impl Buffer { spec fn length(*self) -> usize = self.len.*;").replace("at(0usize)", "at(self.length())")

FIELD_RANGE = (
    OBSERVED_INDEX.replace("sub(*self, start: usize, end: usize)", "sub(*self)")
    .replace("start..end", "0usize..self.len.* + 1usize")
    .replace("sub(0usize, 2usize)", "sub()")
)

DYNAMIC_VIEW = INDEX_VIEW.replace("get(*self)", "get(*self, i: usize)").replace("at(0usize)", "at(i)").replace("buf.get()", "buf.get(1usize)")

INDEX_FORWARD = DYNAMIC_VIEW.replace("fn main", "pub fn relay(i: usize, b: *Buffer) -> i32 where outcomes read(b.at(i), b.sub(0usize, 2usize)) { b.get(i) } fn main").replace("buf.get(1usize)", "relay(1usize, buf.ref)")

OBSERVE = """struct Data { n: usize }
impl Data {
    pub spec fn length(*self) -> usize { self.n.* }
}
fn main() -> i32 { let a = Data { n: 42usize } a.n.as(i32) }
"""

SPEC_VIEW = """struct Leaf { n: i32, m: i32 }
impl Leaf {
    pub fn get(*self) -> i32
    where outcomes read(self.value_view())
    {
        self.n.*
    }
    pub spec fn value_view(*self) -> MemoryView { self.n'refcell }
}
fn main() -> i32 { let a = Leaf { n: 42, m: 3 } a.get() }
"""


ASSOC = """trait Source {
    assoc Item: Type;
    fn get(*self) -> Self.Item;
}
struct Data { n: i32 }
impl Source for Data {
    assoc Item: Type = i32;
    fn get(*self) -> i32 { self.n.* }
}
fn fetch(p: *A) -> A.Item
where A :- Source
{ p.get() }
fn main() -> i32 { let d = Data { n: 42 } fetch(d.ref) }
"""
ASSOC_DEFAULT = ASSOC.replace("    assoc Item: Type = i32;", "").replace("assoc Item: Type;", "assoc Item: Type = i32;")
ASSOC_GENERIC = """trait Source {
    assoc Item: Type;
    fn get(self) -> Self.Item;
}
struct Data where T { n: T }
impl Source for Data<T> where T {
    assoc Item: Type = T;
    fn get(self) -> T { self.n }
}
fn fetch(p: A) -> A.Item
where A :- Source
{ p.get() }
fn main() -> i32 { let d = Data<i32> { n: 42 } fetch(d) }
"""

LOADED_VIEWS = """struct Pair { a: *i32, b: *i32 }
pub fn choose(p: *Pair, flag: bool) -> &(p.a.*, p.b.*) *i32 { if flag { p.a.* } else { p.b.* } }
fn main() -> i32 {
    let n = 42;
    let p = Pair { a: n.ref, b: n.ref }
    choose(p.ref, false).*
}
"""

SIBLING_VIEWS = """struct Pair { a: i32, b: i32, c: i32 }
pub fn choose(p: *Pair, first: bool) -> &p.a &p.b *i32 {
    if first { p.a } else { p.b }
}
fn main() -> i32 {
    let p = Pair { a: 12, b: 30, c: 9 }
    choose(p.ref, true).* + choose(p.ref, false).*
}
"""

PARENT = """trait Read { fn get(self) -> i32; }
unsafe trait Valid :- Read {}
struct Id { n: i32 }
impl Read for Id { fn get(self) -> i32 = self.n; }
unsafe impl Valid for Id {}
fn apply(x: T) -> i32 where T :- Valid { x.get() }
fn main() -> i32 { apply(Id { n: 42 }) }
"""

RIVAL = "trait Other { fn get(self) -> i32; } impl Other for Id { fn get(self) -> i32 = 0; } "
COLLISION = RIVAL + PARENT.replace("Valid :- Read", "Valid :- Read + Other")

ASSOCIATED_CALL = """
trait Mapper {
    assoc Output: pure comptime fn(Symbol) -> Type;
}
struct Number {}
struct Flag {}
pure comptime fn Choose(key: Symbol) -> Type where V: Type { V }
impl Mapper for Number {
    assoc Output: pure comptime fn(Symbol) -> Type = Choose<i32>;
}
impl Mapper for Flag {
    assoc Output: pure comptime fn(Symbol) -> Type = Choose<bool>;
}
fn read(x: Number.Output(.value)) -> i32 { x }
fn flag(x: Flag.Output(.value)) -> bool { x }
fn main() -> i32 { if flag(true) { read(42) } else { 0 } }
"""

FIELD_PROVIDER = """
pub struct Data { private x: i32, pub y: i32 }
pub fn make() -> Data { Data { x: 40, y: 2 } }
pub fn read(p: *Data) -> i32 { p.x.* + p.y.* }
"""

EFFECT_CALLBACK = """effect ask(value: i32) -> i32;
fn produce(value: i32) -> #ask i32 { ask(value)# }
fn relay(f: fn(i32) -> #ask i32) -> #ask i32 { f(21)# }
fn main() -> i32 { relay(produce)# { ask(x) => x + x, } }
"""

C_CALLBACK = """typealias Callback = ^attrs.abi(.c) unsafe fn(i32) -> i32;
^attrs.abi(.c)
pub unsafe fn bump(n: i32) -> i32 { n + 2 }
fn apply(f: Callback) -> i32 { unsafe { f(40) } }
fn main() -> i32 { apply(bump) }
"""

SUBJECT_BOUND = """trait Marker {}
struct Box where T { n: T }
impl Marker for Box<i32> {}
fn pick(x: T) -> i32 where T, requires (Box<T>) :- Marker { 42 }
fn main() -> i32 { pick(0) }
"""

LOGICAL_BOUND = """fn pick(x: T) -> i32 where T, requires T == i32 or T == bool and T != i32 { 42 }
fn main() -> i32 { pick(0) }
"""

PRODUCT_BOUND = """pure comptime fn size(n: usize) -> usize { n * 2usize }
fn pick() -> i32 where n: usize, requires size(n) * n == 8usize { 42 }
fn main() -> i32 { pick<2>() }
"""

GUARDED = """pure comptime fn allowed(T: Type) -> bool { T == i32 }
fn pick(x: T) -> T where T, requires allowed(T) { x }
fn main() -> i32 { pick(42) }
"""

ERROR_VIEW = """enum ReadErr { Empty, Invalid }
pub fn wrap(p: *i32) -> !ReadErr &p *i32 { p }
fn main() -> i32 {
    let a = 42;
    let x = wrap(a.ref)! { _ => return 1, }
    x.*
}
"""

GROUPED_EFFECT = """effect enum Request {
    ask(value: i32) -> i32,
    reset(),
}
fn produce(value: i32) -> #Request.ask i32 { Request.ask(value)# }
fn main() -> i32 {
    produce(21)# {
        Request.ask(x) => x + x,
    }
}
"""

DIRECT_EFFECT = """inline effect ask(value: i32) -> i32;
fn produce(value: i32) -> #ask i32 { ask(value)# }
fn main() -> i32 {
    produce(21)# {
        ask(x) => x + x,
    }
}
"""

RETURN_EFFECT = DIRECT_EFFECT.replace("inline effect", "effect").replace(
    "ask(value)#", "ask(value)# + 2"
).replace("x + x,", "{ return x + x; },").replace("    }\n}", "    } + 3\n}")

LOCAL_EFFECT = """inline effect ask(value: i32) -> i32;
fn main() -> i32 {
    ask(21)# {
        ask(x) => x + x,
    }
}
"""

CONTEXT_CALL = """fn add(x: i32) -> i32 { x + 1 }
fn apply(f: %c fn(i32) -> i32, x: i32) -> i32
where c: Type.vars.Closure
{ f(x) }
fn main() -> i32 { apply(add, 41) }
"""

ENUM_RETURN = """struct Part { value: *i32 }
enum Choice { left(Part), right(Part) }
impl Choice {
    spec fn region(self) -> MemoryView {
        self match {
            .left(a) => a.value'refcell,
            .right(b) => b.value'refcell,
        }
    }
    pub fn get(self) -> &self.region() *i32 {
        self match {
            .left(a) => a.value,
            .right(b) => b.value,
        }
    }
}
fn main() -> i32 { let x = 42; let c = Choice.left(Part { value: x.ref }); c.get().* }
"""

SELECTED_VIEW = """trait State { spec fn region(*self) -> MemoryView; }
struct Data { n: i32, m: i32 }
impl State for Data {
    spec fn region(*self) -> MemoryView { self.n'refcell }
}
struct Boxed where T { inner: T }
impl Boxed<T> where T :- State {
    spec fn part(*self) -> MemoryView { T.as(State).region(self.inner) }
}
fn get(p: *Boxed<Data>) -> i32 where outcomes read(p.part()) { p.inner.n.* }
fn main() -> i32 { let d = Boxed<Data> { inner: Data { n: 42, m: 1 } } get(d.ref) }
"""

ENUM_SPEC = """struct Data { n: i32 }
impl Data { spec fn field(*self) -> MemoryView { self.n'refcell } }
enum Choice { left(Data), right(i32, Data) }
impl Choice {
    spec fn region(self) -> MemoryView {
        self match {
            .left(a) => a.field(),
            .right(_, b) => b.field(),
        }
    }
}
fn main() -> i32 { 42 }
"""

VALUE_SPEC = """trait Region { spec fn region(self) -> MemoryView; }
struct Data { n: i32, m: i32 }
impl Data { spec fn field(*self) -> MemoryView { self.n'refcell } }
struct Wrapper { inner: *Data }
impl Region for Wrapper {
    spec fn region(self) -> MemoryView { self.inner.field() }
}
fn main() -> i32 { let d = Data { n: 42, m: 1 } let w = Wrapper { inner: d.ref } w.inner.n.* }
"""

MULTI_VIEW = """pub fn choose(a: *i32, b: *i32, first: bool) -> &a &b *i32 {
    if first { a } else { b }
}
fn main() -> i32 {
    let x = 12;
    let y = 30;
    choose(x.ref, y.ref, true).* + choose(x.ref, y.ref, false).*
}
"""

PROJECTED = """trait Source {
    assoc Item: Type;
    fn get(self) -> Self.Item;
}
trait Read { fn read(self) -> i32; }
struct Entry { n: i32 }
impl Read for Entry { fn read(self) -> i32 { self.n } }
struct Data { value: Entry }
impl Source for Data {
    assoc Item: Type = Entry;
    fn get(self) -> Entry { self.value }
}
fn fetch(p: A) -> i32
where A :- Source, requires A.Item :- Read
{ p.get().read() }
fn main() -> i32 { fetch(Data { value: Entry { n: 42 } }) }
"""

SPEC_POINTER = """struct Data { n: i32, m: i32 }
spec fn project(p: *Data) -> &p *i32 { p.n }
impl Data {
    pub spec fn region(*self) -> MemoryView { project(self)'refcell }
    pub fn get(*self) -> i32 where outcomes read(self.region()) { self.n.* }
}
fn main() -> i32 { let d = Data { n: 42, m: 0 } d.get() }
"""
SPEC_GENERIC = SPEC_POINTER.replace("p: *Data) -> &p *i32 { p.n }", "p: *T) -> &p *T where T { p }").replace(
    "project(self)", "project<i32>(self.n)"
)

NULL_JOIN = """struct Entry { a: i32, b: i32, c: i32 }
fn make() -> Entry { Entry { a: 40, b: 1, c: 1 } }
fn value(a: bool, b: bool) -> ?Entry {
    let x = if a { null } else if b { null } else { make() }
    x
}
fn main() -> i32 {
    let x? = value(false, false) else { return 1; }
    x.a + x.b + x.c
}
"""

def ensured(query, ty):
    return (
        f"pure comptime fn Select() -> R: Type where ensures Type.predicates.{query}(R), {{ {ty} }} "
        "fn consume(v: Select()) {} fn main() -> i32 { 42 }"
    )


PICK_TYPE = """pure comptime fn Pick(flag: bool) -> Type {
    if flag { bool } else { i32 }
}
"""

DEFER_CLAUSE = PICK_TYPE + """
fn keep(value: defer Pick(flag)) -> defer Pick(flag)
where flag: bool
{
    value
}
fn main() -> i32 { if keep<true>(true) { keep<false>(42) } else { 0 } }
"""

DEFER_INPUT = PICK_TYPE + """fn keep(comptime flag: bool, value: defer Pick(flag)) -> defer Pick(flag)
{
    value
}
fn main() -> i32 { if keep(true, true) { keep(false, 42) } else { 0 } }
"""

RUNTIME_PACK = """struct Pack { n: i32 }
fn read(...args: Pack) -> i32 { args.n }
fn main() -> i32 { read(.args = Pack { n: 42 }) }
"""

CT_VARIADIC = """struct Pack { n: i32 }
pure comptime fn read(...args: Pack) -> i32 { args.n }
const N: i32 = read(.args = Pack { n: 42 });
fn main() -> i32 { N }
"""

NAMED_VARIANT = """enum Shape { dot, rect { w: i32, h: i32 } }
fn measure(v: Shape) -> i32 {
    v match {
        .dot => 0,
        .rect { h, w: x } => x * 10 + h,
    }
}
fn main() -> i32 { measure(Shape.rect { h: 2, w: 4 }) }
"""

C_IMPORT = """^attrs.abi(.c)
unsafe fn abs(n: i32) -> i32;
fn main() -> i32 { unsafe { abs(-42) } }
"""

CT_ENUM = """enum Mode { small, large }
pure comptime fn select(.mode: Mode = .large) -> Mode { mode }
const chosen: Mode = select();
fn main() -> i32 { chosen match { .small => 1, .large => 42 } }
"""

CT_RECORD = """struct Config { n: i32 }
impl Config {
    pure comptime fn value(self) -> i32 { self.n }
}
pure comptime fn read(c: Config) -> i32 { c.value() }
const N: i32 = read(Config { n: 42 });
fn main() -> i32 { N }
"""

DERIVE_GENERIC = """trait Read { fn get(*self) -> i32; }
struct Count where T { n: i32 }
derive fn by_field for Read { fn get(*self) -> i32 = self.n.*; }
derive Read.use(by_field) for Count<T> where T;
fn main() -> i32 { let a = Count<bool> { n: 42 } a.get() }
"""

FAMILY = """trait Family {
    assoc Out: for<S: Type> Type = |x: Type| -> Type { x }
}
struct Data {}
impl Family for Data {}
fn take(n: Data.Out<i32>) -> i32 { n }
fn main() -> i32 { take(42) }
"""

FAMILY_METHOD = """trait Family {
    assoc Out: for<S: Type> Type = |x: Type| -> Type { x }
    fn take(n: Out<i32>) -> i32;
}
struct Data {}
impl Family for Data {
    assoc Out: for<S: Type> Type = |x: Type| -> Type { x }
    fn take(n: Out<i32>) -> i32 { n }
}
fn main() -> i32 { Data.take(42) }
"""

TRAIT_RETURN = """trait State {
    spec fn region(*self) -> MemoryView { self }
    fn ptr(*self) -> &Self.as(State).region(self) *i32;
}
struct Data { n: i32, m: i32 }
impl State for Data {
    spec fn region(*self) -> MemoryView { self.n'refcell }
    fn ptr(*self) -> &Self.as(State).region(self) *i32 { self.n }
}
pub fn fetch(p: *A) -> &A.as(State).region(p) *i32 where A :- State { p.ptr() }
fn main() -> i32 { let d = Data { n: 42, m: 0 } fetch(d.ref).* }
"""

TRAIT_ACCESS = """trait State {
    spec fn region(*self) -> MemoryView { self }
    fn get(*self) -> i32 where outcomes read(self);
}
struct Data { n: i32, m: i32 }
impl State for Data {
    spec fn region(*self) -> MemoryView { self.n'refcell }
    fn get(*self) -> i32 { self.n.* }
}
fn fetch(p: *A) -> i32
where A: Type, requires A :- State, outcomes read(p)
{ p.get() }
fn main() -> i32 { let d = Data { n: 42, m: 0 } fetch(d.ref) }
"""
TRAIT_REGION = TRAIT_ACCESS.replace("read(self)", "read(Self.region(self))").replace(
    "read(p)", "read(A.as(State).region(p))"
)
TRAIT_UNION = TRAIT_REGION.replace("self.n'refcell", "union_view(self.n'refcell, self.m'refcell)").replace(
    "m: i32", "m: i32, z: i32"
).replace("m: 0", "m: 7, z: 1")
TRAIT_RENAME = """
trait Inspect {
    fn inspect(*self, other: *i32) -> i32 where outcomes read(self) and write(other);
}
struct Data { n: i32 }
impl Inspect for Data {
    fn inspect(*self, dst: *i32) -> i32 { dst.* = 1; self.n.* }
}
fn main() -> i32 { let d = Data { n: 42 } let x = 0; d.inspect(x.ref) }
"""


TRAIT_VIEW = """trait State {
    spec fn region(*self) -> MemoryView { self }
}
struct Data { n: i32, m: i32 }
impl State for Data {
    spec fn region(*self) -> MemoryView { self.n'refcell }
}
fn fetch(p: *Data) -> i32
where outcomes read(Data.as(State).region(p))
{ p.n.* }
fn main() -> i32 { let d = Data { n: 42, m: 0 } fetch(d.ref) }
"""
DEFAULT_VIEW = TRAIT_VIEW.replace("    spec fn region(*self) -> MemoryView { self.n'refcell }", "")
ABSTRACT_VIEW = TRAIT_VIEW.split("fn fetch")[0] + """
fn touch()
where A: Type, requires A :- State, quote addr: lift *A,
      outcomes modify(A.as(State).region(addr))
{}
fn main() -> i32 { let d = Data { n: 42, m: 0 } touch<Data, d.ref>(); d.n }
"""


def quote_effect(bound, body="b.* = 17;", helper=""):
    return (
        helper + "fn relay()\n"
        f"where quote a: lift *i32, quote b: lift *i32, outcomes {bound}\n"
        "{ " + body + " } "
        "fn main() -> i32 { let x = 1; let y = 0; relay<x.ref, y.ref>(); y }"
    )


CT_QUOTE = """const N: i32 = 42;
const P: *i32 = N.ref;
struct Key where quote p: lift Type.vars.Any {}
pure comptime fn Choose(quote value: lift Type.vars.Any) -> Type {
    if Key<value> == Key<P> { i32 } else { bool }
}
fn get(v: Choose(P)) -> i32 { v }
fn main() -> i32 { get(42) }
"""

TRAIT_DEFAULT = """trait Read {
    fn get(*self) -> i32;
    fn twice(*self) -> i32 { self.get() + self.get() }
}
struct A { n: i32 }
impl Read for A { fn get(*self) -> i32 { self.n.* } }
fn main() -> i32 { let a = A { n: 21 }; a.twice() }
"""

MEMBER_DEFAULT = """
trait Read {
    fn get(*self) -> i32
    where .n: i32 = 42;
}
struct Data {}
impl Read for Data {
    fn get(*self) -> i32
    where .n: i32 = 42
    {
        n
    }
}
fn through(x: *T) -> i32 where T :- Read { x.get() }
fn main() -> i32 { let a = Data {}; through(a.ref) }
"""

STATIC_COUNT = """
static counter: i32 = 40;
fn bump()
where outcomes modify(.global)
{
    counter += 2;
}
fn main() -> i32 { bump(); counter }
"""

STATIC_RECORD = """
struct Counter { n: i32 }
pure comptime fn make(x: i32) -> Counter { Counter { n: x } }
static first: Counter = make(40);
fn bump(p: *Counter) { p.n.* += 2; }
fn main() -> i32 { bump(first.ref); first.n }
"""

QUOTED_REGION = """
trait State {
    spec fn region(*self) -> MemoryView;
    fn get(*self) -> i32
    where outcomes read(Self.region(self));
}
struct Cell { n: i32, m: i32 }
impl State for Cell {
    spec fn region(*self) -> MemoryView { self.n'refcell }
    fn get(*self) -> i32 { self.n.* }
}
struct Wrap where T, requires T :- State, quote p: lift *T, quote q: lift *T { x: i32 }
impl Wrap<T, p, q> where T, requires T :- State, quote p: lift *T, quote q: lift *T {
    spec fn region(*self) -> MemoryView { union_view(self, T.region(q)) }
    fn test_value(*self) -> i32
    where outcomes read(self.region())
    {
        q.get() + self.x.*
    }
}
fn main() -> i32 {
    let a = Cell { n: 1, m: 0 }
    let b = Cell { n: 40, m: 0 }
    let w = Wrap<Cell, a.ref, b.ref> { x: 2 }
    w.test_value()
}
"""

LOCAL_UNION = """
struct Data { n: i32, m: i32, z: i32 }
impl Data {
    spec fn pair(*self) -> MemoryView {
        union_view(self.n'refcell, union_view(empty_view(), self.m'refcell))
    }
    pub fn get(*self) -> i32
    where outcomes read(self.pair())
    {
        self.n.* + self.m.*
    }
}
fn main() -> i32 { let d = Data { n: 12, m: 30, z: 1 } d.get() }
"""

CASES = {
    "member_input_quote": ("const N: i32 = 42; const P: *i32 = N.ref;" + MEMBER_DEFAULT.replace(".n: i32 = 42", "quote .p: lift *i32 = P").replace("        n\n", "        p.*\n"), 42),
    "member_input_carrier": ("const N: i32 = 42; const P: *i32 = N.ref;" + MEMBER_DEFAULT.replace(".n: i32 = 42", ".A: Type = i32, quote .p: lift *A = P").replace("        n\n", "        42\n"), 42),
    "member_input_reused": (MEMBER_DEFAULT.replace(".n: i32 = 42", ".a: i32 = 42, .n: i32 = a"), 42),
    "member_input_bound": (MEMBER_DEFAULT, 42),
    "member_input_direct": (MEMBER_DEFAULT.replace("through(a.ref)", "a.get()"), 42),
    "member_input_inherent": (MEMBER_DEFAULT.replace("impl Read for", "impl").replace("fn through(x: *T) -> i32 where T :- Read { x.get() }", "").replace("through(a.ref)", "a.get()"), 42),
    "member_input_invalid": (MEMBER_DEFAULT.replace("i32 = 42", "i32 = true"), None),
    "member_input_required": (MEMBER_DEFAULT.replace(".n: i32 = 42", "n: i32"), None),
    "member_input_body": (MEMBER_DEFAULT.split("struct Data")[0].replace("42;", "42 { n }") + "struct Data {} impl Read for Data {} fn main() -> i32 { let a = Data {}; a.get() }", 42),
    "static_count": (STATIC_COUNT, 42),
    "static_assign": (STATIC_COUNT.replace("counter += 2", "counter = 42"), 42),
    "static_wrong_mask": (STATIC_COUNT.replace("modify", "write"), None),
    "static_wrong_root": (STATIC_COUNT.replace(".global", ".heap"), None),
    "static_record": (STATIC_RECORD, 42),
    "static_field": (STATIC_RECORD.replace("bump(first.ref)", "first.n += 2"), 42),
    "static_address": (STATIC_RECORD.replace("bump(first.ref)", "first.n.ref.* += 2"), 42),
    "static_destination_once": ("""
static calls: i32 = 0;
static value: i32 = 39;
fn target() -> *i32 { calls += 1; value.ref }
fn main() -> i32 { target().* += 2; calls + value }
""", 42),
    "static_mixed_storage": ("""
const N: i32 = 1;
const P: *i32 = N.ref;
static a: i32 = 3;
fn choose(flag: bool) -> *i32 { if flag { a.ref } else { P } }
fn main() -> i32 { choose(false).* = 42; a }
""", None),
    "static_shadow": ("static n: i32 = 3; fn main() -> i32 { var n = 22i32; n *= 2; n -= 2; n }", 42),
    "static_distinct": ("static a: i32 = 1; static b: i32 = 1; fn main() -> i32 { a = 41; a + b }", 42),
    "static_pure": ("static a: i32 = 42; pure fn main() -> i32 { a }", None),
    "static_alias": ("static a: i32 = 40; const P: *i32 = a.ref; fn main() -> i32 { P.* += 2; a }", 42),
    "static_phase_init": ("static a: i32 = 1; static b: i32 = a; fn main() -> i32 { b }", None),
    "static_phase": ("static a: i32 = 42; const B: i32 = a; fn main() -> i32 { B }", None),
    "static_bad_value": ("static a: i32 = true; fn main() -> i32 { a }", None),
    "static_bad_assign": ("static a: i32 = 42; fn main() -> i32 { a = true; a }", None),
    "static_bad_update": ("static a: bool = true; fn main() -> i32 { a += true; 42 }", None),
    "quoted_region": (QUOTED_REGION, 42),
    "quoted_region_explicit": (QUOTED_REGION.replace("T.region(q)", "T.as(State).region(q)"), 42),
    "quoted_region_first": (QUOTED_REGION.replace("T.region(q)", "T.region(p)").replace("q.get()", "p.get()"), 3),
    "quoted_region_wrong": (QUOTED_REGION.replace("q.get()", "p.get()"), None),
    "quoted_region_self": (QUOTED_REGION.replace("union_view(self, T.region(q))", "T.region(q)"), None),
    "quoted_region_missing": (QUOTED_REGION.replace("T.region(q)", "T.other(q)"), None),
    "quoted_region_unknown": (QUOTED_REGION.replace("T.region(q)", "T.region(other)"), None),
    "local_union": (LOCAL_UNION, 42),
    "local_union_sibling": (LOCAL_UNION.replace("self.m.*", "self.z.*"), None),
    "value_spec_read": (SPEC_VIEW.replace("value_view(*self)", "value_view(self)").replace("self.n'refcell", "self.n'cell"), 42),
    "value_spec_sibling": (SPEC_VIEW.replace("value_view(*self)", "value_view(self)").replace("self.n'refcell", "self.n'cell").replace("self.n.*", "self.m.*"), None),
    "enum_spec_return": (ENUM_RETURN, 42),
    "enum_spec_right": (ENUM_RETURN.replace("Choice.left", "Choice.right"), 42),
    "context_empty_literal": (CONTEXT_CALL.replace("%c fn", "%{} fn").replace("where c: Type.vars.Closure", ""), 42),
    "family_default": (FAMILY, 42),
    "family_method": (FAMILY_METHOD, 42),
    "family_override": (FAMILY.replace("impl Family for Data {}", "impl Family for Data { assoc Out: for<A: Type> Type = |y: Type| -> Type { i32 } }").replace("Data.Out<i32>", "Data.Out<bool>"), 42),
    "family_expanded": (FAMILY.replace("for<S: Type> Type", "pure comptime fn<S: Type> -> Type"), 42),
    "family_nested": (FAMILY.replace("{ x }", "{ *x }").replace("{ n }", "{ n.* }").replace("take(42)", "let n = 42; take(n.ref)"), 42),
    "family_named": (FAMILY.replace("Data.Out<i32>", "Data.Out<.S = i32>"), 42),
    "family_reordered": (FAMILY.replace("S: Type>", "S: Type, T: Type>").replace("|x: Type|", "|x: Type, y: Type|").replace("Data.Out<i32>", "Data.Out<.T = bool, .S = i32>"), 42),
    "family_duplicate": (FAMILY.replace("Data.Out<i32>", "Data.Out<i32, .S = i32>"), None),
    "family_unknown": (FAMILY.replace("Data.Out<i32>", "Data.Out<.x = i32>"), None),
    "family_missing": (FAMILY.replace(" = |x: Type| -> Type { x }", ";"), None),
    "family_wrong": (FAMILY.replace("Data.Out<i32>", "Data.Out<bool>"), None),
    "family_arity": (FAMILY.replace("Data.Out<i32>", "Data.Out<i32, bool>"), None),
    "family_domain": (FAMILY.replace("Data.Out<i32>", "Data.Out<42>"), None),
    "qualified_return": (TRAIT_RETURN, 42),
    "qualified_return_inherited": (TRAIT_RETURN.replace("&Self.as(State).region(self) *i32 {", "*i32 {"), 42),
    "qualified_return_private": ("struct Pair { n: i32, m: i32 } fn ptr(p: *Pair) -> &p.n *i32 { p.m } fn main() -> i32 { 0 }", None),
    "qualified_return_default": (TRAIT_RETURN.replace("spec fn region(*self) -> MemoryView { self.n'refcell }", ""), 42),
    "qualified_return_missing": (TRAIT_RETURN.replace("A.as(State).region(p)", "A.as(State).other(p)"), None),
    "qualified_return_param": (TRAIT_RETURN.replace("A.as(State).region(p)", "A.as(State).region(q)"), None),
    "qualified_return_wrong": (TRAIT_RETURN.replace("{ self.n }", "{ self.m }"), None),
    "conditional_wrong_capacity": (CAPACITY.replace("{ 41 }", "{ self.cap.* = 0usize; 41 }"), None),
    "conditional_join": (CAPACITY.replace("if size + additional <= self.cap.* { 41 } else { self.cap.* = size + additional; 42 }", "let result = if size + additional <= self.cap.* { 41 } else { 42 } self.cap.* = size; result"), None),
    "conditional_capacity": (CAPACITY, 42),
    "conditional_fits": (CAPACITY.replace("grow(2usize)", "grow(1usize)"), 41),
    "conditional_missing_method": (CAPACITY.replace("self.length()", "self.unknown()"), None),
    "conditional_wrong_argument": (CAPACITY.replace("self.length() + additional", "self.length() + false"), None),
    "conditional": (COND, 42),
    "conditional_true": (COND.replace("n.ref, false", "n.ref, true"), 41),
    "conditional_wrong": (COND.replace("if flag { p.* }", "if flag { p.* = 0; p.* }"), None),
    "conditional_otherwise": (COND.replace("case:readonly flag => read(p)", "case:readonly flag => modify(p)").replace("else => modify(p)", "else => read(p)"), None),
    "conditional_unknown": (COND.replace("readonly flag", "readonly other"), None),
    "conditional_type": (COND.replace("readonly flag", "readonly p"), None),
    "conditional_nested": ("fn set(p: *i32) { p.* = 42; } " + COND.replace("p.* = p.* + 1;", "set(p);"), 42),
    "conditional_nested_wrong": ("fn set(p: *i32) { p.* = 42; } " + COND.replace("if flag { p.* }", "if flag { set(p); p.* }"), None),
    "indexed_observed": (OBSERVED_INDEX, 42),
    "indexed_observed_range": (OBSERVED_INDEX.replace("sub(0usize, 2usize)", "sub(0usize, self.length())"), 42),
    "indexed_observed_wrong": (OBSERVED_INDEX.replace("self.length()", "self.unknown()"), None),
    "indexed_observed_type": (OBSERVED_INDEX.replace("len: usize", "len: bool").replace("len: 1usize", "len: true").replace("-> usize", "-> bool"), None),
    "selector_field": (FIELD_RANGE, 42),
    "selector_fixed": (FIELD_RANGE.replace("self.len.* + 1usize", "2usize"), 42),
    "selector_field_start": (FIELD_RANGE.replace("0usize..self", "self.len.*..self"), 42),
    "selector_unknown": (FIELD_RANGE.replace("self.len.* +", "self.missing.* +"), None),
    "selector_type": (FIELD_RANGE.replace("self.len.* +", "self.data.* +"), None),
    "selector_offset": (FIELD_RANGE.replace("+ 1usize", "+ 1u32"), None),
    "indexed_dynamic": (DYNAMIC_VIEW, 42),
    "indexed_dynamic_range": (DYNAMIC_VIEW.replace("sub(0usize, 2usize)", "sub(i, 2usize)"), 42),
    "indexed_dynamic_unknown": (DYNAMIC_VIEW.replace("at(i)", "at(z)"), None),
    "indexed_dynamic_forward": (INDEX_FORWARD, 42),
    "indexed_dynamic_write": (INDEX_FORWARD.replace("read(self.at", "write(self.at"), None),
    "indexed_constant_forward": (INDEX_FORWARD.replace("b.at(i)", "b.at(3usize)").replace("b.get(i)", "b.get(3usize)"), 42),
    "indexed_region": (INDEX_VIEW, 42),
    "indexed_unknown": (INDEX_VIEW.replace("refcell(index)", "refcell(other)"), None),
    "indexed_extra": (INDEX_VIEW.replace("at(0usize)", "at(0usize, 1usize)"), None),
    "indexed_missing": (INDEX_VIEW.replace("sub(0usize, 2usize)", "sub(0usize)"), None),
    "indexed_type": (INDEX_VIEW.replace("at(0usize)", "at(true)"), None),
    "indexed_pointer": (INDEX_VIEW.replace("data: *i32", "data: i32").replace("data: n.ref", "data: n"), None),
    "observe_nested_guard": (WRAPPED_CAPACITY, 42),
    "observe_nested_missing": (WRAPPED_CAPACITY.replace("self.size.get()", "self.size.other()"), None),
    "observe_nested_result": (WRAPPED_CAPACITY.replace("length(*self) -> usize", "length(*self) -> bool"), None),
    "observe_nested_write": (WRAPPED_CAPACITY.replace("{ 41 }", "{ self.cap.* = 0usize; 41 }"), None),
    "observe_field": (OBSERVE, 42),
    "observe_missing": (OBSERVE.replace("self.n", "self.unknown"), None),
    "observe_type": (OBSERVE.replace("-> usize", "-> bool"), None),
    "observe_runtime": (OBSERVE.replace("a.n.as", "a.length().as"), None),
    "observe_as_view": (SPEC_VIEW.replace("MemoryView { self.n'refcell", "i32 { self.n.*"), None),
    "observe_generic": ("struct Box where T { n: T } impl Box<T> where T { spec fn read(*self) -> T = self.n.*; } fn main() -> i32 { 42 }", 42),
    "supertrait": (PARENT, 42),
    "supertrait_missing": (PARENT.replace("impl Read for Id { fn get(self) -> i32 = self.n; }", "").replace("x.get()", "42"), None),
    "supertrait_diamond": (RIVAL + PARENT.replace("unsafe trait Valid :- Read", "trait A :- Read {} trait B :- Read {} unsafe trait Valid :- A + B").replace("unsafe impl", "impl A for Id {} impl B for Id {} unsafe impl"), 42),
    "supertrait_repeated": (PARENT.replace("T :- Valid", "T :- Valid + Read"), 42),
    "supertrait_forward": (PARENT.replace("fn apply", "fn read(v: T) -> i32 where T :- Read { v.get() } fn apply").replace("x.get()", "read(x)"), 42),
    "supertrait_cycle": ("trait A :- B {} trait B :- A {} fn main() -> i32 { 42 }", None),
    "supertrait_ambiguous": (COLLISION, None),
    "supertrait_reverse": (COLLISION.replace("Read + Other", "Other + Read"), None),
    "supertrait_explicit": (COLLISION.replace("x.get()", "x.as(Read).get()"), 42),
    "assoc_call": (ASSOCIATED_CALL, 42),
    "assoc_call_type": (ASSOCIATED_CALL.replace("Symbol", "Type").replace(".value", "bool"), 42),
    "assoc_call_missing": (ASSOCIATED_CALL.replace("Number.Output(.value)", "Number.Output()"), None),
    "assoc_call_extra": (ASSOCIATED_CALL.replace("Number.Output(.value)", "Number.Output(.a, .b)"), None),
    "assoc_call_receiver": (ASSOCIATED_CALL.replace("Number.Output", "Flag.Output"), None),
    "assoc_call_domain": (ASSOCIATED_CALL.replace("Number.Output(.value)", "Number.Output(12)"), None),
    "assoc_call_wrong_type": (ASSOCIATED_CALL.replace("Choose<i32>", "Choose<true>"), None),
    "staged_clause": (staged_clause("pure comptime fn Choose() -> Type where V: Type { V }", "Choose<i32>()"), 42),
    "staged_clause_named": (staged_clause("pure comptime fn Choose() -> Type where V: Type { V }", "Choose<.V = i32>()"), 42),
    "staged_clause_two": (staged_clause("pure comptime fn Choose(t: Type) -> Type where V: Type { V }", "Choose<i32>(bool)"), 42),
    "staged_clause_default": (staged_clause("pure comptime fn Choose() -> Type where .V: Type = i32 { V }", "Choose()"), 42),
    "staged_clause_missing": (staged_clause("pure comptime fn Choose() -> Type where V: Type { V }", "Choose()"), None),
    "staged_clause_bad": (staged_clause("pure comptime fn Choose() -> Type where V: Type { V }", "Choose<2>()"), None),
    "staged_clause_override": (staged_clause("pure comptime fn Choose() -> Type where .V: Type = bool { V }", "Choose<.V = i32>()"), 42),
    "staged_clause_nested": (staged_clause("pure comptime fn Choose() -> Type where V: Type { V } pure comptime fn Outer(t: Type) -> Type { Choose<t>() }", "Outer(i32)"), 42),
    "staged_clause_bound": (staged_clause("trait Flag {} struct A {} pure comptime fn Choose() -> Type where V :- Flag { i32 }", "Choose<A>()"), None),
    "staged_clause_arity": (staged_clause("pure comptime fn Choose(t: Type) -> Type where V: Type { V }", "Choose<i32>()"), None),
    "staged_clause_wrong_name": (staged_clause("pure comptime fn Choose() -> Type where V: Type { V }", "Choose<.Missing = i32>()"), None),
    "staged_clause_domain": (staged_clause("pure comptime fn Choose(t: Type) -> Type where V: Type { V }", "Choose<i32>(1)"), None),
    "staged_clause_reorder": (staged_clause("pure comptime fn Choose() -> Type where K, V { V }", "Choose<.V = i32, .K = bool>()"), 42),
    "direct_effect": (DIRECT_EFFECT, 42),
    "field_access_public": ({"data.fl": FIELD_PROVIDER, "main.fl": "fn main() -> i32 { let a = data.make(); a.y + 40 }"}, 42),
    "field_access_child": ({"data.fl": FIELD_PROVIDER + "pub mod child { pub fn sum(p: *Data) -> i32 { p.x.* + p.y.* } }", "main.fl": "fn main() -> i32 { let a = data.make(); data.child.sum(a.ref) }"}, 42),
    "field_access_owner": ({"data.fl": FIELD_PROVIDER, "main.fl": "fn main() -> i32 { let a = data.make(); data.read(a.ref) }"}, 42),
    "field_access_package": ({"data.fl": FIELD_PROVIDER.replace("private ", ""), "main.fl": "fn main() -> i32 { let a = data.make(); a.x + a.y }"}, 42),
    "field_access_private": ({"data.fl": FIELD_PROVIDER, "main.fl": "fn main() -> i32 { let a = data.make(); a.x + a.y }"}, None),
    "field_access_pointer": ({"data.fl": FIELD_PROVIDER, "main.fl": "fn main() -> i32 { let a = data.make(); a.ref.x.* }"}, None),
    "field_access_construct": ({"data.fl": FIELD_PROVIDER, "main.fl": "fn main() -> i32 { let a = data.Data { x: 1, y: 2 }; a.y }"}, None),
    "field_access_staged": ({"data.fl": FIELD_PROVIDER, "main.fl": "const A: data.Data = data.Data { x: 40, y: 2 }; fn main() -> i32 { A.y }"}, None),
    "field_access_contract": ({"data.fl": FIELD_PROVIDER, "main.fl": "fn read(p: *data.Data) -> i32 where outcomes read(p.x) { 42 } fn main() -> i32 { 42 }"}, None),
    "error_view_inner": (ERROR_VIEW, 42),
    "error_view_outer": (ERROR_VIEW.replace("!ReadErr &p", "&p !ReadErr"), 42),
    "error_view_row": (ERROR_VIEW.replace("!ReadErr &p", "![ReadErr] &p"), 42),
    "error_view_wrong": (ERROR_VIEW.replace("&p", "&other"), None),
    "error_view_missing": (ERROR_VIEW.replace("&p ", ""), None),
    "group_operation": (GROUPED_EFFECT, 42),
    "group_operation_whole": (GROUPED_EFFECT.replace("    reset(),", "").replace("#Request.ask", "#Request"), 42),
    "group_operation_same_name": ("effect enum Other { ask(value: i32) -> i32, } " + GROUPED_EFFECT.replace("Request.ask(x)", "Other.ask(x)"), None),
    "group_operation_async_peer": (GROUPED_EFFECT.replace("reset()", "async reset()"), 42),
    "group_operation_alias": ("use Request.ask as query; " + GROUPED_EFFECT.replace("Request.ask", "query"), 42),
    "group_operation_wrong": (GROUPED_EFFECT.replace("Request.ask(x)", "Request.reset(x)"), None),
    "group_operation_payload": (GROUPED_EFFECT.replace("Request.ask(value)", "Request.ask(true)"), None),
    "direct_effect_return": (RETURN_EFFECT, 42),
    "direct_effect_return_forward": (RETURN_EFFECT.replace("fn main", "fn relay(x: i32) -> #ask i32 { produce(x)# + 1 } fn main").replace("produce(21)", "relay(21)"), 42),
    "direct_effect_return_branch": (RETURN_EFFECT.replace("produce(21)", "if true { produce(21)").replace(" + 3", " + 3 } else { 0 }"), 42),
    "direct_effect_plain": (DIRECT_EFFECT.replace("inline effect", "effect"), 42),
    "direct_effect_twice": (DIRECT_EFFECT.replace("inline effect", "effect").replace("produce(21)", "produce(10)# { ask(x) => x + x, } + produce(11)"), 42),
    "direct_effect_inline": (DIRECT_EFFECT.replace("fn produce", "inline fn produce"), 42),
    "direct_effect_row": (DIRECT_EFFECT.replace("#ask", "#[ask]"), 42),
    "direct_effect_generic": (DIRECT_EFFECT.replace("i32) -> i32;", "T) -> T where T;").replace("#ask", "#ask<i32>"), 42),
    "direct_effect_generic_caller": (DIRECT_EFFECT.replace("i32) -> i32;", "T) -> T where T;").replace("value: i32) -> #ask i32", "value: T) -> #ask<T> T where T"), 42),
    "direct_effect_forward": (DIRECT_EFFECT.replace("fn main", "fn relay(x: i32) -> #ask i32 { produce(x)# } fn main").replace("produce(21)", "relay(21)"), 42),
    "direct_effect_multiple": (DIRECT_EFFECT.replace("ask(value)#", "ask(value)# + ask(value)#").replace("x + x", "x"), 42),
    "direct_effect_branch": (DIRECT_EFFECT.replace("ask(value)#", "if value == 21 { ask(value)# } else { 0 }"), 42),
    "direct_effect_call": ("fn plus(x: i32) -> i32 { x + x } " + DIRECT_EFFECT.replace("x + x", "plus(x)"), 42),
    "direct_effect_missing": (DIRECT_EFFECT.replace("#ask ", ""), None),
    "direct_effect_response": (DIRECT_EFFECT.replace("x + x", "true"), None),
    "direct_effect_no_arm": (DIRECT_EFFECT[:DIRECT_EFFECT.index("produce(21)")] + "produce(21)# }", None),
    "direct_effect_other": ("effect other(n: i32) -> i32; " + DIRECT_EFFECT.replace("ask(x)", "other(x)"), None),
    "direct_effect_void": ("effect log(x: i32); fn send() -> #log void { log(1)#; } fn main() -> i32 { send()# { log(x) => {}, } 42 }", 42),
    "direct_effect_zero": ("effect ask() -> i32; fn read() -> #ask i32 { ask()# } fn main() -> i32 { read()# { ask() => 42, } }", 42),
    "local_effect": (LOCAL_EFFECT, 42),
    "local_effect_generic": (LOCAL_EFFECT.replace("value: i32) -> i32;", "value: T) -> T where T;"), 42),
    "local_effect_response": (LOCAL_EFFECT.replace("x + x", "false"), None),
    "local_effect_input": (LOCAL_EFFECT.replace("ask(21)", "ask(true)"), None),
    "local_effect_wrong": ("effect other(x: i32) -> i32; " + LOCAL_EFFECT.replace("ask(x)", "other(x)"), None),
    "local_effect_once": ("fn step(p: *i32) -> i32 { p.* = p.* + 1; p.* } " + LOCAL_EFFECT.replace("ask(21)", "let n = 20; ask(step(n.ref))"), 42),
    "inline_function": ("inline fn twice(n: i32) -> i32 { n + n } fn main() -> i32 { twice(21) }", 42),
    "inline_recursive": ("inline fn count(n: i32) -> i32 { if n == 0 { 42 } else { count(n - 1) } } fn main() -> i32 { count(5) }", 42),
    "inline_pointer": ("pure inline fn twice(n: i32) -> i32 { n + n } fn main() -> i32 { let f = twice; f(21) }", 42),
    "inline_signature": ("inline fn twice(n: i32) -> bool { n + n } fn main() -> i32 { 42 }", None),
    "context_call": (CONTEXT_CALL, 42),
    "context_unbound": (CONTEXT_CALL.replace("%c fn", "%missing fn"), None),
    "context_domain": (CONTEXT_CALL.replace("Type.vars.Closure", "Type"), None),
    "context_shared": (CONTEXT_CALL.replace("f: %c", "g: %c fn(i32) -> i32, f: %c").replace("f(x)", "f(g(x))").replace("add, 41", "add, add, 40"), 42),
    "context_wrong_signature": (CONTEXT_CALL.replace("%c fn(i32)", "%c fn(bool)"), None),
    "context_forward": (CONTEXT_CALL.replace("fn main", "fn relay(g: %d fn(i32) -> i32, x: i32) -> i32 where d: Type.vars.Closure { apply(g, x) }\nfn main").replace("apply(add,", "relay(add,"), 42),
    "selected_view": (SELECTED_VIEW, 42),
    "selected_view_unknown": (SELECTED_VIEW.replace(".region(self.inner)", ".other(self.inner)"), None),
    "selected_view_wrong_input": (SELECTED_VIEW.replace("region(self.inner)", "region(self)"), None),
    "selected_view_no_bound": (SELECTED_VIEW.replace("T :- State", "T"), None),
    "enum_spec": (ENUM_SPEC, 42),
    "enum_spec_missing": (ENUM_SPEC.replace(".right(_, b) => b.field(),", ""), None),
    "enum_spec_field": (ENUM_SPEC.replace("b.field()", "b.unknown()"), None),
    "enum_spec_binding": (ENUM_SPEC.replace("b.field()", "a.field()"), None),
    "enum_spec_arity": (ENUM_SPEC.replace("right(_, b)", "right(b)"), None),
    "enum_spec_empty": (ENUM_SPEC.replace("b.field()", "empty_view()"), 42),
    "value_spec": (VALUE_SPEC, 42),
    "value_spec_mismatch": (VALUE_SPEC.replace("region(self) -> MemoryView;", "region(*self) -> MemoryView;"), None),
    "value_spec_unknown": (VALUE_SPEC.replace("self.inner.field()", "self.inner.wrong()"), None),
    "value_spec_field": (VALUE_SPEC.replace("self.inner.field()", "self.inner'cell"), 42),
    "grouped_view": (MULTI_VIEW.replace("&a &b", "&(a, b)"), 42),
    "grouped_view_fields": (SIBLING_VIEWS.replace("&p.a &p.b", "&(p.a, p.b)"), 42),
    "grouped_view_bad": (SIBLING_VIEWS.replace("&p.a &p.b", "&(p.a, p.c)"), None),
    "grouped_view_unknown": (MULTI_VIEW.replace("&a &b", "&(a, c)"), None),
    "grouped_view_union": (LOADED_VIEWS.replace("pub fn choose", "impl Pair { spec fn region(*self) -> MemoryView { union_view(self.a.*, self.b.*) } } pub fn choose").replace("&(p.a.*, p.b.*)", "&p.region()"), 42),
    "grouped_view_loaded": (LOADED_VIEWS, 42),
    "multi_view": (MULTI_VIEW, 42),
    "multi_view_siblings": (SIBLING_VIEWS, 42),
    "multi_view_bad_field": (SIBLING_VIEWS.replace("else { p.b }", "else { p.c }"), None),
    "multi_view_missing": (MULTI_VIEW.replace("&a &b", "&a"), None),
    "multi_view_unknown": (MULTI_VIEW.replace("&a &b", "&a &c"), None),
    "multi_view_forward": (MULTI_VIEW + "pub fn relay(a: *i32, b: *i32) -> &b &a *i32 { choose(a, b, false) }", 42),
    "multi_view_lost": (MULTI_VIEW + "pub fn relay(a: *i32, b: *i32) -> &a *i32 { choose(a, b, false) }", None),
    "projected_bound": (PROJECTED, 42),
    "projected_shadow": (PROJECTED + "impl Entry { fn read(self) -> i32 { 1 } }", 42),
    "projected_forward": (PROJECTED.replace("fn main", "fn relay(p: B) -> i32 where B :- Source, requires B.Item :- Read { fetch(p) }\nfn main").replace("fetch(Data", "relay(Data"), 42),
    "projected_missing": (PROJECTED.replace(", requires A.Item :- Read", ""), None),
    "projected_wrong_receiver": (PROJECTED.replace("p.get().read()", "p.read()"), None),
    "projected_unsatisfied": (PROJECTED.replace("impl Read for Entry { fn read(self) -> i32 { self.n } }", ""), None),
    "assoc_type_basic": (ASSOC, 42),
    "assoc_type_generic": (ASSOC_GENERIC, 42),
    "assoc_type_default": (ASSOC_DEFAULT, 42),
    "assoc_type_override": (ASSOC.replace("Item: Type;", "Item: Type = bool;"), 42),
    "assoc_type_impl_self": (ASSOC.replace("get(*self) -> i32", "get(*self) -> Self.Item"), 42),
    "assoc_type_missing": (ASSOC.replace("assoc Item: Type = i32;", ""), None),
    "assoc_type_cycle": (ASSOC.replace("Item: Type = i32", "Item: Type = Self.Item"), None),
    "assoc_type_invalid": (ASSOC.replace("Item: Type = i32", "Item: Type = bool"), None),
    "assoc_type_no_member": (ASSOC.replace("A.Item", "A.Other"), None),
    "assoc_type_ambiguous": (ASSOC.replace("A :- Source", "A :- Source + Other") + "trait Other { assoc Item: Type; } impl Other for Data { assoc Item: Type = bool; }", None),
    "assoc_type_two_traits": (ASSOC + "trait Other { assoc Item: Type; } impl Other for Data { assoc Item: Type = bool; }", 42),
    "spec_pointer_read": (SPEC_POINTER, 42),
    "spec_pointer_sibling": (SPEC_POINTER.replace("self.n.*", "self.m.*"), None),
    "spec_pointer_result": (SPEC_POINTER.replace("&p *i32", "&p *bool"), None),
    "spec_pointer_as_cell": (SPEC_POINTER.replace("'refcell", ""), 42),
    "spec_pointer_as_cell_generic": (SPEC_GENERIC.replace("'refcell", ""), 42),
    "spec_pointer_as_cell_sibling": (SPEC_POINTER.replace("'refcell", "").replace("self.n.*", "self.m.*"), None),
    "spec_pointer_as_cell_scalar": (SPEC_POINTER.replace("'refcell", "").replace("&p *i32 { p.n }", "i32 { 2 }"), None),
    "effect_path_builtin": (SPEC_POINTER.replace("outcomes read", "outcomes builtin.read"), 42),
    "effect_path_prelude": (SPEC_POINTER.replace("outcomes read", "outcomes builtin.prelude.read"), 42),
    "effect_path_alias": ("use builtin.read as inspect; " + SPEC_POINTER.replace("outcomes read", "outcomes inspect"), 42),
    "effect_path_reexport": ("mod api { pub use builtin.modify as access; } " + SPEC_POINTER.replace("outcomes read", "outcomes api.access"), 42),
    "effect_path_write": (SPEC_POINTER.replace("outcomes read", "outcomes builtin.write"), None),
    "effect_path_wrong_root": (SPEC_POINTER.replace("outcomes read", "outcomes wrong.read"), None),
    "effect_path_wrong_member": (SPEC_POINTER.replace("outcomes read", "outcomes builtin.unknown"), None),
    "spec_pointer_argument": (SPEC_POINTER.replace("project(self)", "project(self.n)"), None),
    "spec_pointer_generic": (SPEC_GENERIC, 42),
    "spec_pointer_inferred": (SPEC_GENERIC.replace("project<i32>", "project"), 42),
    "spec_pointer_wrong_input": (SPEC_GENERIC.replace("project<i32>", "project<bool>"), None),
    "spec_pointer_runtime_helper": (SPEC_POINTER.replace("spec fn project", "fn project"), 42),
    "spec_pointer_runtime_call": (SPEC_POINTER.replace("d.get()", "project(d.ref).*"), None),
    "trait_region_generic": (TRAIT_REGION, 42),
    "trait_region_wrong": (TRAIT_REGION.replace("self.n.*", "self.m.*"), None),
    "trait_region_write": (TRAIT_REGION.replace("{ self.n.* }", "{ self.n.* = 2; self.n.* }"), None),
    "trait_region_union": (TRAIT_UNION.replace("self.n.*", "self.m.*"), 7),
    "trait_region_union_wrong": (TRAIT_UNION.replace("self.n.*", "self.z.*"), None),
    "trait_region_empty": (TRAIT_REGION.replace("self.n'refcell", "empty_view()"), None),
    "trait_access_rename": (TRAIT_RENAME, 42),
    "trait_access_rename_read": (TRAIT_RENAME.replace("self.n.*", "dst.*"), None),
    "trait_access_rename_write": (TRAIT_RENAME.replace("dst.* = 1", "self.n.* = 1"), None),
    "trait_access_rename_empty": (TRAIT_RENAME.replace("read(self) and write(other)", "empty_effect()").replace("dst.* = 1; ", ""), None),
    "trait_access_generic": (TRAIT_ACCESS, 42),
    "trait_access_write": (TRAIT_ACCESS.replace("{ self.n.* }", "{ self.n.* = 2; self.n.* }"), None),
    "trait_access_caller": (TRAIT_ACCESS.replace("read(p)", "write(p)"), None),
    "trait_access_empty": (TRAIT_ACCESS.replace("read(self)", "empty_effect()"), None),
    "trait_view_explicit": (TRAIT_VIEW, 42),
    "trait_view_extra": (TRAIT_VIEW.replace("p.n.*", "p.m.*"), None),
    "trait_view_required": (TRAIT_VIEW.replace("MemoryView { self }", "MemoryView;"), 42),
    "trait_view_missing": (DEFAULT_VIEW.replace("MemoryView { self }", "MemoryView;"), None),
    "trait_view_default": (DEFAULT_VIEW, 42),
    "trait_view_unknown": (TRAIT_VIEW.replace(".region(p)", ".other(p)"), None),
    "trait_view_bound": (ABSTRACT_VIEW, 42),
    "trait_view_unbound": (ABSTRACT_VIEW.replace("requires A :- State,", ""), None),
    "quote_effect_mixed": (CONST_POINTER + quote_effect("write(b)", "set<b>();", SET_QUOTE).replace("relay<x.ref, y.ref>", "relay<P, y.ref>"), 17),
    "quote_effect_mixed_wrong": (CONST_POINTER + quote_effect("write(b)", "set<b>();", SET_QUOTE).replace("relay<x.ref, y.ref>", "relay<x.ref, P>"), None),
    "quote_effect_write": (quote_effect("write(b)"), 17),
    "quote_effect_wrong": (quote_effect("write(a)"), None),
    "quote_effect_read": (quote_effect("write(b) and read(a)", "b.* = a.* + 16;"), 17),
    "quote_effect_forward": (quote_effect("write(b)", "set<b>();", SET_QUOTE), 17),
    "quote_effect_forward_wrong": (quote_effect("write(a)", "set<b>();", SET_QUOTE), None),
    "quote_effect_unknown": (quote_effect("write(c)"), None),
    "spec_view_read": (SPEC_VIEW, 42),
    "spec_view_sibling": (SPEC_VIEW.replace("self.n.*", "self.m.*"), None),
    "spec_view_bad_field": (SPEC_VIEW.replace("self.n'refcell", "self.z'refcell"), None),
    "spec_view_runtime": (SPEC_VIEW.replace("a.get()", "let _ = a.value_view(); a.get()"), None),
    "spec_view_direct": (SPEC_VIEW.replace("read(self.value_view())", "read(self.n'refcell)"), 42),
    "spec_view_nested": (field_read("read(p.b.value_view())", helper="impl Leaf { pub spec fn value_view(*self) -> MemoryView { self.n'refcell } } "), 42),
    "write_const_callback": (CONST_POINTER + "fn set(p: *i32) { p.* = 17; } fn main() -> i32 { let f = set; f(P); P.* }", None),
    "write_const_unsafe_read": (CONST_POINTER + "unsafe fn get(p: *i32) -> i32 = p.*; fn main() -> i32 { let f = get; unsafe { f(P) } }", 42),
    "write_const_direct": (CONST_POINTER + "fn main() -> i32 { P.* = 17; P.* }", None),
    "write_const_alias": (CONST_POINTER + "fn main() -> i32 { let p = P; p.* = 17; P.* }", None),
    "write_const_argument": (CONST_POINTER + "fn set(p: *i32) { p.* = 17; } fn main() -> i32 { set(P); P.* }", None),
    "write_const_return": (CONST_POINTER + "fn addr() -> *i32 = P; fn main() -> i32 { addr().* = 17; P.* }", None),
    "write_const_quote": (CONST_POINTER + SET_QUOTE + "fn main() -> i32 { set<P>(); P.* }", None),
    "write_const_relay": (CONST_POINTER + RELAY_SET + "fn main() -> i32 { let x = 0; relay<x.ref, P>(); P.* }", None),
    "write_const_other": (CONST_POINTER + RELAY_SET + "fn main() -> i32 { let x = 0; relay<P, x.ref>(); x }", 17),
    "write_ptr_field": (field_write("write(p.b.n)"), 42),
    "write_ptr_readonly": (field_write("read(p.b.n)"), None),
    "write_ptr_sibling": (field_write("write(p.b.m)"), None),
    "write_ptr_modify": (field_write("modify(p.b)", "p.b.n.* = p.b.n.* + 2;"), 42),
    "write_ptr_missing_read": (field_write("write(p.b)", "p.b.n.* = p.b.n.* + 2;"), None),
    "write_ptr_forward": (field_write("write(p.b.n)", "put_n(p.b);", PUT_N), 42),
    "write_ptr_wrong": (field_write("write(p.a)", "put_n(p.b);", PUT_N), None),
    "write_ptr_local": ("fn main() -> i32 { let n = 1; n.ref.* = 42; n }", 42),
    "write_ptr_type": ("fn main() -> i32 { let n = 1; n.ref.* = true; n }", None),
    "write_ptr_pure": ("pure fn set(p: *i32) { p.* = 42; } fn main() -> i32 = 0;", None),
    "field_read_direct": (field_read("read(p.b.n)"), 42),
    "field_read_parent": (field_read("read(p.b)"), 42),
    "field_read_peer": (field_read("read(p.a.n)"), None),
    "field_read_wrong": (field_read("write(p.b) and read(p.b.m)"), None),
    "field_read_both": (field_read("read(p.a.n, p.b.n)", "p.b.n.* + p.a.n.*"), 43),
    "field_read_public": (field_read("read(p.b.n)", "get_n(p.b)", GET_N), 42),
    "field_read_public_wrong": (field_read("read(p.a.n)", "get_n(p.b)", GET_N), None),
    "field_read_private": (field_read("read(p.b.n)", "get_n(p.b)", "fn get_n(x: *Leaf) -> i32 = x.n.*; "), 42),
    "return_root_wrong": ("pub fn pick(p: *i32, q: *i32) -> &p *i32 = q; fn main() -> i32 = 0;", None),
    "return_root_missing": ("pub fn pick(p: *i32) -> *i32 = p; fn main() -> i32 = 0;", None),
    "return_path_direct": (projected("p.b.n", "p.b.n"), 42),
    "return_path_parent": (projected("p.b", "p.b.n"), 42),
    "return_path_sibling": (projected("p.b.m", "p.b.n"), None),
    "return_path_call": (projected("p.b.n", "point(p.b)", "pub fn point(p: *Leaf) -> &p.n *i32 = p.n; "), 42),
    "return_path_call_wrong": (projected("p.a.n", "point(p.b)", "pub fn point(p: *Leaf) -> &p.n *i32 = p.n; "), None),
    "return_path_private": (projected("p.b.n", "point(p.b)", "fn point(p: *Leaf) -> *i32 = p.n; "), 42),
    "return_path_private_wrong": (projected("p.b.m", "point(p.b)", "fn point(p: *Leaf) -> *i32 = p.n; "), None),
    "outcome_public_modify": (effect_case("read(p)", "inspect(p)", PUBLIC_READ.replace("read(a)", "modify(a)")), None),
    "outcome_private_modify": (effect_case("read(p)", "inspect(p)", PUBLIC_READ.replace("pub ", "").replace("read(a)", "modify(a)")), 42),
    "outcome_constant": (effect_case("write(q)", "P.*", "const N: i32 = 42; const P: *i32 = N.ref; "), 42),
    "outcome_read": (effect_case("read(p)"), 42),
    "outcome_modify": (effect_case("modify(p) and write(q) and system()"), 42),
    "outcome_peer": (effect_case("read(q)"), None),
    "outcome_write": (effect_case("write(p)"), None),
    "external_read": (effect_case("read(.external)"), 42),
    "external_write": (effect_case("write(.external)", "p.* = 40; 42"), 42),
    "external_modify": (effect_case("modify(.external)", "p.* = 42; p.*"), 42),
    "external_read_only": (effect_case("read(.external)", "p.* = 42; p.*"), None),
    "external_write_only": (effect_case("write(.external)"), None),
    "external_forward": (effect_case("read(.external)", "inspect(p)", PUBLIC_READ), 42),
    "external_heap_call": (effect_case("read(.external)", "inspect()", "pub fn inspect() -> i32 where outcomes read(.heap) { 42 } "), 42),
    "external_system": (effect_case("modify(.external) and kill(.external)", "inspect()", "pub fn inspect() -> i32 where outcomes system() { 42 } "), None),
    "external_narrow": (effect_case("read(.heap)", "inspect()", "pub fn inspect() -> i32 where outcomes read(.external) { 42 } "), None),
    "outcome_heap": (effect_case("read(.heap)"), None),
    "outcome_missing": (effect_case("read(z)"), None),
    "outcome_swap": (effect_case("read(p)", "second(q, p)", SWAP_READ), 42),
    "outcome_swap_wrong": (effect_case("read(q)", "second(q, p)", SWAP_READ), None),
    "outcome_cycle": (effect_case("read(p)", "walk(p, 3)", REC_READ), 42),
    "outcome_boundary": (effect_case("read(p)", "inspect(p)", PUBLIC_READ), 42),
    "outcome_boundary_wrong": (effect_case("read(p)", "inspect(q)", PUBLIC_READ), None),
    "ctcall_signed": (SIZE + "fn read(x: Mark<size(-128)>) -> i32 = x.x; fn main() -> i32 = read(Mark<-128> { x: 42 });", 42),
    "ctcall_range": (SIZE + "fn read(x: Mark<size(128)>) -> i32 = x.x; fn main() -> i32 = 42;", None),
    "ctcall_nested": (IDENTITY + "fn read(x: Identity(Identity(i32))) -> Identity(i32) = x; fn main() -> i32 = read(42);", 42),
    "ctcall_wrap": (CELL + "pure comptime fn Wrap(t: Type) -> Type { Cell<t> } fn read(c: Wrap(i32)) -> i32 = c.value; fn main() -> i32 = read(Cell<i32> { value: 42 });", 42),
    "ctcall_zero": ("pure comptime fn Answer() -> Type { i32 } fn read() -> Answer() = 42; fn main() -> i32 = read();", 42),
    "ctcall_forward": (IDENTITY + "pure comptime fn Forward(t: Type) -> Type { let u = Identity(t); u } fn read() -> Forward(i32) = 42; fn main() -> i32 = read();", 42),
    "ctcall_missing": (IDENTITY + "fn read() -> Identity() = 42; fn main() -> i32 = read();", None),
    "ctcall_wrong": (IDENTITY + "fn read() -> Identity(false) = 42; fn main() -> i32 = read();", None),
    "ctcall_invalid": (CELL + "pure comptime fn Wrap(t: Type) -> Type { Cell<t, t> } fn main() -> i32 = 42;", None),
    "associated_alias_default": ("""struct Owner {
    const STORAGE: Owner = Owner { amount: 40 }
    pub const default: *Owner = STORAGE.ref;
    amount: i32,
}
typealias Provider = Owner;
struct Ticket where quote .p: lift *Owner = Provider.default { n: i32 }
impl Ticket<p> where quote p: lift *Owner {
    fn get(self) -> i32 = p.amount.* + self.n;
}
fn main() -> i32 {
    let x = Ticket { n: 2 }
    x.get()
}
""", 42),
    "record_storage": ("""struct Values {
    const N: Values = Values { n: 42 }
    pub const ptr: *Values = N.ref;
    n: i32,
}
fn main() -> i32 = Values.ptr.n.*;
""", 42),
    "record_zero": ("struct Z { const G: Z = Z {} pub const ptr: *Z = G.ref; } fn read(z: *Z) -> i32 = 42; fn main() -> i32 = read(Z.ptr);", 42),
    "record_order": ("struct Pair { a: i32, b: i32 } const N: Pair = Pair { b: 2, a: 44 } const P: *Pair = N.ref; fn main() -> i32 = P.a.* - P.b.*;", 42),
    "record_nested": ("struct Count { n: i32 } struct Boxed { x: Count } const N: Boxed = Boxed { x: Count { n: 42 } } const P: *Boxed = N.ref; fn main() -> i32 = P.x.n.*;", 42),
    "record_value": ("struct Count { n: i32 } const N: Count = Count { n: 42 } fn main() -> i32 = N.n;", 42),
    "record_wrong": ("struct Count { n: i32 } const N: Count = Count { n: true } fn main() -> i32 = N.n;", None),
    "record_missing": ("struct Count { n: i32 } const N: Count = Count {} fn main() -> i32 = N.n;", None),
    "associated_read": (STORAGE + "fn main() -> i32 = Values.ptr.*;", 42),
    "associated_alias": (STORAGE + "typealias Other = Values; fn main() -> i32 = Other.ptr.*;", 42),
    "associated_default": (STORAGE + """struct Key where quote .p: lift *i32 = Values.ptr {}
impl Key<p> where quote p: lift *i32 {
    fn get(self) -> i32 = p.*;
}
fn main() -> i32 { let k = Key {} k.get() }
""", 42),
    "associated_distinct": (STORAGE + "struct Other { const N: i32 = 2; pub const ptr: *i32 = N.ref; } fn main() -> i32 = Values.ptr.* + Other.ptr.* - 2;", 42),
    "associated_scope": (STORAGE + "fn main() -> i32 = N;", None),
    "associated_shadow": (STORAGE + "const N: i32 = 2; fn main() -> i32 = Values.ptr.*;", 42),
    "global_quote_default": (GLOBAL_QUOTE + "fn main() -> i32 { let x = Ticket { n: 2 } x.get() }", 42),
    "global_quote_override": (GLOBAL_QUOTE + "fn main() -> i32 { let a = 20; let x = Ticket<.p = a.ref> { n: 2 } let y = Ticket { n: 0 } x.get() + y.get() - 20 }", 42),
    "global_quote_explicit": (GLOBAL_QUOTE + "fn main() -> i32 { let x = Ticket<.p = P> { n: 2 } x.get() }", 42),
    "global_quote_parameter": ("const N: i32 = 42; const P: *i32 = N.ref; fn get() -> i32 where quote p: lift *i32 = p.*; fn main() -> i32 = get<P>();", 42),
    "global_quote_fallback": ("const N: i32 = 42; const P: *i32 = N.ref; fn get() -> i32 where quote .p: lift *i32 = P { p.* } fn main() -> i32 = get();", 42),
    "global_quote_relay": ("const N: i32 = 42; const P: *i32 = N.ref; fn get() -> i32 where quote p: lift *i32 = p.*; fn relay() -> i32 where quote q: lift *i32 = get<q>(); fn main() -> i32 = relay<P>();", 42),
    "clause_fallback_value": ("fn ret() -> i32 where .n: i32 = 42 { n } fn main() -> i32 = ret();", 42),
    "clause_fallback_type": ("fn ret(x: T) -> T where .T: Type = i32 { x } fn main() -> i32 = ret(42);", 42),
    "clause_fallback_prefix": ("fn pick() -> i32 where n: i32, .m: i32 = n { m } fn main() -> i32 = pick<42>();", 42),
    "global_quote_alias": (GLOBAL_QUOTE + "const Q: *i32 = N.ref; fn main() -> i32 { let x: Ticket<.p = P> = Ticket<.p = Q> { n: 2 } x.get() }", 42),
    "global_quote_wrong": (GLOBAL_QUOTE + "const M: i32 = 40; const Q: *i32 = M.ref; fn main() -> i32 { let x: Ticket<.p = P> = Ticket<.p = Q> { n: 2 } x.get() }", None),
    "global_pointer": ("const N: i32 = 42; const P: *i32 = N.ref; fn read() -> *i32 = P; fn main() -> i32 = read().*;", 42),
    "global_forward": ("const P: *i32 = N.ref; const N: i32 = 21; fn read() -> i32 = P.*; fn main() -> i32 = read() + P.*;", 42),
    "global_unreferenced": ("const N: i32 = 21; const P: *i32 = N.ref; fn main() -> i32 = N + N;", 42),
    "global_typed": ("const B: bool = true; const P: *bool = B.ref; const V: u16 = 42u16; fn main() -> i32 = if P.* { V.as(i32) } else { 0 };", 42),
    "global_mismatch": ("const N: i32 = 42; const P: *u32 = N.ref; fn main() -> i32 = P.*.as(i32);", None),
    "default_variant": ("enum Mode { read, write } fn pick(.mode: Mode = .read) -> i32 { mode match { .read => 40, .write => 2 } } fn main() -> i32 = pick() + pick(.mode = .write);", 42),
    "default_variant_invalid": ("enum Mode { read, write } fn pick(.mode: Mode = .invalid) -> i32 = 42; fn main() -> i32 = pick(.mode = .read);", None),
    "quote_record": (TICKET + "fn main() -> i32 { let a = Owner { n: 40 } let b = Ticket<a.ref> { bias: 2 } b.get() }", 42),
    "quote_distinct": (TICKET + "fn main() -> i32 { let a = Owner { n: 30 } let b = Owner { n: 9 } let x = Ticket<a.ref> { bias: 1 } let y = Ticket<b.ref> { bias: 2 } x.get() + y.get() }", 42),
    "quote_wrong_owner": (TICKET + "fn main() -> i32 { let a = Owner { n: 30 } let b = Owner { n: 9 } let x: Ticket<a.ref> = Ticket<b.ref> { bias: 1 } x.get() }", None),
    "quote_wrong_carrier": (TICKET + "fn main() -> i32 { let a = 42; let x = Ticket<a.ref> { bias: 1 } x.get() }", None),
    "quote_forward": ("fn get() -> i32 where quote p: lift *i32 = p.*; fn read() -> i32 where quote q: lift *i32 = get<q>(); fn main() -> i32 { let a = 42; read<a.ref>() }", 42),
    "quote_snapshot": ("fn get() -> i32 where quote p: lift *i32 = p.*; fn main() -> i32 { let x = 42; let y = x.ref; get<y>() }", 42),
    "quote_unstable": ("fn get() -> i32 where quote p: lift *i32 = p.*; fn main() -> i32 { let x = 42; var y = x.ref; get<y>() }", None),
    "quote_address": ('fn get() -> i32 where quote p: lift *i32 = p.*; fn main() -> i32 { let x = 42; get<x.ref>() }', 42),
    "quote_dependent": ('struct Owner { n: i32 } fn get() -> i32 where A, quote p: lift *A = 42; fn main() -> i32 { let x = Owner { n: 2 }; get<Owner, x.ref>() }', 42),
    "quote_shared": ('fn get() -> i32 where quote p: lift *i32, quote q: lift *i32 = p.* + q.*; fn main() -> i32 { let x = 21; get<x.ref, x.ref>() }', 42),
    "quote_separate": ('fn get() -> i32 where quote p: lift *i32, quote q: lift *i32 = p.* + q.*; fn main() -> i32 { let x = 21; let y = 21; get<x.ref, y.ref>() }', 42),

    "formation_forward": (TAGGED_CELL + "fn read(c: Cell<U>) -> U where U :- Tag = c.x; fn main() -> i32 = read(Cell<Leaf> { x: Leaf { n: 42 } }).n; impl Tag for Leaf {}", 42),
    "formation_default": (TAGGED_CELL.replace("where T,", "where .T: Type = Leaf,") + "impl Tag for Leaf {} fn main() -> i32 { let c = Cell { x: Leaf { n: 42 } } c.x.n }", 42),
    "formation_invalid": (TAGGED_CELL + "fn main() -> i32 { let c = Cell<i32> { x: 42 } c.x }", None),
    "formation_signature": (TAGGED_CELL + "fn read(c: Cell<i32>) -> i32 = c.x; fn main() -> i32 = 42;", None),
    "formation_alias": (TAGGED_CELL + "typealias Bad = Cell<i32>; fn main() -> i32 = 42;", None),
    "formation_field": (TAGGED_CELL + "struct Bad { c: Cell<i32> } fn main() -> i32 = 42;", None),
    "unsafe_impl": ("unsafe " + reader("fn get(*self) -> i32 = self.n.*;").replace("impl Read", "unsafe impl Read"), 42),
    "unsafe_impl_missing": ("unsafe " + reader("fn get(*self) -> i32 = self.n.*;"), None),
    "unsafe_impl_excess": (reader("fn get(*self) -> i32 = self.n.*;").replace("impl Read", "unsafe impl Read"), None),
    "unsafe_impl_body": (RAW + "unsafe " + reader("fn get(*self) -> i32 = raw(self.n.*);").replace("impl Read", "unsafe impl Read"), None),
    "unsafe_impl_bound": ("unsafe trait Flag {} struct A {} unsafe impl Flag for A {} fn read(x: T) -> i32 where T :- Flag { 42 } fn main() -> i32 { read(A {}) }", 42),
    "unsafe_impl_derive": ("unsafe " + derived("unsafe derive Read for Count;", default=True), 42),
    "unsafe_impl_derive_missing": ("unsafe " + derived("derive Read.use(by_field) for Count;"), None),
    "unsafe_impl_derive_explicit": ("unsafe " + derived("unsafe derive Read.use(by_field) for Count;"), 42),
    "unsafe_block": (RAW + "fn main() -> i32 { unsafe { raw(40) } }", 42),
    "unsafe_direct": (RAW + "fn main() -> i32 = raw(40);", None),
    "unsafe_nested": (RAW + "unsafe fn pass() -> i32 = raw(40); fn main() -> i32 = unsafe { pass() };", 42),
    "unsafe_scope": (RAW + "fn main() -> i32 { let a = unsafe { raw(38) } raw(a) }", None),
    "unsafe_indirect": (RAW + "fn apply(f: unsafe fn(i32) -> i32) -> i32 = unsafe { f(40) }; fn main() -> i32 = apply(raw);", 42),
    "unsafe_indirect_call": (RAW + "fn main() -> i32 { let f = raw; f(40) }", None),
    "unsafe_signature": (RAW + "fn apply(f: fn(i32) -> i32) -> i32 = f(40); fn main() -> i32 = apply(raw);", None),
    "safe_to_unsafe": (PLUS + "fn apply(f: unsafe fn(i32) -> i32) -> i32 = unsafe { f(40) }; fn main() -> i32 = apply(plus);", 42),
    "unsafe_trait": (HAZARD + "impl Read for Count { unsafe fn get(self) -> i32 = self.x; } fn main() -> i32 { let c = Count { x: 42 } unsafe { c.get() } }", 42),
    "unsafe_trait_mismatch": (HAZARD + "impl Read for Count { fn get(self) -> i32 = self.x; } fn main() -> i32 = 42;", None),
    "unsafe_bound": (HAZARD + "fn read(x: T) -> i32 where T :- Read = x.get(); fn main() -> i32 = 42;", None),
    "unsafe_type_error": (RAW + "fn main() -> i32 = unsafe { raw(false) };", None),
    "nested_stricter": ("trait Read {} " + PICK + "struct Tag {} impl Pick for Tag { fn pick(self, x: T) -> T where T :- Read = x; } fn main() -> i32 = 42;", None),
    "nested_weaker": ("trait Read {} " + PICK.replace("where A;", "where A :- Read;") + "struct Tag {} impl Pick for Tag { fn pick(self, x: T) -> T where T = x; } fn main() -> i32 = 42;", 42),
    "nested_same_bound": ("trait Read {} " + PICK.replace("where A;", "where A :- Read;") + "struct Tag {} impl Pick for Tag { fn pick(self, x: T) -> T where T :- Read = x; } fn main() -> i32 = 42;", 42),
    "nested_inherent": (CELL + "impl Cell<T> where T { fn pick(self, x: U) -> U where U = x; } " + PICK_MAIN, 42),
    "nested_trait": (PICK_CELL + PICK_MAIN, 42),
    "nested_concrete": (PICK + "struct Tag {} impl Pick for Tag { fn pick(self, x: T) -> T where T = x; } fn main() -> i32 { let t = Tag {} t.pick(42) }", 42),
    "nested_forward": (PICK_CELL + "fn apply(c: T) -> i32 where T :- Pick = c.pick(42); fn main() -> i32 = apply(Cell<bool> { value: true });", 42),
    "nested_bound": (G_READ + G_LEAF + "impl Cell<T> where T { fn pick(self, x: U) -> i32 where U :- Read = x.get(); } fn main() -> i32 { let t = Cell<bool> { value: true } t.pick(Leaf { x: 42 }) }", 42),
    "nested_outer": (G_READ + G_LEAF + "impl Cell<T> where T :- Read { fn pick(self, x: U) -> i32 where U = self.value.get(); } fn main() -> i32 { let c = Cell<Leaf> { value: Leaf { x: 42 } } c.pick(true) }", 42),
    "nested_bad": (PICK + CELL + "impl Pick for Cell<T> where T { fn pick(self, x: U) -> T where U = self.value; } fn main() -> i32 = 42;", None),
    "nested_mismatch": (PICK + "struct Tag {} impl Pick for Tag { fn pick(self, x: i32) -> i32 = x; } fn main() -> i32 = 42;", None),
    "generic_trait_cross": (PAIR_HEAD + "impl Kind for Pair<T, i32> where T {} impl Kind for Pair<bool, U> where U {} fn main() -> i32 = 42;", None),
    "generic_trait_disjoint": (PAIR_HEAD + "impl Kind for Pair<T, i32> where T {} impl Kind for Pair<U, bool> where U {} fn main() -> i32 = 42;", 42),
    "generic_trait_shared": (PAIR_HEAD + "impl Kind for Pair<T, T> where T {} impl Kind for Pair<A, B> where A, B {} fn main() -> i32 = 42;", None),
    "generic_trait_deeper": (G_READ + G_BASE + "impl Read for Cell<Cell<T>> where T { fn get(self) -> i32 = 42; } fn main() -> i32 { let c = Cell<Cell<i32>> { value: Cell<i32> { value: 0 } } c.get() }", 42),
    "generic_trait": (G_READ + G_BASE + G_MAIN, 3),
    "generic_trait_specific": (G_READ + G_BASE + G_SPEC + G_MAIN, 42),
    "generic_trait_reversed": (G_READ + G_SPEC + G_BASE + G_MAIN, 42),
    "generic_trait_overlap": (G_READ + G_BASE + G_BASE.replace("<T> where T", "<U> where U") + G_MAIN, None),
    "generic_trait_bound": (G_READ + G_LEAF + G_RECUR + "fn read(x: U) -> i32 where U :- Read = x.get(); fn main() -> i32 = read(Cell<Cell<Leaf>> { value: Cell<Leaf> { value: Leaf { x: 42 } } });", 42),
    "generic_trait_missing": (G_READ + G_RECUR + G_MAIN, None),
    "generic_trait_bad": (G_READ + "impl Read for Cell<T> where T { fn get(self) -> bool = false; } fn main() -> i32 = 42;", None),
    "generic_trait_empty": (G_READ + "impl Read for Cell<T> where T {} fn main() -> i32 = 42;", None),
    "generic_trait_marker": (CELL + "trait Tag {} impl Tag for Cell<T> where T {} fn number(x: U) -> i32 where U :- Tag = 42; fn main() -> i32 = number(Cell<i32> { value: 0 });", 42),
    "pure_fn_unqualified": (PLUS + "pure fn main() -> i32 { let f = plus; f(40) }", None),
    "pure_fn_input": ("pure " + PLUS + "pure fn go(f: pure fn(i32) -> i32) -> i32 = f(40); fn main() -> i32 = go(plus);", 42),
    "pure_fn_weaken": ("pure " + PLUS + "fn go(f: fn(i32) -> i32) -> i32 = f(40); fn main() -> i32 = go(plus);", 42),
    "pure_fn_strengthen": (PLUS + "fn go(f: pure fn(i32) -> i32) -> i32 = f(40); fn main() -> i32 = go(plus);", None),
    "pure_local_fn": ("pure " + PLUS + "pure fn main() -> i32 { let f = plus; f(40) }", 42),
    "pure_multiple": ("fn read(p: *i32) -> i32 = p.*; fn other(p: *i32) -> i32 = 1; pure fn select(b: bool, p: *i32) -> i32 { let f = if b { read } else { other } f(p) } fn main() -> i32 = 42;", None),
    "pure_read": ("pure fn read(p: *i32) -> i32 = p.*; fn main() -> i32 { let n = 42; read(n.ref) }", None),
    "pure_unused": ("pure fn read(p: *i32) -> i32 = p.*; fn main() -> i32 = 42;", None),
    "pure_wrap": ("fn read(p: *i32) -> i32 = p.*; pure fn wrap(p: *i32) -> i32 = read(p); fn main() -> i32 { let n = 42; wrap(n.ref) }", None),
    "pure_private": ("pure fn main() -> i32 { let a = 42; let p = a.ref; p.* }", 42),
    "pure_callback": ("pure fn apply(f: fn() -> i32) -> i32 = f(); fn main() -> i32 = 42;", None),
    "pure_ordinary": ("fn id(n: i32) -> i32 = n; pure fn main() -> i32 = id(42);", 42),
    "pure_trait": ("trait Foo { pure fn get(self) -> i32; } struct Cell { v: i32 } impl Foo for Cell { fn get(self) -> i32 = self.v; } fn main() -> i32 = 42;", None),
    "pure_generic": (CELL + "impl Cell<T> where T { pub pure fn new(value: T) -> Self { Cell<T> { value: value } } pub pure fn take(self) -> T = self.value; } fn main() -> i32 = Cell<i32>.new(42).take();", 42),
    "pure_recursive": ("pure fn f(n: i32) -> i32 { if n == 0 { 42 } else { f(n - 1) } } fn main() -> i32 = f(2);", 42),
    "impl_get": (CELL_GET + "fn main() -> i32 { let c = Cell<i32> { value: 42 } c.get() }", 42),
    "impl_static": (CELL + "impl Cell<T> where T { fn new(x: T) -> Self = Cell<T> { value: x }; } fn main() -> i32 = Cell<i32>.new(42).value;", 42),
    "impl_repeated": (CELL_GET + "fn main() -> i32 { let b = Cell<bool> { value: true } let c = Cell<i32> { value: 42 } if b.get() { c.get() } else { 0 } }", 42),
    "impl_pair": ("struct Pair where A, B { a: A, b: B } impl Pair<X, Y> where X, Y { fn last(self) -> Y = self.b; } fn main() -> i32 { let p = Pair<bool, i32> { a: true, b: 42 } p.last() }", 42),
    "impl_value": ("struct Tag where N: i32 {} impl Tag<K> where K: i32 { fn get(self) -> i32 = K; } fn main() -> i32 { let c = Tag<42> {} c.get() }", 42),
    "impl_forward": (CELL_GET + "fn read(x: Cell<U>) -> U where U = x.get(); fn main() -> i32 = read(Cell<i32> { value: 42 });", 42),
    "impl_bound": ("trait Read { fn get(self) -> i32; } struct N { v: i32 } impl Read for N { fn get(self) -> i32 = self.v; } " + CELL + "impl Cell<T> where T :- Read { fn read(self) -> i32 = self.value.get(); } fn main() -> i32 { let c = Cell<N> { value: N { v: 42 } } c.read() }", 42),
    "impl_missing": ("trait Read { fn get(self) -> i32; } " + CELL + "impl Cell<T> where T :- Read { fn read(self) -> i32 = self.value.get(); } fn main() -> i32 { let c = Cell<i32> { value: 42 } c.read() }", None),
    "impl_bad_result": (CELL + "impl Cell<T> where T { fn read(self) -> bool = self.value; } fn main() -> i32 = 42;", None),
    "impl_bad_arg": (CELL + "impl Cell<T> where T { fn replace(self, x: T) -> T = x; } fn main() -> i32 { let c = Cell<i32> { value: 42 } c.replace(false) }", None),
    "callback": (PLUS + "fn apply(f: fn(i32) -> i32, n: i32) -> i32 = f(n); fn main() -> i32 = apply(plus, 40);", 42),
    "callback_local": (PLUS + "fn main() -> i32 { let f = plus; f(40) }", 42),
    "callback_result": (PLUS + "fn get() -> fn(i32) -> i32 = plus; fn main() -> i32 = get()(40);", 42),
    "callback_generic": (PLUS + "fn apply(f: fn(T) -> T, x: T) -> T where T = f(x); fn main() -> i32 = apply(plus, 40);", 42),
    "callback_void": ("fn sink(x: i32) {} fn apply(f: fn(i32)) { f(2); } fn main() -> i32 { apply(sink); 42 }", 42),
    "callback_nullary": ("fn answer() -> i32 = 42; fn apply(f: fn() -> i32) -> i32 = f(); fn main() -> i32 = apply(answer);", 42),
    "callback_arity": ("fn apply(f: fn(i32) -> i32) -> i32 = f(); fn main() -> i32 = 42;", None),
    "callback_type": ("fn apply(f: fn(i32) -> i32) -> i32 = f(true); fn main() -> i32 = 42;", None),
    "callback_signature": (PLUS + "fn apply(f: fn(bool) -> i32) -> i32 = f(true); fn main() -> i32 = apply(plus);", None),
    "callback_invalid": ("fn main() -> i32 { let n = 42; n() }", None),
    "trailing_type": ("fn id(x: T) -> T where T: Type, { x } fn main() -> i32 = id(42);",42),
    "trailing_record": ("struct Boxed where T: Type, { x: T } fn main() -> i32 { let a = Boxed<i32> { x: 42 } a.x }",42),
    "trailing_bound": (bounded(clause="T: Type, requires T :- Read,").replace(", = x.get();",", { x.get() }"),42),
    "implicit_named": ("fn add(x: i32, implicit y: i32) -> i32 = x + y; fn main() -> i32 = add(40, .y = 2);",42),
    "implicit_early": ("fn add(x: i32, implicit comptime y: i32) -> i32 = x + y; fn main() -> i32 = add(40, .y = 2);",42),
    "implicit_missing": ("fn add(x: i32, implicit y: i32) -> i32 = x + y; fn main() -> i32 = add(40);",None),
    "implicit_extra": ("fn add(x: i32, implicit y: i32) -> i32 = x + y; fn main() -> i32 = add(40, 2);",None),
    "implicit_stage": ("fn add(x: i32, implicit comptime y: i32) -> i32 = x + y; fn use_arg(z: i32) -> i32 = add(40, .y = z); fn main() -> i32 = use_arg(2);",None),
    "attribute_method": ("struct Data { n: i32 } impl Data { ^attrs.experimental unsafe fn load(*self) -> i32 { self.n.* } } fn main() -> i32 { let d = Data { n: 42 } unsafe { d.load() } }", 42),
    "attribute_function": ("^experimental fn f() -> i32 = 42; fn main() -> i32 = f();", 42),
    "attribute_stable": ("^attrs.stable() fn f() -> i32 = 42; fn main() -> i32 = f();", 42),
    "attribute_trait": ("trait Read { ^attrs.experimental fn read(self) -> i32; } struct Data { n: i32 } impl Read for Data { ^attrs.experimental fn read(self) -> i32 { self.n } } fn main() -> i32 = Data { n: 42 }.read();", 42),
    "attribute_unknown_key": ("^{ __flurry_unknown: true } fn f() -> i32 = 42; fn main() -> i32 = f();", None),
    "attribute_alias": ("use attrs.compilation.intrinsic_enum as op; ^op enum Op { a, b } fn main() -> i32 = 42;",42),
    "attribute_const": ("const marker = attrs.compilation.intrinsic_enum; ^marker enum Op { a, b } fn main() -> i32 = 42;",42),
    "attribute_call": ("pure comptime fn tag(b: bool) -> Object = { __flurry_intrinsic_enum: b } ^tag(true) enum Op { a,b } fn main() -> i32 = 42;",42),
    "attribute_object": ("^{ __flurry_intrinsic_enum: true } enum Op { a,b } fn main() -> i32 = 42;",42),
    "attribute_place": ("^attrs.compilation.intrinsic_enum struct Bad { n: i32 } fn main() -> i32 = 42;",None),
    "attribute_domain": ("^{ __flurry_intrinsic_enum: 1 } enum Bad { a,b } fn main() -> i32 = 42;",None),
    "derive_alias": ("use attrs.derivation.default as marker; " + derived("derive Read for Count;", default=True).replace("^attrs.derivation.default","^marker"),42),
    "derive_false": (derived("derive Read for Count;", default=True).replace("^attrs.derivation.default","^{ __flurry_derivation_default: false }"),None),
    "enum_group": (EVENTS + "fn read(e: Event) -> i32 = e match { .a => 42, .ab => 0, .off => 1 } fn main() -> i32 = read(Event.a.inner.data(2));",42),
    "enum_prefix": (EVENTS + "fn read(e: Event) -> i32 = e match { .a => 1, .ab => 42, .off => 0 } fn main() -> i32 = read(.ab.on);",42),
    "enum_leaf": (EVENTS + "fn read(e: Event) -> i32 = e match { .a.inner.data(n) => n, _ => 1 } fn main() -> i32 = read(.a.inner.data(42));",42),
    "named_variant_reorder": (NAMED_VARIANT, 42),
    "named_variant_single": (
        "enum CodeErr { Invalid { pos: i32 } } fn read(c: CodeErr) -> i32 = c match { "
        ".Invalid { pos } => pos, } fn main() -> i32 = read(CodeErr.Invalid { pos: 42 });", 42),
    "named_variant_partial": (NAMED_VARIANT.replace("{ h, w: x }", "{ w: x }").replace("+ h", "+ 2"), 42),
    "named_variant_missing": (NAMED_VARIANT.replace("h: 2, ", ""), None),
    "named_variant_type": (NAMED_VARIANT.replace("h: 2", "h: false"), None),
    "named_variant_unknown": (NAMED_VARIANT.replace("h: 2", "z: 2"), None),
    "named_variant_positional": (NAMED_VARIANT.replace("{ h: 2, w: 4 }", "(4, 2)"), 42),
    "enum_group_unit": ("enum Flag { x, g.{ a, b }, y } fn get(f: Flag) -> i32 = f match { .g => 42, _ => 0 } fn main() -> i32 = get(Flag.g.b);",42),
    "enum_group_construct": (EVENTS + "fn main() -> i32 { let e: Event = .a; 42 }",None),
    "enum_group_missing": (EVENTS + "fn read(e: Event) -> i32 = e match { .a => 42, .off => 0 } fn main() -> i32 = read(.off);",None),
    "inline_module": ("mod code { pub fn answer() -> i32 = 42; } fn main() -> i32 = code.answer();", 42),
    "nested_module": ("mod a { pub mod b { pub fn value() -> i32 = 42; } pub use b.value; } fn main() -> i32 = a.value();",42),
    "external_module": ({"main.fl":"pub mod a; fn main() -> i32 = a.value();","a.fl":"pub fn value() -> i32 = 42;"},42),
    "module_collision": ({"main.fl":"mod a {} fn main() -> i32 = 42;","a.fl":"fn value() -> i32 = 1;"},None),
    "module_missing": ("mod absent; fn main() -> i32 = 42;", None),
    "module_duplicate": ({"main.fl":"mod a; mod a; fn main() -> i32 = 42;","a.fl":""},None),
    "inline_duplicate": ("mod a {} mod a {} fn main() -> i32 = 42;",None),
    "inline_unclosed": ("fn main() -> i32 = 42; mod a {", None),
    "value_comptime": (
        "fn take(comptime value: i32) -> i32 = value; fn via() -> i32 where N: i32 = take(N); "
        "fn main() -> i32 = 45 + via<-3>();", 42,
    ),
    "value_clause": ("fn val() -> i32 where N: i32 = N; fn main() -> i32 = val<42>();",42),
    "value_named": ("fn val() -> usize where N: usize = N; fn main() -> i32 = val<.N = 42>().as(i32);",42),
    "value_bool": ("fn flag() -> bool where B: bool = B; fn main() -> i32 = if flag<true>() { 42 } else { 1 }",42),
    "value_two": ("fn val() -> i32 where N: i32 = N; fn main() -> i32 = val<12>() + val<30>();",42),
    "value_forward": ("fn val() -> i32 where N: i32 = N; fn wrap() -> i32 where M: i32 = val<M>(); fn main() -> i32 = wrap<42>();",42),
    "value_infer": ("struct Tag where N: usize { x: i32 } fn val(tag: Tag<N>) -> usize where N: usize = N; fn main() -> i32 = val(Tag<42> { x: 0 }).as(i32);",42),
    "value_bad": ("fn val() -> i32 where N: i32 = N; fn main() -> i32 = val<true>();",None),
    "value_large": ("fn val() -> u8 where N: u8 = N; fn main() -> i32 = val<256>().as(i32);",None),
    "value_negative": ("fn val() -> i32 where N: i32 = N; fn main() -> i32 = 45 + val<-3>();",42),
    "test_label": ("test pick { pick() } fn pick() -> i32 = 42; fn main() -> i32 = pick();", 42),
    "test_anonymous": ("test { let x = 40; x + 2 } fn main() -> i32 = 42;", 42),
    "test_unknown": ("test missing { unknown(); } fn main() -> i32 = 42;", None),
    "test_return": ("test invalid { return 42; } fn main() -> i32 = 42;", None),
    "test_scope": ("test probe {} fn main() { probe(); }", None),
    "bound_basic": (bounded(), 42),
    "bound_requires": (bounded(clause="T, requires T :- Read"), 42),
    "bound_shadow": (bounded(extra="impl Count { fn get(*self) -> i32 = 0; }"), 42),
    "bound_forward": (bounded("take(x)", extra="fn take(a: A) -> i32 where A :- Read = a.get();"), 42),
    "bound_missing": (bounded("42", implementation=False), None),
    "bound_extra": (bounded("x.get(42)"), None),
    "bound_qualified": (bounded("x.as(Read).get()", "T :- Read + Other", extra=OTHER), 42),
    "bound_ambiguous": (bounded(clause="T :- Read + Other", extra=OTHER), None),
    "bound_reversed": (bounded(clause="T :- Other + Read", extra=OTHER), None),
    "bound_incomplete": (bounded("42", "T :- Read + Other", extra="trait Other {}"), None),
    "bound_marker": (
        "trait Mark {} struct Item { n: i32 } impl Mark for Item {} "
        "fn id(x: T) -> T where T :- Mark = x; fn main() -> i32 = id(Item { n: 42 }).n;", 42),
    "bound_arg": (
        "trait Read { fn get(self, k: i32) -> i32; } struct Count { n: i32 } "
        "impl Read for Count { fn get(self, k: i32) -> i32 = self.n + k; } "
        "fn read(x: T) -> i32 where T :- Read = x.get(2); fn main() -> i32 = read(Count { n: 40 });", 42),
    "generic_identity": (
        "fn id(x: T) -> T where T = x; "
        "fn main() -> i32 = if id(true) { id<i32>(42) } else { 0 };", 42),
    "generic_named": (
        "fn second(a: A, b: B) -> B where A, B = b; "
        "fn main() -> i32 = second<.B = i32, .A = bool>(true, 42);", 42),
    "generic_nested": (
        "struct Cell where T { item: T } fn read(x: Cell<T>) -> T where T = x.item; "
        "fn make(x: T) -> Cell<T> where T = Cell<T> { item: x }; "
        "fn main() -> i32 = read(make(42));", 42),
    "generic_default": (
        "fn choose(x: T, .other: ?T = null) -> T where T { other match { y? => y, null => x } } "
        "fn main() -> i32 = choose(40) + choose(0, .other = 2);", 42),
    "generic_comptime": (
        "fn select(a: T, b: T, comptime flag: bool) -> T where T { if flag { a } else { b } } "
        "fn main() -> i32 = select(42, 1, true);", 42),
    "generic_method": (
        "struct List { n: i32 } impl List { fn pick(self, x: T) -> T where T = x; } "
        "fn main() -> i32 = List { n: 1 }.pick(42);", 42),
    "generic_optional": (
        "fn wrap(x: T) -> ?T where T = x; fn main() -> i32 { "
        "wrap(42) match { n? => n, null => 0 } }", 42),
    "generic_reuse": (
        "fn id(x: T) -> T where T = x; fn pass(x: A) -> A where A = id<A>(x); "
        "fn main() -> i32 = id(20) + pass(22);", 42),
    "generic_forward_type": (
        "struct Item { n: i32 } fn pass(x: T) -> T where T { let tmp: T = x; tmp } "
        "fn main() -> i32 = pass(Item { n: 42 }).n;", 42),
    "generic_recursive": (
        "fn looped(n: i32, x: T) -> T where T { if n == 0 { x } else { looped(n - 1, x) } } "
        "fn main() -> i32 = looped(3, 42);", 42),
    "generic_conflict": (
        "fn first(x: T, y: T) -> T where T = x; fn main() -> i32 = first(42, false);", None),
    "generic_explicit_mismatch": (
        "fn id(x: T) -> T where T = x; fn main() -> i32 = id<i32>(false);", None),
    "generic_unused_invalid": (
        "fn bad(x: T) -> bool where T = x; fn main() -> i32 = 0;", None),
    "alias_scalar": (
        "typealias Number = i32; typealias Alias = Number; "
        "fn read(n: Alias) -> Number = n; fn main() -> i32 = read(42);", 42),
    "alias_optional": (
        "typealias Maybe<T: Type> = ?T; fn read(n: Maybe<i32>) -> i32 { "
        "n match { v? => v, null => 0 } } fn main() -> i32 = read(42);", 42),
    "alias_generic": (
        "typealias Indexed<N: usize, T: Type> = Key<T, N>; struct Key where T, N: usize { n: T } "
        "fn read(x: Indexed<4, i32>) -> i32 = x.n; fn main() -> i32 = read(Key<i32, 4> { n: 42 });", 42),
    "alias_module": ({
        "defs.fl": "pub struct Item { n: i32 } pub typealias Alias = Item;",
        "main.fl": "use defs.Alias; struct Item { n: bool } fn read(x: Alias) -> i32 = x.n; "
                   "fn main() -> i32 = read(defs.Item { n: 42 });",
    }, 42),
    "alias_enum": (
        "enum Flag { ok, no } typealias State = Flag; "
        "fn read(x: State) -> i32 { x match { .ok => 42, .no => 0 } } fn main() -> i32 = read(State.ok);", 42),
    "alias_cycle": ("typealias A = B; typealias B = A; fn main() -> i32 = 0;", None),
    "alias_open_cycle": ("typealias Loop<T: Type> = Loop<T>; fn main() -> i32 = 0;", None),
    "alias_order": (
        "typealias First<A: Type, B: Type> = A; "
        "fn read(x: First<.B = bool, .A = i32>) -> i32 = x; fn main() -> i32 = read(42);", 42),
    "empty_angles_default": (
        "struct Key where .N: usize = 4 { n: i32 } "
        "fn read(k: Key<>) -> i32 = k.n; fn main() -> i32 = read(Key<.N = 4> { n: 42 });", 42),
    "empty_angles_construct": (
        "struct Key where .T: Type = i32 { n: T } "
        "fn main() -> i32 { let k = Key<> { n: 42 }; k.n }", 42),
    "empty_angles_required": (
        "struct Key where T { n: T } fn read(k: Key<>) -> i32 = 42; fn main() -> i32 = 42;", None),
    "empty_angles_alias": (
        "typealias Id<T: Type> = T; fn read(x: Id<>) -> i32 = 42; fn main() -> i32 = 42;", None),
    "alias_arity": ("typealias Id<T: Type> = T; fn f(x: Id<bool, i32>) -> bool = x; fn main() -> i32 = 0;", None),
    "static_override": (
        "fn add(a: i32, comptime .b: i32 = 2) -> i32 = a + b; "
        "fn main() -> i32 = add(20) + add(17, .b = 3);", 42),
    "static_forward": (
        "fn add(comptime k: i32, n: i32) -> i32 = n + k; "
        "fn pass(a: i32, comptime n: i32) -> i32 = add(n, a); "
        "fn main() -> i32 = pass(20, 1) + add(1, 20);", 42),
    "static_bool": (
        "fn flip(comptime flag: bool, n: i32) -> i32 { if flag { n } else { 0 } } "
        "fn main() -> i32 = flip(false, 9) + flip(true, 42);", 42),
    "static_multiple": (
        "fn f(comptime k: i32, n: i32, comptime ok: bool, b: i32) -> i32 { if ok { n + k + b } else { 0 } } "
        "fn main() -> i32 = f(10, 20, true, 12);", 42),
    "static_text": (
        'fn ignore(t: str) -> i32 = 21; fn send(comptime .text: str = "") -> i32 = ignore(text); '
        'fn main() -> i32 = send() + send(.text = "abc");', 42),
    "static_recursion": (
        "fn sum(n: i32, comptime k: i32) -> i32 { if n == 0 { 0 } else { k + sum(n - 1, k) } } "
        "fn main() -> i32 = sum(6, 7);", 42),
    "static_method": (
        "struct Item { n: i32 } impl Item { fn add(self, comptime .k: i32 = 2) -> i32 = self.n + k; } "
        "fn main() -> i32 = Item { n: 40 }.add();", 42),
    "static_runtime": (
        "fn f(comptime k: i32) -> i32 = k; fn pass(n: i32) -> i32 = f(n); fn main() -> i32 = pass(1);", None),
    "static_previous": (
        "fn f(comptime k: i32, comptime .other: i32 = k) -> i32 = other; fn main() -> i32 = f(42);", 42),
    "static_invalid_default": (
        "fn f(k: i32, comptime .other: i32 = k) -> i32 = other; fn main() -> i32 = f(42);", None),
    "default_scalar": (optional_call("40"), 42),
    "default_override": (optional_call("44, .neg = true"), 42),
    "default_reverse": (optional_call(".neg = true, 50, .b = 8"), 42),
    "default_previous": (optional_call("21", "a"), 42),
    "default_invalid": (optional_call("40, .b = 2", "false"), None),
    "default_duplicate": (optional_call("40, .b = 2, .b = 8"), None),
    "default_unknown": (optional_call("40, .c = 2"), None),
    "default_anchor": (optional_call(".a = 40"), None),
    "default_positional": (optional_call("40, 2"), None),
    "default_missing": (optional_call(".b = 2"), None),
    "default_enum": (
        "enum Flag { yes, no } fn pick(f: Flag, .value: i32 = 42) -> i32 { "
        "f match { .yes => value, .no => 0 } } fn main() -> i32 = pick(.yes);", 42),
    "default_optional": (
        "fn get(.value: ?i32 = null) -> i32 { value match { v? => v, null => 40 } } "
        "fn main() -> i32 = get() + get(.value = 2);", 42),
    "default_inherent": (
        "struct Count { n: i32 } impl Count { fn get(self, .delta: i32 = 2) -> i32 = self.n + delta; } "
        "fn main() -> i32 = Count { n: 40 }.get();", 42),
    "default_cross_module": ({
        "defs.fl": 'pub fn get(.text: str = "default", .n: i32 = 1) -> i32 = n;',
        "main.fl": "fn main() -> i32 = defs.get(.n = 42);",
    }, 42),
    "named_reverse": (named_pair(".B = i32, .A = bool"), 42),
    "named_first": (named_pair(".A = bool, i32"), 42),
    "named_last": (named_pair(".B = i32, bool"), 42),
    "named_missing": (named_pair(".A = bool"), None),
    "named_duplicate": (named_pair("bool, .A = i32"), None),
    "named_unknown": (named_pair(".C = bool, i32"), None),
    "named_nested": (
        "struct Key where T, .N: usize = 4 { n: T } "
        "struct Boxed where A, .B: Type = Key<A> { key: B } "
        "fn read(x: Boxed<i32>) -> i32 = x.key.n; "
        "fn main() -> i32 = read(Boxed<i32> { key: Key<.N = 4, .T = i32> { n: 42 } });", 42),
    "named_override": (
        "struct Key where T, .N: usize = 4 { n: T } "
        "fn read(x: Key<i32>) -> i32 = x.n; "
        "fn main() -> i32 = read(Key<i32, .N = 5> { n: 42 });", None),
    "named_scope": ({
        "defs.fl": "pub struct Item { n: i32 } pub struct Pair where T, .U: Type = Item { a: T, b: U }",
        "main.fl": "struct Item { n: bool } fn read(x: defs.Pair<bool>) -> i32 = x.b.n; "
                   "fn main() -> i32 = read(defs.Pair<bool, .U = defs.Item> { a: true, b: defs.Item { n: 42 } });",
    }, 42),
    "index_radix": (indexed("usize", "4", "0x04"), 42),
    "index_boolean": (indexed("bool", "false", "false"), 42),
    "index_high_bit": (indexed("u32", "2147483648", "0x80000000"), 42),
    "index_limbs": (indexed("u64", "4294967297", "0x100000001"), 42),
    "index_min": (indexed("i8", "-128", "-128"), 42),
    "index_min64": (indexed("i64", "-9223372036854775808", "-9223372036854775808"), 42),
    "index_underflow": (indexed("i8", "-129", "-129"), None),
    "index_negative": (indexed("usize", "-1", "-1"), None),
    "index_forward": (
        "struct Key where T, N: usize { n: T } "
        "struct Outer where M: usize { key: Key<i32, M> } "
        "fn read(x: Outer<4>) -> i32 = x.key.n; "
        "fn main() -> i32 = read(Outer<4> { key: Key<i32, 4> { n: 42 } });", 42),
    "index_distinct": (indexed("usize", "4", "5"), None),
    "index_bool_distinct": (indexed("bool", "false", "true"), None),
    "index_domain": (indexed("usize", "true", "true"), None),
    "index_type": (indexed("usize", "i32", "i32"), None),
    "index_overflow": (indexed("u8", "256", "256"), None),
    "index_expected_type": (indexed("Type", "4", "4"), None),
    "null_join_bound": (NULL_JOIN.replace("let x = if a { null }", "let n = null; let x = if a { n }"), 42),
    "null_join_nested": (NULL_JOIN, 42),
    "null_join_first": (NULL_JOIN.replace("false, false", "true, false"), 1),
    "null_join_second": (NULL_JOIN.replace("false, false", "false, true"), 1),
    "null_join_reverse": (NULL_JOIN.replace("null } else if b { null } else { make()", "make() } else { null").replace("false, false", "true, false"), 42),
    "null_join_incompatible": (NULL_JOIN.replace("-> ?Entry", "-> ?i32"), None),
    "ct_variadic_named": (CT_VARIADIC, 42),
    "ct_variadic_fixed": (CT_VARIADIC.replace("...args: Pack", "first: bool, ...args: Pack, .other: bool = false").replace("read(.args", "read(true, .other = true, .args"), 42),
    "defer_input_forward": (DEFER_INPUT.replace("fn main()", """fn relay(comptime b: bool, x: defer Pick(b)) -> defer Pick(b) {
    keep(b, x)
}
fn main()""").replace("keep(true, true)", "relay(true, true)").replace("keep(false, 42)", "relay(false, 42)"), 42),
    "defer_input_default": (PICK_TYPE + """
fn take(comptime .flag: bool = false, v: defer Pick(flag)) -> defer Pick(flag) { v }
fn main() -> i32 { take(42) }
""", 42),
    "defer_input_named_wrong": (PICK_TYPE + """
fn take(comptime .flag: bool = false, v: defer Pick(flag)) -> defer Pick(flag) { v }
fn main() -> i32 { if take(42, .flag = true) { 42 } else { 0 } }
""", None),
    "defer_input_named": (PICK_TYPE + """
fn take(comptime .flag: bool = true, v: defer Pick(flag)) -> defer Pick(flag) { v }
fn main() -> i32 { take(42, .flag = false) }
""", 42),
    "defer_input": (DEFER_INPUT, 42),
    "defer_input_wrong": (DEFER_INPUT.replace("keep(false, 42)", "keep(false, true)"), None),
    "defer_input_runtime": (DEFER_INPUT.replace("keep(true, true)", "keep(1 == 1, true)"), None),
    "defer_clause": (DEFER_CLAUSE, 42),
    "defer_clause_wrong": (DEFER_CLAUSE.replace("keep<true>(true)", "keep<true>(42)"), None),
    "defer_clause_domain": (DEFER_CLAUSE.replace("where flag: bool", "where flag: i32").split("fn main")[0] + "fn main() -> i32 = 42;", None),
    "defer_clause_closed": (PICK_TYPE + "fn take(x: defer Pick(false)) -> i32 = x; fn main() -> i32 = take(42);", 42),
    "ct_ordinary": (DEFER_INPUT.replace("pure comptime fn", "comptime fn"), 42),
    "ct_ordinary_marked": (
        "comptime fn f(comptime x: i32) -> i32 { x } const N: i32 = f(42); fn main() -> i32 { N }", 42),
    "ct_ordinary_negative": (
        "comptime fn f(x: i32) -> i32 { x } const N: i32 = f(-42); fn main() -> i32 { -N }", 42),
    "ct_ordinary_overflow": (
        "comptime fn f(x: i8) -> i8 { x } const N: i8 = f(-129); fn main() -> i32 { N.as(i32) }", None),
    "ct_ordinary_wrong": (
        "comptime fn f(comptime x: i32) -> i32 { x } const N: i32 = f(false); fn main() -> i32 { N }", None),
    "ct_post_value": (
        "comptime fn f(x: bool) -> ok: bool where ensures ok { x } "
        "const A: bool = f(true); fn main() -> i32 { if A { 42 } else { 0 } }", 42),
    "ct_post_value_false": (
        "comptime fn f(x: bool) -> ok: bool where ensures ok { x } "
        "const A: bool = f(false); fn main() -> i32 { if A { 42 } else { 0 } }", None),
    "ct_post_multiple": (ensured("is_integer", "i32").replace(", {", ", ensures Type.predicates.is_unsigned(R), {"), None),
    "ct_text_staged": (staged_clause("pure comptime fn Choose() -> Type where k: str { let v = k; i32 }", 'Choose<"a">()'), 42),
    "ct_text_bool": (staged_clause("pure comptime fn Choose() -> Type where b: bool { if b { i32 } else { bool } }", "Choose<true>()"), 42),
    "trait_default_static": ("trait Read { fn answer() -> i32 = 42; } struct A {} impl Read for A {} fn main() -> i32 { A.answer() }", 42),
    "trait_default_generic_impl": ("trait Read { fn get(*self) -> i32 = 42; } struct A where T { n: T } impl Read for A<T> where T {} fn main() -> i32 { let a = A<bool> { n: true }; a.get() }", 42),
    "trait_default_lexical": (TRAIT_DEFAULT.replace("fn main()", "impl A { fn get(*self) -> i32 { 1 } } fn main()"), 42),
    "trait_default_generic": (
        "trait Pick { fn pick(self, x: T) -> T where T = x; } struct A {} impl Pick for A {} fn main() -> i32 { let a = A {}; a.pick(42) }", 42),
    "trait_default_associated": (
        "trait Pick { assoc Out: Type; fn pick(self, x: Out) -> Out { x } } struct A {} impl Pick for A { assoc Out: Type = i32; } fn main() -> i32 { let a = A {}; a.pick(42) }", 42),
    "trait_default_inherited": (TRAIT_DEFAULT.replace("    fn twice", "} trait Twice :- Read { fn twice").replace("fn main()", "impl Twice for A {} fn main()"), 42),
    "trait_default_two_calls": (TRAIT_DEFAULT.replace("a.twice()", "a.twice() + a.twice()"), 84),
    "trait_default_two_types": (TRAIT_DEFAULT.replace("fn main()", "struct B {} impl Read for B { fn get(*self) -> i32 { 1 } } fn main()").replace("a.twice()", "let b = B {}; a.twice() + b.twice()"), 44),
    "trait_default_basic": (TRAIT_DEFAULT, 42),
    "trait_default_override": (TRAIT_DEFAULT.replace("self.n.* } }", "self.n.* } fn twice(*self) -> i32 { 9 } }"), 9),
    "trait_default_required": (TRAIT_DEFAULT.replace("fn get(*self) -> i32 { self.n.* }", ""), None),
    "trait_default_field": (TRAIT_DEFAULT.replace("self.get() + self.get()", "self.n.*"), None),
    "trait_default_unused": (TRAIT_DEFAULT.split("struct A")[0].replace("self.get() + self.get()", "self.missing()"), None),
    "trait_default_short": (TRAIT_DEFAULT.replace("{ self.get() + self.get() }", "= self.get() + self.get();"), 42),
    "trait_default_bound": (TRAIT_DEFAULT.replace("fn main()", "fn read(r: T) -> i32 where T :- Read { r.twice() } fn main()").replace("a.twice()", "read(a)"), 42),
    "ct_quote_generic": (CT_QUOTE.replace("value: lift Type.vars.Any) -> Type", "value: lift *T) -> Type where T").replace("Choose(P)", "Choose<i32>(P)"), 42),
    "ct_quote_generic_wrong": (CT_QUOTE.replace("value: lift Type.vars.Any) -> Type", "value: lift *T) -> Type where T").replace("Choose(P)", "Choose<bool>(P)"), None),
    "ct_quote_identity": (CT_QUOTE, 42),
    "ct_quote_typed": (CT_QUOTE.replace("Type.vars.Any", "*i32"), 42),
    "ct_quote_wrong": (CT_QUOTE.replace("value: lift Type.vars.Any", "value: lift *bool"), None),
    "ct_quote_distinct": (CT_QUOTE.replace("struct Key", "const M: i32 = 42; const Q: *i32 = M.ref; struct Key").replace("Choose(P)", "Choose(Q)").replace(" == ", " != "), 42),
    "ct_quote_mismatch": (CT_QUOTE.replace(" == ", " != "), None),
    "ct_quote_nested": (CT_QUOTE.replace("pure comptime fn Choose", "pure comptime fn same(quote v: lift Type.vars.Any) -> bool { Key<v> == Key<P> } pure comptime fn Choose").replace("if Key<value> == Key<P>", "if same(value)"), 42),
    "ct_text_clause": ('fn key() -> str where k: str { k } fn main() -> i32 { let s = key<"é">(); 42 }', 42),
    "ct_text_default": ('fn get() -> i32 where .k: str = "a" { 21 } fn main() -> i32 { get() + get<.k = "b">() }', 42),
    "ct_text_wrong": ('fn get() -> i32 where k: str { 42 } fn main() -> i32 { get<false>() }', None),
    "ct_text_nominal": (r'pub struct Tag where k: str { n: i32 } fn read(t: Tag<"a">) -> i32 { t.n } fn main() -> i32 { read(Tag<"\x{61}"> { n: 42 }) }', 42),
    "ct_text_forward": ('fn sink(comptime label: str) -> i32 { 42 } fn get() -> i32 where k: str { sink(k) } fn main() -> i32 { get<"xy">() }', 42),
    "ct_text_defer": ('pure comptime fn Pick(k: str) -> Type { i32 } fn get(comptime k: str, x: defer Pick(k)) -> defer Pick(k) { x } fn main() -> i32 { get("xy", 42) }', 42),
    "newtype_nested": ("newtype A = i32; newtype B = A; fn main() -> i32 { 42.as(A).as(B).as(A).as(i32) }", 42),
    "newtype_pointer": ("newtype Borrow = *i32; fn main() -> i32 { let a = 42; a.ref.as(Borrow).as(*i32).* }", 42),
    "callback_effect_forward": (EFFECT_CALLBACK, 42),
    "callback_effect_row": (EFFECT_CALLBACK.replace("#ask", "#[ask]"), 42),
    "callback_effect_generic": (EFFECT_CALLBACK.replace("i32) -> i32;", "T) -> T where T;").replace("#ask", "#ask<i32>"), 42),
    "callback_effect_wrong": ("effect other(x: i32) -> i32; " + EFFECT_CALLBACK.replace("fn(i32) -> #ask", "fn(i32) -> #other"), None),
    "callback_effect_erased": (EFFECT_CALLBACK.replace("fn(i32) -> #ask", "fn(i32) ->").replace("f(21)#", "f(21)"), None),
    "callback_effect_implicit": (EFFECT_CALLBACK.replace("f(21)#", "f(21) + 1").replace("ask(value)#", "ask(value)"), 43),
    "callback_effect_unhandled": (EFFECT_CALLBACK.replace(" -> #ask i32 { f(21)#", " -> i32 { f(21)").replace("relay(produce)# { ask(x) => x + x, }", "relay(produce)"), None),
    "callback_effect_direct": (EFFECT_CALLBACK.replace("fn relay", "fn outer(v: i32) -> #ask i32 { produce(v) + 1 } fn relay").replace("relay(produce)", "relay(outer)"), 43),
    "array_value_nested": ("fn make(n: i32) -> Array<Array<i32, 2>, 1> { [[n, 2]] } fn main() -> i32 { let a = make(40); 42 }", 42),
    "array_value_zero": ("fn main() -> i32 { let a: Array<i32, 0> = []; 42 }", 42),
    "array_value_infer": ("fn consume(x: Array<i32, 2>) -> i32 { 42 } fn main() -> i32 { let a = [40, 2]; consume(a) }", 42),
    "array_value_short": ("fn main() -> i32 { let a: Array<i32, 2> = [42]; 42 }", None),
    "array_value_long": ("fn main() -> i32 { let a: Array<i32, 0> = [42]; 42 }", None),
    "array_value_mixed": ("fn main() -> i32 { let a = [42, false]; 42 }", None),
    "array_value_type": ("fn main() -> i32 { let a: Array<i32, 2> = [42, false]; 42 }", None),
    "nf_storage_array": ("fn identity(x: Array<i32, 4>) -> Array<i32, 4> { x } fn main() -> i32 { let f = identity; 42 }", 42),
    "nf_storage_mismatch": ("fn identity(x: Array<i32, 4>) -> Array<i32, 3> { x } fn main() -> i32 { let f = identity; 42 }", None),
    "nf_storage_shadow": ("struct SimdStorage { n: i32 } fn main() -> i32 { SimdStorage { n: 42 }.n }", 42),
    "predicate_guard_forward": ("""pure comptime fn allowed(T: Type) -> bool { T == i32 }
fn pick(x: T) -> T where T, requires allowed(T) { x }
fn relay(x: U) -> U where U, requires allowed(U) { pick(x) } fn main() -> i32 { relay(42) }
""", 42),
    "predicate_guard_unproved": ("""pure comptime fn allowed(T: Type) -> bool { T == i32 }
fn pick(x: T) -> T where T, requires allowed(T) { x }
fn relay(x: U) -> U where U { pick(x) } fn main() -> i32 { relay(42) }
""", None),
    "predicate_guard_domain": (GUARDED.replace("-> bool { T == i32 }", "-> i32 { 42 }").replace("pick(42)", "42"), None),
    "predicate_product_overflow": ("pure comptime fn scale(x: u8) -> u8 { x * 2u8 } const A: u8 = scale(128u8); fn main() -> i32 { A.as(i32) }", None),
    "c_callback_scalar": (C_CALLBACK, 42),
    "c_callback_unsafe": (C_CALLBACK.replace("unsafe { f(40) }", "f(40)"), None),
    "c_callback_abi": (C_CALLBACK.replace("^attrs.abi(.c) unsafe fn(i32)", "unsafe fn(i32)"), None),
    "c_callback_native": (C_CALLBACK.replace("^attrs.abi(.c)\npub", "pub"), None),
    "subject_bound_concrete": (SUBJECT_BOUND, 42),
    "subject_bound_wrong": (SUBJECT_BOUND.replace("pick(0)", "pick(true)"), None),
    "subject_bound_missing": (SUBJECT_BOUND.replace("impl Marker for Box<i32> {}", ""), None),
    "subject_bound_forward": (SUBJECT_BOUND.replace("fn main", "fn relay(x: U) -> i32 where U, requires (Box<U>) :- Marker { pick(x) } fn main").replace("pick(0)", "relay(0)"), 42),
    "subject_bound_unproved": (SUBJECT_BOUND.replace("fn main", "fn relay(x: U) -> i32 where U { pick(x) } fn main").replace("pick(0)", "relay(0)"), None),
    "predicate_logic_precedence": (LOGICAL_BOUND, 42),
    "predicate_logic_bool": (LOGICAL_BOUND.replace("pick(0)", "pick(true)"), 42),
    "predicate_logic_reject": (LOGICAL_BOUND.replace("pick(0)", "pick(0u64)"), None),
    "predicate_logic_alias": ("typealias Scalar = i32; " + LOGICAL_BOUND.replace("T == i32 or T == bool and T != i32", "T == bool or T == Scalar"), 42),
    "predicate_logic_newtype": ("newtype Key = i32; " + LOGICAL_BOUND.replace("pick(0)", "pick(0.as(Key))"), None),
    "predicate_logic_group": (LOGICAL_BOUND.replace("T == i32 or T == bool", "(T == i32 or T == bool)"), None),
    "predicate_logic_not": (LOGICAL_BOUND.replace("T == i32 or T == bool and T != i32", "not (T == bool)"), 42),
    "predicate_logic_short": ("pure comptime fn fits(x: u8) -> bool { x == 200u8 or x * 2u8 == 10u8 } fn pick() -> i32 where n: u8, requires fits(n) { 42 } fn main() -> i32 { pick<200u8>() }", 42),
    "predicate_product_true": (PRODUCT_BOUND, 42),
    "predicate_product_false": (PRODUCT_BOUND.replace("pick<2>", "pick<3>"), None),
    "predicate_product_signed": ("pure comptime fn scale(x: i32) -> i32 { x * -2i32 } const A: i32 = scale(-21); fn main() -> i32 { A }", 42),
    "predicate_product_unequal": (PRODUCT_BOUND.replace("== 8usize", "!= 6usize"), 42),
    "predicate_guard_accept": (GUARDED, 42),
    "predicate_guard_reject": (GUARDED.replace("pick(42)", "if pick(true) { 42 } else { 1 }"), None),
    "predicate_guard_scalar": ("pure comptime fn enabled(flag: bool) -> bool { flag } fn pick() -> i32 where flag: bool, requires enabled(flag) { 42 } fn main() -> i32 { pick<true>() }", 42),
    "predicate_guard_false": ("pure comptime fn enabled(flag: bool) -> bool { flag } fn pick() -> i32 where flag: bool, requires enabled(flag) { 42 } fn main() -> i32 { pick<false>() }", None),
    "predicate_guard_reflection": (GUARDED.replace("requires allowed(T)", "requires Type.predicates.is_integer(T)"), 42),
    "newtype_scalar": ("newtype Key = u64; fn read(x: Key) -> u64 { x.as(u64) } fn main() -> i32 { read(42u64.as(Key)).as(i32) }", 42),
    "newtype_method": ("newtype Key = i32; impl Key { fn read(self) -> i32 { self.as(i32) } } fn main() -> i32 { 42.as(Key).read() }", 42),
    "newtype_generic": ("newtype Key<T> = T; fn read(x: Key<i32>) -> i32 { x.as(i32) } fn main() -> i32 { read(42.as(Key<i32>)) }", 42),
    "newtype_record": ("struct Pair { x: i32, y: i32 } newtype Key = Pair; fn read(x: Key) -> i32 { let p = x.as(Pair); p.x + p.y } fn main() -> i32 { read(Pair { x: 40, y: 2 }.as(Key)) }", 42),
    "newtype_implicit": ("newtype Key = i32; fn read(x: Key) -> i32 { x.as(i32) } fn main() -> i32 { read(42) }", None),
    "newtype_sibling": ("newtype A = i32; newtype B = i32; fn main() -> i32 { 42.as(A).as(B).as(i32) }", None),
    "newtype_field": ("struct Pair { x: i32 } newtype Key = Pair; fn main() -> i32 { Pair { x: 42 }.as(Key).x }", None),
    "ct_post_bool": (ensured("is_bool", "bool"), 42),
    "ct_post_integer": (ensured("is_signed_integer", "i32"), 42),
    "ct_post_false": (ensured("is_unsigned_integer", "i32"), None),
    "ct_post_tuple_false": (ensured("is_tuple", "i32"), None),
    "ct_post_unknown": (ensured("is_invalid", "i32"), None),
    "ct_if_type": (PICK_TYPE + "fn take(n: Pick(false)) -> i32 { n } fn main() -> i32 { take(42) }", 42),
    "ct_if_type_wrong": (PICK_TYPE + "fn take(n: Pick(true)) -> i32 { n } fn main() -> i32 { take(42) }", None),
    "ct_if_nested": (
        "pure comptime fn f(a: bool, b: bool) -> i32 { if a { 1 } else if b { 42 } else { 3 } } "
        "const N: i32 = f(false, true); fn main() -> i32 { N }", 42),
    "ct_if_guard": (PICK_TYPE.replace("flag: bool", "flag: i32") + "fn main() -> i32 = 42;", None),
    "ct_if_branches": (PICK_TYPE.replace("{ i32 }", "{ 1 }") + "fn main() -> i32 = 42;", None),
    "runtime_pack_explicit": (RUNTIME_PACK, 42),
    "runtime_pack_generic": (
        "fn keep(...items: T) -> T where T { items } fn main() -> i32 { keep(.items = 42) }", 42),
    "runtime_pack_mixed": (
        "struct Pack { n: i32 } fn read(n: i32, ...args: Pack, .inc: i32 = 1) -> i32 { n + args.n + inc } "
        "fn main() -> i32 { read(.args = Pack { n: 40 }, 1) }", 42),
    "runtime_pack_wrong": (RUNTIME_PACK.replace("Pack { n: 42 }", "true"), None),
    "runtime_pack_duplicate": (RUNTIME_PACK.replace("read(.args", "read(.args = Pack { n: 2 }, .args"), None),
    "runtime_pack_conflict": (RUNTIME_PACK.replace("read(.args", "read(1, .args"), None),
    "ct_variadic_conflict": (CT_VARIADIC.replace("read(.args", "read(1, .args"), None),
    "ct_variadic_duplicate": (CT_VARIADIC.replace("read(.args", "read(.args = Pack { n: 2 }, .args"), None),
    "ct_variadic_wrong": (CT_VARIADIC.replace(".args = Pack { n: 42 }", ".args = false"), None),
    "negative_literal": ("fn main() -> i32 { -2 + 44 }", 42),
    "negative_min": ("fn main() -> i32 { if -128i8 < 0i8 { 42 } else { 1 } }", 42),
    "negative_overflow": ("fn main() -> i32 { -2147483649i32 }", None),
    "negative_unsigned": ("fn main() -> i32 { let n = 1u32; (-n).as(i32) }", None),
    "negative_value": ("fn main() -> i32 { let n = -20; -(n - 22) }", 42),
    "c_record_div": ("""^attrs.abi(.c)
struct Parts { quot: i32, rem: i32 }
^attrs.abi(.c)
unsafe fn div(a: i32, b: i32) -> Parts;
fn main() -> i32 {
    let p = unsafe { div(83, 2) }
    p.quot + p.rem
}
""", 42),
    "c_record_pointer": ("""^attrs.abi(.c)
struct PollFd { fd: i32, events: i16, revents: i16 }
^attrs.abi(.c)
unsafe fn poll(p: *PollFd, count: usize, timeout: i32) -> i32;
fn main() -> i32 {
    var p = PollFd { fd: -1, events: 0i16, revents: 1i16 }
    let n = unsafe { poll(p.ref, 1usize, 0) }
    if n == 0 and p.revents == 0i16 { 42 } else { 1 }
}
""", 42),
    "c_import_dynamic": ("""mod dl {
    ^attrs.abi(.c) pub unsafe fn dlopen(filename: usize, flags: i32) -> usize;
    ^attrs.abi(.c) pub unsafe fn dlclose(handle: usize) -> i32;
}
fn main() -> i32 {
    unsafe {
        let h = dl.dlopen(0usize, 2);
        if h == 0usize { 1 } else { dl.dlclose(h) + 42 }
    }
}
""", 42),
    "c_import_shared": ("""mod a { ^attrs.abi(.c) pub unsafe fn abs(n: i32) -> i32; }
mod b { ^attrs.abi(.c) pub unsafe fn abs(n: i32) -> i32; }
fn main() -> i32 { unsafe { a.abs(-20) + b.abs(-22) } }
""", 42),
    "c_import_void": ("^attrs.abi(.c) unsafe fn srand(n: u32); fn main() -> i32 { unsafe { srand(2u32); 42 } }", 42),
    "c_export": ("^attrs.abi(.c) pub fn inc(n: i32) -> i32 { n + 1 } fn main() -> i32 { inc(41) }", 42),
    "c_export_unused": ("^attrs.abi(.c) pub fn inc(n: i32) -> i32 { n + 1 } fn main() -> i32 { 42 }", 42),
    "c_import": (C_IMPORT, 42),
    "c_import_alias": ("use attrs.abi as convention; " + C_IMPORT.replace("attrs.abi(", "convention("), 42),
    "c_import_unsafe": (C_IMPORT.replace("unsafe { abs(-42) }", "abs(-42)"), None),
    "c_import_implied": (C_IMPORT.replace("unsafe fn", "fn").replace("unsafe { abs(-42) }", "abs(-42)"), None),
    "c_import_unknown": (C_IMPORT.replace(".c)", ".invalid)"), None),
    "c_import_unused": (C_IMPORT.replace("abs(n:", "missing(n:").replace("unsafe { abs(-42) }", "42"), 42),
    "ct_enum_default": (CT_ENUM, 42),
    "ct_enum_named": (CT_ENUM.replace("= select();", "= select(.mode = .small);"), 1),
    "ct_enum_qualified": (CT_ENUM.replace("= .large", "= Mode.large"), 42),
    "ct_enum_missing": (CT_ENUM.replace("= .large", "= .other"), None),
    "ct_enum_wrong": (CT_ENUM.replace("= select();", "= select(.mode = true);"), None),
    "ct_method": (CT_RECORD, 42),
    "ct_method_two": (CT_RECORD.replace("n: i32", "n: i32, m: i32").replace("self.n", "self.m").replace("n: 42", "m: 42, n: 2"), 42),
    "ct_method_nested": (CT_RECORD.replace("struct Config { n: i32 }", "struct Inner { m: i32 } struct Config { n: Inner }").replace("self.n", "self.n.m").replace("n: 42", "n: Inner { m: 42 }"), 42),
    "ct_method_missing": (CT_RECORD.replace("self.n", "self.m"), None),
    "ct_method_unknown": (CT_RECORD.replace("c.value()", "c.missing()"), None),
    "ct_method_result": (CT_RECORD.replace("self.n", "true"), None),
    "derive_generic": (DERIVE_GENERIC, 42),
    "derive_generic_two": (DERIVE_GENERIC.replace("n: 42 } a.get()", "n: 19 } let b = Count<i32> { n: 23 } a.get() + b.get()"), 42),
    "derive_generic_default": (DERIVE_GENERIC.replace("derive fn", "^attrs.derivation.default derive fn").replace(".use(by_field)", ""), 42),
    "derive_generic_specialization": (DERIVE_GENERIC.replace("fn main()", "derive Read.use(by_field) for Count<bool>; fn main()"), 42),
    "derive_generic_overlap": (DERIVE_GENERIC.replace("fn main()", "derive Read.use(by_field) for Count<U> where U; fn main()"), None),
    "derive_explicit": (derived("derive Read.use(by_field) for Count;"), 42),
    "derive_default": (derived("derive Read for Count;", default=True), 42),
    "derive_two": (derived(
        "struct Second { n: i32 } derive Read.use(by_field) for Second; derive Read.use(by_field) for Count;",
        call="let b = Second { n: 1 } a.get() + b.get() - 1"), 42),
    "derive_multiple": (derived(
        "trait Zero { fn zero(self) -> i32; } derive fn make_zero for Zero { fn zero(self) -> i32 = 0; } "
        "derive Read, Zero.use(make_zero) for Count;", default=True, call="a.get() + a.zero()"), 42),
    "derive_wrong_trait": (derived("trait Other {} derive Other.use(by_field) for Count;", call="42"), None),
    "derive_unmarked": (derived("derive Read for Count;", call="42"), None),
    "derive_bad_result": (derived(
        "derive Read.use(by_field) for Count;", method="fn get(*self) -> bool = false;", call="42"), None),
    "derive_ambiguous": (derived(
        "^attrs.derivation.default derive fn other for Read { fn get(*self) -> i32 = 0; } "
        "derive Read for Count;", default=True, call="42"), None),
    "derive_incomplete": (derived("derive Read.use(by_field) for Count;", method="", call="42"), None),
    "derive_overlap": (derived(
        "derive Read for Count; impl Read for Count { fn get(*self) -> i32 = 0; }", default=True), None),
    "trait_ambiguous": (competing("a.get()"), None),
    "trait_explicit": (competing("a.as(Read).get()"), 42),
    "trait_other": (competing("a.as(Alt).get()"), 1),
    "trait_pointer": (reader("fn get(*self) -> i32 = self.n.*;", "a.get()"), 42),
    "trait_value": (
        "trait Compute { fn add(self, n: i32) -> i32; } struct Count { n: i32 } "
        "impl Compute for Count { fn add(self, n: i32) -> i32 = self.n + n; } "
        "fn main() -> i32 { let x = Count { n: 40 } x.add(2) }", 42),
    "trait_static": (
        "trait Factory { fn build(n: i32) -> Self; } struct Count { n: i32 } "
        "impl Factory for Count { fn build(n: i32) -> Self = Count { n: n }; } "
        "fn main() -> i32 { Count.build(42).n }", 42),
    "trait_missing": (reader(""), None),
    "trait_return": (reader("fn get(*self) -> bool = false;"), None),
    "trait_extra": (reader("fn get(*self) -> i32 = self.n.*; fn extra(self) -> i32 = 0;", "a.extra()"), None),
    "trait_unknown_type": ("trait Read { fn get(*self) -> Bad; } fn main() -> i32 = 42;", None),
    "trait_overlap": (
        "trait Marker {} struct Count { n: i32 } impl Marker for Count {} "
        "impl Marker for Count {} fn main() -> i32 = 42;", None),
    "cast_signed": (
        "fn conv(x: i8) -> i32 = x.as(i32); fn main() -> i32 = conv(255u8.as(i8)) + 43;", 42),
    "cast_unsigned": (
        "fn conv(x: u8) -> i32 = x.as(i32); fn main() -> i32 = conv(511u64.as(u8)) - 213;", 42),
    "cast_bool": (
        "fn conv(x: bool) -> i32 = x.as(usize).as(i32); fn main() -> i32 = conv(true) + 41;", 42),
    "cast_bad_target": ("fn bad(x: i32) -> bool = x.as(bool); fn main() -> i32 = 0;", None),
    "cast_bad_source": ('fn main() -> i32 = "x".as(i32);', None),
    "unsigned_compare": (
        "fn higher(x: u8, y: u8) -> bool = x > y; "
        "fn main() -> i32 { if higher(0xffu8, 127) { 42 } else { 1 } }", 42),
    "sized_literals": (
        "fn check(a: i8, b: i16, c: i64, d: u16, e: u32, f: u64) -> bool { "
        "a + 1 == 42 and b == 0o52 and c == 0b10_1010 and d == 65535 and "
        "e > 2147483647 and f > 9223372036854775807 } "
        "fn main() -> i32 { if check(41i8, 42i16, 42i64, 65535u16, 4294967295u32, "
        "18446744073709551615u64) { 42 } else { 1 } }", 42),
    "size_types": (
        "fn ok(x: isize, y: usize) -> bool { x < 43 and y > 41 } "
        "fn main() -> i32 { if ok(42isize, 42usize) { 42 } else { 0 } }", 42),
    "integer_record": (
        "struct Pair { first: u8, second: u64 } "
        "fn ok(p: Pair) -> bool = p.second > 255 and p.first == 42; "
        "fn main() -> i32 { if ok(Pair { first: 42, second: 256 }) { 42 } else { 0 } }", 42),
    "signed_range": ("fn bad() -> i8 = 128; fn main() -> i32 = 0;", None),
    "unsigned_range": ("fn bad() -> u8 = 256u8; fn main() -> i32 = 0;", None),
    "wide_range": ("fn bad() -> u64 = 18446744073709551616u64; fn main() -> i32 = 0;", None),
    "signed_mismatch": ("fn bad() -> u16 = 42i16; fn main() -> i32 = 0;", None),
    "payload_match": (
        "enum Action { idle, inc(i32), add(i32, i32) } "
        "fn apply(a: Action) -> i32 { a match { .idle => 0, .inc(x) => x + 1, .add(x, y) => x + y } } "
        "fn main() -> i32 { apply(.idle) + apply(.inc(1)) + apply(Action.add(19, 21)) }", 42),
    "payload_generic": (
        "enum Item where T { empty, some(T) } struct Pair { a: i32, b: i32 } "
        "fn get(x: Item<Pair>) -> i32 { x match { .some(p) => p.a + p.b, .empty => 0 } } "
        "fn main() -> i32 = get(.some(Pair { a: 19, b: 23 }));", 42),
    "payload_single": (
        "enum One { only(i32) } enum Unit { just } "
        "fn get(x: One, y: Unit) -> i32 { x match { .only(a) => a } } "
        "fn main() -> i32 = get(.only(42), .just);", 42),
    "payload_order": (
        "enum X { nil, both(bool, i32) } "
        "fn get(x: X) -> i32 { x match { .both(ok, n) => if ok { n } else { 0 }, _ => 1 } } "
        "fn main() -> i32 = get(.both(true, 42));", 42),
    "payload_wrong_type": (
        "enum X { nil, some(i32) } fn f(x: X) -> i32 = 0; "
        "fn main() -> i32 = f(.some(false));", None),
    "payload_wrong_qualified": (
        "enum X { nil, some(i32) } fn f(x: X) -> i32 = 0; "
        "fn main() -> i32 = f(X.some(false));", None),
    "payload_missing": (
        "enum X { nil, some(i32) } fn f(x: X) -> i32 = 0; "
        "fn main() -> i32 = f(.some);", None),
    "payload_extra": (
        "enum X { nil, some(i32) } fn f(x: X) -> i32 = 0; "
        "fn main() -> i32 = f(X.some(1, 2));", None),
    "payload_wrong_count": (
        "enum X { nil, both(i32, i32) } fn f(x: X) -> i32 { x match { .both(n) => n, .nil => 0 } } "
        "fn main() -> i32 = f(.nil);", None),
    "multiple_errors": (
        "enum ReadErr { Empty, Invalid } enum WriteErr { Full, Lost } enum IoErr { Failed, Blocked } "
        "fn read(c: bool,) -> ![ReadErr, WriteErr] i32 { "
        "return error ReadErr.Invalid while c; return error WriteErr.Full; } "
        "fn verify(c: bool) -> ![IoErr, WriteErr, ReadErr] void { let _ = read(c,)!; } "
        "fn main() -> i32 { verify(false)! { _ => return 42, } 0 }", 42),
    "error_reorder": (
        "enum AErr { Empty, Invalid } enum BErr { Full, Lost } "
        "fn read() -> ![AErr, BErr] i32 = 42; "
        "fn verify() -> ![BErr, AErr] i32 = read(); "
        "fn main() -> i32 = verify()! { _ => 0, }", 42),
    "empty_error_row": ("fn get() -> ![] i32 = 42; fn main() -> i32 = get();", 42),
    "error_narrowing": (
        "enum ReadErr { Empty, Invalid } enum WriteErr { Full, Lost } "
        "fn get() -> ![ReadErr, WriteErr] i32 = 1; "
        "fn read() -> !ReadErr i32 = get()!; fn main() -> i32 = 0;", None),
    "error_success": (
        "enum ReadErr { Empty, Invalid } "
        "fn get(c: bool) -> !ReadErr i32 { return error ReadErr.Empty while c; 41 } "
        "fn bump(c: bool) -> !ReadErr i32 { get(c)! + 1 } "
        "fn main() -> i32 { bump(false)! { _ => 2, } }", 42),
    "error_propagation": (
        "enum ReadErr { Empty, Invalid } "
        "fn get(c: bool) -> !ReadErr i32 { return error ReadErr.Invalid while c; 7 } "
        "fn verify() -> !ReadErr void { let _ = get(true)!; } "
        "fn main() -> i32 { verify()! { _ => return 42, } 0 }", 42),
    "error_record": (
        "enum ReadErr { Empty, Invalid } struct Pair { a: i32, b: i32 } "
        "fn get() -> !ReadErr Pair { Pair { a: 40, b: 2 } } "
        "fn main() -> i32 { let p = get()! { _ => return 1, } p.a + p.b }", 42),
    "wrong_error": (
        "enum ReadErr { Empty, Invalid } enum WriteErr { Full, Bad } "
        "fn get() -> !ReadErr i32 { return error WriteErr.Full; } fn main() -> i32 = 0;", None),
    "propagate_unhandled": (
        "enum ReadErr { Empty, Invalid } fn get() -> !ReadErr i32 = 42; "
        "fn main() -> i32 = get()!;", None),
    "void_entry": ("fn main() {}", 0),
    "procedure": (
        "fn sink(n: i32) -> void { return while n == 42; } fn call() { sink(42); } "
        "fn main() -> i32 { call(); 42 }", 42),
    "void_branch": (
        "fn main() -> i32 { var x = 1; if x == 1 { x = 42; } x }", 42),
    "void_exit": ("fn main() -> i32 { if true { return 42; } 0 }", 42),
    "void_mismatch": ("fn sink() {} fn main() -> i32 { sink() }", None),
    "discard_tail": ("fn main() -> i32 { 42; }", None),
    "receiver_view": (
        "struct S { n: i32 } impl S { fn address(*self) -> &self *i32 = self.n; } "
        "fn main() -> i32 { let x = S { n: 42 } x.address().* }", 42),
    "recursive_view": (
        "fn pick(p: *i32, n: i32) -> *i32 { if n == 0 { p } else { pick(p, n - 1) } } "
        "fn main() -> i32 { let x = 42; pick(x.ref, 2).* }", 42),
    "forward_escape": (
        "fn bad() -> *i32 { let x = 42; pass(x.ref) } "
        "fn pass(p: *i32) -> *i32 = p; fn main() -> i32 = bad().*;", None),
    "unknown_view": (
        "fn pass(p: *i32) -> &other *i32 = p; fn main() -> i32 = 0;", None),
    "receiver_view_move": (
        "struct S { n: i32 } impl S { fn address(*self) -> &self *i32 = self.n; } "
        "fn read(s: S) -> i32 = s.n; "
        "fn main() -> i32 { let x = S { n: 21 } let p = x.address(); read(x) + p.* }", None),
    "brace_separator": (
        "struct S { n: i32 } fn make() -> S = S { n: 42 } "
        "fn main() -> i32 { let x = make(); x.n }", 42),
    "pointer_field": (
        "struct S { n: i32 } "
        "fn get(p: *S) -> i32 = p.n.*; "
        "fn main() -> i32 { let x = S { n: 42 }; get(x.ref) }", 42),
    "pointer_receiver": (
        "struct Pair { x: i32 } "
        "impl Pair { "
        "    fn new(x: i32) -> Self { Pair { x: x } } "
        "    fn twice(self) -> i32 { self.x + self.x } "
        "    fn read(*self) -> i32 = self.x.*; "
        "} "
        "fn main() -> i32 { let p = Pair.new(14); p.read() + p.twice() }", 42),
    "optional_pointer": (
        "fn f(p: ?*i32) -> i32 { p match { x? => x.*, null => 0 } } "
        "fn main() -> i32 { let n = 42; f(n.ref) }", 42),
    "borrow_scope": (
        "struct S { n: i32 } fn f(x: S) -> i32 = x.n; fn main() -> i32 { let x = S { n: 21 }; let n = if true { let p = x.ref; p.n.* } else { 0 } n + f(x) }", 42),
    "borrow_move": (
        "struct S { n: i32 } "
        "fn consume(x: S) -> i32 = x.n; "
        "fn main() -> i32 { let x = S { n: 21 }; let p = x.ref; let n = consume(x); p.n.* + n }", None),
    "borrow_unused": (
        "struct S { n: i32 } "
        "fn consume(x: S) -> i32 = x.n; "
        "fn main() -> i32 { let x = S { n: 21 }; let p = x.ref; let n = p.n.*; consume(x) + n }", None),
    "borrow_argument": (
        "struct S { n: i32 } "
        "fn f(p: *S, v: S) -> i32 = p.n.* + v.n; "
        "fn main() -> i32 { let x = S { n: 21 }; f(x.ref, x) }", None),
    "borrow_overwrite": (
        "struct S { n: i32 } "
        "fn consume(x: S) -> i32 = x.n; "
        "fn main() -> i32 { var x = S { n: 21 }; let p = x.ref; x = S { n: 42 }; p.n.* }", None),
    "local_escape": (
        "fn bad() -> *i32 { let n = 42; n.ref } fn main() -> i32 = bad().*;", None),
    "methods": ({
        "main.fl": "use model.Pair; fn main() -> i32 = Pair.new(14).scale(3);",
        "model.fl": "impl Pair { pub fn new(x: i32) -> Self { Self { x: x } } "
                    "pub fn scale(self, k: i32) -> i32 = self.x * k; } pub struct Pair { x: i32 }",
    }, 42),
    "distinct_methods": (
        "struct A { n: i32 } struct B { n: i32 } "
        "impl A { fn read(self) -> i32 = self.n; } impl B { fn read(self) -> i32 = self.n * 2; } "
        "fn main() -> i32 { let a = A { n: 2 }; let b = B { n: 20 }; a.read() + b.read() }", 42),
    "method_move": (
        "struct A { n: i32 } impl A { fn read(self) -> i32 = self.n; } "
        "fn main() -> i32 { let a = A { n: 21 }; a.read() + a.read() }", None),
    "method_argument": (
        "struct A { n: i32 } impl A { fn add(self, x: i32) -> i32 = self.n + x; } "
        "fn main() -> i32 { let a = A { n: 21 }; a.add(false) }", None),
    "type_group_error": (
        "enum ReadErr { Empty, Invalid } fn wrap(n: !ReadErr i32) -> ?(!ReadErr i32) { n } "
        "fn main() -> i32 { let x? = wrap(42) else { return 0; } x! { _ => return 1, } }", 42),
    "type_group_optional": (
        "fn get(n: ?((i32))) -> (i32) { let x? = n else { return 0; } x } fn main() -> i32 { get(42) }", 42),
    "type_group_pointer": ("fn get(p: *(i32)) -> i32 { p.* } fn main() -> i32 { let a = 42; get(a.ref) }", 42),
    "type_group_wrong": ("fn get(n: (i32)) -> i32 { n } fn main() -> i32 { get(false) }", None),
    "type_group_unclosed": ("fn main() -> (i32 { 42 }", None),
    "nested_optional": (
        "fn wrap(x: ?i32) -> ??i32 = x; "
        "fn inspect(x: ??i32) -> i32 { x match { null => 1, inner? => inner match { null => 2, n? => n, }, } } "
        "fn main() -> i32 = inspect(null) + inspect(wrap(null)) + inspect(wrap(39));", 42),
    "optional_flow": (
        "fn inc(x: ?i32) -> ?i32 { x? + 1 } "
        "fn get(x: ?i32) -> i32 { let n? = inc(x) else { return 0; } n } "
        "fn main() -> i32 = get(null) + get(41);", 42),
    "optional_branch": (
        "fn make(c: bool) -> ?i32 { if c { 42 } else { null } } "
        "fn read(x: ?i32) -> i32 { x match { n? => n, null => 0, } } "
        "fn main() -> i32 = read(make(false)) + read(make(true));", 42),
    "optional_record": (
        "struct Wrap where T { x: T } fn read(w: Wrap<?i32>) -> i32 { w.x match { v? => v, _ => 1 } } "
        "fn main() -> i32 = read(Wrap<?i32> { x: null }) + read(Wrap<?i32> { x: 41 });", 42),
    "missing_optional_arm": (
        "fn read(x: ?i32) -> i32 { x match { n? => n } } fn main() -> i32 = read(1);", None),
    "wrong_propagation": (
        "fn read(x: ?i32) -> i32 = x?; fn main() -> i32 = read(1);", None),
    "nested_types": ({
        "main.fl": "use data.Wrap; fn get(x: Wrap<Wrap<i32>>) -> i32 = x.item.item; "
                   "fn main() -> i32 = get(Wrap<Wrap<i32>> { item: Wrap<i32> { item: 42 } });",
        "data.fl": "pub struct Wrap where T { item: T }",
    }, 42),
    "substitution": (
        "struct Pair where A, B { a: A, b: B } "
        "fn left(x: Pair<i32, bool>) -> i32 { if x.b { x.a } else { 0 } } "
        "fn right(x: Pair<bool, i32>) -> i32 { if x.a { x.b } else { 0 } } "
        "fn main() -> i32 = left(Pair<i32, bool> { a: 40, b: true }) + right(Pair<bool, i32> { a: true, b: 2 });", 42),
    "type_argument_mismatch": (
        "struct Wrap where T { item: T } fn get(x: Wrap<i32>) -> i32 = x.item; "
        "fn main() -> i32 = get(Wrap<bool> { item: true });", None),
    "wrong_type_arity": (
        "struct Wrap where T { item: T } fn main() -> i32 = Wrap<i32, i32> { item: 42 }.item;", None),
    "record_text": (
        'struct Boxed { text: str, flag: bool } fn f(x: Boxed) -> i32 { if x.flag { 9 } else { 1 } } '
        'fn main() -> i32 = f(Boxed { flag: true, text: "ok" {- data -} });', 9),
    "record": (
        "struct Pair { a: i32, b: bool, c: i32, } "
        "fn sum(p: Pair) -> i32 { if p.b { p.a + p.c } else { p.c } } "
        "fn make(x: i32) -> Pair { Pair { c: x, b: true, a: 1 } } "
        "fn main() -> i32 = sum(make(41));", 42),
    "sibling_move": (nested("read(p.a) + read(p.b)"), 42),
    "read_nested": (nested("p.a.n + p.a.n + p.b.n"), 82),
    "repeated_move": (nested("read(p.a) + read(p.a)"), None),
    "after_move": (nested("read(p.a) + p.a.n"), None),
    "missing_field": (
        "struct A { a: i32, b: i32 } fn main() -> i32 { let x = A { a: 1 }; x.a }", None),
    "duplicate_field": (
        "struct A { a: i32 } fn main() -> i32 { let x = A { a: 1, a: 2 }; x.a }", None),
    "struct_identity": (
        "struct A { a: i32 } struct B { a: i32 } fn f(x: A) -> i32 = x.a; "
        "fn main() -> i32 = f(B { a: 1 });", None),
    "enum_move": (affine("f(x) + f(x)"), None),
    "enum_inspect": (affine("let a = x match { .a => 1, .b => 2 }; a + f(x)"), 2),
    "enum_branch": (affine("if c { f(x) } else { f(x) }"), 1),
    "enum_join": (affine("let n = if c { f(x) } else { 0 }; n + f(x)"), None),
    "enum_reset": (affine("var t = x; let n = f(t); t = .b; n + f(t)"), 3),
    "enum_loop": (affine("var n = 0; while n < 2 { n = n + f(x); } n"), None),
    "variant": ({
        "main.fl": "use model.Tag as T; fn main() -> i32 = select(reverse(T.first)); "
                   "fn select(t: T) -> i32 { t match { .first => 9, .second => 42, .third => 1, } } "
                   "fn reverse(t: T) -> T { t match { .first => .second, _ => .first } }",
        "model.fl": "pub enum Tag { first, second, third, }",
    }, 42),
    "wide_tags": (
        "fn main() -> i32 = choose(.v256); enum Code { "
        + ", ".join(f"v{i}" for i in range(257))
        + " } fn choose(x: Code) -> i32 { x match { .v0 => 0, .v256 => 42, _ => 1 } }", 42),
    "missing_arm": (
        "enum Tag { a, b } fn f(t: Tag) -> i32 { t match { .a => 1 } } fn main() -> i32 = f(.a);", None),
    "wrong_enum": (
        "enum A { a, b } enum B { a, b } fn f(t: A) -> i32 = 0; fn main() -> i32 = f(B.a);", None),
    "bad_variant": (
        "enum A { a, b } fn f(t: A) -> i32 = 0; fn main() -> i32 = f(.c);", None),
    "string_call": (
        'fn identity(s: str) -> str = s; fn consume(s: str) -> i32 = 42; '
        'fn main() -> i32 = consume(identity("é\\0🌲"));', 42),
    "string_phi": (
        'fn choose(p: bool) -> str { if p { "x" } else { "y" } } '
        'fn consume(s: str) -> i32 = 7; '
        'fn main() -> i32 { var t: str = ""; t = choose(true); consume(t) }', 7),
    "wrong_string": ('fn main() -> i32 = "x";', None),
    "bad_escape": ('fn main() -> i32 { let s = "\\x{D800}"; 0 }', None),
    "diamond": ({
        "package.fl": 'pub const PACKAGE = { dependencies: { left: { path: "left" }, right: { path: "right" } } }',
        "src/main.fl": "fn main() -> i32 = left.a() + right.b();",
        "left/package.fl": 'pub const PACKAGE = { dependencies: { common: { path: "../common" } } }',
        "left/src/lib.fl": "pub fn a() -> i32 = common.value();",
        "right/package.fl": 'pub const PACKAGE = { dependencies: { common: { path: ".././common" } } }',
        "right/src/lib.fl": "pub fn b() -> i32 = common.value();",
        "common/package.fl": 'pub const PACKAGE = { name: "common" }',
        "common/src/lib.fl": "pub fn value() -> i32 = 21;",
    }, 42),
    "dep_cycle": ({
        "package.fl": 'pub const PACKAGE = { name: "app", dependencies: { child: { path: "child" } } }',
        "src/main.fl": "fn main() -> i32 = 1;",
        "child/package.fl": 'pub const PACKAGE = { dependencies: { app: { path: ".." } } }',
        "child/src/lib.fl": "pub fn answer() -> i32 = 1;",
    }, None),
    "path_dep": (dependency("pub fn answer() -> i32 = 42;"), 42),
    "hidden_dep": (dependency("fn answer() -> i32 = 42;"), None),
    "incompatible_dep": (dependency("pub fn answer() -> i32 = 42;", "^2.0.0"), None),
    "versioned": ({
        "package.fl": 'const START = "src/main.fl"; pub const PACKAGE = { namespace: "example", name: "demo", version: "1.2.3", entry: START, }',
        "src/main.fl": "use sub.answer; fn main() -> i32 = answer();",
        "src/sub.fl": "pub fn answer() -> i32 = 42;",
    }, 42),
    "default_entry": ({
        "package.fl": 'pub const PACKAGE = { description: "example" }',
        "src/main.fl": "fn main() -> i32 = 7;",
    }, 7),
    "manifest_cycle": ({
        "package.fl": 'const A = B; const B = A; pub const PACKAGE = { entry: A }',
        "src/main.fl": "fn main() -> i32 = 7;",
    }, None),
    "bad_version": ({
        "package.fl": 'pub const PACKAGE = { version: "1.x" }',
        "src/main.fl": "fn main() -> i32 = 7;",
    }, None),
    "bad_entry": ({
        "package.fl": 'pub const PACKAGE = { entry: "../main.fl" }',
        "src/main.fl": "fn main() -> i32 = 7;",
    }, None),
    "comments": ("{- a {- b -} c -} fn main() -> i32 { 40 {- -- -} + 2 }", 42),
    "open_comment": ("fn main() -> i32 = 0; {- a {- b -}", None),
    "wildcard": ({
        "main.fl": "use a.*; use b.*; fn main() -> i32 { answer() }",
        "a.fl": "pub fn answer() -> i32 = 42; pub fn unused() -> i32 = 0;",
        "b.fl": "pub use a.answer; pub fn unused() -> i32 = 1;",
    }, 42),
    "glob_precedence": ({
        "main.fl": "use a.*; use b.answer; fn main() -> i32 { answer() }",
        "a.fl": "pub fn answer() -> i32 = 0;",
        "b.fl": "pub fn answer() -> i32 = 42;",
    }, 42),
    "ambiguous": ({
        "main.fl": "use a.*; use b.*; fn main() -> i32 { answer() }",
        "a.fl": "pub fn answer() -> i32 = 0;",
        "b.fl": "pub fn answer() -> i32 = 1;",
    }, None),
    "public_glob": ({
        "main.fl": "pub use a.*; fn main() -> i32 = 0;",
        "a.fl": "pub fn foo() -> i32 = 1;",
    }, None),
    "parent_import": ({
        "main.fl": "fn main() -> i32 = logic.answer(); fn value() -> i32 = 21;",
        "logic.fl": "use .value; fn answer() -> i32 = value() * 2;",
    }, 42),
    "modules": ({
        "main.fl": "use api.{double as twice}\nfn main() -> i32 { twice(20) + logic.inc(1) }",
        "unused.fl": "pub fn unused() -> i32 = 11;",
        "api.fl": "pub use logic.math.double;",
        "logic/mod.fl": "pub fn inc(x: i32) -> i32 = x + 1;",
        "logic/math.fl": "pub fn double(x: i32) -> i32 = x * 2;",
    }, 42),
    "private_module": ({
        "main.fl": "fn main() -> i32 { logic.hidden() }",
        "logic.fl": "private fn hidden() -> i32 = 42;",
    }, None),
    "module_conflict": ({
        "main.fl": "fn main() -> i32 { 0 }",
        "logic.fl": "fn x() -> i32 = 0;",
        "logic/mod.fl": "fn y() -> i32 = 1;",
    }, None),
    "unreferenced": ({
        "main.fl": "fn main() -> i32 { 0 }",
        "broken.fl": "fn x() -> i32 { 1 + }",
    }, None),
    "missing_import": ({
        "main.fl": "use math.missing; fn main() -> i32 { 0 }",
        "math.fl": "fn other() -> i32 = 0;",
    }, None),
    "escaped-name": ("fn main() -> i32 { 7 }", 7),
    "long_identifier": (
        "fn main() -> i32 { " + "f" * 220 + "() } fn " + "f" * 220 + "() -> i32 { 1 }",
        1,
    ),
    "precedence": ("fn main() -> i32 { 23 - 3 * 4 - 2 }", 9),
    "forward": ("""
        pub fn main() -> i32 { return combine(double(8), 13); }
        fn combine(x: i32, y: i32) -> i32 { x + 2 * y }
        fn double(x: i32) -> i32 { x * 2 }
    """, 42),
    "nested": ("""
        fn zero() -> i32 { 0 }
        -- Exercise zero-argument calls and a repeated parameter.
        fn square(x: i32) -> i32 { x * x }
        fn main() -> i32 { square((5 - zero()) * 2) }
    """, 100),
    "recursive": ("""
        fn fact(n: i32) -> i32 {
            if n <= 1 { 1 } else { n * fact(n - 1) }
        }
        fn main() -> i32 { fact(5) }
    """, 120),
    "nested_branches": ("""
        fn score(x: i32) -> i32 {
            1 + if x < 0 { 10 } else { if x == 0 { 20 } else { 30 } }
        }
        fn main() -> i32 { score(0 - 1) + score(0) + score(1) }
    """, 63),
    "boolean": ("""
        fn choose(x: i32) -> i32 {
            let positive: bool = x > 0;
            let take_it = if positive { x + 1 >= 2 } else { false };
            if (take_it == true) { x } else { 0 }
        }
        fn main() -> i32 { choose(42) + choose(0) }
    """, 42),
    "bad_join": ("fn main() -> i32 { if true { 3 } else { false } }", None),
    "bad_argument": ("fn f(x: i32) -> i32 = x; fn main() -> i32 { f(false) }", None),
    "bad_assignment": ("fn main() -> i32 { var n: i32 = 0; n = true; n }", None),
    "short_circuit": ("""
        fn down(n: i32) -> i32 {
            if n == 0 or n > 0 and down(n - 1) == 1 { 1 } else { 0 }
        }
        fn main() -> i32 {
            let stop = not (down(4) == 0);
            if stop or down(0 - 1) == 0 { 42 } else { 3 }
        }
    """, 42),
    "skipped_type": ("fn main() -> i32 { if false and 1 { 2 } else { 3 } }", None),
    "loop": ("""
        fn sum(limit: i32) -> i32 {
            var n: i32 = 0;
            var total: i32 = 0;
            var active = true;
            while active and n < limit {
                let step = n + 1;
                total = total + step;
                n = step;
                active = n < 6;
            }
            total
        }
        fn main() -> i32 { sum(0) + sum(10) + sum(6) }
    """, 42),
    "branch_store": ("""
        fn choose(n: i32) -> i32 {
            var x: i32 = 1;
            let y = if n == 0 { x = 7; let x = 3; x } else { x = 11; 21 };
            x + y
        }
        fn main() -> i32 { choose(0) + choose(1) }
    """, 42),
    "loop_scope": ("fn main() -> i32 { while false { let x: i32 = 3; } x }", None),
    "loop_type": ("fn main() -> i32 { while 1 {} 0 }", None),
    "guarded_return": ("""
        fn countdown(n: i32) -> i32 {
            return countdown(n - 1) while n > 0;
            return 42;
        }
        fn main() -> i32 { countdown(3) }
    """, 42),
    "nested_loops": ("""
        fn main() -> i32 {
            var n: i32 = 0;
            var total: i32 = 0;
            while n < 10 {
                n = n + 1;
                continue while n <= 2;
                break while n > 5;
                var m: i32 = 0;
                while true {
                    m = m + 1;
                    break while m == 3;
                    total = total + n;
                }
            }
            total
        }
    """, 24),
    "one_arm": ("""
        fn f(n: i32) -> i32 {
            let x = if n == 0 { return 20; } else { n };
            if x < 0 { 0 } else { return x; }
        }
        fn main() -> i32 { f(0) + f(22) }
    """, 42),
    "bad_guard": ("fn main() -> i32 { return 1 while 2; 0 }", None),
    "no_loop": ("fn main() -> i32 { break; }", None),
    "mixed": ("""
        fn pick(flag: bool, x: i32, y: i32) -> i32 {
            if flag { x } else { y }
        }
        fn positive(x: i32) -> bool { x > 0 }
        fn main() -> i32 { pick(positive(3), 42, 0) }
    """, 42),
    "many": (
        "fn many(" + ", ".join(f"x{i}: i32" for i in range(33)) + ") -> i32 = x32; "
        "fn main() -> i32 { many(" + ", ".join(map(str, range(33))) + ") }",
        32,
    ),
    "bad_bool_return": ("fn f(n: i32) -> bool = n; fn main() -> i32 = 0;", None),
    "condition": ("fn main() -> i32 { if 3 { 1 } else { 2 } }", None),
    "locals": ("""
        fn square(n: i32) -> i32 = n * n;
        fn main() -> i32 {
            var x: i32 = square(3);
            let before = x;
            x = x + 2;
            let x = x * 3;
            before + x
        }
    """, 42),
    "immutable": ("fn main() -> i32 { let x: i32 = 1; x = 2; x }", None),
    "unbound": ("fn main() -> i32 { let x: i32 = x; x }", None),
    "unknown": ("fn main() -> i32 { missing(1) }", None),
    "arity": ("fn f(x: i32) -> i32 { x } fn main() -> i32 { f() }", None),
    "operand": ("fn main() -> i32 { 1 + }", None),
    "duplicate": ("fn main() -> i32 { 1 } fn main() -> i32 { 2 }", None),
}


def run(*args, env=None):
    return subprocess.run(args, cwd=ROOT, timeout=90, capture_output=True, env=env)


def compare(reference, candidate, work):
    for name, (source, expected) in CASES.items():
        if isinstance(source, dict):
            path = work / name / "main.fl"
            for relative, text in source.items():
                file = path.parent / relative
                file.parent.mkdir(exist_ok=True, parents=True)
                file.write_text(text)
            if "package.fl" in source:
                path = path.parent
        else:
            path = work / f"{name}.fl"
            path.write_text(source)
        symbols = {}
        for label, compiler, flags in (
            ("rust", reference, ["--sysroot", "library", "--cache-dir", work / "cache"]),
            ("flurry", candidate, []),
        ):
            checked = run(compiler, "check", path, *flags)
            if checked.returncode != (1 if expected is None else 0):
                raise RuntimeError(f"{name}: unexpected check result: {checked}")
            obj = work / f"{name}-{label}.o"
            built = run(compiler, "build", path, "--emit", "object", "-o", obj, *flags)
            if expected is None:
                if path.is_dir():
                    built = run(compiler, "build", path, "-o", obj, *flags)
                if built.returncode != 1 or obj.exists() or not built.stderr:
                    raise RuntimeError(f"{name}: expected rejection, got {built}")
                continue
            exe = obj.with_suffix(".exe")
            if path.is_dir():
                if built.returncode != 1 or obj.exists() or not built.stderr:
                    raise RuntimeError(f"{name}: expected package object rejection: {built}")
                built = run(compiler, "build", path, "-o", exe, *flags)
            built.check_returncode()
            direct = run(compiler, "run", path, *flags)
            if (direct.returncode, direct.stdout, direct.stderr) != (expected, b"", b""):
                raise RuntimeError(f"{name}: unexpected run result: {direct}")
            names = run("llvm-nm", "--defined-only", "--extern-only", "--just-symbol-name", exe if path.is_dir() else obj)
            names.check_returncode()
            symbols[label] = sorted(names.stdout.splitlines())
            if path.is_dir():
                symbols[label] = [s for s in symbols[label] if s.startswith(b"_FL3") or s == b"main"]
            else:
                run("clang", obj, "-o", exe).check_returncode()
            result = run(exe)
            if (result.returncode, result.stdout, result.stderr) != (expected, b"", b""):
                raise RuntimeError(f"{name}: unexpected behavior: {result}")
        if expected is not None and symbols["rust"] != symbols["flurry"]:
            raise RuntimeError(f"{name}: different symbols: {symbols}")
        print(f"{name}: {'rejected' if expected is None else expected}")


def check_c_peer(reference, candidate, work, source, peer):
    for label, compiler in (("rust", reference), ("flurry", candidate)):
        obj = work / f"{source.stem}-{label}.o"
        exe = obj.with_suffix(".exe")
        flags = ["--cache-dir", work / "cache"] if label == "rust" else []
        run(compiler, "build", source, "--sysroot", "library", "--emit", "object", "-o", obj, *flags).check_returncode()
        run("clang", "-O2", obj, peer, "-o", exe).check_returncode()
        result = run(exe)
        if result.returncode != 42:
            raise RuntimeError(f"{label}: {source.stem} C interop failed: {result}")


def check_c_callbacks(reference, candidate, work):
    source = work / "callbacks.fl"
    source.write_text("""^attrs.abi(.c)
pub struct Pair { tag: u8, n: i32 }
typealias Callback = ^attrs.abi(.c) unsafe fn(Pair) -> Pair;
^attrs.abi(.c)
pub unsafe fn advance(x: Pair) -> Pair { Pair { tag: x.tag, n: x.n + 1 } }
^attrs.abi(.c)
unsafe fn exchange(f: Callback) -> Callback;
fn main() -> i32 {
    let f = unsafe { exchange(advance) }
    let result = unsafe { f(Pair { tag: 7u8, n: 40 }) }
    if result.tag == 8u8 { result.n } else { 1 }
}
""")
    peer = work / "exchange.c"
    peer.write_text("""#include <stdint.h>
typedef struct { uint8_t tag; int32_t n; } Pair;
typedef Pair (*Callback)(Pair);
static Callback saved;
static Pair relay(Pair p) {
    if (p.tag != 7 || p.n != 40) return (Pair){0};
    Pair q = saved(p);
    return (Pair){q.tag + 1, q.n + 1};
}
Callback exchange(Callback f) { saved = f; return relay; }
""")
    check_c_peer(reference, candidate, work, source, peer)


def check_c_array(reference, candidate, work):
    source = work / "arrays.fl"
    source.write_text("""^attrs.abi(.c)
unsafe fn inspect(data: *Array<i32, 3>) -> i32;
fn make(n: i32) -> Array<i32, 3> { [n, n + 1, n + 2] }
fn main() -> i32 {
    let a = make(40);
    unsafe { inspect(a.ref) }
}
""")
    peer = work / "inspect.c"
    peer.write_text("""#include <stdint.h>
int32_t inspect(const int32_t (*data)[3]) {
    return (*data)[0] == 40 && (*data)[1] == 41 ? (*data)[2] : 1;
}
""")
    check_c_peer(reference, candidate, work, source, peer)


def check_c_records(reference, candidate, work):
    source = work / "records.fl"
    source.write_text("""^attrs.abi(.c)
pub struct Record { tag: u8, number: i32 }
^attrs.abi(.c)
pub fn adjust(x: Record) -> Record {
    Record { tag: x.tag, number: x.number + 1 }
}
^attrs.abi(.c)
unsafe fn relay(x: Record) -> Record;
fn main() -> i32 {
    let result = unsafe { relay(Record { tag: 7u8, number: 40 }) }
    if result.tag == 8u8 { result.number } else { 1 }
}
""")
    peer = work / "relay.c"
    peer.write_text("""#include <stdint.h>
typedef struct { uint8_t tag; int32_t number; } Record;
extern Record adjust(Record);
Record relay(Record r) {
    if (r.tag != 7 || r.number != 40) return (Record){0};
    Record reply = adjust(r);
    return (Record){reply.tag + 1, reply.number + 1};
}
""")
    check_c_peer(reference, candidate, work, source, peer)


def check_provider(candidate, work):
    # Keep the declaration path intact. Only the evaluated marker changes.
    root = work / "sysroot"
    shutil.copytree(ROOT / "library" / "attrs", root / "attrs")
    shutil.copytree(ROOT / "library" / "builtin", root / "builtin")
    source = work / "provider.fl"
    source.write_text(CASES["nf_storage_array"][0])
    primitives = root / "builtin" / "primitives.fl"
    normal = primitives.read_text()
    primitives.write_text(normal.replace("const Array:", "const Sequence:"))
    arrays = root / "builtin" / "mem" / "array.fl"
    exports = arrays.read_text()
    arrays.write_text(exports.replace("pub use primitives.Array;", "pub use primitives.Sequence as Array;"))
    run(candidate, "build", source, "--sysroot", root, "--emit", "object", "-o", work / "sequence.o").check_returncode()
    primitives.write_text(normal.replace(".Array'builtin", ".SimdStorage'builtin"))
    arrays.write_text(exports)
    run(candidate, "build", source, "--sysroot", root, "--emit", "object", "-o", work / "vector.o").check_returncode()
    primitives.write_text(normal.replace("N: usize", "N: bool"))
    if run(candidate, "check", source, "--sysroot", root).returncode != 1:
        raise RuntimeError("invalid storage signature accepted")
    primitives.write_text(normal)
    source.write_text(SPEC_POINTER.replace("outcomes read", "outcomes builtin.read"))
    run(candidate, "check", source, "--sysroot", root).check_returncode()
    operations = root / "builtin" / "protocols" / "memory.fl"
    original = operations.read_text()
    operations.write_text(original.replace("mem_read(views)", "mem_write(views)"))
    rejected = run(candidate, "check", source, "--sysroot", root)
    if rejected.returncode != 1 or b"outcome" not in rejected.stderr:
        raise RuntimeError(f"expected changed access bound: {rejected}")
    operations.write_text(original)
    source.write_text(derived("derive Read for Count;", default=True))
    run(candidate, "check", source, "--sysroot", root).check_returncode()
    provider = root / "attrs" / "derivation" / "mod.fl"
    provider.write_text(provider.read_text().replace(": true", ": false"))
    rejected = run(candidate, "check", source, "--sysroot", root)
    if rejected.returncode != 1 or b"default" not in rejected.stderr:
        raise RuntimeError(f"expected disabled derivation marker: {rejected}")


def check_locations(candidate, work):
    tree = work / "diagnostics"
    tree.mkdir()
    main = tree / "main.fl"
    main.write_text("fn main() -> i32 = 0;")
    child = tree / "child.fl"
    prefix = "{- é🌲 -} fn f(x: "
    child.write_text("-- header\n" + prefix + "Missing) -> i32 = 0;")
    failed = run(candidate, "check", main)
    location = f"{child}:2:{len(prefix) + 1}:".encode()
    if failed.returncode != 1 or location not in failed.stderr or b"Missing" not in failed.stderr:
        raise RuntimeError(f"incorrect diagnostic location: {failed}")


def check_linking(candidate, work):
    scratch = work / "temporary files"
    scratch.mkdir()
    source = work / "forward.fl"
    exe = work / "linked program"
    env = dict(os.environ, TMPDIR=str(scratch))
    run(candidate, "build", source, "-o", exe, env=env).check_returncode()
    if run(exe).returncode != 42 or any(scratch.iterdir()):
        raise RuntimeError("build result or temporary file cleanup failed")
    failed = run(candidate, "run", source, env=dict(env, LUNA_CC="/bin/false"))
    if failed.returncode != 1 or any(scratch.iterdir()):
        raise RuntimeError(f"linker failure or cleanup mismatch: {failed}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        compare(args.reference.resolve(), args.candidate.resolve(), Path(directory))
        check_c_callbacks(args.reference.resolve(), args.candidate.resolve(), Path(directory))
        check_c_array(args.reference.resolve(), args.candidate.resolve(), Path(directory))
        check_c_records(args.reference.resolve(), args.candidate.resolve(), Path(directory))
        check_provider(args.candidate.resolve(), Path(directory))
        check_locations(args.candidate.resolve(), Path(directory))
        check_linking(args.candidate.resolve(), Path(directory))
