use fmt::{FormatConfig, format_source};

#[test]
fn formats_named_impl_and_derive_cleanly_and_idempotently() {
    let src = "\
pub impl:sort_for_ord_vec Sort for Vec<T> where T :- math.Order {
    fn sort(*self) {}
}

impl:custom_ops Vec<T> {
    fn helper() -> i32 {
        1
    }
}

comptime impl:ct_ops Foo {
    fn ping() -> i32 {
        42
    }
}

pub derive:some_derivation Debug for SomeData;

impl Vec<T> {
    fn anon() {}
}

derive Debug for Plain;
";

    let cfg = FormatConfig::default();
    let formatted = format_source(src, "named_impl_derive.fl", &cfg, false)
        .expect("formatting named impl/derive should succeed")
        .formatted;
    assert!(
        formatted.contains("pub impl:sort_for_ord_vec Sort for Vec<T> where T :- math.Order"),
        "{formatted}"
    );
    assert!(formatted.contains("impl:custom_ops Vec<T>"), "{formatted}");
    assert!(
        formatted.contains("comptime impl:ct_ops Foo"),
        "{formatted}"
    );
    assert!(
        formatted.contains("pub derive:some_derivation Debug for SomeData;"),
        "{formatted}"
    );
    assert!(formatted.contains("impl Vec<T>"), "{formatted}");
    assert!(formatted.contains("derive Debug for Plain;"), "{formatted}");

    let second = format_source(&formatted, "named_impl_derive.fl", &cfg, false)
        .expect("second format pass should succeed")
        .formatted;
    assert_eq!(formatted, second, "formatting must be idempotent");
}
