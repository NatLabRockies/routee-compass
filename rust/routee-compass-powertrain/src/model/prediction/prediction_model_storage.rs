//! Locates RouteE Powertrain V2 model files. Assumes that any `repository_directory` (or Hugging Face `subfolder`)
//! mirrors the scaffolding in [model library](https://huggingface.co/NatLabRockies/routee-powertrain-model-library):
//! `<repository_directory>/<make>/<vehicle_slug>/<year>/<config_slug>/v<N>/metadata.json`
use crate::model::model_identifier::ModelIdentifier;
use hf_hub::{repository::RepoTreeEntry, HFClientSync, HFError};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

const METADATA_FILE: &str = "metadata.json";
const DEFAULT_HUGGING_FACE_REPO_ID: &str = "NatLabRockies/routee-powertrain-model-library";
const DEFAULT_HUGGING_FACE_SUBFOLDER: &str = "v2"; // should we instead default to the latest HF subfolder? Powertrain v<N>?

/// a local or huggingface location where prediction models are stored
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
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
        match storage {
            PredictionModelStorage::Local {
                repository_directory,
            } => match find_local(Path::new(repository_directory), &relative_model_path)? {
                Some(path) => return Ok(path),
                None => searched.push(format!("local '{repository_directory}'")),
            },
            PredictionModelStorage::HuggingFace {
                repo_id,
                revision,
                subfolder,
            } => {
                let repo_id = repo_id.as_deref().unwrap_or(DEFAULT_HUGGING_FACE_REPO_ID); // if the user specifies a HF repo ID then we can try to use that, otherwise we default to ours
                let subfolder = subfolder
                    .as_deref()
                    .unwrap_or(DEFAULT_HUGGING_FACE_SUBFOLDER);
                match find_hugging_face(
                    repo_id,
                    revision.as_deref(),
                    subfolder,
                    &relative_model_path,
                )? {
                    Some(path) => return Ok(path),
                    None => searched.push(format!("hugging face '{repo_id}'")),
                }
            }
        }
    }
    Err(PredictionModelStorageError::NotFound {
        identifier: identifier.to_string(),
        searched,
    })
}

/// a model's location relative to the library root
struct RelativeModelPath {
    to_config_slug: PathBuf, // `<make>/<vehicle_slug>/<year>/<config_slug>`
    version: Option<u64>, // the `<to_config_slug>/v<N>` directory. `None` selects the latest version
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

/// returns the model's `metadata.json` path within a local storage, or `None` if it is not present.
fn find_local(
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

/// returns the model's `metadata.json` path within the Hugging Face cache, or `None` if it is not in the repo. the
/// model file it names is cached next to it. the SDK only downloads files that are not cached or are out of date.
/// if the model has no version, finding the latest version lists the repo on the Hub, which requires network access.
fn find_hugging_face(
    repo_id: &str, // `<owner>/<name>`, e.g., NatLabRockies/routee-powertrain-model-library
    revision: Option<&str>, // a branch, tag, or commit hash. `None` selects `main`
    subfolder: &str, // the repo directory containing `<make>/...`
    relative_model_path: &RelativeModelPath, // the model's location relative to the subfolder
) -> Result<Option<PathBuf>, PredictionModelStorageError> {
    let (owner, name) = hf_hub::split_id(repo_id);
    let repo = HFClientSync::new()?.model(owner, name);

    // Hugging Face repo paths are '/'-separated on every platform
    let config_slug_dir = Path::new(subfolder)
        .join(&relative_model_path.to_config_slug)
        .iter()
        .map(|component| component.to_string_lossy())
        .join("/");

    // TODO: for PHEV's we need to return two paths (one to charge sustaining model, one to charge depleting model)
    // We can do this by accessing the composite field of the PHEV's metadata.
    // metadata.composite.models.charge_depleting && metadata.composite.models.charge_sustaining
    // there is also a "type" field that may need to match. E.g., if metadata.composite.type == "phev" then (sustain/depleting models)
    let version = match relative_model_path.version {
        Some(version) => version, // A model version folder was supplied by the user.
        None => {
            // Find the latest model version folder for this model path in the HF repo.

            // list the files below the config_slug_dir to see which versions are available
            let entries = match repo
                .list_tree()
                .path_in_repo(&config_slug_dir)
                .recursive(true)
                .maybe_revision(revision)
                .send()
            {
                // listings report a missing config_slug_dir as a plain 404 rather than `EntryNotFound`
                Err(HFError::Http { context }) if context.status == 404 => return Ok(None),
                result => result?,
            };
            let files = entries.iter().filter_map(|entry| match entry {
                RepoTreeEntry::File { path, .. } => Some(path.as_str()),
                RepoTreeEntry::Directory { .. } => None,
            });
            match latest_hugging_face_model_version(&config_slug_dir, files) {
                Some(version) => version,
                None => return Ok(None),
            }
        }
    };

    let version_dir = format!("{config_slug_dir}/v{version}"); // config slug + model version dir
    let metadata_path = format!("{version_dir}/{METADATA_FILE}"); // config_slug_dir/model_version_dir/metadata.json
    let metadata = match repo
        .download_file()
        .filename(&metadata_path)
        .maybe_revision(revision)
        .send()
    {
        Err(HFError::EntryNotFound { .. }) => return Ok(None), // Ok(None) if the version isn't here, so other storages are searched.
        result => result?,
    };

    // a cached metadata.json can come from an older commit of `revision`, so download the model from the metadata's
    // commit to cache both files in the same snapshot directory.
    let model_file = read_model_file(&metadata)?;
    let commit = snapshot_commit(&metadata, &metadata_path).or(revision);
    repo.download_file()
        .filename(format!("{version_dir}/{model_file}"))
        .maybe_revision(commit)
        .send()?;

    Ok(Some(metadata)) // The path to the downloaded file on the local machine, in the HF cache
}

/// returns the model file named by `estimator.model_file` in a model's `metadata.json`
fn read_model_file(metadata_path: &Path) -> Result<String, PredictionModelStorageError> {
    let invalid =
        |reason: String| PredictionModelStorageError::InvalidMetadata(metadata_path.into(), reason);
    let contents = std::fs::read_to_string(metadata_path).map_err(|source| {
        PredictionModelStorageError::Io {
            path: metadata_path.into(),
            source,
        }
    })?;
    let metadata: serde_json::Value =
        serde_json::from_str(&contents).map_err(|e| invalid(e.to_string()))?;
    let model_file = metadata
        .pointer("/estimator/model_file")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| invalid("missing 'estimator.model_file'".to_string()))?;
    // the model file sits next to metadata.json. other paths could escape the cache directory
    if Path::new(model_file).file_name() != Some(OsStr::new(model_file)) {
        return Err(invalid(format!(
            "'estimator.model_file' must be a file name, found '{model_file}'"
        )));
    }
    Ok(model_file.to_string())
}

/// returns the commit of the cache snapshot holding a downloaded file. the Hugging Face cache stores files at
/// `<cache_dir>/<repo_folder>/snapshots/<commit>/<path_in_repo>`
fn snapshot_commit<'a>(cached_path: &'a Path, path_in_repo: &str) -> Option<&'a str> {
    let snapshot_dir = cached_path
        .ancestors()
        .nth(path_in_repo.split('/').count())?;
    snapshot_dir.file_name()?.to_str()
}

/// returns the latest model version `N` among repo file paths of the form `<config_slug_dir>/v<N>/metadata.json`
fn latest_hugging_face_model_version<'a>(
    config_slug_dir: &str,
    files: impl Iterator<Item = &'a str>,
) -> Option<u64> {
    let (prefix, suffix) = (format!("{config_slug_dir}/"), format!("/{METADATA_FILE}"));
    files
        .filter_map(|path| {
            parse_model_version_dir(path.strip_prefix(&prefix)?.strip_suffix(&suffix)?)
        })
        .max() // max takes the latest.
}

/// parses a model version directory name `v<N>`. non-canonical names such as `v05` or `v+5` are rejected, since
/// the version `N` is later formatted back into the directory name `v<N>`.
fn parse_model_version_dir(name: &str) -> Option<u64> {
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
    fn test_find_model_metadata_path_selects_version() {
        let dir = local_library(&[1, 2, 10]);
        // an incomplete version directory without metadata.json is skipped
        let incomplete = metadata_path(&dir, 11).with_file_name("model.onnx"); // replace v11/metadata.json with v11/model.onnx
        std::fs::create_dir_all(incomplete.parent().unwrap()).unwrap();
        std::fs::write(incomplete, "").unwrap();
        // a non-canonical version directory is skipped
        let non_canonical = dir.path().join(CONFIG).join("v012").join(METADATA_FILE);
        std::fs::create_dir_all(non_canonical.parent().unwrap()).unwrap();
        std::fs::write(non_canonical, "{}").unwrap();
        let storages = [local(&dir)];
        let latest = find_model_metadata_path(&fq(CONFIG), &storages).unwrap();
        assert_eq!(
            latest,
            metadata_path(&dir, 10),
            "incomplete v11 and non-canonical v012 directories should be skipped"
        );
        let pinned = find_model_metadata_path(&fq(&format!("{CONFIG}/v2")), &storages).unwrap();
        assert_eq!(pinned, metadata_path(&dir, 2));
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
    fn test_latest_hugging_face_version() {
        let dir = format!("v2/{CONFIG}");
        let files = [
            format!("{dir}/v2/metadata.json"),
            format!("{dir}/v10/metadata.json"),
            format!("{dir}/v10/model.onnx"),
            format!("{dir}/v11/model.onnx"), // an incomplete version without metadata.json is skipped
            format!("{dir}/v012/metadata.json"), // a non-canonical version directory is skipped
        ];
        let latest = latest_hugging_face_model_version(&dir, files.iter().map(String::as_str));
        assert_eq!(latest, Some(10));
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
    fn test_read_model_file_requires_a_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(METADATA_FILE);
        let read = |model_file: &str| {
            let metadata = serde_json::json!({ "estimator": { "model_file": model_file } });
            std::fs::write(&path, metadata.to_string()).unwrap();
            read_model_file(&path)
        };
        assert_eq!(read("model.onnx").unwrap(), "model.onnx");
        for model_file in ["../model.onnx", "/tmp/model.onnx", "onnx/model.onnx", ""] {
            assert!(
                matches!(
                    read(model_file),
                    Err(PredictionModelStorageError::InvalidMetadata(..))
                ),
                "{model_file}"
            );
        }
    }

    #[test]
    fn test_snapshot_commit() {
        let path_in_repo = format!("v2/{CONFIG}/v1/{METADATA_FILE}");
        let cached = Path::new("hub/models--owner--name/snapshots/abc123").join(&path_in_repo);
        assert_eq!(snapshot_commit(&cached, &path_in_repo), Some("abc123"));
    }

    #[test]
    #[ignore = "requires network access to huggingface.co"]
    fn test_find_model_metadata_path_downloads_from_hugging_face() {
        let pinned =
            find_model_metadata_path(&fq(&format!("{CONFIG}/v1")), &[hugging_face()]).unwrap();
        assert!(pinned.ends_with(Path::new("v2").join(CONFIG).join("v1").join(METADATA_FILE)));
        let latest = find_model_metadata_path(&fq(CONFIG), &[hugging_face()]).unwrap();
        for metadata in [pinned, latest] {
            assert!(metadata.is_file());
            assert!(metadata.with_file_name("model.onnx").is_file());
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
}
