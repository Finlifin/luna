use intrinsic::{LangItem, LangItemDef, LangItems};
use semantic_pool::DeclId;

#[test]
fn lang_items_registration_idempotency_and_conflict() {
    let mut items = LangItems::new();
    let d1 = DeclId(10);
    let d2 = DeclId(20);

    items.set(LangItem::Copy, LangItemDef::UserDef(d1)).unwrap();
    // Re-registering the same binding is idempotent.
    items.set(LangItem::Copy, LangItemDef::UserDef(d1)).unwrap();
    assert_eq!(items.get(LangItem::Copy), Some(LangItemDef::UserDef(d1)));

    // Conflicting registration must fail without overwriting.
    assert!(items.set(LangItem::Copy, LangItemDef::UserDef(d2)).is_err());
    assert!(items.set(LangItem::Copy, LangItemDef::Builtin).is_err());
    assert_eq!(items.get(LangItem::Copy), Some(LangItemDef::UserDef(d1)));

    items.set(LangItem::U8, LangItemDef::Builtin).unwrap();
    assert_eq!(items.get(LangItem::U8), Some(LangItemDef::Builtin));
    assert!(items.to_string().contains("decl#10"));
}
