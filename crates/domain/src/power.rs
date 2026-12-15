//! Power state of VMs and hosts.

/// `runtime.powerState` as reported by vSphere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerState {
    PoweredOn,
    PoweredOff,
    Suspended,
    Unknown,
}

impl PowerState {
    /// Parses the vSphere enum value; anything unrecognised is [`PowerState::Unknown`].
    pub fn from_vim(raw: &str) -> Self {
        match raw {
            "poweredOn" => Self::PoweredOn,
            "poweredOff" => Self::PoweredOff,
            "suspended" => Self::Suspended,
            _ => Self::Unknown,
        }
    }

    pub fn is_on(self) -> bool {
        self == Self::PoweredOn
    }

    /// Gauge value: 1 when powered on, 0 otherwise.
    pub fn gauge(self) -> f64 {
        if self.is_on() { 1.0 } else { 0.0 }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("poweredOn", PowerState::PoweredOn, 1.0)]
    #[case("poweredOff", PowerState::PoweredOff, 0.0)]
    #[case("suspended", PowerState::Suspended, 0.0)]
    #[case("standBy", PowerState::Unknown, 0.0)]
    fn parses_and_maps_to_gauge(#[case] raw: &str, #[case] state: PowerState, #[case] gauge: f64) {
        assert_eq!(PowerState::from_vim(raw), state);
        assert_eq!(state.gauge(), gauge);
        assert_eq!(state.is_on(), gauge.to_bits() == 1.0f64.to_bits());
    }
}
