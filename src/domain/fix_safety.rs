use serde::Serialize;

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FixSafety {
        ReadOnly => "read_only",
        SafeLocalRepair => "safe_local_repair",
        SafeIdleTmuxRepair => "safe_idle_tmux_repair",
        ExplicitRestartRequired => "explicit_restart_required",
        ExplicitDbRepairRequired => "explicit_db_repair_required",
        NotFixable => "not_fixable",
    }
    pub fn as_str(self) -> &'static str
);

impl FixSafety {
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "read_only" => Some(Self::ReadOnly),
            "safe_local_repair" => Some(Self::SafeLocalRepair),
            "safe_idle_tmux_repair" => Some(Self::SafeIdleTmuxRepair),
            "explicit_restart_required" => Some(Self::ExplicitRestartRequired),
            "explicit_db_repair_required" => Some(Self::ExplicitDbRepairRequired),
            "not_fixable" => Some(Self::NotFixable),
            _ => None,
        }
    }

    pub fn restriction_rank(self) -> u8 {
        match self {
            Self::ReadOnly => 0,
            Self::SafeLocalRepair => 1,
            Self::SafeIdleTmuxRepair => 2,
            Self::ExplicitRestartRequired => 3,
            Self::ExplicitDbRepairRequired => 4,
            Self::NotFixable => 5,
        }
    }
}
