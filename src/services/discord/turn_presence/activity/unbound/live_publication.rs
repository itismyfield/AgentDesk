//! Publication validates external observations before taking the owner and watch fences.
use crate::services::discord::pg_wakeup::{FALLBACK, Hub, Subscription};
use std::collections::HashMap;
use std::sync::LazyLock;

use tokio::time::Instant;
use tracing::Instrument as _;

use super::*;

pub(super) type UnboundDbDigest = (Vec<String>, Index);
type Index = HashMap<String, String>;

type DigestDbKey = (String, u16, String);
type DigestSlot = Arc<tokio::sync::Mutex<Option<Digest>>>;

struct Digest {
    listener: Weak<Hub>,
    wake_gen: u64,
    at: Instant,
    index: Index,
}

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

async fn query_index(pool: &sqlx::PgPool, keys: Option<&[String]>) -> Result<Index, sqlx::Error> {
    let sql = "WITH evidence(k, v) AS (
            SELECT unnest(ARRAY[s.channel_id, s.thread_channel_id, s.session_key, a.session_key]),
                   jsonb_build_array(s.id, s.session_key, s.provider, s.identity_kind,
                       s.discord_token_hash, s.channel_id, s.thread_channel_id, s.status,
                       s.closed_at, s.claude_session_id, s.raw_provider_session_id,
                       s.active_turn_nonce, s.active_dispatch_id,
                       s.hosted_execution IS NULL, s.hosted_execution, a.session_key)::text
            FROM sessions s LEFT JOIN session_key_aliases a ON a.session_id = s.id
            WHERE $1::text[] IS NULL OR s.channel_id = ANY($1) OR s.thread_channel_id = ANY($1)
               OR s.session_key = ANY($1) OR a.session_key = ANY($1)
            UNION ALL
            SELECT 'routine:' || owned_tmux_session,
                   jsonb_build_array(id, turn_id, result_json ->> 'channel_id')::text
            FROM routine_runs WHERE owned_tmux_session IS NOT NULL
            UNION ALL
            SELECT unnest(ARRAY[result_json ->> 'discord_thread_id', run_spec ->> 'discord_thread_id']),
                   'running' FROM routine_runs WHERE status = 'running'
         )
         SELECT k, md5(string_agg(v, E'\\n' ORDER BY v COLLATE \"C\"))
         FROM evidence WHERE k IS NOT NULL AND ($1 IS NULL OR k = ANY($1)) GROUP BY k";
    let rows: Vec<(String, String)> = sqlx::query_as(sql).bind(keys).fetch_all(pool).await?;
    Ok(rows.into_iter().collect())
}

impl Snapshot {
    pub(super) async fn db_digest(&self, shared: &SharedData) -> Option<UnboundDbDigest> {
        let mut keys = vec![self.channel.to_string()];
        if let HostedLookup::Found(row) = &self.canonical {
            keys.extend(row.session_key().map(str::to_owned));
        }
        for candidate in &self.files.candidates.as_ref().ok()?.names {
            keys.push(adk_session::build_namespaced_session_key(
                &shared.token_hash,
                &self.provider,
                &candidate.name,
            ));
        }
        keys.extend(
            self.ownership
                .as_ref()?
                .routine_keys()?
                .map(|key| format!("routine:{key}")),
        );
        keys.sort_unstable();
        keys.dedup();
        let index = query_index(shared.pg_pool.as_ref()?, Some(&keys))
            .await
            .ok()?;
        Some((keys, index))
    }
}

impl Stamp {
    pub(super) async fn validate_collected(&self, watch: &Mutex<Watch>) -> Option<()> {
        if self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.local_inputs_current(MemoryCheck::Collected))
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
        let fresh = observe_inventory(self.channel.get());
        namespace.same_namespace(&fresh)
            && namespace.inventory == fresh.inventory
            && fresh.current()
            && snapshot.local_inputs_current(MemoryCheck::IdlePoll)
    }

    pub(in crate::services::discord::turn_presence) async fn remote_db_unchanged(
        &self,
        now: Instant,
        wake: &Subscription,
    ) -> Option<(Instant, u64)> {
        let (keys, expected) = self.snapshot.as_ref()?.db_digest.as_ref()?;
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
        let listener = wake.listener();
        let wake_gen = wake.generation();
        if guard.as_ref().is_none_or(|digest| {
            !digest.listener.ptr_eq(&listener)
                || digest.wake_gen != wake_gen
                || now.saturating_duration_since(digest.at) >= FALLBACK
        }) {
            let fresh = query_index(pool, None)
                .instrument(crate::logging::pg_census::path(
                    "turn_presence.supervisor.digest",
                ))
                .await
                .ok()?;
            *guard = Some(Digest {
                listener,
                wake_gen,
                at: now,
                index: fresh,
            });
        }
        let digest = guard.as_ref()?;
        keys.iter()
            .all(|key| digest.index.get(key) == expected.get(key))
            .then_some((digest.at, digest.wake_gen))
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
            let session = core.sessions.get(&self.channel);
            if shared
                .tmux_watchers
                .channel_binding(&self.channel)
                .is_some()
                || session.and_then(|s| s.channel_name.as_ref()) != self.basis.as_ref()
                || self.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.child_session_free
                        && snapshot.core_basis != CoreExecutionBasis::from_session(session)
                })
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
