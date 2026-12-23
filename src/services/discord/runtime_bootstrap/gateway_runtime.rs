use super::*;
use crate::services::discord::router::handle_event;

mod command_guard;

#[cfg(all(test, unix))]
mod slash_command_tests;

/// Start the leader gateway runtime after health registration, restart-marker
/// fencing, and optional intake-worker startup. This final `run_bot` tail owns
/// framework/client construction, gateway-lease keepalive and the gateway
/// backend event loop, in that order.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_bot_start_gateway_runtime(
    token: &str,
    provider: ProviderKind,
    provider_for_error: ProviderKind,
    provider_for_framework: ProviderKind,
    startup_reconcile_remaining: Arc<std::sync::atomic::AtomicUsize>,
    startup_doctor_started: Arc<std::sync::atomic::AtomicBool>,
    health_registry: Arc<health::HealthRegistry>,
    startup_reconcile_remaining_for_client_start: Arc<std::sync::atomic::AtomicUsize>,
    startup_doctor_started_for_client_start: Arc<std::sync::atomic::AtomicBool>,
    health_registry_for_client_start: Arc<health::HealthRegistry>,
    api_port: u16,
    shared: Arc<SharedData>,
    gateway_lease: Option<crate::db::postgres::AdvisoryLockLease>,
    gateway_waiter: Option<GatewayWaiterGuard>,
    handback_breaker: GatewayHandbackBreaker,
    restored_model_overrides: &[(ChannelId, String)],
    restored_fast_mode_channels: &[ChannelId],
) {
    {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🔑 dcserver generation: {}",
            shared.restart.current_generation
        );
        if !restored_model_overrides.is_empty() {
            tracing::info!(
                "  [{ts}] 🧩 restored model overrides: {} channel(s)",
                restored_model_overrides.len()
            );
        }
        if !restored_fast_mode_channels.is_empty() {
            tracing::info!(
                "  [{ts}] ⚡ restored fast mode channels: {} channel(s)",
                restored_fast_mode_channels.len()
            );
        }
    }

    let token_owned = token.to_string();
    let shared_clone = shared.clone();

    let slash_commands = run_bot_build_slash_commands();
    let framework = poise::Framework::builder()
        .options(run_bot_framework_options(slash_commands))
        .setup(move |ctx, _ready, framework| {
            let shared_for_migrate = shared_clone.clone();
            let health_registry_for_setup = health_registry.clone();
            let provider_for_setup = provider_for_framework.clone();
            let token_for_ready = token_owned.clone();
            Box::pin(run_bot_framework_setup(
                ctx,
                _ready,
                framework,
                shared_for_migrate,
                shared_clone,
                health_registry_for_setup,
                provider_for_setup,
                token_for_ready,
                token_owned,
                startup_reconcile_remaining,
                startup_doctor_started,
                api_port,
            ))
        })
        .build();

    let intents = discord_gateway_intents();

    let http = adk_runtime::services::discord_http::build_serenity_http(token);
    let loopback = http.proxy.is_some();
    let client = serenity::ClientBuilder::new_with_http(http, intents)
        .framework(framework)
        .await
        .expect("Failed to create Discord client");

    if loopback {
        let mut url = client.ws_url.lock().await;
        *url = adk_runtime::services::discord_http::validated_gateway_url(&url).unwrap_or_else(
            |reason| {
                eprintln!("Discord loopback Gateway rejected: {reason}");
                std::process::exit(1);
            },
        );
    }

    let gateway_lease_task = if let Some(lease) = gateway_lease {
        let Some(task) = run_bot_spawn_gateway_lease_keepalive(
            lease,
            &shared,
            &provider,
            crate::utils::discord::discord_token_hash(token),
            client.shard_manager.clone(),
            handback_breaker,
        ) else {
            GatewayLeaseOutcome::Failed.release_boot_slot(&shared);
            return;
        };
        Some(task)
    } else {
        None
    };

    run_bot_run_gateway_backend(
        client,
        &provider_for_error,
        gateway_waiter,
        gateway_lease_task,
        startup_reconcile_remaining_for_client_start,
        startup_doctor_started_for_client_start,
        health_registry_for_client_start,
        api_port,
    )
    .await;
}

/// The production framework options: slash commands, their channel guard and the event handler.
pub(in crate::services::discord) fn run_bot_framework_options(
    commands: Vec<poise::Command<Data, Error>>,
) -> poise::FrameworkOptions<Data, Error> {
    poise::FrameworkOptions {
        commands,
        on_error: |error| Box::pin(command_guard::on_error(error)),
        command_check: Some(|ctx| Box::pin(command_guard::check(ctx))),
        event_handler: |framework, event| {
            let ctx = framework.serenity_context;
            Box::pin(crate::logging::intake_stage::gateway(
                inbound_message_id(ctx, event),
                handle_event(ctx, event, framework.user_data),
            ))
        },
        ..Default::default()
    }
}

/// The id of a message event not authored by this bot, which the intake stage lines follow.
fn inbound_message_id(ctx: &serenity::Context, event: &serenity::FullEvent) -> Option<u64> {
    match event {
        serenity::FullEvent::Message { new_message }
            if new_message.author.id != ctx.cache.current_user().id =>
        {
            Some(new_message.id.get())
        }
        _ => None,
    }
}
