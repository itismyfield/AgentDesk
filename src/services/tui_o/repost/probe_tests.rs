pub(crate) use crate::services::discord::krx_tui_o_test_host::repost_probe_support::{
    Fake, absent_evidence,
};
use crate::services::tui_o::repost::io::probe::evidence::RunScope;

pub(crate) fn run(name: &str) -> RunScope {
    RunScope {
        holder: "node-a".into(),
        run: name.into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}
