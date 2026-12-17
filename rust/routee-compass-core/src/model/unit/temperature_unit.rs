use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uom::si::f64::ThermodynamicTemperature;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Copy, Hash, PartialOrd, Default)]
#[serde(rename_all = "snake_case")]
pub enum TemperatureUnit {
    #[serde(alias = "degrees_fahrenheit")]
    Fahrenheit,
    #[serde(alias = "degrees_celsius")]
    Celsius,
    #[default]
    Kelvin,
}

impl TemperatureUnit {
    pub fn to_uom(&self, value: f64) -> ThermodynamicTemperature {
        use TemperatureUnit as G;
        match self {
            G::Fahrenheit => ThermodynamicTemperature::new::<
                uom::si::thermodynamic_temperature::degree_fahrenheit,
            >(value),
            G::Celsius => ThermodynamicTemperature::new::<
                uom::si::thermodynamic_temperature::degree_celsius,
            >(value),
            G::Kelvin => {
                ThermodynamicTemperature::new::<uom::si::thermodynamic_temperature::kelvin>(value)
            }
        }
    }
    pub fn from_uom(&self, value: ThermodynamicTemperature) -> f64 {
        use TemperatureUnit as G;
        match self {
            G::Fahrenheit => value.get::<uom::si::thermodynamic_temperature::degree_fahrenheit>(),
            G::Celsius => value.get::<uom::si::thermodynamic_temperature::degree_celsius>(),
            G::Kelvin => value.get::<uom::si::thermodynamic_temperature::kelvin>(),
        }
    }
}

impl std::fmt::Display for TemperatureUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = serde_json::to_string(self)
            .map_err(|_| std::fmt::Error)?
            .replace('\"', "");
        write!(f, "{s}")
    }
}

impl FromStr for TemperatureUnit {
    type Err = serde_json::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        crate::util::serde::serde_ops::string_deserialize(s)
    }
}

#[cfg(test)]
mod tests {
    use super::TemperatureUnit;
    use std::str::FromStr;

    #[test]
    fn test_from_str_accepts_degrees_prefix() {
        for (input, expected) in [
            ("fahrenheit", TemperatureUnit::Fahrenheit),
            ("degrees_fahrenheit", TemperatureUnit::Fahrenheit),
            ("celsius", TemperatureUnit::Celsius),
            ("degrees_celsius", TemperatureUnit::Celsius),
        ] {
            assert_eq!(TemperatureUnit::from_str(input).unwrap(), expected);
        }
        assert_eq!(TemperatureUnit::Fahrenheit.to_string(), "fahrenheit");
    }
}
