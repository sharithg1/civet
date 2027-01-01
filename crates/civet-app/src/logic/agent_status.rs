//! lib/agent-status.ts: the daemon's `AgentStatus` onto the indicator
//! vocabulary (ported from Orca's StatusIndicator / AgentStateDot).

use civet_proto::AgentStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicatorStatus {
    Working,
    Permission,
    Done,
    Active,
    Inactive,
}

pub fn indicator_for(status: AgentStatus) -> IndicatorStatus {
    match status {
        AgentStatus::Running => IndicatorStatus::Working,
        // A failed chat waits for the user as a prompt does.
        AgentStatus::NeedsInput | AgentStatus::Failed => IndicatorStatus::Permission,
        AgentStatus::Done => IndicatorStatus::Done,
        AgentStatus::Idle => IndicatorStatus::Active,
        AgentStatus::Unknown => IndicatorStatus::Inactive,
    }
}

fn priority(s: AgentStatus) -> u8 {
    match s {
        AgentStatus::NeedsInput => 5,
        AgentStatus::Failed => 4,
        AgentStatus::Running => 3,
        AgentStatus::Done => 2,
        AgentStatus::Idle => 1,
        AgentStatus::Unknown => 0,
    }
}

/// Worktree badge: the most attention-worthy status among its panes.
pub fn aggregate_status(statuses: impl IntoIterator<Item = AgentStatus>) -> AgentStatus {
    statuses.into_iter().fold(AgentStatus::Unknown, |best, s| {
        if priority(s) > priority(best) {
            s
        } else {
            best
        }
    })
}

pub fn status_label(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Running => "Running",
        AgentStatus::NeedsInput => "Needs input",
        AgentStatus::Done => "Done",
        AgentStatus::Failed => "Failed",
        AgentStatus::Idle => "Idle",
        AgentStatus::Unknown => "No agent activity",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AgentStatus::*;

    #[test]
    fn aggregates_by_attention_priority() {
        assert_eq!(aggregate_status([]), Unknown);
        assert_eq!(aggregate_status([Done, Running]), Running);
        assert_eq!(aggregate_status([Running, NeedsInput]), NeedsInput);
        assert_eq!(aggregate_status([Idle, Done]), Done);
    }

    #[test]
    fn maps_to_the_orca_indicator_vocabulary() {
        assert_eq!(indicator_for(Running), IndicatorStatus::Working);
        assert_eq!(indicator_for(NeedsInput), IndicatorStatus::Permission);
        assert_eq!(indicator_for(Done), IndicatorStatus::Done);
        assert_eq!(indicator_for(Unknown), IndicatorStatus::Inactive);
        assert_eq!(status_label(NeedsInput), "Needs input");
    }
}
