//! The denial limit of one coding session (P4-5b): how each approval of the session counts and
//! when the count trips. Pure; the caller reads the approvals in request order.

use agentdock_core::payload::approval::Refusal;
use agentdock_core::payload::session::{DenialLimits, DenialTrip};
use agentdock_core::ApprovalState;

pub const DEFAULT_DENIAL_LIMITS: DenialLimits = DenialLimits {
    consecutive: 3,
    total: 20,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Refused,
    Approved,
    Neutral,
}

impl Resolution {
    /// `refusal` is the marker of a request the agent could only be answered `cancelled` for.
    pub fn from_projection(state: ApprovalState, refusal: Option<Refusal>) -> Self {
        match state {
            ApprovalState::Denied | ApprovalState::Expired => Self::Refused,
            ApprovalState::Cancelled => match refusal {
                Some(Refusal::Denied | Refusal::Expired) => Self::Refused,
                None => Self::Neutral,
            },
            ApprovalState::Approved => Self::Approved,
            ApprovalState::Pending | ApprovalState::Invalidated | ApprovalState::Answered => {
                Self::Neutral
            }
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct DenialCount {
    pub consecutive: u64,
    pub total: u64,
}

pub fn count(items: impl IntoIterator<Item = Resolution>) -> DenialCount {
    let mut c = DenialCount::default();
    for item in items {
        match item {
            Resolution::Refused => {
                c.consecutive += 1;
                c.total += 1;
            }
            Resolution::Approved => c.consecutive = 0,
            Resolution::Neutral => {}
        }
    }
    c
}

pub fn tripped(c: DenialCount, limits: &DenialLimits) -> Option<DenialTrip> {
    if c.consecutive >= u64::from(limits.consecutive) {
        Some(DenialTrip::Consecutive)
    } else if c.total >= u64::from(limits.total) {
        Some(DenialTrip::Total)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Resolution::{Approved, Neutral, Refused};

    fn class(state: ApprovalState, refusal: Option<Refusal>) -> Resolution {
        Resolution::from_projection(state, refusal)
    }

    #[test]
    fn every_state_has_a_class() {
        use ApprovalState as S;
        let refusals = [None, Some(Refusal::Denied), Some(Refusal::Expired)];
        let mut seen = 0;
        for &state in S::ALL {
            for refusal in refusals {
                let want = match (state, refusal) {
                    (S::Denied | S::Expired, _) | (S::Cancelled, Some(_)) => Refused,
                    (S::Approved, _) => Approved,
                    (S::Cancelled, None) | (S::Pending | S::Invalidated | S::Answered, _) => {
                        Neutral
                    }
                };
                assert_eq!(class(state, refusal), want, "{state:?} {refusal:?}");
                seen += 1;
            }
        }
        assert_eq!(seen, 21);
    }

    #[test]
    fn approved_resets_consecutive_not_total() {
        assert_eq!(
            count([Refused, Refused, Approved]),
            DenialCount {
                consecutive: 0,
                total: 2
            }
        );
        assert_eq!(
            count([Refused, Refused, Approved, Refused]),
            DenialCount {
                consecutive: 1,
                total: 3
            }
        );
        assert_eq!(count([]), DenialCount::default());
    }

    #[test]
    fn plain_cancelled_and_invalidated_change_nothing() {
        let plain = [
            class(ApprovalState::Cancelled, None),
            class(ApprovalState::Invalidated, None),
            class(ApprovalState::Answered, None),
            class(ApprovalState::Pending, None),
        ];
        assert_eq!(plain, [Neutral; 4]);
        let mut items = vec![Refused, Refused];
        items.extend(plain);
        items.push(Refused);
        assert_eq!(
            count(items),
            DenialCount {
                consecutive: 3,
                total: 3
            }
        );
    }

    #[test]
    fn refusal_marker_counts() {
        let denied = class(ApprovalState::Cancelled, Some(Refusal::Denied));
        let expired = class(ApprovalState::Cancelled, Some(Refusal::Expired));
        assert_eq!(
            count([denied, expired]),
            DenialCount {
                consecutive: 2,
                total: 2
            }
        );
    }

    #[test]
    fn trips_exactly_at_the_limit() {
        let limits = DEFAULT_DENIAL_LIMITS;
        assert_eq!((limits.consecutive, limits.total), (3, 20));
        let at = |consecutive, total| tripped(DenialCount { consecutive, total }, &limits);
        assert_eq!(at(0, 0), None);
        assert_eq!(at(2, 2), None);
        assert_eq!(at(3, 3), Some(DenialTrip::Consecutive));
        assert_eq!(at(4, 4), Some(DenialTrip::Consecutive));
        assert_eq!(at(2, 19), None);
        assert_eq!(at(0, 20), Some(DenialTrip::Total));
        assert_eq!(at(1, 21), Some(DenialTrip::Total));
        assert_eq!(tripped(count([Refused; 2]), &limits), None);
        assert_eq!(
            tripped(count([Refused; 3]), &limits),
            Some(DenialTrip::Consecutive)
        );
        // 19 refusals, never three in a row, then one more.
        let mut spread: Vec<Resolution> = Vec::new();
        for i in 0..19 {
            spread.push(Refused);
            if i % 2 == 1 {
                spread.push(Approved);
            }
        }
        assert_eq!(tripped(count(spread.clone()), &limits), None);
        spread.push(Approved);
        spread.push(Refused);
        assert_eq!(tripped(count(spread), &limits), Some(DenialTrip::Total));
    }

    #[test]
    fn consecutive_wins_when_both() {
        let both = DenialCount {
            consecutive: 3,
            total: 20,
        };
        assert_eq!(
            tripped(both, &DEFAULT_DENIAL_LIMITS),
            Some(DenialTrip::Consecutive)
        );
    }
}
