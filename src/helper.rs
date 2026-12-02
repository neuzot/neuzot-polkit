use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

use crate::ui::{AuthPromptOutcome, AuthPromptRequest, AuthUiBackend};

const HELPER_CANDIDATES: &[&str] = &[
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-1/polkit-agent-helper-1",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperOutcome {
    Success,
    Failure,
    Cancelled,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HelperLine {
    PromptEchoOff(String),
    PromptEchoOn(String),
    ErrorMsg(String),
    TextInfo(String),
    Success,
    Failure,
    Other,
}

pub fn parse_helper_line(line: &str) -> HelperLine {
    let trimmed = line.trim();
    if trimmed == "SUCCESS" {
        return HelperLine::Success;
    }
    if trimmed == "FAILURE" {
        return HelperLine::Failure;
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_OFF") {
        return HelperLine::PromptEchoOff(rest.trim().to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_PROMPT_ECHO_ON") {
        return HelperLine::PromptEchoOn(rest.trim().to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_ERROR_MSG") {
        return HelperLine::ErrorMsg(rest.trim().to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("PAM_TEXT_INFO") {
        return HelperLine::TextInfo(rest.trim().to_string());
    }
    HelperLine::Other
}

fn find_helper_binary() -> Result<&'static str, String> {
    HELPER_CANDIDATES
        .iter()
        .copied()
        .find(|p| std::path::Path::new(p).exists())
        .ok_or_else(|| "polkit-agent-helper-1 binary not found".to_string())
}

pub async fn run_polkit_helper(
    ui: &dyn AuthUiBackend,
    action_id: &str,
    message: &str,
    username: &str,
    cookie: &str,
    cancel: Arc<Notify>,
) -> Result<HelperOutcome, String> {
    let helper = find_helper_binary()?;
    let mut child = Command::new(helper)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn {helper}: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "failed to capture helper stdin".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture helper stdout".to_string())?;

    stdin
        .write_all(format!("{cookie}\n").as_bytes())
        .await
        .map_err(|e| format!("failed to write cookie to helper: {e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("failed to flush cookie: {e}"))?;

    let mut reader = BufReader::new(stdout).lines();
    let mut pending_notice: Option<String> = None;

    loop {
        let next_line = tokio::select! {
            res = reader.next_line() => res.map_err(|e| format!("helper stdout read error: {e}"))?,
            _ = cancel.notified() => {
                let _ = child.kill().await;
                return Ok(HelperOutcome::Cancelled);
            }
        };

        let Some(line) = next_line else {
            let status = child.wait().await.map_err(|e| e.to_string())?;
            return Ok(if status.success() {
                HelperOutcome::Success
            } else {
                HelperOutcome::Failure
            });
        };

        match parse_helper_line(&line) {
            HelperLine::Success => {
                let _ = child.wait().await;
                return Ok(HelperOutcome::Success);
            }
            HelperLine::Failure => {
                let _ = child.wait().await;
                return Ok(HelperOutcome::Failure);
            }
            HelperLine::ErrorMsg(msg) | HelperLine::TextInfo(msg) => {
                pending_notice = Some(msg);
            }
            HelperLine::PromptEchoOff(prompt) => {
                let req = AuthPromptRequest {
                    action_id: action_id.to_string(),
                    message: message.to_string(),
                    username: username.to_string(),
                    prompt_text: if prompt.is_empty() {
                        "Password:".to_string()
                    } else {
                        prompt
                    },
                    echo_on: false,
                    info_or_error: pending_notice.take(),
                };
                match ui.prompt(req, Arc::clone(&cancel)).await? {
                    AuthPromptOutcome::Submitted(secret) => {
                        stdin
                            .write_all(format!("{secret}\n").as_bytes())
                            .await
                            .map_err(|e| format!("failed to write password: {e}"))?;
                        stdin
                            .flush()
                            .await
                            .map_err(|e| format!("failed to flush password: {e}"))?;
                    }
                    AuthPromptOutcome::Cancelled => {
                        let _ = child.kill().await;
                        return Ok(HelperOutcome::Cancelled);
                    }
                }
            }
            HelperLine::PromptEchoOn(prompt) => {
                let req = AuthPromptRequest {
                    action_id: action_id.to_string(),
                    message: message.to_string(),
                    username: username.to_string(),
                    prompt_text: prompt,
                    echo_on: true,
                    info_or_error: pending_notice.take(),
                };
                match ui.prompt(req, Arc::clone(&cancel)).await? {
                    AuthPromptOutcome::Submitted(val) => {
                        stdin
                            .write_all(format!("{val}\n").as_bytes())
                            .await
                            .map_err(|e| format!("failed to write response: {e}"))?;
                        stdin
                            .flush()
                            .await
                            .map_err(|e| format!("failed to flush response: {e}"))?;
                    }
                    AuthPromptOutcome::Cancelled => {
                        let _ = child.kill().await;
                        return Ok(HelperOutcome::Cancelled);
                    }
                }
            }
            HelperLine::Other => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_polkit_helper_protocol_lines() {
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_OFF Password: "),
            HelperLine::PromptEchoOff("Password:".to_string())
        );
        assert_eq!(
            parse_helper_line("PAM_ERROR_MSG Authentication failure"),
            HelperLine::ErrorMsg("Authentication failure".to_string())
        );
        assert_eq!(parse_helper_line("SUCCESS\n"), HelperLine::Success);
        assert_eq!(parse_helper_line("FAILURE"), HelperLine::Failure);
    }
}
