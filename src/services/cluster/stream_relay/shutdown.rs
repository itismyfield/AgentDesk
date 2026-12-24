use super::*;

#[derive(Debug, PartialEq, Eq)]
pub enum ShutdownOutcome {
    Joined,
    NoTask,
}

impl StreamRelayHandle {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn shutdown(self) {
        let _ = self.shutdown_with_result().await;
    }

    pub async fn shutdown_with_result(self) -> Result<ShutdownOutcome, tokio::task::JoinError> {
        let StreamRelayHandle {
            queue,
            shutdown,
            shutdown_notify,
            task,
            ..
        } = self;
        shutdown.store(true, Ordering::Release);
        shutdown_notify.notify_one();
        queue.close();
        if let Some(handle) = task {
            handle.await?;
            return Ok(ShutdownOutcome::Joined);
        }
        Ok(ShutdownOutcome::NoTask)
    }
}
