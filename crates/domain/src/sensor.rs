//! Host hardware sensors: typed readings instead of upstream's stringly-typed parsing.

/// Health of one sensor; the gauge code follows the upstream contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorStatus {
    Red,
    Yellow,
    Green,
    Unknown,
}

impl SensorStatus {
    /// Parses `healthState.key` / `status.key` case-insensitively; unknown values map to `Unknown`.
    pub fn from_key(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "red" => Self::Red,
            "yellow" => Self::Yellow,
            "green" => Self::Green,
            _ => Self::Unknown,
        }
    }

    /// 0=red, 1=yellow, 2=green, 3=unknown.
    pub fn code(self) -> f64 {
        match self {
            Self::Red => 0.0,
            Self::Yellow => 1.0,
            Self::Green => 2.0,
            Self::Unknown => 3.0,
        }
    }
}

/// Which gauge a numeric sensor feeds, derived from `baseUnits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorUnit {
    Rpm,
    DegreesC,
    Volts,
    Amps,
    Watts,
    RedundancyDiscrete,
    Other,
}

impl SensorUnit {
    pub fn from_base_units(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "rpm" => Self::Rpm,
            "degrees c" => Self::DegreesC,
            "volts" => Self::Volts,
            "amps" => Self::Amps,
            "watts" => Self::Watts,
            "redundancy-discrete" => Self::RedundancyDiscrete,
            _ => Self::Other,
        }
    }
}

/// Numeric part of a sensor reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumericReading {
    pub value: i64,
    /// Power of ten the reading must be multiplied by.
    pub unit_modifier: i32,
    pub unit: SensorUnit,
}

impl NumericReading {
    /// `value * 10^unit_modifier`; negative exponents divide so `7 * 10^-1` is exactly `0.7`.
    pub fn scaled(&self) -> f64 {
        let value = self.value as f64;
        if self.unit_modifier < 0 {
            value / 10f64.powi(-self.unit_modifier)
        } else {
            value * 10f64.powi(self.unit_modifier)
        }
    }

    /// Value exported as the gauge: redundancy is never scaled, everything else is.
    pub fn gauge_value(&self) -> f64 {
        if self.unit == SensorUnit::RedundancyDiscrete {
            self.value as f64
        } else {
            self.scaled()
        }
    }
}

/// One sensor of a host. CPU/memory hardware-status elements have no numeric reading and type `n/a`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensorReading {
    pub name: String,
    pub kind: String,
    pub status: SensorStatus,
    pub reading: Option<NumericReading>,
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("red", SensorStatus::Red, 0.0)]
    #[case("Yellow", SensorStatus::Yellow, 1.0)]
    #[case("GREEN", SensorStatus::Green, 2.0)]
    #[case("unknown", SensorStatus::Unknown, 3.0)]
    #[case("weird", SensorStatus::Unknown, 3.0)]
    fn status_parses_case_insensitively_with_code(
        #[case] raw: &str,
        #[case] status: SensorStatus,
        #[case] code: f64,
    ) {
        assert_eq!(SensorStatus::from_key(raw), status);
        assert_eq!(status.code(), code);
    }

    #[rstest]
    #[case("rpm", SensorUnit::Rpm)]
    #[case("Degrees C", SensorUnit::DegreesC)]
    #[case("volts", SensorUnit::Volts)]
    #[case("amps", SensorUnit::Amps)]
    #[case("watts", SensorUnit::Watts)]
    #[case("redundancy-discrete", SensorUnit::RedundancyDiscrete)]
    #[case("lux", SensorUnit::Other)]
    fn unit_parses_base_units(#[case] raw: &str, #[case] unit: SensorUnit) {
        assert_eq!(SensorUnit::from_base_units(raw), unit);
    }

    fn reading(value: i64, unit_modifier: i32, unit: SensorUnit) -> NumericReading {
        NumericReading {
            value,
            unit_modifier,
            unit,
        }
    }

    #[test]
    fn scales_by_positive_exponent() {
        assert_eq!(reading(2, 3, SensorUnit::Volts).scaled(), 2000.0);
    }

    #[test]
    fn scales_by_negative_exponent_without_float_noise() {
        assert_eq!(reading(7, -1, SensorUnit::Amps).scaled(), 0.7);
    }

    #[test]
    fn zero_modifier_keeps_value() {
        assert_eq!(reading(8217, 0, SensorUnit::Rpm).scaled(), 8217.0);
    }

    #[test]
    fn redundancy_gauge_ignores_modifier() {
        assert_eq!(
            reading(1, 2, SensorUnit::RedundancyDiscrete).gauge_value(),
            1.0
        );
    }

    #[test]
    fn non_redundancy_gauge_is_scaled() {
        assert_eq!(reading(29, 0, SensorUnit::DegreesC).gauge_value(), 29.0);
        assert_eq!(reading(2, -1, SensorUnit::Amps).gauge_value(), 0.2);
    }

    proptest! {
        #[test]
        fn negative_exponent_equals_division(v in -1_000_000i64..1_000_000, m in 1i32..9) {
            let r = reading(v, -m, SensorUnit::Volts);
            prop_assert_eq!(r.scaled(), v as f64 / 10f64.powi(m));
        }

        #[test]
        fn non_negative_exponent_equals_multiplication(v in -1_000_000i64..1_000_000, m in 0i32..9) {
            let r = reading(v, m, SensorUnit::Volts);
            prop_assert_eq!(r.scaled(), v as f64 * 10f64.powi(m));
        }
    }
}
