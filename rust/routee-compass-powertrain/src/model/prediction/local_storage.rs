//! finds models in a model library in a local directory
use crate::model::prediction::prediction_model_storage::{
    parse_model_version_dir, PredictionModelStorageError, METADATA_FILE,
};
use crate::model::prediction::relative_model_path::RelativeModelPath;
use std::path::{Path, PathBuf};

/// returns the model's `metadata.json` path within a local storage, or `None` if it is not present.
pub(super) fn find(
    repository_directory: &Path, // the directory containing `<make>/<vehicle_slug>/<year>/...`
    relative_model_path: &RelativeModelPath, // the model's location relative to the root of the repository
) -> Result<Option<PathBuf>, PredictionModelStorageError> {
    let config_slug_dir = repository_directory.join(&relative_model_path.to_config_slug); // .../<to_config_slug>

    let metadata_path = |version: u64| {
        config_slug_dir
            .join(format!("v{version}"))
            .join(METADATA_FILE)
    };

    // TODO: for PHEV's we need to return two paths (one to charge sustaining model, one to charge depleting model).
    // We can do this by accessing the composite field of the PHEV's metadata.
    // metadata.composite.models.charge_depleting && metadata.composite.models.charge_sustaining
    // there is also a "type" field that may need to match. E.g., if metadata.composite.type == "phev" then (sustain/depleting models)
    match relative_model_path.version {
        Some(version) => {
            let path = metadata_path(version);
            Ok(path.is_file().then_some(path)) // Ok(None) if the version isn't here, so other storages are searched.
        }
        None => {
            // check which version folders are available in the config_slug_dir
            let entries = match std::fs::read_dir(&config_slug_dir) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                result => result.map_err(|source| PredictionModelStorageError::Io {
                    path: config_slug_dir.clone(),
                    source,
                })?,
            };

            let latest = entries
                .filter_map(|e| {
                    let entry = e.ok()?;
                    let version = parse_model_version_dir(entry.file_name().to_str()?)?;
                    entry
                        .path()
                        .join(METADATA_FILE)
                        .is_file()
                        .then_some(version)
                })
                .max(); // max takes the latest.

            Ok(latest.map(metadata_path))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "toyota/camry_ice/2016/rf_base_67ae9982";

    /// writes `<CONFIG>/<version_dir>/<file>` below `dir` and returns its path
    fn write(dir: &Path, version_dir: &str, file: &str) -> PathBuf {
        let path = dir.join(CONFIG).join(version_dir).join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{}").unwrap();
        path
    }

    #[test]
    fn test_find_selects_version() {
        let dir = tempfile::tempdir().unwrap();
        let [_, v2, v10] = [1, 2, 10].map(|v| write(dir.path(), &format!("v{v}"), METADATA_FILE));
        write(dir.path(), "v11", "model.onnx"); // an incomplete version directory without metadata.json is skipped
        write(dir.path(), "v012", METADATA_FILE); // a non-canonical version directory is skipped
        let lookup = |id: &str| {
            find(
                dir.path(),
                &RelativeModelPath::try_from(Path::new(id)).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            lookup(CONFIG),
            Some(v10),
            "incomplete v11 and non-canonical v012 directories should be skipped"
        );
        assert_eq!(lookup(&format!("{CONFIG}/v2")), Some(v2));
        assert_eq!(lookup(&format!("{CONFIG}/v3")), None);
        assert_eq!(lookup("toyota/camry_ice/2016/not_a_config"), None);
    }
}
