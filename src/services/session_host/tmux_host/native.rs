use crate::services::cluster::intake_router_hook::owner_record::native::NativeRecord;
use crate::services::platform::tmux::{SessionPresence, session_presence};
use crate::services::session_backend::process_session_pid;
use crate::services::session_host::NativeEnd;
use crate::services::tmux_common::current_tmux_owner_marker;
use crate::services::tui_prompt_dedupe::binding_context::{
    SpawnNonceMarker, observe_spawn_nonce_marker,
};

pub(super) fn read(native: &NativeRecord) -> NativeEnd {
    if current_tmux_owner_marker() != native.root {
        return NativeEnd::Unknown;
    }
    let marker = observe_spawn_nonce_marker(&native.owner);
    let same = match &marker {
        SpawnNonceMarker::Known(nonce) if *nonce == native.nonce => true,
        SpawnNonceMarker::Absent => false,
        _ => return NativeEnd::Unknown,
    };
    let presence = session_presence(&native.owner);
    let pid = process_session_pid(&native.owner);
    if observe_spawn_nonce_marker(&native.owner) != marker {
        return NativeEnd::Unknown;
    }
    match (presence, pid) {
        (SessionPresence::Missing, None) => NativeEnd::Ended,
        (SessionPresence::Present, _) | (SessionPresence::Missing, Some(_)) if same => {
            NativeEnd::Live
        }
        _ => NativeEnd::Unknown,
    }
}
