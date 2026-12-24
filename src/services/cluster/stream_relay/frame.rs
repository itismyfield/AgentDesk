use super::super::session_matcher::MatchedChannel;
use super::{ReadSource, SourceStamp};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamFrame {
    pub session_name: String,
    pub binding: MatchedChannel,
    pub payload: String,
    pub sequence: u64,
    pub terminal_consumed_end: Option<u64>,
    pub turn_user_msg_id: u64,
    pub turn_started_at: String,
    pub turn_start_offset: Option<u64>,
    pub relay_range: Option<(u64, u64)>,
    pub relay_generation_mtime_ns: Option<i64>,
    pub relay_source_stamp: Option<SourceStamp>,
    pub source_span: Option<(u64, u64)>,
    pub read_source: Option<ReadSource>,
}
