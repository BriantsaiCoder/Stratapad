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
                if size.width > screen.width || size.height > screen.height {
                    window.set_maximized(true);
                }
            }
        });
    }
}

pub fn protect_ime_shortcuts(ui: &crate::ui::Pad) {
    use slint::ComponentHandle;
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};

    if cfg!(target_os = "windows") {
        // Microsoft Bopomofo can commit between Ctrl-down and the shortcut key.
        let handle = ui.as_weak();
        ui.window().on_winit_window_event(move |_, event| {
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

// Hard timeout only, while the M0 process owns no writable user data.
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
