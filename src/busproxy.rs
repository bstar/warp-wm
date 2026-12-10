//! `warpwm bus-proxy`: a session bus for the programs inside the nested
//! display that is the real one in every respect but one: the desktop portal
//! (`org.freedesktop.portal.Desktop`) cannot be found on it.
//!
//! The portal belongs to the Wayland session outside, so a file panel asked
//! of it opens out there, where the program that wanted it cannot be seen.
//! Without a portal, programs fall back to their own panels, which open here.
//!
//! The proxy relays bytes and file descriptors untouched, except that in
//! messages towards the bus the portal's name is replaced by one of the same
//! length that nobody owns, so the bus itself answers that it does not exist.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;

const PORTAL: &[u8] = b"org.freedesktop.portal.Desktop";
const NOBODY: &[u8] = b"org.freedesktop.portal.Deskto_";

static ADDRESS: OnceLock<Option<String>> = OnceLock::new();

/// The address programs started in this session should use as their session
/// bus, once `start` has run and a proxy is up.
pub fn address() -> Option<&'static str> {
    ADDRESS.get().and_then(|a| a.as_deref())
}

/// The path of the real session bus socket, when it is a plain one.
fn real_bus() -> Option<PathBuf> {
    let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok()?;
    let first = addr.split(';').next()?;
    let path = first.strip_prefix("unix:")?.split(',').find_map(|kv| kv.strip_prefix("path="))?;
    Some(PathBuf::from(path))
}

fn socket_path() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let display = std::env::var("DISPLAY").ok()?;
    let n: String = display.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    Some(Path::new(&dir).join(format!("warpwm-bus-{n}")))
}

/// Make sure a proxy runs for this display. It is its own process and stays
/// for as long as the display does, so that restarting the window manager
/// does not cut every program off the bus.
pub fn start() {
    ADDRESS.get_or_init(|| {
        let real = real_bus()?;
        let path = socket_path()?;
        if path == real {
            return None; // already inside a session like this one
        }
        if UnixStream::connect(&path).is_err() {
            let _ = std::fs::remove_file(&path);
            let exe = std::env::current_exe().ok()?;
            let mut cmd = Command::new(exe);
            cmd.arg("bus-proxy").arg(&path).stdin(Stdio::null());
            unsafe {
                use std::os::unix::process::CommandExt;
                cmd.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
            let mut child = cmd.spawn().map_err(|e| eprintln!("warpwm: cannot start the bus proxy: {e}")).ok()?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            let t = Instant::now();
            while UnixStream::connect(&path).is_err() {
                if t.elapsed() > Duration::from_secs(2) {
                    eprintln!("warpwm: the bus proxy did not come up");
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        Some(format!("unix:path={}", path.display()))
    });
}

/// Read from a socket, with any file descriptors that came along.
fn recv(fd: RawFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let mut space = [0u64; 128]; // aligned room for control messages
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = space.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&space) as _;
    let n = loop {
        let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    let mut fds = Vec::new();
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<RawFd>();
                let data = libc::CMSG_DATA(c).cast::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    Ok((n, fds))
}

/// Write all of `data`, handing `fds` over with its first byte.
fn send(fd: RawFd, mut data: &[u8], fds: &mut Vec<OwnedFd>) -> io::Result<()> {
    while !data.is_empty() {
        let raw: Vec<RawFd> = fds.iter().map(|f| f.as_raw_fd()).collect();
        let mut space = [0u64; 128];
        let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut _, iov_len: data.len() };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let bytes = std::mem::size_of_val(&raw[..]);
        if !raw.is_empty() && unsafe { libc::CMSG_SPACE(bytes as u32) } as usize <= std::mem::size_of_val(&space) {
            msg.msg_control = space.as_mut_ptr().cast();
            msg.msg_controllen = unsafe { libc::CMSG_SPACE(bytes as u32) } as _;
            unsafe {
                let c = libc::CMSG_FIRSTHDR(&msg);
                (*c).cmsg_level = libc::SOL_SOCKET;
                (*c).cmsg_type = libc::SCM_RIGHTS;
                (*c).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
                std::ptr::copy_nonoverlapping(raw.as_ptr().cast::<u8>(), libc::CMSG_DATA(c), bytes);
            }
        }
        let n = unsafe { libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        fds.clear(); // sent, or too many to send: closed either way
        data = &data[n as usize..];
    }
    Ok(())
}

/// Hide the portal's name wherever a message mentions it.
fn hide(msg: &mut [u8]) {
    let mut i = 0;
    while i + PORTAL.len() <= msg.len() {
        if &msg[i..i + PORTAL.len()] == PORTAL {
            msg[i..i + PORTAL.len()].copy_from_slice(NOBODY);
            i += PORTAL.len();
        } else {
            i += 1;
        }
    }
}

/// The length of the message that starts `buf`, given its fixed header.
fn message_len(head: &[u8]) -> Option<usize> {
    let word = |at: usize| -> Option<usize> {
        let b = head[at..at + 4].try_into().ok()?;
        match head[0] {
            b'l' => Some(u32::from_le_bytes(b) as usize),
            b'B' => Some(u32::from_be_bytes(b) as usize),
            _ => None,
        }
    };
    let (body, fields) = (word(4)?, word(12)?);
    let total = 16 + fields.div_ceil(8) * 8 + body;
    (total <= 1 << 27).then_some(total)
}

enum Phase {
    /// The line-based handshake, up to the client's `BEGIN`.
    Auth,
    Messages,
    /// Something we do not understand: pass it on as it is.
    Raw,
}

fn client_to_bus(client: RawFd, bus: RawFd) -> io::Result<()> {
    let mut phase = Phase::Auth;
    let mut buf: Vec<u8> = Vec::new();
    let mut fds: Vec<OwnedFd> = Vec::new();
    let mut chunk = vec![0u8; 1 << 16];
    loop {
        let (n, new) = recv(client, &mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        fds.extend(new);
        loop {
            match phase {
                Phase::Auth => {
                    let Some(end) = buf.windows(2).position(|w| w == b"\r\n") else { break };
                    let line: Vec<u8> = buf.drain(..end + 2).collect();
                    send(bus, &line, &mut fds)?;
                    if line.strip_prefix(b"\0").unwrap_or(&line) == b"BEGIN\r\n" {
                        phase = Phase::Messages;
                    }
                }
                Phase::Messages => {
                    if buf.len() < 16 {
                        break;
                    }
                    let Some(total) = message_len(&buf[..16]) else {
                        phase = Phase::Raw;
                        continue;
                    };
                    if buf.len() < total {
                        break;
                    }
                    let mut msg: Vec<u8> = buf.drain(..total).collect();
                    hide(&mut msg);
                    send(bus, &msg, &mut fds)?;
                }
                Phase::Raw => {
                    send(bus, &buf, &mut fds)?;
                    buf.clear();
                    break;
                }
            }
        }
    }
}

fn bus_to_client(bus: RawFd, client: RawFd) -> io::Result<()> {
    let mut chunk = vec![0u8; 1 << 16];
    loop {
        let (n, mut fds) = recv(bus, &mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        send(client, &chunk[..n], &mut fds)?;
    }
}

fn serve(client: UnixStream, real: &Path) {
    let Ok(bus) = UnixStream::connect(real) else { return };
    let (Ok(client2), Ok(bus2)) = (client.try_clone(), bus.try_clone()) else { return };
    std::thread::spawn(move || {
        let _ = bus_to_client(bus2.as_raw_fd(), client2.as_raw_fd());
        let _ = client2.shutdown(std::net::Shutdown::Both);
        let _ = bus2.shutdown(std::net::Shutdown::Both);
    });
    let _ = client_to_bus(client.as_raw_fd(), bus.as_raw_fd());
    let _ = client.shutdown(std::net::Shutdown::Both);
    let _ = bus.shutdown(std::net::Shutdown::Both);
}

pub fn run(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let real = real_bus().ok_or("no session bus socket in $DBUS_SESSION_BUS_ADDRESS")?;
    let listener = UnixListener::bind(path)?;
    // Live as long as the display: when it goes, so do we.
    if let Ok((conn, _)) = x11rb::connect(None) {
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            while conn.wait_for_event().is_ok() {}
            let _ = std::fs::remove_file(&path);
            std::process::exit(0);
        });
    }
    for client in listener.incoming() {
        let client = client?;
        let real = real.clone();
        std::thread::spawn(move || serve(client, &real));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_the_portal_and_frames_messages() {
        let mut m = b"xx org.freedesktop.portal.Desktop\0 org.freedesktop.portal.Documents".to_vec();
        hide(&mut m);
        assert_eq!(m, b"xx org.freedesktop.portal.Deskto_\0 org.freedesktop.portal.Documents");
        // little endian, body 5 bytes, header fields 9 bytes (padded to 16)
        let head = [b'l', 1, 0, 1, 5, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0];
        assert_eq!(message_len(&head), Some(16 + 16 + 5));
        assert_eq!(message_len(b"GET / HTTP/1.1\r\n"), None);
    }
}
