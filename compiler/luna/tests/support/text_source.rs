// Isolated fixtures use the shipped phase-specific traits and compiler bindings.
concat!(
    "mod primitives {\n", include_str!("../../../../library/builtin/primitives.fl"), "\n}\nuse primitives.*;\n",
    "mod bindings {\n", include_str!("../../../../library/builtin/bindings.fl"), "\n}\n",
    "mod resources {\n", include_str!("../../../../library/builtin/protocols/resources.fl"), "\n}\n",
    "mod builtin {pub use primitives.{Any, BitVec, Continuation, Float, Integer, NoReturn, Symbol, Type, bf16, bool, char, f16, f32, f64, i128, i16, i32, i64, i8, isize, str, u128, u16, u32, u64, u8, usize, void}; pub mod compiler {pub use bindings.{str_byte, str_byte_comptime, str_byte_length, str_byte_length_comptime, str_slice, str_slice_comptime, symbol_byte, symbol_byte_length, try_u32_to_char, try_u32_to_char_comptime};}}\n",
    "mod text {\n", include_str!("../../../../library/builtin/text_impl/bytes.fl"), "\n}\nuse text.TextBytes;\n",
    "mod meta {mod text_impl {mod bindings {\n",
    include_str!("../../../../library/meta/text_impl/bindings.fl"),
    "\n}} mod text {\n", include_str!("../../../../library/meta/data/text.fl"),
    "\n} pub use text.{ComptimeTextBytes, str_from_char};}\nuse meta.ComptimeTextBytes;\n",
)