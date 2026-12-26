use poise::serenity_prelude::ChannelId;

type OwnerRacePause = (
    ChannelId,
    &'static str,
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<tokio::sync::Notify>,
);
static OWNER_RACE_PAUSES: std::sync::Mutex<Vec<OwnerRacePause>> = std::sync::Mutex::new(Vec::new());
pub fn install_owner_race_pause(
    channel: ChannelId,
    stage: &'static str,
) -> (
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<tokio::sync::Notify>,
) {
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let resume = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut pauses = OWNER_RACE_PAUSES.lock().unwrap();
    assert!(
        !pauses
            .iter()
            .any(|pause| pause.0 == channel && pause.1 == stage)
    );
    pauses.push((channel, stage, entered.clone(), resume.clone()));
    (entered, resume)
}

pub async fn owner_race_pause(channel: ChannelId, stage: &'static str) {
    let pause = {
        let mut pauses = OWNER_RACE_PAUSES.lock().unwrap();
        pauses
            .iter()
            .position(|pause| pause.0 == channel && pause.1 == stage)
            .map(|at| pauses.remove(at))
    };
    if let Some((_, _, entered, resume)) = pause {
        entered.notify_one();
        resume.notified().await;
    }
}
