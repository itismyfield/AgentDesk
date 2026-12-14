use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct CompletionMarker {
    #[serde(flatten)]
    pub(super) state: PersistedTargetState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) nonce: Option<String>,
}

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
        self.remember_finalized(target, current);
        self.finish_target_locked(target, source, target_lock, false);
    }

    pub(super) fn remember_finalized(&self, target: TurnViewTarget, current: &AppliedTarget) {
        self.recently_finalized
            .lock()
            .expect("turn view recently finalized guard")
            .remember(target, current.owner.generation, current.applied);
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
        self.release_target_locked(target, target_lock, force_remove_target);
    }

    pub(super) fn release_target_locked(
        &self,
        target: TurnViewTarget,
        target_lock: &Arc<tokio::sync::Mutex<()>>,
        force_remove_target: bool,
    ) {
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

    pub(super) fn resolve_identity(
        &self,
        shared: &SharedData,
        target_kind: TurnViewTargetKind,
        identity: TurnViewIdentity,
        source: &'static str,
    ) -> Option<ResolvedIdentity> {
        #[cfg(any(test, feature = "test-support"))]
        let _ = (shared, target_kind, source);
        match identity {
            TurnViewIdentity::IntakeHttp(http) => {
                #[cfg(any(test, feature = "test-support"))]
                let _ = &http;
                Some(ResolvedIdentity {
                    label: TurnViewTargetKind::IntakeUserMessage
                        .identity_label()
                        .to_string(),
                    token_hash: Some(shared.token_hash.clone()),
                    #[cfg(not(any(test, feature = "test-support")))]
                    http,
                })
            }
            TurnViewIdentity::IntakeShared => {
                #[cfg(not(any(test, feature = "test-support")))]
                {
                    let Some(http) = shared.serenity_http_or_token_fallback() else {
                        tracing::warn!(
                            target_kind = ?target_kind,
                            source,
                            "turn view reaction skipped; intake serenity http unavailable"
                        );
                        return None;
                    };
                    Some(ResolvedIdentity {
                        label: TurnViewTargetKind::IntakeUserMessage
                            .identity_label()
                            .to_string(),
                        token_hash: Some(shared.token_hash.clone()),
                        http,
                    })
                }
                #[cfg(any(test, feature = "test-support"))]
                {
                    let _ = shared;
                    Some(ResolvedIdentity {
                        label: TurnViewTargetKind::IntakeUserMessage
                            .identity_label()
                            .to_string(),
                        token_hash: Some(shared.token_hash.clone()),
                    })
                }
            }
            TurnViewIdentity::ProviderBot => {
                #[cfg(not(any(test, feature = "test-support")))]
                {
                    let Some(http) = shared.serenity_http_or_token_fallback() else {
                        tracing::warn!(
                            target_kind = ?target_kind,
                            source,
                            "turn view reaction skipped; provider serenity http unavailable"
                        );
                        return None;
                    };
                    Some(ResolvedIdentity {
                        label: TurnViewTargetKind::TuiDirectBotAnchor
                            .identity_label()
                            .to_string(),
                        token_hash: Some(shared.token_hash.clone()),
                        http,
                    })
                }
                #[cfg(any(test, feature = "test-support"))]
                {
                    let _ = shared;
                    Some(ResolvedIdentity {
                        label: TurnViewTargetKind::TuiDirectBotAnchor
                            .identity_label()
                            .to_string(),
                        token_hash: Some(shared.token_hash.clone()),
                    })
                }
            }
            #[cfg(any(test, feature = "test-support"))]
            TurnViewIdentity::Test(label) => {
                let _ = (shared, target_kind, source);
                Some(ResolvedIdentity {
                    label: label.to_string(),
                    token_hash: None,
                })
            }
        }
    }

    pub(super) fn resolve_persisted_identity(
        &self,
        record: &PersistedTargetState,
        shared: &SharedData,
        source: &'static str,
    ) -> Option<ResolvedIdentity> {
        #[cfg(not(any(test, feature = "test-support")))]
        {
            let http = match record.token_hash.as_deref() {
                Some(token_hash) if token_hash != shared.token_hash => {
                    match settings::resolve_discord_token_by_hash(token_hash) {
                        Some(token) => Arc::new(serenity::http::Http::new(&token)),
                        None => {
                            tracing::warn!(
                                token_hash,
                                source,
                                "turn view persisted reaction identity token hash could not be resolved; falling back to current runtime identity"
                            );
                            shared.serenity_http_or_token_fallback()?
                        }
                    }
                }
                _ => shared.serenity_http_or_token_fallback()?,
            };
            Some(ResolvedIdentity {
                label: record.identity_label.clone(),
                token_hash: record.token_hash.clone(),
                http,
            })
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            let _ = (shared, source);
            Some(ResolvedIdentity {
                label: record.identity_label.clone(),
                token_hash: record.token_hash.clone(),
            })
        }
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

    pub(super) fn read_completion_target(
        target: TurnViewTarget,
    ) -> Result<Option<CompletionMarker>, String> {
        let path = Self::persisted_target_path(target).ok_or("completion view path unavailable")?;
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let marker: CompletionMarker =
            serde_json::from_str(&text).map_err(|error| error.to_string())?;
        let record = &marker.state;
        if TurnViewTargetKind::from_str(&record.kind) != Some(target.kind)
            || record.channel_id != target.channel_id.get()
            || record.message_id != target.message_id.get()
            || !matches!(
                record.version,
                PERSISTED_STATE_VERSION
                    | LEGACY_QUEUED_HOURGLASS_STATE_VERSION
                    | QUEUED_MARKER_ONLY_STATE_VERSION
                    | LIVE_QUEUED_MARKER_STATE_VERSION
            )
            || TurnViewState::from_str(&record.applied).is_none()
        {
            return Err("completion view record identity or format differs".into());
        }
        Ok(Some(marker))
    }

    pub(super) fn bind_completion_nonce(
        shared: &SharedData,
        target: TurnViewTarget,
        owner: &TurnViewOwner,
        attempt: TurnStartAttempt,
        nonce: &str,
    ) -> Result<(), String> {
        let path = Self::persisted_target_path(target).ok_or("completion view path unavailable")?;
        let lock = runtime_store::record_lock::lock_record_path(&path)?;
        let mut marker =
            Self::read_completion_target(target)?.ok_or("completion start was not persisted")?;
        let record = &marker.state;
        if record.provider != shared.provider.as_str()
            || record.owner_generation != owner.generation
            || record.owner_turn_id != owner.turn_id
            || record.start_attempt_id != Some(attempt.get())
            || record.token_hash.as_deref() != Some(shared.token_hash.as_str())
            || TurnViewState::from_str(&record.applied) != Some(TurnViewState::Pending)
            || marker
                .nonce
                .as_deref()
                .is_some_and(|existing| existing != nonce)
        {
            return Err("start-attempt or original reaction authority changed".into());
        }
        marker.nonce = Some(nonce.to_owned());
        let json = serde_json::to_string(&marker).map_err(|error| error.to_string())?;
        runtime_store::atomic_write(&path, &json)?;
        runtime_store::fsync_parent_and_ancestors(&path).map_err(|error| error.to_string())?;
        drop(lock);
        Ok(())
    }

    pub(super) fn completion_http(
        shared: &SharedData,
        token_hash: &str,
    ) -> Option<Arc<serenity::Http>> {
        if token_hash == shared.token_hash {
            return shared.serenity_http_or_token_fallback();
        }
        #[cfg(not(any(test, feature = "test-support")))]
        return settings::resolve_discord_token_by_hash(token_hash)
            .map(|token| Arc::new(serenity::Http::new(&token)));
        #[cfg(any(test, feature = "test-support"))]
        None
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
        };
        let Ok(json) = serde_json::to_string_pretty(&record) else {
            return;
        };
        let write = runtime_store::record_lock::lock_record_path(&path).and_then(|guard| {
            let result = runtime_store::atomic_write(&path, &json);
            drop(guard);
            result
        });
        if let Err(error) = write {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                source,
                "turn view persisted reaction state write failed"
            );
        }
    }

    pub(super) fn delete_matching_completion_view(
        view: &CompletionView,
        provider: &str,
    ) -> Result<bool, String> {
        let target = view.target();
        let path = Self::persisted_target_path(target).ok_or("completion view path unavailable")?;
        let lock = runtime_store::record_lock::lock_record_path(&path)?;
        let result = match Self::read_completion_target(target)? {
            Some(record) if !view.matches_record(&record, provider) => Ok(false),
            Some(_) => fs::remove_file(&path)
                .map(|()| true)
                .map_err(|error| error.to_string()),
            None => Ok(true),
        };
        drop(lock);
        result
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
