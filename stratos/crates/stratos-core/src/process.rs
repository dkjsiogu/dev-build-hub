use anyhow::{anyhow, bail, Context, Result};
use std::{
    collections::VecDeque,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
    time::timeout,
};

pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
static SUBPROCESSES: Semaphore = Semaphore::const_new(6);

pub(crate) struct Captured {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

impl Captured {
    pub fn checked(self, operation: &str) -> Result<Self> {
        if !self.status.success() {
            let stderr = String::from_utf8_lossy(&self.stderr);
            let message = stderr.trim();
            if message.is_empty() {
                bail!("{operation} failed ({})", self.status);
            }
            bail!("{operation} failed: {message}");
        }
        if self.truncated {
            bail!("{operation} exceeded the output limit");
        }
        Ok(self)
    }
}

pub(crate) async fn capture(
    mut command: Command,
    operation: &str,
    deadline: Duration,
    limit: usize,
    input: Option<&str>,
) -> Result<Captured> {
    let _permit = SUBPROCESSES.acquire().await?;
    let mut child = command
        .kill_on_drop(true)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Could not start {operation}"))?;
    let stdout = child.stdout.take().context("Missing subprocess stdout")?;
    let stderr = child.stderr.take().context("Missing subprocess stderr")?;
    let writer = child.stdin.take();
    let (status, (stdout, truncated), (stderr, _), ()) = timeout(deadline, async {
        tokio::try_join!(
            child.wait(),
            tail(stdout, limit),
            tail(stderr, 32 * 1024),
            async {
                if let (Some(mut writer), Some(input)) = (writer, input) {
                    if let Err(error) = writer.write_all(input.as_bytes()).await {
                        if error.kind() != std::io::ErrorKind::BrokenPipe {
                            return Err(error);
                        }
                    }
                }
                Ok(())
            }
        )
    })
    .await
    .map_err(|_| anyhow!("{operation} timed out"))?
    .with_context(|| format!("Could not read {operation} output"))?;
    Ok(Captured {
        status,
        stdout,
        stderr,
        truncated,
    })
}

async fn tail(
    mut reader: impl AsyncRead + Unpin,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buffer = [0; 8192];
    let mut captured = VecDeque::new();
    let mut truncated = false;
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let overflow = (captured.len() + count).saturating_sub(limit);
        let dropped = overflow.min(captured.len());
        captured.drain(..dropped);
        captured.extend(&buffer[overflow - dropped..count]);
        truncated |= overflow > 0;
    }
    Ok((captured.into(), truncated))
}
