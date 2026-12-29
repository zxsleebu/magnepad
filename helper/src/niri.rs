//! niri's IPC socket: one request per connection, and the event stream on its own connection.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::Sender;

use serde_json::{json, Value};

fn connect() -> std::io::Result<UnixStream> {
    let path = std::env::var_os("NIRI_SOCKET")
        .ok_or_else(|| std::io::Error::other("NIRI_SOCKET is not set"))?;
    UnixStream::connect(path)
}

pub fn request(req: &Value) -> Result<Value, String> {
    let reply = (|| {
        let mut s = connect()?;
        s.write_all(format!("{req}\n").as_bytes())?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line)?;
        serde_json::from_str::<Value>(&line).map_err(std::io::Error::other)
    })()
    .map_err(|e| format!("niri: {e}"))?;
    match reply {
        Value::Object(mut m) if m.contains_key("Ok") => Ok(m.remove("Ok").unwrap()),
        Value::Object(m) if m.contains_key("Err") => {
            Err(m["Err"].as_str().unwrap_or("?").to_owned())
        }
        other => Err(format!("niri: unexpected reply {other}")),
    }
}

pub fn set_targets(window_id: u64, space: &str, rects: &[[f64; 4]]) -> Result<Value, String> {
    let rects: Vec<_> = rects
        .iter()
        .map(|[x, y, w, h]| json!({"x": x, "y": y, "w": w, "h": h}))
        .collect();
    crate::magnet(json!({"SetTargets": {"window_id": window_id, "space": space, "rects": rects}}))
}

/// Sends each event to `tx`, then [`crate::Msg::NiriClosed`] when niri goes away.
pub fn events(tx: Sender<crate::Msg>) {
    let run = || -> std::io::Result<()> {
        let mut s = connect()?;
        s.write_all(b"\"EventStream\"\n")?;
        for line in BufReader::new(s).lines() {
            let line = line?;
            if line.is_empty() {
                continue;
            }
            let ev = serde_json::from_str(&line).map_err(std::io::Error::other)?;
            if tx.send(crate::Msg::Niri(ev)).is_err() {
                break;
            }
        }
        Ok(())
    };
    if let Err(e) = run() {
        eprintln!("niri event stream: {e}");
    }
    let _ = tx.send(crate::Msg::NiriClosed);
}
