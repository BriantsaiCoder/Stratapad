//! Protect an edited file from other writers, and swap in its saved version.
use super::{File, Path, io};

/// Open the same file again and deny writing to others while it stays open.
/// Renaming and deleting it stay possible, because they keep its bytes.
#[cfg(windows)]
pub(crate) fn hold(file: &File) -> io::Result<File> {
    use std::{
        ffi::c_void,
        os::windows::io::{AsRawHandle, FromRawHandle},
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReOpenFile(file: *mut c_void, access: u32, share: u32, flags: u32) -> *mut c_void;
    }
    const GENERIC_READ: u32 = 0x8000_0000;
    const SHARE_READ_DELETE: u32 = 1 | 4;
    // SAFETY: The handle is borrowed from a live file for this call only.
    let held = unsafe { ReOpenFile(file.as_raw_handle(), GENERIC_READ, SHARE_READ_DELETE, 0) };
    if held.addr() == usize::MAX {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The call succeeded, so this is a new handle that nothing else owns.
    Ok(unsafe { File::from_raw_handle(held) })
}

/// Only Windows can deny writing. Elsewhere every read still checks the file.
#[cfg(not(windows))]
pub(crate) fn hold(file: &File) -> io::Result<File> {
    file.try_clone()
}

/// Put `new` in the place of `old`, which keeps its permissions. `backup` is a
/// free name next to them. On an error `old` still has its content.
#[cfg(windows)]
pub(crate) fn replace(old: &Path, new: &Path, backup: &Path) -> io::Result<()> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr::null_mut};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            old: *const u16,
            new: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut c_void,
            reserved: *mut c_void,
        ) -> i32;
    }
    const UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to, spare) = (wide(old), wide(new), wide(backup));
    // SAFETY: All names are live and NUL terminated. The other pointers may be null.
    let done = unsafe {
        ReplaceFileW(
            from.as_ptr(),
            to.as_ptr(),
            spare.as_ptr(),
            0,
            null_mut(),
            null_mut(),
        )
    };
    if done == 0 {
        let error = io::Error::last_os_error();
        // Only this failure leaves the file under its backup name.
        if error.raw_os_error() == Some(UNABLE_TO_MOVE_REPLACEMENT_2) {
            std::fs::rename(backup, old)?;
        }
        return Err(error);
    }
    // The new version is in place. A leftover backup must not look like a failure.
    let _ = std::fs::remove_file(backup);
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn replace(old: &Path, new: &Path, _: &Path) -> io::Result<()> {
    // They may have been tightened since the scratch file was created.
    #[cfg(unix)]
    copy_rights(old, new)?;
    std::fs::rename(new, old)
}

/// Create a scratch file that disappears unless it is kept. Nobody may read it
/// who cannot read `old`, the file that it will replace.
pub(crate) fn draft(dir: &Path, old: Option<&Path>) -> io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".stratapad-save-");
    #[cfg(unix)]
    if old.is_none() {
        // A new document gets the usual rights.
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    #[cfg(not(windows))]
    let file = builder.tempfile_in(dir)?;
    // Nobody else can open it before it is complete. Then its rights count.
    #[cfg(windows)]
    let file = builder.make_in(dir, |path| {
        use std::os::windows::fs::OpenOptionsExt;
        // Renaming and deleting it needs this while it is open here.
        const SHARE_DELETE: u32 = 4;
        let mut options = File::options();
        options.read(true).write(true).create_new(true);
        options.share_mode(SHARE_DELETE).open(path)
    })?;
    #[cfg(any(unix, windows))]
    if let Some(old) = old {
        copy_rights(old, file.path())?;
    }
    Ok(file)
}

/// Give `new` the owner, mode and access list of `old`.
#[cfg(unix)]
fn copy_rights(old: &Path, new: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
    let meta = old.metadata()?;
    let mut mode = meta.mode() & 0o7777;
    if chown(new, Some(meta.uid()), Some(meta.gid())).is_err() {
        // These rights would apply to another owner or group.
        mode &= 0o707;
    }
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::CString, ffi::c_char, ffi::c_void, os::unix::ffi::OsStrExt};
        unsafe extern "C" {
            fn copyfile(
                from: *const c_char,
                to: *const c_char,
                state: *mut c_void,
                parts: u32,
            ) -> i32;
        }
        const ACL: u32 = 1;
        let from = CString::new(old.as_os_str().as_bytes())?;
        let to = CString::new(new.as_os_str().as_bytes())?;
        // SAFETY: Both names are NUL terminated. No state is needed.
        if unsafe { copyfile(from.as_ptr(), to.as_ptr(), std::ptr::null_mut(), ACL) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    std::fs::set_permissions(new, std::fs::Permissions::from_mode(mode))
}

/// Give `new` the access list of `old`.
#[cfg(windows)]
fn copy_rights(old: &Path, new: &Path) -> io::Result<()> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt};
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetFileSecurityW(
            path: *const u16,
            parts: u32,
            descriptor: *mut c_void,
            size: u32,
            needed: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(path: *const u16, parts: u32, descriptor: *const c_void) -> i32;
    }
    const DACL: u32 = 4;
    const INSUFFICIENT_BUFFER: i32 = 122;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (old, new) = (wide(old), wide(new));
    // The descriptor starts with integers and offsets, so align it for them.
    let mut descriptor = vec![0u64; 64];
    loop {
        let size = size_of_val(&descriptor[..]) as u32;
        let mut needed = 0;
        let data = descriptor.as_mut_ptr().cast();
        // SAFETY: The name is NUL terminated and the buffer holds `size` bytes.
        if unsafe { GetFileSecurityW(old.as_ptr(), DACL, data, size, &mut needed) } != 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(INSUFFICIENT_BUFFER) || needed <= size {
            return Err(error);
        }
        descriptor.resize(needed.div_ceil(8) as usize, 0);
    }
    // SAFETY: The name is NUL terminated and the descriptor was filled above.
    if unsafe { SetFileSecurityW(new.as_ptr(), DACL, descriptor.as_ptr().cast()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::{Buffer, Edit, FileSource, Stamp};
    use std::{fs, os::windows::fs::MetadataExt, os::windows::fs::OpenOptionsExt};

    #[test]
    fn an_edited_file_is_locked_and_replaced_with_its_attributes() {
        const HIDDEN: u32 = 2;
        const TEMPORARY: u32 = 0x100;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("測試.txt");
        let mut options = File::options();
        options.write(true).create_new(true).attributes(HIDDEN);
        io::Write::write_all(&mut options.open(&path).unwrap(), b"one\n").unwrap();
        let created = path.metadata().unwrap().creation_time();
        let source = FileSource::open(&path).unwrap();
        let index = source.start_index().unwrap().finish(&source).unwrap();
        let mut buffer = Buffer::new(index).unwrap();
        let mut write = File::options();
        write.append(true);
        // Another program is writing: refuse the edit and change nothing.
        let writer = write.open(&path).unwrap();
        let busy = buffer.edit(0..0, "x", Edit::Type, 0..0).unwrap_err();
        assert_eq!(busy.raw_os_error(), Some(32));
        assert!(!buffer.dirty() && buffer.len() == 4);
        drop(writer);
        buffer.edit(0..0, "x", Edit::Type, 0..0).unwrap();
        assert_eq!(write.open(&path).unwrap_err().raw_os_error(), Some(32));

        let mut stamp = Stamp::new(&path.metadata().unwrap());
        let (cancel, progress) = Default::default();
        // Another program keeps the file from being replaced.
        let reader = File::options().read(true).share_mode(1 | 2).open(&path);
        let snapshot = buffer.snapshot();
        let refused = snapshot.save(&path, Some(&stamp), &cancel, &progress);
        assert!(refused.is_err());
        drop(reader);
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        for text in ["xone\n", "yxone\n", "zyxone\n"] {
            let snapshot = buffer.snapshot();
            stamp = snapshot
                .save(&path, Some(&stamp), &cancel, &progress)
                .unwrap();
            buffer.saved(&snapshot);
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
            let meta = path.metadata().unwrap();
            assert_eq!(meta.file_attributes() & (HIDDEN | TEMPORARY), HIDDEN);
            assert_eq!(meta.creation_time(), created);
            // The new file is free for other programs. The old one is gone.
            drop(write.open(&path).unwrap());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            let next = if text.len() == 5 { "y" } else { "z" };
            buffer.edit(0..0, next, Edit::Other, 0..0).unwrap();
        }
        while buffer.undo().is_some() {}
        let all = buffer.text(0..buffer.len(), &cancel).unwrap();
        assert_eq!(all, "one\n");
    }
    #[test]
    fn a_private_file_stays_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private.txt");
        fs::write(&path, "secret\n").unwrap();
        let icacls = |path: &Path, args: &[&str]| {
            let run = std::process::Command::new("icacls")
                .arg(path)
                .args(args)
                .output();
            let run = run.unwrap();
            assert!(run.status.success());
            let text = String::from_utf8_lossy(&run.stdout).into_owned();
            let text = text.replace(&*path.to_string_lossy(), "");
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let usual = icacls(&path, &[]);
        let user = format!("{}:F", std::env::var("USERNAME").unwrap());
        icacls(&path, &["/inheritance:r", "/grant:r", &user]);
        let private = icacls(&path, &[]);
        assert_ne!(private, usual);
        let draft = draft(dir.path(), Some(&path)).unwrap();
        let busy = File::open(draft.path()).unwrap_err();
        assert_eq!(busy.raw_os_error(), Some(32));
        let draft = draft.into_temp_path();
        assert_eq!(icacls(&draft, &[]), private);
        drop(draft);

        let source = FileSource::open(&path).unwrap();
        let index = source.start_index().unwrap().finish(&source).unwrap();
        let mut buffer = Buffer::new(index).unwrap();
        buffer.edit(0..0, "x", Edit::Type, 0..0).unwrap();
        let stamp = Stamp::new(&path.metadata().unwrap());
        let (cancel, progress) = Default::default();
        let snapshot = buffer.snapshot();
        snapshot
            .save(&path, Some(&stamp), &cancel, &progress)
            .unwrap();
        assert_eq!(icacls(&path, &[]), private);
    }
}
