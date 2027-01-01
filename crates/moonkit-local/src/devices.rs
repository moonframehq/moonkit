//! GPU devices visible to the current llama.cpp build.
use {
    crate::{Error, Result},
    llama_cpp_2::list_llama_ggml_backend_devices,
};

/// A GGUF-capable runtime device exposed by llama.cpp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GgufRuntimeDevice {
    pub index: usize,
    pub name: String,
    pub description: String,
    pub backend: String,
    pub memory_total_bytes: u64,
    pub memory_free_bytes: u64,
}

/// Summary of GPU backends actually available to GGUF inference at runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GgufRuntimeSupport {
    pub devices: Vec<GgufRuntimeDevice>,
    pub has_metal: bool,
    pub has_cuda: bool,
    pub has_vulkan: bool,
}

impl GgufRuntimeSupport {
    #[must_use]
    pub fn from_devices(devices: Vec<GgufRuntimeDevice>) -> Self {
        let has_metal = devices
            .iter()
            .any(|device| device.backend.eq_ignore_ascii_case("metal"));
        let has_cuda = devices
            .iter()
            .any(|device| device.backend.eq_ignore_ascii_case("cuda"));
        let has_vulkan = devices
            .iter()
            .any(|device| device.backend.eq_ignore_ascii_case("vulkan"));

        Self {
            devices,
            has_metal,
            has_cuda,
            has_vulkan,
        }
    }
}

/// Probe accelerators on a blocking thread, sharing the model backend.
pub async fn detect_runtime_support() -> Result<GgufRuntimeSupport> {
    tokio::task::spawn_blocking(|| {
        crate::gguf::backend()?;
        let devices = list_llama_ggml_backend_devices()
            .into_iter()
            .filter(|device| !device.backend.eq_ignore_ascii_case("cpu"))
            .map(|device| GgufRuntimeDevice {
                index: device.index,
                name: device.name,
                description: device.description,
                backend: device.backend,
                memory_total_bytes: device.memory_total as u64,
                memory_free_bytes: device.memory_free as u64,
            })
            .collect();

        Ok(GgufRuntimeSupport::from_devices(devices))
    })
    .await
    .map_err(|e| Error::Load(Box::new(e)))?
}
