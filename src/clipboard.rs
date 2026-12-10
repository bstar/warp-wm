//! `warpwm clipboard`: keeps the text clipboard of the nested X display and
//! of the Wayland session around it in step. A rootful Xwayland does not do
//! this itself, so without it nothing can be copied in or out of the session.
//!
//! The Wayland side goes through `wl-paste --watch` and `wl-copy`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Larger texts are not carried across.
const LIMIT: usize = 1 << 20;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        UTF8_STRING,
        TEXT,
        INCR,
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
        _WARPWM_CLIP,
    }
}

fn die_with_parent(cmd: &mut Command) {
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
}

/// Start the bridge next to the window manager, if there is a Wayland
/// session to bridge to. It ends with the process that started it.
pub fn spawn() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = Command::new(exe);
    cmd.arg("clipboard").stdin(Stdio::null());
    die_with_parent(&mut cmd);
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("warpwm: cannot start the clipboard bridge: {e}"),
    }
}

/// The text on the Wayland clipboard, if it holds text.
fn wayland_text() -> Option<Vec<u8>> {
    let out = Command::new("wl-paste").args(["--no-newline", "--type", "text"]).stderr(Stdio::null()).output().ok()?;
    (out.status.success() && !out.stdout.is_empty() && out.stdout.len() <= LIMIT).then_some(out.stdout)
}

fn set_wayland_text(text: &[u8]) {
    let child = Command::new("wl-copy")
        .args(["--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text);
            }
            let _ = child.wait();
        }
        Err(e) => eprintln!("warpwm: wl-copy: {e}"),
    }
}

/// Report every change of the Wayland clipboard: send its text down `tx`
/// and wake the X event loop with a client message to `win`.
fn watch_wayland(tx: mpsc::Sender<Vec<u8>>, win: Window, atom: Atom) -> Res<()> {
    let mut cmd = Command::new("wl-paste");
    cmd.args(["--type", "text", "--watch", "echo"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    die_with_parent(&mut cmd);
    let mut child = cmd.spawn()?;
    let out = child.stdout.take().ok_or("no pipe")?;
    let (conn, _) = x11rb::connect(None)?;
    std::thread::spawn(move || {
        for _ in BufReader::new(out).lines().map_while(Result::ok) {
            let Some(text) = wayland_text() else { continue };
            if tx.send(text).is_err() {
                break;
            }
            let ev = ClientMessageEvent::new(32, win, atom, [0u32; 5]);
            if conn.send_event(false, win, EventMask::NO_EVENT, ev).is_err() || conn.flush().is_err() {
                break;
            }
        }
        let _ = child.wait();
    });
    Ok(())
}

pub fn run() -> Res<()> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let a = Atoms::new(&conn)?.reply()?;
    let win = conn.generate_id()?;
    conn.create_window(
        0,
        win,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    conn.xfixes_query_version(5, 0)?.reply()?;
    conn.xfixes_select_selection_input(win, a.CLIPBOARD, xfixes::SelectionEventMask::SET_SELECTION_OWNER)?;
    conn.flush()?;

    let (tx, rx) = mpsc::channel();
    watch_wayland(tx, win, a._WARPWM_CLIP)?;

    // The text both sides were last brought to; what we serve when we own
    // the X clipboard.
    let mut text: Vec<u8> = Vec::new();
    // An incremental transfer from an X client, while one is under way.
    let mut incr: Option<Vec<u8>> = None;
    let limit = LIMIT.min(conn.maximum_request_bytes().saturating_sub(64));
    let text_targets = [a.UTF8_STRING, a.TEXT_PLAIN_UTF8, a.TEXT_PLAIN, a.TEXT, AtomEnum::STRING.into()];

    loop {
        let event = conn.wait_for_event()?;
        // Text that arrived whole from an X client, to hand to Wayland.
        let mut from_x: Option<Vec<u8>> = None;
        match event {
            Event::ClientMessage(e) if e.type_ == a._WARPWM_CLIP => {
                if let Some(new) = rx.try_iter().last() {
                    if new != text {
                        text = new;
                        conn.set_selection_owner(win, a.CLIPBOARD, x11rb::CURRENT_TIME)?;
                    }
                }
            }
            Event::XfixesSelectionNotify(e) if e.selection == a.CLIPBOARD => {
                if e.owner != win && e.owner != x11rb::NONE {
                    incr = None;
                    conn.convert_selection(win, a.CLIPBOARD, a.UTF8_STRING, a._WARPWM_CLIP, e.selection_timestamp)?;
                }
            }
            Event::SelectionNotify(e) if e.requestor == win && e.property != x11rb::NONE => {
                let r = conn.get_property(true, win, a._WARPWM_CLIP, AtomEnum::ANY, 0, u32::MAX / 4)?.reply()?;
                if r.type_ == a.INCR {
                    incr = Some(Vec::new());
                } else if r.format == 8 {
                    from_x = Some(r.value);
                }
            }
            Event::PropertyNotify(e) if e.atom == a._WARPWM_CLIP && e.state == Property::NEW_VALUE && incr.is_some() => {
                let r = conn.get_property(true, win, a._WARPWM_CLIP, AtomEnum::ANY, 0, u32::MAX / 4)?.reply()?;
                if r.value.is_empty() {
                    from_x = incr.take();
                } else if let Some(buf) = incr.as_mut() {
                    // Keep draining past the limit so the sender can finish.
                    if buf.len() <= LIMIT {
                        buf.extend_from_slice(&r.value);
                    }
                }
            }
            Event::SelectionRequest(e) => {
                let property = if e.property == x11rb::NONE { e.target } else { e.property };
                let mut done = x11rb::NONE;
                if e.selection == a.CLIPBOARD && e.target == a.TARGETS {
                    let mut list = vec![a.TARGETS];
                    list.extend(text_targets);
                    conn.change_property32(PropMode::REPLACE, e.requestor, property, AtomEnum::ATOM, &list)?;
                    done = property;
                } else if e.selection == a.CLIPBOARD && text_targets.contains(&e.target) && text.len() <= limit {
                    let ty = if e.target == a.TEXT { a.UTF8_STRING } else { e.target };
                    conn.change_property8(PropMode::REPLACE, e.requestor, property, ty, &text)?;
                    done = property;
                }
                let reply = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: e.time,
                    requestor: e.requestor,
                    selection: e.selection,
                    target: e.target,
                    property: done,
                };
                conn.send_event(false, e.requestor, EventMask::NO_EVENT, reply)?;
            }
            _ => {}
        }
        if let Some(new) = from_x {
            if !new.is_empty() && new.len() <= LIMIT && new != text {
                text = new;
                set_wayland_text(&text);
            }
        }
        conn.flush()?;
    }
}
