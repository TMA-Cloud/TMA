//! The demo control protocol: one command a line, the token first. Coordinates are
//! pixels of the last screenshot, so an agent clicks where it sees something.

use egui::{Key, Modifiers, PointerButton};

pub const WRONG_TOKEN: &str = "wrong token";

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Screenshot,
    Move {
        x: f32,
        y: f32,
    },
    Click {
        x: f32,
        y: f32,
        button: PointerButton,
        count: u8,
    },
    Type(String),
    Key {
        key: Key,
        modifiers: Modifiers,
    },
    /// Pixels to scroll the content by: positive `dy` scrolls down, as a wheel turned towards you.
    Scroll {
        dx: f32,
        dy: f32,
    },
}

pub fn parse(line: &str, token: &str) -> Result<Command, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (given, rest) = line.split_once(' ').unwrap_or((line, ""));
    if token.is_empty() || given != token {
        return Err(WRONG_TOKEN.into());
    }
    let (verb, args) = rest.split_once(' ').unwrap_or((rest, ""));
    match verb {
        "screenshot" => Ok(Command::Screenshot),
        "move" => point(args).map(|(x, y)| Command::Move { x, y }),
        "click" => click(args),
        "type" if !args.is_empty() => Ok(Command::Type(args.to_string())),
        "type" => Err("type needs text".into()),
        "key" => key(args),
        "scroll" => point(args).map(|(dx, dy)| Command::Scroll { dx, dy }),
        _ => Err(format!("unknown command: {verb}")),
    }
}

fn number(word: Option<&str>) -> Result<f32, String> {
    let word = word.ok_or("missing a number")?;
    word.parse::<f32>().ok().filter(|n| n.is_finite()).ok_or_else(|| format!("not a number: {word}"))
}

fn point(args: &str) -> Result<(f32, f32), String> {
    let mut words = args.split_whitespace();
    let point = (number(words.next())?, number(words.next())?);
    match words.next() {
        None => Ok(point),
        Some(extra) => Err(format!("unexpected: {extra}")),
    }
}

fn click(args: &str) -> Result<Command, String> {
    let mut words = args.split_whitespace();
    let (x, y) = (number(words.next())?, number(words.next())?);
    let (button, count) = match words.next() {
        None => (PointerButton::Primary, 1),
        Some("right") => (PointerButton::Secondary, 1),
        Some("double") => (PointerButton::Primary, 2),
        Some(other) => return Err(format!("click takes right or double, not {other}")),
    };
    Ok(Command::Click { x, y, button, count })
}

/// `Enter`, `Escape`, `a`, `ctrl+a`, `shift+Tab`: egui's key names, modifiers joined with `+`.
fn key(spec: &str) -> Result<Command, String> {
    let mut parts: Vec<&str> = spec.trim().split('+').collect();
    let name = parts.pop().filter(|n| !n.is_empty()).ok_or("key needs a name")?;
    let mut modifiers = Modifiers::NONE;
    for part in parts {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" => {
                modifiers.ctrl = true;
                // Ctrl is the command key everywhere but macOS.
                modifiers.command |= !cfg!(target_os = "macos");
            }
            "cmd" => {
                modifiers.mac_cmd = cfg!(target_os = "macos");
                modifiers.command = true;
            }
            "shift" => modifiers.shift = true,
            "alt" => modifiers.alt = true,
            other => return Err(format!("unknown modifier: {other}")),
        }
    }
    let name = if name.chars().count() == 1 { name.to_ascii_uppercase() } else { name.to_string() };
    let key = Key::from_name(&name).ok_or_else(|| format!("unknown key: {name}"))?;
    Ok(Command::Key { key, modifiers })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_the_token_first() {
        assert_eq!(parse("secret screenshot", "secret"), Ok(Command::Screenshot));
        assert_eq!(parse("guess screenshot", "secret"), Err(WRONG_TOKEN.into()));
        assert_eq!(parse("screenshot", ""), Err(WRONG_TOKEN.into()));
        // What a browser posting to the port would send.
        assert_eq!(parse("POST / HTTP/1.1", "secret"), Err(WRONG_TOKEN.into()));
    }

    #[test]
    fn reads_pointer_commands() {
        assert_eq!(
            parse("t click 10 20.5", "t"),
            Ok(Command::Click { x: 10.0, y: 20.5, button: PointerButton::Primary, count: 1 })
        );
        assert_eq!(
            parse("t click 1 2 double", "t"),
            Ok(Command::Click { x: 1.0, y: 2.0, button: PointerButton::Primary, count: 2 })
        );
        assert!(parse("t click 1", "t").is_err());
        assert!(parse("t click 1 2 middle", "t").is_err());
        assert!(parse("t move 1 NaN", "t").is_err());
        assert_eq!(parse("t scroll 0 -300", "t"), Ok(Command::Scroll { dx: 0.0, dy: -300.0 }));
    }

    #[test]
    fn keeps_typed_text_whole() {
        assert_eq!(parse("t type  two  spaces ", "t"), Ok(Command::Type(" two  spaces ".into())));
        assert!(parse("t type", "t").is_err());
    }

    #[test]
    fn reads_keys_with_modifiers() {
        assert_eq!(parse("t key Enter", "t"), Ok(Command::Key { key: Key::Enter, modifiers: Modifiers::NONE }));
        let ctrl_shift = Modifiers { ctrl: true, shift: true, command: !cfg!(target_os = "macos"), ..Modifiers::NONE };
        assert_eq!(parse("t key ctrl+shift+a", "t"), Ok(Command::Key { key: Key::A, modifiers: ctrl_shift }));
        assert!(parse("t key hyper+a", "t").is_err());
        assert!(parse("t key Nonsense", "t").is_err());
    }
}
