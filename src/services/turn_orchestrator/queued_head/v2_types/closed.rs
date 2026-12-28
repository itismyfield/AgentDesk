use super::*;

#[derive(Clone)]
pub(crate) enum ClosedEntry {
    Terminal(TerminalIdentity),
    Refused(Box<RefusedInput>),
    Unkeyed(Box<UnkeyedAttempt>),
}

#[derive(Clone, Default, Deserialize)]
#[serde(try_from = "Records<TerminalIdentity, RefusedInput, UnkeyedAttempt>")]
pub(crate) struct Closed(pub(crate) Vec<ClosedEntry>);

#[derive(Serialize, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>, R: Deserialize<'de>, U: Deserialize<'de>"))]
struct Records<T, R, U> {
    terminal_identities: Vec<T>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    refused_inputs: Vec<R>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    refused_fronts: Vec<R>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unkeyed_attempts: Vec<U>,
}

impl Serialize for Closed {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (refused_inputs, refused_fronts) =
            self.refusals().partition(|r| r.input.attempt.is_some());
        Records {
            terminal_identities: self.terminals().collect(),
            refused_inputs,
            refused_fronts,
            unkeyed_attempts: self.unkeyed().collect(),
        }
        .serialize(serializer)
    }
}

impl TryFrom<Records<TerminalIdentity, RefusedInput, UnkeyedAttempt>> for Closed {
    type Error = &'static str;
    fn try_from(
        records: Records<TerminalIdentity, RefusedInput, UnkeyedAttempt>,
    ) -> Result<Self, Self::Error> {
        if records
            .refused_inputs
            .iter()
            .any(|r| r.input.attempt.is_none())
            || records
                .refused_fronts
                .iter()
                .any(|r| r.input.attempt.is_some())
        {
            return Err("refusal attempt does not match its disposition");
        }
        let mut closed = Self::default();
        closed.0.extend(
            records
                .terminal_identities
                .into_iter()
                .map(ClosedEntry::Terminal),
        );
        for refusal in records
            .refused_inputs
            .into_iter()
            .chain(records.refused_fronts)
        {
            closed.refuse(refusal);
        }
        for attempt in records.unkeyed_attempts {
            closed.0.push(ClosedEntry::Unkeyed(Box::new(attempt)));
        }
        Ok(closed)
    }
}

impl Closed {
    pub(crate) fn terminals(&self) -> impl Iterator<Item = &TerminalIdentity> {
        self.0.iter().filter_map(|entry| match entry {
            ClosedEntry::Terminal(t) => Some(t),
            _ => None,
        })
    }

    pub(crate) fn terminals_mut(&mut self) -> impl Iterator<Item = &mut TerminalIdentity> {
        self.0.iter_mut().filter_map(|entry| match entry {
            ClosedEntry::Terminal(t) => Some(t),
            _ => None,
        })
    }

    pub(crate) fn refuse(&mut self, input: RefusedInput) {
        self.0.push(ClosedEntry::Refused(Box::new(input)));
    }

    pub(crate) fn refusals(&self) -> impl Iterator<Item = &RefusedInput> {
        self.0.iter().filter_map(|entry| match entry {
            ClosedEntry::Refused(r) => Some(r.as_ref()),
            _ => None,
        })
    }

    pub(crate) fn refusals_mut(&mut self) -> impl Iterator<Item = &mut RefusedInput> {
        self.0.iter_mut().filter_map(|entry| match entry {
            ClosedEntry::Refused(r) => Some(r.as_mut()),
            _ => None,
        })
    }

    pub(crate) fn unkeyed(&self) -> impl Iterator<Item = &UnkeyedAttempt> {
        self.0.iter().filter_map(|entry| match entry {
            ClosedEntry::Unkeyed(u) => Some(u.as_ref()),
            _ => None,
        })
    }

    pub(crate) fn expire(&mut self, now: u64) {
        let recent = |at| now.saturating_sub(at) < 86_400_000;
        self.0.retain(|entry| match entry {
            ClosedEntry::Terminal(t) => t.native_attempt.is_some() || recent(t.settled_at_ms),
            ClosedEntry::Refused(r) => !r.notice.enqueued || recent(r.refused_at_ms),
            ClosedEntry::Unkeyed(_) => true,
        });
    }
}

type PasteDigests = ([u8; 32], [u8; 32], String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayEvidence {
    pub(crate) held: std::collections::BTreeSet<u64>,
    pub(crate) settled: std::collections::BTreeSet<u64>,
    pub(crate) pastes: std::collections::BTreeMap<String, PasteDigests>,
}
