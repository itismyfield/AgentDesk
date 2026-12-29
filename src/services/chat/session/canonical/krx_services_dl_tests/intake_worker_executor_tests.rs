use crate::domain::ids::ChannelId;
use crate::services::cluster::intake_turn::IntakeRequest;
use crate::services::cluster::intake_worker::test_executor;

pub(crate) const PORT: crate::services::cluster::intake_worker::IntakeTurnPort<
    crate::services::chat::SharedData,
> = crate::services::cluster::intake_worker::IntakeTurnPort {
    execute: boxed_execute,
    resolve_runtime: boxed_resolve,
};

fn boxed_resolve<'a>(
    claimant: &'a crate::services::chat::SharedData,
    channel_id: ChannelId,
) -> crate::services::cluster::intake_worker::ResolveRuntimeFuture<
    'a,
    crate::services::chat::SharedData,
> {
    Box::pin(crate::services::chat::status::resolve_intake_worker_runtime(claimant, channel_id))
}

fn boxed_execute<'a>(
    shared: &'a std::sync::Arc<crate::services::chat::SharedData>,
    token: &'a str,
    request: IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> crate::services::cluster::intake_worker::IntakeTurnFuture<'a> {
    Box::pin(async move {
        let http = crate::services::chat::outbound::bot_http::bot(&shared.http).unwrap();
        execute_intake_turn_core(&http, shared, token, request, uploads).await
    })
}

pub(crate) async fn execute_intake_turn_core(
    http: &std::sync::Arc<serenity::http::Http>,
    shared: &std::sync::Arc<crate::services::chat::SharedData>,
    token: &str,
    request: IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Result<
    crate::services::cluster::intake_turn::IntakeExecution,
    Box<dyn std::error::Error + Send + Sync>,
> {
    let recorded = test_executor::RUNS.with(|runs| {
        let mut runs = runs.borrow_mut();
        runs.as_mut()
            .map(|runs| runs.push(request.channel_id.get()))
    });
    if recorded.is_some() {
        if test_executor::FAIL.with(|fail| *fail.borrow()) {
            return Err(std::io::Error::other("C1 executor fixture failure").into());
        }
        return Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed);
    }
    crate::services::chat::execute_intake_turn_core(
        crate::services::chat::outbound::channel::turn_io(http),
        shared,
        token,
        request,
        uploads,
    )
    .await
}
