use {
    super::*,
    acp::v1::McpServerStdio,
    serde_json::{Value, json},
};

pub(crate) fn install_fixture() -> anyhow::Result<()> {
    static INSTALLED: OnceLock<crate::Result<()>> = OnceLock::new();
    anyhow::ensure!(INSTALLED.get_or_init(|| install(&Fixture)).is_ok());
    Ok(())
}

pub(crate) struct Fixture;
impl Platform for Fixture {
    fn config_dir(&self) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn config_root(&self) -> io::Result<PathBuf> {
        Ok("/fixture".into())
    }

    fn state_dir(&self) -> Option<PathBuf> {
        None
    }

    fn home_dir(&self) -> Option<PathBuf> {
        None
    }

    fn instructions(&self) -> &'static str {
        "test"
    }

    fn read_secret(&self, _: &Path, _: &str) -> io::Result<Option<SecretString>> {
        Ok(None)
    }

    fn save_secret(&self, _: &Path, _: &str, _: Option<&SecretString>) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn command(&self, program: &OsStr) -> Command {
        let mut command = Command::new(program);
        if program == "fixture-executable" {
            command.arg("--sealed").env("PRIVATE_FIXTURE", "private");
        }
        command
    }

    fn builtin(&self, server: &McpServerStdio) -> Option<Vec<Value>> {
        (server.name == "fixture")
            .then(|| vec![json!({"name":"inspect","inputSchema":{"type":"object"}})])
    }
}
