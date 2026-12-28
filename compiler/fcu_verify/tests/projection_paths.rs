use fcu::{ContractBoundary, SafetyLevel, decl_table::SignatureGuarantee};
use fcu_verify::{
    DepStrength, FootprintEntry, FootprintKind, FootprintRootKind, Projection, ReachSourceKind,
    ReachabilityEdge, SummaryDraft, decode_footprint, decode_reachability, encode_footprint,
    encode_reachability,
};

#[test]
fn structural_containment_and_separation_use_the_entire_path() {
    let parent = Projection::fields(&[2, 0]);
    let child = parent.project(&Projection::Field(1));
    let peer = Projection::fields(&[3, 0, 1]);
    assert_eq!(child, Projection::fields(&[2, 0, 1]));
    assert!(Projection::Whole.covers(&child));
    assert!(parent.covers(&child) && !child.covers(&parent));
    assert!(!parent.disjoint(&child) && !child.disjoint(&parent));
    assert!(!peer.covers(&child) && child.disjoint(&peer));
    assert!(!child.disjoint(&Projection::Interior));
}

#[test]
fn interface_packet_boundaries_are_independent_of_field_indices() {
    use SignatureGuarantee::*;
    let guarantees = [
        Read(2, &[3, 7, 4]),
        Write(0, &[1, 2]),
        Reach(1, &[5, 6, 0]),
        Reach(0, &[]),
        ReachDeref(1, &[]),
        ReachDeref(0, &[2, 1]),
        KillInterior(4),
        Separated(1, 3),
        System,
        Kill(3),
    ];
    let mut words = Vec::new();
    for g in guarantees {
        g.encode(&mut words);
    }
    assert_eq!(
        SignatureGuarantee::decode(&words).collect::<Vec<_>>(),
        guarantees
    );
    assert_eq!(SignatureGuarantee::decode(&words[..4]).next(), None);
}

#[test]
fn summary_codecs_and_hashes_preserve_projection_prefixes() {
    let mut draft = SummaryDraft::scc_bottom(ContractBoundary::Private, SafetyLevel::Safe);
    for path in [
        Projection::Whole,
        Projection::Field(1),
        Projection::fields(&[0, 2, 1]),
    ] {
        draft.footprint.push(FootprintEntry {
            kind: FootprintKind::Write,
            root_kind: FootprintRootKind::Param,
            slot: 0,
            field_or_target: path.clone(),
        });
        draft.reachability.push(ReachabilityEdge {
            source_kind: ReachSourceKind::Param,
            strength: DepStrength::Alive,
            param_slot: 0,
            field_index: path,
        });
    }
    draft.reachability.push(ReachabilityEdge {
        source_kind: ReachSourceKind::Param,
        strength: DepStrength::Alive,
        param_slot: 0,
        field_index: Projection::deref_fields(&[0, 1]),
    });
    let fp = encode_footprint(&draft.footprint);
    let reach = encode_reachability(&draft.reachability);
    assert_eq!(decode_footprint(&fp), draft.footprint);
    assert_eq!(decode_reachability(&reach), draft.reachability);
    assert_eq!(decode_footprint(&fp[..fp.len() - 1]), draft.footprint[..2]);
    assert_eq!(
        decode_reachability(&reach[..reach.len() - 1]),
        draft.reachability[..3]
    );
    let first = draft.compute_summary_hash();
    draft.reachability[2].field_index = Projection::fields(&[1, 2, 1]);
    let second = draft.compute_summary_hash();
    assert_ne!(first, second);
    draft.footprint[2].field_or_target = Projection::fields(&[1, 2, 1]);
    assert_ne!(second, draft.compute_summary_hash());
}

#[test]
fn projected_connections_bind_source_path_and_destination() {
    let source = Projection::ConnectDeref(1, [2, 3].into());
    let sibling = Projection::ConnectDeref(1, [2, 4].into());
    let other_dst = Projection::ConnectDeref(2, [2, 3].into());
    let direct = Projection::ConnectTarget(1);
    assert!(direct.covers(&source));
    assert!(!source.covers(&direct));
    assert!(!source.covers(&sibling));
    assert!(!source.covers(&other_dst));
    let mut draft = SummaryDraft::scc_bottom(ContractBoundary::Public, SafetyLevel::Safe);
    draft.footprint.push(FootprintEntry {
        kind: FootprintKind::Connect,
        root_kind: FootprintRootKind::Param,
        slot: 0,
        field_or_target: source,
    });
    let encoded = encode_footprint(&draft.footprint);
    assert_eq!(decode_footprint(&encoded), draft.footprint);
    assert!(decode_footprint(&encoded[..encoded.len() - 1]).is_empty());
    let hash = draft.compute_summary_hash();
    draft.footprint[0].field_or_target = sibling;
    assert_ne!(hash, draft.compute_summary_hash());
    draft.footprint[0].field_or_target = other_dst;
    assert_ne!(hash, draft.compute_summary_hash());
}

#[test]
fn summary_join_unions_unsorted_deep_paths_and_stabilizes() {
    let mut dst = SummaryDraft::scc_bottom(ContractBoundary::Private, SafetyLevel::Safe);
    let mut src = dst.clone();
    let edge = |index| ReachabilityEdge {
        source_kind: ReachSourceKind::Param,
        strength: DepStrength::Alive,
        param_slot: 0,
        field_index: Projection::fields(&[3, 0, 4, index]),
    };
    dst.reachability.extend((0..96).step_by(2).rev().map(edge));
    src.reachability.extend((0..96).rev().map(edge));
    src.reachability.extend((0..96).map(edge));
    assert!(dst.join_monotone(&src));
    let mut expected: Vec<_> = (0..96).map(edge).collect();
    expected.sort_unstable();
    assert_eq!(dst.reachability, expected);
    assert!(!dst.join_monotone(&src));
    assert_eq!(dst.reachability, expected);
}
