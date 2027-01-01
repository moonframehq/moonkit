use {
    crate::{Error, Result},
    moonkit_provider_setup::local::{Hardware, MemoryTier},
};

#[cfg(any(feature = "gguf", feature = "mlx"))]
pub(crate) mod registry;

/// Physical memory and platform information for local model selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemInfo {
    pub total_ram_bytes: u64,
    pub available_ram_bytes: u64,
    pub is_apple_silicon: bool,
}

impl SystemInfo {
    /// Query physical memory off the executor thread. Linux containers
    /// may report zero via sysinfo even when procfs is available.
    pub async fn detect() -> Result<Self> {
        tokio::task::spawn_blocking(|| {
            let mut system = sysinfo::System::new();
            system.refresh_memory();
            let mut memory = (system.total_memory(), system.available_memory());
            if cfg!(target_os = "linux")
                && memory.0 == 0
                && let Ok(info) = std::fs::read_to_string("/proc/meminfo")
                && let Some(total) = meminfo_bytes(&info, "MemTotal:")
            {
                memory = (
                    total,
                    meminfo_bytes(&info, "MemAvailable:").unwrap_or_default(),
                );
            }
            Self {
                total_ram_bytes: memory.0,
                available_ram_bytes: memory.1,
                is_apple_silicon: cfg!(all(target_os = "macos", target_arch = "aarch64")),
            }
        })
        .await
        .map_err(|e| Error::Load(Box::new(e)))
    }

    #[must_use]
    pub fn total_ram_gb(&self) -> u32 {
        (self.total_ram_bytes >> 30) as u32
    }

    #[must_use]
    pub fn available_ram_gb(&self) -> u32 {
        (self.available_ram_bytes >> 30) as u32
    }

    #[must_use]
    pub fn memory_tier(&self) -> MemoryTier {
        MemoryTier::for_ram_gb(self.total_ram_gb())
    }
}

fn meminfo_bytes(info: &str, key: &str) -> Option<u64> {
    let value = info.lines().find_map(|line| line.strip_prefix(key))?;
    value
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

/// Detect installed backends and physical memory off the executor thread.
pub async fn detect_hardware() -> Result<Hardware> {
    let total_ram_gb = SystemInfo::detect().await?.total_ram_gb();
    #[cfg(feature = "gguf")]
    let gguf_available = crate::detect_runtime_support().await.is_ok();
    #[cfg(not(feature = "gguf"))]
    let gguf_available = false;
    #[cfg(feature = "mlx")]
    let mlx_available = crate::mlx::interpreter(None).await.is_ok();
    #[cfg(not(feature = "mlx"))]
    let mlx_available = false;
    Ok(Hardware {
        total_ram_gb,
        gguf_available,
        mlx_available,
    })
}
