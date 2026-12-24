//! `solo robot export-engine`: turns an ultralytics YOLO model (`.pt`) into a TensorRT
//! engine on the robot.
//!
//! A TensorRT engine only runs on the GPU and TensorRT version it was built with, so
//! it has to be built on the robot itself. The engine is written next to the `.pt`,
//! together with a `<name>.engine.toml` that records what it was built from and with.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Folder in solo-core with the vision models.
pub const VISION_DIR: &str = "models/vision";
/// File the export script writes its versions to, in the work folder on the robot.
pub const RESULT_FILE: &str = "solo-export.json";

/// Runs on the robot with system `python3`, in the work folder holding the `.pt`.
/// Arguments: model file, `1` for FP16 or `0` for FP32, image size or empty.
pub const EXPORT_SCRIPT: &str = r##"
import json, os, sys
try:
    import ultralytics
    from ultralytics import YOLO
except ImportError as err:
    sys.exit(f"ultralytics is not available for python3 on the robot: {err}")

model, half, imgsz = sys.argv[1], sys.argv[2] == "1", sys.argv[3]
options = dict(format="engine", device=0, half=half)
if imgsz:
    options["imgsz"] = int(imgsz)
engine = YOLO(model).export(**options)

result = {"engine": os.path.basename(str(engine)), "ultralytics": ultralytics.__version__}
try:
    import tensorrt
    result["tensorrt"] = tensorrt.__version__
except Exception:
    pass
try:
    import torch
    result["torch"] = torch.__version__
    result["gpu"] = torch.cuda.get_device_name(0)
except Exception:
    pass
try:
    with open("/etc/nv_tegra_release") as f:
        result["l4t"] = f.readline().strip().lstrip("# ")
except OSError:
    pass
with open("solo-export.json", "w") as f:
    json.dump(result, f)
"##;

/// What the export script reports.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ExportResult {
    /// File name of the engine in the work folder.
    pub engine: String,
    pub ultralytics: String,
    pub tensorrt: String,
    pub torch: String,
    pub gpu: String,
    pub l4t: String,
}

/// How the engine is built.
#[derive(Debug, Clone, Copy)]
pub struct ExportOptions {
    pub half: bool,
    pub imgsz: Option<u32>,
}

impl ExportOptions {
    /// Arguments for [`EXPORT_SCRIPT`] after the model file.
    pub fn script_args(&self) -> [String; 2] {
        [
            if self.half { "1" } else { "0" }.to_owned(),
            self.imgsz.map(|s| s.to_string()).unwrap_or_default(),
        ]
    }
}

/// Where an engine came from, written next to it as `<name>.engine.toml`.
#[derive(Debug, Serialize)]
pub struct Provenance {
    /// Export time, `YYYYMMDD-HHMMSS` UTC.
    pub exported: String,
    /// The `.pt`, relative to solo-core when it is inside it.
    pub source: String,
    pub source_sha256: String,
    pub sha256: String,
    /// The robot it was built on.
    pub robot: String,
    pub half: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imgsz: Option<u32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gpu: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub l4t: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tensorrt: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub torch: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ultralytics: String,
}

impl Provenance {
    pub fn to_toml(&self, engine_name: &str) -> Result<String> {
        Ok(format!(
            "# Written by `solo robot export-engine`: where {engine_name} comes from.\n\
             # The engine only runs with the GPU and TensorRT version below.\n{}",
            toml::to_string(self)?
        ))
    }
}

/// The `.pt` files in `<core>/models/vision`, sorted.
pub fn vision_models(core: &Path) -> Result<Vec<PathBuf>> {
    let dir = core.join(VISION_DIR);
    let mut models = Vec::new();
    if !dir.is_dir() {
        return Ok(models);
    }
    for entry in fs::read_dir(&dir).with_context(|| format!("could not read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|ext| ext == "pt") {
            models.push(path);
        }
    }
    models.sort();
    Ok(models)
}

/// Finds the model `name`: a path to a `.pt` file, or a model in `<core>/models/vision`
/// with or without `.pt`.
pub fn resolve_model(core: &Path, name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    if path.is_file() {
        if path.extension().is_none_or(|ext| ext != "pt") {
            bail!("{name} is not a .pt file");
        }
        return Ok(path.to_path_buf());
    }
    let dir = core.join(VISION_DIR);
    let file = if name.ends_with(".pt") {
        name.to_owned()
    } else {
        format!("{name}.pt")
    };
    let candidate = dir.join(&file);
    if candidate.is_file() {
        return Ok(candidate);
    }
    let known: Vec<String> = vision_models(core)?
        .iter()
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    if known.is_empty() {
        bail!("no model `{name}`, and {} has no .pt files", dir.display());
    }
    bail!(
        "no model `{name}` in {}. There are: {}",
        dir.display(),
        known.join(", ")
    );
}

/// The model's file stem, which names the engine and the work file on the robot.
/// Limited to characters that are safe in a remote path.
pub fn model_stem(model: &Path) -> Result<String> {
    let stem = model
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stem.is_empty()
        || !stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("`{stem}` is not a usable model name: use letters, digits, `-`, `_` and `.`");
    }
    Ok(stem)
}

/// How to show `model`: relative to solo-core when it is inside it.
pub fn display_source(core: &Path, model: &Path) -> String {
    let core = core.canonicalize().unwrap_or_else(|_| core.to_path_buf());
    let model = model.canonicalize().unwrap_or_else(|_| model.to_path_buf());
    match model.strip_prefix(&core) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => model.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let vision = dir.path().join(VISION_DIR);
        fs::create_dir_all(&vision).unwrap();
        fs::write(vision.join("yolo26n.pt"), "b").unwrap();
        fs::write(vision.join("ball.pt"), "a").unwrap();
        fs::write(vision.join("ball.engine"), "x").unwrap();
        dir
    }

    #[test]
    fn lists_only_pt_files() {
        let core = core();
        let names: Vec<_> = vision_models(core.path())
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["ball.pt", "yolo26n.pt"]);
    }

    #[test]
    fn resolves_names_and_paths() {
        let core = core();
        let expected = core.path().join(VISION_DIR).join("ball.pt");
        assert_eq!(resolve_model(core.path(), "ball").unwrap(), expected);
        assert_eq!(resolve_model(core.path(), "ball.pt").unwrap(), expected);
        assert_eq!(
            resolve_model(core.path(), expected.to_str().unwrap()).unwrap(),
            expected
        );
        assert_eq!(
            display_source(core.path(), &expected),
            "models/vision/ball.pt"
        );

        let err = resolve_model(core.path(), "goal").unwrap_err().to_string();
        assert!(err.contains("ball, yolo26n"), "{err}");
        let engine = core.path().join(VISION_DIR).join("ball.engine");
        assert!(resolve_model(core.path(), engine.to_str().unwrap()).is_err());
    }

    #[test]
    fn rejects_unsafe_stems() {
        assert_eq!(model_stem(Path::new("a/yolo26n.pt")).unwrap(), "yolo26n");
        assert!(model_stem(Path::new("a/my model.pt")).is_err());
        assert!(model_stem(Path::new("a/$(x).pt")).is_err());
    }

    #[test]
    fn script_args_and_result() {
        let fp16 = ExportOptions {
            half: true,
            imgsz: None,
        };
        assert_eq!(fp16.script_args(), ["1", ""]);
        let fp32 = ExportOptions {
            half: false,
            imgsz: Some(320),
        };
        assert_eq!(fp32.script_args(), ["0", "320"]);

        let result: ExportResult =
            serde_json::from_str(r#"{"engine": "ball.engine", "tensorrt": "10.3.0"}"#).unwrap();
        assert_eq!(result.engine, "ball.engine");
        assert_eq!(result.tensorrt, "10.3.0");
        assert!(result.gpu.is_empty());
    }

    #[test]
    fn provenance_skips_unknown_versions() {
        let provenance = Provenance {
            exported: "20261224-120000".into(),
            source: "models/vision/ball.pt".into(),
            source_sha256: "aa".into(),
            sha256: "bb".into(),
            robot: "192.168.10.41".into(),
            half: true,
            imgsz: None,
            gpu: String::new(),
            l4t: "R36 (release), REVISION: 4.3".into(),
            tensorrt: "10.3.0".into(),
            torch: String::new(),
            ultralytics: "8.4.0".into(),
        };
        let text = provenance.to_toml("ball.engine").unwrap();
        assert!(text.starts_with("# Written by `solo robot export-engine`"));
        assert!(text.contains("tensorrt = \"10.3.0\""));
        assert!(!text.contains("gpu"));
        assert!(!text.contains("imgsz"));
    }
}
