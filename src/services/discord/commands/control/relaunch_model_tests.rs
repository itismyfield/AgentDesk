//! A model change saved on a local Claude TUI, kept across a restart and applied at the next turn
//! by restarting the TUI on its own session.

use super::*;

pub(super) const TOKEN: &str = "test-token";

impl Fixture {
    /// Names `node`, else this node, as the owner on the channel's sessions row, as a save checks;
    /// returns the owner it named before.
    pub(super) async fn own(&self, node: Option<String>) -> String {
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
        let pool = self.shared.pg_pool.as_ref().unwrap();
        let channel = self.channel.get().to_string();
        let before = sqlx::query_scalar("SELECT instance_id FROM sessions WHERE channel_id = $1")
            .bind(&channel)
            .fetch_one(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE sessions SET instance_id = $2 WHERE channel_id = $1")
            .bind(&channel)
            .bind(node.unwrap_or_else(local))
            .execute(pool)
            .await
            .unwrap();
        before
    }

    /// Saves `model` for the channel through the real save, its pending fast change dropped so the
    /// model change stands alone.
    pub(super) async fn save_model(&self, model: Option<&str>) {
        let keys = &self.shared.overrides.fast_mode_session_reset_pending;
        keys.clear();
        let save = super::super::super::config::update_channel_model_override;
        let model = model.map(str::to_string);
        let channel = self.channel;
        let owner = self.own(None).await;
        let saved = save(&self.shared, TOKEN, channel, &ProviderKind::Claude, model).await;
        self.own(Some(owner)).await;
        assert!(saved.unwrap(), "the change is saved");
        let _ = self.shared.http.cached_bot_token.set(TOKEN.to_string());
    }

}

pub(super) fn relaunched_as(reset: &Option<ManagedReset>, name: &str) -> bool {
    matches!(reset, Some(ManagedReset::Applied(Some(applied))) if applied == name)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_reset_relaunch_defaults_for_missing_invalid_or_unset_settings_pg() {
    let test = "services::discord::commands::control::relaunch_tests::model_tests::a_model_reset_relaunch_defaults_for_missing_invalid_or_unset_settings_pg";
    if !api_child(test) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let idle = crate::services::discord::router::set_hosted_tui_promote_busy_for_tests(false);
    for (n, settings) in [(101, None), (102, Some("{broken")), (103, Some("{}"))] {
        let fx = Fixture::new(n, RuntimeHandoffKind::ClaudeTui).await;
        if let Some(settings) = settings {
            std::fs::write(fx._account.2.join("settings.json"), settings).unwrap();
        }
        fx.save_model(Some("sonnet")).await;
        fx.save_model(None).await;
        let reset = fx.consume().await;
        assert!(relaunched_as(&reset, &fx.name), "{reset:?}");
        super::super::relaunch::forget(fx.channel);
        let (args, settings) = fx.launch(fx.channel, &fx.name, SESSION, None);
        assert!(args.windows(2).any(|pair| pair == ["--resume", SESSION]));
        assert!(args.windows(2).any(|pair| pair == ["--model", "default"]));
        assert!(
            settings.get("model").is_none(),
            "the hook payload stays separate"
        );
        fx.tmux.mark_missing();
        let (args, _) = fx.launch(fx.channel, &fx.name, SESSION, None);
        assert!(!args.iter().any(|arg| arg == "--model"));
        tc::cleanup_session_temp_files(&fx.name);
    }
    drop(idle);
    drop(root);
}

