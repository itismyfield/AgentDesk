use crate::db::dispatched_sessions::hosted_execution::ProcessStamp;
use crate::utils::process_image::{
    RestoreUnverified,
    provenance::{process_start, start_text},
};

pub(crate) fn process_stamp(pid: u32) -> Result<ProcessStamp, RestoreUnverified> {
    let start = start_text(process_start(pid)?.identity);
    Ok(ProcessStamp { pid, start })
}
