//! `clipsync`: thin client for the ClipSync API socket.
//!
//!   clipsync status | devices
//!   clipsync send <file or folder>... [--to <device>]
//!   clipsync clip [text]          (stdin if piped; the Mac clipboard if neither)
//!   clipsync pair                 (QR code in the terminal)
//!   clipsync plugins [enable|disable <id>]
//!   clipsync call <method> [json-params]

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::{json, Value};

fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("CLIPSYNC_HOME") {
        return d.into();
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/Application Support/ClipSync")
}

/// Same rules as the app (src-tauri/src/api/mod.rs).
fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CLIPSYNC_SOCKET") {
        return p.into();
    }
    let p = data_dir().join("api.sock");
    if p.as_os_str().len() < 100 {
        p
    } else {
        extern "C" {
            fn getuid() -> u32;
        }
        // Unique per data folder, exactly like the app's fallback.
        let b = p.as_os_str().as_encoded_bytes();
        let h = b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, c| (h ^ u64::from(*c)).wrapping_mul(0x0000_0100_0000_01b3));
        // SAFETY: getuid has no preconditions.
        PathBuf::from(format!("/tmp/clipsync-{}-{:08x}.sock", unsafe { getuid() }, (h ^ (h >> 32)) as u32))
    }
}

fn call(method: &str, params: Value) -> Result<Value, String> {
    let path = socket_path();
    let mut s = UnixStream::connect(&path)
        .map_err(|e| format!("can't reach ClipSync at {} ({e}). Is the app running?", path.display()))?;
    let req = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    writeln!(s, "{req}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).map_err(|e| e.to_string())?;
    let resp: Value = serde_json::from_str(&line).map_err(|e| format!("bad reply: {e}"))?;
    match resp.get("error") {
        Some(e) => Err(e["message"].as_str().unwrap_or("error").to_owned()),
        None => Ok(resp["result"].clone()),
    }
}

const USAGE: &str = "usage:
  clipsync status                      this Mac's name, port, addresses
  clipsync devices                     paired devices
  clipsync send <path>... [--to <dev>] send files and folders (to all connected devices by default)
  clipsync clip [text]                 send text (or stdin, or the Mac clipboard)
  clipsync pair [--host <h>]           show a pairing QR code (h: address in the QR)
  clipsync plugins [enable|disable <id>]
  clipsync call <method> [json]        raw API call";

fn run(args: &[String]) -> Result<(), String> {
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    match cmd {
        "status" => {
            let r = call("status", json!({}))?;
            println!("{}  ({})", r["name"].as_str().unwrap_or(""), r["id"].as_str().unwrap_or(""));
            println!("connected devices: {}", r["connected"]);
            for a in r["addresses"].as_array().into_iter().flatten() {
                println!("  {}", a.as_str().unwrap_or(""));
            }
        }
        "devices" | "ls" => {
            let r = call("devices.list", json!({}))?;
            let list = r.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no paired devices — run `clipsync pair`");
            }
            for d in list {
                let state = if d["connected"].as_bool() == Some(true) { "●" } else { "○" };
                let plugins: Vec<&str> =
                    d["activePlugins"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                println!("{state} {:<24} {:<8} {}", d["name"].as_str().unwrap_or(""), d["platform"].as_str().unwrap_or(""), plugins.join(","));
            }
        }
        "send" => {
            let mut to = None;
            let mut files = Vec::new();
            let mut it = args[1..].iter();
            while let Some(a) = it.next() {
                if a == "--to" || a == "-t" {
                    to = Some(it.next().ok_or("--to needs a device name or id")?.clone());
                } else {
                    files.push(a.clone());
                }
            }
            if files.is_empty() {
                return Err("send: no files given".into());
            }
            // All at once: several files, or any folder, go as one batch.
            let paths = files
                .iter()
                .map(|f| std::fs::canonicalize(f).map_err(|e| format!("{f}: {e}")))
                .collect::<Result<Vec<_>, _>>()?;
            let mut p = json!({ "paths": paths });
            if let Some(t) = &to {
                p["peer"] = json!(t);
            }
            let r = call("files.send", p)?;
            let names: Vec<&str> =
                r["queued"].as_array().into_iter().flatten().filter_map(|q| q["peer"].as_str()).collect();
            let n = r["files"].as_u64().unwrap_or(0);
            let what = r["name"].as_str().unwrap_or("files");
            let count = if n == 1 { String::new() } else { format!(" ({n} files)") };
            println!("{what}{count} → {}", names.join(", "));
        }
        "clip" => {
            let text = if args.len() > 1 {
                Some(args[1..].join(" "))
            } else if !std::io::stdin().is_terminal() {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
                Some(s)
            } else {
                None // the Mac's current clipboard
            };
            let r = call("clipboard.send", text.map(|t| json!({ "text": t })).unwrap_or(json!({})))?;
            println!("sent to {} device(s)", r["sent"]);
        }
        "pair" => {
            let params = match args.iter().position(|a| a == "--host") {
                Some(i) => json!({ "host": args.get(i + 1).ok_or("--host needs a value")? }),
                None => json!({}),
            };
            let r = call("pair.start", params)?;
            let uri = r["uri"].as_str().unwrap_or("");
            let qr = qrcode::QrCode::new(uri.as_bytes()).map_err(|e| e.to_string())?;
            println!("{}", qr.render::<qrcode::render::unicode::Dense1x2>().quiet_zone(true).build());
            println!("Scan with ClipSync on your phone (valid 2 minutes).\n{uri}");
            for a in r["addresses"].as_array().into_iter().flatten() {
                println!("  address: {}", a.as_str().unwrap_or(""));
            }
        }
        "plugins" => match args.get(1).map(String::as_str) {
            None | Some("list") => {
                for p in call("plugins.list", json!({}))?.as_array().cloned().unwrap_or_default() {
                    let on = if p["enabled"].as_bool() == Some(true) { "[x]" } else { "[ ]" };
                    let kind = if p["builtin"].as_bool() == Some(true) { "" } else { " (external)" };
                    println!("{on} {:<12} v{}  {}{kind}", p["id"].as_str().unwrap_or(""), p["version"], p["title"].as_str().unwrap_or(""));
                }
            }
            Some(op @ ("enable" | "disable")) => {
                let id = args.get(2).ok_or("plugins enable|disable <id>")?;
                call(&format!("plugins.{op}"), json!({ "id": id }))?;
                println!("{id}: {op}d");
            }
            Some(other) => return Err(format!("unknown plugins subcommand {other:?}")),
        },
        "call" => {
            let method = args.get(1).ok_or("call <method> [json]")?;
            let params = match args.get(2) {
                Some(j) => serde_json::from_str(j).map_err(|e| format!("params: {e}"))?,
                None => json!({}),
            };
            println!("{}", serde_json::to_string_pretty(&call(method, params)?).unwrap());
        }
        "help" | "-h" | "--help" => println!("{USAGE}"),
        other => return Err(format!("unknown command {other:?}\n\n{USAGE}")),
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("clipsync: {e}");
            ExitCode::FAILURE
        }
    }
}
