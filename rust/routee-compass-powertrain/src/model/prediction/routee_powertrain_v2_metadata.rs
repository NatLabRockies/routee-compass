use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::model::fieldname;
use routee_compass_core::model::state::InputFeature;
use routee_compass_core::model::unit::{
    DistanceUnit, RatioUnit, SpeedUnit, TemperatureUnit, TimeUnit,
};
/// The minimal set of metadata needed from routee-powertrain v2 to
/// integrate with Compass's prediction models.
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Vehicle {
    /// not known for every vehicle, such as the generic heavy duty vehicles
    #[serde(default)]
    pub mass_lbs: Option<f64>,
    pub powertrain_type: PowertrainType,
    /// energy between the highest and lowest allowed state of charge. only set for BEVs and PHEVs.
    #[serde(default)]
    pub usable_battery_capacity_kwh: Option<f64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Contract {
    pub feature_set: Vec<Feature>,
    pub target: Vec<Feature>,
    pub distance: Feature,
    #[serde(default)]
    pub predict_method: PredictMethod,
    pub real_world_adjustment_factor: f64,
}

/// what the estimator predicts for a link
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PredictMethod {
    /// energy per unit of distance
    #[default]
    Rate,
    /// total energy over the link
    Raw,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Estimator {
    pub model_file: String,
    pub estimator_type: EstimatorType,
    pub input_spec: InputSpec,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InputSpec {
    pub lookback: i32,
    pub pad_strategy: PadStrategy,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadStrategy {
    Zero,
    RepeatFirst,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Feature {
    pub name: String,
    pub units: String,
    pub dtype: String,
    /// the physical quantity this feature carries. feature names are free-form, so this
    /// decides which Compass state variable to use. untagged features are matched by name.
    #[serde(default, rename = "type")]
    pub feature_type: Option<FeatureType>,
    pub constraints: Constraints,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureType {
    Speed,
    Grade,
    Distance,
    Time,
    Temperature,
    Mass,
    TurnAngle,
    Custom,
}

impl FeatureType {
    /// finds the feature type of an untagged feature from its name
    fn from_name(name: &str) -> Self {
        let name_lower = name.to_lowercase();
        if name_lower.contains("distance") {
            Self::Distance
        } else if name_lower.contains("speed_mph") {
            Self::Speed
        } else if name_lower.contains("time") {
            Self::Time
        } else if name_lower.contains("grade_percent") {
            Self::Grade
        } else if name_lower.contains("ambient_temp_f") {
            Self::Temperature
        } else {
            Self::Custom
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Constraints {
    pub lower: Option<f64>,
    pub upper: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PowertrainType {
    Undefined,   // from "UNDEFINED"
    Ice,         // from "ICE"
    Hev,         // from "HEV"
    Bev,         // from "BEV"
    PhevEvMode,  // from "PHEV_EV_MODE"
    PhevHevMode, // from "PHEV_HEV_MODE"
    HeavyDuty,   // from "HEAVY_DUTY"
    Phev,        // from "PHEV", a whole plug-in hybrid
}

/// the models that together describe one vehicle. the library has a composite entry for a vehicle
/// that needs a separate model for each state it can be in. the entry's `metadata.json` has this in
/// place of an estimator. each variant is one `type` of entry that Compass can combine.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "models", rename_all = "snake_case")]
pub enum Composite {
    /// a plug-in hybrid, which switches models when its battery is empty
    Phev {
        charge_depleting: ModelReference,
        charge_sustaining: ModelReference,
    },
}

impl Composite {
    /// the models that this composite entry points to
    pub fn model_references(&self) -> Vec<&ModelReference> {
        match self {
            Composite::Phev {
                charge_depleting,
                charge_sustaining,
            } => vec![charge_depleting, charge_sustaining],
        }
    }
}

/// points to a model in the same library
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelReference {
    pub model_key: String,
    pub version: u64,
    #[serde(default)]
    pub model_digest: Option<String>,
}

impl ModelReference {
    /// the model's `metadata.json`, relative to the library directory that contains `<make>/...`
    pub fn metadata_path(&self) -> PathBuf {
        Path::new(&self.model_key)
            .join(format!("v{}", self.version))
            .join("metadata.json")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EstimatorType {
    // ONNX PowertrainV2 models are supported
    ONNXEstimator,
    // If this variant is deserialized, error out. cannot support stochastic models yet.
    NGBoostEstimator,
}

/// Attempt to convert a `Feature` from the routee-powertrain v2 metadata
/// into an `InputFeature` used by Compass's prediction models.
impl TryFrom<&Feature> for InputFeature {
    type Error = String;

    fn try_from(value: &Feature) -> Result<Self, Self::Error> {
        let feature_type = value
            .feature_type
            .unwrap_or_else(|| FeatureType::from_name(&value.name));

        match feature_type {
            FeatureType::Distance => Ok(InputFeature::Distance {
                name: fieldname::EDGE_DISTANCE.to_string(),
                unit: Some(DistanceUnit::from_str(&value.units)?),
            }),
            FeatureType::Speed => Ok(InputFeature::Speed {
                name: fieldname::EDGE_SPEED.to_string(),
                unit: Some(SpeedUnit::from_str(&value.units)?),
            }),
            FeatureType::Time => Ok(InputFeature::Time {
                name: fieldname::EDGE_TIME.to_string(),
                unit: Some(TimeUnit::from_str(&value.units)?),
            }),
            FeatureType::Grade => Ok(InputFeature::Ratio {
                name: fieldname::EDGE_GRADE.to_string(),
                unit: Some(RatioUnit::from_str(&value.units).map_err(|e| e.to_string())?),
            }),
            FeatureType::Temperature => Ok(InputFeature::Temperature {
                name: fieldname::AMBIENT_TEMPERATURE.to_string(),
                unit: Some(TemperatureUnit::from_str(&value.units).map_err(|e| e.to_string())?),
            }),
            // Compass has no state variable for these, so a custom traversal model must
            // provide one with the same name.
            FeatureType::Mass | FeatureType::TurnAngle | FeatureType::Custom => {
                Ok(InputFeature::Custom {
                    name: value.name.to_lowercase(),
                    unit: value.units.to_string(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input_feature(name: &str, units: &str, feature_type: Option<&str>) -> InputFeature {
        let feature: Feature = serde_json::from_value(json!({
            "name": name,
            "units": units,
            "dtype": "float32",
            "type": feature_type,
            "constraints": { "lower": null, "upper": null },
        }))
        .unwrap();
        InputFeature::try_from(&feature).unwrap()
    }

    #[test]
    fn test_feature_type_decides_the_state_variable() {
        // these names do not match any name that Compass recognizes
        let speed = input_feature("link_speed", "mph", Some("speed"));
        assert_eq!(speed, input_feature("speed_mph", "mph", None));
        assert_eq!(speed.name(), fieldname::EDGE_SPEED);

        let grade = input_feature("grade_dec", "decimal", Some("grade"));
        assert_eq!(
            grade,
            InputFeature::Ratio {
                name: fieldname::EDGE_GRADE.to_string(),
                unit: Some(RatioUnit::Decimal),
            }
        );

        let temperature = input_feature("cabin", "degrees_fahrenheit", Some("temperature"));
        assert_eq!(
            temperature,
            InputFeature::Temperature {
                name: fieldname::AMBIENT_TEMPERATURE.to_string(),
                unit: Some(TemperatureUnit::Fahrenheit),
            }
        );
    }

    #[test]
    fn test_features_without_a_state_variable_are_custom() {
        for (name, units, feature_type) in [
            ("mass_lbs", "pounds", "mass"),
            ("turn_angle", "degrees", "turn_angle"),
            ("road_class", "category", "custom"),
        ] {
            let expected = InputFeature::Custom {
                name: name.to_string(),
                unit: units.to_string(),
            };
            assert_eq!(input_feature(name, units, Some(feature_type)), expected);
            assert_eq!(input_feature(name, units, None), expected);
        }
    }
}
