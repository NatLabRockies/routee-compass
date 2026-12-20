//! finds models in a Hugging Face model library. a model's `metadata.json` and the files it names are downloaded
//! into the Hugging Face cache and reused from there.
use crate::model::prediction::prediction_model_storage::{
    parse_model_version_dir, PredictionModelStorageError, METADATA_FILE,
};
use crate::model::prediction::relative_model_path::RelativeModelPath;
use crate::model::prediction::routee_powertrain_v2_metadata::{Composite, ModelReference};
use hf_hub::{repository::RepoTreeEntry, HFClientSync, HFError, HFRepositorySync, RepoTypeModel};
use itertools::Itertools;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

pub(super) const DEFAULT_REPO_ID: &str = "NatLabRockies/routee-powertrain-model-library";
pub(super) const DEFAULT_SUBFOLDER: &str = "v2"; // should we instead default to the latest HF subfolder? Powertrain v<N>?
/// the field that the metadata of a composite entry has in place of an estimator
const COMPOSITE: &str = "composite";

/// returns the model's `metadata.json` path within the Hugging Face cache, or `None` if it is not in the repo. the
/// model file it names is cached next to it. the SDK only downloads files that are not cached or are out of date.
/// if the model has no version, finding the latest version lists the repo on the Hub, which requires network access.
pub(super) fn find(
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
        None => match find_latest_hugging_face_version(&repo, revision, &config_slug_dir)? {
            Some(version) => version,
            None => return Ok(None),
        },
    };

    let version_dir = format!("{config_slug_dir}/v{version}"); // config slug + model version dir
    let metadata_path = format!("{version_dir}/{METADATA_FILE}"); // config_slug_dir/model_version_dir/metadata.json
    let Some(metadata) = download_hugging_face_metadata(&repo, revision, &metadata_path)? else {
        return Ok(None);
    };

    // a cached metadata.json can come from an older commit of `revision`, so download the files it needs from the
    // metadata's commit to cache them all in the same snapshot directory.
    let commit = snapshot_commit(&metadata, &metadata_path).or(revision);
    download_model_files(&repo, subfolder, &version_dir, &metadata, commit)?;

    Ok(Some(metadata)) // The path to the downloaded file on the local machine, in the HF cache
}

/// returns the latest model version `N` with a `<config_slug_dir>/v<N>/metadata.json` in the repo, or `None` if
/// there is none. lists the repo on the Hub, which requires network access.
fn find_latest_hugging_face_version(
    repo: &HFRepositorySync<RepoTypeModel>,
    revision: Option<&str>,
    config_slug_dir: &str,
) -> Result<Option<u64>, PredictionModelStorageError> {
    let entries = match repo
        .list_tree()
        .path_in_repo(config_slug_dir)
        .recursive(true)
        .maybe_revision(revision)
        .send()
    {
        // listings report every 404 as `Http`. the Hub's error code tells a missing config_slug_dir apart from a
        // missing repo or revision, which must not be mistaken for the model being absent.
        Err(HFError::Http { context }) if context.status == 404 => {
            if context.error_code.as_deref() != Some("EntryNotFound") {
                check_hugging_face_revision(repo, revision)?;
            }
            return Ok(None);
        }
        result => result?,
    };
    let files = entries.iter().filter_map(|entry| match entry {
        RepoTreeEntry::File { path, .. } => Some(path.as_str()),
        RepoTreeEntry::Directory { .. } => None,
    });
    Ok(latest_hugging_face_model_version(config_slug_dir, files))
}

/// downloads a `metadata.json` into the Hugging Face cache and returns its cached path, or `None` if it is not in
/// the repo, so other storages are searched.
fn download_hugging_face_metadata(
    repo: &HFRepositorySync<RepoTypeModel>,
    revision: Option<&str>,
    metadata_path: &str, // the repo path of the `metadata.json`
) -> Result<Option<PathBuf>, PredictionModelStorageError> {
    match repo
        .download_file()
        .filename(metadata_path)
        .maybe_revision(revision)
        .send()
    {
        // the SDK reports any 404 as `EntryNotFound`, including one for a missing repo or revision, so those are
        // ruled out first.
        Err(HFError::EntryNotFound { .. }) => {
            check_hugging_face_revision(repo, revision)?;
            Ok(None)
        }
        result => Ok(Some(result?)),
    }
}

/// downloads the files a cached `metadata.json` needs: its estimator file, or each model a composite entry points to.
fn download_model_files(
    repo: &HFRepositorySync<RepoTypeModel>,
    subfolder: &str,
    version_dir: &str,    // the repo directory containing `metadata.json`
    metadata_path: &Path, // the cached `metadata.json`
    commit: Option<&str>,
) -> Result<(), PredictionModelStorageError> {
    let metadata = read_metadata(metadata_path)?;
    match read_composite(&metadata, metadata_path)? {
        None => download_estimator_file(repo, &metadata, metadata_path, version_dir, commit),
        // a composite entry has no model file of its own. the energy model builder reads the models it points to
        // from the same library, so cache each of them at its library path.
        Some(composite) => composite
            .model_references()
            .into_iter()
            .try_for_each(|reference| {
                let reference_dir = referenced_version_dir(subfolder, reference)?;
                download_model_with_metadata(repo, &reference_dir, commit)
            }),
    }
}

/// returns an error if the repo or revision does not exist on the Hub. called after a 404 so that a misconfigured
/// `repo_id` or `revision` is reported instead of silently falling through to the next storage.
fn check_hugging_face_revision(
    repo: &HFRepositorySync<RepoTypeModel>,
    revision: Option<&str>,
) -> Result<(), PredictionModelStorageError> {
    match repo.info().maybe_revision(revision).send() {
        Err(e @ (HFError::RepoNotFound { .. } | HFError::RevisionNotFound { .. })) => Err(e.into()),
        // other failures, e.g. being offline after a cached miss, don't disprove the miss
        _ => Ok(()),
    }
}

/// returns a repo path below `subfolder`. Hugging Face repo paths are '/'-separated
fn hugging_face_repo_path(subfolder: &str, relative_path: &Path) -> String {
    Path::new(subfolder)
        .join(relative_path)
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .map(|component| component.as_os_str().to_string_lossy())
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

#[cfg(test)]
mod tests {
    use super::*;

    /// a config published in the Hugging Face model library
    const HUGGING_FACE_CONFIG: &str = "toyota/camry_ice/2016/rf_b80965c8";

    /// finds a model in the default Hugging Face model library
    fn find_default(id: &str) -> PathBuf {
        let relative_model_path = RelativeModelPath::try_from(Path::new(id)).unwrap();
        find(
            DEFAULT_REPO_ID,
            None,
            DEFAULT_SUBFOLDER,
            &relative_model_path,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn test_latest_hugging_face_version() {
        let dir = format!("v2/{HUGGING_FACE_CONFIG}");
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
        let path_in_repo = format!("v2/{HUGGING_FACE_CONFIG}/v1/{METADATA_FILE}");
        let cached = Path::new("hub/models--owner--name/snapshots/abc123").join(&path_in_repo);
        assert_eq!(snapshot_commit(&cached, &path_in_repo), Some("abc123"));
    }

    #[test]
    #[ignore = "requires network access to huggingface.co"]
    fn test_find_downloads_model() {
        let pinned = find_default(&format!("{HUGGING_FACE_CONFIG}/v1"));
        assert!(pinned.ends_with(
            Path::new("v2")
                .join(HUGGING_FACE_CONFIG)
                .join("v1")
                .join(METADATA_FILE)
        ));
        let latest = find_default(HUGGING_FACE_CONFIG);
        for metadata in [pinned, latest] {
            assert!(metadata.is_file());
            assert!(metadata.with_file_name("model.onnx").is_file());
        }
    }

    #[test]
    #[ignore = "requires network access to huggingface.co"]
    fn test_find_downloads_composite_models() {
        let metadata = find_default("chevrolet/volt_phev/2016/rf_c3326385/v1");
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
}
