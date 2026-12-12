//! Publication validates external observations before taking the owner and watch fences.
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use tokio::time::Instant;
use tracing::Instrument as _;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UnboundDbDigest(String, String, String);

type DigestDbKey = (String, u16, String);
type DigestSlot = Arc<tokio::sync::Mutex<Option<(Instant, UnboundDbDigest)>>>;

static UNBOUND_DB_DIGESTS: LazyLock<Mutex<HashMap<DigestDbKey, DigestSlot>>> =
    LazyLock::new(Default::default);

fn digest_db_key(pool: &sqlx::PgPool) -> DigestDbKey {
    let options = pool.connect_options();
    let db = options
        .get_database()
        .unwrap_or_else(|| options.get_username());
    (
        options.get_host().to_owned(),
        options.get_port(),
        db.to_owned(),
    )
}

pub(super) async fn query_unbound_db_digest(
    pool: &sqlx::PgPool,
) -> Result<UnboundDbDigest, sqlx::Error> {
    let row: (String, String, String) = sqlx::query_as(
        "SELECT \
           (SELECT md5(COALESCE(string_agg( \
               jsonb_build_array( \
                   id, session_key, provider, identity_kind, discord_token_hash, \
                   channel_id, thread_channel_id, status, claude_session_id, \
                   active_turn_nonce, active_dispatch_id, hosted_execution \
               )::text, E'\\n' ORDER BY id \
           ), '')) FROM sessions), \
           (SELECT md5(COALESCE(string_agg( \
               jsonb_build_array(session_id, session_key)::text, \
               E'\\n' ORDER BY session_id, session_key \
           ), '')) FROM session_key_aliases), \
           (SELECT md5(COALESCE(string_agg( \
               jsonb_build_array( \
                   id, owned_tmux_session, turn_id, result_json ->> 'channel_id', status, \
                   result_json ->> 'discord_thread_id', run_spec ->> 'discord_thread_id' \
               )::text, E'\\n' ORDER BY owned_tmux_session, id \
           ), '')) FROM routine_runs \
             WHERE owned_tmux_session IS NOT NULL OR status = 'running')",
    )
    .fetch_one(pool)
    .await?;
    Ok(UnboundDbDigest(row.0, row.1, row.2))
}

impl Stamp {
    pub(super) async fn validate_collected(&self, watch: &Mutex<Watch>) -> Option<()> {
        if self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.local_inputs_current())
        {
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        crate::services::discord::queue_dispatch::kickoff::owner_race_pause(
            self.channel,
            "activity_before_final_publication",
        )
        .await;
        self.publish_checked(watch, || ())
    }

    pub(in crate::services::discord::turn_presence) fn local_poll_unchanged(&self) -> bool {
        let Some((snapshot, namespace)) = self.snapshot.as_ref().zip(self.namespace.as_ref())
        else {
            return false;
        };
        if let HostedLookup::Found(found) = &snapshot.canonical
            && herdr_bound::admitted_owner(found).is_some()
        {
            return false;
        }
        let fresh = observe_inventory(self.channel.get());
        namespace.same_namespace(&fresh)
            && namespace.inventory == fresh.inventory
            && fresh.current()
            && snapshot.local_inputs_current()
    }

    /// Confirms remote PG state read by unbound snapshots stayed identical via one shared digest
    /// per `refresh` window across all idle channels on the same database.
    pub(in crate::services::discord::turn_presence) async fn remote_db_unchanged(
        &self,
        now: Instant,
        read_at: Instant,
        refresh: Duration,
    ) -> Option<Instant> {
        let expected = self.snapshot.as_ref()?.db_digest.as_ref()?;
        let shared = self.shared.upgrade()?;
        let pool = shared.pg_pool.as_ref()?;
        let slot = {
            let mut cache = lock(&UNBOUND_DB_DIGESTS);
            if cache.len() > 64 {
                cache.clear();
            }
            Arc::clone(cache.entry(digest_db_key(pool)).or_default())
        };
        let mut guard = slot.lock().await;
        if let Some((fetched_at, digest)) = guard.as_ref()
            && *fetched_at > read_at
            && now >= *fetched_at
            && now.saturating_duration_since(*fetched_at) < refresh
        {
            return (*digest == *expected).then_some(*fetched_at);
        }
        let fresh = query_unbound_db_digest(pool)
            .instrument(crate::logging::pg_census::path("turn_presence.unbound"))
            .await
            .ok()?;
        *guard = Some((now, fresh.clone()));
        (fresh == *expected).then_some(now)
    }

    pub async fn publish<R>(&self, watch: &Mutex<Watch>, publish: impl FnOnce() -> R) -> Option<R> {
        self.publish_checked(watch, || ())?;
        if let Some(snapshot) = &self.snapshot {
            if !Box::pin(snapshot.revalidate(self.namespace.as_ref()?)).await {
                return None;
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        crate::services::discord::queue_dispatch::kickoff::owner_race_pause(
            self.channel,
            "activity_before_final_publication",
        )
        .await;
        self.publish_checked(watch, publish)
    }

    fn publish_checked<R>(&self, watch: &Mutex<Watch>, publish: impl FnOnce() -> R) -> Option<R> {
        if self.superseded {
            return None;
        }
        if crate::config::runtime_root() != self.runtime_root {
            return None;
        }
        let config = crate::config_live_reload::current();
        if !match (&self.config, &config) {
            (Some(old), Some(now)) => Arc::ptr_eq(old, now),
            (None, None) => true,
            _ => false,
        } || !self.namespace.as_ref().is_none_or(Observation::current)
            || !self
                .snapshot
                .as_ref()
                .and_then(|s| s.ownership.as_ref())
                .is_none_or(ownership::OwnerInputs::files_current)
        {
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        publication_hook_test_support::before_publication(self.channel.get());
        let shared = self.shared.upgrade()?;
        let apply = || -> Result<Option<R>, &'static str> {
            let guard = watch.try_lock().map_err(|_| "watch_busy")?;
            let core = shared.core.try_lock().map_err(|_| "core_busy")?;
            if shared
                .tmux_watchers
                .channel_binding(&self.channel)
                .is_some()
                || core
                    .sessions
                    .get(&self.channel)
                    .and_then(|s| s.channel_name.as_ref())
                    != self.basis.as_ref()
                || guard.key.is_some()
                || (guard.generation, guard.revision) != (self.generation, self.revision)
                || self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| *s.files.seq_watch.borrow() != s.files.seq)
            {
                return Ok(None);
            }
            Ok(Some(publish()))
        };
        let result = match self.snapshot.as_ref().and_then(|s| s.ownership.as_ref()) {
            Some(inputs) => inputs.with_current(apply).and_then(std::convert::identity),
            None => apply(),
        };
        result.map_err(ownership::rejected).ok().flatten()
    }
}
