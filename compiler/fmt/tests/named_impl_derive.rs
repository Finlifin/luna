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

#[test]
fn formats_impl_use_cleanly_and_idempotently() {
    let src = "\
use @sorts;

impl use @sorts.sort_impl;
impl use @sorts.{alpha, beta};

struct Boxed {
    value: i32,
    impl use @sorts.boxed_ops;
}

enum Flag {
    off,
    impl use @sorts.flag_ops;
}
";

    let cfg = FormatConfig::default();
    let formatted = format_source(src, "impl_use.fl", &cfg, false)
        .expect("formatting `impl use` should succeed")
        .formatted;
    assert!(
        formatted.contains("impl use @sorts.sort_impl;"),
        "{formatted}"
    );
    assert!(
        formatted.contains("impl use @sorts.{alpha, beta}"),
        "{formatted}"
    );
    assert!(
        formatted.contains("    impl use @sorts.boxed_ops;"),
        "{formatted}"
    );
    assert!(
        formatted.contains("    impl use @sorts.flag_ops;"),
        "{formatted}"
    );

    let second = format_source(&formatted, "impl_use.fl", &cfg, false)
        .expect("second format pass for `impl use` should succeed")
        .formatted;
    assert_eq!(
        formatted, second,
        "`impl use` formatting must be idempotent"
    );
}

#[test]
fn formats_multi_trait_derive_cleanly_and_idempotently() {
    let src = "\
derive Copy, Eq, Clone, Debug for DeserializeErr;
comptime derive ComptimeEq, ComptimeClone, ComptimeDebug for DeserializeErr;
derive Copy, CustomTag.use(tag_42), Eq for GenericBox<T> where T :- Copy + Eq;
";

    let cfg = FormatConfig::default();
    let formatted = format_source(src, "multi_derive.fl", &cfg, false)
        .expect("formatting multi-trait derive should succeed")
        .formatted;
    assert!(
        formatted.contains("derive Copy, Eq, Clone, Debug for DeserializeErr;"),
        "{formatted}"
    );
    assert!(
        formatted.contains(
            "comptime derive ComptimeEq, ComptimeClone, ComptimeDebug for DeserializeErr;"
        ),
        "{formatted}"
    );
    assert!(
        formatted.contains(
            "derive Copy, CustomTag.use(tag_42), Eq for GenericBox<T> where T :- Copy + Eq;"
        ),
        "{formatted}"
    );

    let second = format_source(&formatted, "multi_derive.fl", &cfg, false)
        .expect("second format pass for multi-trait derive should succeed")
        .formatted;
    assert_eq!(
        formatted, second,
        "multi-trait derive formatting must be idempotent"
    );
}
