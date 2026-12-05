use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use query::{
    DepNode, IncrementalStats, NodeState, PushPullEngine, QueryFailure, ScopedArenaGuard, SlotKey,
    WorkArenaScope, fingerprint_bytes, fingerprint_str,
};

fn fp_i32(v: i32) -> [u8; 32] {
    fingerprint_bytes(&v.to_le_bytes())
}

fn fp_bool(v: bool) -> [u8; 32] {
    fingerprint_bytes(&[u8::from(v)])
}

#[test]
fn push_marks_maybe_dirty_without_computing_and_pull_triggers_early_cutoff() {
    let engine = PushPullEngine::new();
    let k_input = SlotKey::ItemBody { def_id: 1 };
    let k_parity = SlotKey::ItemHeader { def_id: 2 };
    let k_downstream = SlotKey::Custom(DepNode {
        query: "downstream_check",
        key: "fn_caller".into(),
    });

    let parity_runs = Arc::new(AtomicUsize::new(0));
    let downstream_runs = Arc::new(AtomicUsize::new(0));

    engine.set_input(k_input.clone(), 2i32, fp_i32(2));

    let pr = parity_runs.clone();
    let k_in_for_parity = k_input.clone();
    engine.register_provider(k_parity.clone(), move |eng| {
        pr.fetch_add(1, Ordering::SeqCst);
        let (val, _) = eng.read_input::<i32>(&k_in_for_parity)?.unwrap();
        let is_even = val % 2 == 0;
        Ok((is_even, fp_bool(is_even)))
    });

    let compute_downstream = |eng: &PushPullEngine| {
        let (is_even, _) = eng.get::<bool>(&k_parity).unwrap();
        let out = if is_even { "even" } else { "odd" }.to_string();
        let fp = fingerprint_str(&out);
        (out, fp)
    };

    // Initial pull computes both parity and downstream.
    let (res, _) = engine
        .get_or_verify(k_downstream.clone(), |eng| {
            downstream_runs.fetch_add(1, Ordering::SeqCst);
            compute_downstream(eng)
        })
        .unwrap();
    assert_eq!(res, "even");
    assert_eq!(parity_runs.load(Ordering::SeqCst), 1);
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 1);
    assert_eq!(engine.node_state(&k_parity), Some(NodeState::Clean));
    assert_eq!(engine.node_state(&k_downstream), Some(NodeState::Clean));

    // Clean hit avoids all recomputation.
    let (res, _) = engine
        .get_or_verify(k_downstream.clone(), |eng| {
            downstream_runs.fetch_add(1, Ordering::SeqCst);
            compute_downstream(eng)
        })
        .unwrap();
    assert_eq!(res, "even");
    assert_eq!(parity_runs.load(Ordering::SeqCst), 1);
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 1);
    assert!(engine.stats().clean_hits >= 1);

    // Push phase: change input 2 -> 4 (still even!).
    // Must mark parity & downstream MaybeDirty WITHOUT running any providers.
    assert!(engine.set_input(k_input.clone(), 4i32, fp_i32(4)));
    assert_eq!(engine.node_state(&k_parity), Some(NodeState::MaybeDirty));
    assert_eq!(
        engine.node_state(&k_downstream),
        Some(NodeState::MaybeDirty)
    );
    assert_eq!(parity_runs.load(Ordering::SeqCst), 1);
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 1);
    assert_eq!(engine.stats().push_marked, 2);

    // Pull downstream: parity recomputes (4 % 2 == 0 -> same fingerprint!),
    // so downstream triggers Early Cutoff with ZERO recomputation!
    let (res, _) = engine
        .get_or_verify(k_downstream.clone(), |eng| {
            downstream_runs.fetch_add(1, Ordering::SeqCst);
            compute_downstream(eng)
        })
        .unwrap();
    assert_eq!(res, "even");
    assert_eq!(parity_runs.load(Ordering::SeqCst), 2);
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 1);
    assert_eq!(engine.node_state(&k_parity), Some(NodeState::Clean));
    assert_eq!(engine.node_state(&k_downstream), Some(NodeState::Clean));
    assert_eq!(engine.stats().early_cutoffs, 1);

    // Now change input 4 -> 5 (odd!): parity fingerprint changes -> downstream recomputes!
    assert!(engine.set_input(k_input.clone(), 5i32, fp_i32(5)));
    let (res, _) = engine
        .get_or_verify(k_downstream.clone(), |eng| {
            downstream_runs.fetch_add(1, Ordering::SeqCst);
            compute_downstream(eng)
        })
        .unwrap();
    assert_eq!(res, "odd");
    assert_eq!(parity_runs.load(Ordering::SeqCst), 3);
    assert_eq!(downstream_runs.load(Ordering::SeqCst), 2);
}

#[test]
fn mark_input_changed_with_identical_fingerprint_cuts_off_entire_chain() {
    let engine = PushPullEngine::new();
    let k_src = SlotKey::ItemHeader { def_id: 10 };
    let k_mid = SlotKey::ItemHeader { def_id: 20 };
    let k_top = SlotKey::ItemHeader { def_id: 30 };

    let src_runs = Arc::new(AtomicUsize::new(0));
    let mid_runs = Arc::new(AtomicUsize::new(0));
    let top_runs = Arc::new(AtomicUsize::new(0));

    let sr = src_runs.clone();
    engine.register_provider(k_src.clone(), move |_| {
        sr.fetch_add(1, Ordering::SeqCst);
        Ok(("stable-ast".to_string(), fingerprint_str("stable-ast")))
    });

    let mr = mid_runs.clone();
    let k_src_c = k_src.clone();
    engine.register_provider(k_mid.clone(), move |eng| {
        mr.fetch_add(1, Ordering::SeqCst);
        let (s, _) = eng.get::<String>(&k_src_c)?;
        let out = format!("hir:{s}");
        let fp = fingerprint_str(&out);
        Ok((out, fp))
    });

    let (val, _) = engine
        .get_or_verify(k_top.clone(), |eng| {
            top_runs.fetch_add(1, Ordering::SeqCst);
            let (m, _) = eng.get::<String>(&k_mid).unwrap();
            let fp = fingerprint_str(&m);
            (m, fp)
        })
        .unwrap();
    assert_eq!(val, "hir:stable-ast");
    assert_eq!(src_runs.load(Ordering::SeqCst), 1);
    assert_eq!(mid_runs.load(Ordering::SeqCst), 1);
    assert_eq!(top_runs.load(Ordering::SeqCst), 1);

    // Simulate whitespace-only edit: mark k_src dirty -> push marks mid & top MaybeDirty.
    engine.mark_input_changed(&k_src);
    assert_eq!(engine.node_state(&k_src), Some(NodeState::Dirty));
    assert_eq!(engine.node_state(&k_mid), Some(NodeState::MaybeDirty));
    assert_eq!(engine.node_state(&k_top), Some(NodeState::MaybeDirty));
    assert_eq!(src_runs.load(Ordering::SeqCst), 1);

    // Pull k_top: k_src recomputes to identical fingerprint -> BOTH mid and top Early Cutoff!
    let (val, _) = engine
        .get_or_verify(k_top.clone(), |eng| {
            top_runs.fetch_add(1, Ordering::SeqCst);
            let (m, _) = eng.get::<String>(&k_mid).unwrap();
            let fp = fingerprint_str(&m);
            (m, fp)
        })
        .unwrap();
    assert_eq!(val, "hir:stable-ast");
    assert_eq!(src_runs.load(Ordering::SeqCst), 2);
    assert_eq!(mid_runs.load(Ordering::SeqCst), 1);
    assert_eq!(top_runs.load(Ordering::SeqCst), 1);
    assert_eq!(engine.stats().early_cutoffs, 2);
}

#[test]
fn negative_export_slot_isolates_unrelated_exports_and_triggers_early_cutoff() {
    let engine = PushPullEngine::new();
    let module_a = 100u64;
    let consumer = SlotKey::Custom(DepNode {
        query: "resolve_body",
        key: "use_glob_consumer".into(),
    });
    let consumer_runs = Arc::new(AtomicUsize::new(0));

    // Module A initially exports "alpha", NOT "foo".
    engine.set_export_slot(module_a, "alpha", Some((1u32, fp_i32(1))));

    let run_consumer = || {
        let cr = consumer_runs.clone();
        engine
            .get_or_verify(consumer.clone(), move |eng| {
                cr.fetch_add(1, Ordering::SeqCst);
                let absent = eng.check_export_absent(module_a, "foo").unwrap();
                let resolved = if absent { "outer_foo" } else { "module_a_foo" }.to_string();
                let fp = fingerprint_str(&resolved);
                (resolved, fp)
            })
            .unwrap()
    };

    assert_eq!(run_consumer().0, "outer_foo");
    assert_eq!(consumer_runs.load(Ordering::SeqCst), 1);

    // Adding unrelated export "beta" to module A does NOT even touch consumer!
    engine.set_export_slot(module_a, "beta", Some((2u32, fp_i32(2))));
    assert_eq!(engine.node_state(&consumer), Some(NodeState::Clean));
    assert_eq!(run_consumer().0, "outer_foo");
    assert_eq!(consumer_runs.load(Ordering::SeqCst), 1);

    // Marking ExportSlot(module_a, "foo") dirty while it remains absent
    // triggers Early Cutoff on NegativeExportSlot AND consumer!
    engine.mark_input_changed(&SlotKey::ExportSlot {
        module: module_a,
        name: "foo".into(),
    });
    assert_eq!(engine.node_state(&consumer), Some(NodeState::MaybeDirty));
    assert_eq!(run_consumer().0, "outer_foo");
    assert_eq!(consumer_runs.load(Ordering::SeqCst), 1);
    assert!(engine.stats().early_cutoffs >= 2);

    // Now actually introduce "foo" into module A: breaks negative dep -> recomputes!
    engine.set_export_slot(module_a, "foo", Some((42u32, fp_i32(42))));
    assert_eq!(engine.node_state(&consumer), Some(NodeState::MaybeDirty));
    assert_eq!(run_consumer().0, "module_a_foo");
    assert_eq!(consumer_runs.load(Ordering::SeqCst), 2);

    // Changing "foo"'s payload while it remains present -> NegativeExportSlot still
    // reports present (same fingerprint) -> Early Cutoff on consumer!
    engine.set_export_slot(module_a, "foo", Some((99u32, fp_i32(99))));
    assert_eq!(run_consumer().0, "module_a_foo");
    assert_eq!(consumer_runs.load(Ordering::SeqCst), 2);

    // Removing "foo" again -> NegativeExportSlot flips back to absent -> recomputes!
    engine.set_export_slot::<u32>(module_a, "foo", None);
    assert_eq!(run_consumer().0, "outer_foo");
    assert_eq!(consumer_runs.load(Ordering::SeqCst), 3);
}

#[test]
fn detects_cycles_and_recovers_from_panics_cleanly() {
    let engine = PushPullEngine::new();
    let a = SlotKey::ItemHeader { def_id: 1 };
    let b = SlotKey::ItemHeader { def_id: 2 };

    let res = engine.get_or_verify_result(a.clone(), |eng| {
        eng.get_or_verify_result(b.clone(), |eng2| {
            eng2.get_or_verify_result(a.clone(), |_| Ok((0i32, fp_i32(0))))
        })
    });
    match res {
        Err(QueryFailure::Cycle(cycle)) => {
            assert_eq!(cycle.frames.len(), 3);
            assert_eq!(cycle.frames[0].desc.name, "item_header");
            assert_eq!(cycle.frames[2].desc.name, "item_header");
        }
        other => panic!("expected cycle error, got {other:?}"),
    }

    // Panic inside provider must unwind cleanly without leaving active stack corrupted.
    let c = SlotKey::BuildConfigKey {
        package: 1,
        key: "mode".into(),
    };
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let _ = engine.get_or_verify(c.clone(), |_| -> (i32, [u8; 32]) {
            panic!("transient failure")
        });
    }));
    assert!(panicked.is_err());
    assert_eq!(engine.node_state(&c), Some(NodeState::Dirty));

    // Subsequent computation succeeds cleanly.
    let (val, _) = engine
        .get_or_verify(c.clone(), |_| (7i32, fp_i32(7)))
        .unwrap();
    assert_eq!(val, 7);
    assert_eq!(engine.node_state(&c), Some(NodeState::Clean));
}

#[test]
fn slot_keys_and_graph_dump_use_deterministic_s_expressions() {
    let engine = PushPullEngine::new();
    let keys = [
        SlotKey::ExportSlot {
            module: 1,
            name: "foo\"bar".into(),
        },
        SlotKey::NegativeExportSlot {
            module: 1,
            name: "missing".into(),
        },
        SlotKey::ExportedTraits { module: 2 },
        SlotKey::ImplSlot {
            trait_id: 10,
            type_head_id: 20,
        },
        SlotKey::BlanketList { trait_id: 10 },
        SlotKey::BuildConfigKey {
            package: 3,
            key: "target.arch".into(),
        },
        SlotKey::ItemHeader { def_id: 40 },
        SlotKey::ItemBody { def_id: 41 },
        SlotKey::MacroClosure { macro_id: 50 },
        SlotKey::Custom(DepNode {
            query: "custom_q",
            key: "k\n1".into(),
        }),
    ];

    for (idx, key) in keys.iter().enumerate() {
        engine.set_input(key.clone(), idx as u64, fp_i32(idx as i32));
    }

    let dump = engine.dump_graph();
    assert!(dump.starts_with("(incremental-graph (incremental-stats "));
    assert!(dump.contains("(export-slot 1 \"foo\\\"bar\")"));
    assert!(dump.contains("(negative-export-slot 1 \"missing\")"));
    assert!(dump.contains("(exported-traits 2)"));
    assert!(dump.contains("(impl-slot 10 20)"));
    assert!(dump.contains("(blanket-list 10)"));
    assert!(dump.contains("(build-config-key 3 \"target.arch\")"));
    assert!(dump.contains("(item-header 40)"));
    assert!(dump.contains("(item-body 41)"));
    assert!(dump.contains("(macro-closure 50)"));
    assert!(dump.contains("(custom (query \"custom_q\") (key \"k\\n1\"))"));
    assert_eq!(dump, engine.dump_graph());

    let stats_str = IncrementalStats {
        clean_hits: 3,
        early_cutoffs: 2,
        recomputations: 1,
        push_marked: 4,
    }
    .to_string();
    assert_eq!(
        stats_str,
        "(incremental-stats (clean-hits 3) (early-cutoffs 2) (recomputations 1) (push-marked 4))"
    );
}

#[test]
fn work_arena_scope_isolates_and_releases_ephemeral_body_memory() {
    WorkArenaScope::reset_stats();
    assert!(!WorkArenaScope::is_active());
    assert_eq!(WorkArenaScope::current_live_bytes(), 0);

    let frozen_result = WorkArenaScope::run("body:fn_main", |arena| {
        assert_eq!(WorkArenaScope::current_depth(), 0); // popped during run, restored on exit
        let tmp_len = arena.alloc_str("ephemeral inference state").len();
        let tmp_buf = arena.alloc_zeroed(1024);
        tmp_buf[0] = 0xAB;
        assert!(arena.allocated_bytes() >= 1024);

        // Nested guard scope (e.g. closure body inside fn body)
        {
            let guard = ScopedArenaGuard::enter("closure:0");
            assert_eq!(
                guard.to_string(),
                "(work-arena-scope (label \"closure:0\") (depth 1))"
            );
            WorkArenaScope::with_current(|inner| {
                inner.alloc_bytes(&[1, 2, 3, 4]);
            });
            assert_eq!(WorkArenaScope::current_live_bytes(), 4);
        }
        assert_eq!(WorkArenaScope::current_live_bytes(), 0);
        format!("frozen:{tmp_len}")
    });

    assert_eq!(frozen_result, "frozen:25");
    assert!(!WorkArenaScope::is_active());
    assert_eq!(WorkArenaScope::current_live_bytes(), 0);
    let stats = WorkArenaScope::stats();
    assert_eq!(stats.scopes_entered, 2);
    assert_eq!(stats.scopes_released, 2);
    assert!(stats.peak_bytes >= 1024);
    assert!(stats.total_released_bytes >= 1028);
    assert!(stats.to_string().starts_with("(work-arena-stats "));
}
