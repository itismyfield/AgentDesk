use super::*;

pub trait RecordedObserver: Send {
    fn on_handed_off(&mut self) {}
    fn may_recover(&self) -> bool {
        false
    }

    fn steering_enabled(&self) -> bool {
        false
    }
    fn steering_cancel(&self) -> Option<std::sync::Arc<CancelToken>> {
        None
    }

    fn discard(&mut self, selector: &str) -> impl Future<Output = Result<(), String>> + Send;
    fn bind(&mut self, session: &str) -> impl Future<Output = Result<(), String>> + Send;
    fn observed(
        &mut self,
        prompt: &output::RecordedPrompt,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

pub(super) async fn drive(
    launch: &RelayLaunch,
    request: RecordedRequest<'_>,
    authority: (&OwnershipGate, u64),
    observer: &mut impl RecordedObserver,
    handed_off: &mut bool,
) -> Result<(), String> {
    let error = |error: std::io::Error| error.to_string();
    let controller = launch
        .attach_for_turn(Duration::from_secs(10), observer.steering_enabled())
        .await
        .map_err(|_| unavailable(launch, request.resume))?;
    let mut driver = Driver {
        controller,
        prompt_reader: None,
        prefix: Prefix::open(launch.dir(), launch.header()).map_err(error)?,
        next_id: 0,
        session: None,
        cancelling: false,
        cancel: request.cancel,
        authority,
    };
    let cwd = launch
        .cwd()
        .to_str()
        .ok_or("agy working directory is not UTF-8")?;
    let system = request.system.filter(|system| !system.is_empty());
    let setup = if launch.reattached() {
        settle(launch, &mut driver, request.resume).await?
    } else {
        ResidentSetup::default()
    };
    driver.next_id = setup.last_id;
    let mut initialized = setup.initialized;
    let mut resident = setup
        .session
        .map(|id| (id, setup.system_hash, setup.models, false));
    let mut recovery_intent = None;
    for recover in [false, true] {
        let mut fresh = false;
        let (id, applied, mut models, context_lost) = if let Some(existing) = resident.take() {
            existing
        } else {
            let init = match initialized.take() {
                Some(init) => init,
                None => driver.call("initialize", wire::initialize_params()).await?,
            };
            let capabilities = wire::parse_initialize(&init)?;
            let append = system.filter(|_| capabilities.system_prompt_append);
            let resumed = if let Some(selector) = request.resume.filter(|_| !recover) {
                if !session_files::is_native_session_id(selector) || !advertises_resume(&init) {
                    return Err("agy cannot resume the recorded selector".into());
                }
                match driver
                    .call_reply(
                        "session/resume",
                        protocol::resume_session_params(selector, cwd, append),
                    )
                    .await?
                {
                    Ok(result) => {
                        protocol::parse_resume(&result)?;
                        Some((selector.to_owned(), result))
                    }
                    Err(error) if protocol::resume_rejected(&error, selector) => {
                        observer.discard(selector).await?;
                        None
                    }
                    Err(error) => return Err(rpc::rpc_message(&error, "session/resume")),
                }
            } else {
                None
            };
            let (id, result, context_lost) = if let Some((id, result)) = resumed {
                (id, result, false)
            } else {
                let result = driver
                    .call("session/new", wire::new_session_params(cwd, append))
                    .await?;
                let id = wire::parse_session_id(&result)?;
                if request.resume == Some(id.as_str()) {
                    return Err("agy fresh session returned the rejected selector".into());
                }
                fresh = true;
                (id, result, !recover && request.resume.is_some())
            };
            initialized = Some(init);
            let mut models = ModelOptions::default();
            models.update(&result);
            (id, append.map(wire::system_hash), models, context_lost)
        };
        if !session_files::is_native_session_id(&id) {
            return Err("agy returned no durable native selector".into());
        }
        if recover && driver.session.as_ref() == Some(&id) {
            return Err("agy recovery reused the rejected conversation".into());
        }
        driver.session = Some(id.clone());
        observer.bind(&id).await?;
        if let Some(params) = models.selection(&id, request.model)? {
            let selected = driver.call("session/set_config_option", params).await?;
            if !models.update(&selected)
                || !request.model.is_some_and(|model| models.applied(model))
            {
                return Err("agy did not confirm the recorded model".into());
            }
        }
        if cancel_requested(request.cancel) {
            return Err("agy prompt was cancelled before admission".into());
        }

        if context_lost {
            driver
                .controller
                .intent(output::context_loss_intent(request.key))
                .await
                .map_err(error)?;
        }
        driver.next_id += 1;
        let prompt_id = driver.next_id;
        let (params, changed) = wire::foreground_prompt(
            &id,
            request.prompt,
            system,
            applied,
            crate::services::stream_json_cli::dialects::agy::compose_envelope,
        );
        let message = rpc::request(prompt_id, "session/prompt", params);
        let mut action = output::prompt_action(request.key);
        if recover {
            action.push_str(":media");
        }
        let intent = recovery_intent.take().unwrap_or_else(|| {
            let mut intent = output::prompt_intent(request.key);
            if let Some(hash) = changed {
                intent["system_hash"] = hash.to_string().into();
            }
            intent
        });
        let admitted = driver.controller.intent(intent).await.map_err(error)?;
        let control = driver.controller.prompt_control(
            launch.header(),
            prompt_id,
            output::prompt_action(request.key),
        );
        let relay = (launch.dir(), launch.header(), request.key);
        let baseline = launch
            .profile
            .as_deref()
            .filter(|_| !recover && request.resume.is_some() && !context_lost)
            .and_then(|profile| {
                crate::services::agy_acp::turn_outcome::prompt_baseline(profile, &id)
            });
        let forward = async {
            driver
                .send(
                    action,
                    admitted.start,
                    Direction::Request,
                    message,
                    Some(handed_off),
                )
                .await?;
            if let Some(token) = request.cancel {
                token.record_admitted_prompt(&id, system, fresh);
            }
            if !recover {
                observer.on_handed_off();
            }
            let seat = driver.controller.steering_epoch().map(|epoch| {
                SteeringSeat::register(
                    relay.0,
                    relay.1,
                    relay.2,
                    epoch,
                    authority.1,
                    observer.steering_cancel(),
                )
            });
            loop {
                let Some((retry, terminal)) =
                    driver
                        .next_prompt(relay, seat.as_ref())
                        .await?
                        .map(|prompt| {
                            (
                                prompt.recovery_intent(baseline.as_ref()),
                                prompt.terminal.is_some(),
                            )
                        })
                else {
                    continue;
                };
                if !recover
                    && !context_lost
                    && request.resume.is_some()
                    && let Some(intent) = retry
                    && observer.may_recover()
                    && !driver.cancelling
                    && !cancel_requested(request.cancel)
                {
                    recovery_intent = Some(intent);
                    return Ok(true);
                }
                let prompt = driver
                    .prompt_reader
                    .as_ref()
                    .and_then(output::PromptReader::prompt)
                    .ok_or("agy foreground receipt changed")?;
                observer.observed(prompt).await?;
                if terminal {
                    return Ok(false);
                }
            }
        };
        if !drive_with_cancel(relay, &control, request.cancel, authority, forward).await? {
            return Ok(());
        }
    }
    Err("agy media recovery exhausted".into())
}
