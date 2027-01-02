#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod editor;
mod folder;
mod keys;
mod leave;
mod measure;
#[cfg(feature = "perf-trace")]
mod perf;
mod platform;
mod shelf;
mod shell;
mod ui;
mod viewer;
mod worker;

use slint::{
    ComponentHandle, Model, ModelRc, SharedString, VecModel, winit_030::WinitWindowAccessor,
};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, mpsc},
    time::Instant,
};

use editor::{Command, Go};
use keys::{Held, Press};
use platform::text;
use shelf::Shelf;
use shell::{Action, Shell};
use stratapad_core::RunKind;
use stratapad_session::Settings;
use ui::Pad;
use viewer::{Found, Frame, Line, Spot};
use worker::Request;

fn text_job(ui: &Pad) -> text::Job {
    let s = ui.get_surface();
    let px = |v: f32| (v * s.scale).round().max(0.) as u32;
    let argb = |brush: slint::Brush| brush.color().as_argb_encoded();
    text::Job {
        window: platform::window_id(ui.window()),
        style: text::Style {
            width: px(s.width),
            height: s.rows.max(0) as u32 * px(24.),
            left: px(s.left),
            top: px(s.top),
            scale: s.scale,
            cell: s.cell,
            control: s.control,
            ink: argb(s.ink),
            paper: argb(s.paper),
            gutter: argb(s.gutter),
            select: argb(s.select),
            mark: argb(s.mark),
            found: argb(s.found),
            teal: argb(s.teal),
            visible: s.visible,
        },
        rows: None,
        sent: None,
    }
}

/// The rows on screen and the text that an input method is still composing.
#[derive(Default)]
struct Shown {
    rows: Vec<text::Row>,
    width: usize,
    preedit: String,
    cursor: usize,
    /// The input method is done. Its text stays until the document has it too,
    /// so that nothing flickers.
    ending: bool,
    listed: Arc<Vec<Line>>,
    /// Which list these are from.
    version: u64,
}

thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::default();
}

impl Shown {
    fn compose(&self) -> Vec<text::Row> {
        let mut rows = self.rows.clone();
        if !self.preedit.is_empty()
            && let Some(row) = rows.iter_mut().find(|r| r.look.caret.is_some())
        {
            let (preedit, cursor) = (&self.preedit, self.cursor);
            (row.text, row.look) =
                editor::compose(&row.text, &row.look, preedit, cursor, self.width);
        }
        rows
    }
}

/// Show what an input method is composing. The text is empty at the end.
/// Return whether it has just begun.
fn show_preedit(ui: &Pad, painter: Option<&text::Painter>, preedit: &str, cursor: usize) -> bool {
    let ending = preedit.is_empty();
    let begins = SHOWN.with_borrow_mut(|shown| {
        let begins = !ending && (shown.preedit.is_empty() || shown.ending);
        shown.ending = ending;
        if !ending {
            (shown.preedit, shown.cursor) = (preedit.into(), cursor);
        }
        begins
    });
    if !ending {
        show_page(ui, painter, 0, None);
    }
    begins
}

/// The input method committed nothing, so no page will replace its text.
fn drop_preedit(ui: &Pad, painter: Option<&text::Painter>) {
    let left = SHOWN.with_borrow_mut(|shown| {
        let left = shown.ending && !shown.preedit.is_empty();
        if left {
            shown.preedit.clear();
        }
        left
    });
    if left {
        show_page(ui, painter, 0, None);
    }
}

fn show_page(ui: &Pad, painter: Option<&text::Painter>, delta: i32, sent: Option<Instant>) {
    let rows = SHOWN.with_borrow(Shown::compose);
    show_rows(ui, &rows, delta);
    if let Some(painter) = painter {
        painter.submit(text::Job {
            rows: Some(rows),
            sent,
            ..text_job(ui)
        });
    }
}

fn display(ui: &Pad, req: &Request, frame: Frame) {
    ui.set_indexing(frame.indexing);
    ui.set_log(frame.log);
    ui.set_fraction(frame.fraction);
    ui.set_ready(frame.ready);
    ui.set_editable(frame.locked.is_none());
    ui.set_conflict(frame.conflict);
    let extent = frame.page.columns.saturating_sub(req.view.width);
    ui.set_horizontal(extent > 0);
    ui.set_across(frame.left as f32 / extent.max(1) as f32);
    let state = match frame.locked {
        Some(why) => format!("唯讀（{why}）"),
        None if frame.conflict => "可編輯（檔案已在外部變更）".into(),
        None => "可編輯".into(),
    };
    ui.set_status(
        format!(
            "{state}   ·   {}     {}     {}     {}",
            frame.mode, frame.size, frame.encoding, frame.eol
        )
        .into(),
    );
    ui.set_position(frame.position(req.view).into());
    ui.set_progress(frame.progress.into());
    ui.set_selection(frame.picked.unwrap_or_default().into());
    show_found(ui, frame.found);
    let top = match frame.spot {
        Spot::End(_) => None,
        spot => Some(spot.line(None, 0).unwrap_or(1)),
    };
    let caret = frame.looks.iter().zip(0..);
    if let Some((column, row)) = caret.filter_map(|(l, i)| Some((l.caret?, i))).next() {
        ui.set_caret_row(row);
        ui.set_caret_column(column as i32);
    }
    let rows = frame.page.rows.into_iter().zip(frame.looks).zip(0..);
    let rows = rows.map(|((text, look), i)| text::Row {
        number: top.map_or_else(String::new, |top| (top + i).to_string()),
        text,
        look,
    });
    SHOWN.with_borrow_mut(|shown| {
        shown.rows = rows.collect();
        shown.width = req.view.width;
        if shown.ending {
            shown.preedit.clear();
        }
    });
}

fn span((from, to): (usize, usize)) -> ui::Span {
    ui::Span {
        from: from as i32,
        to: to as i32,
    }
}

fn hit(line: &Line) -> ui::Hit {
    ui::Hit {
        kind: 0,
        line: line.number.to_string().into(),
        content: line.text.as_str().into(),
        spots: ModelRc::new(VecModel::from_iter(line.spots.iter().copied().map(span))),
    }
}

/// Show how the search goes on, and the part of the list on screen.
fn show_found(ui: &Pad, found: Found) {
    ui.set_find_note(found.note.into());
    ui.set_find_wrong(found.wrong);
    ui.set_find_busy(found.busy);
    let list = found.list.unwrap_or_default();
    ui.set_list_first(list.first as i32);
    ui.set_list_start(list.first as i32);
    ui.set_list_total(list.total as i32);
    let lines = viewer::grouped(list.total as u64);
    ui.set_list_lines(if list.cut {
        let kept = viewer::grouped(stratapad_search::KEPT as u64);
        format!("只列出與匯出前 {kept} 筆，{lines}").into()
    } else {
        lines.into()
    });
    ui.set_list_current(list.current.map_or(-1, |row| row as i32));
    let new = SHOWN.with_borrow_mut(|shown| {
        let new = shown.listed != list.lines;
        shown.listed = list.lines.clone();
        shown.version = list.version;
        new
    });
    if new {
        ui.set_hits(ModelRc::new(VecModel::from_iter(
            list.lines.iter().map(hit),
        )));
    }
}

/// The buttons follow the request even when a read fails.
fn show_mode(ui: &Pad, req: &Request) {
    ui.set_paused(req.paused && req.total.is_none() && !req.follow);
    ui.set_following(req.follow);
}

fn clear(ui: &Pad) {
    ui.set_conflict(false);
    ui.set_log(false);
    ui.set_fraction(0.);
    ui.set_horizontal(false);
    ui.set_status(SharedString::default());
    ui.set_position(SharedString::default());
    ui.set_selection(SharedString::default());
    show_found(ui, Found::default());
    SHOWN.with_borrow_mut(|shown| shown.rows.clear());
}

fn show_rows(ui: &Pad, rows: &[text::Row], delta: i32) {
    let mut first = ui.get_first() as usize;
    for (mut model, number) in [(ui.get_numbers(), true), (ui.get_lines(), false)] {
        let text = |r| {
            let text::Row {
                number: n, text, ..
            }: &text::Row = r;
            if number { n.as_str() } else { text.as_str() }
        };
        let rows: Vec<&str> = rows.iter().map(text).collect();
        let replace = model.row_count() != rows.len();
        let mut start = first;
        refresh(&mut model, &mut start, &rows, delta);
        if replace {
            if number {
                ui.set_numbers(model);
            } else {
                ui.set_lines(model);
            }
        }
        if !number {
            first = start;
        }
    }
    ui.set_first(first as i32);
    let mut decor = Vec::new();
    for (row, i) in rows.iter().zip(0..) {
        let look = &row.look;
        if *look != editor::Look::default() {
            let (select, line) = (look.select, look.underline);
            let found = look.found.iter().copied().map(span);
            decor.push(ui::Decor {
                row: i,
                changed: look.changed,
                marked: look.marked,
                select: span(select.unwrap_or_default()),
                found: ModelRc::new(VecModel::from_iter(found)),
                caret: look.caret.map_or(-1, |c| c as i32),
                line: span(line.unwrap_or_default()),
            });
        }
    }
    if !decor.is_empty() || ui.get_decor().row_count() > 0 {
        ui.set_decor(ModelRc::new(VecModel::from(decor)));
    }
    ui.window().with_winit_window(|win| win.request_redraw());
}

fn arm_exit_deadline(limit: std::time::Duration) {
    // A stalled device can outlive the event loop and block the worker join.
    // Unsaved changes were saved or given up before the event loop ended.
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        // Even stderr may be blocked. The exit code is the timeout signal.
        platform::exit_on_timeout();
    });
}

fn join_workers(
    threads: Vec<std::thread::JoinHandle<()>>,
    probe: bool,
    grace: std::time::Duration,
) -> Result<(), &'static str> {
    // The benchmark already has a deadline covering the whole process. Here it
    // also covers the text surface, which is released after this returns.
    if !probe {
        arm_exit_deadline(grace);
    }
    // Wait for every one before telling that one of them failed.
    let ended: Vec<_> = threads.into_iter().map(|thread| thread.join()).collect();
    let panicked = ended.iter().any(Result::is_err);
    if panicked {
        Err("file worker panicked")
    } else {
        Ok(())
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => report_failure(error.to_string()),
    }
}

fn report_failure(message: String) -> std::process::ExitCode {
    // Give startup errors a chance to reach the terminal, but never let a
    // stalled stderr consumer keep the process alive after the window closes.
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        // The final failure is part of the CLI result even when logging is off.
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "Stratapad: {message}");
        let _ = done.send(());
    });
    let _ = finished.recv_timeout(std::time::Duration::from_millis(100));
    std::process::ExitCode::FAILURE
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let mut ci = false;
    let mut probe = false;
    let mut typing = false;
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--ci" {
            ci = true;
        } else if arg == "--bench" {
            probe = true;
        } else if arg == "--bench-typing" {
            (probe, typing) = (true, true);
        } else if path.is_none() && !arg.to_string_lossy().starts_with("--") {
            path = Some(PathBuf::from(arg));
        } else {
            return Err("Usage: stratapad [file | --ci] [--bench | --bench-typing]".into());
        }
    }
    if path.is_none() && (ci || probe) {
        let dir = PathBuf::from(if ci { "testdata/ci" } else { "testdata/local" });
        path = Some(
            if dir.join("fixtures").is_dir() {
                dir.join("fixtures")
            } else {
                dir
            }
            .join("big.log"),
        );
    }
    if probe {
        arm_exit_deadline(std::time::Duration::from_secs(30));
    }
    // Loading the text surface takes longer than creating the window.
    let window = Arc::new(std::sync::OnceLock::<slint::Weak<Pad>>::new());
    let owner = window.clone();
    let report = measure::reporter(probe);
    let (notes, rebuilt) = (report.clone(), report.clone());
    let page = move |shown: Result<text::Shown, String>| {
        #[cfg(feature = "perf-trace")]
        perf::paint(start, shown.as_ref().ok());
        let shown = shown.map_err(|e| notes("error", e)).ok();
        if shown.is_none() {
            // Slint already holds the current rows, so it can take over.
            if let Some(ui) = owner.get() {
                let _ = ui.upgrade_in_event_loop(|ui| {
                    ui.set_painted(false);
                    measure::painted(None);
                });
            }
        } else if shown.is_some_and(|s| s.sent.is_some()) && (probe || !measure::opened()) {
            let _ = slint::invoke_from_event_loop(move || measure::painted(shown));
        }
    };
    let painter = text::Painter::start(page, move |e| rebuilt("error", e)).map(Arc::new);
    #[cfg(feature = "perf-trace")]
    if painter.is_none() {
        perf::paint(start, None);
    }
    measure::select_backend()?;
    let ui = Pad::new()?;
    let _ = window.set(ui.as_weak());
    ui.set_painted(painter.is_some());
    if let Some(painter) = painter.clone() {
        let handle = ui.as_weak();
        ui.on_restyle(move || {
            if let Some(ui) = handle.upgrade() {
                painter.submit(text_job(&ui));
            }
        });
    }
    ui.set_measuring(probe);
    ui.set_mac(platform::is_mac());
    ui.set_cjk(platform::cjk().into());
    ui.set_mono(platform::mono().into());
    ui.on_runs(runs);
    measure::attach(&ui, start, probe, typing, report.clone());
    // Measurements leave nothing behind and start from nothing.
    let shelf = if probe || ci {
        Shelf::default()
    } else {
        Shelf::missing()
    };
    let shell = Shell::new(&ui, painter.clone(), probe, start, shelf);
    connect(&ui, &shell, typing);
    if !probe && !ci {
        ui.set_starting(true);
    }
    ui.show()?;
    let (dropped, weak) = (shell.clone(), ui.as_weak());
    let dropped = move |path| {
        if !probe && weak.upgrade().is_some_and(|ui| !ui.get_covered()) {
            dropped.open(path);
        }
    };
    let (weak, compose, caret) = (ui.as_weak(), painter.clone(), shell.clone());
    platform::protect_ime_shortcuts(&ui, dropped, move |text, cursor| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_drafting(!text.is_empty());
        // The end of a composition counts even after the focus has moved on.
        if !text.is_empty() && !ui.get_writing() {
            return;
        }
        if show_preedit(&ui, compose.as_deref(), text, cursor) {
            caret.composing();
        }
        if text.is_empty() {
            let (weak, compose) = (weak.clone(), compose.clone());
            // The committed text needs a moment to arrive with a new page.
            slint::Timer::single_shot(std::time::Duration::from_millis(20), move || {
                if let Some(ui) = weak.upgrade() {
                    drop_preedit(&ui, compose.as_deref());
                }
            });
        }
    });
    let (weak, first) = (ui.as_weak(), Rc::downgrade(&shell));
    slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        // The event loop creates the window. Without it none of this has an effect.
        if let Err(error) = ui.window().winit_window().await {
            tracing::error!(%error, "cannot set up the window");
        }
        if probe {
            measure::select_monitor(&ui);
        }
        platform::fit_window(ui.window());
        let holds = first.clone();
        platform::hold_sign_out(ui.window(), move || {
            holds.upgrade().is_some_and(|shell| shell.holds())
        });
        // A window that starts minimized is not drawn for now.
        slint::Timer::single_shot(std::time::Duration::from_millis(200), measure::started);
        measure::first_drawing().await;
        let Some(shell) = first.upgrade() else { return };
        if let Some(path) = path {
            shell.open(path);
        }
        if !probe && !ci {
            // Opening a file clears the messages, and this can have some to tell.
            let last = shell::load(ui.as_weak());
            ui.on_loaded(move || shell.loaded(last.lock().expect("session slot").take()));
        }
    })?;
    let result = slint::run_event_loop();
    // Also handle an event loop error or benchmark-initiated exit.
    let threads = shell.threads();
    let hidden = ui.hide();
    drop(ui);
    // Out of sight, a slow disk may take longer than the reader wants to wait.
    if !shell.written(std::time::Duration::from_secs(10)) {
        tracing::warn!("the settings or the open files could not be written in time");
    }
    let joined = join_workers(threads, probe, std::time::Duration::from_secs(2));
    drop(shell);
    if let Some(painter) = painter {
        painter.close();
    }
    joined?;
    #[cfg(feature = "perf-trace")]
    perf::flush(start)?;
    hidden?;
    result?;
    if probe {
        measure::result()?;
    }
    Ok(())
}

/// The parts of a text that are drawn on their own.
fn runs(text: slint::SharedString) -> ModelRc<ui::Run> {
    let runs = stratapad_core::display_runs(&text).into_iter();
    ModelRc::new(VecModel::from_iter(runs.map(|(column, kind, content)| {
        ui::Run {
            column: column as i32,
            wide: kind == RunKind::Wide,
            control: kind == RunKind::Control,
            content: content.into(),
        }
    })))
}

/// Lead everything the reader does in the window to the open documents.
fn connect(ui: &Pad, shell: &Rc<Shell>, typing: bool) {
    let probe = shell.probe;
    /// Set a callback that runs a part of the shell, unless something is
    /// being measured.
    macro_rules! on {
        ($set:ident, |$shell:ident $(, $arg:ident)*| $run:expr) => {
            let $shell = shell.clone();
            ui.$set(move |$($arg),*| {
                if !probe {
                    $run;
                }
            });
        };
    }
    let quit = shell.clone();
    ui.on_close_window(move || {
        quit.quit();
    });
    let quit = shell.clone();
    ui.window().on_close_requested(move || {
        if quit.quit() {
            slint::CloseRequestResponse::HideWindow
        } else {
            slint::CloseRequestResponse::KeepWindowShown
        }
    });
    on!(on_answer, |s, choice| s
        .answer(usize::try_from(choice).unwrap_or(usize::MAX)));
    let saved = shell.clone();
    ui.on_save_done(move |id, code, why, dirty| saved.saved(id, code, &why, dirty));
    on!(on_save, |s| s.save());
    on!(on_save_as, |s| s.save_as());
    on!(on_new_file, |s| s.new_file());
    on!(on_tabs_changed, |s| s.refresh());
    on!(on_select_tab, |s, id| s.select(id));
    on!(on_next_tab, |s, forward| s.next_tab(forward));
    on!(on_reopen_tab, |s| s.reopen_tab());
    on!(on_open_recent, |s, at| s.open_recent(at.max(0) as usize));
    on!(on_move_tab, |s, from, to| s
        .move_tab(from.max(0) as usize, to.max(0) as usize));
    on!(on_close_tab, |s, id| s.close(vec![id], false));
    on!(on_close_tabs, |s, all| s.close_others(all));
    on!(on_trouble, |s, why| s.tell(&why));
    on!(on_panel_changed, |s| s.panel_changed());
    on!(on_mark, |s, row| s
        .submit(Action::Mark((row >= 0).then_some(row))));
    on!(on_next_mark, |s, forward| s
        .submit(Action::NextMark(forward)));
    on!(on_find_changed, |s| s.submit(Action::Find));
    on!(on_find_next, |s, forward| s
        .submit(Action::FindNext(forward)));
    on!(on_replace, |s, text| s
        .submit(Action::Replace(text.into(), false)));
    on!(on_replace_all, |s, text| s
        .submit(Action::Replace(text.into(), true)));
    on!(on_stop_search, |s| s
        .submit(Action::Do(Command::StopSearch)));
    on!(on_list_to, |s, row| s
        .submit(Action::List(row.max(0) as usize)));
    on!(on_go_match, |s, row| {
        let list = SHOWN.with_borrow(|shown| shown.version);
        s.submit(Action::Do(Command::GoMatch(row.max(0) as usize, list)))
    });
    on!(on_export, |s| s.export());
    on!(on_open_far, |s| s.open_far());
    on!(on_pick_far, |s| s.pick_far());
    on!(on_hunt, |s| s.hunt());
    on!(on_stop_hunt, |s| s.stop_hunt());
    on!(on_far_moved, |s| s.far_moved());
    on!(on_far_ready, |s| s.far_ready());
    on!(on_use_far, |s, row| s.use_far(row));
    on!(on_take_far, |s| s.take_far());
    on!(on_export_far, |s| s.export_far());
    ui.on_escape(|text| viewer::escape(&text).into());
    on!(on_clear_marks, |s| s
        .submit(Action::Do(Command::ClearMarks)));
    on!(on_view_version, |s, row| s.view_version(row));
    on!(on_restore_version, |s, row| s.restore_version(row));
    on!(on_set_restore, |s, to| s
        .change(move |now| now.restore = to));
    on!(on_set_history, |s, to| s
        .change(move |now| now.history = to));
    on!(on_exclude_current, |s, folder| s.exclude_current(folder));
    on!(on_remove_exclude, |s, at| s.include(at.max(0) as usize));
    on!(on_original_found, |s| s.original_found());
    on!(on_read_settings, |s| s.read_settings());
    on!(on_settings_read, |s,
                           look,
                           saved,
                           restore,
                           history,
                           exclude| s
        .settings_read(
            look,
            saved,
            Settings {
                restore,
                history,
                exclude: exclude.iter().map(Into::into).collect(),
            }
        ));
    on!(on_clear_recent, |s| s.clear_recent());
    on!(on_show_folder, |s, data| s.show_folder(data));
    let rules = shell.clone();
    ui.on_add_exclude(move |rule| rules.exclude(&rule).into());
    let (weak, open) = (ui.as_weak(), shell.clone());
    ui.on_open_file(move || {
        let Some(ui) = weak.upgrade() else { return };
        if probe || ui.get_composing() {
            return;
        }
        match platform::pick(ui.window(), None) {
            Ok(Some(path)) => open.open(path),
            Ok(None) => {}
            Err(()) => open.tell("無法開啟選檔視窗，請將檔案拖到閱讀區。"),
        }
    });
    on!(on_reload, |s, label| s.reload(label.into()));
    on!(on_stop_saving, |s| s
        .submit(Action::Do(Command::StopSaving)));
    on!(on_allow, |s, on| s.submit(Action::Do(Command::Allow(on))));
    let (edit, weak) = (shell.clone(), ui.as_weak());
    ui.on_run(move |name| {
        let Some(ui) = weak.upgrade() else { return };
        let owner = platform::window_id(ui.window());
        edit.submit(Action::Do(match name.as_str() {
            "undo" => Command::Undo,
            "redo" => Command::Redo,
            "cut" => Command::Cut(owner),
            "copy" => Command::Copy(owner),
            "paste" => Command::Paste(owner),
            _ => Command::SelectAll,
        }));
    });
    let weak = ui.as_weak();
    on!(on_edge, |s, end| s.submit(
        if weak.upgrade().is_some_and(|ui| ui.get_editable()) {
            let to = if end { Go::Bottom } else { Go::Top };
            Action::Do(Command::Go { to, select: false })
        } else {
            Action::Seek(if end { 1. } else { 0. })
        }
    ));
    let edit = shell.clone();
    ui.on_typed(move |text| {
        if !probe && !text.is_empty() {
            edit.submit(Action::Do(Command::Insert(text.into())));
        }
    });
    on!(on_point, |s, row, column, select| s.submit(Action::Point {
        row,
        column,
        select,
        word: false,
    }));
    on!(on_word, |s, row, column| s.submit(Action::Point {
        row,
        column,
        select: false,
        word: true,
    }));
    let (edit, weak) = (shell.clone(), ui.as_weak());
    ui.on_key(move |text, held| {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        if probe || ui.get_label().is_empty() || ui.get_composing() {
            return false;
        }
        let held = Held {
            control: held.control,
            shift: held.shift,
            alt: held.alt,
        };
        let owner = platform::window_id(ui.window());
        let (editable, rows) = (ui.get_editable(), ui.get_rows());
        edit.submit(
            match keys::press(&text, held, ui.get_mac(), editable, rows) {
                Press::Pass => return false,
                Press::Swallow => return true,
                Press::Run(command) => Action::Do(command),
                Press::Page(rows, select) => Action::Page(rows, select),
                Press::Scroll(rows) => Action::Move(rows),
                Press::Pan(columns) => Action::Pan(columns),
                Press::Seek(to) => Action::Seek(to),
                Press::Across(to) => Action::Across(to),
                Press::Copy => Action::Do(Command::Copy(owner)),
                Press::Cut => Action::Do(Command::Cut(owner)),
                Press::Paste => Action::Do(Command::Paste(owner)),
            },
        );
        true
    });
    let jump = shell.clone();
    ui.on_jump(move |s| !probe && jump.submit(Action::Jump(s.trim().parse().unwrap_or(0))));
    on!(on_scroll, |s, d| s.submit(Action::Move(d)));
    let step = shell.clone();
    ui.on_benchmark_step(move |d| {
        step.submit(if typing {
            Action::Do(measure::keystroke(d))
        } else {
            Action::Move(d)
        });
    });
    on!(on_pan, |s, d| s.submit(Action::Pan(d)));
    on!(on_seek, |s, p| s.submit(Action::Seek(p)));
    on!(on_seek_across, |s, p| s.submit(Action::Across(p)));
    on!(on_follow, |s| s.submit(Action::Follow));
    on!(on_pause, |s| s.submit(Action::Pause));
}

// Keep the existing Text items for overlapping rows. Delta is only a hint:
// seeks, EOF clamping and coalesced requests may change the actual shift.
fn refresh(
    model: &mut ModelRc<SharedString>,
    first: &mut usize,
    lines: &[impl AsRef<str>],
    delta: i32,
) -> usize {
    let n = lines.len();
    if n == 0 || model.row_count() != n {
        *first = 0;
        *model = ModelRc::new(VecModel::from(
            lines
                .iter()
                .map(|s| SharedString::from(s.as_ref()))
                .collect::<Vec<_>>(),
        ));
        return n;
    }
    *first = (*first + delta.rem_euclid(n as i32) as usize) % n;
    let mut writes = 0;
    for (i, line) in lines.iter().enumerate() {
        let slot = (*first + i) % n;
        if model.row_data(slot).as_deref() != Some(line.as_ref()) {
            model.set_row_data(slot, line.as_ref().into());
            writes += 1;
        }
    }
    writes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fatal_message_survives_disabled_diagnostics() {
        const CHILD: &str = "STRATAPAD_FATAL_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(
                report_failure("incomplete scroll run".into()),
                std::process::ExitCode::FAILURE
            );
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::fatal_message_survives_disabled_diagnostics",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("STRATAPAD_LOG", "off")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).trim(),
            "Stratapad: incomplete scroll run"
        );
    }

    #[test]
    fn ordinary_error_exit_does_not_wait_for_stderr() {
        let lock = std::io::stderr().lock();
        let (tx, rx) = mpsc::channel();
        let task = std::thread::spawn(move || {
            let _ = tx.send(report_failure("simulated failure".into()));
        });
        let exit = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(lock);
        task.join().unwrap();
        assert_eq!(exit.unwrap(), std::process::ExitCode::FAILURE);
    }

    #[test]
    fn closed_benchmark_pipe_reports_failure_without_panic() {
        use std::{io, process::Command};
        const CHILD: &str = "STRATAPAD_PIPE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            measure::reporter(true)("open", "sample".into());
            assert!(measure::result().unwrap_err().contains("output"));
            return;
        }
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::closed_benchmark_pipe_reports_failure_without_panic",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stderr(writer)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.status);
    }

    #[test]
    fn exit_deadline_covers_worker_join() {
        use std::{process::Command, thread, time::Duration};
        const CHILD: &str = "STRATAPAD_TIMEOUT_TEST_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            // A blocked reporter may hold stderr for the entire shutdown.
            let _blocked = std::io::stderr().lock();
            let probe = mode == "bench";
            let limit = Duration::from_millis(100);
            if probe {
                arm_exit_deadline(limit);
            }
            // Model blocking I/O after the event loop has stopped.
            let worker = thread::spawn(|| thread::sleep(Duration::from_secs(2)));
            if mode == "surface" {
                // The file worker is done, but the text surface is stuck.
                let done = thread::spawn(|| ());
                while !done.is_finished() {
                    thread::yield_now();
                }
                join_workers(vec![done], probe, limit).unwrap();
                thread::sleep(Duration::from_secs(2));
            }
            join_workers(vec![worker], probe, limit).unwrap();
            std::process::exit(99);
        }
        for mode in ["ordinary", "bench", "surface"] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::exit_deadline_covers_worker_join",
                    "--nocapture",
                ])
                .env(CHILD, mode)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(124), "{mode}");
            assert!(output.stderr.is_empty());
        }
    }

    fn rows(start: usize, len: usize) -> Vec<String> {
        (start..start + len).map(|i| format!("第{i}行")).collect()
    }

    #[test]
    fn scrolling_keeps_visible_rows_and_corrects_stale_deltas() {
        let mut model = ModelRc::new(VecModel::from(
            rows(0, 25)
                .into_iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        ));
        let mut first = 0;
        for (start, len, delta, expected) in [
            (3, 25, 3, 3),
            (2, 25, -1, 1),
            (999, 25, 0, 25),
            (1005, 25, 3, 25),
            (1005, 25, 0, 0),
            (1005, 12, 0, 12),
            (0, 0, 0, 0),
        ] {
            let incoming = rows(start, len);
            let writes = refresh(&mut model, &mut first, &incoming, delta);
            assert_eq!(model.row_count(), len);
            for (i, s) in incoming.iter().enumerate() {
                assert_eq!(model.row_data((first + i) % len).unwrap().as_str(), s);
            }
            assert_eq!(writes, expected);
        }
    }
}
