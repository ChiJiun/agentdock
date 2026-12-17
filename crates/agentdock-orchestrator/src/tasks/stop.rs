//! Repair stop conditions (P8-3 §1, ADR-0002 PRL-3).
//!
//! Pure: the caller records one [`Round`] per failed verification or CI
//! observation and asks whether another repair may start.

use std::collections::BTreeSet;

use agentdock_core::TaskState;

/// One failed round: `phase` is `Verifying` (P8-3a), `Review` (P8-3b) or `Ci` (P8-4);
/// `failing` = the names of the failing checks or the blocking findings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round {
    pub phase: TaskState,
    pub failing: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairStopReason {
    MaxRounds,
    SameFailureTwice,
}

pub fn stop_reason(history: &[Round], max_rounds: u8) -> Option<RepairStopReason> {
    if let [.., previous, latest] = history {
        if previous.phase == latest.phase
            && !latest.failing.is_empty()
            && previous.failing == latest.failing
        {
            return Some(RepairStopReason::SameFailureTwice);
        }
    }
    if history.len() > usize::from(max_rounds) {
        return Some(RepairStopReason::MaxRounds);
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn round(phase: TaskState, failing: &[&str]) -> Round {
        Round {
            phase,
            failing: failing.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn same_failure_twice_stops_before_round_limit() {
        let history = [
            round(TaskState::Ci, &["rust-linux"]),
            round(TaskState::Ci, &["rust-linux"]),
        ];
        assert_eq!(
            stop_reason(&history, 3),
            Some(RepairStopReason::SameFailureTwice)
        );
    }

    #[test]
    fn exceeding_round_limit_stops() {
        let history = [
            round(TaskState::Ci, &["a"]),
            round(TaskState::Ci, &["b"]),
            round(TaskState::Ci, &["c"]),
            round(TaskState::Ci, &["d"]),
        ];
        assert_eq!(stop_reason(&history, 3), Some(RepairStopReason::MaxRounds));
    }

    #[test]
    fn under_limit_continues() {
        let history = [
            round(TaskState::Verifying, &["a"]),
            round(TaskState::Verifying, &["b"]),
        ];
        assert_eq!(stop_reason(&history, 3), None);
        assert_eq!(stop_reason(&[], 3), None);
    }

    #[test]
    fn max_rounds_stops() {
        let history = [
            round(TaskState::Review, &["a"]),
            round(TaskState::Review, &["b"]),
            round(TaskState::Review, &["c"]),
            round(TaskState::Review, &["d"]),
        ];
        assert_eq!(stop_reason(&history, 3), Some(RepairStopReason::MaxRounds));
        // Exactly `max_rounds` rounds still continue.
        assert_eq!(stop_reason(&history[..3], 3), None);
    }

    #[test]
    fn same_failure_twice_stops() {
        let history = [
            round(TaskState::Verifying, &["lint"]),
            round(TaskState::Verifying, &["unit"]),
            round(TaskState::Verifying, &["unit"]),
        ];
        assert_eq!(
            stop_reason(&history, 3),
            Some(RepairStopReason::SameFailureTwice)
        );
    }

    #[test]
    fn same_set_in_different_phase_is_not_repeat() {
        let history = [
            round(TaskState::Verifying, &["x"]),
            round(TaskState::Review, &["x"]),
        ];
        assert_eq!(stop_reason(&history, 3), None);
    }
}
