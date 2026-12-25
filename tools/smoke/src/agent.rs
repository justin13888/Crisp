//! The cook's agent: the real `crisp-mcp` binary, over stdio.

use std::path::Path;

use crisp_core::keystore;
use crisp_core::sign::IdentitySeed;
use eyre::{OptionExt as _, Result, ensure, eyre};
use rmcp::ServiceExt as _;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::{ConfigureCommandExt as _, TokioChildProcess};
use serde_json::Value;

const PASSPHRASE: &str = "a long passphrase";

/// A running `crisp-mcp`, on a machine of its own.
pub struct Agent {
    client: RunningService<RoleClient, ()>,
    /// Its keys and library.
    _home: tempfile::TempDir,
}

/// Writes a file only its owner can read, as `crisp-mcp` insists.
fn write_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

impl Agent {
    /// Starts `binary` with a backup of the identity `seed`, for `username`
    /// on the server at `url`.
    pub async fn start(
        binary: &str,
        url: &str,
        username: &str,
        seed: &IdentitySeed,
    ) -> Result<Self> {
        let home = tempfile::tempdir()?;
        let key = home.path().join("me.crispkey");
        write_secret(&key, &keystore::wrap(seed, PASSPHRASE)?.to_bytes()?)?;
        let passphrase = home.path().join("passphrase");
        write_secret(&passphrase, PASSPHRASE.as_bytes())?;
        let command = tokio::process::Command::new(binary).configure(|cmd| {
            cmd.env_clear()
                .env("HOME", home.path())
                .env("CRISP_KEY_FILE", &key)
                .env("CRISP_KEY_PASSPHRASE_FILE", &passphrase)
                .env("CRISP_DISPLAY_NAME", "Smoke Cook")
                .env("CRISP_SERVER_URL", url)
                .env("CRISP_SERVER_USERNAME", username)
                .env("CRISP_LOG", "warn");
        });
        let client = ().serve(TokioChildProcess::new(command)?).await?;
        Ok(Self {
            client,
            _home: home,
        })
    }

    async fn result(&self, tool: &'static str, arguments: Value) -> Result<CallToolResult> {
        let arguments = arguments.as_object().ok_or_eyre("not an object")?.clone();
        let call = CallToolRequestParams::new(tool).with_arguments(arguments);
        Ok(self.client.call_tool(call).await?)
    }

    /// Calls `tool`; its structured answer.
    pub async fn call(&self, tool: &'static str, arguments: Value) -> Result<Value> {
        let result = self.result(tool, arguments).await?;
        ensure!(result.is_error != Some(true), "{tool}: {result:?}");
        let answer = result.structured_content;
        answer.ok_or_else(|| eyre!("{tool} answered nothing"))
    }

    /// Calls `tool`, which must be refused; the reason.
    pub async fn refused(&self, tool: &'static str, arguments: Value) -> Result<String> {
        let result = self.result(tool, arguments).await?;
        ensure!(result.is_error == Some(true), "{tool} was not refused");
        Ok(serde_json::to_string(&result.content)?)
    }

    /// Stops the process.
    pub async fn stop(self) -> Result<()> {
        self.client.cancel().await?;
        Ok(())
    }
}
