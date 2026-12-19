//! Locates RouteE Powertrain V2 model files. Assumes that any `repository_directory` (or Hugging Face `subfolder`)
//! mirrors the scaffolding in [model library](https://huggingface.co/NatLabRockies/routee-powertrain-model-library):
//! `<repository_directory>/<make>/<vehicle_slug>/<year>/<config_slug>/v<N>/metadata.json`
use crate::model::model_identifier::ModelIdentifier;
use crate::model::prediction::relative_model_path::RelativeModelPath;
use crate::model::prediction::routee_powertrain_v2_metadata::{Composite, ModelReference};
use hf_hub::{repository::RepoTreeEntry, HFClientSync, HFError, HFRepositorySync, RepoTypeModel};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const METADATA_FILE: &str = "metadata.json";
/// the field that the metadata of a composite entry has in place of an estimator
const COMPOSITE: &str = "composite";
const DEFAULT_HUGGING_FACE_REPO_ID: &str = "NatLabRockies/routee-powertrain-model-library";
const DEFAULT_HUGGING_FACE_SUBFOLDER: &str = "v2"; // should we instead default to the latest HF subfolder? Powertrain v<N>?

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
            } => find_local(Path::new(repository_directory), relative_model_path),
            PredictionModelStorage::HuggingFace {
                repo_id,
                revision,
                subfolder,
            } => {
                let repo_id = repo_id.as_deref().unwrap_or(DEFAULT_HUGGING_FACE_REPO_ID); // if the user specifies a HF repo ID then we can try to use that, otherwise we default to ours
                let subfolder = subfolder
                    .as_deref()
                    .unwrap_or(DEFAULT_HUGGING_FACE_SUBFOLDER);
                find_hugging_face(repo_id, revision.as_deref(), subfolder, relative_model_path)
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
                let repo_id = repo_id.as_deref().unwrap_or(DEFAULT_HUGGING_FACE_REPO_ID);
                let revision = revision.as_deref().unwrap_or("main");
                let subfolder = subfolder
                    .as_deref()
                    .unwrap_or(DEFAULT_HUGGING_FACE_SUBFOLDER);
                write!(
                    f,
                    "hugging face '{repo_id}' (revision '{revision}', subfolder '{subfolder}')"
                )
            }
        }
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

    let config_slug_dir = hugging_face_repo_path(subfolder, &relative_model_path.to_config_slug);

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

    // a cached metadata.json can come from an older commit of `revision`, so download the files it needs from the
    // metadata's commit to cache them all in the same snapshot directory.
    let commit = snapshot_commit(&metadata, &metadata_path).or(revision);
    let metadata_json = read_metadata(&metadata)?;
    match read_composite(&metadata_json, &metadata)? {
        None => download_estimator_file(&repo, &metadata_json, &metadata, &version_dir, commit)?,
        // a composite entry has no model file of its own. the energy model builder reads the models it points to
        // from the same library, so cache each of them at its library path.
        Some(composite) => {
            for reference in composite.model_references() {
                let reference_dir = referenced_version_dir(subfolder, reference)?;
                download_model_with_metadata(&repo, &reference_dir, commit)?;
            }
        }
    }

    Ok(Some(metadata)) // The path to the downloaded file on the local machine, in the HF cache
}

/// returns a repo path below `subfolder`. Hugging Face repo paths are '/'-separated
fn hugging_face_repo_path(subfolder: &str, relative_path: &Path) -> String {
    Path::new(subfolder)
        .join(relative_path)
        .iter()
        .map(|component| component.to_string_lossy())
        .join("/")
}

/// returns the repo directory `<subfolder>/<model_key>/v<N>` of a model that a composite entry points to.
fn referenced_version_dir(
    subfolder: &str,
    reference: &ModelReference,
) -> Result<String, PredictionModelStorageError> {
    let versioned_key = Path::new(&reference.model_key).join(format!("v{}", reference.version));
    let relative_model_path = RelativeModelPath::try_from(versioned_key.as_path())?;
    if relative_model_path.version != Some(reference.version) {
        return Err(PredictionModelStorageError::InvalidModelPath(
            versioned_key,
            "expected 'make/vehicle_slug/year/config_slug/v<N>'".to_string(),
        ));
    }
    let config_slug_dir = hugging_face_repo_path(subfolder, &relative_model_path.to_config_slug);
    Ok(format!("{config_slug_dir}/v{}", reference.version))
}

/// downloads `metadata.json`, then the estimator file it names, from the repo directory `version_dir`
fn download_model_with_metadata(
    repo: &HFRepositorySync<RepoTypeModel>,
    version_dir: &str,
    commit: Option<&str>,
) -> Result<(), PredictionModelStorageError> {
    let metadata_path = repo
        .download_file()
        .filename(format!("{version_dir}/{METADATA_FILE}"))
        .maybe_revision(commit)
        .send()?;
    let metadata = read_metadata(&metadata_path)?;
    download_estimator_file(repo, &metadata, &metadata_path, version_dir, commit)
}

/// downloads only `estimator.model_file`, using already-loaded metadata
fn download_estimator_file(
    repo: &HFRepositorySync<RepoTypeModel>,
    metadata: &serde_json::Value,
    metadata_path: &Path, // the cached `metadata.json`, for error messages
    version_dir: &str,    // the repo directory containing `metadata.json`
    commit: Option<&str>,
) -> Result<(), PredictionModelStorageError> {
    let model_file = read_model_file(metadata, metadata_path)?;
    repo.download_file()
        .filename(format!("{version_dir}/{model_file}"))
        .maybe_revision(commit)
        .send()?;
    Ok(())
}

/// reads a model's `metadata.json`
fn read_metadata(metadata_path: &Path) -> Result<serde_json::Value, PredictionModelStorageError> {
    let contents = std::fs::read_to_string(metadata_path).map_err(|source| {
        PredictionModelStorageError::Io {
            path: metadata_path.into(),
            source,
        }
    })?;
    serde_json::from_str(&contents).map_err(|e| {
        PredictionModelStorageError::InvalidMetadata(metadata_path.into(), e.to_string())
    })
}

/// returns the `composite` entry of a model's `metadata.json`, or `None` if the model is a single estimator
fn read_composite(
    metadata: &serde_json::Value,
    metadata_path: &Path, // for error messages
) -> Result<Option<Composite>, PredictionModelStorageError> {
    metadata
        .get(COMPOSITE)
        .map(|composite| {
            serde_json::from_value(composite.clone()).map_err(|e| {
                PredictionModelStorageError::InvalidMetadata(
                    metadata_path.into(),
                    format!("invalid '{COMPOSITE}': {e}"),
                )
            })
        })
        .transpose()
}

/// returns the model file named by `estimator.model_file` in a model's `metadata.json`
fn read_model_file(
    metadata: &serde_json::Value,
    metadata_path: &Path, // for error messages
) -> Result<String, PredictionModelStorageError> {
    let invalid =
        |reason: String| PredictionModelStorageError::InvalidMetadata(metadata_path.into(), reason);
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
    /// a config published in the Hugging Face model library
    const HUGGING_FACE_CONFIG: &str = "toyota/camry_ice/2016/rf_b80965c8";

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
        let read = |model_file: &str| {
            let metadata = serde_json::json!({ "estimator": { "model_file": model_file } });
            read_model_file(&metadata, Path::new(METADATA_FILE))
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
    fn test_referenced_version_dir_requires_a_library_model_key() {
        let reference = |model_key: &str| ModelReference {
            model_key: model_key.to_string(),
            version: 1,
            model_digest: None,
        };
        let dir = referenced_version_dir("v2", &reference(HUGGING_FACE_CONFIG)).unwrap();
        assert_eq!(dir, format!("v2/{HUGGING_FACE_CONFIG}/v1"));
        for model_key in [
            "toyota/../../../outside",
            "/toyota/camry_ice/2016/rf_b80965c8",
            "toyota/camry_ice/2016",
            &format!("{HUGGING_FACE_CONFIG}/v1"),
        ] {
            assert!(
                matches!(
                    referenced_version_dir("v2", &reference(model_key)),
                    Err(PredictionModelStorageError::InvalidModelPath(..))
                ),
                "{model_key}"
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
            find_model_metadata_path(&fq(&format!("{HUGGING_FACE_CONFIG}/v1")), &[hugging_face()])
                .unwrap();
        assert!(pinned.ends_with(
            Path::new("v2")
                .join(HUGGING_FACE_CONFIG)
                .join("v1")
                .join(METADATA_FILE)
        ));
        let latest = find_model_metadata_path(&fq(HUGGING_FACE_CONFIG), &[hugging_face()]).unwrap();
        for metadata in [pinned, latest] {
            assert!(metadata.is_file());
            assert!(metadata.with_file_name("model.onnx").is_file());
        }
    }

    #[test]
    #[ignore = "requires network access to huggingface.co"]
    fn test_find_model_metadata_path_downloads_composite_models_from_hugging_face() {
        let composite = "chevrolet/volt_phev/2016/rf_c3326385/v1";
        let metadata = find_model_metadata_path(&fq(composite), &[hugging_face()]).unwrap();
        // the energy model builder finds referenced models relative to the library directory
        let library = metadata.ancestors().nth(6).unwrap();
        for mode in ["charge_depleting", "charge_sustaining"] {
            let model_dir = library
                .join(format!("chevrolet/volt_phev/2016/rf_{mode}_c3326385"))
                .join("v1");
            assert!(model_dir.join(METADATA_FILE).is_file(), "{mode}");
            assert!(model_dir.join("model.onnx").is_file(), "{mode}");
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
