#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    IntegrityUnproved,
    IsolatedItem,
    Transient(RetryBudget),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryBudget {
    Attempts { used: u32, cap: u32 },
    Time { elapsed: Duration, cap: Duration },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Halt,
    SkipAndWarn,
    RetryWithCap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alarm {
    IntegrityUnproved,
    IsolatedItemSkipped,
    RetryCapReached,
}

pub fn resolve(failure: Failure, alarm: impl FnOnce(Alarm)) -> Disposition {
    let (disposition, reason) = match failure {
        Failure::IntegrityUnproved => (Disposition::Halt, Alarm::IntegrityUnproved),
        Failure::IsolatedItem => (Disposition::SkipAndWarn, Alarm::IsolatedItemSkipped),
        Failure::Transient(RetryBudget::Attempts { used, cap }) if used < cap => {
            return Disposition::RetryWithCap;
        }
        Failure::Transient(RetryBudget::Time { elapsed, cap }) if elapsed < cap => {
            return Disposition::RetryWithCap;
        }
        Failure::Transient(_) => (Disposition::Halt, Alarm::RetryCapReached),
    };
    alarm(reason);
    disposition
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_and_ambiguous_delivery_stop_with_alarm_not_skip() {
        let mut alarms = Vec::new();
        assert_eq!(
            resolve(Failure::IntegrityUnproved, |alarm| alarms.push(alarm)),
            Disposition::Halt
        );
        assert_eq!(alarms, [Alarm::IntegrityUnproved]);
        assert_eq!(
            resolve(Failure::IsolatedItem, |alarm| alarms.push(alarm)),
            Disposition::SkipAndWarn
        );
        assert_eq!(
            alarms,
            [Alarm::IntegrityUnproved, Alarm::IsolatedItemSkipped]
        );
    }

    #[test]
    fn time_and_attempt_caps_have_the_same_inclusive_alarm_edge() {
        let mut alarms = Vec::new();
        for (budget, expected) in [
            (
                RetryBudget::Attempts { used: 4, cap: 5 },
                Disposition::RetryWithCap,
            ),
            (RetryBudget::Attempts { used: 5, cap: 5 }, Disposition::Halt),
            (
                RetryBudget::Time {
                    elapsed: Duration::from_secs(29),
                    cap: Duration::from_secs(30),
                },
                Disposition::RetryWithCap,
            ),
            (
                RetryBudget::Time {
                    elapsed: Duration::from_secs(30),
                    cap: Duration::from_secs(30),
                },
                Disposition::Halt,
            ),
        ] {
            assert_eq!(
                resolve(Failure::Transient(budget), |alarm| alarms.push(alarm)),
                expected
            );
        }
        assert_eq!(alarms, [Alarm::RetryCapReached, Alarm::RetryCapReached]);
    }
}
