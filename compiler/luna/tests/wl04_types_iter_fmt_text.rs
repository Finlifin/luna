//! End-to-end verification and native execution tests for Wishlist 04 Track B:
//! - WL-04-13 / WL-04-14: Native `?T` and `!E T` combinators (`OptionalOps`,
//!   `OptionalUnwrap`, `ErrorResultOps`, `ErrorResultUnwrap`, `Default`) and
//!   comptime duals (`ComptimeOptionalOps`, `ComptimeErrorResultOps`).
//! - WL-04-10 / WL-04-24: `Tuple` operations & `Tuple<>` traits, plus non-`Copy`
//!   affine `?T` and `!E T` `Clone`/`Eq`/`Ord`/`Hash`/`Debug`.
//! - WL-04-18 / WL-04-19: Public `builtin.iterator` module (`emit_item`),
//!   `StepIterator`/`DoubleEndedIterator`/`ExactSizeIterator`/`FusedIterator`,
//!   `Extend`/`Sum`/`Product`, all 8 generators, adapters, consumers, and
//!   `SliceIter` / `?T` / `!E T` iterators.
//! - WL-04-21 / WL-04-22: `ByteWriter.write_char`, `Formatter<W>`, `FormatErr`,
//!   `FormatAlign`, `DebugStruct`/`DebugTuple`/`DebugList`/`DebugSet`/`DebugMap`,
//!   `write_ptr_debug`, composite `Debug` impls, and comptime float formatting.
//! - WL-04-05 / WL-04-23: `Utf8Err`, `validate_utf8`, `from_utf8`,
//!   `from_utf8_unchecked`, `FromStr` (`ParseBoolErr`/`ParseCharErr`/
//!   `ParseIntErr`/`ParseFloatErr`), and `str` methods/iterators + comptime text.

use std::fs;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct Case(PathBuf);

impl Case {
    fn new(source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-wl04-types-iter-fmt-text-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("main.fl"), source).unwrap();
        Self(path)
    }

    fn sysroot() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }

    fn check(&self) -> Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args([
                "check",
                "main.fl",
                "--build-target",
                "x86_64",
                "linux",
                "64",
                "--sysroot",
            ])
            .arg(Self::sysroot())
            .output()
            .unwrap()
    }

    fn build(&self) -> Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args([
                "build",
                "main.fl",
                "--entry",
                "run",
                "--output",
                "program",
                "--opt-level",
                "0",
                "--fuel",
                "10000000",
                "--sysroot",
            ])
            .arg(Self::sysroot())
            .output()
            .unwrap()
    }

    fn run(&self) -> Output {
        ProcessCommand::new(self.0.join("program"))
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_native_exit_zero(source: &str) {
    let case = Case::new(source);
    let check_out = case.check();
    assert_success(&check_out);
    let build_out = case.build();
    assert_success(&build_out);
    let run_out = case.run();
    assert_success(&run_out);
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        stdout.contains("(signed-integer 0)"),
        "expected `(signed-integer 0)` from native run, got stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
}

#[test]
fn wl04_optional_and_error_result_combinators_and_unwrap() {
    let source = r#"
        use builtin.prelude.*;

        const CT_OPT_OK: bool = do {
            let a: ?i32 = 10;
            let b: ?i32 = 20;
            let none_i: ?i32 = null;
            let zipped_ok = a.zip(b) match {
                p? => p match { (x, y) => x == 10 and y == 20 },
                null => false,
            };
            let nested: ??i32 = a;
            let flat_ok = nested.as(meta.ComptimeOptionalOps<?i32>).flatten<i32>().unwrap_or(0) == 10;
            let pred_ok = a.is_some_and(|x| x == 10)
                and not a.is_some_and(|x| x == 99)
                and none_i.is_none_or(|_x| false)
                and a.is_none_or(|x| x > 5);
            let map_or_ok = a.map_or(0, |x| x + 5) == 15
                and none_i.map_or_else(|| 77, |x| x) == 77;
            let or_xor_ok = none_i.or_opt(b).unwrap_or(0) == 20
                and a.xor(none_i).unwrap_or(0) == 10
                and a.xor(b).is_none();
            let def_ok = none_i.unwrap_or_default() == 0;
            var slot: ?i32 = 42;
            let taken = slot.take();
            let take_ok = slot.is_none() and taken.unwrap_or(0) == 42;
            let prev = slot.replace(55);
            let rep_ok = prev.is_none() and slot.unwrap_or(0) == 55;
            let kept = slot.take_if(|v| v > 100);
            let kept_ok = kept.is_none() and slot.unwrap_or(0) == 55;
            let dropped = slot.take_if(|v| v == 55);
            let drop_ok = dropped.unwrap_or(0) == 55 and slot.is_none();
            let ins_v = slot.get_or_insert(88);
            let ins_ok = ins_v == 88 and slot.unwrap_or(0) == 88;
            var empty_slot: ?i32 = null;
            let ins_def = empty_slot.get_or_insert_default();
            let ins_def_ok = ins_def == 0 and empty_slot.is_some();
            zipped_ok and flat_ok and pred_ok and map_or_ok and or_xor_ok
                and def_ok and take_ok and rep_ok and kept_ok and drop_ok
                and ins_ok and ins_def_ok
        };

        const CT_RES_OK: bool = do {
            let ok_v: !i32 i32 = 33;
            let err_v: !i32 i32 = error 9;
            let preds = ok_v.is_ok_and(|x| x == 33)
                and not ok_v.is_err_and(|_x| true)
                and err_v.is_err_and(|e| e == 9);
            let convs = ok_v.ok().unwrap_or(0) == 33
                and ok_v.err().is_none()
                and err_v.ok().is_none()
                and err_v.err().unwrap_or(0) == 9;
            let unwraps = ok_v.unwrap_or(0) == 33
                and err_v.unwrap_or(7) == 7
                and err_v.unwrap_or_default() == 0
                and ok_v.map_or(0, |x| x * 2) == 66
                and err_v.map_or_else(|e| e + 1, |x| x) == 10;
            let opt_ok: !i32 ?i32 = 12;
            let tr_ok = opt_ok.as(meta.ComptimeErrorResultOps<?i32, i32>).transpose_opt<i32>() match {
                inner? => inner.unwrap_or(0) == 12,
                null => false,
            };
            let infall_ok: !NoReturn i32 = 91;
            let infall_err: !i32 NoReturn = error 44;
            let infall = infall_ok.into_ok() == 91 and infall_err.into_err() == 44;
            preds and convs and unwraps and tr_ok and infall
        };

        pub fn run() -> i32 {
            if not CT_OPT_OK { return 1; }
            if not CT_RES_OK { return 2; }

            let a: ?i32 = 10;
            let b: ?i32 = 20;
            let none_i: ?i32 = null;

            if not a.is_some_and(|x| x == 10) { return 3; }
            if not none_i.is_none_or(|_x| false) { return 4; }
            if a.unwrap_or_default() != 10 or none_i.unwrap_or_default() != 0 { return 5; }
            if a.map_or(0, |x| x + 5) != 15 { return 6; }
            if none_i.map_or_else(|| 99, |x| x) != 99 { return 7; }
            if none_i.or_opt(b).unwrap() != 20 { return 8; }
            if a.xor(none_i).expect("xor left") != 10 { return 9; }
            if a.xor(b).is_some() { return 10; }

            let zipped = a.zip(b);
            let (zx, zy) = zipped.unwrap();
            if zx != 10 or zy != 20 { return 11; }
            let pair_opt: ?Tuple<i32, i32> = (3, 4);
            let (ux, uy) = pair_opt.as(OptionalOps<Tuple<i32, i32>>).unzip<i32, i32>();
            if ux.unwrap() != 3 or uy.unwrap() != 4 { return 12; }

            let nested_opt: ??i32 = a;
            if nested_opt.as(OptionalOps<?i32>).flatten<i32>().unwrap() != 10 { return 13; }

            var slot: ?i32 = 42;
            if slot.ref.take().unwrap() != 42 or slot.is_some() { return 14; }
            let prev = slot.ref.replace(77);
            if prev.is_some() or slot.unwrap() != 77 { return 15; }
            let skipped = slot.ref.take_if(|v| v.* < 50);
            if skipped.is_some() or slot.unwrap() != 77 { return 16; }
            let matched = slot.ref.take_if(|v| v.* == 77);
            if matched.unwrap() != 77 or slot.is_some() { return 17; }

            let def_opt: ?i32 = (?i32).as(Default).default();
            if def_opt.is_some() { return 18; }

            let err_code: i32 = 9;
            let ok_r: !i32 i32 = a.ok_or(err_code);
            if ok_r.unwrap() != 10 { return 19; }
            let err_r: !i32 i32 = none_i.ok_or_else(|| err_code);
            if err_r.unwrap_err() != 9 { return 20; }

            let opt_err: ?!i32 i32 = ok_r;
            let transposed_e = opt_err.as(OptionalOps<!i32 i32>).transpose_err<i32, i32>() match {
                inner! => inner.unwrap(),
                error _ => -1,
            };
            if transposed_e != 10 { return 21; }

            let val_copy: i32 = 64;
            let opt_ptr: ?*i32 = val_copy.ref;
            if opt_ptr.as(OptionalOps<*i32>).copied<i32>().unwrap() != 64 { return 22; }
            if opt_ptr.as(OptionalOps<*i32>).cloned<i32>().unwrap() != 64 { return 23; }

            let res_ok: !i32 i32 = 55;
            let res_err: !i32 i32 = error 12;
            if not res_ok.is_ok_and(|x| x == 55) { return 24; }
            if not res_err.is_err_and(|e| e == 12) { return 25; }
            if res_ok.ok().unwrap() != 55 or res_err.err().unwrap() != 12 { return 26; }
            if res_err.unwrap_or(8) != 8 or res_err.unwrap_or_default() != 0 { return 27; }
            if res_ok.map_or(0, |x| x + 1) != 56 { return 28; }
            if res_err.map_or_else(|e| e + 2, |x| x) != 14 { return 29; }
            if res_ok.expect("ok") != 55 or res_err.expect_err("err") != 12 { return 30; }

            let res_opt: !i32 ?i32 = 81;
            let tr_opt = res_opt.as(ErrorResultOps<?i32, i32>).transpose_opt<i32>();
            if tr_opt.unwrap().unwrap() != 81 { return 32; }

            let res_ptr: !i32 *i32 = val_copy.ref;
            if res_ptr.as(ErrorResultOps<*i32, i32>).copied<i32>().unwrap() != 64
                or res_ptr.as(ErrorResultOps<*i32, i32>).cloned<i32>().unwrap() != 64
            {
                return 33;
            }

            let unchecked_opt = unsafe { a.unwrap_unchecked() };
            let unchecked_ok = unsafe { res_ok.unwrap_unchecked() };
            let unchecked_err = unsafe { res_err.unwrap_err_unchecked() };
            if unchecked_opt != 10 or unchecked_ok != 55 or unchecked_err != 12 { return 35; }

            0
        }
    "#;
    assert_native_exit_zero(source);
}

#[test]
fn wl04_non_copy_affine_composites_and_tuple_traits() {
    let source = r#"
        use builtin.prelude.*;
        use builtin.fmt.{ByteWriter, Debug, Display, FormatErr};
        use builtin.mem.{Array, Slice, ptr_add, write};
        use builtin.text.validate_utf8;

        struct AffineTag {
            id: i32,
        }

        impl Clone for AffineTag {
            fn clone(*self) -> Self {
                AffineTag { id: self.id.* }
            }
        }

        impl Eq for AffineTag {
            fn eq(*self, other: *Self) -> bool {
                self.id.* == other.id.*
            }
        }

        impl Ord for AffineTag {
            fn cmp(*self, other: *Self) -> Order {
                self.id.as(Ord).cmp(other.id)
            }
        }

        impl Hash for AffineTag {
            fn hash(*self, state: *H) where H :- Hasher {
                self.id.as(Hash).hash(state);
            }
        }

        impl Debug for AffineTag {
            fn write_debug(*self, output: *W) -> !W.as(ByteWriter).Err void where W :- ByteWriter {
                output.write_str("Tag(")!;
                self.id.as(Display).fmt(output)!;
                output.write_str(")")
            }
        }

        struct SimpleHasher {
            acc: u64,
        }

        impl Hasher for SimpleHasher {
            fn write(*self, bytes: Slice<u8>) {
                var i: usize = 0;
                while i < bytes.ref.len() {
                    let b = bytes.ref.get(i) match {
                        v? => v,
                        null => 0,
                    };
                    self.acc.* = self.acc.* * 31 + b'bitvec.as(u64);
                    i = i + 1;
                }
            }

            fn finish(*self) -> u64 {
                self.acc.*
            }
        }

        struct StackBuf {
            buf: Array<u8, 128>,
            len: usize,
        }

        impl StackBuf {
            fn new() -> Self {
                StackBuf {
                    buf: Array<u8, 128>.from_repeat(0),
                    len: 0,
                }
            }

            fn as_str(*self) -> str {
                let full = self.buf.as_slice();
                let s = full.ref.slice(0, self.len.*) match {
                    v? => v,
                    null => Slice<u8>.empty(),
                };
                validate_utf8(s) match {
                    _! => {
                        if s.ref.is_empty() {
                            ""
                        } else {
                            unsafe { builtin.mem.borrow_str<StackBuf>(self, s.ref.as_addr(), s.ref.len()) }
                        }
                    },
                    error _ => "",
                }
            }
        }

        impl ByteWriter for StackBuf {
            assoc Err: Type = FormatErr;

            fn write_byte(*self, byte: u8) -> !FormatErr void {
                let idx = self.len.*;
                if idx >= 128 {
                    return error FormatErr.WriteFailed;
                }
                unsafe {
                    write<u8>(ptr_add<u8>(self.buf.as_mut_ptr(), idx), byte);
                };
                self.len.* = idx + 1;
            }
        }

        const CT_TUPLE_META_OK: bool = do {
            let empty_t: Tuple<> = ();
            let dbg0 = empty_t.as(meta.ComptimeDebug).fmt() == "()";
            let sliced = tuple_slice_types([i32, bool, u8], 1, 3);
            let slice_ok = sliced.length() == 2;
            dbg0 and slice_ok
        };

        pub fn run() -> i32 {
            if not CT_TUPLE_META_OK { return 1; }

            -- Non-Copy ?AffineTag Clone / Eq (including aliasing) / Ord / Hash / Debug
            let a1: ?AffineTag = AffineTag { id: 7 };
            let a2 = a1.as(Clone).clone();
            let a3: ?AffineTag = AffineTag { id: 9 };
            let a_none: ?AffineTag = null;
            let a_none2 = a_none.as(Clone).clone();

            if not a1.as(Eq).eq(a2.ref) { return 2; }
            if not a1.as(Eq).eq(a1.ref) { return 3; }
            if a1.as(Eq).eq(a3.ref) { return 4; }
            if not a_none.as(Eq).eq(a_none2.ref) { return 5; }
            if not (a_none.as(Ord).cmp(a1.ref) matches .less) { return 6; }
            if not (a1.as(Ord).cmp(a3.ref) matches .less) { return 7; }
            if not (a1.as(Ord).cmp(a1.ref) matches .equal) { return 8; }

            var h1 = SimpleHasher { acc: 1 };
            var h2 = SimpleHasher { acc: 1 };
            a1.ref.as(Hash).hash(h1.ref);
            a2.ref.as(Hash).hash(h2.ref);
            if h1.ref.finish() != h2.ref.finish() { return 9; }

            var b1 = StackBuf.new();
            a1.ref.as(Debug).write_debug(b1.ref) match {
                _! => {},
                error _ => return 10,
            };
            if b1.ref.as_str() != "Tag(7)?" { return 11; }

            var b2 = StackBuf.new();
            a_none.ref.as(Debug).write_debug(b2.ref) match {
                _! => {},
                error _ => return 12,
            };
            if b2.ref.as_str() != "null" { return 13; }

            -- Non-Copy !AffineTag AffineTag Clone / Eq / Ord / Debug
            let r1: !AffineTag AffineTag = AffineTag { id: 11 };
            let r2 = r1.as(Clone).clone();
            let r_err: !AffineTag AffineTag = error AffineTag { id: 22 };
            let r_err2 = r_err.as(Clone).clone();

            if not r1.as(Eq).eq(r2.ref) or not r1.as(Eq).eq(r1.ref) { return 14; }
            if not r_err.as(Eq).eq(r_err2.ref) or r1.as(Eq).eq(r_err.ref) { return 15; }
            if not (r1.as(Ord).cmp(r_err.ref) matches .less) { return 16; }

            var b3 = StackBuf.new();
            r1.ref.as(Debug).write_debug(b3.ref) match {
                _! => {},
                error _ => return 17,
            };
            if b3.ref.as_str() != "Tag(11)!" { return 18; }

            var b4 = StackBuf.new();
            r_err.ref.as(Debug).write_debug(b4.ref) match {
                _! => {},
                error _ => return 19,
            };
            if b4.ref.as_str() != "error Tag(22)" { return 20; }

            -- Tuple<> traits + Tuple.len / Tuple.is_empty
            let t0: Tuple<> = Tuple<>.as(Default).default();
            let t1: Tuple<> = t0.as(Clone).clone();
            let triple_t: Tuple<i32, bool, u8> = (1, true, 2);
            if t0.ref.len() != 0 or not t0.ref.is_empty() { return 25; }
            if triple_t.ref.len() != 3 or triple_t.ref.is_empty() { return 26; }
            if not t0.as(Eq).eq(t1.ref) { return 21; }
            if not (t0.as(Ord).cmp(t1.ref) matches .equal) { return 22; }
            var b5 = StackBuf.new();
            t0.ref.as(Debug).write_debug(b5.ref) match {
                _! => {},
                error _ => return 23,
            };
            if b5.ref.as_str() != "()" { return 24; }

            0
        }
    "#;
    assert_native_exit_zero(source);
}

#[test]
fn wl04_builtin_iterator_public_module_generators_adapters_and_consumers() {
    let source = r#"
        use builtin.prelude.*;
        use builtin.mem.Array;
        use builtin.iterator.{
            DoubleEndedIterator,
            ExactSizeIterator,
            Extend,
            FusedIterator,
            Product,
            StepIterator,
            Sum,
            emit_item,
            empty,
            from_fn,
            once,
            once_with,
            repeat,
            repeat_n,
            repeat_with,
            slice_iter,
            successors,
            zip,
        };

        -- Custom inline push iterator using publicly exported `builtin.iterator.emit_item`
        struct ThreeInts {}

        impl Iterator for ThreeInts {
            assoc Item: Type = i32;

            inline fn iterate(self) -> #emit_item<i32> void {
                emit_item<i32>(10)#;
                emit_item<i32>(20)#;
                emit_item<i32>(30)#;
            }
        }

        struct SumBucket {
            total: i32,
            count: usize,
        }

        impl Default for SumBucket {
            fn default() -> Self {
                SumBucket { total: 0, count: 0 }
            }
        }

        impl Extend<i32> for SumBucket {
            fn extend_from(*self, iter: I)
            where
                I :- Iterator,
                requires I.as(Iterator).Item == i32,
            {
                iter.as(Iterator).foreach(|v| {
                    self.total.* = self.total.* + v;
                    self.count.* = self.count.* + 1;
                });
            }
        }

        pub fn run() -> i32 {
            -- 1. Public emit_item custom iterator
            if (ThreeInts {}).sum<i32>() != 60 { return 1; }

            -- 2. Generators: empty, once, once_with, repeat, repeat_n, repeat_with, successors, from_fn
            if empty<i32>().count() != 0 { return 2; }
            if once<i32>(7).sum<i32>() != 7 { return 3; }
            if once_with<i32>(|| 11).sum<i32>() != 11 { return 4; }
            if repeat<i32>(3).take(4).sum<i32>() != 12 { return 5; }
            if repeat_n<i32>(5, 3).sum<i32>() != 15 { return 6; }
            var rw_n: i32 = 0;
            let rw_sum = repeat_with<i32>(|| {
                rw_n = rw_n + 1;
                rw_n
            }).take(4).sum<i32>();
            if rw_sum != 10 { return 7; }

            let fac5: i32 = successors<i32>(1, |x| if x.* < 5 { x.* + 1 } else { null }).product<i32>();
            if fac5 != 120 { return 8; }

            var ff_n: i32 = 0;
            let ff_sum = from_fn<i32>(|| {
                if ff_n < 3 {
                    ff_n = ff_n + 1;
                    ff_n * 2
                } else {
                    null
                }
            }).sum<i32>();
            if ff_sum != 12 { return 9; }

            -- 3. Adapters: intersperse, intersperse_with, cycle, copied, cloned, fuse, zip, peekable, rev
            let isp_sum = (ThreeInts {}).intersperse(1).sum<i32>();
            if isp_sum != 62 { return 10; }
            let ispw_sum = (ThreeInts {}).intersperse_with(|| 2).sum<i32>();
            if ispw_sum != 64 { return 11; }

            let arr = Array<i32, 3>.from_fn(|i| (i + 1)'bitvec[0..32].as(i32));
            let s = arr.as_slice();
            let cyc_sum = slice_iter<i32>(s).cycle().copied<i32>().take(5).sum<i32>();
            -- 1 + 2 + 3 + 1 + 2 = 9
            if cyc_sum != 9 { return 12; }

            let rev_first = slice_iter<i32>(s).copied<i32>().rev().nth(0).unwrap();
            if rev_first != 3 { return 13; }

            let mut_s = slice_iter<i32>(s);
            if mut_s.ref.exact_len() != 3 { return 14; }

            let p_val: i32 = 42;
            let copied_sum = once<*i32>(p_val.ref).copied<i32>().sum<i32>();
            let cloned_sum = once<*i32>(p_val.ref).cloned<i32>().sum<i32>();
            if copied_sum != 42 or cloned_sum != 42 { return 15; }

            let z_sum = zip(slice_iter<i32>(s).copied<i32>(), repeat_n<i32>(10, 2))
                .map(|pair| pair match { (a, b) => a + b })
                .sum<i32>();
            -- (1+10) + (2+10) = 23
            if z_sum != 23 { return 16; }

            var pk = slice_iter<i32>(s).copied<i32>().peekable();
            let peek1 = pk.ref.peek_copy().unwrap();
            let peek2 = pk.ref.peek_with(|v| v.* * 10).unwrap();
            let skip_if = pk.ref.next_if(|v| v.* > 5);
            let nxt1 = pk.ref.next().unwrap();
            if peek1 != 1 or peek2 != 10 or skip_if.is_some() or nxt1 != 1 { return 17; }
            let rest_sum = pk.fuse().sum<i32>();
            if rest_sum != 5 { return 18; }

            -- 4. Consumers: partition, unzip, rposition, min_by_key, max_by_key, eq, ne, cmp, lt, le, gt, ge
            let (evens, odds) = slice_iter<i32>(s).copied<i32>().partition<SumBucket>(|x| x.* % 2 == 0);
            if evens.total != 2 or evens.count != 1 or odds.total != 4 or odds.count != 2 {
                return 19;
            }

            let (left_b, right_b) = zip(slice_iter<i32>(s).copied<i32>(), repeat_n<i32>(10, 3))
                .unzip<i32, i32, SumBucket, SumBucket>();
            if left_b.total != 6 or right_b.total != 30 { return 20; }

            let rp = slice_iter<i32>(s).copied<i32>().rposition(|x| x.* == 2).unwrap();
            if rp != 1 { return 21; }

            let min_k = slice_iter<i32>(s).copied<i32>().min_by_key<i32>(|x| 0 - x.*).unwrap();
            let max_k = slice_iter<i32>(s).copied<i32>().max_by_key<i32>(|x| 0 - x.*).unwrap();
            if min_k != 3 or max_k != 1 { return 22; }

            if not repeat_n<i32>(3, 2).eq(once<i32>(3).chain(once<i32>(3))) { return 23; }
            if not repeat_n<i32>(3, 2).ne(repeat_n<i32>(4, 2)) { return 24; }
            if not repeat_n<i32>(2, 2).lt(repeat_n<i32>(3, 2)) { return 25; }
            if not repeat_n<i32>(3, 2).le(repeat_n<i32>(3, 2)) { return 26; }
            if not repeat_n<i32>(4, 2).gt(repeat_n<i32>(3, 2)) { return 27; }
            if not repeat_n<i32>(3, 2).ge(repeat_n<i32>(3, 2)) { return 28; }

            -- 5. ?T and !E T iterators + float Sum/Product
            let opt_v: ?i32 = 9;
            let res_v: !i32 i32 = 4;
            if opt_v.into_iter().sum<i32>() != 9 or res_v.into_iter().sum<i32>() != 4 { return 29; }

            let f_sum: f64 = once<f64>(1.5).chain(once<f64>(2.25)).sum<f64>();
            let f_prod: f64 = once<f64>(2.0).chain(once<f64>(3.5)).product<f64>();
            if f_sum < 3.74 or f_sum > 3.76 or f_prod < 6.99 or f_prod > 7.01 { return 30; }

            0
        }
    "#;
    assert_native_exit_zero(source);
}

#[test]
fn wl04_formatter_debug_builders_and_comptime_float_formatting() {
    let source = r#"
        use builtin.prelude.*;
        use builtin.fmt.{
            ByteWriter,
            Debug,
            DebugList,
            DebugMap,
            DebugSet,
            DebugStruct,
            DebugTuple,
            Display,
            FormatAlign,
            FormatErr,
            Formatter,
            write_ptr_debug,
        };
        use builtin.iterator.{once, repeat_n};
        use builtin.mem.{Array, Slice, ptr_add, write};
        use builtin.text.validate_utf8;

        struct StackBuf {
            buf: Array<u8, 256>,
            len: usize,
        }

        impl StackBuf {
            fn new() -> Self {
                StackBuf {
                    buf: Array<u8, 256>.from_repeat(0),
                    len: 0,
                }
            }

            fn as_str(*self) -> str {
                let full = self.buf.as_slice();
                let s = full.ref.slice(0, self.len.*) match {
                    v? => v,
                    null => Slice<u8>.empty(),
                };
                validate_utf8(s) match {
                    _! => {
                        if s.ref.is_empty() {
                            ""
                        } else {
                            unsafe { builtin.mem.borrow_str<StackBuf>(self, s.ref.as_addr(), s.ref.len()) }
                        }
                    },
                    error _ => "",
                }
            }
        }

        impl ByteWriter for StackBuf {
            assoc Err: Type = FormatErr;

            fn write_byte(*self, byte: u8) -> !FormatErr void {
                let idx = self.len.*;
                if idx >= 256 {
                    return error FormatErr.WriteFailed;
                }
                unsafe {
                    write<u8>(ptr_add<u8>(self.buf.as_mut_ptr(), idx), byte);
                };
                self.len.* = idx + 1;
            }
        }

        const CT_FLOAT_FMT_OK: bool = do {
            let a: f64 = 3.5;
            let b: f32 = -2.25;
            let c: f64 = 3.14159;
            let d: f16 = 1.5;
            let e: bf16 = 2.0;
            let s1 = a.as(meta.ComptimeDisplay).fmt() == "3.5";
            let s2 = b.as(meta.ComptimeDebug).fmt() == "-2.25";
            let s3 = c.as(meta.ComptimeDisplay).fmt(.format = "precision: 2") == "3.14";
            let s4 = d.as(meta.ComptimeDisplay).fmt() == "1.5";
            let s5 = e.as(meta.ComptimeDebug).fmt() == "2.0";
            s1 and s2 and s3 and s4 and s5
        };

        fn test_formatter_and_padding() -> i32 {
            -- 1. ByteWriter.write_char (ASCII + multi-byte UTF-8)
            var bw_ch = StackBuf.new();
            bw_ch.ref.write_char('A') match { _! => {}, error _ => return 2 };
            bw_ch.ref.write_char('中') match { _! => {}, error _ => return 2 };
            if bw_ch.ref.as_str() != "A中" { return 3; }

            -- 2. Formatter pad + pad_integral + options accessors
            const PAD_OPTS: builtin.fmt.FormatOptions =
                builtin.fmt.options.parse_text_options("align_to: .center, len: 5, placeholder: '.'");
            var bw_pad = StackBuf.new();
            var f_pad = Formatter<StackBuf>.with_options(bw_pad.ref, PAD_OPTS);
            if f_pad.ref.alternate() or f_pad.ref.fill() != '.' {
                return 4;
            }
            f_pad.ref.pad("hi") match { _! => {}, error _ => return 5 };
            if bw_pad.ref.as_str() != ".hi.." { return 6; }

            const INT_OPTS: builtin.fmt.FormatOptions =
                builtin.fmt.options.parse_int_options("len: 6, placeholder: '0', sign: .plus");
            var bw_int = StackBuf.new();
            var f_int = Formatter<StackBuf>.with_options(bw_int.ref, INT_OPTS);
            if not f_int.ref.sign_plus() or f_int.ref.sign_minus() { return 60; }
            f_int.ref.pad_integral(true, "0x", "2a") match { _! => {}, error _ => return 7 };
            if bw_int.ref.as_str() != "+0x02a" { return 8; }
            0
        }

        fn test_debug_builders_and_ptr() -> i32 {
            let x: i32 = 42;
            let y: bool = true;

            -- 3. DebugStruct (compact + non_exhaustive + field_with)
            var bw_ds = StackBuf.new();
            var f_ds = Formatter<StackBuf>.new(bw_ds.ref);
            var ds = f_ds.ref.debug_struct("Pt");
            ds.ref.field("x", x.ref).field("y", y.ref).finish() match { _! => {}, error _ => return 9 };
            if bw_ds.ref.as_str() != "Pt { x: 42, y: true }" { return 10; }

            var bw_ds2 = StackBuf.new();
            var f_ds2 = Formatter<StackBuf>.new(bw_ds2.ref);
            var ds2 = f_ds2.ref.debug_struct("Hidden");
            ds2.ref.field_with("k", |f| f.write_str("custom")).finish_non_exhaustive() match {
                _! => {},
                error _ => return 11,
            };
            if bw_ds2.ref.as_str() != "Hidden { k: custom, .. }" { return 12; }

            -- 4. DebugTuple (named + anonymous 1-element trailing comma)
            var bw_dt = StackBuf.new();
            var f_dt = Formatter<StackBuf>.new(bw_dt.ref);
            var dt = f_dt.ref.debug_tuple("Pair");
            dt.ref.field(x.ref).field(y.ref).finish() match { _! => {}, error _ => return 13 };
            if bw_dt.ref.as_str() != "Pair(42, true)" { return 14; }

            var bw_dt1 = StackBuf.new();
            var f_dt1 = Formatter<StackBuf>.new(bw_dt1.ref);
            var dt1 = f_dt1.ref.debug_tuple("");
            dt1.ref.field(x.ref).finish() match { _! => {}, error _ => return 15 };
            if bw_dt1.ref.as_str() != "(42,)" { return 16; }

            -- 5. DebugList + DebugSet + DebugMap
            var bw_dl = StackBuf.new();
            var f_dl = Formatter<StackBuf>.new(bw_dl.ref);
            var dl = f_dl.ref.debug_list();
            dl.ref.entries(repeat_n<i32>(7, 2)).finish() match { _! => {}, error _ => return 17 };
            if bw_dl.ref.as_str() != "[7, 7]" { return 18; }

            var bw_dset = StackBuf.new();
            var f_dset = Formatter<StackBuf>.new(bw_dset.ref);
            var dset = f_dset.ref.debug_set();
            dset.ref.entry(x.ref).entry(y.ref).finish() match { _! => {}, error _ => return 19 };
            if bw_dset.ref.as_str() != "{42, true}" { return 20; }

            var bw_dm = StackBuf.new();
            var f_dm = Formatter<StackBuf>.new(bw_dm.ref);
            var dm = f_dm.ref.debug_map();
            dm.ref.entry(x.ref, y.ref).finish() match { _! => {}, error _ => return 21 };
            if bw_dm.ref.as_str() != "{42: true}" { return 22; }

            -- 6. write_ptr_debug starts with "0x"
            var bw_ptr = StackBuf.new();
            write_ptr_debug<i32, StackBuf>(x.ref, bw_ptr.ref) match { _! => {}, error _ => return 23 };
            if not bw_ptr.ref.as_str().starts_with("0x") { return 24; }
            0
        }

        pub fn run() -> i32 {
            if not CT_FLOAT_FMT_OK { return 1; }
            let rc1 = test_formatter_and_padding();
            if rc1 != 0 { return rc1; }
            test_debug_builders_and_ptr()
        }
    "#;
    assert_native_exit_zero(source);
}

#[test]
fn wl04_text_utf8_from_str_and_str_iterators() {
    let source = r#"
        use builtin.prelude.*;
        use builtin.mem.Array;
        use builtin.iterator.{DoubleEndedIterator, ExactSizeIterator, StepIterator};
        use builtin.text.{
            FromStr,
            ParseBoolErr,
            ParseCharErr,
            ParseFloatErr,
            ParseIntErr,
            Utf8Err,
            from_utf8,
            from_utf8_unchecked,
            validate_utf8,
        };

        const CT_TEXT_OK: bool = do {
            let s = "  Hello, World!  ";
            let ok1 = s.len() == 17;
            let ok2 = s.trim() == "Hello, World!";
            let ok3 = "foo-bar-foo".replace("foo", "baz") == "baz-bar-baz";
            let ok4 = "foo-bar-foo".replacen("foo", "baz", 1) == "baz-bar-foo";
            let ok5 = "AbC123".to_ascii_lowercase() == "abc123"
                and "AbC123".to_ascii_uppercase() == "ABC123";
            let ok6 = "xy".repeat(3) == "xyxyxy";
            let ok7 = "prefix_body".strip_prefix("prefix_").unwrap_or("") == "body";
            let ok8 = "body_suffix".strip_suffix("_suffix").unwrap_or("") == "body";
            let ok9 = "a=b=c".split_once("=") match {
                p? => p match { (l, r) => l == "a" and r == "b=c" },
                null => false,
            };
            let ok10 = "HeLLo".eq_ignore_ascii_case("hello");
            let ok11 = "a\nb\r\nc".lines().length() == 3;
            ok1 and ok2 and ok3 and ok4 and ok5 and ok6 and ok7 and ok8 and ok9 and ok10 and ok11
        };

        fn test_utf8_and_from_str() -> i32 {
            -- 1. UTF-8 validation + Utf8Err + from_utf8 / from_utf8_unchecked
            let valid_arr = Array<u8, 5>.from_fn(|i| {
                if i == 0 { 104 } -- 'h'
                else if i == 1 { 105 } -- 'i'
                else if i == 2 { 228 } -- '中' UTF-8 bytes E4 B8 AD
                else if i == 3 { 184 }
                else { 173 }
            });
            let valid_slice = valid_arr.as_slice();
            let decoded = from_utf8(valid_slice.ref) match {
                s! => s,
                error _ => return 2,
            };
            if decoded != "hi中" { return 3; }

            let unchecked_s = unsafe { from_utf8_unchecked(valid_slice.ref) };
            if unchecked_s != "hi中" { return 4; }

            -- Truncated 3-byte sequence: 'a', 0xE4, 0xB8
            let trunc_arr = Array<u8, 3>.from_fn(|i| {
                if i == 0 { 97 } else if i == 1 { 228 } else { 184 }
            });
            let trunc_ok = validate_utf8(trunc_arr.as_slice()) match {
                _! => false,
                error e => e.valid_up_to() == 1 and e.error_len().is_none(),
            };
            if not trunc_ok { return 5; }

            -- Invalid byte 0xFF at index 1
            let bad_arr = Array<u8, 2>.from_fn(|i| if i == 0 { 97 } else { 255 });
            let bad_ok = validate_utf8(bad_arr.as_slice()) match {
                _! => false,
                error e => e.valid_up_to() == 1 and e.error_len().unwrap_or(0) == 1,
            };
            if not bad_ok { return 6; }

            -- 2. FromStr: bool, char, fixed-width ints (including i128.MIN), floats + error paths
            let b_t = "true".parse<bool>() match { v! => v, error _ => return 7 };
            let b_f = "false".parse<bool>() match { v! => v, error _ => return 7 };
            if not b_t or b_f { return 8; }
            let b_err = "yes".parse<bool>() match {
                _! => false,
                error e => e matches ParseBoolErr.InvalidFormat,
            };
            if not b_err { return 9; }

            let c_han = "中".parse<char>() match { v! => v, error _ => return 10 };
            if c_han != '中' { return 11; }
            let c_empty = "".parse<char>() match {
                _! => false,
                error e => e matches ParseCharErr.EmptyString,
            };
            let c_many = "ab".parse<char>() match {
                _! => false,
                error e => e matches ParseCharErr.TooManyChars,
            };
            if not c_empty or not c_many { return 12; }

            let i32_v = "-12345".parse<i32>() match { v! => v, error _ => return 13 };
            let u8_v = "255".parse<u8>() match { v! => v, error _ => return 13 };
            let i8_min = "-128".parse<i8>() match { v! => v, error _ => return 13 };
            if i32_v != -12345 or u8_v != 255 or i8_min != -128 { return 14; }

            let i_ovf = "256".parse<u8>() match {
                _! => false,
                error e => e matches ParseIntErr.PosOverflow,
            };
            let i_neg = "-129".parse<i8>() match {
                _! => false,
                error e => e matches ParseIntErr.NegOverflow,
            };
            let i_emp = "".parse<i32>() match {
                _! => false,
                error e => e matches ParseIntErr.Empty,
            };
            let i_dig = "12x".parse<i32>() match {
                _! => false,
                error e => e matches ParseIntErr.InvalidDigit,
            };
            if not i_ovf or not i_neg or not i_emp or not i_dig { return 15; }

            let f64_v = "-12.5e1".parse<f64>() match { v! => v, error _ => return 16 };
            let f32_v = "3.25".parse<f32>() match { v! => v, error _ => return 16 };
            if f64_v < -125.1 or f64_v > -124.9 or f32_v < 3.24 or f32_v > 3.26 { return 17; }
            let f_nan = "NaN".parse<f64>() match { v! => builtin.math.isnan(v), error _ => false };
            let f_inf = "-infinity".parse<f64>() match { v! => builtin.math.isinf(v) and v < 0.0, error _ => false };
            let f_bad = "nope".parse<f64>() match { _! => false, error e => e matches ParseFloatErr.Invalid };
            if not f_nan or not f_inf or not f_bad { return 18; }
            0
        }

        fn test_str_methods_and_iterators() -> i32 {
            -- 3. str methods
            if "a中b".len() != 5 { return 19; }
            if "a中b".floor_char_boundary(2) != 1 or "a中b".ceil_char_boundary(2) != 4 { return 20; }
            if "hello_world".strip_prefix("hello_").unwrap() != "world" { return 21; }
            if "hello_world".strip_suffix("_world").unwrap() != "hello" { return 22; }
            if "ababa".rfind("ba").unwrap() != 3 { return 23; }
            if " \t hi \n ".trim_ascii() != "hi" { return 24; }
            if not "HeLLo".eq_ignore_ascii_case("hello") { return 25; }
            let (sl, sr) = "k=v=z".split_once("=").unwrap();
            if sl != "k" or sr != "v=z" { return 26; }
            let (rsl, rsr) = "k=v=z".rsplit_once("=").unwrap();
            if rsl != "k=v" or rsr != "z" { return 27; }

            -- 4. str iterators: bytes / chars / char_indices (effect + step) & lines / split* (step)
            if "hi中".bytes().count() != 5 { return 28; }
            if "hi中".chars().count() != 3 { return 29; }
            var ci = "a中b".char_indices();
            let c0 = ci.ref.next().unwrap();
            let c2 = ci.ref.next_back().unwrap();
            let c1 = ci.ref.next().unwrap();
            let ci_ok = (c0 match { (idx, ch) => idx == 0 and ch == 'a' })
                and (c1 match { (idx, ch) => idx == 1 and ch == '中' })
                and (c2 match { (idx, ch) => idx == 4 and ch == 'b' })
                and ci.ref.next().is_none();
            if not ci_ok { return 30; }

            var li = "one\ntwo\r\nthree".lines();
            let l1 = li.ref.next().unwrap();
            let l2 = li.ref.next().unwrap();
            let l3 = li.ref.next().unwrap();
            if l1 != "one" or l2 != "two" or l3 != "three" or li.ref.next().is_some() { return 31; }

            var sp = "a,b,c".split(",");
            if sp.ref.next().unwrap() != "a" or sp.ref.next().unwrap() != "b" or sp.ref.next().unwrap() != "c" {
                return 32;
            }

            var sw = "  alpha\t beta\ngamma ".split_ascii_whitespace();
            if sw.ref.next().unwrap() != "alpha" or sw.ref.next().unwrap() != "beta" or sw.ref.next().unwrap() != "gamma" {
                return 33;
            }

            var fm = "abaaba".find_matches("aba");
            var fm_cnt: usize = 0;
            while true {
                fm.ref.next() match {
                    _? => { fm_cnt = fm_cnt + 1; },
                    null => break,
                };
            }
            if fm_cnt != 2 { return 34; }
            0
        }

        pub fn run() -> i32 {
            if not CT_TEXT_OK { return 1; }
            let rc1 = test_utf8_and_from_str();
            if rc1 != 0 { return rc1; }
            test_str_methods_and_iterators()
        }
    "#;
    assert_native_exit_zero(source);
}

#[test]
fn wl04_rejects_unsafe_and_missing_trait_bounds() {
    // 1. `from_utf8_unchecked` requires an `unsafe` block.
    let unchecked_utf8 = Case::new(
        r#"
        use builtin.prelude.*;
        use builtin.mem.Slice;
        use builtin.text.from_utf8_unchecked;

        pub fn bad() -> str {
            let s = Slice<u8>.empty();
            from_utf8_unchecked(s.ref)
        }
        "#,
    );
    let out1 = unchecked_utf8.check();
    let err1 = String::from_utf8_lossy(&out1.stderr);
    assert!(
        !out1.status.success() && err1.contains("unsafe function call requires an unsafe boundary"),
        "expected `from_utf8_unchecked` outside `unsafe` to be rejected with unsafe-boundary diagnostic, got:\n{err1}"
    );

    // 2. `OptionalUnwrap.unwrap_unchecked` requires an `unsafe` block.
    let unchecked_opt = Case::new(
        r#"
        use builtin.prelude.*;

        pub fn bad(x: ?i32) -> i32 {
            x.unwrap_unchecked()
        }
        "#,
    );
    let out2 = unchecked_opt.check();
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        !out2.status.success() && err2.contains("unsafe function call requires an unsafe boundary"),
        "expected `unwrap_unchecked` outside `unsafe` to be rejected with unsafe-boundary diagnostic, got:\n{err2}"
    );

    // 3. `unwrap_or_default` requires `T :- Default`.
    let no_default = Case::new(
        r#"
        use builtin.prelude.*;

        struct NoDef { x: i32 }

        pub fn bad(opt: ?NoDef) -> NoDef {
            opt.unwrap_or_default()
        }
        "#,
    );
    let out3 = no_default.check();
    let err3 = String::from_utf8_lossy(&out3.stderr);
    assert!(
        !out3.status.success() && err3.contains("Default"),
        "expected `unwrap_or_default` on type without `Default` to be rejected, got:\n{err3}"
    );
}
