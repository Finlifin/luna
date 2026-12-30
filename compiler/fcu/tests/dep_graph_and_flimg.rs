//! Integration tests for Zig-style pooled `DepGraph` early cutoff, mutual-recursion cycle
//! breaking, CSR high-bit single-edge inline snapshots, `BodyStore` streaming drop, and
//! zero-copy `.flimg` (`FLIM` v1) write -> atomic rename -> `mmap` mount -> demand-paging
//! & corruption resilience.

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use body_ir::{
    AnalUnitId, BodyIr, BodyIrBuilder, ContractBoundary as BodyContractBoundary, FunctionPhase,
    RawOp, SafetyLevel as BodySafetyLevel, SourceRange,
};
use fcu::{
    AnalUnit, CSR_HIGH_BIT_INLINE, ContractBoundary, DeclEntryPod, DeclId, DepGraph, Dependee,
    EarlyCutoffOutcome, FLIMG_CHUNK_SIZE, Fcu, FlimgBuilder, FlimgError, FnVerificationSummary,
    ImportedDeclEntry, MappedFlimg, MemoryEffect, OutdatedKind, PurityTier, RawTag, SafetyLevel,
    StackBoundKind, SummaryInput, TermId, TypeRef, UnitStatus, VerifyFlags, VerifyKey,
};

fn make_sample_body(decl: DeclId) -> BodyIr {
    let mut b = BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_body(decl).pack_u64()),
        decl,
        FunctionPhase::Runtime,
        BodySafetyLevel::Safe,
        BodyContractBoundary::Public,
        SourceRange { start: 0, end: 16 },
    );
    let e0 = b.push_expr(
        RawOp(0x07), // LitI64
        42,
        TypeRef::from_closed(TermId::I64),
        SourceRange { start: 0, end: 2 },
    );
    b.finish(e0)
}

fn unique_temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "flurry_fcu_test_{label}_{}_{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn dep_graph_early_cutoff_stops_cascade_when_summary_unchanged() {
    let fcu = Fcu::new(1);
    let u_helper_body = fcu.units.get_or_alloc(AnalUnit::fn_body(DeclId(1)));
    let u_helper_verify = fcu
        .units
        .get_or_alloc(AnalUnit::fn_verify(VerifyKey::Decl(DeclId(1))));
    let u_caller1_verify = fcu
        .units
        .get_or_alloc(AnalUnit::fn_verify(VerifyKey::Decl(DeclId(2))));
    let u_caller2_verify = fcu
        .units
        .get_or_alloc(AnalUnit::fn_verify(VerifyKey::Decl(DeclId(3))));
    let u_root_verify = fcu
        .units
        .get_or_alloc(AnalUnit::fn_verify(VerifyKey::Decl(DeclId(4))));

    // Build dependency chain:
    //   SrcBodyHash(1) -> FnBody(1) -> [explicit] FnVerify(1) [produces FnSummary(1)]
    //                  -> FnVerify(2) [produces FnSummary(2)] -> FnVerify(4)
    //                  -> FnVerify(3) [produces FnSummary(3)] -> FnVerify(4)
    fcu.deps
        .set_unit_deps_slice(u_helper_body, &[Dependee::SrcBodyHash(DeclId(1))]);
    fcu.deps
        .set_unit_deps_slice(u_helper_verify, &[Dependee::SrcBodyHash(DeclId(1))]);
    fcu.deps
        .set_unit_deps_slice(u_caller1_verify, &[Dependee::FnSummary(DeclId(1))]);
    fcu.deps
        .set_unit_deps_slice(u_caller2_verify, &[Dependee::FnSummary(DeclId(1))]);
    fcu.deps.set_unit_deps_slice(
        u_root_verify,
        &[
            Dependee::FnSummary(DeclId(2)),
            Dependee::FnSummary(DeclId(3)),
        ],
    );

    // Seed initial fingerprints.
    fcu.deps
        .set_fingerprint(Dependee::FnSummary(DeclId(1)), 0xAABB_CCDD_1122_3344);
    fcu.deps
        .set_fingerprint(Dependee::FnSummary(DeclId(2)), 0x2222);
    fcu.deps
        .set_fingerprint(Dependee::FnSummary(DeclId(3)), 0x3333);

    // ── Case 1: Edit helper body, but FnSummary(1) is UNCHANGED -> Early Cutoff! ──
    fcu.deps.mark_dependee_outdated(
        OutdatedKind::NotMarkedPo,
        Dependee::SrcBodyHash(DeclId(1)),
        &fcu.units,
    );

    assert_eq!(fcu.deps.status(u_helper_verify), UnitStatus::MaybeDirty);
    assert_eq!(fcu.deps.status(u_caller1_verify), UnitStatus::MaybeDirty);
    assert_eq!(fcu.deps.status(u_caller2_verify), UnitStatus::MaybeDirty);
    assert_eq!(fcu.deps.status(u_root_verify), UnitStatus::MaybeDirty);

    let batch1 = fcu.deps.find_outdated_to_analyze(&fcu.units);
    assert!(batch1.contains(&u_helper_body));
    assert!(batch1.contains(&u_helper_verify));
    assert!(!batch1.contains(&u_caller1_verify));
    assert!(!batch1.contains(&u_root_verify));

    // Re-analyze helper body (leaf) & helper verify with UNCHANGED summary fingerprint!
    fcu.deps.finish_leaf_reanalysis(u_helper_body);
    let outcome = fcu.deps.finish_reanalysis(
        u_helper_verify,
        Dependee::FnSummary(DeclId(1)),
        0xAABB_CCDD_1122_3344, // UNCHANGED!
        &fcu.units,
    );
    assert_eq!(outcome, EarlyCutoffOutcome::Unchanged);

    // Early cutoff MUST immediately restore caller1, caller2, and root back to Clean!
    assert_eq!(fcu.deps.status(u_caller1_verify), UnitStatus::Clean);
    assert_eq!(fcu.deps.status(u_caller2_verify), UnitStatus::Clean);
    assert_eq!(fcu.deps.status(u_root_verify), UnitStatus::Clean);
    assert!(fcu.deps.find_outdated_to_analyze(&fcu.units).is_empty());

    // ── Case 2: Edit helper body and FnSummary(1) CHANGES -> cascade propagates! ──
    fcu.deps.mark_dependee_outdated(
        OutdatedKind::NotMarkedPo,
        Dependee::SrcBodyHash(DeclId(1)),
        &fcu.units,
    );
    let _ = fcu.deps.find_outdated_to_analyze(&fcu.units);
    let outcome2 = fcu.deps.finish_reanalysis(
        u_helper_verify,
        Dependee::FnSummary(DeclId(1)),
        0x9999_8888_7777_6666, // CHANGED!
        &fcu.units,
    );
    assert_eq!(outcome2, EarlyCutoffOutcome::Changed);

    let batch2 = fcu.deps.find_outdated_to_analyze(&fcu.units);
    assert!(batch2.contains(&u_caller1_verify));
    assert!(batch2.contains(&u_caller2_verify));
    assert!(!batch2.contains(&u_root_verify));
}

#[test]
fn dep_graph_freelist_recycling_and_csr_inline_roundtrip() {
    let fcu = Fcu::new(1);
    let u0 = fcu.units.get_or_alloc(AnalUnit::decl_sig(DeclId(10)));
    let u1 = fcu.units.get_or_alloc(AnalUnit::decl_sig(DeclId(11)));
    let u2 = fcu.units.get_or_alloc(AnalUnit::fn_body(DeclId(12)));

    // Repeatedly replace deps on u0 -> must recycle DepEntry slots via freelist.
    for round in 0..10u32 {
        fcu.deps.set_unit_deps_slice(
            u0,
            &[
                Dependee::ConstVal(DeclId(round % 3)),
                Dependee::NominalLayout(DeclId(1)),
            ],
        );
    }
    let cap_after = fcu.deps.total_entry_capacity();
    assert!(
        cap_after < 20,
        "freelist must recycle DepEntry slots without unbounded growth (got {cap_after})"
    );

    // Single-edge dependee (ConstVal(99) -> only u2) vs multi-edge (NominalLayout(1) -> u0, u1, u2).
    fcu.deps
        .set_unit_deps_slice(u0, &[Dependee::NominalLayout(DeclId(1))]);
    fcu.deps
        .set_unit_deps_slice(u1, &[Dependee::NominalLayout(DeclId(1))]);
    fcu.deps.set_unit_deps_slice(
        u2,
        &[
            Dependee::NominalLayout(DeclId(1)),
            Dependee::ConstVal(DeclId(99)),
        ],
    );
    fcu.deps.mark_verified(u0);
    fcu.deps.mark_computing(u1);

    let snap = fcu.deps.export_csr_snapshot(fcu.units.len() as usize);
    assert!(
        snap.inline_single_edge_count() >= 1,
        "single-depender dependee must use CSR_HIGH_BIT_INLINE optimization"
    );
    assert!(
        snap.offsets
            .iter()
            .any(|&o| (o & CSR_HIGH_BIT_INLINE) != 0 && (o & !CSR_HIGH_BIT_INLINE) == u2.0)
    );

    // Import into a fresh DepGraph and verify exact round-trip of edges and status bits.
    let imported = DepGraph::new(true);
    imported.import_csr_snapshot(&snap);
    let mut nl_deps = imported.dependers_of(Dependee::NominalLayout(DeclId(1)));
    nl_deps.sort();
    assert_eq!(nl_deps, vec![u0, u1, u2]);
    assert_eq!(
        imported.dependers_of(Dependee::ConstVal(DeclId(99))),
        vec![u2]
    );
    assert_eq!(imported.status(u0), UnitStatus::Verified);
    assert_eq!(imported.status(u1), UnitStatus::Computing);
}

#[test]
fn dep_graph_mutual_recursion_cycle_breaker_skips_fn_body() {
    let fcu = Fcu::new(1);
    let sig_a = fcu.units.get_or_alloc(AnalUnit::decl_sig(DeclId(1)));
    let sig_b = fcu.units.get_or_alloc(AnalUnit::decl_sig(DeclId(2)));
    let body_c = fcu.units.get_or_alloc(AnalUnit::fn_body(DeclId(3)));

    // Mutually recursive header cycle sig_a <-> sig_b, with body_c depending on sig_a.
    fcu.deps.set_unit_deps_slice(
        sig_a,
        &[
            Dependee::SrcHeaderHash(DeclId(1)),
            Dependee::DeclSig(DeclId(2)),
        ],
    );
    fcu.deps
        .set_unit_deps_slice(sig_b, &[Dependee::DeclSig(DeclId(1))]);
    fcu.deps
        .set_unit_deps_slice(body_c, &[Dependee::DeclSig(DeclId(1))]);

    fcu.deps.mark_dependee_outdated(
        OutdatedKind::NotMarkedPo,
        Dependee::SrcHeaderHash(DeclId(1)),
        &fcu.units,
    );

    // sig_a is in `outdated` with po_deps == 1 (from sig_b), so outdated_ready is empty!
    // Cycle breaker must pick sig_a (highest fanout = 2: sig_b + body_c) and never pick body_c.
    let next = fcu.deps.find_outdated_to_analyze(&fcu.units);
    assert_eq!(next, vec![sig_a]);
}

#[test]
fn flimg_atomic_write_mmap_mount_swisstable_demand_page_and_corruption_resilience() {
    let dir = unique_temp_dir("flimg_roundtrip");

    // 1. Construct a realistic multi-chunk .flimg image with >128 KiB of cold BodyIr payloads
    //    so hot sections (chunks 0..1) and cold BodyIr chunks are strictly separated!
    let mut builder = FlimgBuilder::new(0x1234_5678_9ABC_DEF0, 42);
    builder.pkg_merkle_key = [0xAB; 32];
    builder.imported_decls.push(ImportedDeclEntry {
        pkg_idx: 0,
        _pad: 0,
        local_hint: 7,
        stable_def_hash: [0x11; 16],
    });
    builder.term_tags = vec![RawTag(0), RawTag(3), RawTag(11)];
    builder.term_data = vec![19, 25, 42];
    builder.term_extra = vec![1, 2, 3, 4];
    builder.structural_end = 2;

    let str_foo = builder.intern_string("std.collections.Vec.push");
    builder.decls.push(DeclEntryPod {
        kind: 0,
        safety_level: SafetyLevel::Safe as u8,
        boundary: ContractBoundary::Public as u8,
        _pad: 0,
        flags: 0b101,
        sig_term: 2,
        layout_offset: 0,
        const_val: 0,
        name_str_idx: str_foo,
        header_hir_hash: [0x22; 16],
        body_hir_hash: [0x33; 16],
        extra_start: 0,
        extra_len: 0,
    });

    // Populate ExportSwissTable & ImplSwissTable.
    builder.exports.push((0, "Vec".to_string(), 0, 0));
    builder.exports.push((0, "String".to_string(), 1, 0));
    builder.exports.push((2, "parse_json".to_string(), 5, 0));

    let trait_hash = [0xAA; 16];
    let head_hash = [0xBB; 16];
    builder
        .impl_buckets
        .push((trait_hash, head_hash, vec![10, 20, 30]));

    // Populate a 96B FnVerificationSummary.
    let fcu = Fcu::new(1);
    let sid = fcu.summaries.publish(&SummaryInput {
        flags: VerifyFlags(VerifyFlags::IS_PURE | VerifyFlags::TERMINATES),
        safety_level: SafetyLevel::Verified,
        purity_tier: PurityTier::P5,
        memory_effect: MemoryEffect::None,
        boundary: ContractBoundary::Public,
        stack_bytes: 128,
        stack_bound_kind: StackBoundKind::ExactBounded,
        error_row: fcu::TermId(0),
        effect_row: fcu::TermId(0),
        footprint: &[],
        reachability: &[],
        param_contracts: &[1, 0],
        cleanup_sites: &[],
        flow_elisions: &[7],
        text_regions: &[],
        callsite_behaviors: &[],
    });
    let expected_summary: FnVerificationSummary = *fcu.summaries.get(sid).unwrap();
    builder.fn_summaries.push(expected_summary);

    // Populate DepGraph CSR snapshot.
    let u0 = fcu.units.get_or_alloc(AnalUnit::fn_body(DeclId(0)));
    fcu.deps
        .set_unit_deps_slice(u0, &[Dependee::DeclSig(DeclId(0))]);
    builder.dep_snapshot = Some(fcu.deps.export_csr_snapshot(1));

    // Populate cold BodyIr section: 1 real BodyIr + a 96 KiB cold padding blob so cold chunk >= 2.
    let body = make_sample_body(DeclId(0));
    builder.add_body_ir(0, &body);
    let big_cold_blob = vec![0x5Au8; FLIMG_CHUNK_SIZE + 32768];
    builder
        .body_blobs
        .push((99, 1024, 0, big_cold_blob.clone()));
    builder.cold_decl_paths = vec![Some("std.collections.Vec.push".to_string())];

    // 2. Content-addressed atomic write + mmap mount.
    let (flimg_path, _digest) = builder
        .write_content_addressed(&dir)
        .expect("atomic content-addressed write must succeed");

    // Standalone open verifies ONLY header + chunk table: 0 payload chunks verified!
    let standalone = MappedFlimg::open_standalone(&flimg_path).expect("standalone open succeeds");
    assert_eq!(
        standalone.verified_chunk_count(),
        0,
        "standalone open must NOT eagerly verify any payload chunk"
    );
    drop(standalone);

    // `open_and_bind` binds ImportTable (in chunk 0), leaving all cold chunks unverified!
    let mapped = MappedFlimg::open_and_bind(&flimg_path, &fcu).expect("mmap mount must succeed");
    assert_eq!(
        mapped.verified_chunk_count(),
        1,
        "open_and_bind must verify ONLY chunk 0 containing ImportTable"
    );
    assert!(mapped.chunk_count() >= 2);

    // 3. Zero-copy SwissTable lookups & FnSummary read straight off mmap!
    assert_eq!(mapped.lookup_export(0, "Vec").unwrap(), Some(DeclId(0)));
    assert_eq!(mapped.lookup_export(0, "String").unwrap(), Some(DeclId(1)));
    assert_eq!(
        mapped.lookup_export(2, "parse_json").unwrap(),
        Some(DeclId(5))
    );
    assert_eq!(mapped.lookup_export(0, "Missing").unwrap(), None);
    assert_eq!(
        mapped.lookup_impl_slot(trait_hash, head_hash).unwrap(),
        &[10, 20, 30]
    );
    assert_eq!(mapped.fn_summary(0).unwrap(), &expected_summary);

    // Cold blob chunk at the tail of the file must STILL be unverified!
    let last_chunk = mapped.chunk_count() - 1;
    assert!(
        !mapped.is_chunk_verified(last_chunk),
        "hot queries must NEVER fault/verify cold tail chunks"
    );

    // 4. Demand-page BodyIr(0) & raw cold blob(99).
    let decoded_body = mapped
        .body_ir(0)
        .expect("demand-paged BodyIr(0) must verify & decode")
        .expect("BodyIr(0) present");
    assert_eq!(decoded_body.ops.len(), body.ops.len());
    let cold_bytes = mapped
        .body_ir_bytes(99)
        .expect("cold blob 99 must verify")
        .expect("cold blob 99 present");
    assert_eq!(cold_bytes, big_cold_blob.as_slice());
    assert_eq!(
        mapped.cold_decl_path(0).unwrap(),
        Some("std.collections.Vec.push")
    );

    // 5. Corruption resilience: flip 1 bit inside the cold tail chunk on a copy of the file!
    let corrupt_path = dir.join("corrupt_cold_chunk.flimg");
    std::fs::copy(&flimg_path, &corrupt_path).unwrap();
    {
        let body_sec = mapped.header().sections[fcu::SectionId::BodyIndexAndIr as usize];
        // Target a byte well inside `big_cold_blob` in the tail 64 KiB chunk.
        let target_offset = body_sec.byte_offset + body_sec.byte_len - 1024;
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&corrupt_path)
            .unwrap();
        f.seek(SeekFrom::Start(target_offset)).unwrap();
        f.write_all(&[0xFF]).unwrap();
        f.sync_all().unwrap();
    }

    // Open & hot queries MUST STILL SUCCEED (demand-paged verification!),
    // while reading the corrupted cold blob MUST return Err(FlimgError::ChunkChecksumMismatch)!
    let corrupt_mapped =
        MappedFlimg::open_standalone(&corrupt_path).expect("lazy open skips uncorrupted header");
    assert_eq!(
        corrupt_mapped.lookup_export(0, "Vec").unwrap(),
        Some(DeclId(0))
    );
    let err = corrupt_mapped
        .body_ir_bytes(99)
        .expect_err("bit flip in cold chunk must be rejected deterministically");
    assert!(
        matches!(err, FlimgError::ChunkChecksumMismatch { .. }),
        "expected ChunkChecksumMismatch, got {err:?}"
    );

    // 6. Header corruption test.
    let bad_hdr_path = dir.join("corrupt_header.flimg");
    std::fs::copy(&flimg_path, &bad_hdr_path).unwrap();
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&bad_hdr_path)
            .unwrap();
        f.seek(SeekFrom::Start(16)).unwrap();
        f.write_all(&[0x01]).unwrap();
        f.sync_all().unwrap();
    }
    let hdr_err = MappedFlimg::open_standalone(&bad_hdr_path).unwrap_err();
    assert!(matches!(hdr_err, FlimgError::HeaderChecksumMismatch));

    // Clean up temporary test directory.
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn body_store_streaming_drop_reclaims_budget_bytes() {
    let fcu = Fcu::new(1);
    let body = Arc::new(make_sample_body(DeclId(0)));
    let approx = body.approx_bytes();
    let h = fcu.body_store.insert(body);
    assert_eq!(fcu.body_store.live_count(), 1);
    assert_eq!(fcu.body_store.in_flight_bytes(), approx);
    assert!(fcu.body_store.get(h).is_some());

    // Simulate post-FnVerify streaming drop in `luna check`.
    assert!(fcu.body_store.drop_body(h));
    assert_eq!(fcu.body_store.live_count(), 0);
    assert_eq!(fcu.body_store.dropped_count(), 1);
    assert_eq!(fcu.body_store.in_flight_bytes(), 0);
    assert!(fcu.body_store.get(h).is_none());
}

#[test]
fn body_store_retirement_preserves_declared_roots_across_holes() {
    let fcu = Fcu::new(1);
    let store = &fcu.body_store;
    let body = Arc::new(make_sample_body(DeclId(0)));
    let early = store.insert(body.clone());
    let declared = store.insert(body.clone());
    let late = store.insert(body.clone());
    assert!(store.drop_body(early));
    store.release_except([
        declared,
        declared,
        fcu::BodyIrHandle::NONE,
        fcu::BodyIrHandle::DROPPED,
    ]);
    assert!(Arc::ptr_eq(&store.get(declared).unwrap(), &body));
    assert!(store.get(late).is_none());
    assert_eq!(store.in_flight_bytes(), body.approx_bytes());
    store.release_except([]);
    store.release_except([]);
    assert_eq!(store.live_count(), 0);
    assert_eq!(store.dropped_count(), 3);
    assert_eq!(store.in_flight_bytes(), 0);
}

#[test]
fn truncated_flimg_returns_error_instead_of_panicking() {
    let dir = unique_temp_dir("flimg_truncated");
    let bad_path = dir.join("truncated.flimg");
    std::fs::write(&bad_path, b"SHORT_CORRUPT_16").unwrap();
    let err = MappedFlimg::open_standalone(&bad_path).unwrap_err();
    assert!(
        matches!(
            err,
            FlimgError::TooSmall { actual: 16, .. }
                | FlimgError::FileLengthMismatch { actual: 16, .. }
        ),
        "expected TooSmall or FileLengthMismatch, got {err:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
