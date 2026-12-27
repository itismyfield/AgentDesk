use super::observe::RestoreUnverified;
use super::provenance;
use std::os::unix::net::UnixStream;
use std::path::Path;
pub(crate) fn socket_witness(socket: &Path) -> Witnessed {
    let stream = UnixStream::connect(socket).map_err(|_| RestoreUnverified::NoPeer)?;
    let (pid, start) = provenance::socket_peer(&stream)?;
    Ok(ServerWitness {
        socket: socket.to_owned(),
        pid,
        start: start.identity,
    })
}
use super::contract::{ServerWitness, Witnessed};
