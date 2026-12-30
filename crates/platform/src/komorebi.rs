//! The connection to komorebi, a window manager that tiles. It takes commands at a socket in its folder, and tells a named pipe of
//! ours about every change. Nothing is started and nothing is written to the disk.
use crate::wins::{activate, elsewhere, monitor_at_pointer};
use crate::{util, Post};
use smooth_core::komorebi::{self as says, Komorebi, Place};
use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::time::Duration;
use windows::core::{Owned, Result, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Networking::WinSock::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// A line that is longer than that is not from it.
const LONGEST: usize = 32 << 20;

fn folder() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("komorebi"))
}

/// Give it a command, or only knock if that is empty. `false` if it does not run.
fn send(command: &str) -> bool {
    static SOCKETS: Once = Once::new();
    SOCKETS.call_once(|| unsafe {
        let _ = WSAStartup(0x0202, &mut WSADATA::default());
    });
    let Some(path) = folder().map(|f| f.join("komorebi.sock")) else { return false };
    let path = path.to_string_lossy();
    let mut to = SOCKADDR_UN { sun_family: ADDRESS_FAMILY(AF_UNIX), ..Default::default() };
    // The last byte ends it.
    if path.len() >= to.sun_path.len() {
        return false;
    }
    for (a, b) in to.sun_path.iter_mut().zip(path.bytes()) {
        *a = b as _;
    }
    unsafe {
        let Ok(s) = socket(AF_UNIX as i32, SOCK_STREAM, 0) else { return false };
        let _ = setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, Some(&1000u32.to_ne_bytes()));
        let mut ok = connect(s, &to as *const _ as *const SOCKADDR, size_of::<SOCKADDR_UN>() as i32) == 0;
        let line = if command.is_empty() { String::new() } else { format!("{command}\n") };
        let mut rest = line.as_bytes();
        while ok && !rest.is_empty() {
            let n = ::windows::Win32::Networking::WinSock::send(s, rest, SEND_RECV_FLAGS(0));
            ok = n > 0;
            rest = &rest[n.max(0) as usize..];
        }
        let _ = shutdown(s, SD_SEND);
        let _ = closesocket(s);
        ok
    }
}

pub fn show(screen: usize, workspace: usize) {
    util::thread("komorebi", move || {
        send(&says::show(screen, workspace));
    });
}
/// Bring a window to the front that it hides: first the workspace, then the window out of its stack. `screen` is the number of
/// Windows for the screen it is on.
pub fn bring(h: isize, screen: isize, at: Place) {
    util::thread("komorebi", move || {
        let seen = |h| {
            for _ in 0..100 {
                if !elsewhere(h) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let top = at.below.map_or(h, |b| b.0);
        if !at.shown && send(&says::show(at.screen, at.workspace)) {
            seen(top);
        }
        // It looks for the stack on the screen the pointer is on, and there in the tile that is in use.
        if let Some((_, n)) = at.below.filter(|_| monitor_at_pointer() == screen) {
            activate(top);
            std::thread::sleep(Duration::from_millis(80));
            if send(&says::unstack(n)) {
                seen(h);
            }
        }
        activate(h);
    });
}

type Handle = Owned<HANDLE>;
struct Event(Handle);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}
fn event() -> Option<Event> {
    unsafe { CreateEventW(None, true, false, None).ok().map(|h| Event(Owned::new(h))) }
}

/// Reports the workspaces as long as it is kept.
pub struct Watch(Arc<Event>);
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(*self.0 .0);
        }
    }
}
/// Tells what there is, and again after every change; that there is nothing once komorebi ends. Sleeps in between.
pub fn watch(post: Post<Komorebi>) -> Option<Watch> {
    let stop = Arc::new(event()?);
    let watch = Watch(stop.clone());
    util::thread("komorebi", move || {
        let mut last = Komorebi::default();
        let mut tell = |now: Komorebi| {
            if now != last {
                last = now.clone();
                post(now);
            }
        };
        // Its socket comes anew with every start, and it takes a moment until somebody listens there.
        let started = started();
        let mut tries = 0;
        loop {
            let answered = listen(&stop, &mut tell);
            tell(Komorebi::default());
            tries = if answered == Some(true) { 0 } else { tries + 1 };
            let wait = match answered {
                // The end of the watch.
                None => return,
                // It ended, or has just started.
                _ if tries < 10 => Duration::from_millis(500),
                // Something is there but does not talk to us, as while it is paused.
                Some(_) if send("") => Duration::from_secs(5),
                _ => Duration::MAX,
            };
            let all = [*stop.0, started.as_ref().map_or(HANDLE::default(), |s| s.0)];
            // Without its folder there is nothing that could wake us up, so look every now and then.
            let n = if started.is_some() { 2 } else { 1 };
            let ms = if wait == Duration::MAX && n == 2 { INFINITE } else { wait.min(Duration::from_secs(60)).as_millis() as u32 };
            match unsafe { WaitForMultipleObjects(&all[..n], false, ms) } {
                WAIT_OBJECT_0 | WAIT_FAILED => return,
                WAIT_TIMEOUT => {}
                _ => {
                    tries = 0;
                    if let Some(s) = &started {
                        let _ = unsafe { FindNextChangeNotification(s.0) };
                    }
                }
            }
        }
    });
    Some(watch)
}
struct Started(HANDLE);
impl Drop for Started {
    fn drop(&mut self) {
        let _ = unsafe { FindCloseChangeNotification(self.0) };
    }
}
/// Wakes up when a file comes or goes in its folder.
fn started() -> Option<Started> {
    let dir = HSTRING::from(folder()?.as_os_str());
    unsafe { FindFirstChangeNotificationW(&dir, false, FILE_NOTIFY_CHANGE_FILE_NAME) }.ok().map(Started)
}

/// What came of waiting for the end of something that goes on in the background.
enum End {
    Done(usize),
    /// It took too long, or the other side is gone.
    Failed,
    Stopped,
}
fn finish(stop: &Event, pipe: HANDLE, o: &OVERLAPPED, began: Result<()>, ms: u32) -> End {
    unsafe {
        match began {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => return End::Done(0),
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
            Err(_) => return End::Failed,
        }
        let how = WaitForMultipleObjects(&[*stop.0, o.hEvent], false, ms);
        let mut n = 0;
        if how != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
            // Windows writes into the buffer until it says that it no longer does.
            let _ = CancelIoEx(pipe, Some(o));
            let _ = GetOverlappedResult(pipe, o, &mut n, true);
            return if how == WAIT_OBJECT_0 { End::Stopped } else { End::Failed };
        }
        if GetOverlappedResult(pipe, o, &mut n, true).is_ok() {
            End::Done(n as usize)
        } else {
            End::Failed
        }
    }
}
/// Subscribe, and pass on what it says until it ends. Whether it said anything, or `None` when nobody wants to know any more.
fn listen(stop: &Event, tell: &mut impl FnMut(Komorebi)) -> Option<bool> {
    let name = format!("smooth-{}", std::process::id());
    let mut said = false;
    unsafe {
        let wide = HSTRING::from(format!(r"\\.\pipe\{name}"));
        let mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE;
        // It waits while its words do not fit in, and with it all windows, so there is room for many.
        let h = CreateNamedPipeW(&wide, mode, PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS, 1, 4096, 1 << 20, 0, None);
        if h.is_invalid() {
            return Some(false);
        }
        let pipe: Handle = Owned::new(h);
        let Some(done) = event() else { return Some(false) };
        let mut o = OVERLAPPED { hEvent: *done.0, ..Default::default() };
        let began = ConnectNamedPipe(*pipe, Some(&mut o));
        if !send(&says::subscribe(&name)) {
            // Nobody will come any more.
            return match finish(stop, *pipe, &o, began, 0) {
                End::Stopped => None,
                _ => Some(false),
            };
        }
        match finish(stop, *pipe, &o, began, 3000) {
            End::Done(_) => {}
            End::Failed => return Some(false),
            End::Stopped => return None,
        }
        let (mut line, mut b) = (vec![], vec![0u8; 1 << 16]);
        loop {
            let mut o = OVERLAPPED { hEvent: *done.0, ..Default::default() };
            let began = ReadFile(*pipe, Some(&mut b), None, Some(&mut o));
            let n = match finish(stop, *pipe, &o, began, INFINITE) {
                End::Done(n) => n,
                End::Failed => return Some(said),
                End::Stopped => return None,
            };
            line.extend_from_slice(&b[..n]);
            if line.len() > LONGEST {
                return Some(said);
            }
            // Only the last whole line counts: each says everything there is. And only once there is nothing more to read.
            let mut more = 0;
            if PeekNamedPipe(*pipe, None, 0, None, Some(&mut more), None).is_ok() && more > 0 {
                continue;
            }
            let Some(end) = line.iter().rposition(|c| *c == b'\n') else { continue };
            let from = line[..end].iter().rposition(|c| *c == b'\n').map_or(0, |n| n + 1);
            if let Some(now) = std::str::from_utf8(&line[from..end]).ok().and_then(says::read) {
                said = true;
                tell(now);
            }
            line.drain(..=end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipe_is_read_line_by_line_until_the_watch_ends() {
        // As komorebi would do it, but without its socket.
        let stop = event().unwrap();
        let done = event().unwrap();
        let name = HSTRING::from(format!(r"\\.\pipe\smooth-test-{}", std::process::id()));
        unsafe {
            let pipe: Handle = Owned::new(CreateNamedPipeW(&name, PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE, 1, 4096, 4096, 0, None));
            let mut o = OVERLAPPED { hEvent: *done.0, ..Default::default() };
            let began = ConnectNamedPipe(*pipe, Some(&mut o));
            assert!(matches!(finish(&stop, *pipe, &o, began, 0), End::Failed), "nobody is there yet");
            let mut o = OVERLAPPED { hEvent: *done.0, ..Default::default() };
            let began = ConnectNamedPipe(*pipe, Some(&mut o));
            let mut other = std::fs::OpenOptions::new().read(true).write(true).open(name.to_string()).unwrap();
            assert!(matches!(finish(&stop, *pipe, &o, began, 3000), End::Done(_)));
            std::io::Write::write_all(&mut other, b"hello\n").unwrap();
            let mut b = [0u8; 64];
            let mut o = OVERLAPPED { hEvent: *done.0, ..Default::default() };
            let began = ReadFile(*pipe, Some(&mut b), None, Some(&mut o));
            assert!(matches!(finish(&stop, *pipe, &o, began, 3000), End::Done(6)));
            let _ = SetEvent(*stop.0);
            let mut o = OVERLAPPED { hEvent: *done.0, ..Default::default() };
            let began = ReadFile(*pipe, Some(&mut b), None, Some(&mut o));
            assert!(matches!(finish(&stop, *pipe, &o, began, 3000), End::Stopped));
        }
    }
    #[test]
    fn the_watch_can_be_dropped_at_once() {
        drop(watch(Arc::new(|_| {})));
    }
}
