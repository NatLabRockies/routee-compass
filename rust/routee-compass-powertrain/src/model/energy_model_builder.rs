use crate::model::energy_model_service::{EnergyModelService, MODEL_KEY};
use crate::model::model_identifier::ModelIdentifier;
use crate::model::phev_energy_model::PhevEnergyModelConfig;
use crate::model::prediction::routee_powertrain_v2_metadata::{
    Composite, ModelReference, PowertrainType,
};
use crate::model::prediction::PredictionModelConfig;
use crate::model::BevEnergyModel;
use crate::model::IceEnergyModel;
use crate::model::PhevEnergyModel;
use config::Config;
use routee_compass_core::config::ops::strip_type_from_config;
use routee_compass_core::config::ConfigJsonExtensions;
use routee_compass_core::model::traversal::{
    TraversalModelBuilder, TraversalModelError, TraversalModelService,
};
use routee_compass_core::model::unit::{EnergyRateUnit, EnergyUnit};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

/// the field that the metadata of a composite entry has in place of an estimator
const COMPOSITE: &str = "composite";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct EnergyModelBuilderConfig {
    /// vehicle model files. these can be `metadata.json` files from the RouteE Powertrain V2 model
    /// library. for a PHEV, list the file of its composite entry, such as
    /// `chevrolet/volt_phev/2016/rf_c3326385/v1/metadata.json`. it names the models of both
    /// operating modes, which must be in the same library directory.
    pub vehicle_input_files: Vec<String>,
    pub include_trip_energy: Option<bool>,
}

pub struct EnergyModelBuilder {}

impl TraversalModelBuilder for EnergyModelBuilder {
    fn build(
        &self,
        params: &serde_json::Value,
    ) -> Result<Arc<dyn TraversalModelService>, TraversalModelError> {
        let config: EnergyModelBuilderConfig =
            serde_json::from_value(params.clone()).map_err(|e| {
                TraversalModelError::BuildError(format!(
                    "failure reading energy traversal model configuration: {e}"
                ))
            })?;

        // read all vehicle configurations from files
        let mut vehicle_library: HashMap<ModelIdentifier, Arc<dyn TraversalModelService>> =
            HashMap::new();
        for vehicle_file in &config.vehicle_input_files {
            let mut vehicle_json = read_vehicle_file(Path::new(vehicle_file))?;

            // inject include_trip_energy if specified at the model level
            if let Some(include_trip_energy) = config.include_trip_energy {
                vehicle_json["include_trip_energy"] = serde_json::Value::Bool(include_trip_energy);
            }

            let model_identifier = read_model_identifier(&vehicle_json, vehicle_file)?;

            if let Some(composite) = vehicle_json.get(COMPOSITE) {
                let service = build_composite(
                    model_identifier.to_string(),
                    composite,
                    vehicle_file,
                    config.include_trip_energy,
                )?;
                vehicle_library.insert(model_identifier, service);
                continue;
            }

            let (vehicle_json_stripped, vehicle_type) = match vehicle_json.get("type") {
                Some(_) => strip_type_from_config(&vehicle_json)
                    .map_err(|e| TraversalModelError::BuildError(e.to_string()))?,
                None => {
                    let vehicle_type = infer_vehicle_type(&vehicle_json, vehicle_file)?;
                    (vehicle_json, vehicle_type)
                }
            };

            let service: Arc<dyn TraversalModelService> = match vehicle_type.as_str() {
                "ice" => Arc::new(IceEnergyModel::try_from(&vehicle_json_stripped)?),
                "bev" => Arc::new(BevEnergyModel::try_from(&vehicle_json_stripped)?),
                "phev" => Arc::new(PhevEnergyModel::try_from(&vehicle_json_stripped)?),
                _ => {
                    return Err(TraversalModelError::BuildError(format!(
                        "unknown vehicle model type in '{}': {}",
                        vehicle_file, vehicle_type
                    )));
                }
            };

            vehicle_library.insert(model_identifier, service);
        }

        let service = EnergyModelService::new(vehicle_library)?;

        Ok(Arc::new(service))
    }
}

/// reads a vehicle config file and resolves the file paths in it
fn read_vehicle_file(vehicle_file: &Path) -> Result<serde_json::Value, TraversalModelError> {
    let file = vehicle_file.display();
    let mut vehicle_json = Config::builder()
        .add_source(config::File::from(vehicle_file))
        .build()
        .map_err(|e| {
            TraversalModelError::BuildError(format!(
                "failed to read vehicle config file '{file}': {e}"
            ))
        })?
        .try_deserialize::<serde_json::Value>()
        .map_err(|e| {
            TraversalModelError::BuildError(format!(
                "failed to parse vehicle config file '{file}': {e}"
            ))
        })?
        .normalize_file_paths(vehicle_file, None)
        .map_err(|e| {
            TraversalModelError::BuildError(format!(
                "failed to normalize file paths in vehicle config file '{file}': {e}"
            ))
        })?;
    resolve_estimator_model_file(&mut vehicle_json, vehicle_file)?;
    Ok(vehicle_json)
}

/// builds the vehicle that a composite entry describes, from the models that it points to
fn build_composite(
    model_key: String,
    composite: &serde_json::Value,
    composite_file: &str,
    include_trip_energy: Option<bool>,
) -> Result<Arc<dyn TraversalModelService>, TraversalModelError> {
    let composite: Composite = serde_json::from_value(composite.clone()).map_err(|e| {
        TraversalModelError::BuildError(format!(
            "cannot use '{COMPOSITE}' in vehicle config file '{composite_file}': {e}"
        ))
    })?;
    match composite {
        Composite::Phev {
            charge_depleting,
            charge_sustaining,
        } => {
            let read = |reference, powertrain_type| {
                read_referenced_model(reference, powertrain_type, composite_file)
            };
            let phev_config = PhevEnergyModelConfig {
                model_key,
                charge_depleting: read(&charge_depleting, PowertrainType::PhevEvMode)?,
                charge_sustaining: read(&charge_sustaining, PowertrainType::PhevHevMode)?,
                include_trip_energy,
            };
            Ok(Arc::new(PhevEnergyModel::try_from(&phev_config)?))
        }
    }
}

/// reads a model that a composite entry points to, and checks that it is the expected one
fn read_referenced_model(
    reference: &ModelReference,
    powertrain_type: PowertrainType,
    composite_file: &str,
) -> Result<PredictionModelConfig, TraversalModelError> {
    let error = |message: String| {
        TraversalModelError::BuildError(format!(
            "vehicle config file '{composite_file}' uses model '{}', but {message}",
            reference.model_key
        ))
    };

    // the entry is at `<library>/<make>/<vehicle_slug>/<year>/<config_slug>/v<N>/metadata.json`
    let composite_path = std::path::absolute(composite_file).map_err(|e| error(e.to_string()))?;
    let library = composite_path
        .ancestors()
        .nth(6)
        .ok_or_else(|| error(String::from("the config file is not in a model library")))?;
    let path = library.join(reference.metadata_path());
    if !path.is_file() {
        return Err(error(format!("there is no file '{}'", path.display())));
    }

    let model_json = read_vehicle_file(&path)?;
    let digest = model_json.get("model_digest").and_then(|d| d.as_str());
    if let (Some(expected), Some(found)) = (reference.model_digest.as_deref(), digest) {
        if expected != found {
            return Err(error(format!(
                "that model has changed: expected digest '{expected}', found '{found}'"
            )));
        }
    }
    let model: PredictionModelConfig = serde_json::from_value(model_json)
        .map_err(|e| error(format!("'{}' cannot be read: {e}", path.display())))?;
    if model.vehicle.powertrain_type != powertrain_type {
        return Err(error(format!(
            "its powertrain type is {:?} instead of {powertrain_type:?}",
            model.vehicle.powertrain_type
        )));
    }
    Ok(model)
}

/// reads the vehicle's [`ModelIdentifier`] from the RouteE Powertrain V2 `model_key` field.
fn read_model_identifier(
    vehicle_json: &serde_json::Value,
    vehicle_file: &str,
) -> Result<ModelIdentifier, TraversalModelError> {
    let value = vehicle_json.get(MODEL_KEY).ok_or_else(|| {
        let hint = if vehicle_json.get("name").is_some() {
            format!(
                " (vehicle 'name' was replaced by '{MODEL_KEY}'; RouteE Powertrain V2 metadata.json files provide it)"
            )
        } else {
            String::new()
        };
        TraversalModelError::BuildError(format!(
            "vehicle model missing '{MODEL_KEY}' field in '{vehicle_file}'{hint}"
        ))
    })?;
    serde_json::from_value(value.clone()).map_err(|e| {
        TraversalModelError::BuildError(format!(
            "Could not build ModelIdentifier from '{MODEL_KEY}' field in vehicle config file '{vehicle_file}': {e}"
        ))
    })
}

fn read_powertrain_type(
    vehicle_json: &serde_json::Value,
    vehicle_file: &str,
) -> Result<PowertrainType, TraversalModelError> {
    let powertrain_type_json = vehicle_json
        .get("vehicle")
        .and_then(|vehicle| vehicle.get("powertrain_type"))
        .ok_or_else(|| {
            TraversalModelError::BuildError(format!(
                "vehicle config file '{vehicle_file}' must have either a 'type' field or a 'vehicle.powertrain_type' field"
            ))
        })?;
    serde_json::from_value(powertrain_type_json.clone()).map_err(|e| {
        TraversalModelError::BuildError(format!(
            "invalid 'vehicle.powertrain_type' in vehicle config file '{vehicle_file}': {e}"
        ))
    })
}

/// RouteE Powertrain V2 metadata has no Compass `type` field, so the vehicle model type
/// is inferred from `vehicle.powertrain_type`.
fn infer_vehicle_type(
    vehicle_json: &serde_json::Value,
    vehicle_file: &str,
) -> Result<String, TraversalModelError> {
    match read_powertrain_type(vehicle_json, vehicle_file)? {
        PowertrainType::Ice | PowertrainType::Hev => Ok(String::from("ice")),
        PowertrainType::Bev => Ok(String::from("bev")),
        PowertrainType::PhevEvMode | PowertrainType::PhevHevMode => Err(TraversalModelError::BuildError(format!(
            "vehicle config file '{vehicle_file}' describes one operating mode of a PHEV; list the file of the whole vehicle instead, whose model key leaves out the mode"
        ))),
        PowertrainType::Phev => Err(TraversalModelError::BuildError(format!(
            "vehicle config file '{vehicle_file}' is a single model for a whole PHEV, which is not supported; use a composite entry with one model for each operating mode"
        ))),
        PowertrainType::HeavyDuty => infer_vehicle_type_from_energy(vehicle_json, vehicle_file),
        PowertrainType::Undefined => Err(TraversalModelError::BuildError(format!(
            "unsupported 'vehicle.powertrain_type' \"UNDEFINED\" in vehicle config file '{vehicle_file}'; add a 'type' field to select a vehicle model"
        ))),
    }
}

/// `HEAVY_DUTY` does not say how the vehicle is powered, so the vehicle model type is inferred
/// from the energy that the model predicts.
fn infer_vehicle_type_from_energy(
    vehicle_json: &serde_json::Value,
    vehicle_file: &str,
) -> Result<String, TraversalModelError> {
    let units = |pointer: &str| {
        vehicle_json
            .pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                TraversalModelError::BuildError(format!(
                    "vehicle config file '{vehicle_file}' is missing '{pointer}'"
                ))
            })
    };
    let energy_rate = format!(
        "{}/{}",
        units("/contract/target/0/units")?,
        units("/contract/distance/units")?
    );
    let energy_rate_unit = EnergyRateUnit::from_str(&energy_rate).map_err(|e| {
        TraversalModelError::BuildError(format!("in vehicle config file '{vehicle_file}': {e}"))
    })?;
    match energy_rate_unit.associated_energy_unit() {
        EnergyUnit::KilowattHours => Ok(String::from("bev")),
        _ => Ok(String::from("ice")),
    }
}

/// resolves each relative `estimator.model_file` path against the vehicle config file's
/// directory, since RouteE Powertrain V2 metadata stores the model file name relative to itself.
fn resolve_estimator_model_file(
    vehicle_json: &mut serde_json::Value,
    vehicle_file: &Path,
) -> Result<(), TraversalModelError> {
    match vehicle_json {
        serde_json::Value::Object(obj) => {
            for (key, value) in obj.iter_mut() {
                if key == "estimator" {
                    if let Some(serde_json::Value::String(model_file)) = value.get_mut("model_file")
                    {
                        *model_file = resolve_model_file_path(model_file, vehicle_file)?;
                    }
                }
                resolve_estimator_model_file(value, vehicle_file)?;
            }
        }
        serde_json::Value::Array(arr) => {
            for value in arr.iter_mut() {
                resolve_estimator_model_file(value, vehicle_file)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn resolve_model_file_path(
    model_file: &str,
    vehicle_file: &Path,
) -> Result<String, TraversalModelError> {
    let path = Path::new(model_file);
    let parent = vehicle_file.parent().unwrap_or_else(|| Path::new(""));
    let resolved = parent.join(path);
    if resolved.is_file() {
        Ok(resolved.to_string_lossy().into_owned())
    } else if path.is_file() {
        Ok(model_file.to_string())
    } else {
        Err(TraversalModelError::BuildError(format!(
            "estimator model file '{}' not found as given or relative to vehicle config file '{}'",
            model_file,
            vehicle_file.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fieldname;
    use routee_compass_core::model::{state::StateVariableConfig, traversal::TraversalModel};
    use serde_json::json;

    const RF_METADATA: &str = "src/model/prediction/test/2016_camry_ice_rf/metadata.json";
    const CNN_METADATA: &str = "src/model/prediction/test/2016_camry_ice_cnn/metadata.json";
    const RF_MODEL_KEY: &str = "toyota/camry_ice/2016/rf_base_67ae9982";
    const CNN_MODEL_KEY: &str = "toyota/camry_ice/2016/cnn_base_67ae9982";

    const BOLT_METADATA: &str =
        "src/model/prediction/test/library/chevrolet/bolt_bev/2017/rf_c3326385/v1/metadata.json";
    const VOLT_METADATA: &str =
        "src/model/prediction/test/library/chevrolet/volt_phev/2016/rf_c3326385/v1/metadata.json";
    const VOLT_DEPLETING_METADATA: &str =
        "src/model/prediction/test/library/chevrolet/volt_phev/2016/rf_charge_depleting_c3326385/v1/metadata.json";

    /// the battery capacity that a model writes to its initial state
    fn battery_capacity_kwh(model: &dyn TraversalModel) -> f64 {
        model
            .output_features()
            .into_iter()
            .find_map(|(name, config)| match config {
                StateVariableConfig::Energy { initial, .. }
                    if name == fieldname::BATTERY_CAPACITY =>
                {
                    Some(EnergyUnit::KilowattHours.from_uom(initial))
                }
                _ => None,
            })
            .expect("model has no battery")
    }

    fn build_service(vehicle_input_files: &[&str]) -> Arc<dyn TraversalModelService> {
        EnergyModelBuilder {}
            .build(&json!({ "vehicle_input_files": vehicle_input_files }))
            .expect("failed to build energy model service from v2 metadata")
    }

    #[test]
    fn test_build_from_v2_metadata() {
        let service = build_service(&[RF_METADATA, CNN_METADATA]);

        let rf = service
            .build(&json!({ "model_key": RF_MODEL_KEY }))
            .unwrap();
        assert_eq!(rf.name(), format!("ICE Energy Model: {RF_MODEL_KEY}"));

        let cnn = service
            .build(&json!({ "model_key": CNN_MODEL_KEY }))
            .unwrap();
        assert_eq!(cnn.name(), format!("ICE Energy Model: {CNN_MODEL_KEY}"));
    }

    #[test]
    fn test_bev_uses_battery_capacity_from_metadata() {
        let bolt = build_service(&[BOLT_METADATA])
            .build(&json!({ "model_key": "chevrolet/bolt_bev/2017/rf_c3326385" }))
            .unwrap();
        assert!((battery_capacity_kwh(bolt.as_ref()) - 60.0).abs() < 1e-6);
    }

    #[test]
    fn test_phev_entry_loads_both_modes() {
        let service = build_service(&[VOLT_METADATA]);
        let volt = service
            .build(&json!({ "model_key": "chevrolet/volt_phev/2016/rf_c3326385" }))
            .unwrap();
        assert!(volt.name().starts_with("PHEV Energy Model"));
        assert!((battery_capacity_kwh(volt.as_ref()) - 13.8).abs() < 1e-6);
    }

    #[test]
    fn test_one_phev_mode_is_not_a_vehicle() {
        let error = EnergyModelBuilder {}
            .build(&json!({ "vehicle_input_files": [VOLT_DEPLETING_METADATA] }))
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("one operating mode of a PHEV"), "{error}");
    }

    #[test]
    fn test_composite_entry_must_match_its_models() {
        let entry = read_vehicle_file(Path::new(VOLT_METADATA)).unwrap()[COMPOSITE].clone();
        let build = |composite: &serde_json::Value| {
            build_composite(String::from("volt"), composite, VOLT_METADATA, None)
        };
        let error = |composite: serde_json::Value| build(&composite).err().unwrap().to_string();
        assert!(build(&entry).is_ok());

        let mut missing = entry.clone();
        missing["models"]["charge_sustaining"]["version"] = json!(9);
        let message = error(missing);
        assert!(message.contains("there is no file"), "{message}");

        let mut changed = entry.clone();
        changed["models"]["charge_depleting"]["model_digest"] = json!("sha256:0");
        let message = error(changed);
        assert!(message.contains("has changed"), "{message}");

        let mut swapped = entry.clone();
        swapped["models"]["charge_depleting"] = entry["models"]["charge_sustaining"].clone();
        swapped["models"]["charge_sustaining"] = entry["models"]["charge_depleting"].clone();
        let message = error(swapped);
        assert!(message.contains("instead of PhevEvMode"), "{message}");

        let mut unknown = entry.clone();
        unknown["type"] = json!("thermal");
        let message = error(unknown);
        assert!(message.contains("unknown variant `thermal`"), "{message}");
    }

    #[test]
    fn test_heavy_duty_vehicle_type_follows_its_energy_unit() {
        let infer = |units: &str| {
            infer_vehicle_type(
                &json!({
                    "vehicle": { "powertrain_type": "HEAVY_DUTY" },
                    "contract": {
                        "target": [{ "units": units }],
                        "distance": { "units": "miles" },
                    },
                }),
                "f",
            )
        };
        assert_eq!(infer("gallons diesel").unwrap(), "ice");
        assert_eq!(infer("kilowatt-hour").unwrap(), "bev");
        assert!(infer("kilograms of hydrogen").is_err());
    }

    #[test]
    fn test_read_model_identifier() {
        let v2 = json!({ "model_key": RF_MODEL_KEY });
        assert_eq!(
            read_model_identifier(&v2, "f").unwrap(),
            ModelIdentifier::FullyQualifiedId(RF_MODEL_KEY.to_string())
        );
        let renamed = json!({ "name": "2016_TOYOTA_Camry_4cyl_2WD" });
        let error = read_model_identifier(&renamed, "f")
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("missing 'model_key'"), "{error}");
        assert!(error.contains("replaced by 'model_key'"), "{error}");
        let missing = read_model_identifier(&json!({}), "f")
            .err()
            .unwrap()
            .to_string();
        assert!(!missing.contains("replaced by"), "{missing}");
    }

    #[test]
    fn test_infer_vehicle_type() {
        let infer = |powertrain_type: &str| {
            infer_vehicle_type(
                &json!({ "vehicle": { "powertrain_type": powertrain_type } }),
                "f",
            )
        };
        assert_eq!(infer("ICE").unwrap(), "ice");
        assert_eq!(infer("HEV").unwrap(), "ice");
        assert_eq!(infer("BEV").unwrap(), "bev");
        for unsupported in [
            "PHEV_EV_MODE",
            "PHEV_HEV_MODE",
            "PHEV",
            "UNDEFINED",
            "HEAVY_DUTY",
            "nope",
        ] {
            assert!(infer(unsupported).is_err(), "{unsupported}");
        }
        assert!(infer_vehicle_type(&json!({}), "f").is_err());
    }

    #[test]
    fn test_resolve_estimator_model_file() {
        let mut nested = json!({
            "charge_sustaining": { "estimator": { "model_file": "model.onnx" } },
            "charge_depleting": { "estimator": { "model_file": "model.onnx" } },
        });
        resolve_estimator_model_file(&mut nested, Path::new(RF_METADATA)).unwrap();
        let expected = Path::new(RF_METADATA)
            .parent()
            .unwrap()
            .join("model.onnx")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            nested["charge_sustaining"]["estimator"]["model_file"],
            expected
        );
        assert_eq!(
            nested["charge_depleting"]["estimator"]["model_file"],
            expected
        );

        let mut missing = json!({ "estimator": { "model_file": "missing.onnx" } });
        assert!(resolve_estimator_model_file(&mut missing, Path::new(RF_METADATA)).is_err());
    }
}
