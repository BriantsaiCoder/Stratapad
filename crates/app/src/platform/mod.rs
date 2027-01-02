mod clipboard;
pub mod text;

use crate::shelf::Halted;

pub use clipboard::{copy, paste};

/// The line ending for documents that have none yet.
pub fn newline() -> &'static str {
    if cfg!(windows) { "\r\n" } else { "\n" }
}

/// Windows codes for a file that another program has open or locked.
fn in_use(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
}

pub fn edit_error(e: &std::io::Error) -> &'static str {
    if in_use(e) {
        return "其他程式正在寫入這個檔案，所以無法編輯。內容沒有變更，請關閉該程式後再試。";
    }
    read_error(e)
}

/// Why a save failed and what helps.
pub fn save_error(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    if let Some(halted) = e.get_ref().and_then(|e| e.downcast_ref::<Halted>()) {
        return halted.told;
    }
    if in_use(e) {
        return "檔案正由其他程式使用。請關閉該程式後重試，或另存新檔。";
    }
    match e.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            "沒有寫入權限，或檔案為唯讀。請確認權限後重試，或另存到其他位置。"
        }
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded | ErrorKind::FileTooLarge => {
            "磁碟空間不足。請清出空間後重試，或另存到其他磁碟。"
        }
        ErrorKind::NotFound => "找不到存放位置。請確認磁碟或資料夾仍在，或另存新檔。",
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof => {
            "原始檔案的內容已在外部改變，無法完整寫出。請另行備份你的修改。"
        }
        _ => "寫入失敗。請檢查磁碟和連線後重試，或另存新檔。",
    }
}

pub fn read_error(e: &std::io::Error) -> &'static str {
    use std::io;
    #[cfg(windows)]
    {
        use std::error::Error;
        // Opening returns the OS error directly. A failed block read adds byte offsets.
        let code = e
            .raw_os_error()
            .or_else(|| e.source()?.downcast_ref::<io::Error>()?.raw_os_error());
        // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
        if matches!(code, Some(32 | 33)) {
            return "檔案正由其他程式占用。請等候或關閉占用檔案的程式，再按「重新載入」。";
        }
    }
    match e.kind() {
        io::ErrorKind::NotFound => "找不到檔案。請檢查路徑，或重新開啟。",
        io::ErrorKind::PermissionDenied => "沒有讀取權限。請確認檔案權限後重新載入。",
        io::ErrorKind::InvalidInput => "請檢查行號、檔案類型或編碼與 BOM 是否一致。",
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
            "檔案已在外部變更。請重新載入以查看最新內容。"
        }
        _ => "讀取失敗。請檢查磁碟和連線，再重新載入。",
    }
}

/// Why a file or folder among many could not be read, in a few words.
pub fn unread(e: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    if in_use(e) {
        return "正由其他程式使用";
    }
    match e.kind() {
        ErrorKind::NotFound => "已不存在",
        ErrorKind::PermissionDenied => "沒有讀取權限",
        ErrorKind::NotADirectory => "不是資料夾",
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof => "讀取時內容剛好變更",
        // The system can say so about any file, the search only about rules.
        ErrorKind::FileTooLarge if e.raw_os_error().is_none() => "排除規則太多，沒有套用",
        _ => "讀取失敗，請檢查磁碟和連線",
    }
}

#[cfg(all(test, windows))]
#[test]
fn sharing_conflicts_explain_retry_and_do_not_mask_other_failures() {
    use std::io;
    for code in [32, 33] {
        let err = io::Error::from_raw_os_error(code);
        let message = read_error(&err);
        assert!(
            message.contains("占用") && message.contains("重新載入"),
            "{message}"
        );
    }
    assert!(read_error(&io::ErrorKind::PermissionDenied.into()).contains("權限"));
    assert!(read_error(&io::Error::other("disk")).contains("磁碟"));
}

pub fn mono() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "Consolas"
    }
}

pub fn fit_window(window: &slint::Window) {
    use slint::winit_030::WinitWindowAccessor;

    // At high DPI the preferred size can put both scrollbars off-screen.
    if cfg!(target_os = "windows") {
        window.with_winit_window(|win| {
            if let Some(monitor) = win.current_monitor() {
                let screen = monitor.size();
                let size = win.outer_size();
                if size.width > screen.width * 9 / 10 || size.height > screen.height * 9 / 10 {
                    window.set_maximized(true);
                }
            }
        });
    }
}

/// `preedit` gets the text an input method is composing and the byte position of
/// its caret, or no text once it is done.
pub fn protect_ime_shortcuts(
    ui: &crate::ui::Pad,
    dropped: impl Fn(std::path::PathBuf) + 'static,
    preedit: impl Fn(&str, usize) + 'static,
) {
    use slint::ComponentHandle;
    use slint::winit_030::{
        EventResult, WinitWindowAccessor,
        winit::event::{Ime, WindowEvent},
    };

    let handle = ui.as_weak();
    ui.on_bypass_ime(move || {
        if let Some(ui) = handle.upgrade()
            && ui.get_digits()
        {
            ui.window().with_winit_window(|w| w.set_ime_allowed(false));
        }
    });
    {
        // Microsoft Bopomofo can commit between Ctrl-down and the shortcut key.
        let handle = ui.as_weak();
        let rescaled = std::cell::Cell::new(false);
        ui.window().on_winit_window_event(move |window, event| {
            if let WindowEvent::DroppedFile(path) = event
                && handle.upgrade().is_some_and(|u| !u.get_composing())
            {
                dropped(path.clone());
            }
            match event {
                WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                    preedit(text.as_str(), cursor.map_or(text.len(), |c| c.1));
                }
                WindowEvent::Ime(Ime::Disabled) => preedit("", 0),
                _ => {}
            }
            if let WindowEvent::MouseInput { .. } = event
                && let Some(ui) = handle.upgrade()
                && ui.get_digits()
            {
                // Slint turns the input method on again for a click in the focused field.
                slint::Timer::single_shot(Default::default(), move || ui.invoke_bypass_ime());
            }
            if !cfg!(target_os = "windows") {
                return EventResult::Propagate;
            }
            match event {
                WindowEvent::ScaleFactorChanged { .. } => rescaled.set(true),
                // A maximized window keeps its size at a new scale, so no resize fits the layout
                // to it. The software renderer panics if the layout is larger than its buffer.
                WindowEvent::RedrawRequested if rescaled.take() => {
                    let size = window.size().to_logical(window.scale_factor());
                    let resized = slint::platform::WindowEvent::Resized { size };
                    if let Err(error) = window.dispatch_event_with_result(resized) {
                        tracing::error!(%error, ?size, "cannot fit the layout to the window");
                    }
                }
                _ => {}
            }
            let ctrl = match event {
                WindowEvent::ModifiersChanged(mods) => mods.state().control_key(),
                WindowEvent::Focused(false) => false,
                _ => return EventResult::Propagate,
            };
            if let Some(ui) = handle.upgrade() {
                ui.set_ime_control(ctrl && ui.get_composing());
            }
            EventResult::Propagate
        });
    }
}

// Hard timeout only, after unsaved changes were saved or given up. A save that
// is cut off leaves the file as it was, next to an unfinished scratch file.
// ExitProcess can deadlock in DLL detach if a blocked worker holds a lock.
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Win32 self-termination without DLL detach on a hard timeout"
)]
pub fn exit_on_timeout() -> ! {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
    }
    // SAFETY: The OS-provided pseudo-handle always names this process.
    // It is borrowed for this call only and must not be closed.
    unsafe {
        TerminateProcess(GetCurrentProcess(), 124);
    }
    // Successful self-termination never returns.
    std::process::exit(124)
}

#[cfg(not(windows))]
pub fn exit_on_timeout() -> ! {
    std::process::exit(124)
}

/// Native window handle for the text surface. Zero where it is unsupported.
pub fn window_id(window: &slint::Window) -> isize {
    use slint::winit_030::{
        WinitWindowAccessor,
        winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
    };
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        })
        .flatten()
        .unwrap_or(0)
}

/// Make the system ask before it signs out or shuts down while `unsaved` holds.
#[cfg(windows)]
#[allow(unsafe_code, reason = "Win32 window subclass for WM_QUERYENDSESSION")]
pub fn hold_sign_out<F: Fn() -> bool + 'static>(window: &slint::Window, unsaved: F) {
    use std::ffi::c_void;
    type Proc = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;
    #[link(name = "comctl32")]
    unsafe extern "system" {
        fn SetWindowSubclass(window: isize, run: Proc, id: usize, data: usize) -> i32;
        fn DefSubclassProc(window: isize, message: u32, w: usize, l: isize) -> isize;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShutdownBlockReasonCreate(window: isize, reason: *const u16) -> i32;
        fn ShutdownBlockReasonDestroy(window: isize) -> i32;
    }
    unsafe extern "system" fn run<F: Fn() -> bool>(
        window: isize,
        message: u32,
        w: usize,
        l: isize,
        _: usize,
        data: usize,
    ) -> isize {
        const QUERY_END_SESSION: u32 = 0x11;
        const END_SESSION: u32 = 0x16;
        // SAFETY: The closure was leaked below, so it outlives the window. The
        // system calls this on the thread of the window with valid arguments.
        unsafe {
            if message == QUERY_END_SESSION && (*(data as *const F))() {
                let reason = "有未儲存的修改。請先回到 Stratapad 儲存。\0";
                let reason: Vec<u16> = reason.encode_utf16().collect();
                ShutdownBlockReasonCreate(window, reason.as_ptr());
                return 0;
            }
            if message == END_SESSION {
                ShutdownBlockReasonDestroy(window);
            }
            DefSubclassProc(window, message, w, l)
        }
    }
    let data = Box::into_raw(Box::new(unsaved)).cast::<c_void>() as usize;
    // SAFETY: This runs on the thread of the window, which `run` belongs to.
    if unsafe { SetWindowSubclass(window_id(window), run::<F>, 1, data) } == 0 {
        tracing::error!("signing out will not ask about unsaved changes");
    }
}

#[cfg(not(windows))]
pub fn hold_sign_out(_: &slint::Window, _: impl Fn() -> bool + 'static) {}

/// Show a folder in the file manager of the system.
pub fn show_folder(path: &std::path::Path) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        // Never pick up a program of this name from the current folder.
        let root = std::env::var_os("SystemRoot").ok_or(std::io::ErrorKind::NotFound)?;
        std::path::PathBuf::from(root).join("explorer.exe")
    } else if is_mac() {
        "/usr/bin/open".into()
    } else {
        "xdg-open".into()
    };
    let mut child = std::process::Command::new(program).arg(path).spawn()?;
    // Explorer hands over to the running shell and ends. Its code tells nothing.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Year, month, day, hour, minute and second in the reader's time zone.
#[cfg(windows)]
#[allow(unsafe_code, reason = "Win32 time zone conversion")]
fn local_parts(seconds: i64) -> Option<[i32; 6]> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(file: *const u64, system: *mut [u16; 8]) -> i32;
        fn SystemTimeToTzSpecificLocalTime(
            zone: *const u8,
            utc: *const [u16; 8],
            local: *mut [u16; 8],
        ) -> i32;
    }
    // FILETIME counts 100 ns from 1601.
    let ticks = u64::try_from(seconds.checked_add(11_644_473_600)?).ok()?;
    // FILETIME wants the alignment of a u32 only, so a u64 is fine.
    let ticks = ticks.checked_mul(10_000_000)?;
    let (mut utc, mut local) = ([0; 8], [0; 8]);
    // SAFETY: SYSTEMTIME is eight u16. Every pointer is a live stack value, and
    // no zone means the current one.
    let done = unsafe {
        FileTimeToSystemTime(&ticks, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    let [year, month, _, day, hour, minute, second, _] = local.map(i32::from);
    done.then_some([year, month, day, hour, minute, second])
}

#[cfg(unix)]
#[allow(unsafe_code, reason = "POSIX time zone conversion")]
fn local_parts(seconds: i64) -> Option<[i32; 6]> {
    /// `struct tm` of macOS and Linux.
    #[repr(C)]
    struct Parts {
        fields: [i32; 9],
        offset: std::ffi::c_long,
        zone: *const std::ffi::c_char,
    }
    unsafe extern "C" {
        fn localtime_r(time: *const i64, parts: *mut Parts) -> *mut Parts;
    }
    let mut parts = Parts {
        fields: [0; 9],
        offset: 0,
        zone: std::ptr::null(),
    };
    // SAFETY: Both pointers are live stack values. The zone is never read.
    if unsafe { localtime_r(&seconds, &mut parts) }.is_null() {
        return None;
    }
    let [second, minute, hour, day, month, year, ..] = parts.fields;
    Some([year + 1900, month + 1, day, hour, minute, second])
}

pub fn local_time(time: std::time::SystemTime) -> String {
    let since = time.duration_since(std::time::UNIX_EPOCH);
    let seconds = since.ok().and_then(|s| i64::try_from(s.as_secs()).ok());
    match seconds.and_then(local_parts) {
        Some([year, month, day, hour, minute, second]) => {
            format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
        }
        None => "時間不明".into(),
    }
}

#[test]
fn local_times_differ_from_utc_by_the_zone_only() {
    use std::time::{Duration, UNIX_EPOCH};
    // 2026-12-29 12:34:56 UTC. No zone is further away than 14 hours.
    let text = local_time(UNIX_EPOCH + Duration::from_secs(1_798_547_696));
    assert!(text.starts_with("2026-12-"), "{text}");
    assert!(text.ends_with(":56") && text.len() == 19, "{text}");
    let [year, month, day, hour, ..] = local_parts(1_798_547_696).unwrap();
    assert_eq!((year, month), (2026, 12));
    assert!((-12..=14).contains(&((day - 29) * 24 + hour - 12)));
}

/// Put letters and their marks together (NFC). A name can have them apart and
/// still read the same.
#[cfg(windows)]
#[allow(unsafe_code, reason = "Text in and out of a system function")]
pub fn compose(text: &str) -> Option<String> {
    use windows::Win32::Globalization::{NormalizationC, NormalizeString};
    let text: Vec<u16> = text.encode_utf16().collect();
    // It never gets three times as long.
    let mut whole = vec![0; text.len() * 3];
    // SAFETY: Both are slices that are live during the call.
    let len = unsafe { NormalizeString(NormalizationC, &text, Some(&mut whole)) };
    let whole = whole.get(..usize::try_from(len).ok()?)?;
    String::from_utf16(whole)
        .ok()
        .filter(|text| !text.is_empty())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code, reason = "Text in and out of Core Foundation")]
pub fn compose(text: &str) -> Option<String> {
    use std::ffi::c_void;
    const UTF_8: u32 = 0x0800_0100;
    const COMPOSED: isize = 2;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateMutable(alloc: *const c_void, most: isize) -> *mut c_void;
        fn CFStringAppendCharacters(text: *mut c_void, from: *const u16, len: isize);
        fn CFStringNormalize(text: *mut c_void, form: isize);
        fn CFStringGetLength(text: *const c_void) -> isize;
        fn CFStringGetCString(text: *const c_void, to: *mut u8, len: isize, encoding: u32) -> u8;
        fn CFRelease(text: *const c_void);
    }
    let text: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: The string is made and released here, and both buffers are live
    // during the calls that get them along with their lengths.
    unsafe {
        let whole = CFStringCreateMutable(std::ptr::null(), 0);
        if whole.is_null() {
            return None;
        }
        CFStringAppendCharacters(whole, text.as_ptr(), text.len().cast_signed());
        CFStringNormalize(whole, COMPOSED);
        // No UTF-16 unit takes more than three bytes, and a NUL ends it.
        let most = CFStringGetLength(whole) * 3 + 1;
        let mut bytes = vec![0; most.cast_unsigned()];
        let done = CFStringGetCString(whole, bytes.as_mut_ptr(), most, UTF_8) != 0;
        CFRelease(whole);
        let end = bytes.iter().position(|byte| *byte == 0)?;
        bytes.truncate(end);
        done.then(|| String::from_utf8(bytes).ok()).flatten()
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn compose(_: &str) -> Option<String> {
    None
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn letters_and_marks_come_together() {
    for (apart, whole) in [
        ("cafe\u{301}.txt", "café.txt"),
        ("\u{1112}\u{1161}\u{11ab}", "한"),
        // Composition leaves these three apart, so the text gets longer.
        ("\u{1d160}", "\u{1d158}\u{1d165}\u{1d16e}"),
        ("報告\u{1f600}", "報告\u{1f600}"),
    ] {
        assert_eq!(compose(apart).as_deref(), Some(whole));
    }
}

pub fn is_mac() -> bool {
    cfg!(target_os = "macos")
}
pub fn cjk() -> &'static str {
    if is_mac() {
        "PingFang TC"
    } else {
        "Microsoft JhengHei"
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "System file picker with an owned UTF-16 result buffer"
)]
pub fn pick(
    window: &slint::Window,
    save: Option<&std::path::Path>,
) -> Result<Option<std::path::PathBuf>, ()> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    // OPENFILENAMEW uses one-byte packing only on Win32 x86.
    #[cfg_attr(target_arch = "x86", repr(C, packed))]
    #[cfg_attr(not(target_arch = "x86"), repr(C))]
    struct OpenFile {
        size: u32,
        owner: isize,
        instance: usize,
        filter: *const u16,
        custom: *mut u16,
        max_custom: u32,
        index: u32,
        file: *mut u16,
        capacity: u32,
        short: *mut u16,
        max_short: u32,
        dir: *const u16,
        title: *const u16,
        flags: u32,
        offset: u16,
        extension: u16,
        suffix: *const u16,
        data: isize,
        hook: usize,
        template: *const u16,
        reserved: usize,
        reserved_value: u32,
        extra: u32,
    }
    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(dialog: *mut OpenFile) -> i32;
        fn GetSaveFileNameW(dialog: *mut OpenFile) -> i32;
        fn CommDlgExtendedError() -> u32;
    }
    let owner = match window_id(window) {
        0 => return Err(()),
        id => id,
    };
    let mut path = vec![0u16; 32768];
    if let Some(old) = save {
        // Keep the final NUL.
        let last = path.len() - 1;
        for (to, from) in path[..last].iter_mut().zip(old.as_os_str().encode_wide()) {
            *to = from;
        }
    }
    let filter: Vec<_> = "所有檔案\0*.*\0文字與記錄檔\0*.txt;*.log;*.csv\0\0"
        .encode_utf16()
        .collect();
    // SAFETY: All fields are integers or nullable raw pointers. Zero means absent.
    let mut dialog: OpenFile = unsafe { std::mem::zeroed() };
    dialog.size = std::mem::size_of::<OpenFile>() as u32;
    dialog.owner = owner;
    dialog.filter = filter.as_ptr();
    dialog.index = 1;
    dialog.file = path.as_mut_ptr();
    dialog.capacity = path.len() as u32;
    // Explorer, no recent list, existing path, don't change process directory.
    dialog.flags = 0x80000 | 0x02000000 | 0x0800 | 0x08;
    // Ask before replacing a file and hide the read-only box, or require a file.
    dialog.flags |= if save.is_some() { 0x02 | 0x04 } else { 0x1000 };
    // SAFETY: The owner is live, the filter is double-NUL terminated and the buffers
    // are retained until this synchronous modal call returns.
    let done = unsafe {
        if save.is_some() {
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        }
    };
    if done == 0 {
        // SAFETY: Reads the error from the preceding common dialog on this thread.
        return if unsafe { CommDlgExtendedError() } == 0 {
            Ok(None)
        } else {
            Err(())
        };
    }
    let len = path.iter().position(|c| *c == 0).ok_or(())?;
    Ok(Some(std::ffi::OsString::from_wide(&path[..len]).into()))
}

/// The name is an argument after the options, so it cannot become one of them
/// or a part of the script.
#[cfg(target_os = "macos")]
fn script_with(run: &mut std::process::Command, line: &str, name: &std::ffi::OsStr) {
    run.args(["-e", "on run argv", "-e", line, "-e", "end run", "--"]);
    run.arg(name);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_file_name_is_never_read_as_a_script() {
    for name in ["-ereturn 1", "-e", "--", "a\" & 1"] {
        let mut run = std::process::Command::new("/usr/bin/osascript");
        script_with(&mut run, "return item 1 of argv", name.as_ref());
        let out = run.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(text.trim_end(), name, "{:?}", out.stderr);
    }
}

#[cfg(target_os = "macos")]
pub fn pick(
    _: &slint::Window,
    save: Option<&std::path::Path>,
) -> Result<Option<std::path::PathBuf>, ()> {
    let mut run = std::process::Command::new("/usr/bin/osascript");
    if let Some(old) = save {
        let ask = "POSIX path of (choose file name default name (item 1 of argv))";
        script_with(&mut run, ask, old.file_name().unwrap_or_default());
    } else {
        run.args(["-e", "POSIX path of (choose file)"]);
    }
    picked(&mut run)
}

/// The path that a dialog of the system returns.
#[cfg(target_os = "macos")]
fn picked(run: &mut std::process::Command) -> Result<Option<std::path::PathBuf>, ()> {
    use std::os::unix::ffi::OsStringExt;
    let output = run.output().map_err(|_| ())?;
    if !output.status.success() {
        // AppleScript reports a user cancellation as error -128.
        return if String::from_utf8_lossy(&output.stderr).contains("(-128)") {
            Ok(None)
        } else {
            Err(())
        };
    }
    let mut path = output.stdout;
    if path.last() == Some(&b'\n') {
        path.pop();
    }
    Ok(Some(std::ffi::OsString::from_vec(path).into()))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn pick(
    _: &slint::Window,
    _: Option<&std::path::Path>,
) -> Result<Option<std::path::PathBuf>, ()> {
    Err(())
}

/// Ask for a folder, and begin at this one.
#[cfg(windows)]
#[allow(unsafe_code, reason = "System folder dialog through COM")]
pub fn pick_folder(
    window: &slint::Window,
    begin: &std::path::Path,
) -> Result<Option<std::path::PathBuf>, ()> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::Shell::{
            FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
            IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
        },
    };
    let owner = match window_id(window) {
        0 => return Err(()),
        id => HWND(id as *mut _),
    };
    let pick = || -> windows::core::Result<std::path::PathBuf> {
        // SAFETY: COM is ready on this thread and the owner is live until the
        // synchronous modal call returns. The path ends with a NUL and is freed once.
        unsafe {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let options = dialog.GetOptions()?;
            dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)?;
            // Without it the system knows a better place.
            let begin = windows::core::HSTRING::from(begin);
            if let Ok(begin) = SHCreateItemFromParsingName::<_, _, IShellItem>(&begin, None) {
                let _ = dialog.SetFolder(&begin);
            }
            dialog.Show(Some(owner))?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = std::ffi::OsString::from_wide(name.as_wide());
            CoTaskMemFree(Some(name.as_ptr().cast()));
            Ok(path.into())
        }
    };
    // SAFETY: This thread runs the message loop of the window. Every success is
    // undone below, after everything from COM is gone.
    let ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let picked = pick();
    if ready.is_ok() {
        // SAFETY: See above.
        unsafe { CoUninitialize() };
    }
    match picked {
        Ok(path) => Ok(Some(path)),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(None),
        Err(e) => {
            tracing::warn!("cannot ask for a folder: {e}");
            Err(())
        }
    }
}

#[cfg(target_os = "macos")]
pub fn pick_folder(
    _: &slint::Window,
    _: &std::path::Path,
) -> Result<Option<std::path::PathBuf>, ()> {
    let mut run = std::process::Command::new("/usr/bin/osascript");
    picked(run.args(["-e", "POSIX path of (choose folder)"]))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn pick_folder(
    _: &slint::Window,
    _: &std::path::Path,
) -> Result<Option<std::path::PathBuf>, ()> {
    Err(())
}
