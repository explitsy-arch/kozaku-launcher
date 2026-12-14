//! KOZAKU: Discord Rich Presence. Talks to the Discord app on this PC over
//! its local pipe (`\\.\pipe\discord-ipc-N`); nothing goes over the network
//! from here. Discord shows the application's name as "Playing <name>".

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Value, json};

/// Kozaku's own Discord application. Empty until one is registered; the
/// launcher can also pass its own id from Settings.
pub const APP_ID: &str = "";

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;

struct Conn {
    pipe: File,
    app_id: String,
    nonce: u64,
}

static CONN: Mutex<Option<Conn>> = Mutex::new(None);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Presence {
    /// Empty: use [`APP_ID`].
    #[serde(default)]
    pub app_id: String,
    pub details: String,
    pub state: String,
    /// Unix seconds the session started (shows "elapsed").
    pub start: i64,
}

fn write_frame(pipe: &mut File, op: u32, body: &Value) -> io::Result<()> {
    let body = body.to_string();
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&op.to_le_bytes());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body.as_bytes());
    pipe.write_all(&buf)?;
    pipe.flush()
}

fn read_frame(pipe: &mut File) -> io::Result<(u32, Value)> {
    let mut head = [0u8; 8];
    pipe.read_exact(&mut head)?;
    let op = u32::from_le_bytes(head[..4].try_into().unwrap());
    let len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
    if len > 1 << 20 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Discord frame too large"));
    }
    let mut body = vec![0u8; len];
    pipe.read_exact(&mut body)?;
    Ok((op, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

fn connect(app_id: &str) -> io::Result<Conn> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "Discord is not running");
    for n in 0..10 {
        let path = format!(r"\\.\pipe\discord-ipc-{n}");
        let mut pipe = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(pipe) => pipe,
            Err(error) => {
                last = error;
                continue;
            }
        };
        write_frame(&mut pipe, HANDSHAKE, &json!({ "v": 1, "client_id": app_id }))?;
        let (_, reply) = read_frame(&mut pipe)?;
        if reply.get("evt").and_then(Value::as_str) == Some("READY") {
            return Ok(Conn { pipe, app_id: app_id.to_owned(), nonce: 0 });
        }
        last = io::Error::other(format!(
            "Discord refused the app id: {}",
            reply.pointer("/data/message").and_then(Value::as_str).unwrap_or("unknown reason")
        ));
    }
    Err(last)
}

/// The SET_ACTIVITY payload; `None` clears the presence.
fn activity(p: Option<&Presence>) -> Value {
    p.map_or(Value::Null, |p| {
        json!({
            "details": p.details,
            "state": p.state,
            "timestamps": { "start": p.start },
            "assets": {
                "large_image": "https://raw.githubusercontent.com/explitsy-arch/kozaku-launcher/main/launcher/src/assets/kozaku-icon-256.png",
                "large_text": "Kozaku launcher (based on VODKA by skuza)",
            },
            "buttons": [{ "label": "Get Kozaku", "url": "https://github.com/explitsy-arch/kozaku-launcher" }],
        })
    })
}

fn send(conn: &mut Conn, p: Option<&Presence>) -> io::Result<()> {
    conn.nonce += 1;
    let body = json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": std::process::id(), "activity": activity(p) },
        "nonce": conn.nonce.to_string(),
    });
    write_frame(&mut conn.pipe, FRAME, &body)?;
    // Drain the reply so the pipe never fills; report a refused activity.
    let (_, reply) = read_frame(&mut conn.pipe)?;
    if reply.get("evt").and_then(Value::as_str) == Some("ERROR") {
        return Err(io::Error::other(
            reply.pointer("/data/message").and_then(Value::as_str).unwrap_or("Discord refused the presence").to_owned(),
        ));
    }
    Ok(())
}

/// Shows `p` on the user's Discord profile, connecting first if needed.
pub fn set(p: &Presence) -> Result<(), String> {
    let app_id = if p.app_id.trim().is_empty() { APP_ID } else { p.app_id.trim() };
    if app_id.is_empty() || !app_id.chars().all(|c| c.is_ascii_digit()) {
        return Err("No Discord Application ID set.".into());
    }
    let mut guard = CONN.lock().unwrap_or_else(|e| e.into_inner());
    // One retry: Discord may have restarted since the last update.
    for _ in 0..2 {
        if guard.as_ref().is_none_or(|c| c.app_id != app_id) {
            *guard = Some(connect(app_id).map_err(|e| e.to_string())?);
        }
        match send(guard.as_mut().unwrap(), Some(p)) {
            Ok(()) => return Ok(()),
            Err(_) => *guard = None,
        }
    }
    Err("Lost the connection to Discord.".into())
}

/// Removes the presence and closes the pipe. Quiet when not connected.
pub fn clear() {
    let mut guard = CONN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(conn) = guard.as_mut() {
        let _ = send(conn, None);
    }
    *guard = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_shape() {
        let p = Presence { app_id: String::new(), details: "GTA VI on PC".into(), state: "62 FPS".into(), start: 1_765_000_000 };
        let a = activity(Some(&p));
        assert_eq!(a["details"], "GTA VI on PC");
        assert_eq!(a["timestamps"]["start"], 1_765_000_000);
        assert_eq!(a["buttons"][0]["label"], "Get Kozaku");
        assert!(activity(None).is_null());
    }

    #[test]
    fn needs_an_app_id() {
        let p = Presence { app_id: "not a number".into(), details: String::new(), state: String::new(), start: 0 };
        assert!(set(&p).is_err());
    }
}
