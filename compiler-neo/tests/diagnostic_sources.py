"""Negative programs exercised by the Stage-1 CLI in diagnostics_e2e.py."""

def propagation_cycle(count):
    """Each iteration propagates one edge of the external footprint."""
    declarations = ["pub fn ext() -> u32 { 1u32 }"]
    for i in range(count):
        result = f"f{(i + 1) % count}()"
        if i == count - 1:
            result += "; ext()"
        declarations.append(f"fn f{i}() -> u32 {{ {result} }}")
    return "\n".join(declarations)


NEGATIVE = {
    "E1002": "const x = '1",
    "E1003": '{- unterminated',
    "E1004": 'const tokens = {{ incomplete',
    "E1005": 'const x = "bad\\q";',
    "E1006": 'const x = 0b2;',
    "E1007": 'const x = `;',
    "E1008": "const x = '';",
    "E1009": "const x = 'aa';",
    "E1010": 'fn f() { x ++++++ y }',
    "E2001": 'fn f() { let x 1u32; }',
    "E2002": 'const x = ;',
    "E2003": 'fn f(] {}',
    "E2004": 'fn f(x u32) {}',
    "E2005": 'fn f() { a+b; }',
    "E2007": 'fn f() { if T { field: 1 } { x } }',
    "E2101": '^attrs.packed.bit struct Mask { yes:*u8 }',
    "E2102": 'struct Head { nested:Tail } struct Tail { item:Head }',
    "E2103": 'struct Bad { n:u32, n:u64 }',
    "E2104": 'enum Bad { first, first }',
    "E2105": 'enum Bad { first = 0x10, next = 16 }',
    "E2201": 'struct Item { first:u32 } fn f(x:Item) -> u32 { x.frst }',
    "E2210": 'comptime fn f(x:u32) { let _ = x.ref; }',
    "E2211": '^attrs.packed.bit struct Mask { value:u8 } fn f(x:Mask) -> *u8 { x.value.ref }',
    "E2220": 'fn f(x:u32) -> u32 { (x).use(x) }',
    "E2221": 'enum ReadErr { Empty } fn read() -> !ReadErr u32; fn f() -> u32 { read().use(2u32) }',
    "E2222": 'fn f(b:bool) -> u32 { when { else => 0u32, b => 1u32 } }',
    "E2223": 'fn f(b:bool) -> u32 { inline if b { 1u32 } else { 2u32 } }',
    "E2224": "fn f(x:u32) -> u32 { x'dst_deref }",
    "E2225": 'struct S {} fn f(x:*S) -> S { x.* }',
    "E2226": 'fn f(b:bool) -> bool { b matches ref x }',
    "E2227": 'struct X {} fn f(p:*X) -> bool { p matches ref x }',
    "E2228": 'fn f(b:bool) -> bool { b matches async x }',
    "E2229": "fn f(x:u32) { let _ = x'tuple_indexed; }",
    "E2236": """use builtin.Drop;
struct Pt { x:u32 }
struct Pair { left:Pt, right:Pt }
impl Drop for Pair { fn drop(*self) {} }
fn take(p:Pair) { let Pair { left, right } = p; }""",
    "E2237": 'trait Paint {} struct Item {} fn f(x:Item) { let _ = x.dyn(Paint); }',
    "E2238": 'fn f() -> u8 { 256 }',
    "E2239": 'fn f() -> u32 { 1bad }',
    "E2240": 'enum IoErr { Invalid } fn read() -> !IoErr u32; fn f() -> u32 { read()# { ping() => 0u32 } }',
    "E2241": 'fn f(x:?u32) -> u32 { x? }',
    "E2242": 'effect ping() -> u32; fn f() -> u32 { ping()! { _ => 0u32 } }',
    "E2244": 'fn f() -> u32 { resume 1u32; }',
    "E2245": 'enum ParseErr { Invalid } fn parse() -> !ParseErr u32; fn f() { parse(); }',
    "E2246": 'async effect ping() -> u32; fn f() -> u32 { ping()# { ping() => 0u32 } }',
    "E2247": 'effect ping() -> u32; fn f() -> u32 { ping()# { async ping() => 0u32 } }',
    "E2250": "fn invalid() where outcomes read((1u32 + 2u32)'cell) {}",
    "E2251": "fn invalid(p:u32) where outcomes read(p'refcell) {}",
    "E2252": 'fn invalid(p:*u32) where outcomes read(p) or write(p) {}',
    "E2253": 'spec fn model() -> bool { true } fn f() -> bool { model() }',
    "E2254": 'fn first() -> u32 { first() } fn f(n:u32 = first()) -> u32 { n }',
    "E2260": 'fn apply(cb:fn(u32) -> u32) -> u32 { cb(4u32) } fn run(y:u32) -> u32 { apply(|x| x + y) }',
    "E2261": 'fn f() { let count = 1u32; count = 2u32; }',
    "E2262": 'fn f(p:unsafe fn() -> u32) -> u32 { p() }',
    "E2263": 'fn f(p:*u32) -> usize { p.as(usize) }',
    "E2265": 'struct Item {} fn f(x:Item) { let _ = x.dyn(u32); }',
    "E2266": 'trait Paint {} fn f(x:T) -> u32 where T :- Paint { x.as(Paint).what() }',
    "E2267": 'fn f(x:u32) -> u32 { x } fn bad() -> u32 { f() }',
    "E2268": 'fn f() -> Type { u32 }',
    "E2269": 'fn f() -> bool { true + false }',
    "E2270": 'struct Item { first:u32 } fn f() -> Item { Item {} }',
    "E2271": 'mod api { pub struct Item { private x:u32 } } fn f(i:api.Item) -> u32 { i.x }',
    "E2272": 'union U { a:u32, b:u64 } fn f(u:U) -> u32 { u.a }',
    "E2290": 'fn f(n:u32) -> u32 { n' + ' + 1u32' * 270 + ' }',
    "E2291": 'pure comptime fn step(n:u32) -> u32 { step(n) } const x:u32 = step(1u32);',
    "E2501": """use builtin.compile_error as fail;
comptime fn checked(ok:bool) -> u32 {
    if ok { 9u32 } else { fail("bad operand") }
}
const x:u32 = checked(false);""",
    "E2505": """use builtin.{ImplicitPassing, Context, CallDescription}
struct Expected {}
impl ImplicitPassing<.chosen> for Expected {
    assoc ArgType: Type = bool;
    pure comptime fn pass(caller: Context, callee: Context, calling: CallDescription) -> <|- bool> { '(false) }
}
fn f(implicit chosen:Expected) -> Expected { chosen }
fn run() -> Expected { f() }""",
    "E2301": 'enum Mode { read, write, close } fn f(mode:Mode) -> bool { mode match { .read => true } }',
    "E2502": 'pure comptime fn bad(x:u32) -> u32 { x / 0u32 } fn f() -> u32 { bad(3u32) }',
    "E2503": 'const x:u32 = 1u32 / 0u32;',
    "E2504": 'fn f() { let _ = comptime { 1u32 / 0u32 }; }',
    "E2510": """struct Packet {}
comptime fn install() -> bool {
    let method = meta.FunctionBuilder.new(.size, u32).with_body_source("let n = ;");
    let draft = meta.ImplBuilder.new_inherent(Packet).with_method(method);
    draft.publish() match { _! => true, error _ => false }
}
const ready: bool = install();""",
    "E2511": '^attrs.purity.value_receiver pure fn invalid(p: *u32) -> u32 { p.* }',
    "E2601": 'trait Marker {} struct Item {} impl Marker for Item {} impl Marker for Item {}',
    "E2602": 'trait Family { assoc Map: for<S: Type> Type; } impl Family for i32 { assoc Map: for<S: Type> Type = |x: u32| -> Type { i32 } }',
    "E2901": 'fn f() { break; }',
    "E2902": 'struct X {} impl UnknownTrait for X {}',
    "E3001": 'define many 0 ... { }',
    "E3002": 'define missing 0',
    "E3003": 'define arg(x) { $x } $arg',
    "E3005": 'define again(x) { $again($x) } const v = $again(42);',
    "E3006": 'define again(x) { $again($x + $x) } const v = $again(42);',
    "E3007": '@use nowhere.*;',
    "E3008": 'const missing = @builtin.include_strr("bad");',
    "E3009": '@use builtin.include_str as fetch; @use builtin.include_bytes as fetch;',
    "E3011": '@call { [ ) }',
    "E3012": '@call(,)',
    "E3013": """use meta.macros.{PegNode, TokenBuffer}
use attrs.macros.peg as syntax;
const rules: str = "Entry -> Entry;";
^syntax(rules)
pub comptime fn statement(node: PegNode) -> TokenBuffer {
    node.to_tokens()
}""",
    "E3015": 'const v = @builtin.include_str("not-here");',
    "E3016": 'define bad(x) { $x + * } const value = $bad(1);',
    "E3018": '@call {',
    "E4002": 'mod missing;',
    "E4003": 'fn f(x:u32) { use x.child; }',
    "E4006": 'mod a { pub use .b.f; } mod b { pub use .a.f; }',
    "E4008": 'mod api { pub fn parse() {} } use api.{prse}',
    "E4010": 'pub const UMBRELLA = { name: "example", members: [], tier: 42 }',
    "E4011": 'mod a { pub fn f() {} } mod b { pub fn f() {} } use a.*; use b.*; fn g() { f(); }',
    "E4013": 'mod a { pub fn f() {} } mod b { pub fn f() {} } use a.f; use b.f;',
    "E4014": 'const value = 1; use value.child;',
    "E4015": 'mod api { pub fn go() {} } pub use api.*;',
    "E5001": "fn f() { x'unknown }",
    "E5002": "fn f() { x'refcell(0, 1) }",
    "E5003": 'fn f() where ...Ts {}',
    "E5004": 'fn f(.limit: u32) {}',
    "E5005": 'fn f() { let [head, ...] = items; }',
    "E5006": 'assoc Output: Type;',
    "E5007": 'enum Token { value(.x = T) }',
    "E5008": "struct S { x: , } fn after() {}",
    "E5009": "struct {} fn after() {}",
    "E5010": 'typealias Bad = fn<T: Type> -> Type;',
    "E6002": 'fn f(x:?u32) -> u32 { x }',
    "E6003": """struct Counter { n:u32 }
pure comptime trait Reset { comptime fn reset(self); }
comptime impl Reset for Counter {
    comptime fn reset(self) { self = Counter { n: 0u32 } }
}
comptime fn clear(seed:T) -> T where T :- Reset {
    let value = seed;
    value.reset();
    value
}
const result = clear(Counter { n: 1u32 });""",
    "E6004": 'struct Scalar where quote .allocator:lift u32 = default {} fn f(x:Scalar<.allocator=a>)->Scalar<.allocator=b> where quote .a:lift u32 = default, quote .b:lift u32 = default { x }',
    "E6005": """struct Pt {}
trait Read { fn read(self) -> u32; }
impl Read for Pt { fn read(self) -> u32 { 42u32 } }
comptime fn bad(x:Pt) -> u32 { x.read() }""",
    "E6006": 'effect ping() -> u32; fn f(x:#ping u32) -> u32 { x }',
    "E6007": 'fn f(implicit arg:u32) -> u32 { arg } fn run() -> u32 { f() }',
    "E6008": 'comptime fn Wrap(T: Type) -> Type; fn accept(x: Wrap(u32)) {}',
    "E7306": 'pub fn f() -> *u32 { let x = 1u32; x.ref }',
    "E7307": 'pub fn disjoint(a:*u32,b:*u32) where requires separated(a,b) {} fn alias(n:u32) { disjoint(n.ref,n.ref); }',
    "E7308": 'struct Pt {} trait Read { fn value(self,p:*u32) -> u32 where outcomes empty(); } impl Read for Pt { fn value(self,p:*u32) -> u32 { p.* } }',
    "E7309": propagation_cycle(18),
    "E7405": 'async effect ping() -> u32; fn f() -> #AsyncRuntimeOps u32 { var v = 0u32; do { let a = ping()#; let b = ping()#; a.await + b.await }# { async ping() => { v = 2u32; v } } }',
    "E7406": 'struct Pt {} fn run(x:Pt, flag:bool) { while flag { let _ = x; } }',
    "E7409": 'use builtin.Linear; struct Pt {} impl Linear for Pt {} fn run(x:Pt) {}',
    "E7501": 'pure fn f(p:*u32) { p.* = 1u32; }',
    "E7502": 'unsafe fn raw() -> u32; fn f() -> u32 { raw() }',
    "E7503": 'fn f(x:u32) -> u32 { x / 0u32 }',
    "E7504": 'verified fn run(x:u32) { asserts x == 1u32; }',
    "E7505": 'fn borrow(p:*u8) -> &p str; fn f() -> str { let b = 65u8; borrow(b.ref) }',
    "E8100": 'pub fn main(item: Type) {}',
    "E8102": 'pub fn main(value:T) -> T where T { value }',
    "E8103": """trait Source { typealias Item = Self; }
pub fn main(item: Source.Item) {}""",
    "E8104": """trait Source { assoc Item: Type; }
pub fn main(item: T.as(Source).Item)
where T :- Source
{}""",
    "E8105": """struct Mark where quote storage: lift *u32 { value: u32 }
trait Source where quote storage: lift *u32 { typealias Item = Mark<storage>; }
pub fn main(item: Source.Item) {}""",
    "W2902": 'fn f(ptr:*u32, x:u32) { *ptr = x; }',
    "W2903": 'fn f(pred:bool) { if pred {} { 1u32 } }',
}

# A declaration can be well typed yet still need a concrete IIR entry.
IIR_REPAIRS = {
    "E8100": "pub fn main(item: u32) {}",
    "E8102": "pub fn main(value: u32) -> u32 { 7u32 }",
    "E8103": """struct Source { typealias Item = Self; }
pub fn main(item: Source.Item) {}""",
    "E8104": """trait Source { assoc Item: Type; }
struct Feed {}
impl Source for Feed { assoc Item: Type = u32; }
pub fn main(item: Feed.as(Source).Item) {}""",
    "E8105": """struct Mark where quote storage: lift *u32 { value: u32 }
pub fn main(item: Mark<storage>)
where quote storage: lift *u32
{}""",
}
