use crate::{Binary, install::CODEX_VERSION};

/// Architectures recognized by the Unix installers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X64,
    Arm64,
}

/// Linux ABI reported by the caller. Only Antigravity rejects musl.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Libc {
    Glibc,
    Musl,
}

/// A remote or local target, never inferred from the build machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Linux(Arch, Libc),
    Darwin(Arch),
}

impl Target {
    /// Resolve literal uname -s and -m values. The Linux ABI is ignored on macOS.
    #[must_use]
    pub fn from_uname(os: &str, machine: &str, linux: Libc) -> Option<Self> {
        let arch = match machine {
            "x86_64" | "amd64" => Arch::X64,
            "aarch64" | "arm64" => Arch::Arm64,
            _ => return None,
        };
        match os {
            "Linux" => Some(Self::Linux(arch, linux)),
            "Darwin" => Some(Self::Darwin(arch)),
            _ => None,
        }
    }
}

/// Layout relative to the user's .local prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Layout {
    /// Raw executable for bin, mode 0755.
    Executable,
    /// Single tar.gz member for bin, named after [Binary::program].
    TarMember(String),
    /// Single flattened ZIP member for bin, mode 0755.
    ZipMember(&'static str),
    /// Tar.gz with the first component stripped into the prefix (Node).
    TarPrefix,
    /// Tar.gz with the first component stripped into bin (uv).
    TarBin,
}

/// An exact release artifact. The digest covers the download before unpacking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    /// Version as published, without the release tag prefix.
    pub version: &'static str,
    /// Full artifact URL for the selected target.
    pub url: String,
    /// Lowercase hexadecimal SHA-256 pin.
    pub sha256: &'static str,
    /// How the host should interpret the verified artifact.
    pub layout: Layout,
}

impl Binary {
    /// Select a pin for a missing program. No fallback to an unverified build.
    /// The scripts select the GNU uv archive even on musl.
    #[must_use]
    pub fn download(self, target: Target) -> Option<Download> {
        use {
            Arch::{Arm64, X64},
            Target::{Darwin, Linux},
        };

        let sha256 = match (self, target) {
            (Self::Node, Darwin(_)) | (Self::Antigravity, Linux(_, Libc::Musl)) => return None,
            (Self::Node, Linux(X64, _)) => {
                "c54118104acc524633b5abe106bbf44a53126ec8b4e5fa105cb92b5d7de8a1a1"
            },
            (Self::Node, Linux(Arm64, _)) => {
                "8bd3dc69eee8f3f226315a80d7d1d4faccf217a4c8fae500168ac2e38f3bdba3"
            },
            (Self::Claude, Linux(X64, _)) => {
                "a2df1f41bb00250992926420d0063f89b127cb81abdd284dbefb80c50ff1d026"
            },
            (Self::Claude, Linux(Arm64, _)) => {
                "50c305fcb8912851ce774429131d94ed6f84edbe3d8d0ed7a59dade5d893acc0"
            },
            (Self::Claude, Darwin(Arm64)) => {
                "5b8214f8f082f3187420b27b4063b9b4f4d9412cd66ea436d6d1966ad582700f"
            },
            (Self::Claude, Darwin(X64)) => {
                "3ceb285194091d45b150561ac5d58ab5a58cddcdc6d086f883039a652c037cfa"
            },
            (Self::Codex, Linux(X64, _)) => {
                "f724403204e9c42ce4d4f7d4a3de15b1d7aadb267cd0dd86e1f8d6e6da54aca1"
            },
            (Self::Codex, Linux(Arm64, _)) => {
                "0e9d1672dababe7ff0acdb78126d44faefaba7481805e7f1adad6f96e371275f"
            },
            (Self::Codex, Darwin(Arm64)) => {
                "129aec211a2fcaffc7292fca4b7d9a413daa87b1cb562b83b31ed3058bb222d0"
            },
            (Self::Codex, Darwin(X64)) => {
                "aa52912c59d71e6bfd61ec8af2b5da193a36a333fb54bb81cc2a51da45d5957c"
            },
            (Self::Opencode, Linux(X64, _)) => {
                "51a439e5522d4dd05c2ac8e97cf3cfddeffdc3d4116f644acb901741d940fdff"
            },
            (Self::Opencode, Linux(Arm64, _)) => {
                "d9728b00903624972871c9c19d5c66a1851f8499d532c93666acf5a465454a5e"
            },
            (Self::Opencode, Darwin(Arm64)) => {
                "97077ee772f5ec5f6a5ab9c8365b1022c3fe83368f4aec83d38eb544dfb3400e"
            },
            (Self::Opencode, Darwin(X64)) => {
                "22dd67fc7d02acae1e9d0a3241fc39212aad43357bfee97bd2344f8da2bf1c86"
            },
            (Self::Uv, Linux(X64, _)) => {
                "f5721ccf97321af0b405ca7d615a830a332848e3dfb293bcd93e95c829ab37a9"
            },
            (Self::Uv, Linux(Arm64, _)) => {
                "0fde2c32458c8679c6abfd391a99a3c313527d777859ac2331aa9882bff0aa9e"
            },
            (Self::Uv, Darwin(Arm64)) => {
                "9e859ab62a9ad9a37ad8f33bb6982fd1529f1d6cd166355b77eb30fec703a5e5"
            },
            (Self::Uv, Darwin(X64)) => {
                "3d03adbdd9f943190a6cc21042396d084f5389a2f2fdeea947616ed8f39d90f5"
            },
            (Self::Antigravity, Linux(X64, _)) => {
                "67034c90fbd89a50bf474a1031c2aef8a4af9233ee9bab085a103636cd417ff0"
            },
            (Self::Antigravity, Linux(Arm64, _)) => {
                "eeade1b2b4f13bb950c1eceea202ba3ed3476ddc09a356ee442c711293361564"
            },
            (Self::Antigravity, Darwin(Arm64)) => {
                "3efb2d78bd8f0d22fa8114b04c915b242511fe7c857ebba16ab70a7126fa5ad8"
            },
            (Self::Antigravity, Darwin(X64)) => {
                "9429e0cc40d6c7cca1318101afb1896cfd5ac841b27ae7100b5293fa034ef5d7"
            },
        };
        let (os, arch, gnu, musl, agy) = match target {
            Linux(X64, _) => (
                "linux",
                "x64",
                "x86_64-unknown-linux-gnu",
                "x86_64-unknown-linux-musl",
                "linux-x64/cli_linux_x64",
            ),
            Linux(Arm64, _) => (
                "linux",
                "arm64",
                "aarch64-unknown-linux-gnu",
                "aarch64-unknown-linux-musl",
                "linux-arm/cli_linux_arm64",
            ),
            Darwin(Arm64) => (
                "darwin",
                "arm64",
                "aarch64-apple-darwin",
                "aarch64-apple-darwin",
                "darwin-arm/cli_mac_arm64",
            ),
            Darwin(X64) => (
                "darwin",
                "x64",
                "x86_64-apple-darwin",
                "x86_64-apple-darwin",
                "darwin-x64/cli_mac_x64",
            ),
        };
        let version = match self {
            Self::Claude => "2.1.332",
            Self::Codex => CODEX_VERSION,
            Self::Node => "22.23.5",
            Self::Antigravity => "1.6.4-4620199824064512",
            Self::Opencode => "2.4.5",
            Self::Uv => "0.13.13",
        };
        let (url, layout) = match self {
            Self::Claude => (
                format!(
                    "https://downloads.claude.ai/claude-code-releases/{version}/{os}-{arch}/claude"
                ),
                Layout::Executable,
            ),
            Self::Codex => (
                format!(
                    "https://github.com/openai/codex/releases/download/rust-v{version}/codex-{musl}.tar.gz"
                ),
                Layout::TarMember(format!("codex-{musl}")),
            ),
            Self::Node => (
                format!("https://nodejs.org/dist/v{version}/node-v{version}-linux-{arch}.tar.gz"),
                Layout::TarPrefix,
            ),
            Self::Antigravity => (
                format!(
                    "https://storage.googleapis.com/antigravity-public/antigravity-cli/{version}/{agy}.tar.gz"
                ),
                Layout::TarMember("antigravity".into()),
            ),
            Self::Opencode => {
                let (ext, layout) = match target {
                    Linux(..) => ("tar.gz", Layout::TarMember("opencode".into())),
                    Darwin(_) => ("zip", Layout::ZipMember("opencode")),
                };
                (
                    format!(
                        "https://github.com/anomalyco/opencode/releases/download/v{version}/opencode-{os}-{arch}.{ext}"
                    ),
                    layout,
                )
            },
            Self::Uv => (
                format!(
                    "https://github.com/astral-sh/uv/releases/download/{version}/uv-{gnu}.tar.gz"
                ),
                Layout::TarBin,
            ),
        };
        Some(Download {
            version,
            url,
            sha256,
            layout,
        })
    }
}
