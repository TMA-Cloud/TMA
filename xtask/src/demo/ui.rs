//! `cargo xtask demo ui ...`: drive the demo desktop app from a shell, so an agent
//! tests it without computer use and no approval prompt stops it. The app listens on
//! loopback only in its demo profile (apps/tma-cloud/src/remote) and checks a token
//! this run made; both are in `target/demo.control`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// `<address> <token>` of the running demo app.
pub const CONTROL: &str = "target/demo.control";
const SCREENSHOT: &str = "target/demo-screenshot.png";

pub const USAGE: &str = "usage: cargo xtask demo ui screenshot [FILE] | click X Y [right|double] | move X Y \
                         | type TEXT | key [ctrl+|shift+|alt+]NAME | scroll DX DY | wait MS";

/// A token no other program can guess: the standard library's random hash keys.
pub fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    (0..2u8)
        .map(|i| {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(now);
            hasher.write_u32(std::process::id());
            hasher.write_u8(i);
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

pub fn run(args: &[String]) -> bool {
    let Some((verb, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return false;
    };
    if verb == "wait" {
        let Some(ms) = rest.first().and_then(|m| m.parse().ok()) else {
            eprintln!("{USAGE}");
            return false;
        };
        std::thread::sleep(Duration::from_millis(ms));
        return true;
    }
    let result = match verb.as_str() {
        "screenshot" => screenshot(rest.first().map_or(SCREENSHOT, String::as_str)),
        _ => send(&format!("{verb} {}", rest.join(" "))).map(|_| ()),
    };
    result.map_err(|e| eprintln!("{e}")).is_ok()
}

fn connect() -> Result<(TcpStream, String), String> {
    let text = std::fs::read_to_string(CONTROL)
        .map_err(|_| "No demo desktop app is running; start one with `cargo xtask demo --desktop`.".to_string())?;
    let (address, token) = text.trim().split_once(' ').ok_or(format!("{CONTROL} is not `address token`"))?;
    let stream = TcpStream::connect(address).map_err(|e| format!("Cannot reach the demo app at {address}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    Ok((stream, token.to_string()))
}

/// Send one command and return the reply line after `OK`, with the stream for any payload.
fn send(command: &str) -> Result<(String, BufReader<TcpStream>), String> {
    if command.contains(['\n', '\r']) {
        return Err("A command is one line; send Enter with `key Enter`.".into());
    }
    let (mut stream, token) = connect()?;
    writeln!(stream, "{token} {}", command.trim_end()).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| format!("No answer from the demo app: {e}"))?;
    match line.trim_end().split_once(' ').unwrap_or((line.trim_end(), "")) {
        ("OK", rest) => Ok((rest.to_string(), reader)),
        (_, error) => Err(format!("The demo app refused `{command}`: {error}")),
    }
}

fn screenshot(path: &str) -> Result<(), String> {
    let (header, mut reader) = send("screenshot")?;
    let fields: Vec<&str> = header.split_whitespace().collect();
    let [width, height, scale, length] = fields[..] else { return Err(format!("Unexpected answer: {header}")) };
    let length: usize = length.parse().map_err(|_| format!("Unexpected answer: {header}"))?;
    let mut png = vec![0; length];
    reader.read_exact(&mut png).map_err(|e| format!("The screenshot was cut short: {e}"))?;
    std::fs::write(path, png).map_err(|e| format!("Cannot write {path}: {e}"))?;
    println!("{path}: {width}x{height} pixels (scale {scale}); click and move take these pixels.");
    Ok(())
}
