//! A managed writer waits for the binding that an independent relay restores after boot.

use super::*;
use crate::services::tui_o::{store::OEra, writer::local_retry};

#[derive(Clone, Copy)]
pub(super) enum BindingBoot {
    Existing,
    Rehydrate,
    RehydrateAfter(Duration),
    Missing,
}

pub(super) fn remove_binding(mode: BindingBoot) -> Option<dedupe::TuiRuntimeBinding> {
    if matches!(mode, BindingBoot::Existing) {
        return None;
    }
    let binding = dedupe::runtime_binding_for_tmux_session(CANARY_TMUX)
        .expect("capture the actual current incarnation before removing its memory binding");
    assert!(dedupe::clear_tmux_runtime_binding(CANARY_TMUX));
    assert!(dedupe::runtime_binding_for_tmux_session(CANARY_TMUX).is_none());
    assert!(!dedupe::codex_verified_channel_delivery_allowed(
        CANARY_CHANNEL
    ));
    Some(binding)
}

pub(super) fn rehydrate(
    mode: BindingBoot,
    binding: Option<dedupe::TuiRuntimeBinding>,
) -> Option<tokio::task::JoinHandle<()>> {
    let delay = match mode {
        BindingBoot::Rehydrate => Duration::from_millis(200),
        BindingBoot::RehydrateAfter(delay) => delay,
        _ => return None,
    };
    Some(tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        assert!(
            dedupe::runtime_binding_for_tmux_session(CANARY_TMUX).is_none(),
            "the writer must not synthesize a runtime binding"
        );
        assert!(
            dedupe::register_rehydrated_tmux_runtime_binding(
                "codex",
                CANARY_TMUX,
                CANARY_CHANNEL,
                binding.unwrap(),
            ),
            "real rehydration publication must succeed"
        );
        assert!(dedupe::codex_verified_channel_delivery_allowed(
            CANARY_CHANNEL
        ));
        eprintln!(
            "B1B_FRESH_PROCESS binding_rehydrated=1 delay_ms={}",
            delay.as_millis()
        );
    }))
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_two_second_rehydration_posts_once_without_alarm_pg() {
    if test_override::isolated_binding_case(concat!(
        module_path!(),
        "::ordinary_two_second_rehydration_posts_once_without_alarm_pg"
    )) {
        restart_with_binding(
            Pending::Approval,
            BindingBoot::RehydrateAfter(Duration::from_secs(2)),
        )
        .await;
    }
}

pub(super) fn age_saved_retry(root: &std::path::Path, age: Duration) {
    use crate::services::tui_o::store::{LEDGER_FILE, STORE_DIR_NAME};
    let path = root
        .join(STORE_DIR_NAME)
        .join(CANARY_CHANNEL.to_string())
        .join(LEDGER_FILE);
    let ledger = fs::read_to_string(&path).unwrap();
    let mut lines: Vec<serde_json::Value> = ledger
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let saved = lines.last_mut().unwrap();
    let at: chrono::DateTime<chrono::Utc> = serde_json::from_value(saved["at"].clone()).unwrap();
    saved["at"] = json!(at - age);
    let aged: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(&path, aged).unwrap();
}

pub(super) async fn wait_retry_post(
    store: &OStore,
    era: &OEra,
    output: &Discord,
    serial: u64,
    prior: &[String],
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(17);
    loop {
        let channel = store.open_channel(era, CANARY_CHANNEL).unwrap().unwrap();
        if channel
            .ledger()
            .piece(serial)
            .is_some_and(|piece| matches!(piece.outcome, Some(PieceOutcome::Posted(_))))
        {
            assert_eq!(channel.ledger().next_serial(), serial + 1);
            assert!(local_retry::pending(channel.ledger()).is_none());
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the saved NotFound retry must POST once after its original 30s due time"
        );
        drop(channel);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut expected = prior.to_vec();
    expected.push(PAYLOAD.to_owned());
    assert_eq!(
        output.texts(),
        expected,
        "the restored retry POSTs exactly once"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_fresh_process_approval_rehydrates_and_posts_once_pg() {
    if test_override::isolated_binding_case(concat!(
        module_path!(),
        "::ordinary_fresh_process_approval_rehydrates_and_posts_once_pg"
    )) {
        restart_with_binding(Pending::Approval, BindingBoot::Rehydrate).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_fresh_process_prepared_rehydrates_and_settles_once_pg() {
    if test_override::isolated_binding_case(concat!(
        module_path!(),
        "::ordinary_fresh_process_prepared_rehydrates_and_settles_once_pg"
    )) {
        restart_with_binding(Pending::Prepared, BindingBoot::Rehydrate).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_fresh_process_not_found_rehydrates_and_retries_once_pg() {
    if test_override::isolated_binding_case(concat!(
        module_path!(),
        "::ordinary_fresh_process_not_found_rehydrates_and_retries_once_pg"
    )) {
        restart_with_binding(Pending::LocalRetry, BindingBoot::Rehydrate).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_fresh_process_idle_history_rehydrates_without_durable_work_pg() {
    if test_override::isolated_binding_case(concat!(
        module_path!(),
        "::ordinary_fresh_process_idle_history_rehydrates_without_durable_work_pg"
    )) {
        restart_with_binding(Pending::Idle, BindingBoot::Rehydrate).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ordinary_fresh_process_missing_binding_stays_unpublished_pg() {
    if test_override::isolated_binding_case(concat!(
        module_path!(),
        "::ordinary_fresh_process_missing_binding_stays_unpublished_pg"
    )) {
        restart_with_binding(Pending::Approval, BindingBoot::Missing).await;
    }
}
