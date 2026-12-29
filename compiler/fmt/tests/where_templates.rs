use fmt::{FormatConfig, format_source};

#[test]
fn formats_where_templates_and_where_uses_losslessly_and_idempotently() {
    let src = "\
pub template where alloc_params {
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
}

pub template where alloc_binding {
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
}

template where comparable_pair {
    use pair_types,
    requires U :- Eq,
}

pub struct Vec
where
    T,
    use std.mem.alloc_params,
{
    raw_addr: usize,
}

pub struct DefaultVec
where
    T,
    use std.mem.alloc_params<>,
{
    raw_addr: usize,
}

pub fn f(x: T, y: U) -> U
where
    X,
    use pair_types<X, .U = bool>,
{
    y
}

impl Vec<T, .A = A, .allocator = alloc>
where
    T,
    use std.mem.alloc_binding,
{
    pub fn append(*self, other: *Vec<T, .A = B, .allocator = b>) -> void
    where
        use std.mem.alloc_binding as { A = B, alloc = b },
    {
    }
}

typealias ByteVec = Vec<u8, .A = A, .allocator = allocator> where use std.mem.alloc_params;
newtype OwnedBytes = pub Vec<u8, .A = A, .allocator = allocator> where use std.mem.alloc_params;
";

    let cfg = FormatConfig::default();
    let formatted = format_source(src, "where_templates.fl", &cfg, false)
        .expect("formatting where templates should succeed")
        .formatted;

    // Must preserve `use std.mem.alloc_params` vs `use std.mem.alloc_params<>`!
    assert!(
        formatted.contains("pub struct Vec where T, use std.mem.alloc_params {"),
        "must preserve unapplied `use std.mem.alloc_params`:\n{formatted}"
    );
    assert!(
        formatted.contains("pub struct DefaultVec where T, use std.mem.alloc_params<> {"),
        "must preserve explicit empty `use std.mem.alloc_params<>`:\n{formatted}"
    );
    assert!(
        formatted.contains("use pair_types<X, .U = bool>"),
        "must preserve explicit args:\n{formatted}"
    );
    assert!(
        formatted.contains("use std.mem.alloc_binding as { A = B, alloc = b }"),
        "must preserve renaming:\n{formatted}"
    );
    assert!(
        formatted.contains("pub template where alloc_params {"),
        "must preserve `pub template where`:\n{formatted}"
    );

    let second = format_source(&formatted, "where_templates.fl", &cfg, false)
        .expect("second format pass should succeed")
        .formatted;
    assert_eq!(formatted, second, "formatting must be idempotent");
}
