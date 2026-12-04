use super::*;

pub fn fixture() -> Vec<EpisodeMetadata> {
    let episode = Uuid::from_u128(1);
    let source = SourceIdentity {
        incarnation: Uuid::from_u128(2),
        opener: 10,
        digest: "native".into(),
    };
    let piece = ExactPieceRef {
        episode,
        source: source.clone(),
        native_unit: "row-1".into(),
        kind: "tool_result_error".into(),
        range: (10, 20),
        plan_version: 1,
        plan_digest: "plan".into(),
        piece_index: 0,
        piece_count: 1,
        payload_digest: "body".into(),
        obligation: Uuid::from_u128(3),
        attempt: Uuid::from_u128(4),
    };
    let frontier = FrontierWitness {
        id: Uuid::from_u128(5),
        source: source.clone(),
        range: (10, 20),
        digest: "durable".into(),
    };
    let manifest = ExactTerminalManifest {
        source: source.clone(),
        seal: Some(TerminalSeal {
            source: source.clone(),
            terminal_identity: "own-terminal".into(),
            terminal_end: 20,
            capture_witness: Uuid::from_u128(6),
            derive_witness: Uuid::from_u128(7),
        }),
        captured_through: 20,
        derived_through: 20,
        membership_digest: "membership".into(),
        required: vec![piece.clone()],
        no_body_policy: None,
    };
    let pin = ExactEpisodePin {
        episode,
        owner: "owner".into(),
        execution_nonce: "execution".into(),
        turn_nonce: "turn".into(),
        inflight_identity: "inflight".into(),
        born_generation: 1,
        channel_id: "10".into(),
        expected_author: "bot".into(),
        source: Some(source),
        context: FrozenSettlementContext {
            intake: Some((9, 1)),
            dispatch: None,
            aliases: vec!["alias".into()],
            required_effects: vec!["intake".into()],
            policy_version: 1,
        },
    };
    vec![
        EpisodeEvidence::Pin(pin),
        EpisodeEvidence::Manifest(manifest.clone()),
        EpisodeEvidence::Obligation {
            piece: piece.clone(),
        },
        EpisodeEvidence::Attempt {
            piece: piece.clone(),
            frontier: frontier.clone(),
        },
        EpisodeEvidence::Transport {
            piece: piece.clone(),
            receipt: DirectReceipt {
                requested_channel: "10".into(),
                returned_channel: "10".into(),
                message_id: "100".into(),
                author: "bot".into(),
                payload_digest: "body".into(),
            },
        },
        EpisodeEvidence::Committed {
            piece: piece.clone(),
            frontier: frontier.clone(),
        },
        EpisodeEvidence::WholeFrontier {
            manifest,
            pieces: vec![piece],
            frontier,
        },
    ]
    .into_iter()
    .enumerate()
    .map(|(i, e)| EpisodeMetadata::new(episode, Uuid::from_u128(100 + i as u128), e))
    .collect()
}
fn resolve(records: Vec<EpisodeMetadata>) -> StrictResolution {
    resolve_strict(
        Uuid::from_u128(1),
        &ConsistentEpisodeSnapshot::fixture(records),
    )
}
