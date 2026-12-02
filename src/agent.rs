use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, Notify};
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, DBusError, interface, proxy};

use crate::helper::{HelperOutcome, run_polkit_helper};
use crate::session::{current_uid, uid_to_username};
use crate::ui::AuthUiBackend;

pub const AGENT_OBJECT_PATH: &str = "/org/neuzot/PolkitAgent";

pub type Subject = (String, HashMap<String, Value<'static>>);
pub type Identity = (String, HashMap<String, OwnedValue>);

#[derive(Debug, DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub enum PolkitError {
    Failed(String),
    Cancelled(String),
}

#[proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
pub trait Authority {
    fn register_authentication_agent(
        &self,
        subject: Subject,
        locale: &str,
        object_path: &str,
    ) -> zbus::Result<()>;

    fn unregister_authentication_agent(
        &self,
        subject: Subject,
        object_path: &str,
    ) -> zbus::Result<()>;
}

pub struct NeuzotPolkitAgent {
    ui: Arc<dyn AuthUiBackend>,
    active: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
}

impl NeuzotPolkitAgent {
    pub fn new(ui: Arc<dyn AuthUiBackend>) -> Self {
        Self {
            ui,
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn pick_username(identities: &[Identity]) -> Option<String> {
        let my_uid = current_uid();
        let mut fallback_uid: Option<u32> = None;

        for (kind, details) in identities {
            if kind != "unix-user" {
                continue;
            }
            if let Some(uid) = details.get("uid").and_then(|v| u32::try_from(v).ok()) {
                if uid == my_uid {
                    return uid_to_username(uid);
                }
                if fallback_uid.is_none() {
                    fallback_uid = Some(uid);
                }
            }
        }
        fallback_uid.and_then(uid_to_username).or_else(|| uid_to_username(my_uid))
    }
}

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl NeuzotPolkitAgent {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<Identity>,
    ) -> Result<(), PolkitError> {
        let username = Self::pick_username(&identities).ok_or_else(|| {
            PolkitError::Failed("No valid unix-user identity provided".to_string())
        })?;

        let cancel = Arc::new(Notify::new());
        {
            let mut map = self.active.lock().await;
            map.insert(cookie.clone(), Arc::clone(&cancel));
        }

        let outcome = run_polkit_helper(
            self.ui.as_ref(),
            &action_id,
            &message,
            &username,
            &cookie,
            cancel,
        )
        .await;

        {
            let mut map = self.active.lock().await;
            map.remove(&cookie);
        }

        match outcome {
            Ok(HelperOutcome::Success) => Ok(()),
            Ok(HelperOutcome::Cancelled) => {
                Err(PolkitError::Cancelled("Authentication cancelled".to_string()))
            }
            Ok(HelperOutcome::Failure) => {
                Err(PolkitError::Failed("Authentication failed".to_string()))
            }
            Err(err) => Err(PolkitError::Failed(err)),
        }
    }

    async fn cancel_authentication(&self, cookie: String) -> Result<(), PolkitError> {
        let notify = {
            let mut map = self.active.lock().await;
            map.remove(&cookie)
        };
        if let Some(n) = notify {
            n.notify_one();
        }
        Ok(())
    }
}

pub fn make_session_subject(session_id: String) -> Subject {
    let mut details: HashMap<String, Value<'static>> = HashMap::new();
    details.insert("session-id".to_string(), Value::from(session_id));
    ("unix-session".to_string(), details)
}

pub async fn register_agent(
    conn: &Connection,
    session_id: String,
    locale: &str,
) -> zbus::Result<()> {
    let proxy = AuthorityProxy::new(conn).await?;
    proxy
        .register_authentication_agent(make_session_subject(session_id), locale, AGENT_OBJECT_PATH)
        .await
}

pub async fn unregister_agent(conn: &Connection, session_id: String) -> zbus::Result<()> {
    let proxy = AuthorityProxy::new(conn).await?;
    proxy
        .unregister_authentication_agent(make_session_subject(session_id), AGENT_OBJECT_PATH)
        .await
}
