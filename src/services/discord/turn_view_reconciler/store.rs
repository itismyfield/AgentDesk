use super::*;

impl TurnViewReconciler {
    pub(super) fn target_lock(&self, target: TurnViewTarget) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .target_locks
            .lock()
            .expect("turn view target lock registry");
        locks
            .entry(target)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub(super) fn existing_target_lock(
        &self,
        target: TurnViewTarget,
    ) -> Option<Arc<tokio::sync::Mutex<()>>> {
        self.target_locks
            .lock()
            .expect("turn view target lock registry")
            .get(&target)
            .cloned()
    }

    pub(super) fn discard_target_locked(
        &self,
        target: TurnViewTarget,
        source: &'static str,
        target_lock: &Arc<tokio::sync::Mutex<()>>,
    ) {
        self.finish_target_locked(target, source, target_lock, true);
    }

    pub(super) fn finalize_target_locked(
        &self,
        target: TurnViewTarget,
        current: &AppliedTarget,
        source: &'static str,
        target_lock: &Arc<tokio::sync::Mutex<()>>,
    ) {
        self.recently_finalized
            .lock()
            .expect("turn view recently finalized guard")
            .remember(target, current.owner.generation, current.applied);
        self.finish_target_locked(target, source, target_lock, false);
    }

    pub(super) fn recently_finalized_state(
        &self,
        target: TurnViewTarget,
        generation: u64,
    ) -> Option<TurnViewState> {
        self.recently_finalized
            .lock()
            .expect("turn view recently finalized guard")
            .state(target, generation)
    }

    pub(super) fn finish_target_locked(
        &self,
        target: TurnViewTarget,
        source: &'static str,
        target_lock: &Arc<tokio::sync::Mutex<()>>,
        force_remove_target: bool,
    ) {
        self.delete_persisted_target(target, source);
        let mut locks = self
            .target_locks
            .lock()
            .expect("turn view target lock registry");
        let prune_lock = locks.get(&target).is_some_and(|registered| {
            Arc::ptr_eq(registered, target_lock) && Arc::strong_count(registered) == 2
        });
        if force_remove_target || prune_lock {
            self.targets.remove(&target);
        }
        if prune_lock {
            locks.remove(&target);
        }
    }

    pub(super) fn prune_target_lock_if_idle(&self, target: TurnViewTarget) {
        let mut locks = self
            .target_locks
            .lock()
            .expect("turn view target lock registry");
        let remove = locks
            .get(&target)
            .is_some_and(|registered| Arc::strong_count(registered) == 1);
        if remove {
            locks.remove(&target);
        }
    }

    fn identity_lookup<'a>(
        &'a self,
        shared: &'a SharedData,
    ) -> impl Fn(Option<&str>) -> Option<Arc<serenity::Http>> + 'a {
        let lookup = move |hash: Option<&str>| match hash {
            Some(hash) => settings::resolve_discord_token_by_hash(hash).map(|token| {
                Arc::new(adk_runtime::services::discord_http::build_serenity_http(
                    &token,
                ))
            }),
            None => shared.serenity_http_or_token_fallback(),
        };
        #[cfg(any(test, feature = "test-support"))]
        let lookup = move |hash: Option<&str>| {
            if hash.is_some() {
                return None;
            }
            if let Some(route) = self.test_reaction_route.get() {
                return Some(route.http().clone());
            }
            if self.test_http_reactions.load(Ordering::Relaxed) {
                if !shared.http.cached_serenity_ctx.initialized()
                    && shared.http.cached_bot_token.initialized()
                {
                    return None;
                }
                return lookup(None);
            }
            Some(
                self.test_recording_http
                    .get_or_init(|| {
                        Arc::new(
                            serenity::HttpBuilder::new("test-recording")
                                .proxy("http://127.0.0.1:0")
                                .ratelimiter_disabled(true)
                                .build(),
                        )
                    })
                    .clone(),
            )
        };
        lookup
    }

    pub(super) fn resolve_identity(
        &self,
        shared: &SharedData,
        target_kind: TurnViewTargetKind,
        identity: TurnViewIdentity,
        source: &'static str,
    ) -> Option<ResolvedIdentity> {
        ResolvedIdentity::live(&shared.token_hash, target_kind, identity, source, || {
            self.identity_lookup(shared)(None)
        })
    }

    pub(super) fn resolve_persisted_identity(
        &self,
        record: &PersistedTargetState,
        shared: &SharedData,
        source: &'static str,
    ) -> Option<ResolvedIdentity> {
        ResolvedIdentity::persisted(
            record,
            &shared.token_hash,
            source,
            self.identity_lookup(shared),
        )
    }

    pub(super) fn persisted_target_path(target: TurnViewTarget) -> Option<PathBuf> {
        runtime_store::discord_turn_view_reconciler_root().map(|root| {
            root.join(target.kind.as_str()).join(format!(
                "{}-{}.json",
                target.channel_id.get(),
                target.message_id.get()
            ))
        })
    }

    pub(super) fn load_persisted_target(
        &self,
        target: TurnViewTarget,
        shared: &SharedData,
        source: &'static str,
    ) -> Option<AppliedTarget> {
        let path = Self::persisted_target_path(target)?;
        let text = fs::read_to_string(&path).ok()?;
        let record = match serde_json::from_str::<PersistedTargetState>(&text) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    source,
                    "turn view persisted reaction state was malformed; deleting"
                );
                let _ = fs::remove_file(&path);
                return None;
            }
        };
        if !matches!(
            record.version,
            PERSISTED_STATE_VERSION
                | LEGACY_QUEUED_HOURGLASS_STATE_VERSION
                | QUEUED_MARKER_ONLY_STATE_VERSION
                | LIVE_QUEUED_MARKER_STATE_VERSION
        ) || record.provider != shared.provider.as_str()
            || TurnViewTargetKind::from_str(&record.kind) != Some(target.kind)
            || record.channel_id != target.channel_id.get()
            || record.message_id != target.message_id.get()
        {
            tracing::warn!(
                path = %path.display(),
                version = record.version,
                provider = %record.provider,
                kind = %record.kind,
                channel_id = record.channel_id,
                message = record.message_id,
                source,
                "turn view persisted reaction state did not match target; deleting"
            );
            let _ = fs::remove_file(&path);
            return None;
        }
        let Some(recorded_applied) = TurnViewState::from_str(&record.applied) else {
            tracing::warn!(
                path = %path.display(),
                applied = %record.applied,
                source,
                "turn view persisted reaction state had unknown applied value; deleting"
            );
            let _ = fs::remove_file(&path);
            return None;
        };
        if recorded_applied == TurnViewState::None {
            let _ = fs::remove_file(&path);
            return None;
        }
        let identity = self.resolve_persisted_identity(&record, shared, source)?;
        // Old display versions retain their original letters after the pending marker changes.
        let mut legacy_queue_reactions = Vec::new();
        if record.version <= QUEUED_MARKER_ONLY_STATE_VERSION && recorded_applied.is_queue_marker()
        {
            legacy_queue_reactions.push(match recorded_applied {
                TurnViewState::Queued => '📬',
                TurnViewState::QueuedMerged => '➕',
                _ => '🔄',
            });
            if record.version == LEGACY_QUEUED_HOURGLASS_STATE_VERSION {
                legacy_queue_reactions.push('⏳');
            }
        }
        let applied = if legacy_queue_reactions.is_empty() {
            recorded_applied
        } else {
            TurnViewState::None
        };
        let mut target = Self::applied_target(
            TurnViewOwner::new(record.owner_generation, record.owner_turn_id),
            applied,
            identity,
            record.start_attempt_id.map(TurnStartAttempt),
        );
        target.early_accept =
            target.start_attempt.is_some() && record.start_attempt_id == record.accept_attempt_id;
        target.classifier_abort_attempt = record.classifier_abort_attempt_id.map(TurnStartAttempt);
        target.legacy_queue_reactions = legacy_queue_reactions;
        Some(target)
    }

    pub(super) fn persist_target(
        &self,
        target: TurnViewTarget,
        applied: &AppliedTarget,
        shared: &SharedData,
        source: &'static str,
    ) {
        if applied.applied == TurnViewState::None && applied.legacy_queue_reactions.is_empty() {
            self.delete_persisted_target(target, source);
            return;
        }
        let Some(path) = Self::persisted_target_path(target) else {
            return;
        };
        let applied_state = applied
            .legacy_queue_reactions
            .iter()
            .find_map(|emoji| match emoji {
                '📬' => Some(TurnViewState::Queued),
                '➕' => Some(TurnViewState::QueuedMerged),
                '🔄' => Some(TurnViewState::QueuedReconcile),
                _ => None,
            })
            .unwrap_or(applied.applied);
        let record = PersistedTargetState {
            version: if applied.legacy_queue_reactions.contains(&'⏳') {
                LEGACY_QUEUED_HOURGLASS_STATE_VERSION
            } else if !applied.legacy_queue_reactions.is_empty() {
                QUEUED_MARKER_ONLY_STATE_VERSION
            } else if applied.applied.is_queue_marker() {
                LIVE_QUEUED_MARKER_STATE_VERSION
            } else {
                PERSISTED_STATE_VERSION
            },
            provider: shared.provider.as_str().to_string(),
            kind: target.kind.as_str().to_string(),
            channel_id: target.channel_id.get(),
            message_id: target.message_id.get(),
            owner_generation: applied.owner.generation,
            owner_turn_id: applied.owner.turn_id.clone(),
            applied: applied_state.as_str().to_string(),
            identity_label: applied.identity.label.clone(),
            token_hash: applied.identity.token_hash.clone(),
            start_attempt_id: applied.start_attempt.map(TurnStartAttempt::get),
            accept_attempt_id: applied
                .start_attempt
                .filter(|_| applied.early_accept)
                .map(TurnStartAttempt::get),
            classifier_abort_attempt_id: applied
                .classifier_abort_attempt
                .map(TurnStartAttempt::get),
        };
        let Ok(json) = serde_json::to_string_pretty(&record) else {
            return;
        };
        if let Err(error) = runtime_store::atomic_write(&path, &json) {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                source,
                "turn view persisted reaction state write failed"
            );
        }
    }

    pub(super) fn delete_persisted_target(&self, target: TurnViewTarget, source: &'static str) {
        let Some(path) = Self::persisted_target_path(target) else {
            return;
        };
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                source,
                "turn view persisted reaction state delete failed"
            );
        }
    }
}

impl ResolvedIdentity {
    pub(super) fn live(
        token_hash: &str,
        target_kind: TurnViewTargetKind,
        identity: TurnViewIdentity,
        source: &'static str,
        current: impl FnOnce() -> Option<Arc<serenity::Http>>,
    ) -> Option<Self> {
        let (kind, http) = match identity {
            TurnViewIdentity::IntakeHttp(http) => {
                (TurnViewTargetKind::IntakeUserMessage, Some(http))
            }
            TurnViewIdentity::IntakeShared => (TurnViewTargetKind::IntakeUserMessage, current()),
            TurnViewIdentity::ProviderBot => (TurnViewTargetKind::TuiDirectBotAnchor, current()),
            #[cfg(any(test, feature = "test-support"))]
            TurnViewIdentity::Test(label) => {
                return Some(Self {
                    label: label.into(),
                    token_hash: None,
                    http: current()?,
                });
            }
        };
        let Some(http) = http else {
            tracing::warn!(
                target_kind = ?target_kind,
                source,
                "turn view reaction skipped; {} serenity http unavailable",
                kind.identity_label()
            );
            return None;
        };
        Some(Self {
            label: kind.identity_label().into(),
            token_hash: Some(token_hash.into()),
            http,
        })
    }

    pub(super) fn persisted(
        record: &PersistedTargetState,
        current_hash: &str,
        source: &'static str,
        mut lookup: impl FnMut(Option<&str>) -> Option<Arc<serenity::Http>>,
    ) -> Option<Self> {
        let http = match record.token_hash.as_deref() {
            Some(token_hash) if token_hash != current_hash => lookup(Some(token_hash)).or_else(|| {
                tracing::warn!(
                    token_hash,
                    source,
                    "turn view persisted reaction identity token hash could not be resolved; falling back to current runtime identity"
                );
                lookup(None)
            })?,
            _ => lookup(None)?,
        };
        Some(Self {
            label: record.identity_label.clone(),
            token_hash: record.token_hash.clone(),
            http,
        })
    }
}
