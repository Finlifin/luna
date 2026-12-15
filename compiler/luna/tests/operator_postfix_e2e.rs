//! End-to-end compile & native execution tests for the binary operator postfix design:
//! - Saturating arithmetic (`+|`, `-|`, `*|`, `/|`) on unsigned & signed integers (runtime + comptime)
//! - Wrapping arithmetic (`+%`, `-%`, `*%`, `/%`) direct + generic `Add<.postfix = "%">`
//! - Shifts & rotates (`<<`, `>>`, `<<<`, `>>>`) on signed/unsigned integers & `BitVec<N>` (runtime + comptime)
//! - Concat (`++`) unified onto `Add<.postfix = "+">` / `ComptimeAdd<.postfix = "+">` (`BitVec`, `String`, comptime `str`/`List`, pattern `++`)
//! - Custom postfixes (broadcast `+.`/`*.`, custom `*^`, custom `<>` on `Lt`)
//! - Generic bounds & associated `Output` projection (`T.as(Add<.postfix = "|">).Output`)
//! - Negative compile-time rejection for unimplemented postfixes & missing bounds

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_work_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = repo_root()
        .join("target")
        .join("tmp")
        .join(format!("op_postfix_e2e_{label}_{}_{}", std::process::id(), id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn operator_postfix_saturating_wrapping_shifts_rotates_concat_and_custom_e2e() {
    let sysroot = repo_root().join("library");
    let work = fresh_work_dir("all_ops");
    let src = r#"
use std.string.String;
use std.prelude.assert;

fn id_u8(x: u8) -> u8 { x }
fn id_i8(x: i8) -> i8 { x }
fn id_u32(x: u32) -> u32 { x }
fn id_i32(x: i32) -> i32 { x }

-- ── Comptime evaluation of postfix operators ──────────────────────────────

const CT_SAT_U8_ADD: u8 = 250u8 +| 20u8;
const CT_SAT_U8_SUB: u8 = 10u8 -| 25u8;
const CT_SAT_U8_MUL: u8 = 20u8 *| 20u8;
const CT_SAT_U8_DIV: u8 = 250u8 /| 10u8;

const CT_SAT_I8_ADD: i8 = 120i8 +| 20i8;
const CT_SAT_I8_SUB: i8 = -120i8 -| 20i8;
const CT_SAT_I8_MUL_POS: i8 = 100i8 *| 2i8;
const CT_SAT_I8_MUL_NEG: i8 = -100i8 *| 2i8;
const CT_SAT_I8_DIV_OVF: i8 = -128i8 /| -1i8;

const CT_SHL_U32: u32 = 1u32 << 10;
const CT_LSHR_U8: u8 = 0x80u8 >> 4;
const CT_ASHR_I8: i8 = -16i8 >> 2;
const CT_ROTL_U8: u8 = 0x81u8 <<< 1;
const CT_ROTR_U8: u8 = 0x81u8 >>> 1;

const CT_STR_CONCAT: str = "hello " ++ "flurry";

comptime fn ct_list_concat_len() -> usize {
    let a: meta.List<i32> = [1, 2];
    let b: meta.List<i32> = [3, 4, 5];
    let c = a ++ b;
    c.len()
}

const CT_LIST_LEN: usize = ct_list_concat_len();

-- ── Generic postfix trait bounds & associated Output projection ───────────

fn generic_sat_add(a: T, b: T) -> T.as(Add<.postfix = "|">).Output
where
    T :- Add<.postfix = "|">,
{
    a +| b
}

fn generic_wrap_add(a: T, b: T) -> T.as(Add<.postfix = "%">).Output
where
    T :- Add<.postfix = "%">,
{
    a +% b
}

fn generic_cross(a: T, b: T) -> T.as(Mul<.postfix = "^">).Output
where T :- Mul<.postfix = "^">
{
    a *^ b
}

fn generic_shl(a: T, n: u32) -> T.as(Lt<.Rhs = u32, .postfix = "<">).Output
where
    T :- Lt<.Rhs = u32, .postfix = "<">,
{
    a << n
}

-- ── User-defined custom postfixes (broadcast `.`, cross `*^`, custom `<>`) ─

struct Vec2 {
    x: f64,
    y: f64,
}

impl Copy for Vec2 {}
impl Clone for Vec2 {
    fn clone(*self) -> Self { self.* }
}

impl Add for Vec2 {
    assoc Output: Type = Vec2;
    fn add(self, rhs: Vec2) -> Vec2 {
        Vec2 { x: self.x + rhs.x, y: self.y + rhs.y }
    }
}

impl Add<.Rhs = f64, .postfix = "."> for Vec2 {
    assoc Output: Type = Vec2;
    fn add(self, rhs: f64) -> Vec2 {
        Vec2 { x: self.x + rhs, y: self.y + rhs }
    }
}

impl Mul<.Rhs = f64, .postfix = "."> for Vec2 {
    assoc Output: Type = Vec2;
    fn mul(self, rhs: f64) -> Vec2 {
        Vec2 { x: self.x * rhs, y: self.y * rhs }
    }
}

impl Mul<.postfix = "^"> for Vec2 {
    assoc Output: Type = f64;
    fn mul(self, rhs: Vec2) -> f64 {
        self.x * rhs.y - self.y * rhs.x
    }
}

impl Lt<.postfix = ">"> for Vec2 {
    assoc Output: Type = f64;
    fn lt(self, rhs: Vec2) -> f64 {
        self.x * rhs.x + self.y * rhs.y
    }
}

test saturating_comptime_and_runtime {
    assert(CT_SAT_U8_ADD == 255u8);
    assert(CT_SAT_U8_SUB == 0u8);
    assert(CT_SAT_U8_MUL == 255u8);
    assert(CT_SAT_U8_DIV == 25u8);
    assert(CT_SAT_I8_ADD == 127i8);
    assert(CT_SAT_I8_SUB == -128i8);
    assert(CT_SAT_I8_MUL_POS == 127i8);
    assert(CT_SAT_I8_MUL_NEG == -128i8);
    assert(CT_SAT_I8_DIV_OVF == 127i8);

    assert(id_u8(250u8) +| id_u8(20u8) == 255u8);
    assert(id_u8(10u8) -| id_u8(25u8) == 0u8);
    assert(id_u8(20u8) *| id_u8(20u8) == 255u8);
    assert(id_u8(250u8) /| id_u8(10u8) == 25u8);
    -- Precedence: *| (70) binds tighter than +| (60)
    assert(id_u8(10u8) +| id_u8(20u8) *| id_u8(20u8) == 255u8);

    assert(id_i8(120i8) +| id_i8(20i8) == 127i8);
    assert(id_i8(-120i8) -| id_i8(20i8) == -128i8);
    assert(id_i8(100i8) *| id_i8(2i8) == 127i8);
    assert(id_i8(-100i8) *| id_i8(2i8) == -128i8);
    assert(id_i8(-128i8) /| id_i8(-1i8) == 127i8);
}

test shifts_and_rotates_comptime_and_runtime {
    assert(CT_SHL_U32 == 1024u32);
    assert(CT_LSHR_U8 == 8u8);
    assert(CT_ASHR_I8 == -4i8);
    assert(CT_ROTL_U8 == 3u8);
    assert(CT_ROTR_U8 == 192u8);

    assert(id_u8(1u8) << 4 == 16u8);
    assert(id_u8(0x80u8) >> 4 == 8u8);
    assert(id_u8(0x81u8) <<< 1 == 3u8);
    assert(id_u8(0x81u8) >>> 1 == 192u8);

    -- Signed arithmetic right shift preserves sign bit
    assert(id_i8(-8i8) >> 1 == -4i8);
    assert(id_i32(-32i32) >> 3 == -4i32);
    assert(id_i32(1i32) << 5 == 32i32);

    -- Precedence: level 55 sits between == (40) and + (60)
    assert(16u32 == id_u32(1u32) << 4);
    assert(id_u32(1u32) + 2u32 << 2 == 12u32);

    -- BitVec logical shifts & rotates
    let bv: BitVec<8> = 0x81u8'bitvec;
    assert((bv << 1).as(u8) == 0x02u8);
    assert((bv >> 1).as(u8) == 0x40u8);
    assert((bv <<< 1).as(u8) == 0x03u8);
    assert((bv >>> 1).as(u8) == 0xC0u8);
}

test concat_and_patterns {
    assert(CT_STR_CONCAT == "hello flurry");
    assert(CT_LIST_LEN == 5usize);

    -- BitVec concat via ++
    let hi: BitVec<4> = 0xAu8'bitvec[0..4];
    let lo: BitVec<4> = 0x5u8'bitvec[0..4];
    assert((hi ++ lo).as(u8) == 0xA5u8);

    -- Runtime String ++ str via Add<.Rhs = str, .postfix = "+">
    let s = (String.new() ++ "hello") ++ " world";
    assert(s.as_str() == "hello world");

    -- Pattern concat ++
    let tail = "prefix:ok" match {
        "prefix:" ++ rest => rest,
        _ => "bad",
    };
    assert(tail == "ok");
}

test generic_bounds_and_custom_postfixes {
    assert(generic_sat_add(250u8, 20u8) == 255u8);
    assert(generic_sat_add(120i8, 20i8) == 127i8);
    assert(generic_wrap_add(250u8, 20u8) == 14u8);
    assert(generic_shl(1u32, 6) == 64u32);

    -- Explicit trait disambiguation with named postfix
    assert(id_u8(250u8).as(Add<.postfix = "|">).add(20u8) == 255u8);
    assert(id_u8(250u8).as(Add<.postfix = "%">).add(20u8) == 14u8);

    -- Custom Vec2 postfixes
    let a = Vec2 { x: 1.0, y: 2.0 };
    let b = Vec2 { x: 3.0, y: 4.0 };
    let sum = a + b;
    assert(sum.x == 4.0 and sum.y == 6.0);

    let shifted = a +. 10.0;
    assert(shifted.x == 11.0 and shifted.y == 12.0);

    -- Precedence: *. (70) before +. (60)
    let scaled_shifted = a +. 2.0 + (b *. 3.0);
    assert(scaled_shifted.x == 12.0 and scaled_shifted.y == 16.0);

    -- Cross product via *^
    assert(a *^ b == -2.0);
    -- Mul<.Rhs = f64, .postfix = "."> yields Vec2, but this projection yields f64.
    let cross: f64 = generic_cross(a, b);
    assert(cross == -2.0);
    -- Dot product via <> (Lt<.postfix = ">">)
    assert(a <> b == 11.0);
}
"#;
    let file = work.join("op_postfix.fl");
    fs::write(&file, src).unwrap();
    let cache_dir = work.join("cache");
    let out_dir = work.join("out");
    let report = luna::fcu_driver::test_path_fcu(
        &file,
        &sysroot,
        &cache_dir,
        &out_dir,
        luna::fcu_driver::FcuBuildOptions::default(),
    )
    .expect("operator postfix E2E test must compile and pass");
    assert_eq!(report.passed_tests, 4, "expected 4 passing tests: {report:?}");
    assert_eq!(report.failed_tests, 0, "expected 0 failures: {report:?}");
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn unimplemented_postfix_and_missing_bound_are_rejected() {
    let sysroot = repo_root().join("library");
    let work = fresh_work_dir("rejections");
    let cache_dir = work.join("cache");
    let cases = [
        (
            "unknown_postfix_on_u8",
            "fn main() -> u8 { 1u8 +^ 2u8 }",
        ),
        (
            "wrapping_on_float",
            "fn main() -> f64 { 1.0f64 +% 2.0f64 }",
        ),
        (
            "shift_on_float",
            "fn main() -> f64 { 1.0f64 << 2u32 }",
        ),
        (
            "generic_missing_postfix_bound",
            r#"
fn bad(a: T, b: T) -> T.as(Add).Output where T :- Add {
    a +| b
}
fn main() -> u8 { bad(1u8, 2u8) }
"#,
        ),
    ];

    for (label, src) in cases {
        let file = work.join(format!("{label}.fl"));
        fs::write(&file, src).unwrap();
        let check = luna::fcu_driver::check_path_fcu(&file, &sysroot, &cache_dir, 1).unwrap();
        assert!(
            check.has_errors(),
            "{label}: expected compilation failure, but succeeded"
        );
    }
    let _ = fs::remove_dir_all(&work);
}
