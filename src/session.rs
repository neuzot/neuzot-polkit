use std::ffi::CStr;
use zbus::Connection;
use zbus::zvariant::OwnedObjectPath;

pub fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

pub fn uid_to_username(uid: u32) -> Option<String> {
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() || (*pw).pw_name.is_null() {
            return None;
        }
        CStr::from_ptr((*pw).pw_name)
            .to_str()
            .ok()
            .map(ToString::to_string)
    }
}

/// Resolve the active logind session ID from `$XDG_SESSION_ID` or `org.freedesktop.login1`.
pub async fn resolve_session_id(system_conn: &Connection) -> Result<String, String> {
    if let Ok(id) = std::env::var("XDG_SESSION_ID")
        && !id.trim().is_empty()
    {
        return Ok(id.trim().to_string());
    }

    let uid = current_uid();
    let user_path = format!("/org/freedesktop/login1/user/_{uid}");
    let proxy = zbus::Proxy::new(
        system_conn,
        "org.freedesktop.login1",
        user_path,
        "org.freedesktop.login1.User",
    )
    .await
    .map_err(|e| format!("failed to create login1 proxy: {e}"))?;

    let (session_id, _path): (String, OwnedObjectPath) = proxy
        .get_property("Display")
        .await
        .map_err(|e| format!("failed to query login1 User.Display: {e}"))?;

    if session_id.is_empty() {
        return Err("login1 returned empty session ID".to_string());
    }
    Ok(session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_current_user_name() {
        let uid = current_uid();
        let name = uid_to_username(uid).expect("current uid must resolve to a username");
        assert!(!name.is_empty());
    }
}
