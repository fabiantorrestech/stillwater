//! On-device classification with an ONNX model (pure-Rust `tract`, CPU).

use std::path::Path;

use anyhow::{Context, Result, bail};
use image::RgbImage;
use image::imageops::FilterType;
use serde::Deserialize;
use tract_onnx::prelude::*;

/// `model.json` next to the `.onnx` file.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelSpec {
    pub file: String,
    pub size: u32,
    pub mean: [f32; 3],
    pub std: [f32; 3],
    pub labels: Vec<String>,
    /// Labels that count as unsafe; their probabilities are summed.
    pub unsafe_labels: Vec<String>,
}

type Plan = Arc<TypedRunnableModel>;

pub struct LocalClassifier {
    spec: ModelSpec,
    plan: Plan,
    unsafe_idx: Vec<usize>,
}

impl std::fmt::Debug for LocalClassifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalClassifier")
            .field("file", &self.spec.file)
            .finish_non_exhaustive()
    }
}

impl LocalClassifier {
    pub fn load(dir: &Path) -> Result<Self> {
        let spec: ModelSpec = serde_json::from_slice(
            &std::fs::read(dir.join("model.json")).context("reading model.json")?,
        )?;
        let s = spec.size as usize;
        let model = tract_onnx::onnx()
            .model_for_path(dir.join(&spec.file))
            .with_context(|| format!("loading {}", spec.file))?;
        if std::env::var_os("STILLWATER_VISION_DEBUG").is_some() {
            eprintln!("input facts: {:?}", model.input_fact(0));
        }
        let plan = model
            .with_input_fact(0, f32::fact([1, 3, s, s]).into())?
            .into_optimized()?
            .into_runnable()?;
        let unsafe_idx: Vec<usize> = spec
            .labels
            .iter()
            .enumerate()
            .filter(|(_, l)| spec.unsafe_labels.contains(l))
            .map(|(i, _)| i)
            .collect();
        if unsafe_idx.is_empty() {
            bail!("model.json names no unsafe labels");
        }
        Ok(Self {
            spec,
            plan,
            unsafe_idx,
        })
    }

    /// Probability (0–1) that the image is unsafe.
    pub fn classify(&self, img: &RgbImage) -> Result<f32> {
        let n = self.spec.size;
        let resized = image::imageops::resize(img, n, n, FilterType::Triangle);
        let (m, s) = (self.spec.mean, self.spec.std);
        let size = n as usize;
        let input: Tensor =
            tract_ndarray::Array4::from_shape_fn((1, 3, size, size), |(_, c, y, x)| {
                let v = f32::from(resized.get_pixel(x as u32, y as u32)[c]) / 255.0;
                (v - m[c]) / s[c]
            })
            .into();
        let out = self.plan.run(tvec!(input.into()))?;
        let logits: Vec<f32> = out[0]
            .to_plain_array_view::<f32>()?
            .iter()
            .copied()
            .collect();
        if logits.len() != self.spec.labels.len() {
            bail!(
                "model returned {} scores for {} labels",
                logits.len(),
                self.spec.labels.len()
            );
        }
        let max = logits.iter().copied().fold(f32::MIN, f32::max);
        let exp: Vec<f32> = logits.iter().map(|l| (l - max).exp()).collect();
        let sum: f32 = exp.iter().sum();
        Ok(self.unsafe_idx.iter().map(|i| exp[*i] / sum).sum())
    }
}
