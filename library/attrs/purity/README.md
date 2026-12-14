# `attrs.purity`

Internal constants for runtime purity tier attributes (`__flurry_purity: Symbol`):

- `attrs.purity.p0` .. `attrs.purity.p5` produce `{ __flurry_purity: .p0 }` ..
  `{ __flurry_purity: .p5 }`.
- Bare `__flurry_purity` keys and definition configurations (`.__flurry_purity .p4`)
  are forbidden; callers must attach `^attrs.purity.{p0, p1, p2, p3, p4, p5}`.
- Valid targets are runtime function definitions and declarations; the compiler
  verifies the declared minimum purity tier at compile time.

`^attrs.purity.value_receiver` on a runtime trait's `pure fn` makes the
direct contents of `*self` a read-only value input. The implementation
inherits this contract. The read remains visible to callers, including
across package boundaries. Following a pointer stored in the receiver
requires separate evidence.
