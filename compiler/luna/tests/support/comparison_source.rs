// Isolated fixtures reuse the real centralized primitive bindings.
concat!(
    "mod primitives {\n",
    include_str!("../../../../library/builtin/primitives.fl"),
    "\n}\n",
    include_str!("../../../../library/builtin/numeric/comparison.fl"),
    "\nmod builtin {pub use primitives.{Any, BitVec, Continuation, Float, Integer, NoReturn, Symbol, Type, bf16, bool, char, f16, f32, f64, i128, i16, i32, i64, i8, isize, str, u128, u16, u32, u64, u8, usize, void};}\n",
    "mod comptime_comparison {\n",
    include_str!("../../../../library/meta/numeric/equality.fl"),
    "\n} pub use comptime_comparison.ComptimeEq;\n",
)
