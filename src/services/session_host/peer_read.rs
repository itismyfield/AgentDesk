use std::io::{self, ErrorKind};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub(super) fn limit_read_while_peer_open(stream: &UnixStream, left: Duration) -> io::Result<()> {
    match stream.set_read_timeout(Some(left)) {
        Err(error) if cfg!(target_os = "macos") && error.kind() == ErrorKind::InvalidInput => {
            Ok(())
        }
        outcome => outcome,
    }
}
