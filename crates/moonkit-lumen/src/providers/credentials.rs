//! Only the embedding application chooses how credentials are stored.
use {
    secrecy::SecretString,
    std::{io, path::Path},
};
pub(super) const LIMIT: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("Credential store unavailable")]
pub(crate) struct Error(#[from] io::Error);

#[derive(Clone, Copy)]
pub(super) enum Store {
    Application,
    #[cfg(test)]
    File,
}

impl Store {
    pub(super) fn read(self, dir: &Path, name: &str) -> Result<Option<SecretString>, Error> {
        match self {
            Self::Application => Ok(crate::platform::required()?.read_secret(dir, name)?),
            #[cfg(test)]
            Self::File => match std::fs::read_to_string(dir.join(format!("{name}.secret"))) {
                Ok(value) => Ok(Some(value.into())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            },
        }
    }

    pub(super) fn save(
        self,
        dir: &Path,
        name: &str,
        value: Option<&SecretString>,
    ) -> Result<(), Error> {
        match self {
            Self::Application => Ok(crate::platform::required()?.save_secret(dir, name, value)?),
            #[cfg(test)]
            Self::File => {
                use secrecy::ExposeSecret;
                let path = dir.join(format!("{name}.secret"));
                if let Some(value) = value {
                    crate::private_file::prepare(&path).map_err(io::Error::other)?;
                    std::fs::write(path, value.expose_secret())?;
                } else if let Err(e) = std::fs::remove_file(path)
                    && e.kind() != io::ErrorKind::NotFound
                {
                    return Err(e.into());
                }
                Ok(())
            },
        }
    }
}
