//! Demo control: lets an agent drive the demo desktop app from a shell
//! (`cargo xtask demo ui ...`) with no computer use, so no approval prompt stops a
//! test. Screenshots, pointer, keys and text go over a loopback socket and need the
//! token the demo run made. Only the demo profile starts it (see `profile.rs`).

mod protocol;

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use egui::{Event, Pos2, pos2, vec2};
use protocol::Command;

type Shot = (Arc<egui::ColorImage>, f32);
/// Builds a frame's events once the scale (pixels per point) is known.
type Input = Box<dyn FnOnce(f32) -> Vec<Event> + Send>;

/// One frame's worth of work, in the order the commands came.
enum Step {
    Input(Input),
    Screenshot(mpsc::Sender<Shot>),
}

type Steps = Arc<Mutex<VecDeque<Step>>>;

pub struct Remote {
    steps: Steps,
    /// A screenshot to ask for during this frame, so it shows what the frame drew.
    shot: Option<mpsc::Sender<Shot>>,
}

impl Remote {
    pub fn start(ctx: &egui::Context, address: &str, token: String) -> Option<Self> {
        let listener =
            TcpListener::bind(address).map_err(|e| log::warn!("Demo control: cannot listen on {address}: {e}")).ok()?;
        // Never reachable from another machine, whatever address it was given.
        if !listener.local_addr().is_ok_and(|a| a.ip().is_loopback()) {
            log::warn!("Demo control: {address} is not a loopback address");
            return None;
        }
        let steps = Steps::default();
        let (shared, ctx) = (Arc::clone(&steps), ctx.clone());
        let accept = move || {
            for stream in listener.incoming().flatten() {
                let (steps, ctx, token) = (Arc::clone(&shared), ctx.clone(), token.clone());
                let _ = std::thread::Builder::new()
                    .name("demo-control".into())
                    .spawn(move || serve(stream, &steps, &ctx, &token));
            }
        };
        std::thread::Builder::new().name("demo-control".into()).spawn(accept).ok()?;
        log::info!("Demo control listening on {address}");
        Some(Self { steps, shot: None })
    }

    /// Hand this frame the next queued step; called from `raw_input_hook`.
    pub fn feed(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let mut steps = lock(&self.steps);
        match steps.pop_front() {
            Some(Step::Input(input)) => {
                raw_input.focused = true;
                raw_input.events.extend(input(ctx.pixels_per_point()));
            }
            Some(Step::Screenshot(reply)) => self.shot = Some(reply),
            None => return,
        }
        if !steps.is_empty() {
            ctx.request_repaint();
        }
    }

    /// Ask for the screenshot a step wanted, once the frame is drawing.
    pub fn ui(&mut self, ctx: &egui::Context) {
        let Some(reply) = self.shot.take() else { return };
        let scale = ctx.pixels_per_point();
        let callback = egui::ScreenshotCallback::new(move |image| {
            let _ = reply.send((image, scale));
        });
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(callback));
    }
}

fn lock(steps: &Mutex<VecDeque<Step>>) -> MutexGuard<'_, VecDeque<Step>> {
    steps.lock().unwrap_or_else(PoisonError::into_inner)
}

fn push(steps: &Steps, ctx: &egui::Context, new: impl IntoIterator<Item = Step>) {
    lock(steps).extend(new);
    ctx.request_repaint();
}

/// Answer one connection's commands, a line each, until it closes or gives a wrong token.
fn serve(stream: TcpStream, steps: &Steps, ctx: &egui::Context, token: &str) {
    let Ok(read) = stream.try_clone() else { return };
    let mut out = stream;
    for line in BufReader::new(read).lines() {
        let Ok(line) = line else { return };
        let written = match protocol::parse(&line, token) {
            Err(e) if e == protocol::WRONG_TOKEN => {
                let _ = writeln!(out, "ERR {e}");
                return;
            }
            Err(e) => writeln!(out, "ERR {e}"),
            Ok(Command::Screenshot) => screenshot(&mut out, steps, ctx),
            Ok(command) => {
                push(steps, ctx, frames(command).into_iter().map(Step::Input));
                writeln!(out, "OK")
            }
        };
        if written.is_err() {
            return;
        }
    }
}

/// `OK <width> <height> <pixels per point> <bytes>`, then the PNG.
fn screenshot(out: &mut TcpStream, steps: &Steps, ctx: &egui::Context) -> std::io::Result<()> {
    let (reply, shot) = mpsc::channel();
    push(steps, ctx, [Step::Screenshot(reply)]);
    let Ok((image, scale)) = shot.recv_timeout(Duration::from_secs(15)) else {
        return writeln!(out, "ERR the window drew no frame in 15 seconds");
    };
    let [width, height] = image.resolution();
    let Some(png) = png(&image) else { return writeln!(out, "ERR cannot encode the screenshot") };
    writeln!(out, "OK {width} {height} {scale} {}", png.len())?;
    out.write_all(&png)
}

fn png(image: &egui::ColorImage) -> Option<Vec<u8>> {
    let [width, height] = image.resolution();
    let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
    let rgba = image::RgbaImage::from_raw(u32::try_from(width).ok()?, u32::try_from(height).ok()?, bytes)?;
    let mut out = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).ok()?;
    Some(out)
}

fn at(x: f32, y: f32, scale: f32) -> Pos2 {
    pos2(x / scale, y / scale)
}

/// The frames a command takes: a press and its release land in different frames, as by hand.
fn frames(command: Command) -> Vec<Input> {
    match command {
        Command::Screenshot => Vec::new(),
        Command::Move { x, y } => vec![Box::new(move |s| vec![Event::PointerMoved(at(x, y, s))])],
        Command::Click { x, y, button, count } => (0..count)
            .flat_map(|_| [true, false])
            .map(|pressed| -> Input {
                Box::new(move |s| {
                    let pos = at(x, y, s);
                    let modifiers = egui::Modifiers::NONE;
                    vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers }]
                })
            })
            .collect(),
        Command::Type(text) => vec![Box::new(move |_| vec![Event::Text(text)])],
        Command::Key { key, modifiers } => [true, false]
            .into_iter()
            .map(|pressed| -> Input {
                Box::new(move |_| {
                    let event = Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers };
                    // The window system turns these shortcuts into their own events too.
                    let extra = match (pressed && modifiers.command, key) {
                        (true, egui::Key::C) => Some(Event::Copy),
                        (true, egui::Key::X) => Some(Event::Cut),
                        _ => None,
                    };
                    // Held keys are an event of their own; code that asks "is Shift down?" reads only that.
                    let held = if pressed { modifiers } else { egui::Modifiers::NONE };
                    [Event::ModifiersChanged(held), event].into_iter().chain(extra).collect()
                })
            })
            .collect(),
        Command::Scroll { dx, dy } => vec![Box::new(move |s| {
            vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(-dx, -dy) / s,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }]
        })],
    }
}
