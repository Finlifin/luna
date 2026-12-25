//! Wave 1A Tier 1 Sysroot Infrastructure Extraction E2E Verification:
//! 1. `InPlaceStructInit<S>`: zero-copy direct writes to `*MaybeUninit<S>`, reverse-order `Drop`,
//!    `packed.byte` safety, cross-package visibility (`E2271`), and bit-packed rejection (`E2211`).
//! 2. `TupleInit<Es>` & `VariantInit<E, V_IDX>`: out-of-order incremental tuple & enum variant
//!    construction with reverse-order `Drop` and compile-time variant/bounds checking.
//! 3. `Array<T, N>.comptime_from_fn` & `Array<T, N>.from_comptime_list` (1D + 2D `.rodata` LUTs),
//!    plus `meta.math.{bit_u64, low_bits_u64, u8_to_u64}` and `meta.ascii_byte`.
//! 4. Stable `ByteWriter` spare protocol (`reserve_spare`, `spare_ptr`, `advance_spare`) and
//!    default `write_u64_le_prefix` / `write_words2` (both spare fast path and fallback path).
//! 5. `verification.{decode_into_effect, slot_store_effect}` HO-DOSL `spec fn` combinators.

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("compiler dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

fn check_source(name: &str, src: &str) -> (usize, String) {
    let dir = TempDir::new(name);
    let src_path = dir.join("main.fl");
    fs::write(&src_path, src).expect("write source");
    let report = check_path_fcu(&src_path, &sysroot_dir(), shared_cache_dir(), 2)
        .expect("check_path_fcu should not panic");
    (report.error_count, report.diagnostics.join("\n"))
}

fn build_and_run(name: &str, src: &str) -> i32 {
    let dir = TempDir::new(name);
    let src_path = dir.join("main.fl");
    let out_bin = dir.join("app");
    fs::write(&src_path, src).expect("write source");
    let _report = build_path_fcu(
        &src_path,
        &sysroot_dir(),
        shared_cache_dir(),
        &out_bin,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("expected build success for `{name}`, got:\n{e}"));
    let status = Command::new(&out_bin)
        .status()
        .expect("run compiled binary");
    status.code().unwrap_or(-1)
}

fn write_two_pkg_workspace(dir: &Path, provider_lib: &str, consumer_main: &str) -> PathBuf {
    let prov = dir.join("provider");
    let cons = dir.join("consumer");
    fs::create_dir_all(prov.join("src")).expect("mkdir provider");
    fs::create_dir_all(cons.join("src")).expect("mkdir consumer");

    fs::write(
        prov.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.w1a",
    name: "provider",
    version: "0.1.0",
    entry: "src/lib.fl",
}
"#,
    )
    .expect("write provider package.fl");
    fs::write(prov.join("src/lib.fl"), provider_lib).expect("write provider lib.fl");

    fs::write(
        cons.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.w1a",
    name: "consumer",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {
        provider: { namespace: "test.w1a", version: "^0.1.0", path: "../provider" },
    },
}
"#,
    )
    .expect("write consumer package.fl");
    fs::write(cons.join("src/main.fl"), consumer_main).expect("write consumer main.fl");
    cons
}

#[test]
fn w1a_in_place_struct_init_reverse_drop_packed_and_visibility_e2e() {
    let src = r#"
use builtin.mem.MaybeUninit;

enum InitErr { Abort }

struct Tracked {
    pub id: i64,
    pub log: *i64,
}

impl Drop for Tracked {
    fn drop(*self) {
        self.log.*.* = self.log.*.* * 10i64 + self.id.*;
    }
}

struct Triple {
    pub first: Tracked,
    pub second: Tracked,
    pub third: Tracked,
}

^attrs.packed.byte
struct PackedWire {
    pub tag: u8,
    pub payload: Tracked,
}

fn fail_step() -> !InitErr i64 {
    error InitErr.Abort
}

fn partial_in_place_abort(dst: *MaybeUninit<Triple>, log: *i64) -> !InitErr void {
    var guard = meta.InPlaceStructInit<Triple>.new(dst);
    const F0 = Triple.field(.first) match { f? => f, null => meta.compilation.err("m0") }
    const F2 = Triple.field(.third) match { f? => f, null => meta.compilation.err("m2") }
    guard.put(F0, Tracked { id: 1i64, log: log });
    guard.put(F2, Tracked { id: 3i64, log: log });
    -- Overwriting F0 drops old id=1 immediately and replaces with id=4.
    guard.put(F0, Tracked { id: 4i64, log: log });
    if guard.mask_u64() != 5u64 {
        return error InitErr.Abort;
    }
    let _ = fail_step()!;
    let _? = guard.commit() else { return error InitErr.Abort; }
}

fn complete_in_place(dst: *MaybeUninit<Triple>, log: *i64) -> ?void {
    var guard = meta.structs.InPlaceStructInit<Triple>.new(dst);
    const F0 = Triple.field(.first) match { f? => f, null => meta.compilation.err("m0") }
    const F1 = Triple.field(.second) match { f? => f, null => meta.compilation.err("m1") }
    const F2 = Triple.field(.third) match { f? => f, null => meta.compilation.err("m2") }
    guard.put(F2, Tracked { id: 3i64, log: log });
    if not guard.has(F2) or guard.has(F0) or guard.is_complete() {
        return null;
    }
    guard.put(F0, Tracked { id: 1i64, log: log });
    guard.put(F1, Tracked { id: 2i64, log: log });
    if not guard.is_complete() or guard.mask_u64() != 7u64 {
        return null;
    }
    guard.commit()
}

fn packed_abort(dst: *MaybeUninit<PackedWire>, log: *i64) -> !InitErr void {
    var guard = meta.InPlaceStructInit<PackedWire>.new(dst);
    const F_TAG = PackedWire.field(.tag) match { f? => f, null => meta.compilation.err("mt") }
    const F_PAY = PackedWire.field(.payload) match { f? => f, null => meta.compilation.err("mp") }
    guard.put(F_TAG, 7u8);
    guard.put(F_PAY, Tracked { id: 9i64, log: log });
    let _ = fail_step()!;
    unsafe { guard.commit_unchecked(); }
}

fn main() -> i32 {
    -- Test A: overwrite F0 (drops 1), then early `!` drops F2 (3) then F0 (4) => log = 134.
    var log_a: i64 = 0i64;
    var slot_a = unsafe { MaybeUninit<Triple>.uninit() }
    partial_in_place_abort(slot_a.ref, log_a.ref) match {
        _! => return 1i32,
        error _ => {},
    }
    if log_a != 134i64 {
        return 2i32;
    }

    -- Test B: complete in-place commit initializes slot_b with zero premature drops;
    -- assuming init and dropping at scope exit drops 3, 2, 1 => log = 321.
    var log_b: i64 = 0i64;
    do {
        var slot_b = unsafe { MaybeUninit<Triple>.uninit() }
        let _? = complete_in_place(slot_b.ref, log_b.ref) else { return 3i32; }
        if log_b != 0i64 {
            return 4i32;
        }
        let val = unsafe { slot_b.assume_init() }
        if val.first.id != 1i64 or val.second.id != 2i64 or val.third.id != 3i64 {
            return 5i32;
        }
    }
    if log_b != 321i64 {
        return 6i32;
    }

    -- Test C: packed.byte unaligned in-place guard drops initialized payload safely.
    var log_c: i64 = 0i64;
    var slot_c = unsafe { MaybeUninit<PackedWire>.uninit() }
    packed_abort(slot_c.ref, log_c.ref) match {
        _! => return 7i32,
        error _ => {},
    }
    if log_c != 9i64 {
        return 8i32;
    }

    0i32
}
"#;
    assert_eq!(build_and_run("w1a_in_place_struct_init_e2e", src), 0);

    // Negative 1: cross-package private field InPlaceStructInit.put rejected with E2271.
    let provider_lib = r#"
pub struct Secret {
    pub open: i64,
    private hidden: i64,
}
"#;
    let consumer_src = r#"
use builtin.mem.MaybeUninit;
use provider.Secret;
fn main() -> i32 {
    var slot = unsafe { MaybeUninit<Secret>.uninit() }
    var g = meta.InPlaceStructInit<Secret>.new(slot.ref);
    const F = Secret.fields(.include_private = true)[1];
    g.put(F, 42i64);
    0i32
}
"#;
    let dir = TempDir::new("w1a_in_place_vis_neg");
    let cons = write_two_pkg_workspace(dir.as_path(), provider_lib, consumer_src);
    let report = check_path_fcu(&cons, &sysroot_dir(), shared_cache_dir(), 2)
        .expect("check_path_fcu should not panic");
    let diags = report.diagnostics.join("\n");
    assert!(
        report.error_count > 0 && diags.contains("2271"),
        "InPlaceStructInit on private field must fail with E2271, got {} errors:\n{diags}",
        report.error_count
    );

    // Negative 2: bit-packed struct InPlaceStructInit.put rejected with E2211.
    let bit_packed_src = r#"
use builtin.mem.MaybeUninit;
^attrs.packed.bit
struct Bits { pub a: u8, pub b: bool }
fn main() -> i32 {
    var slot = unsafe { MaybeUninit<Bits>.uninit() }
    var g = meta.InPlaceStructInit<Bits>.new(slot.ref);
    const F = Bits.field(.a) match { f? => f, null => meta.compilation.err("ma") }
    g.put(F, 1u8);
    0i32
}
"#;
    let (e2, d2) = check_source("w1a_in_place_bit_packed_neg", bit_packed_src);
    assert!(
        e2 > 0 && d2.contains("2211"),
        "expected E2211 on bit-packed InPlaceStructInit.put:\n{d2}"
    );
}

#[test]
fn w1a_tuple_init_and_variant_init_e2e() {
    let src = r#"
enum InitErr { Abort }

struct Tracked {
    pub id: i64,
    pub log: *i64,
}

impl Drop for Tracked {
    fn drop(*self) {
        self.log.*.* = self.log.*.* * 10i64 + self.id.*;
    }
}

enum Msg {
    empty,
    pair(Tracked, Tracked),
    labeled { a: Tracked, b: Tracked, c: Tracked },
}

fn fail_step() -> !InitErr i64 {
    error InitErr.Abort
}

fn partial_tuple_abort(log: *i64) -> !InitErr Tuple<Tracked, Tracked, Tracked> {
    var tb = meta.TupleInit<[Tracked, Tracked, Tracked]>.new();
    tb.put(0usize, Tracked { id: 1i64, log: log });
    tb.put(2usize, Tracked { id: 3i64, log: log });
    let _ = fail_step()!;
    tb.finish() match {
        v? => v,
        null => error InitErr.Abort,
    }
}

fn complete_tuple(log: *i64) -> ?Tuple<Tracked, Tracked> {
    var tb = meta.TupleInit<.Es = [Tracked, Tracked]>.new();
    tb.put(1usize, Tracked { id: 2i64, log: log });
    if not tb.has(1usize) or tb.has(0usize) or tb.is_complete() {
        return null;
    }
    tb.put(0usize, Tracked { id: 1i64, log: log });
    if not tb.is_complete() or tb.mask_u64() != 3u64 {
        return null;
    }
    tb.finish()
}

fn partial_variant_abort(log: *i64) -> !InitErr Msg {
    const V = Msg.variant(.labeled) match { v? => v, null => meta.compilation.err("mv") }
    const V_IDX: usize = V.index();
    const F0 = V.fields()[0];
    const F2 = V.fields()[2];
    var vb = meta.VariantInit<Msg, V_IDX>.new();
    vb.put(F0, Tracked { id: 1i64, log: log });
    vb.put(F2, Tracked { id: 3i64, log: log });
    let _ = fail_step()!;
    vb.finish() match {
        m? => m,
        null => error InitErr.Abort,
    }
}

fn complete_named_variant(log: *i64) -> ?Msg {
    const V = Msg.variant(.labeled) match { v? => v, null => meta.compilation.err("mv") }
    const V_IDX: usize = V.index();
    const F0 = V.fields()[0];
    const F1 = V.fields()[1];
    const F2 = V.fields()[2];
    var vb = meta.enums.VariantInit<Msg, V_IDX>.new();
    vb.put(F2, Tracked { id: 3i64, log: log });
    vb.put(F0, Tracked { id: 1i64, log: log });
    if vb.is_complete() or not vb.has(F2) or vb.has(F1) {
        return null;
    }
    vb.put(F1, Tracked { id: 2i64, log: log });
    if not vb.is_complete() or vb.mask_u64() != 7u64 {
        return null;
    }
    vb.finish()
}

fn complete_tuple_variant(log: *i64) -> ?Msg {
    const V = Msg.variant(.pair) match { v? => v, null => meta.compilation.err("mp") }
    const V_IDX: usize = V.index();
    var vb = meta.VariantInit<Msg, V_IDX>.new();
    vb.put_index(1usize, Tracked { id: 8i64, log: log });
    vb.put_index(0usize, Tracked { id: 7i64, log: log });
    vb.finish()
}

fn complete_unit_variant() -> ?Msg {
    const V = Msg.variant(.empty) match { v? => v, null => meta.compilation.err("me") }
    const V_IDX: usize = V.index();
    var vb = meta.VariantInit<Msg, V_IDX>.new();
    if not vb.is_complete() {
        return null;
    }
    vb.finish()
}

fn main() -> i32 {
    -- 1. TupleInit partial abort drops 3 then 1 (never 2).
    var log1: i64 = 0i64;
    partial_tuple_abort(log1.ref) match {
        _! => return 1i32,
        error _ => {},
    }
    if log1 != 31i64 {
        return 2i32;
    }

    -- 2. TupleInit complete + unit TupleInit.
    var log2: i64 = 0i64;
    do {
        let t? = complete_tuple(log2.ref) else { return 3i32; }
        let (t0, t1) = t;
        if log2 != 0i64 or t0.id != 1i64 or t1.id != 2i64 {
            return 4i32;
        }
    }
    if log2 != 21i64 {
        return 5i32;
    }
    let unit_b = meta.TupleInit<[]>.new();
    let _? = unit_b.finish() else { return 6i32; }

    -- 3. VariantInit partial abort drops 3 then 1 (never 2).
    var log3: i64 = 0i64;
    partial_variant_abort(log3.ref) match {
        _! => return 7i32,
        error _ => {},
    }
    if log3 != 31i64 {
        return 8i32;
    }

    -- 4. VariantInit named variant complete + drop at scope exit.
    var log4: i64 = 0i64;
    do {
        let m? = complete_named_variant(log4.ref) else { return 9i32; }
        if log4 != 0i64 {
            return 10i32;
        }
        m match {
            .labeled { a, b, c } => {
                if a.id != 1i64 or b.id != 2i64 or c.id != 3i64 {
                    return 11i32;
                }
            },
            _ => return 12i32,
        }
    }
    if log4 != 321i64 {
        return 13i32;
    }

    -- 5. VariantInit tuple variant + unit variant.
    var log5: i64 = 0i64;
    do {
        let m? = complete_tuple_variant(log5.ref) else { return 14i32; }
        m match {
            .pair(x, y) => {
                if x.id != 7i64 or y.id != 8i64 {
                    return 15i32;
                }
            },
            _ => return 16i32,
        }
    }
    if log5 != 87i64 {
        return 17i32;
    }
    let u? = complete_unit_variant() else { return 18i32; }
    u match {
        .empty => {},
        _ => return 19i32,
    }
    0i32
}
"#;
    assert_eq!(build_and_run("w1a_tuple_and_variant_init_e2e", src), 0);

    // Negative 1: VariantInit with mismatched VariantFieldOf variant index rejected.
    let mismatch_src = r#"
enum E {
    a(i64),
    b(i64),
}
fn main() -> i32 {
    const VA = E.variant(.a) match { v? => v, null => meta.compilation.err("ma") }
    const VB = E.variant(.b) match { v? => v, null => meta.compilation.err("mb") }
    const VA_IDX: usize = VA.index();
    const FB0 = VB.fields()[0];
    var vb = meta.VariantInit<E, VA_IDX>.new();
    vb.put(FB0, 1i64);
    0i32
}
"#;
    let (e1, d1) = check_source("w1a_variant_init_mismatch_neg", mismatch_src);
    assert!(
        e1 > 0,
        "VariantInit.put with field from wrong variant must fail statically:\n{d1}"
    );

    // Negative 2: VariantInit with out-of-bounds variant index rejected with E2202.
    let oob_src = r#"
enum E { a }
fn main() -> i32 {
    var vb = meta.VariantInit<E, 5usize>.new();
    let _ = vb.finish();
    0i32
}
"#;
    let (e2, d2) = check_source("w1a_variant_init_oob_neg", oob_src);
    assert!(
        e2 > 0 && d2.contains("2202"),
        "expected E2202 for out-of-bounds VariantInit index:\n{d2}"
    );
}

#[test]
fn w1a_comptime_array_rodata_and_meta_helpers_e2e() {
    let src = r#"
pure comptime fn hex_nibble(i: usize) -> u8 {
    when {
        i >= 0x30usize and i <= 0x39usize => (i - 0x30usize).as(u8),
        i >= 0x41usize and i <= 0x46usize => (i - 0x41usize + 10usize).as(u8),
        i >= 0x61usize and i <= 0x66usize => (i - 0x61usize + 10usize).as(u8),
        else => 0xFFu8,
    }
}

const HEX_1D: Array<u8, 256usize> = Array<u8, 256usize>.comptime_from_fn(|i| hex_nibble(i));

static LUT_2D: Array<Array<u8, 16usize>, 16usize> = Array<Array<u8, 16usize>, 16usize>.comptime_from_fn(|r| {
    Array<u8, 16usize>.comptime_from_fn(|c| hex_nibble(r * 16usize + c))
});

const FROM_LIST: Array<u32, 4usize> = Array<u32, 4usize>.from_comptime_list([10u32, 20u32, 30u32, 40u32]);

pure comptime fn check_meta_helpers() -> i32 {
    if meta.math.bit_u64(0) != 1u64 { return 1i32; }
    if meta.math.bit_u64(5) != 32u64 { return 2i32; }
    if meta.math.bit_u64(63) != 0x8000000000000000u64 { return 3i32; }
    if meta.math.bit_u64(-1) != 0u64 or meta.math.bit_u64(64) != 0u64 { return 4i32; }

    if meta.math.low_bits_u64(-2) != 0u64 or meta.math.low_bits_u64(0) != 0u64 { return 5i32; }
    if meta.math.low_bits_u64(1) != 1u64 or meta.math.low_bits_u64(4) != 15u64 { return 6i32; }
    if meta.math.low_bits_u64(63) != 0x7FFFFFFFFFFFFFFFu64 { return 7i32; }
    if meta.math.low_bits_u64(64) != 0xFFFFFFFFFFFFFFFFu64 or meta.math.low_bits_u64(99) != 0xFFFFFFFFFFFFFFFFu64 { return 8i32; }

    if meta.math.u8_to_u64(0u8) != 0u64 or meta.math.u8_to_u64(255u8) != 255u64 { return 9i32; }

    if meta.ascii_byte("ABC", 0) != 65u8 or meta.data.ascii_byte("ABC", 2) != 67u8 { return 10i32; }
    if meta.ascii_byte("ABC", -1) != 0u8 or meta.ascii_byte("ABC", 3) != 0u8 { return 11i32; }
    0i32
}

fn main() -> i32 {
    const H: i32 = check_meta_helpers();
    if H != 0i32 {
        return H;
    }
    if HEX_1D[0x30usize].* != 0u8 or HEX_1D[0x46usize].* != 15u8 or HEX_1D[0x61usize].* != 10u8 or HEX_1D[0usize].* != 0xFFu8 {
        return 20i32;
    }
    if LUT_2D[3usize][9usize].* != 9u8 or LUT_2D[4usize][1usize].* != 10u8 or LUT_2D[6usize][6usize].* != 15u8 or LUT_2D[0usize][0usize].* != 0xFFu8 {
        return 21i32;
    }
    if FROM_LIST[0usize].* != 10u32 or FROM_LIST[3usize].* != 40u32 {
        return 22i32;
    }
    0i32
}
"#;
    assert_eq!(build_and_run("w1a_comptime_array_helpers_e2e", src), 0);

    // Negative: list length mismatch in Array.from_comptime_list fails statically.
    let bad_len_src = r#"
const BAD: Array<u32, 4usize> = Array<u32, 4usize>.from_comptime_list([1u32, 2u32]);
fn main() -> i32 {
    if BAD[0usize].* == 1u32 { 0i32 } else { 1i32 }
}
"#;
    let (errs, diags) = check_source("w1a_array_from_list_len_mismatch_neg", bad_len_src);
    assert!(
        errs > 0 && diags.contains("does not match Array length"),
        "expected compile error for Array.from_comptime_list length mismatch, got:\n{diags}"
    );
}

#[test]
fn w1a_byte_writer_spare_and_verification_combinators_e2e() {
    let src = r#"
use builtin.fmt.ByteWriter;
use builtin.mem.ptr_add;

enum BufErr { Full }

struct SpareBuf {
    data: Array<u8, 32usize>,
    len: usize,
}

impl SpareBuf {
    fn new() -> SpareBuf {
        SpareBuf { data: Array<u8, 32usize>.from_repeat(0u8), len: 0usize }
    }
}

impl ByteWriter for SpareBuf {
    assoc Err: Type = BufErr;

    spec fn spare_view(*self) -> MemoryView {
        self.data
    }

    fn write_byte(*self, byte: u8) -> !BufErr void {
        if self.len.* >= 32usize {
            return error BufErr.Full;
        }
        self.data[self.len.*].* = byte;
        self.len.* = self.len.* + 1usize;
    }

    unsafe fn reserve_spare(*self, min_bytes: usize) -> !BufErr bool {
        if self.len.* + min_bytes > 32usize {
            return error BufErr.Full;
        }
        true
    }

    unsafe fn spare_ptr(*self) -> &Self.as(ByteWriter).spare_view(self) ?*u8 {
        ptr_add(self.data.as_mut_ptr(), self.len.*)
    }

    unsafe fn advance_spare(*self, written: usize) -> void {
        self.len.* = self.len.* + written;
    }
}

struct FallbackBuf {
    data: Array<u8, 32usize>,
    len: usize,
}

impl FallbackBuf {
    fn new() -> FallbackBuf {
        FallbackBuf { data: Array<u8, 32usize>.from_repeat(0u8), len: 0usize }
    }
}

impl ByteWriter for FallbackBuf {
    assoc Err: Type = BufErr;

    fn write_byte(*self, byte: u8) -> !BufErr void {
        if self.len.* >= 32usize {
            return error BufErr.Full;
        }
        self.data[self.len.*].* = byte;
        self.len.* = self.len.* + 1usize;
    }
}

struct Cursor {
    pub pos: usize,
    pub src: str,
}

fn decode_str_into(cur: *Cursor, dst: *str) -> &cur.src.* void
where
    outcomes decode_into_effect(cur, cur.src.*, dst),
{
    cur.pos.* = cur.pos.* + 1usize;
    dst.* = cur.src.*;
}

fn store_slot(slot: *str, value: str) -> void
where
    outcomes verification.slot_store_effect(slot, value'reach, value'cell),
{
    slot.* = value;
}

fn main() -> i32 {
    -- Test ByteWriter fast spare path & byte fallback path identically.
    -- Little-endian bytes of 0x0807060504030201 = [1,2,3,4,5,6,7,8]
    -- Little-endian bytes of 0x100F0E0D0C0B0A09 = [9,10,11,12,13,14,15,16]
    let w0: u64 = 0x0807060504030201u64;
    let w1: u64 = 0x100F0E0D0C0B0A09u64;

    var fast = SpareBuf.new();
    fast.as(ByteWriter).write_u64_le_prefix(w0, 0usize) match { _! => {}, error _ => return 1i32 }
    fast.as(ByteWriter).write_u64_le_prefix(w0, 5usize) match { _! => {}, error _ => return 2i32 }
    fast.as(ByteWriter).write_words2(w0, w1, 11usize) match { _! => {}, error _ => return 3i32 }
    fast.as(ByteWriter).write_words2(w0, w1, 3usize) match { _! => {}, error _ => return 4i32 }

    var slow = FallbackBuf.new();
    slow.as(ByteWriter).write_u64_le_prefix(w0, 0usize) match { _! => {}, error _ => return 5i32 }
    slow.as(ByteWriter).write_u64_le_prefix(w0, 5usize) match { _! => {}, error _ => return 6i32 }
    slow.as(ByteWriter).write_words2(w0, w1, 11usize) match { _! => {}, error _ => return 7i32 }
    slow.as(ByteWriter).write_words2(w0, w1, 3usize) match { _! => {}, error _ => return 8i32 }

    if fast.len != 19usize or slow.len != 19usize {
        return 9i32;
    }
    var i: usize = 0usize;
    while i < 19usize {
        if fast.data[i].* != slow.data[i].* {
            return 10i32;
        }
        i = i + 1usize;
    }
    -- Verify exact bytes: [1,2,3,4,5] ++ [1,2,3,4,5,6,7,8,9,10,11] ++ [1,2,3]
    if fast.data[0usize].* != 1u8 or fast.data[4usize].* != 5u8 or fast.data[5usize].* != 1u8 or fast.data[15usize].* != 11u8 or fast.data[18usize].* != 3u8 {
        return 11i32;
    }

    -- Test verification combinators.
    var cur = Cursor { pos: 0usize, src: "hello" }
    var out: str = "";
    decode_str_into(cur.ref, out.ref);
    if cur.pos != 1usize or out != "hello" {
        return 12i32;
    }
    var slot: str = "";
    store_slot(slot.ref, "world");
    if slot != "world" {
        return 13i32;
    }
    0i32
}
"#;
    assert_eq!(build_and_run("w1a_writer_and_verification_e2e", src), 0);
}
