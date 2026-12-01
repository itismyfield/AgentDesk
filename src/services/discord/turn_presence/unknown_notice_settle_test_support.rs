use super::*;

impl Owner {
    pub(in crate::services::discord::turn_presence::supervisor) async fn settled_for_tests(&self) {
        tokio::task::yield_now().await;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if !lock(&self.state).driving {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "notice drive did not settle within five wall-clock seconds"
            );
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1)))
                .await
                .expect("notice settlement barrier worker");
            tokio::task::yield_now().await;
        }
    }
}
