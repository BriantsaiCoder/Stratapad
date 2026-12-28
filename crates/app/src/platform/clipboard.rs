//! Plain text on the system clipboard. The document worker calls this, so a
//! program that is slow to hand over its data never blocks the window.
use std::io;

#[cfg(windows)]
#[allow(unsafe_code, reason = "Win32 clipboard with owned memory blocks")]
mod system {
    use super::io;
    use std::time::Duration;
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
                OpenClipboard, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        },
    };

    const TEXT: u32 = 13; // CF_UNICODETEXT

    struct Open;
    impl Open {
        fn new(window: isize) -> io::Result<Self> {
            let mut tries = 0;
            loop {
                // SAFETY: The handle is only passed on. A window that is gone fails.
                match unsafe { OpenClipboard(Some(HWND(window as _))) } {
                    Ok(()) => return Ok(Self),
                    // Another program is using it for a moment.
                    Err(_) if tries < 20 => tries += 1,
                    Err(e) => return Err(e.into()),
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: This thread opened the clipboard.
            let _ = unsafe { CloseClipboard() };
        }
    }

    pub fn copy(window: isize, text: &str) -> io::Result<()> {
        let data: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let _open = Open::new(window)?;
        // SAFETY: The block holds all of `data`. The system owns it once
        // SetClipboardData succeeds, and it is freed here otherwise.
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&data[..]))?;
            let place = GlobalLock(block).cast::<u16>();
            if place.is_null() {
                let error = io::Error::last_os_error();
                let _ = GlobalFree(Some(block));
                return Err(error);
            }
            place.copy_from_nonoverlapping(data.as_ptr(), data.len());
            let _ = GlobalUnlock(block);
            let put = EmptyClipboard().and_then(|()| SetClipboardData(TEXT, Some(HANDLE(block.0))));
            if let Err(e) = put {
                let _ = GlobalFree(Some(block));
                return Err(e.into());
            }
        }
        Ok(())
    }

    pub fn paste(window: isize) -> io::Result<Option<String>> {
        // SAFETY: No pointers are involved.
        if unsafe { IsClipboardFormatAvailable(TEXT) }.is_err() {
            return Ok(None);
        }
        let _open = Open::new(window)?;
        // SAFETY: The system owns the block until the clipboard is closed. It
        // stays locked while its own size limits the slice.
        unsafe {
            let block = HGLOBAL(GetClipboardData(TEXT)?.0);
            let place = GlobalLock(block).cast::<u16>();
            if place.is_null() {
                return Err(io::Error::last_os_error());
            }
            let data = std::slice::from_raw_parts(place, GlobalSize(block) / 2);
            let end = data.iter().position(|&c| c == 0).unwrap_or(data.len());
            let text = String::from_utf16_lossy(&data[..end]);
            let _ = GlobalUnlock(block);
            Ok(Some(text))
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::io;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    pub fn copy(_: isize, text: &str) -> io::Result<()> {
        let mut tool = Command::new("/usr/bin/pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(Stdio::piped())
            .spawn()?;
        let sent = tool.stdin.take().expect("piped").write_all(text.as_bytes());
        let status = tool.wait()?;
        sent?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("pbcopy failed"))
        }
    }

    pub fn paste(_: isize) -> io::Result<Option<String>> {
        let out = Command::new("/usr/bin/pbpaste")
            .env("LC_CTYPE", "UTF-8")
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other("pbpaste failed"));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Ok((!text.is_empty()).then_some(text))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    use super::io;

    pub fn copy(_: isize, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn paste(_: isize) -> io::Result<Option<String>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub use system::{copy, paste};
