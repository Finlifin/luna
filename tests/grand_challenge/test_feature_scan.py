"""Reduced Stage-0 tree shapes. These tests don't spawn a compiler."""
import unittest

if __package__:
    from .feature_scan import scan
else:
    from feature_scan import scan


def features(*bodies):
    return scan([f"(FileScope {body})" for body in bodies])


class FeatureScanTests(unittest.TestCase):
    def test_ignores_strings_macro_text_and_unrelated_names(self):
        self.assertEqual(features(r"""
            (UseStatement (ProjectionPath (Id std) (Id Simd)))
            (Str "\"(TakeView (Id raw) (Id bitvec))\" \u{1f} [] ()")
            (TokenBuffer (TokenBufferToken "(ComptimeBlock (Block ))"))
            (Function (Id BitVec) [] (Id AtomicU64) [] (Id Linear))
            (TakeView (Id x) (Id bitvec_extra))
            (TypealiasDef (Id Fn) <> (FnType [pure comptime] [(Id bool)]))
            (NewtypeDef (Id Word) <(TypeBoundParam (Id T) (Id Type))> (Id T))
        """), set())

    def test_invalid_dump_fails_closed(self):
        for dumps in ([], [""], ["(FileScope (Id x)"], ["(FileScope ]"],
                      ["(FileScope (<depth limit exceeded>))"], ["(FileScope (Id <invalid source>))"],
                      ["(FileScope (Str \"unterminated))"], ["(FileScope (Application ))"],
                      ["(FileScope ) extra"], ["(FileScope ) (FileScope )"], ["(Block )"]):
            with self.subTest(dumps=dumps), self.assertRaises(ValueError):
                scan(dumps)

    def test_stage_zero_xoshiro_word_projection(self):
        # packages/prng/src/xoshiro.fl, next_u32, Stage-0 --emit ast.
        self.assertEqual(features("""
            (Pub (Function (Id next_u32) [(SelfRefParam *self)] (Id u32) []
                (TypeCast (IndexApplication (TakeView
                    (Application (Projection (SelfLower self) (Id next_u64)) )
                    (Id bitvec)) (RangeFromTo (Int 32) (Int 64))) (Id u32))))
        """), {"F04"})

    def test_default_allocator_and_delivery_must_match(self):
        container = """
            (StructDef (Id Pool) [
                (OptionalDeclClause (Id A) (Id Type) (Id DefaultAllocator))
                (Requires (<invalid node>) (TraitBound (Id A) (Id Allocator)))
                (QuoteDeclClause (OptionalDeclClause (Id allocator) (LiftType (PointerType (Id A)))
                    (Projection (Id DefaultAllocator) (Id default))))
            ] (Block ))
        """
        method = """
            (Pub (Function (Id grow) [(SelfRefParam *self)]
                (ErrorQualifiedType (Application (Id DecideAllocErr) (Id alloc)) (Id void))
                [] (Application (NormalFormHeadApplication (Id deliver_alloc) (Id alloc))
                    (Application (Id try_grow)))))
        """
        self.assertEqual(features(container, method), {"F01"})
        changed = method.replace("(Id deliver_alloc) (Id alloc)", "(Id deliver_alloc) (Id other)")
        self.assertEqual(features(container, changed), set())
        self.assertEqual(features(container.replace("LiftType", "OptionalType"), method), set())
        self.assertEqual(features(container.replace("(Id A) (Id Allocator)", "(Id B) (Id Allocator)"), method), set())

    def test_quote_owner_requires_the_same_binder(self):
        method = """
            (Function (Id get) [(SelfRefParam *self)] (Id bool) [
                (QuoteDeclClause (TypeBoundDeclClause (Id owner) (PointerType (Id Map))))
                (Requires (<invalid node>) (BoolEq (NormalFormHeadApplication (Id Id) (Id owner))
                    (NormalFormHeadApplication (Id Id) (SelfLower self))))
            ] (Bool true))
        """
        self.assertEqual(features(method), {"F02"})
        self.assertEqual(features(method.replace("(Id owner)", "(Id other)", 1)), set())

    def test_niche_and_bit_layout(self):
        enum = """
            (Attribute (Projection (Projection (Id attrs) (Id layout)) (Id discrete_tag))
                (EnumDef (Id Tag) [] (Block (ExprEnumVariant (Id start) (Int 0)))))
        """
        check = """
            (BoolEq (Application (Projection (Id Type) (Id size_of)) (OptionalType (Id Tag)))
                    (Application (Projection (Id Type) (Id size_of)) (Id Tag)))
        """
        self.assertEqual(features(enum, check, "(TakeView (Id word) (Id bitvec))"), {"F03", "F04"})
        self.assertEqual(features(enum, check.replace("(Id Tag)", "(Id Wrong)", 1)), set())
        self.assertEqual(features(enum, check.replace("(Id Tag)", "(Id Unrelated)")), set())
        self.assertEqual(features("""
            (Attribute (Projection (Projection (Id attrs) (Id packed)) (Id bit))
                (StructDef (Id Bits) [] (Block )))
        """), {"F04"})

    def test_stable_view_must_match_impl_target(self):
        storage = """
            (StructField (Id rows) (NormalFormHeadApplication (Id SoaVec) (Id Row)) (<invalid node>))
            (ImplTraitDef (Id VariantPatternView) (Id View) [] (Block ))
            (PostMatch (Id view) (CaseArm (Wildcard _) (Bool true)))
        """
        stable = "(NamedImplTraitDef (Id stable) (Id StableVariantPatternView) (Id View) [] (Block ))"
        self.assertEqual(features(storage, stable), {"F05"})
        self.assertEqual(features(storage, stable.replace("(Id View)", "(Id Other)")), set())

    def test_views_and_linear_consumption(self):
        views = """
            (AttributeSetTrue (Id spec) (Function (Id buffer) [(SelfRefParam *self)]
                (Id MemoryView) [] (Id region)))
            (Function (Id at) [(SelfRefParam *self)]
                (ReachabilityQualifiedType (Application (Projection (SelfLower self) (Id buffer)))
                    (PointerType (Id Row))) [(Outcomes (Application (Id read) (SelfLower self)))]
                (Id ptr))
        """
        guard = """
            (ImplTraitDef (Id Linear) (Id Tx) [] (Block ))
            (ImplDef (Id Tx) [] (Block (Function (Id commit) [(SelfParam self)]
                (<invalid node>) [] (Block ))))
        """
        self.assertEqual(features(views, guard), {"F06", "F07"})
        self.assertEqual(features(guard.replace("SelfParam", "SelfRefParam")), set())

    def test_borrow_contract_mentions_the_returned_region(self):
        view = """
            (Function (Id slice) [(TypeBoundParam (Id input) (Id str))]
                (ReachabilityQualifiedType (Id input) (Id str))
                [(Outcomes (Application (Id read) (Id input)))] (Id input))
        """
        self.assertEqual(features(view), {"F06"})
        self.assertEqual(features(view.replace("(Id read) (Id input)", "(Id read) (Id scratch)")), set())

    def test_errors_effects_and_pool(self):
        effect = """
            (AlgebraicEffect (Id pull) [(CatchParam (TypeBoundParam (Id k)
                (Projection (Id builtin) (Id Continuation))))] (Id u8) [] (<invalid node>))
            (Function (Id read) [] (EffectQualifiedType (Id pull)
                (ErrorQualifiedType (Id IoErr) (OptionalType (Id u8)))) []
                    (ErrorPropagation (Application (Id parse)
                        (EffectPropagation (Application (Id pull))))))
        """
        pool = """
            (HandlerApplication (Application (Id read)) (Id pool))
            (TypeBoundParam (Id pool) (PointerType (NormalFormHeadApplication
                (Id BoundedStackPool) (Int 1024usize))))
        """
        self.assertEqual(features(effect, pool), {"F08", "F09", "F10"})
        self.assertEqual(features(effect), {"F08", "F09"})

    def test_comptime_and_invariants(self):
        fn = """
            (AttributeSetTrue (Id pure) (AttributeSetTrue (Id comptime)
                (Function (Id table) [] (Id u32) [] (Int 42u32))))
            (Function (Id verify_invariants) [(SelfRefParam *self)] (Id bool) [] (Id consistent))
        """
        self.assertEqual(features(fn), {"F11"})
        check = "(Application (Projection (Id idx) (Id verify_invariants)))"
        self.assertEqual(features(fn, check), {"F11", "F12"})
        self.assertEqual(features(fn.replace("(Id consistent)", "(Block (Bool true))"), check), {"F11"})

    def test_contract_clauses_share_the_same_declaration(self):
        requires = "(Requires (<invalid node>) (BoolGt (Id x) (Int 0)))"
        ensures = "(Ensures (<invalid node>) (BoolGt (Id y) (Int 0)))"
        fn = (
            "(AttributeSetTrue (Id pure) (Function (Id f) [(TypeBoundParam (Id x) (Id u8))]"
            " (ResultWithId (Id y) (Id u8)) [{}] (Id x)))"
        )
        self.assertEqual(features(fn.format(requires + ensures)), {"F12"})
        self.assertEqual(features(fn.format(requires), fn.format(ensures)), set())

    def test_vector_pipeline_and_explicit_order(self):
        kernel = """
            (Attribute (Application (Projection (Projection (Id attrs) (Id pipeline)) (Id profile))
                (Id fast))
                (Function (Id kernel) [] (NormalFormHeadApplication (Id Simd) (Id u8) (Int 16))
                    [] (Id lanes)))
        """
        load = """
            (StructField (Id state) (Id AtomicU64) (<invalid node>))
            (Application (Projection (Id state) (Id load)) (Projection (Id AtomicOrdering) (Id acquire)))
        """
        self.assertEqual(features(kernel, load), {"F13", "F14"})
        self.assertEqual(features(load.replace("(Projection (Id AtomicOrdering) (Id acquire))",
                                               "(Symbol .acquire)")), {"F14"})
        self.assertEqual(features(load.replace("(Id AtomicOrdering)", "(Id unrelated)")), set())
        self.assertEqual(features(kernel.replace("(Id attrs)", "(Id fake)"),
                                  load.replace("(Id acquire)", "(Id seq_cst)")), set())


if __name__ == "__main__":
    unittest.main()
