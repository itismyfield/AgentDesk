use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[derive(Default)]
struct State {
    sealed: bool,
}
struct Gate {
    state: Mutex<State>,
}

pub struct Sender<T> {
    inner: mpsc::Sender<T>,
    gate: Arc<Gate>,
}
pub struct Receiver<T> {
    inner: mpsc::Receiver<T>,
    gate: Arc<Gate>,
}
pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let (tx, rx) = mpsc::channel();
    let gate = Arc::new(Gate {
        state: Mutex::new(State::default()),
    });
    (
        Sender {
            inner: tx,
            gate: gate.clone(),
        },
        Receiver { inner: rx, gate },
    )
}
impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            gate: self.gate.clone(),
        }
    }
}
impl<T> Sender<T> {
    pub fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        let state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sealed {
            return Err(mpsc::SendError(value));
        }
        self.inner.send(value)
    }
}
impl<T> Receiver<T> {
    pub fn seal(&self) {
        self.gate
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sealed = true;
    }
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, mpsc::RecvTimeoutError> {
        let sealed = self
            .gate
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sealed;
        if sealed {
            self.inner
                .try_recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            self.inner.recv_timeout(timeout)
        }
    }
}

#[cfg(test)]
mod tests;
