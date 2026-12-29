use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;

pub(crate) struct Transition<'a> {
    pub identity: &'a OwnerIdentity,
    pub generation: i64,
    pub from: &'a str,
    pub to: &'a str,
    pub home: &'a str,
}

pub(crate) struct Notice {
    pub target: String,
    pub session_key: String,
    pub reason_code: &'static str,
    pub nonce: String,
    pub content: String,
}

fn fingerprint(parts: &[&str]) -> String {
    let mut digest = blake3::Hasher::new();
    for part in parts {
        digest.update(&(part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    digest.finalize().to_hex().to_string()
}

pub(crate) fn prepare(
    event: Transition<'_>,
    home_label: &str,
    target_label: &str,
    new_session: bool,
    home_changed: bool,
) -> Result<Notice, &'static str> {
    if event.identity.provider().is_empty()
        || event.identity.raw_channel_id().is_empty()
        || event.generation < 0
        || event.from.trim().is_empty()
        || event.to.trim().is_empty()
        || ![event.from, event.to].contains(&event.home)
    {
        return Err("invalid routing transition");
    }
    let generation = event.generation.to_string();
    let key = fingerprint(&[
        "routing-transition-v1",
        event.identity.provider(),
        event.identity.raw_channel_id(),
        &generation,
        event.from,
        event.to,
    ]);
    let returned = event.to == event.home;
    let reason_code = if returned {
        "routing.to_home"
    } else {
        "routing.to_peer"
    };
    let content = if returned && home_changed {
        format!(
            "기본 컴퓨터가 바뀌어 이제 {}에서 글을 처리해요.",
            home_label
        )
    } else if returned {
        format!(
            "{} 연결이 돌아와 다시 {}에서 글을 처리해요.",
            home_label, home_label
        )
    } else {
        format!(
            "{}에서 글을 받을 수 없어 {}에서 처리해요.",
            home_label, target_label
        )
    };
    let content = if new_session {
        format!(
            "{content} {}에서 새 대화를 시작해요. 따로 하실 일은 없어요.",
            target_label
        )
    } else {
        format!("{content} 따로 하실 일은 없어요.")
    };
    let target = format!("channel:{}", event.identity.raw_channel_id());
    let session_key = format!("routing-transition:{key}");
    let nonce = fingerprint(&["routing-notice-nonce-v1", &key])[..24].to_owned();
    Ok(Notice {
        target,
        session_key,
        reason_code,
        nonce,
        content,
    })
}
