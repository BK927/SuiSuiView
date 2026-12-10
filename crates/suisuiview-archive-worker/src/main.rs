//! `suisuiview-archive-worker`: reads RAR/CBR books for SuiSuiView.
//!
//! The viewer starts one worker per open RAR book and talks to it over
//! stdin/stdout in the frame format of `wire.rs`. The worker only reads: it
//! links libarchive's RAR and RAR5 readers and nothing that writes archives.
//! A malformed request ends the process; the viewer restarts it when needed.

#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
mod ffi;
#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
mod scan;
#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
mod session;
#[path = "../../suisuiview-source/src/source/rar/wire.rs"]
mod wire;

#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
fn main() {
    use std::io::{BufReader, BufWriter};
    use std::mem::ManuallyDrop;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    // No error dialogs: a crash ends the process and the viewer notices.
    // SAFETY: SetErrorMode only changes this process's error mode.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    }
    // Raw stdout: Rust's line buffering would flush mid-frame on every 0x0A.
    // SAFETY: the handle stays owned by the process; ManuallyDrop never
    // closes it.
    let stdout = ManuallyDrop::new(unsafe {
        std::fs::File::from_raw_handle(std::io::stdout().as_raw_handle())
    });
    let mut out = session::Out::new(BufWriter::with_capacity(64 * 1024, &*stdout));
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut current: Option<session::Session> = None;
    loop {
        let body = match wire::read_frame(&mut input, wire::MAX_REQUEST_BYTES) {
            Ok(Some(body)) => body,
            // The viewer closed the pipe: it no longer needs this book.
            Ok(None) => return,
            Err(_) => std::process::exit(2),
        };
        let Some(request) = wire::decode_request(&body) else {
            std::process::exit(2);
        };
        let written = match request {
            wire::Request::Open { path } => {
                current = None;
                match session::Session::open(path, &mut out) {
                    Ok(Ok((opened, info))) => {
                        current = Some(opened);
                        out.send(|writer| wire::write_opened(writer, info))
                    }
                    Ok(Err(failure)) => out
                        .send(|writer| wire::write_failed(writer, failure.code, &failure.message)),
                    Err(error) => Err(error),
                }
            }
            wire::Request::Read { entry, cap, keep } => match current.as_mut() {
                Some(opened) => match opened.read(entry, cap, &keep, &mut out) {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(failure)) => out
                        .send(|writer| wire::write_failed(writer, failure.code, &failure.message)),
                    Err(error) => Err(error),
                },
                None => out.send(|writer| {
                    wire::write_failed(writer, wire::ErrorCode::BadRequest, "no archive is open")
                }),
            },
        };
        if written.and_then(|()| out.flush()).is_err() {
            // The viewer is gone.
            return;
        }
    }
}

#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
const SEM_FAILCRITICALERRORS: u32 = 0x0001;
#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
const SEM_NOOPENFILEERRORBOX: u32 = 0x8000;

#[cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]
#[link(name = "kernel32")]
extern "system" {
    fn SetErrorMode(mode: u32) -> u32;
}

#[cfg(not(all(windows, target_env = "msvc", target_pointer_width = "64")))]
fn main() {
    // The vendored libarchive configuration covers 64-bit Windows MSVC only.
    let _ = wire::MAX_REQUEST_BYTES;
    std::process::exit(3);
}
