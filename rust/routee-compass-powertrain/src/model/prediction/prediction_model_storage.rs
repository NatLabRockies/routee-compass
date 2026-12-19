//! Locates RouteE Powertrain V2 model files. Assumes that any `repository_directory` (or Hugging Face `subfolder`)
//! mirrors the scaffolding in [model library](https://huggingface.co/NatLabRockies/routee-powertrain-model-library):
//! `<repository_directory>/<make>/<vehicle_slug>/<year>/<config_slug>/v<N>/metadata.json`
use crate::model::model_identifier::ModelIdentifier;
use crate::model::prediction::relative_model_path::RelativeModelPath;
use crate::model::prediction::{hugging_face_storage, local_storage};
use hf_hub::HFError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(super) const METADATA_FILE: &str = "metadata.json";

/// a local or huggingface location where prediction models are stored
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PredictionModelStorage {
    /// a local directory containing a model library (<make>/<vehicle_slug>/<year>/...)
    Local { repository_directory: String },
    /// a Hugging Face model library. a model's `metadata.json` and the model file it names are downloaded into the
    /// default Hugging Face cache (`HF_HUB_CACHE`, `$HF_HOME/hub`, or `~/.cache/huggingface/hub`) and reused from there.
    HuggingFace {
        /// defaults to `NatLabRockies/routee-powertrain-model-library`
        repo_id: Option<String>,
        /// a branch, tag, or commit hash. defaults to `main`
        revision: Option<String>,
        /// the directory within the repo containing the model library (<make>/<vehicle_slug>/<year>/...).
        /// defaults to `v2`
        subfolder: Option<String>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum PredictionModelStorageError {
    #[error("invalid model identifier '{0}': {1}")]
    InvalidIdentifier(String, String),
    #[error("invalid model path '{}': {}", .0.display(), .1)]
    InvalidModelPath(PathBuf, String),
    #[error("invalid model metadata '{}': {}", .0.display(), .1)]
    InvalidMetadata(PathBuf, String),
    #[error("model '{identifier}' not found in any storage location: [{}]", searched.join(", "))]
    NotFound {
        identifier: String,
        searched: Vec<String>,
    },
    #[error("failed to read '{}': {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("hugging face request failed: {0}")]
    HuggingFace(#[from] HFError),
}

/// returns the path to the model's `metadata.json` from the first storage location containing it.
/// if the identifier has no version, the *latest* version in that location is used.
pub fn find_model_metadata_path(
    identifier: &ModelIdentifier,
    storages: &[PredictionModelStorage],
) -> Result<PathBuf, PredictionModelStorageError> {
    let relative_model_path = RelativeModelPath::try_from(identifier)?;
    let mut searched = vec![]; // the names of storages that have already been searched.

    for storage in storages {
        if let Some(path) = storage.find(&relative_model_path)? {
            return Ok(path);
        }
        searched.push(storage.to_string());
    }
    Err(PredictionModelStorageError::NotFound {
        identifier: identifier.to_string(),
        searched,
    })
}

impl PredictionModelStorage {
    /// returns the model's `metadata.json` path within this storage, or `None` if it is not present.
    /// if the relative model path has no version, the *latest* version in this storage is used.
    pub(crate) fn find(
        &self,
        relative_model_path: &RelativeModelPath,
    ) -> Result<Option<PathBuf>, PredictionModelStorageError> {
        match self {
            PredictionModelStorage::Local {
                repository_directory,
            } => local_storage::find(Path::new(repository_directory), relative_model_path),
            PredictionModelStorage::HuggingFace {
                repo_id,
                revision,
                subfolder,
            } => {
                let repo_id = repo_id
                    .as_deref()
                    .unwrap_or(hugging_face_storage::DEFAULT_REPO_ID); // if the user specifies a HF repo ID then we can try to use that, otherwise we default to ours
                let subfolder = subfolder
                    .as_deref()
                    .unwrap_or(hugging_face_storage::DEFAULT_SUBFOLDER);
                hugging_face_storage::find(
                    repo_id,
                    revision.as_deref(),
                    subfolder,
                    relative_model_path,
                )
            }
        }
    }
}

impl std::fmt::Display for PredictionModelStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PredictionModelStorage::Local {
                repository_directory,
            } => write!(f, "local '{repository_directory}'"),
            PredictionModelStorage::HuggingFace {
                repo_id,
                revision,
                subfolder,
            } => {
                let repo_id = repo_id
                    .as_deref()
                    .unwrap_or(hugging_face_storage::DEFAULT_REPO_ID);
                let revision = revision.as_deref().unwrap_or("main");
                let subfolder = subfolder
                    .as_deref()
                    .unwrap_or(hugging_face_storage::DEFAULT_SUBFOLDER);
                write!(
                    f,
                    "hugging face '{repo_id}' (revision '{revision}', subfolder '{subfolder}')"
                )
            }
        }
    }
}

/// parses a model version directory name `v<N>`. non-canonical names such as `v05` or `v+5` are rejected, since
/// the version `N` is later formatted back into the directory name `v<N>`.
pub(super) fn parse_model_version_dir(name: &str) -> Option<u64> {
    let digits = name.strip_prefix('v')?;
    let version: u64 = digits.parse().ok()?;
    (version.to_string() == digits).then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU64;

    const CONFIG: &str = "toyota/camry_ice/2016/rf_base_67ae9982";

    fn fq(id: &str) -> ModelIdentifier {
        ModelIdentifier::FullyQualifiedId(id.to_string())
    }

    fn local(dir: &tempfile::TempDir) -> PredictionModelStorage {
        let repository_directory = dir.path().to_string_lossy().into_owned();
        PredictionModelStorage::Local {
            repository_directory,
        }
    }

    fn hugging_face() -> PredictionModelStorage {
        PredictionModelStorage::HuggingFace {
            repo_id: None, // all just default to the current v2/ folder of powertrain v2.
            revision: None,
            subfolder: None,
        }
    }

    fn metadata_path(dir: &tempfile::TempDir, version: u64) -> PathBuf {
        dir.path()
            .join(CONFIG)
            .join(format!("v{version}"))
            .join(METADATA_FILE)
    }

    /// creates a local model library containing the given versions of [`CONFIG`]
    fn local_library(versions: &[u64]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for version in versions {
            let path = metadata_path(&dir, *version);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{}").unwrap();
        }
        dir
    }

    #[test]
    fn test_relative_model_path_from_identifier() {
        let structured = ModelIdentifier::StructuredId {
            make: "toyota".to_string(),
            vehicle_slug: "camry_ice".to_string(),
            year: NonZeroU64::new(2016).unwrap(),
            config_slug: "rf_base_67ae9982".to_string(),
            version: Some("3".to_string()),
        };
        for (identifier, version) in [(fq(&format!("{CONFIG}/v2")), 2), (structured, 3)] {
            let path = RelativeModelPath::try_from(&identifier).unwrap();
            assert_eq!(
                (path.to_config_slug, path.version),
                (PathBuf::from(CONFIG), Some(version))
            );
        }
    }

    #[test]
    fn test_relative_model_path_rejects_invalid_identifiers() {
        for id in [
            "toyota/camry_ice/2016",
            "toyota/../2016/rf_base_67ae9982",
            &format!("{CONFIG}/.."),
            &format!("/{CONFIG}"),
            &format!("{CONFIG}/latest"),
            &format!("{CONFIG}/v1/extra"),
        ] {
            let result = RelativeModelPath::try_from(&fq(id));
            assert!(
                matches!(
                    result,
                    Err(PredictionModelStorageError::InvalidModelPath(..))
                ),
                "{id}"
            );
        }
    }

    #[test]
    fn test_find_model_metadata_path_searches_storage_in_order() {
        let (empty, first, second) = (local_library(&[]), local_library(&[1]), local_library(&[2]));
        let storages = [local(&empty), local(&first), local(&second)];
        let path = find_model_metadata_path(&fq(CONFIG), &storages).unwrap();
        assert_eq!(path, metadata_path(&first, 1));
    }

    #[test]
    fn test_find_model_metadata_path_not_found() {
        let dir = local_library(&[1]);
        match find_model_metadata_path(&fq(&format!("{CONFIG}/v2")), &[local(&dir)]) {
            Err(PredictionModelStorageError::NotFound { searched, .. }) => {
                assert_eq!(searched.len(), 1)
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_model_version_dir() {
        assert_eq!(parse_model_version_dir("v0"), Some(0));
        assert_eq!(parse_model_version_dir("v10"), Some(10));
        for name in ["10", "v", "v05", "v+5", "v-1", "v1a", "V1"] {
            assert_eq!(parse_model_version_dir(name), None, "{name}");
        }
    }

    #[test]
    #[ignore = "requires network access to huggingface.co"]
    fn test_find_model_metadata_path_skips_models_missing_from_hugging_face() {
        let dir = local_library(&[999]);
        let storages = [hugging_face(), local(&dir)];
        // the version is not in the Hugging Face repo
        let path = find_model_metadata_path(&fq(&format!("{CONFIG}/v999")), &storages).unwrap();
        assert_eq!(path, metadata_path(&dir, 999));
        // the config slug is not in either storage
        match find_model_metadata_path(&fq("toyota/camry_ice/2016/not_a_config"), &storages) {
            Err(PredictionModelStorageError::NotFound { searched, .. }) => {
                assert_eq!(searched.len(), 2)
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    #[ignore = "requires network access to huggingface.co"]
    fn test_find_model_metadata_path_reports_missing_hugging_face_revision() {
        let dir = local_library(&[1]);
        let storages = [
            PredictionModelStorage::HuggingFace {
                repo_id: None,
                revision: Some("not-a-revision".to_string()),
                subfolder: None,
            },
            local(&dir),
        ];
        // a bad revision must not fall through to the local storage, with or without a version
        for id in [CONFIG.to_string(), format!("{CONFIG}/v1")] {
            match find_model_metadata_path(&fq(&id), &storages) {
                Err(PredictionModelStorageError::HuggingFace(HFError::RevisionNotFound {
                    ..
                })) => {}
                other => panic!("{id}: expected RevisionNotFound, got {other:?}"),
            }
        }
    }
}
