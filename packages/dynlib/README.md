# dynlib

`Library` owns one `std.ffi.c.DynamicLib` reference. Its field's `Drop` closes
the handle once. `contains` checks a name, `optional` returns a nullable
typed binding, and `require` returns `LoaderErr.MissingSymbol` on absence.
Empty strings and embedded NUL bytes are rejected before calling the loader.

```flurry
use dynlib.{Library, LoaderErr}

typealias AbsFn = ^attrs.abi(.c) fn(i32) -> i32;

fn example() -> !LoaderErr i32 {
    -- Trusted glibc on Linux. int abs(int) accepts this input.
    let lib = unsafe { Library.open("libc.so.6") }!;
    let binding = unsafe { lib.require("abs", AbsFn) }!;
    let abs_fn = unsafe { binding.get() }
    abs_fn(-53i32)
}
```

The loader is POSIX-only and the native example uses Linux glibc. Only open
trusted libraries with a trusted loader search path. Constructors and
destructors execute foreign code. The caller must supply the exact C function
signature and obey all foreign preconditions. `Binding<F>` and its function
borrow the library. Pointers returned from foreign calls may also require
the library to stay loaded.

Run `luna test packages/dynlib --sysroot library`. The separate rejection
fixture `luna check packages/dynlib/tests/escape_symbol --sysroot library`
must report E7306 for returning a binding from a local library.
