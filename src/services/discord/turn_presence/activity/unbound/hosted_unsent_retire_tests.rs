use super::*;
use crate::services::hosted_launch::{HostedLaunchError, retire_unsent_for_test as retire_unsent};

#[tokio::test(flavor = "current_thread")]
async fn presence_waiting_routine_proceeds_after_unsent_retire_pg() {
    let id = 71_340_190;
    let rig = Rig::new_on(
        crate::services::discord::make_shared_data_for_tests_with_storage,
        id,
        true,
        false,
    )
    .await;
    rig.shared.core.lock().await.sessions.remove(&rig.channel);
    let name = ProviderKind::Claude.build_tmux_session_name(&format!("s1e-{id}"));
    let mut owner = None;
    seed_row_with(&rig, &name, Case::Pending, "unsent", |execution| {
        execution.location = None;
        execution.expected = None;
        owner = Some(execution.owner.clone());
    })
    .await;
    crate::services::tui_prompt_dedupe::install_hosted_execution(&name, "unsent");
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let unsent = HostedLaunchError::NotSent("connect refused".into());
    let returned = retire_unsent(pool, &owner.unwrap(), "unsent", unsent.clone()).await;
    assert_eq!(returned, unsent);
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(id);
    assert_eq!(settle_and_take(&rig, "unsent").await, ("no_session", true));
}
