use super::fixture_test_support::plan;
use crate::services::discord::inflight::{
    InflightTurnIdentity, load_inflight_state, save_inflight_state,
};
use crate::services::discord::outbound::o_delivery_evidence::tests::Fixture;
use std::sync::atomic::Ordering;

pub(in crate::services::discord) async fn assert_receipted_fixture_suppressed(
    f: &Fixture,
    pool: &sqlx::PgPool,
) {
    let _o = crate::services::tui_o::cutover::test_override::force_channels(&[(
        f.row.channel_id,
        f.row.runtime_kind.unwrap(),
    )]);
    let (http, _http_guard) = f.http().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    for denial in 0..3 {
        let provider = f.row.provider_kind().unwrap();
        save_inflight_state(&f.row).unwrap();
        let before = if denial == 0 {
            crate::services::discord::inflight::clear_inflight_state_for_captured_episode(
                &provider,
                f.row.channel_id,
                &InflightTurnIdentity::from_state(&f.row),
                f.row.turn_nonce.as_deref(),
            );
            assert!(load_inflight_state(&provider, f.row.channel_id).is_none());
            None
        } else {
            let mut b = f.row.clone();
            if denial == 1 {
                b.turn_start_offset = Some(f.row.last_offset + 1);
            } else {
                b.turn_nonce = Some("next input".into());
                b.relay_owner_kind = crate::services::discord::inflight::RelayOwnerKind::Watcher;
            }
            save_inflight_state(&b).unwrap();
            Some(b)
        };
        let reads = f.get_calls.load(Ordering::SeqCst);
        plan(
            f,
            &shared,
            &http,
            before,
            None,
            &mut None,
            false,
            (
                f.row.turn_start_offset.unwrap_or(0),
                f.row.turn_start_offset.unwrap_or(0),
            ),
        )
        .await;
        assert!(f.get_calls.load(Ordering::SeqCst) > reads);
    }

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM relay_dead_letter WHERE channel_id=$1")
            .bind(f.row.channel_id.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        count, 0,
        "shared receipt must reach the production terminal seam"
    );
}
