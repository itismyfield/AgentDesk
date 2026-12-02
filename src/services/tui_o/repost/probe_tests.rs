use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use poise::serenity_prelude as serenity;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Duration;

pub(crate) use crate::services::discord::krx_tui_o_test_host::repost_probe_support::{
    CHANNEL, Fake, absent_evidence, known, message,
};
use crate::services::discord::outbound::o_writer_io::GatewayPort;
use crate::services::tui_o::repost::identity::payload_sha256;
use crate::services::tui_o::repost::io::RepostHttp;
use crate::services::tui_o::repost::io::probe::evidence::{EvidenceScope, RunScope};
use crate::services::tui_o::repost::io::probe::matcher::{
    Attribution, AttributionSnapshot, ObservedMessage,
};
use crate::services::tui_o::repost::io::probe::*;
use crate::services::tui_o::repost::o_piece_attempts::{AttemptKind, AttemptResult, AttemptRow};
use crate::services::tui_o::repost::o_piece_delivery::{AdmittedBy, DeliveryRow, PieceKey};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::writer::{DiscordPort, PostOutcome, SeenMessage};
use std::future::Future;
use tokio::time::Instant;

pub(crate) fn run(name: &str) -> RunScope {
    RunScope {
        holder: "node-a".into(),
        run: name.into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}
