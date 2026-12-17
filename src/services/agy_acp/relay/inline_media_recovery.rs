use super::*;

pub trait RecordedObserver: Send {
    fn may_recover(&self) -> bool {
        false
    }

    fn steering_enabled(&self) -> bool {
        false
    }
    fn steering_cancel(&self) -> Option<std::sync::Arc<CancelToken>> {
        None
    }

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
        .map_err(error)?;
    let mut driver = Driver {
        controller,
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
        recorded_setup(
            &mut driver.prefix,
            driver.controller.barrier().end,
            request.resume,
        )?
    } else {
        ResidentSetup::default()
    };
    driver.next_id = setup.last_id;
    let init = match setup.initialized {
        Some(init) => init,
        None => driver.call("initialize", wire::initialize_params()).await?,
    };
    let mut resident = setup.session.map(|id| (id, None, setup.models));
    for recover in [false, true] {
        let (id, append, mut models) = if let Some(existing) = resident.take() {
            existing
        } else {
            let capabilities = wire::parse_initialize(&init)?;
            let append = system.filter(|_| capabilities.system_prompt_append);
            let (id, result) = if let Some(selector) = request.resume.filter(|_| !recover) {
                if !session_files::is_native_session_id(selector) || !advertises_resume(&init) {
                    return Err("agy cannot resume the recorded selector".into());
                }
                let result = driver
                    .call(
                        "session/resume",
                        protocol::resume_session_params(selector, cwd, append),
                    )
                    .await?;
                protocol::parse_resume(&result)?;
                (selector.to_owned(), result)
            } else {
                let result = driver
                    .call("session/new", wire::new_session_params(cwd, append))
                    .await?;
                (wire::parse_session_id(&result)?, result)
            };
            let mut models = ModelOptions::default();
            models.update(&result);
            (id, append, models)
        };
        if !session_files::is_native_session_id(&id) {
            return Err("agy returned no durable native selector".into());
        }
        if recover && driver.session.as_ref() == Some(&id) {
            return Err("agy recovery reused the rejected conversation".into());
        }
        driver.session = Some(id.clone());
        if let Some(params) = models.selection(&id, request.model)? {
            let selected = driver.call("session/set_config_option", params).await?;
            if !models.update(&selected)
                || !request.model.is_some_and(|model| models.applied(model))
            {
                return Err("agy did not confirm the recorded model".into());
            }
        }
        observer.bind(&id).await?;
        if cancel_requested(request.cancel) {
            return Err("agy prompt was cancelled before admission".into());
        }

        let text = match (system, append) {
            (Some(system), None) => {
                crate::services::stream_json_cli::dialects::agy::compose_envelope(
                    system,
                    request.prompt,
                )
            }
            _ => request.prompt.to_owned(),
        };
        let prompt_id = driver.next_id + 1;
        driver.next_id = prompt_id;
        let message = rpc::request(prompt_id, "session/prompt", wire::prompt_params(&id, &text));
        let mut intent = output::prompt_intent(request.key);
        let mut action = output::prompt_action(request.key);
        if recover {
            intent["kind"] = json!("inline_media_recovery");
            action.push_str(":media");
        }
        let admitted = driver.controller.intent(intent).await.map_err(error)?;
        let control = driver.controller.prompt_control(
            launch.header(),
            prompt_id,
            output::prompt_action(request.key),
        );
        let relay = (launch.dir(), launch.header(), request.key);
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
                if let Some(mut prompt) = driver.next_prompt(relay).await? {
                    if prompt.terminal.is_some()
                        && let Some(seat) = &seat
                    {
                        let mut open = seat.closing().await;
                        prompt = read_prompt(relay)
                            .await?
                            .ok_or("agy foreground receipt changed")?;
                        if prompt.terminal.is_some() {
                            *open = false;
                        }
                    }
                    if !recover
                        && request.resume.is_some()
                        && prompt.recoverable_media
                        && observer.may_recover()
                        && !driver.cancelling
                        && !cancel_requested(request.cancel)
                    {
                        return Ok(true);
                    }
                    observer.observed(&prompt).await?;
                    if prompt.terminal.is_some() {
                        return Ok(false);
                    }
                }
            }
        };
        if !drive_with_cancel(relay, &control, request.cancel, authority, forward).await? {
            return Ok(());
        }
    }
    Err("agy media recovery exhausted".into())
}
