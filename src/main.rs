mod agent;
mod helper;
mod prompt;
mod session;
mod ui;

use std::process::ExitCode;
use std::sync::Arc;
use tokio::signal::unix::{SignalKind, signal};

use agent::{AGENT_OBJECT_PATH, NeuzotPolkitAgent, register_agent, unregister_agent};
use session::resolve_session_id;
use ui::KittyPromptBackend;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.first().map(String::as_str) == Some("prompt") {
        match prompt::parse_prompt_args(&args[1..]) {
            Ok(cli) => match prompt::run_prompt(cli) {
                Ok(true) => return ExitCode::SUCCESS,
                Ok(false) => return ExitCode::from(1),
                Err(e) => {
                    eprintln!("[neuzot-polkit] prompt failed: {e}");
                    return ExitCode::from(2);
                }
            },
            Err(e) => {
                eprintln!("[neuzot-polkit] {e}");
                return ExitCode::from(2);
            }
        }
    }

    if let Err(e) = serve_agent().await {
        eprintln!("[neuzot-polkit] fatal: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

async fn serve_agent() -> Result<(), String> {
    let ui = Arc::new(KittyPromptBackend::new());
    let agent = NeuzotPolkitAgent::new(ui);

    let conn = zbus::connection::Builder::system()
        .map_err(|e| format!("system bus builder error: {e}"))?
        .serve_at(AGENT_OBJECT_PATH, agent)
        .map_err(|e| format!("serve_at error: {e}"))?
        .build()
        .await
        .map_err(|e| format!("system bus connect error: {e}"))?;

    let session_id = resolve_session_id(&conn).await?;
    let locale = std::env::var("LANG").unwrap_or_else(|_| "en_US.UTF-8".to_string());

    register_agent(&conn, session_id.clone(), &locale)
        .await
        .map_err(|e| format!("RegisterAuthenticationAgent failed: {e}"))?;

    eprintln!(
        "[neuzot-polkit] registered at {AGENT_OBJECT_PATH} for session {session_id}"
    );

    let mut sigterm =
        signal(SignalKind::terminate()).map_err(|e| format!("sigterm setup error: {e}"))?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
    }

    let _ = unregister_agent(&conn, session_id).await;
    Ok(())
}
