use super::*;

type Owner<'a> = (&'a str, &'a str, &'a str, &'a str);

pub fn seed_old_entry(
    (provider, session, id, author): Owner<'_>,
    transcript: &Path,
    offset: u64,
    frame: &str,
) -> Result<(), String> {
    let source = Source {
        target: json!({"owner": session}),
        provider: provider.into(),
        session_id: session.into(),
        transcript: transcript.into(),
        file: file_id(&stat::path(transcript).map_err(|e| e.to_string())?),
        offset,
        binding_watermark: None,
    };
    let key = Key::from(json!({"attempt": {"nonce": id}}));
    let entry = Frame::new(author, frame).bind(&key, &source);
    Registry::runtime()?.transaction(|state| {
        let passive = Passive {
            registration: None,
            entry: Some(entry),
            state: "retained".into(),
            retired_at: None,
        };
        state.passive.push(passive.into());
        Ok(())
    })
}

pub fn seed_old_receipt(id: &str, kind: &str, row: &str) -> Result<(), String> {
    Registry::runtime()?.transaction(|state| {
        let at = (state.passive.iter())
            .position(|p| p.entry.as_ref().is_some_and(|entry| entry.id == id))
            .ok_or("old entry missing")?;
        let mut slot = state.passive.item_mut(at);
        slot.state = "settled".into();
        let entry = slot.entry.as_mut().ok_or("old entry missing")?;
        entry.events.push(Event {
            key: format!("{kind}:{row}"),
            row: Some(row.into()),
            kind: kind.into(),
        });
        Ok(())
    })
}

pub fn in_attempt<T>(
    (provider, session, nonce, _): Owner<'_>,
    transcript: &Path,
    offset: u64,
    frame: &str,
    run: impl FnOnce() -> T,
) -> T {
    let target =
        json!({"host": "herdr", "owner": session, "root": "/tmp", "execution_nonce": "run"});
    let file = file_id(&stat::path(transcript).unwrap());
    let key = Key::from(json!({
        "identity": {"primary": 1, "sources": [{"message_id": 1}]},
        "attempt": {"nonce": nonce, "provider": provider, "target": target, "source": {
            "kind": "existing", "session_id": "native", "transcript": transcript,
            "file": file, "offset": offset,
        }},
    }));
    let source = Source {
        target,
        provider: provider.into(),
        session_id: "native".into(),
        transcript: transcript.into(),
        file,
        offset,
        binding_watermark: None,
    };
    let context = Context {
        ticket: Box::new(native::Ticket {
            key,
            channel_id: 1,
            source: Some(source),
            owning_episode: None,
            extra: Default::default(),
        }),
        frame_hash: hash(frame),
        class_hash: hash(frame.trim()),
        namespace: format!("{provider}/test"),
        #[cfg(unix)]
        registrations: None,
    };
    with_context(context, run)
}

impl Registry {
    #[track_caller]
    pub(super) fn transaction<T>(
        &self,
        apply: impl FnOnce(&mut Snapshot) -> Result<T, String>,
    ) -> Result<T, String> {
        self.transaction_checked(|_| Ok(()), apply)
    }
    #[track_caller]
    fn transaction_checked<T>(
        &self,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
        apply: impl FnOnce(&mut Snapshot) -> Result<T, String>,
    ) -> Result<T, String> {
        self.locked(check, apply)
    }
    pub fn prepare(&self, namespace: &str, input: &Value) -> Result<(), String> {
        let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
        let frame = input["payload"]["frame"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("unprepared frame")?;
        let author = input["original"]["author_id"]
            .as_u64()
            .ok_or("missing author")?
            .to_string();
        let source = if let Some(source) = input.get("resolved_source").filter(|s| !s.is_null()) {
            Some(serde_json::from_value::<Source>(source.clone()).map_err(|e| e.to_string())?)
        } else if key["attempt"]["source"]["kind"] == "existing" {
            let s = &key["attempt"]["source"];
            Some(serde_json::from_value::<Source>(json!({"target":key["attempt"]["target"],
                "provider":key["attempt"]["provider"],"session_id":s["session_id"],
                "transcript":s["transcript"],"file":s["file"],"offset":s["offset"],"binding_watermark":null})).map_err(|e| e.to_string())?)
        } else {
            None
        };
        let key = Key::from(key);
        if let Some(source) = &source {
            source.validate(&key)?;
        }
        if namespace.is_empty()
            || key.nonce().is_none_or(str::is_empty)
            || key.messages().is_empty()
        {
            return Err("missing full attempt identity".into());
        }
        let capacity = self.capacity;
        let bind = self.transaction(|state| {
            if let Some((registered, _)) = state.locate(namespace, &key) {
                if registered.frame.hash != hash(frame)
                    || registered
                        .source
                        .as_ref()
                        .zip(source.as_ref())
                        .is_some_and(|(a, b)| a != b)
                {
                    return Err("immutable history registration changed".into());
                }
                return Ok(registered.source.is_none() && source.is_some());
            }
            if state.live.len() + state.planned.len() >= capacity {
                return Err("active frame slots full".into());
            }
            let registration = Registration {
                namespace: namespace.into(),
                key: key.clone(),
                frame: Frame::new(&author, frame),
                source: source.clone(),
                native_settlement: None,
            };
            if let Some(source) = &registration.source {
                state.live.push(Bound {
                    entry: registration.frame.bind(&registration.key, source),
                    registration,
                });
            } else {
                state.planned.push(registration);
            }
            Ok(false)
        })?;
        if bind {
            self.bind(
                namespace,
                &key,
                source.as_ref().ok_or("missing resolved source")?,
            )?;
        }
        Ok(())
    }
    pub fn bind(
        &self,
        namespace: &str,
        key: impl Into<Key>,
        source: &Source,
    ) -> Result<(), String> {
        let key = &key.into();
        source.validate(key)?;
        self.transaction(|state| {
            if let Some((registered, _)) = state.locate(namespace, key)
                && let Some(old) = &registered.source
            {
                return (old == source)
                    .then_some(())
                    .ok_or_else(|| "source already bound".into());
            }
            if let Some(at) = state.planned.find(namespace, key) {
                let mut registration = state.planned.remove(at);
                registration.source = Some(source.clone());
                if let Some(native) = &mut registration.native_settlement {
                    native.ticket.source = Some(source.clone());
                }
                state.live.push(Bound {
                    entry: registration.frame.bind(key, source),
                    registration,
                });
                return Ok(());
            }
            let at = (state.passive.find(namespace, key)).ok_or("attempt registration missing")?;
            let mut slot = state.passive.item_mut(at);
            let passive: &mut Passive = &mut slot;
            let registration = passive.registration.as_mut().ok_or("legacy registration")?;
            registration.source = Some(source.clone());
            if let Some(native) = &mut registration.native_settlement {
                native.ticket.source = Some(source.clone());
            }
            passive.entry = Some(registration.frame.bind(key, source));
            Ok(())
        })
    }
    pub fn project(&self, snapshot: &Value) -> Result<(), String> {
        let namespace = snapshot["namespace"]
            .as_str()
            .ok_or("missing queue namespace")?;
        self.transaction(|state| {
            let disposition = |r: &Registration| -> Option<&'static str> {
                if r.namespace != namespace {
                    return None;
                }
                let same = |input: &Value| r.key.matches_input(input);
                if same(&snapshot["head_injection"]) {
                    return None;
                }
                if let Some(retained) = snapshot["retained_inputs"]
                    .as_array()
                    .and_then(|xs| xs.iter().find(|x| same(&x["input"])))
                {
                    let abandoned = retained["disposition"] == "known_not_sent"
                        && retained["input"]["phase"] == "reserved";
                    return Some(if abandoned {
                        collision::ABANDONED
                    } else {
                        "retained"
                    });
                }
                if snapshot["refused_inputs"]
                    .as_array()
                    .is_some_and(|xs| xs.iter().any(|x| same(&x["input"])))
                {
                    return Some(collision::ABANDONED);
                }
                if snapshot["terminal_identities"]
                    .as_array()
                    .is_some_and(|xs| {
                        let named =
                            |x: &&Value| x["identity"]["primary"].as_u64() == r.key.primary();
                        (xs.iter().filter(named)).any(|x| x["identity"] == r.key.identity())
                    })
                {
                    return Some("settled");
                }
                Some("retained")
            };
            let remove_bound = state
                .live
                .extract_if(|bound| disposition(&bound.registration).is_some());
            for bound in remove_bound {
                let status = disposition(&bound.registration).ok_or("frame projection changed")?;
                let mut passive = Passive {
                    registration: Some(bound.registration),
                    entry: Some(bound.entry),
                    state: status.into(),
                    retired_at: None,
                };
                passive.compact();
                state.passive.push(passive.into());
            }
            let remove_planned = state
                .planned
                .extract_if(|registration| disposition(registration).is_some());
            for registration in remove_planned {
                let status = disposition(&registration).ok_or("frame projection changed")?;
                let mut passive = Passive {
                    registration: Some(registration),
                    entry: None,
                    state: status.into(),
                    retired_at: None,
                };
                passive.compact();
                state.passive.push(passive.into());
            }
            let rank = |state: &str| {
                ["retained", collision::ABANDONED, "settled"]
                    .iter()
                    .position(|s| *s == state)
            };
            let advanced: Vec<_> = (state.passive.iter().enumerate())
                .filter_map(|(at, passive)| {
                    let next = disposition(passive.registration.as_ref()?)?;
                    (rank(next) > rank(&passive.state)).then_some((at, next))
                })
                .collect();
            for (at, next) in advanced {
                let mut passive = state.passive.item_mut(at);
                passive.state = next.into();
                passive.compact();
            }
            Ok(())
        })
    }
    pub fn source(&self, namespace: &str, key: impl Into<Key>) -> Result<Source, String> {
        let key = &key.into();
        self.inspect(|state| {
            state
                .locate(namespace, key)
                .and_then(|(r, _)| r.source.clone())
                .ok_or_else(|| "source not bound".into())
        })
    }
    pub(super) fn registered(&self, namespace: &str, key: &Key, path: &Path, frame: &str) -> bool {
        self.inspect(|state| {
            Ok(state.locate(namespace, key).is_some_and(|(r, e)| {
                r.frame.hash == hash(frame)
                    && e.is_some_and(|e| {
                        e.path == path && stat::path(path).is_ok_and(|m| file_id(&m) == e.file)
                    })
            }))
        })
        .unwrap_or(false)
    }
    pub fn receipt(
        &self,
        namespace: &str,
        key: impl Into<Key>,
        (path, offset, kind, row, frame): (&Path, u64, &str, Option<&str>, &str),
    ) -> Option<bool> {
        let key = &key.into();
        let file = file_id(&stat::path(path).ok()?);
        self.transaction(|state| {
            let Some((registration, Some(entry))) = state.locate(namespace, key) else {
                return Ok(None);
            };
            if state.abandoned(namespace, key) {
                return Ok(None);
            }
            if entry.path != path
                || entry.file != file
                || entry.offset > offset
                || registration.frame.hash != hash(frame)
            {
                return Ok(None);
            }
            let event_key =
                row.map_or_else(|| format!("{kind}:{offset}"), |row| format!("{kind}:{row}"));
            let same = |e: &Entry| e.path == path && e.file == file;
            if let Some((owner, _)) = state
                .entries()
                .find(|(_, e)| same(e) && e.events.iter().any(|event| event.key == event_key))
            {
                return Ok(owner
                    .is_some_and(|r| r.namespace == namespace && r.key == *key)
                    .then_some(true));
            }
            let collision =
                collision::contested(state, (namespace, key, registration, entry), kind, offset);
            if collision {
                return Ok(None);
            }
            let event = Event {
                key: event_key,
                row: row.map(str::to_string),
                kind: kind.into(),
            };
            if let Some(at) = state.live.find(namespace, key) {
                state.live.item_mut(at).entry.events.push(event);
            } else if let Some(at) = state.passive.find(namespace, key) {
                (state.passive.item_mut(at))
                    .entry
                    .as_mut()
                    .ok_or("unbound passive")?
                    .events
                    .push(event);
            }
            Ok(Some(true))
        })
        .ok()
        .flatten()
    }
}
