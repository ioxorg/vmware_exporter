//! Triggered alarms and the red/yellow summary exposed as metrics.

use crate::label::NOT_AVAILABLE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlarmStatus {
    Red,
    Yellow,
    Green,
    Gray,
}

impl AlarmStatus {
    /// Parses `overallStatus`; unrecognised values are `Gray`.
    pub fn from_vim(raw: &str) -> Self {
        match raw {
            "red" => Self::Red,
            "yellow" => Self::Yellow,
            "green" => Self::Green,
            _ => Self::Gray,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggeredAlarm {
    pub name: String,
    pub status: AlarmStatus,
}

/// Names of triggered alarms grouped by colour, in input order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlarmSummary {
    red: Vec<String>,
    yellow: Vec<String>,
}

impl AlarmSummary {
    pub fn from_alarms(alarms: &[TriggeredAlarm]) -> Self {
        let mut summary = Self::default();
        for alarm in alarms {
            match alarm.status {
                AlarmStatus::Red => summary.red.push(alarm.name.clone()),
                AlarmStatus::Yellow => summary.yellow.push(alarm.name.clone()),
                AlarmStatus::Green | AlarmStatus::Gray => {}
            }
        }
        summary
    }

    pub fn red_count(&self) -> usize {
        self.red.len()
    }

    pub fn yellow_count(&self) -> usize {
        self.yellow.len()
    }

    /// Comma-joined red alarm names, or `n/a`.
    pub fn red_label(&self) -> String {
        join_or_na(&self.red)
    }

    /// Comma-joined yellow alarm names, or `n/a`.
    pub fn yellow_label(&self) -> String {
        join_or_na(&self.yellow)
    }
}

fn join_or_na(names: &[String]) -> String {
    if names.is_empty() {
        NOT_AVAILABLE.to_owned()
    } else {
        names.join(",")
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn alarm(name: &str, status: AlarmStatus) -> TriggeredAlarm {
        TriggeredAlarm {
            name: name.to_owned(),
            status,
        }
    }

    #[rstest]
    #[case("red", AlarmStatus::Red)]
    #[case("yellow", AlarmStatus::Yellow)]
    #[case("green", AlarmStatus::Green)]
    #[case("gray", AlarmStatus::Gray)]
    #[case("???", AlarmStatus::Gray)]
    fn parses_overall_status(#[case] raw: &str, #[case] status: AlarmStatus) {
        assert_eq!(AlarmStatus::from_vim(raw), status);
    }

    #[test]
    fn groups_by_colour_in_input_order() {
        let s = AlarmSummary::from_alarms(&[
            alarm("a", AlarmStatus::Red),
            alarm("b", AlarmStatus::Yellow),
            alarm("c", AlarmStatus::Red),
            alarm("d", AlarmStatus::Green),
        ]);
        assert_eq!((s.red_count(), s.yellow_count()), (2, 1));
        assert_eq!(s.red_label(), "a,c");
        assert_eq!(s.yellow_label(), "b");
    }

    #[test]
    fn empty_groups_are_not_available() {
        let s = AlarmSummary::from_alarms(&[]);
        assert_eq!((s.red_count(), s.yellow_count()), (0, 0));
        assert_eq!(s.red_label(), "n/a");
        assert_eq!(s.yellow_label(), "n/a");
    }
}
