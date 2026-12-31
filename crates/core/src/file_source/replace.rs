//! Protect an edited file from other writers, and swap in its saved version.
use super::{File, Path, io};
use std::{fs::Metadata, time::SystemTime};

/// Whether nobody can write into a file that `hold` keeps.
pub(crate) const DENIES_WRITING: bool = cfg!(windows);

/// A device that is always there and always empty.
pub(crate) const NOTHING: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Describe the file that `path` names now. The number belongs to this file
/// only, even if another one takes its name. Not every disk has such numbers.
#[cfg(windows)]
pub(crate) fn examine(path: &Path) -> io::Result<(Metadata, Option<(u64, u64)>)> {
    use std::{
        ffi::c_void,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        ptr::null_mut,
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut c_void, info: *mut [u32; 13]) -> i32;
        fn GetVolumeInformationByHandleW(
            file: *mut c_void,
            name: *mut u16,
            name_size: u32,
            serial: *mut u32,
            longest: *mut u32,
            flags: *mut u32,
            system: *mut u16,
            system_size: u32,
        ) -> i32;
    }
    const SUPPORTS_OPEN_BY_FILE_ID: u32 = 0x0100_0000;
    // Asking for no access works even while another program denies reading.
    let Ok(file) = File::options().access_mode(0).open(path) else {
        return Ok((path.metadata()?, None));
    };
    let handle = file.as_raw_handle();
    let (mut info, mut flags) = ([0; 13], 0);
    // SAFETY: The file stays open. The system writes 13 integers and the flags.
    // It skips the pointers that are null.
    let known = unsafe {
        GetFileInformationByHandle(handle, &mut info) != 0
            && GetVolumeInformationByHandleW(
                handle,
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            ) != 0
    };
    // On FAT the number tells the place in the folder, and a new name moves it.
    let id = (known && flags & SUPPORTS_OPEN_BY_FILE_ID != 0).then(|| {
        let [.., volume, _, _, _, high, low] = info;
        (volume.into(), u64::from(high) << 32 | u64::from(low))
    });
    Ok((file.metadata()?, id))
}

#[cfg(not(windows))]
pub(crate) fn examine(path: &Path) -> io::Result<(Metadata, Option<(u64, u64)>)> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.metadata()?;
    let id = (meta.dev(), meta.ino());
    Ok((meta, Some(id)))
}

/// When the file or its name changed last. Unlike the time of the last write,
/// this tells of a file that was moved here. Not every disk knows it. `follow`
/// is for the file that a link leads to, and not for the link.
#[cfg(windows)]
pub(crate) fn touched(path: &Path, follow: bool) -> io::Result<SystemTime> {
    use std::{
        ffi::c_void,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        time::Duration,
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut c_void,
            class: i32,
            info: *mut [i64; 5],
            size: u32,
        ) -> i32;
    }
    const BASIC_INFO: i32 = 0;
    const OPEN_LINK: u32 = 0x20_0000;
    // From 1601 to 1970, in steps of 100 ns.
    const EPOCH: i64 = 116_444_736_000_000_000;
    let written = path.metadata()?.modified()?;
    let flags = if follow { 0 } else { OPEN_LINK };
    let mut options = File::options();
    let options = options.access_mode(0).custom_flags(flags);
    let Ok(file) = options.open(path) else {
        return Ok(written);
    };
    // Four times, the last one being that of the change, and the attributes.
    let mut info = [0; 5];
    let size = size_of_val(&info) as u32;
    // SAFETY: The file stays open. The system writes no more than `size` bytes.
    let known = unsafe {
        GetFileInformationByHandleEx(file.as_raw_handle(), BASIC_INFO, &mut info, size) != 0
    };
    let steps = info[3].saturating_sub(EPOCH);
    let time = u64::try_from(steps).ok().filter(|_| known);
    let time = time.and_then(|steps| {
        let time = Duration::new(steps / 10_000_000, (steps % 10_000_000) as u32 * 100);
        SystemTime::UNIX_EPOCH.checked_add(time)
    });
    Ok(time.unwrap_or(written))
}

#[cfg(not(windows))]
pub(crate) fn touched(path: &Path, follow: bool) -> io::Result<SystemTime> {
    use std::{os::unix::fs::MetadataExt, time::Duration};
    let meta = if follow {
        path.metadata()?
    } else {
        path.symlink_metadata()?
    };
    let time = u64::try_from(meta.ctime()).ok().and_then(|secs| {
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, meta.ctime_nsec() as u32))
    });
    time.map_or_else(|| meta.modified(), Ok)
}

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
/// free name next to them. If it exists afterwards, it holds the old content.
/// After an error this means that `old` could not get its name back.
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
    // Without the right to change access lists it can only skip that step.
    const IGNORE_MERGE_ERRORS: u32 = 2;
    let same = Rights::of(old)?.same(&Rights::of(new)?);
    let flags = if same { IGNORE_MERGE_ERRORS } else { 0 };
    // SAFETY: All names are live and NUL terminated. The other pointers may be null.
    let done = unsafe {
        ReplaceFileW(
            from.as_ptr(),
            to.as_ptr(),
            spare.as_ptr(),
            flags,
            null_mut(),
            null_mut(),
        )
    };
    if done == 0 {
        let error = io::Error::last_os_error();
        // Only this failure leaves the file under its backup name.
        if error.raw_os_error() == Some(UNABLE_TO_MOVE_REPLACEMENT_2) {
            let _ = std::fs::rename(backup, old);
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn replace(old: &Path, new: &Path, _: &Path) -> io::Result<()> {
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
    if let Some(old) = old {
        #[cfg(windows)]
        copy_rights(old, file.path())?;
        #[cfg(not(windows))]
        settle(file.as_file(), old)?;
    }
    Ok(file)
}

/// Follow rights that changed while the content was written. ReplaceFileW
/// takes them over by itself.
#[cfg(windows)]
pub(crate) fn settle(_: &File, _: &Path) -> io::Result<()> {
    Ok(())
}

/// Give `new` the owner, mode and access list of `old`. Work on the open file,
/// because its name could lead somewhere else by now.
#[cfg(not(windows))]
pub(crate) fn settle(new: &File, old: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
        let old = File::open(old)?;
        let meta = old.metadata()?;
        let mut mode = meta.mode() & 0o7777;
        if fchown(new, Some(meta.uid()), Some(meta.gid())).is_err() {
            // These rights would apply to another owner or group.
            mode &= 0o707;
        }
        #[cfg(target_os = "macos")]
        copy_list(&old, new)?;
        new.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Replace the whole access list, with the entries inherited from the folder.
#[cfg(target_os = "macos")]
fn copy_list(old: &File, new: &File) -> io::Result<()> {
    use std::{ffi::c_void, os::fd::AsRawFd};
    unsafe extern "C" {
        fn acl_get_fd_np(file: i32, kind: i32) -> *mut c_void;
        fn acl_set_fd_np(file: i32, list: *mut c_void, kind: i32) -> i32;
        fn acl_init(count: i32) -> *mut c_void;
        fn acl_free(list: *mut c_void) -> i32;
    }
    const EXTENDED: i32 = 0x100;
    // SAFETY: Both files stay open, and the list is checked, used and freed
    // once within this function.
    unsafe {
        let mut list = acl_get_fd_np(old.as_raw_fd(), EXTENDED);
        if list.is_null() {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
            list = acl_init(0);
            if list.is_null() {
                return Err(io::Error::last_os_error());
            }
        }
        let done = acl_set_fd_np(new.as_raw_fd(), list, EXTENDED);
        let error = io::Error::last_os_error();
        acl_free(list);
        if done == 0 { Ok(()) } else { Err(error) }
    }
}

/// The security descriptor of a file with its access list.
#[cfg(windows)]
struct Rights(Vec<u64>);

#[cfg(windows)]
impl Rights {
    fn of(path: &Path) -> io::Result<Self> {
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
        }
        const INSUFFICIENT_BUFFER: i32 = 122;
        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // The descriptor starts with integers and offsets, so align it for them.
        let mut descriptor = vec![0u64; 64];
        loop {
            let size = size_of_val(&descriptor[..]) as u32;
            let mut needed = 0;
            let data = descriptor.as_mut_ptr().cast();
            // SAFETY: The name is NUL terminated and the buffer holds `size` bytes.
            if unsafe { GetFileSecurityW(path.as_ptr(), DACL, data, size, &mut needed) } != 0 {
                return Ok(Self(descriptor));
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(INSUFFICIENT_BUFFER) || needed <= size {
                return Err(error);
            }
            descriptor.resize(needed.div_ceil(8) as usize, 0);
        }
    }

    /// Whether the access is protected from inheritance, and its list.
    fn list(&self) -> (bool, Vec<u8>) {
        const PROTECTED: u16 = 0x1000;
        let bytes: Vec<u8> = self.0.iter().flat_map(|n| n.to_ne_bytes()).collect();
        let short = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        // The offset of the list follows those of the owner, group and audit list.
        let at = usize::from(short(16)) + (usize::from(short(18)) << 16);
        // Without a list everyone has access. Otherwise its size follows its version.
        let list = match at {
            0 => Vec::new(),
            at => bytes[at..at + usize::from(short(at + 2))].to_vec(),
        };
        (short(2) & PROTECTED != 0, list)
    }

    fn same(&self, other: &Self) -> bool {
        self.list() == other.list()
    }
}

#[cfg(windows)]
const DACL: u32 = 4;

/// Give `new` the access list of `old`. Skip it if the folder already did,
/// because a shared folder can deny changing access lists.
#[cfg(windows)]
fn copy_rights(old: &Path, new: &Path) -> io::Result<()> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt};
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn SetFileSecurityW(path: *const u16, parts: u32, descriptor: *const c_void) -> i32;
    }
    let rights = Rights::of(old)?;
    if rights.same(&Rights::of(new)?) {
        return Ok(());
    }
    let new: Vec<u16> = new.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The name is NUL terminated and the descriptor came from the system.
    if unsafe { SetFileSecurityW(new.as_ptr(), DACL, rights.0.as_ptr().cast()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::{Buffer, Edit, Expected, FileSource, Stamp};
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

        let mut stamp = Stamp::of(&path).unwrap();
        let (cancel, progress) = Default::default();
        // Another program keeps the file from being replaced.
        let reader = File::options().read(true).share_mode(1 | 2).open(&path);
        let snapshot = buffer.snapshot();
        let refused = snapshot.save(&path, &Expected::Same(stamp.clone()), &cancel, &progress);
        assert!(refused.is_err());
        drop(reader);
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        for text in ["xone\n", "yxone\n", "zyxone\n"] {
            let snapshot = buffer.snapshot();
            stamp = snapshot
                .save(&path, &Expected::Same(stamp.clone()), &cancel, &progress)
                .unwrap()
                .stamp;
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
    fn a_new_time_on_a_locked_file_keeps_the_edits() {
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("touched.txt");
        fs::write(&path, "one\ntwo\n").unwrap();
        let source = FileSource::open(&path).unwrap();
        let index = source.start_index().unwrap().finish(&source).unwrap();
        let mut buffer = Buffer::new(index).unwrap();
        buffer.edit(4..4, "x", Edit::Type, 4..4).unwrap();
        let stamp = Stamp::of(&path).unwrap();
        // The lock denies writing, but not setting the time.
        let mut options = File::options();
        let other = options.access_mode(FILE_WRITE_ATTRIBUTES).open(&path);
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1 << 30);
        other.unwrap().set_modified(time).unwrap();
        assert_ne!(stamp, Stamp::of(&path).unwrap());

        let (cancel, progress) = Default::default();
        let text = buffer.text(0..buffer.len(), &cancel).unwrap();
        assert_eq!(text, "one\nxtwo\n");
        let snapshot = buffer.snapshot();
        let asked = snapshot.save(&path, &Expected::Same(stamp.clone()), &cancel, &progress);
        assert!(matches!(asked, Err(crate::SaveError::Changed)), "{asked:?}");
        let copy = dir.path().join("copy.txt");
        for target in [&copy, &path] {
            snapshot
                .save(target, &Expected::Any, &cancel, &progress)
                .unwrap();
            assert_eq!(fs::read(target).unwrap(), b"one\nxtwo\n");
        }
        assert!(buffer.undo().is_some());
        let text = buffer.text(0..buffer.len(), &cancel).unwrap();
        assert_eq!(text, "one\ntwo\n");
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
        // In a folder that passes nothing on, these entries are not inherited.
        icacls(&path, &["/remove:g", "*S-1-5-18", "*S-1-5-32-544"]);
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
        let stamp = Stamp::of(&path).unwrap();
        let (cancel, progress) = Default::default();
        let snapshot = buffer.snapshot();
        snapshot
            .save(&path, &Expected::Same(stamp.clone()), &cancel, &progress)
            .unwrap();
        assert_eq!(icacls(&path, &[]), private);

        // The same goes for a list of matches that takes its place.
        let copy = dir.path().join("copy.txt");
        fs::copy(&path, &copy).unwrap();
        let source = FileSource::open(&copy).unwrap();
        let index = source.start_index().unwrap().finish(&source).unwrap();
        let other = Buffer::new(index).unwrap().now();
        drop((snapshot, buffer));
        other
            .export(
                &path,
                &Expected::Same(crate::Stamp::of(&path).unwrap()),
                "\n",
                [0],
                &cancel,
            )
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"1\txsecret\n");
        assert_eq!(icacls(&path, &[]), private);
    }
    #[test]
    fn the_right_to_change_files_is_enough() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("shared");
        fs::create_dir(&folder).unwrap();
        let icacls = |args: &[&str]| {
            let run = std::process::Command::new("icacls")
                .arg(&folder)
                .args(args)
                .output();
            assert!(run.unwrap().status.success());
        };
        // Without the second entry the owner may always change the list.
        let user = format!("{}:(OI)(CI)M", std::env::var("USERNAME").unwrap());
        icacls(&["/grant:r", &user, "*S-1-3-4:(OI)(CI)M", "/inheritance:r"]);
        let path = folder.join("sample.txt");
        fs::write(&path, "one\n").unwrap();
        let source = FileSource::open(&path).unwrap();
        let index = source.start_index().unwrap().finish(&source).unwrap();
        let mut buffer = Buffer::new(index).unwrap();
        buffer.edit(0..0, "x", Edit::Type, 0..0).unwrap();
        let stamp = Stamp::of(&path).unwrap();
        let (cancel, progress) = Default::default();
        let snapshot = buffer.snapshot();
        let saved = snapshot.save(&path, &Expected::Same(stamp.clone()), &cancel, &progress);
        assert!(saved.is_ok(), "{saved:?}");
        assert_eq!(fs::read(&path).unwrap(), b"xone\n");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_file_without_an_access_list_does_not_inherit_one() {
    let dir = tempfile::tempdir().unwrap();
    let run = |tool: &str, args: &[&str], path: &Path| {
        let out = std::process::Command::new(tool)
            .args(args)
            .arg(path)
            .output();
        let out = out.unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let rule = "everyone allow read,file_inherit";
    run("/bin/chmod", &["+a", rule], dir.path());
    let old = dir.path().join("private.txt");
    std::fs::write(&old, "secret").unwrap();
    let listed = |path: &Path| run("/bin/ls", &["-le"], path).contains("everyone");
    assert!(listed(&old));
    assert!(listed(draft(dir.path(), Some(&old)).unwrap().path()));
    run("/bin/chmod", &["-N"], &old);
    assert!(!listed(draft(dir.path(), Some(&old)).unwrap().path()));
}
