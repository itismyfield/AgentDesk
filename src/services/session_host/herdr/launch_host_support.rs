//! The production socket launch adapter with scripted OS and peer reads, for the composed Discord scenarios
//! upper-crate tests run (KRX-TS).

use super::*;
use crate::services::session_host::herdr::provenance::{ProcessStart, StartIdentity};
use std::time::SystemTime;

// The composed Discord scenario keeps the production socket launch adapter and scripts only OS/peer reads.
impl SocketHerdrLaunchHost {
    pub(crate) fn with_own_process_policy_for_test(mut self) -> Self {
        let socket = self.endpoints[0].0.socket_path().to_owned();
        super::tests::policy_fixture(
            &mut self,
            &socket,
            Arc::new(std::sync::atomic::AtomicU32::new(std::process::id())),
            |_| {
                crate::services::session_host::herdr::provenance::process_start_for_test(
                    std::process::id(),
                )
                .unwrap()
                .identity
            },
        );
        self
    }

    pub(crate) fn socket_rig_for_test(endpoint: HerdrEndpoint, os: Box<dyn ProcessOs>) -> Self {
        let mut host = Self::new(vec![endpoint], HerdrSocketConfig::default());
        host.os = os;
        let socket = host.endpoints[0].0.socket_path().to_owned();
        super::tests::policy_fixture(
            &mut host,
            &socket,
            Arc::new(std::sync::atomic::AtomicU32::new(7)),
            |_| StartIdentity::Darwin {
                seconds: 1_000,
                micros: 0,
            },
        );
        let (endpoint, transport) = host.endpoints.pop().unwrap();
        let transport = Arc::try_unwrap(transport)
            .unwrap_or_else(|_| panic!("unshared fixture transport"))
            .with_peer_reader(Box::new(|_| {
                Ok((
                    7,
                    ProcessStart {
                        identity: StartIdentity::Darwin {
                            seconds: 1_000,
                            micros: 0,
                        },
                        wall_clock: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000),
                    },
                ))
            }));
        host.endpoints.push((endpoint, Arc::new(transport)));
        host
    }
}
