use crate::model::{model_identifier::ModelIdentifier, prediction::PredictionModelStorageError};
use std::path::{Component, Path, PathBuf};

/// a model's location relative to the library root
pub(crate) struct RelativeModelPath {
    pub to_config_slug: PathBuf, // `<make>/<vehicle_slug>/<year>/<config_slug>`
    pub version: Option<u64>, // the `<to_config_slug>/v<N>` directory. `None` selects the latest version
}

impl TryFrom<&ModelIdentifier> for RelativeModelPath {
    type Error = PredictionModelStorageError;

    fn try_from(identifier: &ModelIdentifier) -> Result<Self, Self::Error> {
        // attempt to convert the identifier to its `FullyQualifiedId` representation.
        let fully_qualified_identifier = identifier.to_fully_qualified().map_err(|e| {
            PredictionModelStorageError::InvalidIdentifier(identifier.to_string(), e.to_string())
        })?;

        // attempt to convert the fully qualified ID to a Path. If it's still structured, throw an error.
        let path = match &fully_qualified_identifier {
            ModelIdentifier::FullyQualifiedId(id) => Path::new(id),
            ModelIdentifier::StructuredId { .. } => {
                return Err(PredictionModelStorageError::InvalidIdentifier(
                    identifier.to_string(),
                    "could not convert to a fully qualified id".to_string(),
                ))
            }
        };

        RelativeModelPath::try_from(path)
    }
}

impl TryFrom<&Path> for RelativeModelPath {
    type Error = PredictionModelStorageError;

    fn try_from(path: &Path) -> Result<Self, Self::Error> {
        // Checks if the path contains any invalid characters (for a relative path).
        let is_valid_relative_path = path.components().all(|c| matches!(c, Component::Normal(_)));

        if !is_valid_relative_path {
            return Err(PredictionModelStorageError::InvalidModelPath(
                path.to_path_buf(),
                "must be a relative path of file names".to_string(),
            ));
        }

        let (to_config_slug, version) = match path.components().count() {
            4 => (path, None), // no version specified
            5 => (
                path.parent().unwrap_or(path),
                path.file_name().and_then(|name| name.to_str()),
            ), // version specified
            _ => {
                return Err(PredictionModelStorageError::InvalidModelPath(
                    path.to_path_buf(),
                    "expected 'make/vehicle_slug/year/config_slug[/v<N>]'".to_string(),
                ))
            }
        };

        let version = version
            .map(|v| {
                v.strip_prefix('v').unwrap_or(v).parse().map_err(|_| {
                    PredictionModelStorageError::InvalidModelPath(
                        path.to_path_buf(),
                        "version must be 'v<N>' or '<N>'".to_string(),
                    )
                })
            })
            .transpose()?;

        Ok(RelativeModelPath {
            to_config_slug: to_config_slug.to_path_buf(),
            version,
        })
    }
}
