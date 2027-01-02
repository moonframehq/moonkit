use {
    crate::{Error, Result},
    serde::{Deserialize, Serialize},
    std::{fmt, str::FromStr},
};

const MAX_LENGTH: usize = 64;

/// Identifies one boot of this machine. Two equal IDs mean that it has not
/// restarted in between, so what the kernel accepted was not lost.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BootId(String);

impl BootId {
    /// Read the current boot's ID: `/proc/sys/kernel/random/boot_id` on Linux
    /// and `kern.bootsessionuuid` on macOS. Fails on other platforms. Pass
    /// `None` to the handles then, which holds sessions rather than trusting
    /// them.
    pub fn current() -> Result<Self> {
        platform::read()?.trim().parse()
    }
}

impl FromStr for BootId {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let valid = text.len() <= MAX_LENGTH
            && text
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            // An empty or all-zero ID would look the same after a restart.
            && text.bytes().any(|byte| byte != b'-' && byte != b'0');
        if !valid {
            return Err(Error::InvalidBootId);
        }
        Ok(Self(text.to_ascii_lowercase()))
    }
}

impl TryFrom<String> for BootId {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<BootId> for String {
    fn from(boot: BootId) -> Self {
        boot.0
    }
}

impl fmt::Display for BootId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use crate::{Error, Result};

    pub(super) fn read() -> Result<String> {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(Error::BootUnreadable)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use {
        crate::{Error, Result},
        std::{ffi::CStr, io, ptr},
    };

    // The standard library and rustix have no sysctl, and running the sysctl
    // program would start a process each time a session opens.
    #[allow(unsafe_code)]
    pub(super) fn read() -> Result<String> {
        let mut buffer = [0_u8; 64];
        let mut length = buffer.len();
        // SAFETY: the name ends in NUL. `buffer` and `length` outlive the call,
        // and `length` is the buffer's size, which the kernel never exceeds.
        // With a null new value the call only reads.
        let status = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut length,
                ptr::null_mut(),
                0,
            )
        };
        if status != 0 {
            return Err(Error::BootUnreadable(io::Error::last_os_error()));
        }
        let text = CStr::from_bytes_until_nul(&buffer).map_err(|_| Error::InvalidBootId)?;
        Ok(text.to_str().map_err(|_| Error::InvalidBootId)?.to_owned())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use crate::{Error, Result};

    pub(super) fn read() -> Result<String> {
        Err(Error::BootUnsupported)
    }
}
