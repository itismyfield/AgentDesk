use super::*;

#[test]
fn pending_restore_never_overwrites_another_registered_nonce_pg() {
    refused_restore("other", |fx, _| {
        let other = "99887766554433221100aabbccddeeff";
        crate::services::tui_prompt_dedupe::install_herdr_execution(fx.logical(), other);
        Some(other.to_owned())
    });
}

#[test]
fn pending_restore_rechecks_the_durable_row_before_the_first_key_pg() {
    for state in [HostedState::Bound, HostedState::Retired] {
        let tag = if state == HostedState::Retired {
            "retired"
        } else {
            "row"
        };
        refused_restore(tag, |fx, row| {
            let HostedRecord::Known(mut moved) = row.clone() else {
                panic!("no Pending row");
            };
            moved.state = state;
            fx.rt
                .block_on(
                    sqlx::query("UPDATE sessions SET hosted_execution = $1 WHERE channel_id = $2")
                        .bind(serde_json::to_value(moved).unwrap())
                        .bind(CHANNEL.to_string())
                        .execute(&fx.pool),
                )
                .unwrap();
            None
        });
    }
}

fn refused_restore(tag: &str, replace: impl FnOnce(&Fixture, &HostedRecord) -> Option<String>) {
    let switched = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    let fx = Fixture::admitted(&format!("pending-restore-{tag}"));
    let launcher = Arc::new(Launcher::default());
    let (first, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(&launcher), || {
        if fx.start_provider(&launcher, false).is_some() {
            fx.cancel_now();
        }
    });
    assert!(first.unwrap_err().contains("cancel"));
    let nonce = launcher.nonces.lock().unwrap()[0].clone();
    crate::services::tui_prompt_dedupe::release_herdr_execution(fx.logical(), &nonce);
    assert_eq!(
        followup::restart_and_reconnect(&fx, &ProviderKind::Codex).pending,
        1
    );
    let pending = fx.record();
    let listed = replace(&fx, &pending);
    fx.rig.answer("pane.read", screen(READY));
    let (result, _) = fx.turn(&pending, &fx.ports(&launcher), || {});
    let error = result.unwrap_err();
    let refused = match tag {
        "other" => "another execution is registered",
        "retired" => "the execution is not on a registered endpoint",
        _ => "Pending execution changed",
    };
    assert!(error.contains(refused), "{tag}: {error}");
    assert!(fx.rig.sends().is_empty(), "{tag}: no content or Enter");
    assert!(!hold_of(&nonce).exists(), "{tag}: no submission hold");
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    assert_eq!(pane_events(&fx), 0);
    assert_eq!(
        crate::services::tui_prompt_dedupe::herdr_listed_execution(fx.logical()),
        listed
    );
    if let Some(listed) = listed {
        crate::services::tui_prompt_dedupe::release_herdr_execution(fx.logical(), &listed);
    }
    drop(switched);
}
