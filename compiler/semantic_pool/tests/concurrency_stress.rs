//! 16-thread concurrent stress test verifying lock-free Acquire/Release reads,
//! exact deduplication across shards and chunks, zero data races, and 100%
//! single-thread vs multi-thread hash & S-expression determinism.

use semantic_pool::*;
use std::sync::{Arc, Barrier};

#[test]
fn sixteen_thread_concurrent_interning_and_dedup_stress() {
    const THREADS: usize = 16;
    const SHARED_COUNT: usize = 600;
    const UNIQUE_PER_THREAD: usize = 400;

    let pool = Arc::new(SemanticPool::with_threads(THREADS));
    let barrier = Arc::new(Barrier::new(THREADS));

    let handles: Vec<_> = (0..THREADS)
        .map(|t| {
            let pool = Arc::clone(&pool);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let tid = ThreadId(t as u16);
                barrier.wait();

                let mut shared_syms = Vec::with_capacity(SHARED_COUNT);
                let mut shared_terms = Vec::with_capacity(SHARED_COUNT);
                let mut shared_envs = Vec::with_capacity(SHARED_COUNT);
                let mut shared_memos = Vec::with_capacity(SHARED_COUNT);

                // Interleave shared keys (high contention / dedup) with per-thread unique keys
                // (forces multi-chunk allocation & shard table doubling concurrently with readers).
                for i in 0..SHARED_COUNT {
                    // Permute order per thread so threads race on different keys & shards.
                    let k = (i * 13 + t * 37) % SHARED_COUNT;
                    let name = format!("shared_sym_{k}");
                    let sym = pool.intern_sym(tid, &name);
                    assert_eq!(pool.sym_str(sym), name);

                    let int_term = pool.intern_term(tid, &TermKey::ValIntI32((k as i32) * 7 + 3));
                    let nom = pool.intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl: DeclId(100 + (k as u32)),
                            args: &[TermId::U8, int_term],
                        },
                    );
                    let ptr = pool.intern_term(tid, &TermKey::Pointer(nom));
                    let err = pool.intern_term(
                        tid,
                        &TermKey::ErrorResult {
                            errors: &[nom],
                            result: ptr,
                        },
                    );
                    // Concurrent lock-free read immediately after publication.
                    assert_eq!(pool.raw_tag(err), RawTag::ERROR_RESULT);
                    assert_eq!(pool.sort(err), Sort::Type);

                    let env = pool.intern_env(
                        tid,
                        &[
                            RuntimeAtom::local(k as u32, (k as u32) + 1),
                            RuntimeAtom::field(0, 2),
                        ],
                    );
                    assert_eq!(pool.env_len(env), 2);

                    let memo_entry = MemoizedCallEntry {
                        result: err,
                        steps_spent: (k as u32) + 10,
                        deps: DepSliceId(k as u32),
                    };
                    let published = pool.put_memoized_call(
                        tid,
                        DeclId(5000 + (k as u32)),
                        &[TermId::U8, int_term],
                        0,
                        0,
                        memo_entry,
                    );
                    assert_eq!(published.result, err);

                    shared_syms.push((k, sym));
                    shared_terms.push((k, err));
                    shared_envs.push((k, env));
                    shared_memos.push((k, published));
                }

                // Thread-unique allocations to push past initial ShardTable capacity (256)
                // and across TermChunk boundaries (4,096).
                for j in 0..UNIQUE_PER_THREAD {
                    let s = format!("t{t}_unique_{j}");
                    let sym = pool.intern_sym(tid, &s);
                    let v = pool.intern_term(tid, &TermKey::ValString(sym));
                    let rec = pool.intern_term(tid, &TermKey::Record(&[(sym, TermId::I64)]));
                    let tup = pool.intern_term(tid, &TermKey::ValTuple(&[v, TermId::VAL_TRUE]));
                    assert_eq!(pool.raw_tag(rec), RawTag::RECORD);
                    assert_eq!(pool.raw_tag(tup), RawTag::VAL_TUPLE);
                    assert_eq!(pool.sym_str(sym), s);
                }

                shared_syms.sort_by_key(|&(k, _)| k);
                shared_terms.sort_by_key(|&(k, _)| k);
                shared_envs.sort_by_key(|&(k, _)| k);
                shared_memos.sort_by_key(|&(k, _)| k);
                (shared_syms, shared_terms, shared_envs, shared_memos)
            })
        })
        .collect();

    let results: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("worker"))
        .collect();

    // Every single thread MUST have observed the EXACT SAME deduplicated handles!
    let (ref syms0, ref terms0, ref envs0, ref memos0) = results[0];
    for (t, (syms, terms, envs, memos)) in results.iter().enumerate().skip(1) {
        assert_eq!(syms, syms0, "SymId dedup mismatch on thread {t}");
        assert_eq!(terms, terms0, "TermId dedup mismatch on thread {t}");
        assert_eq!(envs, envs0, "RuntimeEnvId dedup mismatch on thread {t}");
        assert_eq!(
            memos, memos0,
            "MemoizedCallEntry dedup mismatch on thread {t}"
        );
    }

    // Verify 100% single-thread vs 16-thread hash & S-expression bit-exact determinism!
    let seq_pool = SemanticPool::with_threads(1);
    for &(k, mt_term) in terms0 {
        let int_term =
            seq_pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32((k as i32) * 7 + 3));
        let nom = seq_pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Nominal {
                decl: DeclId(100 + (k as u32)),
                args: &[TermId::U8, int_term],
            },
        );
        let ptr = seq_pool.intern_term(ThreadId::MAIN, &TermKey::Pointer(nom));
        let st_term = seq_pool.intern_term(
            ThreadId::MAIN,
            &TermKey::ErrorResult {
                errors: &[nom],
                result: ptr,
            },
        );
        assert_eq!(
            pool.stable_hash(mt_term),
            seq_pool.stable_hash(st_term),
            "stable_hash diverged between 16-thread and 1-thread at k={k}"
        );
        assert_eq!(
            format!("{}", TermDisplay(&pool, mt_term)),
            format!("{}", TermDisplay(&seq_pool, st_term)),
            "S-expression Display diverged between 16-thread and 1-thread at k={k}"
        );
    }

    let stats = pool.stats();
    assert!(stats.dynamic_terms > 10_000);
    assert_eq!(stats.memo_entries, SHARED_COUNT);
}
