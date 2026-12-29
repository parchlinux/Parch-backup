//! Optional UI bridge between a beam process and a controlling GUI.
//!
//! When the beam runs inside the GUI's VTE child, the GUI sets
//! `PARCHBEAM_UI_SOCKET` to a Unix socket path. The child connects and speaks
//! a tiny line-delimited JSON protocol:
//!
//! ```text
//! child  ->  {"t":"sas","sas":"42-71-19","host":"old-pc"}
//! parent ->  {"t":"confirm","ok":true}
//! child  ->  {"t":"received","path":"/home/x/Backups/backup-....pbar"}
//! ```
//!
//! Without the socket the beam behaves exactly as it did before: pairing is
//! confirmed by typing on stdin. The SAS confirmation dialog and the
//! "restore now?" prompt are therefore hosted natively in the GUI instead of
//! requiring the user to type into the terminal.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Connects to the GUI socket named by `PARCHBEAM_UI_SOCKET`, when present.
#[derive(Debug, Clone)]
pub struct UiBridge {
    socket: Option<Arc<Mutex<UnixStream>>>,
}

impl UiBridge {
    /// Builds a bridge from the environment. Returns an unattached bridge
    /// when the GUI socket is not set or cannot be reached.
    pub fn from_env() -> Self {
        let socket = std::env::var("PARCHBEAM_UI_SOCKET")
            .ok()
            .and_then(|path| UnixStream::connect(&path).ok())
            .map(|stream| Arc::new(Mutex::new(stream)));
        UiBridge { socket }
    }

    pub fn connect_for_gui() -> io::Result<(Self, Option<String>)> {
        let path = std::env::var_os("PARCHBEAM_UI_SOCKET")
            .ok_or_else(|| io::Error::other("Missing transfer dialog socket"))?;
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(125)))?;
        let mut line = String::new();
        BufReader::new(&stream)
            .take(16 * 1024)
            .read_line(&mut line)?;
        let password: Option<String> = serde_json::from_str(line.trim())?;
        let socket = Some(Arc::new(Mutex::new(stream)));
        Ok((Self { socket }, password))
    }

    /// Whether a controlling GUI is attached.
    pub fn is_attached(&self) -> bool {
        self.socket.is_some()
    }

    /// A cloneable handle to the underlying socket, for handing to a
    /// `'static` worker thread.
    pub fn socket(&self) -> Option<Arc<Mutex<UnixStream>>> {
        self.socket.clone()
    }

    /// Asks the GUI to display `sas` and asks the user to confirm pairing
    /// with `peer_hostname`. Returns the user's decision. Blocks until the
    /// GUI answers.
    pub fn prompt_sas(&self, sas: &str, peer_hostname: &str) -> io::Result<bool> {
        let socket = self
            .socket()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "no GUI socket attached"))?;
        prompt_sas_socket(&socket, sas, peer_hostname)
    }

    /// Notifies the GUI that an archive finished arriving at `path`.
    /// Fire-and-forget: the GUI may be gone, in which case this is a no-op.
    pub fn notify_received(&self, path: &Path) -> io::Result<()> {
        let Some(socket) = self.socket() else {
            return Ok(());
        };
        notify_received_socket(&socket, path)
    }
}

/// The blocking socket-side of a SAS confirmation exchange. Split out so it
/// can be driven from a `spawn_blocking` closure with only an `Arc` handle.
pub(crate) fn prompt_sas_socket(
    socket: &Arc<Mutex<UnixStream>>,
    sas: &str,
    peer_hostname: &str,
) -> io::Result<bool> {
    let mut stream = socket
        .lock()
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "ui socket poisoned"))?;

    let req = serde_json::json!({
        "t": "sas",
        "sas": sas,
        "host": peer_hostname,
    });
    writeln!(stream, "{}", req)?;

    let mut line = String::new();
    BufReader::new(&*stream)
        .take(1024)
        .read_line(&mut line)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("ui bridge read: {}", e)))?;
    let resp: serde_json::Value = serde_json::from_str(line.trim())
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("ui bridge JSON: {}", e)))?;
    match resp.get("t").and_then(|t| t.as_str()) {
        Some("confirm") => resp
            .get("ok")
            .and_then(|ok| ok.as_bool())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ui bridge: missing 'ok'")),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ui bridge: unexpected response",
        )),
    }
}

/// The blocking socket-side of the "received" notification. Fire-and-forget.
fn notify_received_socket(socket: &Arc<Mutex<UnixStream>>, path: &Path) -> io::Result<()> {
    let mut stream = socket
        .lock()
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "ui socket poisoned"))?;
    let req = serde_json::json!({
        "t": "received",
        "path": path.to_string_lossy(),
    });
    writeln!(stream, "{}", req)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattached_bridge_is_not_attached() {
        let bridge = UiBridge { socket: None };
        assert!(!bridge.is_attached());
    }

    #[test]
    fn socket_handshake_exchanges_json() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let bridge = UiBridge {
            socket: Some(Arc::new(Mutex::new(client))),
        };
        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(req["t"], "sas");
            assert_eq!(req["sas"], "42-71-19");
            assert_eq!(req["host"], "old-pc");
            writeln!(server, r#"{{"t":"confirm","ok":true}}"#).unwrap();

            line.clear();
            reader.read_line(&mut line).unwrap();
            let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(req["t"], "received");
            assert_eq!(req["path"], "/tmp/backup.pbar");
        });

        assert!(bridge.prompt_sas("42-71-19", "old-pc").unwrap());
        bridge
            .notify_received(Path::new("/tmp/backup.pbar"))
            .unwrap();
        handle.join().unwrap();
    }
}
