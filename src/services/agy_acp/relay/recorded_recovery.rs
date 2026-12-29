use super::*;
use crate::services::agy_acp::recorded_steering::active;

pub async fn recover_prompt(
    relay: Source<'_>,
    prompt: &output::RecordedPrompt,
    cancel: Option<&Arc<CancelToken>>,
    authority: Authority<'_>,
    observer: &mut impl RecordedObserver,
) -> Result<Option<output::RecordedPrompt>, String> {
    let Ok(updates) = recovery_watch(authority) else {
        return Ok(None);
    };
    if prompt.terminal.is_some() {
        return Ok(None);
    }
    while_owned(updates, async {
        let deadline = Instant::now() + Duration::from_secs(10);
        let attach = Box::pin(reattach_prompt(relay, prompt, cancel, authority, observer));
        let Ok(attached) = tokio::time::timeout_at(deadline, attach).await else {
            return Ok(None);
        };
        let progress = match attached? {
            Reattached::Done(done) => return Ok(done.map(|p| *p)),
            Reattached::Following(progress) => progress,
        };
        let follow = observer.follow_until_terminal();
        let read = Box::pin(observe_recovered(relay, progress, authority.1, observer));
        if follow {
            read.await
        } else {
            tokio::time::timeout_at(deadline, read)
                .await
                .unwrap_or(Ok(None))
        }
    })
    .await
}

enum Reattached {
    Done(Option<Box<output::RecordedPrompt>>),
    Following(watch::Receiver<()>),
}

async fn reattach_prompt(
    relay: Source<'_>,
    prompt: &output::RecordedPrompt,
    cancel: Option<&Arc<CancelToken>>,
    authority: Authority<'_>,
    observer: &mut impl RecordedObserver,
) -> Result<Reattached, String> {
    let (dir, header, key) = relay;
    if prompt.ownership() != (key, header.execution_nonce)
        || header.destination != key.destination.get()
    {
        return Err("agy recovery prompt differs from the relay".into());
    }
    let Some(controller) = Controller::attach_for_recovery(dir, header)
        .await
        .map_err(error)?
    else {
        return match active(key.destination.get()).and_then(|seat| seat.recovered(header, key)) {
            Some(progress) => Ok(Reattached::Following(progress)),
            None => Ok(Reattached::Done(None)),
        };
    };
    let reader = read_prompt(None, relay).await?;
    let Some(current) = reader.prompt() else {
        return Ok(Reattached::Done(None));
    };
    current.recover_display(dir, header, authority);
    if current.terminal.is_some() {
        return Ok(Reattached::Done(reader.into_result().0.map(Box::new)));
    }
    let (mut pending, cancelling, _) = reader.commands();
    let control = controller.prompt_control(relay.1, prompt.rpc_id, output::prompt_action(key));
    let mut driver = Driver {
        controller,
        prompt_reader: Some(reader),
        prefix: Prefix::open(dir, header).map_err(error)?,
        next_id: prompt.rpc_id,
        session: Some(prompt.session.clone()),
        dialect: prompt.output.dialect,
        cancelling,
        cancel: cancel.map(Arc::as_ref),
        authority,
    };
    let stop = recovery_cancel(cancel);
    if let Some(gate) = authority.0.handle()
        && let Some(seat) = driver.seat(relay, Some(stop.clone()))
    {
        driver.reply_pending(None, &mut pending).await?;
        let gateway = authority.1;
        let updates = recovery_watch((&gate, gateway))?;
        let (advanced, progress) = watch::channel(());
        seat.publish(progress.clone());
        let (dir, header) = (dir.to_owned(), header.clone());
        tokio::spawn(async move {
            let authority = (gate.as_ref(), gateway);
            let mut driver = Driver {
                cancel: Some(&stop),
                authority,
                ..driver
            };
            let mut advanced = Advanced(advanced);
            let relay = (dir.as_path(), &header, key);
            let follow = driver.follow_recovered(relay, Some(&seat), &mut advanced);
            let run = drive_with_cancel(relay, &control, Some(&stop), authority, follow);
            if let Err(error) = while_owned(updates, run).await {
                tracing::warn!(channel = key.destination.get(), %error, "agy recovered prompt lost its controller");
            }
            drop(seat);
            drop(advanced);
        });
        return Ok(Reattached::Following(progress));
    }
    let forward = async {
        driver.reply_pending(None, &mut pending).await?;
        let seat = driver.seat(relay, cancel.cloned());
        driver
            .follow_recovered(relay, seat.as_ref(), observer)
            .await
    };
    drive_with_cancel(relay, &control, cancel.map(Arc::as_ref), authority, forward)
        .await
        .map(|done| Reattached::Done(done.map(Box::new)))
}

struct Advanced(watch::Sender<()>);

impl RecordedObserver for Advanced {
    async fn discard(&mut self, _: &str) -> Result<(), String> {
        Err("agy recovered prompt keeps its recorded selector".into())
    }

    async fn bind(&mut self, _: &str) -> Result<(), String> {
        Err("agy recovered prompt keeps its recorded selector".into())
    }

    async fn observed(&mut self, _: &output::RecordedPrompt) -> Result<(), String> {
        self.0.send_replace(());
        Ok(())
    }
}

async fn observe_recovered(
    relay: Source<'_>,
    mut progress: watch::Receiver<()>,
    epoch: u64,
    observer: &mut impl RecordedObserver,
) -> Result<Option<output::RecordedPrompt>, String> {
    let mut previous = None;
    let mut driven = true;
    loop {
        let reader = read_prompt(previous.take(), relay).await?;
        if !driven {
            let done = reader.into_result().0.filter(|p| p.terminal.is_some());
            if let Some(prompt) = &done {
                prompt.display(epoch);
            }
            return Ok(done);
        }
        if let Some(open) = reader.prompt().filter(|prompt| prompt.terminal.is_none()) {
            observer.observed(open).await?;
        }
        previous = Some(reader);
        driven = while_observing(observer, progress.changed()).await?.is_ok();
    }
}
