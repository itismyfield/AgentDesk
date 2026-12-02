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

    let slash_commands = (match rb_mutation_id(&[161]) {
161 => { /* MUT_CASE 161 */ Vec::new() },
_ => { run_bot_build_slash_commands() }
});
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
                (match rb_mutation_id(&[162]) {
162 => { /* MUT_CASE 162 */ String::new() },
_ => { token_for_ready }
}),
                token_owned,
                (match rb_mutation_id(&[163]) {
163 => { /* MUT_CASE 163 */ Arc::new(std::sync::atomic::AtomicUsize::new(1)) },
_ => { startup_reconcile_remaining }
}),
                (match rb_mutation_id(&[164]) {
164 => { /* MUT_CASE 164 */ Arc::new(std::sync::atomic::AtomicBool::new(false)) },
_ => { startup_doctor_started }
}),
                (match rb_mutation_id(&[165]) {
165 => { /* MUT_CASE 165 */ 0 },
_ => { api_port }
}),
            ))
        })
        .build();

    let intents = (match rb_mutation_id(&[166]) {
166 => { /* MUT_CASE 166 */ serenity::GatewayIntents::empty() },
_ => { discord_gateway_intents() }
});

    let client = serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .await
        .expect("Failed to create Discord client");

    let gateway_lease_task = gateway_lease.map(|lease| {
        run_bot_spawn_gateway_lease_keepalive(
            lease,
            &shared,
            &provider,
            (match rb_mutation_id(&[167]) {
167 => { /* MUT_CASE 167 */ String::new() },
_ => { crate::utils::discord::discord_token_hash(token) }
}),
            client.shard_manager.clone(),
            handback_breaker,
        )
    });

    match rb_mutation_id(&[174]) {
174 => { /* MUT_CASE 174 */ run_bot_run_gateway_backend(
        client,
        &provider_for_error,
        gateway_waiter,
        gateway_lease_task,
        startup_reconcile_remaining_for_client_start,
        startup_doctor_started_for_client_start,
        health_registry_for_client_start,
        api_port,
    )
    ; },
_ => { run_bot_run_gateway_backend(
        client,
        &(match rb_mutation_id(&[168]) {
168 => { /* MUT_CASE 168 */ ProviderKind::Antigravity },
_ => { provider_for_error }
}),
        (match rb_mutation_id(&[169]) {
169 => { /* MUT_CASE 169 */ None },
_ => { gateway_waiter }
}),
        (match rb_mutation_id(&[170]) {
170 => { /* MUT_CASE 170 */ None },
_ => { gateway_lease_task }
}),
        (match rb_mutation_id(&[171]) {
171 => { /* MUT_CASE 171 */ Arc::new(std::sync::atomic::AtomicUsize::new(1)) },
_ => { startup_reconcile_remaining_for_client_start }
}),
        (match rb_mutation_id(&[172]) {
172 => { /* MUT_CASE 172 */ Arc::new(std::sync::atomic::AtomicBool::new(false)) },
_ => { startup_doctor_started_for_client_start }
}),
        health_registry_for_client_start,
        (match rb_mutation_id(&[173]) {
173 => { /* MUT_CASE 173 */ 0 },
_ => { api_port }
}),
    )
    .await; }
};
}

/// The production framework options: slash commands, their channel guard and the event handler.
pub(in crate::services::discord) fn run_bot_framework_options(
    commands: Vec<poise::Command<Data, Error>>,
) -> poise::FrameworkOptions<Data, Error> {
    (match rb_mutation_id(&[175]) {
175 => { /* MUT_CASE 175 */ poise::FrameworkOptions {
        commands: Vec::new(),
        command_check: Some(|ctx| Box::pin(command_guard::check(ctx))),
        event_handler: |framework, event| {
            let ctx = framework.serenity_context;
            Box::pin(crate::logging::intake_stage::gateway(
                inbound_message_id(ctx, event),
                handle_event(ctx, event, framework.user_data),
            ))
        },
        ..Default::default()
    } },
_ => { poise::FrameworkOptions {
        commands,
        command_check: (match rb_mutation_id(&[177]) {
177 => { /* MUT_CASE 177 */ None },
_ => { Some(|ctx| (match rb_mutation_id(&[176]) {
176 => { /* MUT_CASE 176 */ Box::pin(async { Ok(false) }) },
_ => { Box::pin(command_guard::check(ctx)) }
})) }
}),
        event_handler: |framework, event| {
            let ctx = framework.serenity_context;
            Box::pin(crate::logging::intake_stage::gateway(
                (match rb_mutation_id(&[178]) {
178 => { /* MUT_CASE 178 */ None },
_ => { inbound_message_id(ctx, event) }
}),
                handle_event(ctx, event, framework.user_data),
            ))
        },
        ..Default::default()
    } }
})
}

/// The id of a message event not authored by this bot, which the intake stage lines follow.
fn inbound_message_id(ctx: &serenity::Context, event: &serenity::FullEvent) -> Option<u64> {
    (match rb_mutation_id(&[179]) {
179 => { /* MUT_CASE 179 */ match event {
        serenity::FullEvent::Message { new_message }
            if new_message.author.id == ctx.cache.current_user().id =>
        {
            Some(new_message.id.get())
        }
        _ => None,
    } },
_ => { match event {
        serenity::FullEvent::Message { new_message }
            if new_message.author.id != ctx.cache.current_user().id =>
        {
            Some((match rb_mutation_id(&[180]) {
180 => { /* MUT_CASE 180 */ new_message.author.id.get() },
_ => { new_message.id.get() }
}))
        }
        _ => None,
    } }
})
}

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
