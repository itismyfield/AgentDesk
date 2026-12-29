use crate::services;

#[derive(Clone, Copy)]
enum LegacyDiscordPayload<'a> {
    File(&'a str),
    Message(&'a str),
}

trait LegacyDiscordSender {
    async fn send_file(
        &self,
        token: &str,
        channel_id: u64,
        path: &str,
    ) -> Result<(), Box<dyn std::error::Error>>;

    async fn send_channel_message(
        &self,
        token: &str,
        channel_id: u64,
        message: &str,
    ) -> Result<(), Box<dyn std::error::Error>>;
}

struct ServiceLegacyDiscordSender;

impl LegacyDiscordSender for ServiceLegacyDiscordSender {
    async fn send_file(
        &self,
        token: &str,
        channel_id: u64,
        path: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        services::discord::discord_io::send_file_to_channel(token, channel_id, path).await
    }

    async fn send_channel_message(
        &self,
        token: &str,
        channel_id: u64,
        message: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        services::discord::discord_io::send_message_to_channel(token, channel_id, message).await
    }
}

impl LegacyDiscordPayload<'_> {
    async fn send<S: LegacyDiscordSender + ?Sized>(
        self,
        sender: &S,
        token: &str,
        channel_id: u64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match self {
            Self::File(path) => sender.send_file(token, channel_id, path).await,
            Self::Message(message) => {
                sender
                    .send_channel_message(token, channel_id, message)
                    .await
            }
        }
    }

    fn success_message(self, channel_id: u64) -> String {
        match self {
            Self::File(path) => format!("File sent: {path}"),
            Self::Message(_) => format!("Message sent to channel {channel_id}"),
        }
    }

    fn failure_message(self, error: &str) -> String {
        match self {
            Self::File(_) => format!("Failed to send file: {error}"),
            Self::Message(_) => format!("Failed to send message: {error}"),
        }
    }
}

#[derive(Clone, Copy)]
enum LegacyDiscordTokenSelection<'a> {
    RequiredHash(&'a str),
    OptionalHash(Option<&'a str>),
}

struct LegacyDiscordSend<'a> {
    payload: LegacyDiscordPayload<'a>,
    channel_id: u64,
    token_selection: LegacyDiscordTokenSelection<'a>,
}

fn resolve_legacy_discord_tokens(
    selection: LegacyDiscordTokenSelection<'_>,
) -> Result<Vec<String>, String> {
    resolve_legacy_discord_tokens_with(
        selection,
        crate::services::discord::resolve_discord_token_by_hash,
        || {
            crate::services::discord::load_discord_bot_launch_configs(
                &crate::config::runtime_config_optional().unwrap_or_default(),
            )
            .into_iter()
            .map(|config| config.token)
            .collect()
        },
    )
}

fn resolve_legacy_discord_tokens_with<R, L>(
    selection: LegacyDiscordTokenSelection<'_>,
    resolve_hash: R,
    load_configured: L,
) -> Result<Vec<String>, String>
where
    R: FnOnce(&str) -> Option<String>,
    L: FnOnce() -> Vec<String>,
{
    let tokens = match selection {
        LegacyDiscordTokenSelection::RequiredHash(key)
        | LegacyDiscordTokenSelection::OptionalHash(Some(key)) => resolve_hash(key)
            .map(|token| vec![token])
            .ok_or_else(|| format!("Error: no Discord bot token found for hash key: {key}"))?,
        LegacyDiscordTokenSelection::OptionalHash(None) => load_configured(),
    };

    if tokens.is_empty() {
        Err(
            "Error: no configured Discord bot tokens found in agentdesk.yaml or credential files"
                .to_string(),
        )
    } else {
        Ok(tokens)
    }
}

fn execute_legacy_discord_send(request: LegacyDiscordSend<'_>) {
    let tokens = match resolve_legacy_discord_tokens(request.token_selection) {
        Ok(tokens) => tokens,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };

    let runtime = tokio::runtime::Runtime::new().expect("Failed to create Tokio runtime");
    runtime.block_on(async move {
        let mut last_error = None;
        for token in tokens {
            match request
                .payload
                .send(&ServiceLegacyDiscordSender, &token, request.channel_id)
                .await
            {
                Ok(()) => {
                    println!("{}", request.payload.success_message(request.channel_id));
                    return;
                }
                Err(error) => last_error = Some(error.to_string()),
            }
        }

        let error = last_error.unwrap_or_else(|| "unknown error".to_string());
        eprintln!("{}", request.payload.failure_message(&error));
        std::process::exit(1);
    });
}

pub fn handle_discord_sendfile(path: &str, channel_id: u64, hash_key: &str) {
    execute_legacy_discord_send(LegacyDiscordSend {
        payload: LegacyDiscordPayload::File(path),
        channel_id,
        token_selection: LegacyDiscordTokenSelection::RequiredHash(hash_key),
    });
}

pub fn handle_discord_sendmessage(message: &str, channel_id: u64, hash_key: Option<&str>) {
    execute_legacy_discord_send(LegacyDiscordSend {
        payload: LegacyDiscordPayload::Message(message),
        channel_id,
        token_selection: LegacyDiscordTokenSelection::OptionalHash(hash_key),
    });
}
