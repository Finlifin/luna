//! Multi-threaded stress tests, single-flight contention, cross-thread cycle detection,
//! panic poisoning, and `threads = 1` vs `threads = 8` determinism tests for `fcu`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use fcu::{
    AnalUnit, ContractBoundary, DeclFlags, DeclId, DeclKind, DeclMeta, DisplayWithFcu, ElabError,
    ElabResult, Fcu, FileId, FnSummaryId, MemoryEffect, ModuleId, OpenInstanceKey, OptDeclId,
    PackageId, PerThread, PurityTier, SafetyLevel, Severity, SourceSpan, StableDefHash128,
    StackBoundKind, SummaryInput, SymId, SynthDeclKey, TermId, ThreadId, VerifyFlags, VerifyKey,
    WeightedUnit,
};

#[test]
fn single_flight_16_threads_1000_tasks_10_units_computed_exactly_once() {
    const NUM_THREADS: usize = 16;
    const NUM_UNITS: usize = 10;
    const NUM_TASKS: usize = 1000;

    let fcu = Arc::new(Fcu::new(NUM_THREADS));
    let exec_counts: Arc<[AtomicUsize; NUM_UNITS]> =
        Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));
    let barrier = Arc::new(Barrier::new(NUM_THREADS));

    let exec_counts_ref = exec_counts.clone();
    let executor = move |_pt: &mut PerThread<'_>, unit: AnalUnit| -> ElabResult<u32> {
        let idx = unit.id as usize;
        // Brief yield to maximize contention window while InProgress.
        std::thread::yield_now();
        exec_counts_ref[idx].fetch_add(1, Ordering::SeqCst);
        Ok(1000 + unit.id)
    };

    let tasks_per_thread = NUM_TASKS / NUM_THREADS;
    let remainder = NUM_TASKS % NUM_THREADS;

    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(NUM_THREADS);
        for tid in 0..NUM_THREADS {
            let fcu = fcu.clone();
            let barrier = barrier.clone();
            let exec_ref = &executor;
            let my_tasks = tasks_per_thread + usize::from(tid < remainder);
            handles.push(s.spawn(move || {
                let mut pt = fcu.per_thread(ThreadId(tid as u16));
                barrier.wait();
                for t in 0..my_tasks {
                    let target_id = ((tid * 7 + t) % NUM_UNITS) as u32;
                    let unit = AnalUnit::const_val(DeclId(target_id));
                    let handle = pt.drive_unit(unit, exec_ref).expect("unit must succeed");
                    assert_eq!(handle, 1000 + target_id);
                }
            }));
        }
        for h in handles {
            h.join().expect("worker thread must not panic");
        }
    });

    for (i, count) in exec_counts.iter().enumerate() {
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "unit {i} must be computed EXACTLY ONCE under 16-thread contention"
        );
    }
}

#[test]
fn root_probe_preserves_cycles_failed_slots_and_poison() {
    let fcu = Fcu::new(1);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let cycle = AnalUnit::const_val(DeclId(1));
    let poison = AnalUnit::const_val(DeclId(2));
    let unexpected = |_: &mut PerThread<'_>, _: AnalUnit| -> ElabResult<u32> {
        panic!("claimed units must never be executed twice")
    };
    let result = pt.try_drive_root(cycle, &|pt: &mut PerThread<'_>, unit: AnalUnit| {
        pt.try_drive_root(unit, &unexpected)
            .expect("recursive queries cannot defer")
    });
    assert_eq!(result, Some(Err(ElabError::Cycle(vec![cycle]))));
    assert!(matches!(
        pt.try_drive_root(cycle, &unexpected),
        Some(Err(ElabError::Failed(_)))
    ));
    let diagnostics = fcu.diags.sorted_diagnostics();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, Some(9001));

    assert_eq!(
        pt.try_drive_root(poison, &|_: &mut PerThread<'_>, _: AnalUnit| Err(
            ElabError::Poisoned
        )),
        Some(Err(ElabError::Poisoned))
    );
    assert_eq!(
        pt.try_drive_root(poison, &unexpected),
        Some(Err(ElabError::Poisoned))
    );
}

#[test]
fn cross_thread_three_way_cycle_a_b_c_a_detected_deterministically_without_deadlock() {
    // 3 threads claim ConstVal(10), ConstVal(20), ConstVal(30) simultaneously,
    // wait at a barrier so all 3 slots are InProgress owned by distinct threads,
    // then request 10 -> 20 -> 30 -> 10.
    // Must NEVER deadlock, must rotate cycle to min = ConstVal(10), and emit ONE diagnostic!
    let fcu = Arc::new(Fcu::new(4));
    let barrier = Arc::new(Barrier::new(3));

    let u_a = AnalUnit::const_val(DeclId(10));
    let u_b = AnalUnit::const_val(DeclId(20));
    let u_c = AnalUnit::const_val(DeclId(30));

    let barrier_ref = barrier.clone();
    let executor = move |pt: &mut PerThread<'_>, unit: AnalUnit| -> ElabResult<u32> {
        // Wait until all 3 threads hold ownership of their respective units.
        barrier_ref.wait();
        let next = if unit == u_a {
            u_b
        } else if unit == u_b {
            u_c
        } else if unit == u_c {
            u_a
        } else {
            return Ok(0);
        };
        pt.drive_unit(next, &|_: &mut PerThread<'_>, _: AnalUnit| {
            unreachable!("all 3 units already claimed")
        })
    };

    let results: Vec<ElabResult<u32>> = std::thread::scope(|s| {
        let units = [u_a, u_b, u_c];
        let mut handles = Vec::new();
        for (idx, &start_unit) in units.iter().enumerate() {
            let fcu = fcu.clone();
            let exec_ref = &executor;
            handles.push(s.spawn(move || {
                let mut pt = fcu.per_thread(ThreadId(idx as u16));
                pt.drive_unit(start_unit, exec_ref)
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    // At least one thread must observe the canonicalized Cycle([u_a, u_b, u_c]);
    // all threads must terminate cleanly with an Err (zero deadlock!).
    let mut saw_canonical_cycle = false;
    for res in &results {
        match res {
            Err(ElabError::Cycle(cycle)) => {
                assert_eq!(
                    cycle,
                    &vec![u_a, u_b, u_c],
                    "detected cycle must rotate deterministically to min(AnalUnit) = u_a"
                );
                saw_canonical_cycle = true;
            }
            Err(ElabError::Failed(_)) | Err(ElabError::TransitiveFail) => {}
            other => panic!("unexpected result in A->B->C->A cycle test: {other:?}"),
        }
    }
    assert!(
        saw_canonical_cycle,
        "must detect canonical A->B->C->A cycle"
    );

    // Exactly ONE deduplicated cycle diagnostic attached to u_min = u_a!
    let diags = fcu.diags.sorted_diagnostics();
    assert_eq!(
        diags.len(),
        1,
        "expected exactly ONE cycle diagnostic, got {diags:?}"
    );
    assert_eq!(diags[0].unit, u_a);
    assert_eq!(diags[0].code, Some(9001));
    assert!(
        diags[0]
            .message
            .contains("(const-val 10) -> (const-val 20) -> (const-val 30) -> (const-val 10)")
    );
}

#[test]
fn unwind_in_flight_guard_poisons_slot_and_wakes_all_waiters() {
    let fcu = Arc::new(Fcu::new(6));
    let entered = Arc::new(Barrier::new(2));
    let target = AnalUnit::decl_sig(DeclId(42));

    let entered_clone = entered.clone();
    let fcu_owner = fcu.clone();
    let owner_thread = std::thread::spawn(move || {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut pt = fcu_owner.per_thread(ThreadId(0));
            let _ = pt.drive_unit(target, &|_: &mut PerThread<'_>, _: AnalUnit| {
                entered_clone.wait();
                std::thread::sleep(std::time::Duration::from_millis(20));
                panic!("simulated ICE inside unit provider");
            });
        }));
        assert!(res.is_err());
    });

    // Wait until owner holds the slot InProgress, then launch 4 waiters.
    entered.wait();
    let waiter_results: Vec<ElabResult<u32>> = std::thread::scope(|s| {
        let mut hs = Vec::new();
        for tid in 1..=4u16 {
            let fcu = fcu.clone();
            hs.push(s.spawn(move || {
                let mut pt = fcu.per_thread(ThreadId(tid));
                pt.drive_unit(target, &|_: &mut PerThread<'_>, _: AnalUnit| Ok(999))
            }));
        }
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    owner_thread.join().unwrap();

    for res in waiter_results {
        assert_eq!(res, Err(ElabError::Poisoned));
    }
}

fn run_deterministic_workload(num_threads: usize) -> (String, Vec<[u8; 16]>, Vec<String>) {
    let fcu = Fcu::new(num_threads);
    const N: u32 = 48;

    // Pre-allocate static declarations deterministically.
    for i in 0..N {
        fcu.decls.alloc_static_decl(DeclMeta {
            pkg: PackageId(0),
            kind: DeclKind::Function,
            boundary: if i % 3 == 0 {
                ContractBoundary::Public
            } else {
                ContractBoundary::Private
            },
            file: FileId(i % 4),
            module: ModuleId(0),
            flags: DeclFlags::IS_PUBLIC,
            hir_item: i,
            name: SymId(i),
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::from_u128(1000 + i as u128),
        });
    }

    let roots: Vec<WeightedUnit> = (0..N)
        .map(|i| {
            WeightedUnit::new(
                AnalUnit::fn_verify(VerifyKey::Decl(DeclId(i))),
                (i * 37) % 100,
            )
        })
        .collect();

    let executor = |pt: &mut PerThread<'_>, unit: AnalUnit| -> ElabResult<u32> {
        let mut bump = pt.lease_bump();
        let _tmp = bump.alloc_slice_copy(&[unit.id, unit.id.wrapping_mul(3), 7]);

        match unit.kind {
            fcu::AnalUnitKind::DeclSig => {
                // Emit a deterministic warning for every 5th decl.
                if unit.id % 5 == 0 {
                    pt.fcu.diags.emit(
                        unit,
                        FileId(unit.id % 4),
                        SourceSpan::new(unit.id * 10, unit.id * 10 + 5),
                        Severity::Warning,
                        Some(2001),
                        format!("sig warning for decl {}", unit.id),
                    );
                }
                Ok(unit.id)
            }
            fcu::AnalUnitKind::FnVerify => {
                let d = DeclId(unit.id);
                // Demand own DeclSig and neighbor DeclSig to exercise cross-unit single-flight.
                let _ = pt.drive_unit(
                    AnalUnit::decl_sig(d),
                    &|p: &mut PerThread<'_>, u: AnalUnit| {
                        if u.id % 5 == 0 {
                            p.fcu.diags.emit(
                                u,
                                FileId(u.id % 4),
                                SourceSpan::new(u.id * 10, u.id * 10 + 5),
                                Severity::Warning,
                                Some(2001),
                                format!("sig warning for decl {}", u.id),
                            );
                        }
                        Ok(u.id)
                    },
                )?;

                // Synthesize a deterministic child decl & intern a canonical OpenInstanceKey.
                let _synth = pt.fcu.decls.intern_synth_decl(
                    SynthDeclKey::Provenance {
                        parent: unit,
                        site_seq: 0,
                    },
                    DeclMeta {
                        pkg: PackageId(0),
                        kind: DeclKind::SyntheticEnum,
                        boundary: ContractBoundary::Private,
                        file: FileId(unit.id % 4),
                        module: ModuleId(0),
                        flags: DeclFlags::IS_SYNTHETIC,
                        hir_item: u32::MAX,
                        name: SymId(0),
                        parent: OptDeclId::NONE,
                        stable_hash: StableDefHash128::ZERO,
                    },
                );
                let _inst = pt.fcu.open_instances.get_or_intern(OpenInstanceKey {
                    owner: DeclId(unit.id % 6),
                    decl_inputs: fcu::ExtraSlice { start: 0, len: 0 },
                    ordinary_inputs: fcu::ExtraSlice { start: 0, len: 0 },
                    signature: TermId(unit.id % 8),
                    hole_domains: fcu::ExtraSlice { start: 0, len: 0 },
                });

                if unit.id % 7 == 0 {
                    pt.fcu.diags.emit(
                        unit,
                        FileId(unit.id % 4),
                        SourceSpan::new(unit.id * 10 + 2, unit.id * 10 + 8),
                        Severity::Error,
                        Some(7301),
                        format!("verify diagnostic on decl {}", unit.id),
                    );
                }

                let sid = pt.fcu.summaries.publish(&SummaryInput {
                    flags: VerifyFlags(VerifyFlags::TERMINATES | VerifyFlags::AFFINE_ONCE_VERIFIED),
                    safety_level: SafetyLevel::Safe,
                    purity_tier: PurityTier::P4,
                    memory_effect: MemoryEffect::ArgMemRead,
                    boundary: ContractBoundary::Public,
                    stack_bytes: 64 + unit.id * 8,
                    stack_bound_kind: StackBoundKind::ExactBounded,
                    error_row: TermId(0),
                    effect_row: TermId(0),
                    footprint: &[unit.id, unit.id + 1],
                    reachability: &[],
                    param_contracts: &[1, 2],
                    cleanup_sites: &[],
                    flow_elisions: &[unit.id % 4],
                    text_regions: &[],
                    callsite_behaviors: &[],
                });
                pt.fcu.decls.verify_summaries.publish(d.0, sid);
                Ok(sid.0)
            }
            _ => Ok(0),
        }
    };

    let _stats = fcu.run_units(roots, &executor);

    let sorted_diags = fcu.diags.render_sorted_sexpr();
    let mut hashes = Vec::with_capacity(N as usize);
    let mut sexprs = Vec::with_capacity(N as usize);
    for i in 0..N {
        let sid: FnSummaryId = *fcu
            .decls
            .verify_summaries
            .get(i)
            .expect("summary published");
        let summary = fcu.summaries.get(sid).expect("summary exists");
        hashes.push(summary.summary_hash);
        sexprs.push(DisplayWithFcu(&fcu, summary).to_string());
    }
    (sorted_diags, hashes, sexprs)
}

#[test]
fn determinism_threads_1_vs_threads_8_bit_identical() {
    let (diags_1, hashes_1, sexprs_1) = run_deterministic_workload(1);
    let (diags_8, hashes_8, sexprs_8) = run_deterministic_workload(8);

    assert_eq!(
        diags_1, diags_8,
        "threads=1 and threads=8 must produce bit-identical sorted diagnostics"
    );
    assert_eq!(
        hashes_1, hashes_8,
        "threads=1 and threads=8 must produce bit-identical FnVerificationSummary hashes"
    );
    assert_eq!(
        sexprs_1, sexprs_8,
        "threads=1 and threads=8 must produce bit-identical S-expression summary dumps"
    );
}

#[test]
fn open_instance_parallel_publication_preserves_every_specialization() {
    const LANES: usize = 32;
    const OWNERS: u32 = 32768;
    let fcu = Fcu::new(LANES);
    let start = Barrier::new(LANES);
    let published = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for lane in 0..LANES {
            let (start, fcu) = (&start, &fcu);
            workers.push(scope.spawn(move || {
                let inputs = fcu
                    .pool
                    .alloc_term_slice(ThreadId(lane as u16), &[TermId::U8, TermId::BOOL]);
                start.wait();
                (0..OWNERS)
                    .map(|owner| {
                        let key = OpenInstanceKey {
                            owner: DeclId(owner),
                            decl_inputs: inputs,
                            ordinary_inputs: fcu::ExtraSlice::EMPTY,
                            signature: TermId::VOID,
                            hole_domains: fcu::ExtraSlice::EMPTY,
                        };
                        let id = fcu.open_instances.get_or_intern_in(&fcu.pool, key);
                        let actual = fcu.open_instances.key(id).unwrap();
                        assert!(actual.semantic_eq(&key, &fcu.pool));
                        id
                    })
                    .collect::<Vec<_>>()
            }));
        }
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(fcu.open_instances.len(), OWNERS);
    for ids in &published[1..] {
        assert_eq!(ids, &published[0]);
    }
}

#[test]
fn open_instance_table_deduplicates_across_worker_pool_lanes() {
    let fcu = Fcu::new(4);
    let slice_t0 = fcu
        .pool
        .alloc_term_slice(ThreadId(0), &[TermId::U8, TermId::BOOL]);
    let slice_t1 = fcu
        .pool
        .alloc_term_slice(ThreadId(1), &[TermId::U8, TermId::BOOL]);
    assert_ne!(
        slice_t0.start, slice_t1.start,
        "different worker lanes have distinct raw offsets"
    );

    let key_t0 = OpenInstanceKey {
        owner: DeclId(7),
        decl_inputs: slice_t0,
        ordinary_inputs: fcu::ExtraSlice::EMPTY,
        signature: TermId::VOID,
        hole_domains: fcu::ExtraSlice::EMPTY,
    };
    let key_t1 = OpenInstanceKey {
        owner: DeclId(7),
        decl_inputs: slice_t1,
        ordinary_inputs: fcu::ExtraSlice::EMPTY,
        signature: TermId::VOID,
        hole_domains: fcu::ExtraSlice::EMPTY,
    };

    let id0 = fcu.open_instances.get_or_intern_in(&fcu.pool, key_t0);
    let id1 = fcu.open_instances.get_or_intern_in(&fcu.pool, key_t1);
    assert_eq!(
        id0, id1,
        "identical canonical OpenInstanceKeys from different worker lanes must map to one OpenInstanceId"
    );
    assert_eq!(fcu.open_instances.len(), 1);
}

#[test]
fn bump_slab_lease_resets_on_drop_and_frozen_indices_lookup_via_swisstable() {
    let fcu = Fcu::new(2);
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let retained_first = {
        let mut lease = pt.lease_bump();
        let data = lease.alloc_slice_copy(&[1u64, 2, 3, 4, 5]);
        assert_eq!(data, &[1, 2, 3, 4, 5]);
        assert!(lease.used_bytes() >= 40);
        lease.retained_bytes()
    };
    // Leasing again reuses the reset slab with cursor at 0 and identical retained backing.
    {
        let lease = pt.lease_bump();
        assert_eq!(lease.used_bytes(), 0);
        assert_eq!(lease.retained_bytes(), retained_first);
    }

    // Exercise FrozenImplIndex & FrozenInherentIndex SwissTable build + freeze + O(1) lookup.
    let head = fcu::TypeHeadKey::nominal(DeclId(55));
    fcu.impl_index
        .publish_bucket(DeclId(1), head, vec![DeclId(100), DeclId(101)]);
    fcu.impl_index
        .publish_blankets(DeclId(1), vec![DeclId(200)]);
    fcu.impl_index.freeze();
    assert_eq!(
        fcu.impl_index.lookup_bucket(DeclId(1), head),
        vec![DeclId(100), DeclId(101)]
    );
    assert_eq!(fcu.impl_index.lookup_blankets(DeclId(1)), vec![DeclId(200)]);

    let push_sym = fcu.pool.intern_sym(ThreadId::MAIN, "push");
    fcu.inherent_index.insert(head, push_sym, DeclId(300));
    fcu.inherent_index.freeze();
    assert_eq!(fcu.inherent_index.lookup(head, push_sym), vec![DeclId(300)]);
}

#[test]
fn chase_lev_deque_concurrent_push_pop_steal_no_loss_or_duplication() {
    const TOTAL: usize = 2000;
    let deque = Arc::new(fcu::ChaseLevDeque::new(64));
    let seen: Arc<[AtomicUsize; TOTAL]> = Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));

    std::thread::scope(|s| {
        // 4 thief threads concurrently stealing FIFO while owner pushes & pops LIFO.
        let done_pushing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut thieves = Vec::new();
        for _ in 0..4 {
            let d = deque.clone();
            let seen = seen.clone();
            let done = done_pushing.clone();
            thieves.push(s.spawn(move || {
                loop {
                    match d.steal() {
                        fcu::StealOutcome::Success(u) => {
                            seen[u.id as usize].fetch_add(1, Ordering::Relaxed);
                        }
                        fcu::StealOutcome::Retry => std::thread::yield_now(),
                        fcu::StealOutcome::Empty => {
                            if done.load(Ordering::Acquire) {
                                break;
                            }
                            std::thread::yield_now();
                        }
                    }
                }
            }));
        }

        for i in 0..TOTAL {
            deque.push(AnalUnit::fn_body(DeclId(i as u32)));
            if i % 3 == 0 {
                if let Some(u) = deque.pop() {
                    seen[u.id as usize].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        while let Some(u) = deque.pop() {
            seen[u.id as usize].fetch_add(1, Ordering::Relaxed);
        }
        done_pushing.store(true, Ordering::Release);
        for t in thieves {
            t.join().unwrap();
        }
    });

    for (i, c) in seen.iter().enumerate() {
        assert_eq!(
            c.load(Ordering::SeqCst),
            1,
            "Chase-Lev deque item {i} must be processed exactly once"
        );
    }
}

#[test]
fn wait_graph_prunes_stale_edge_before_clear_wait() {
    let mut wg = fcu::WaitGraph::new();
    let t1 = ThreadId(0);
    let t2 = ThreadId(1);
    let u_a = AnalUnit::fn_verify(fcu::VerifyKey::Decl(DeclId(1)));
    let u_b = AnalUnit::fn_verify(fcu::VerifyKey::Decl(DeclId(2)));
    let u_c = AnalUnit::fn_verify(fcu::VerifyKey::Decl(DeclId(3)));
    let slot_a = fcu::UnitSlotIdx(10);
    let slot_b = fcu::UnitSlotIdx(20);

    // 1. T1 (working on u_b) registers wait on u_a owned by T2 (gen 1).
    let d1 = wg.register_or_detect_cycle(
        t1,
        &[u_b],
        fcu::WaitEdge {
            target_owner: t2,
            target_unit: u_a,
            target_slot: slot_a,
            target_gen: 1,
            requester_unit: u_b,
        },
        |_| true,
    );
    assert_eq!(d1, fcu::WaitDecision::Registered);

    // 2. T2 finishes u_a (slot_a is NO LONGER InProgress at gen 1), immediately starts u_c,
    //    and demands u_b (still owned by T1) BEFORE T1 wakes to call `clear_wait(t1)`.
    //    Because slot_a is no longer live, WaitGraph MUST prune T1's stale edge instead of
    //    fabricating a phantom cycle `(u_a -> u_b -> u_a)`.
    let d2 = wg.register_or_detect_cycle(
        t2,
        &[u_c],
        fcu::WaitEdge {
            target_owner: t1,
            target_unit: u_b,
            target_slot: slot_b,
            target_gen: 2,
            requester_unit: u_c,
        },
        |e| e.target_slot != slot_a,
    );
    assert_eq!(d2, fcu::WaitDecision::Registered);
    assert!(wg.waiting_on[t1.index()].is_none());
    assert!(wg.waiting_on[t2.index()].is_some());
}

#[test]
fn closed_trait_answers_follow_publication_and_database_identity() {
    let first = Fcu::new(1);
    let other = Fcu::new(1);
    let tr = DeclId(800);
    let ty = TermId::U32;
    let head = fcu::TypeHeadKey::primitive(ty.0);
    let check = |db: &Fcu, expected: Option<DeclId>| {
        for _ in 0..2 {
            assert_eq!(
                db.impl_index.has_bucket_entries(tr, head),
                expected.is_some()
            );
            assert_eq!(db.find_matching_trait_impl(tr, ty, &[], &[]), expected);
            assert_eq!(db.type_satisfies_trait_impl(tr, ty), expected.is_some());
        }
    };
    check(&first, None);
    first.impl_index.publish_bucket(tr, head, vec![DeclId(801)]);
    check(&first, Some(DeclId(801)));
    first.impl_index.freeze();
    check(&first, Some(DeclId(801)));
    other.impl_index.publish_bucket(tr, head, Vec::new());
    check(&other, None);
    check(&first, Some(DeclId(801)));
    first.impl_index.publish_bucket(tr, head, Vec::new());
    check(&first, None);
}

#[test]
fn deep_acyclic_chain_forward_and_reverse_across_1_4_16_workers_no_depth_cliff() {
    const CHAIN_LEN: u32 = 400;

    for reverse in [false, true] {
        let mut results_by_jobs: Vec<Vec<u32>> = Vec::new();
        for jobs in [1usize, 4, 16] {
            let fcu = Fcu::new(jobs);
            let mut roots: Vec<WeightedUnit> = (0..CHAIN_LEN)
                .map(|i| WeightedUnit::new(AnalUnit::const_val(DeclId(i)), 1))
                .collect();
            if reverse {
                roots.reverse();
            }

            struct ChainExec;
            impl fcu::UnitExecutor for ChainExec {
                fn execute_unit(
                    &self,
                    pt: &mut PerThread<'_>,
                    unit: AnalUnit,
                ) -> fcu::ElabResult<u32> {
                    let id = unit.id;
                    if id + 1 < CHAIN_LEN {
                        let next_val = pt.drive_unit(AnalUnit::const_val(DeclId(id + 1)), self)?;
                        Ok(next_val.wrapping_add(1))
                    } else {
                        Ok(1)
                    }
                }
            }

            let exec = ChainExec;
            let _stats = fcu.run_units(roots, &exec);
            assert!(
                fcu.diags.sorted_diagnostics().is_empty(),
                "acyclic {CHAIN_LEN}-unit chain (reverse={reverse}, jobs={jobs}) must emit zero diagnostics, got {:?}",
                fcu.diags.sorted_diagnostics()
            );

            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let vals: Vec<u32> = (0..CHAIN_LEN)
                .map(|i| {
                    pt.drive_unit(AnalUnit::const_val(DeclId(i)), &exec)
                        .expect("chain unit must succeed")
                })
                .collect();
            assert_eq!(vals[0], CHAIN_LEN);
            assert_eq!(vals[(CHAIN_LEN - 1) as usize], 1);
            results_by_jobs.push(vals);
        }
        assert_eq!(results_by_jobs[0], results_by_jobs[1]);
        assert_eq!(results_by_jobs[1], results_by_jobs[2]);
    }
}

#[test]
fn true_cycle_beyond_300_depth_still_detected_deterministically() {
    const CHAIN_LEN: u32 = 320;
    const CYCLE_START: u32 = 310;

    struct DeepCycleExec;
    impl fcu::UnitExecutor for DeepCycleExec {
        fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> fcu::ElabResult<u32> {
            let next_id = if unit.id + 1 < CHAIN_LEN {
                unit.id + 1
            } else {
                CYCLE_START
            };
            let v = pt.drive_unit(AnalUnit::const_val(DeclId(next_id)), self)?;
            Ok(v + 1)
        }
    }

    for jobs in [1usize, 4] {
        let fcu = Fcu::new(jobs);
        let roots: Vec<WeightedUnit> = (0..CHAIN_LEN)
            .map(|i| WeightedUnit::new(AnalUnit::const_val(DeclId(i)), 1))
            .collect();
        let exec = DeepCycleExec;
        let _stats = fcu.run_units(roots, &exec);
        let diags = fcu.diags.sorted_diagnostics();
        assert!(
            diags.iter().any(|d| d.code == Some(9001)),
            "true cycle at depth >300 (jobs={jobs}) must still emit cycle diagnostic E9001, got {diags:?}"
        );
    }
}

#[test]
fn worker_bucket_hits_follow_replacement_freeze_and_index_identity() {
    let first = Fcu::new(4);
    let other = Fcu::new(1);
    let tr = DeclId(800);
    let head = fcu::TypeHeadKey::primitive(TermId::U32.0);
    let index = &first.impl_index;
    let id = index.get_or_alloc_bucket_id(tr, head);
    other.impl_index.get_or_alloc_bucket_id(DeclId(1), head);
    let other_id = other.impl_index.get_or_alloc_bucket_id(tr, head);
    assert_ne!(id, other_id);
    let sync = Barrier::new(5);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                // Retain the observed values across the barriers. A failed
                // assertion must not strand another worker at a barrier.
                let mut observed = Vec::new();
                for n in [0, 1, 4, 5, 2, 0] {
                    sync.wait();
                    for _ in 0..3 {
                        observed.push((
                            n,
                            index.get_or_alloc_bucket_id(tr, head),
                            index.lookup_bucket(tr, head),
                            index.lookup_blankets_small(tr),
                        ));
                    }
                    observed.push((
                        0,
                        other.impl_index.get_or_alloc_bucket_id(tr, head),
                        other.impl_index.lookup_bucket(tr, head),
                        other.impl_index.lookup_blankets_small(tr),
                    ));
                    sync.wait();
                }
                for (i, (n, seen, bucket, blankets)) in observed.into_iter().enumerate() {
                    let expected = (0..n).map(DeclId).collect::<Vec<_>>();
                    assert_eq!(seen, if i % 4 == 3 { other_id } else { id });
                    assert_eq!(bucket, expected);
                    assert_eq!(blankets.as_slice(), expected);
                }
            });
        }
        let mut unchanged = true;
        for n in [0, 1, 4, 5, 2, 0] {
            let values = (0..n).map(DeclId).collect::<Vec<_>>();
            index.publish_bucket(tr, head, values.clone());
            index.publish_blankets(tr, values.clone());
            if n % 2 == 0 {
                index.freeze();
            }
            let epoch = index.publish_count();
            index.publish_bucket(tr, head, values.clone());
            index.publish_blankets(tr, values);
            unchanged &= index.publish_count() == epoch;
            sync.wait();
            sync.wait();
        }
        assert!(unchanged);
    });
}
