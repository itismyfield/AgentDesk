#[cfg(unix)]
const REFUSED: &str = "NotSent(\"pending_unattached:";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RetryCause {
    PendingUnplaced {
        nonce: String,
    },
    PendingUnstarted {
        nonce: String,
    },
    PendingUnproven {
        nonce: String,
    },
    OwnLaunchTimeout {
        nonce: String,
    },
    FirstScreen {
        nonce: String,
        #[serde(default)]
        missing_start: bool,
    },
    RootRecoveryHeld,
    IdleUnobserved,
    AcpSetup,
}

impl RetryCause {
    fn pending(&self) -> Option<(&str, &'static str)> {
        match self {
            Self::PendingUnplaced { nonce } => Some((nonce, "unplaced")),
            Self::PendingUnstarted { nonce } => Some((nonce, "unstarted")),
            Self::PendingUnproven { nonce } => Some((nonce, "unproven")),
            Self::OwnLaunchTimeout { nonce } => Some((nonce, "own_timeout")),
            Self::FirstScreen { nonce, .. } => Some((nonce, "first_screen")),
            Self::RootRecoveryHeld | Self::IdleUnobserved | Self::AcpSetup => None,
        }
    }

    pub fn nonce(&self) -> Option<&str> {
        self.pending().map(|(nonce, _)| nonce)
    }

    #[cfg(unix)]
    pub fn refusal(&self, detail: &str) -> String {
        match self.pending() {
            Some((nonce, kind)) => format!("{REFUSED}{nonce}:{kind}\"): {detail}"),
            None => detail.to_owned(),
        }
    }

    #[cfg(unix)]
    pub fn from_refusal(error: &str) -> Option<Self> {
        let (label, _) = error.strip_prefix(REFUSED)?.split_once("\")")?;
        let (nonce, kind) = label.rsplit_once(':')?;
        let nonce = (!nonce.is_empty()).then(|| nonce.to_owned())?;
        match kind {
            "unplaced" => Some(Self::PendingUnplaced { nonce }),
            "unstarted" => Some(Self::PendingUnstarted { nonce }),
            "unproven" => Some(Self::PendingUnproven { nonce }),
            "own_timeout" => Some(Self::OwnLaunchTimeout { nonce }),
            "first_screen" => Some(Self::FirstScreen {
                nonce,
                missing_start: false,
            }),
            _ => None,
        }
    }
}
