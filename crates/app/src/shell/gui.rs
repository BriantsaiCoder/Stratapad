//! The whole window with real documents, but without a screen.
use super::*;
use slint::{
    EventLoopError, PhysicalSize, PlatformError,
    platform::{
        EventLoopProxy, Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    },
};

type Scene = fn(&Desk);
type Event = Box<dyn FnOnce() + Send>;

struct Screen(mpsc::Sender<Event>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(PhysicalSize::new(1280, 800));
        Ok(window)
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.0.clone())))
    }
}

struct Proxy(mpsc::Sender<Event>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(&self, event: Event) -> Result<(), EventLoopError> {
        let gone = |_| EventLoopError::EventLoopTerminated;
        self.0.send(event).map_err(gone)
    }
}

/// One window of the program and the folder that it works in.
struct Desk<'a> {
    ui: Pad,
    shell: Rc<Shell>,
    events: &'a mpsc::Receiver<Event>,
    dir: PathBuf,
}

impl Drop for Desk<'_> {
    fn drop(&mut self) {
        let _ = self.ui.hide();
        for thread in self.shell.threads() {
            let _ = thread.join();
        }
    }
}

impl<'a> Desk<'a> {
    fn new(events: &'a mpsc::Receiver<Event>, dir: &Path, data: &str) -> Self {
        Self::start(events, dir, data, None)
    }

    /// The file from the command line opens before the last session is read.
    fn start(
        events: &'a mpsc::Receiver<Event>,
        dir: &Path,
        data: &str,
        file: Option<&Path>,
    ) -> Self {
        let ui = Pad::new().unwrap();
        let shell = Shell::new(&ui, None, false, Instant::now(), Shelf::missing());
        crate::connect(&ui, &shell, false);
        ui.show().unwrap();
        if let Some(file) = file {
            shell.open(file.into());
        }
        let store = Store {
            config: dir.join("config"),
            data: dir.join(data),
        };
        shell.loaded(Some(read(store)));
        let dir = dir.into();
        let desk = Self {
            ui,
            shell,
            events,
            dir,
        };
        desk.pump();
        desk
    }

    fn pump(&self) {
        while let Ok(event) = self.events.recv_timeout(Duration::from_millis(1)) {
            event();
        }
        slint::platform::update_timers_and_animations();
    }

    #[track_caller]
    fn until(&self, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            let (told, asked) = (self.ui.get_read_error(), self.ui.get_question());
            assert!(start.elapsed().as_secs() < 10, "{told:?} {asked:?}");
            self.pump();
        }
    }

    /// Long enough for whatever a page or a new layout sets off.
    fn rest(&self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(300) {
            self.pump();
            // Only drawing adds the parts that a condition shows.
            self.ui.window().take_snapshot().unwrap();
        }
    }

    /// Open a new file and wait for its text.
    fn open(&self, name: &str) -> i32 {
        let path = self.dir.join(name);
        fs::write(&path, format!("{name}\n").repeat(200)).unwrap();
        self.shell.open(path);
        self.until(|desk| desk.ui.get_ready() && desk.ui.get_label() == name);
        self.shell.active()
    }

    fn edit(&self, id: i32) {
        let insert = Action::Do(Command::Insert("x".into()));
        assert!(self.shell.submit_to(id, insert));
    }

    fn dirty(&self, id: i32) -> bool {
        let tabs = self.ui.get_tabs();
        tabs.iter().any(|tab| tab.id == id && tab.dirty)
    }

    fn asks(&self, about: &str) -> bool {
        let question = self.ui.get_question();
        self.ui.get_choices().row_count() > 0 && question.contains(about)
    }

    fn told(&self) -> String {
        self.ui.get_read_error().into()
    }
}

fn what_goes_wrong_in_the_settings_is_told_there(desk: &Desk) {
    let window = desk.ui.window();
    desk.ui.set_privacy(true);
    desk.rest();
    let before = window.take_snapshot().unwrap();
    desk.shell.tell("無法開啟資料夾。");
    desk.rest();
    let after = window.take_snapshot().unwrap();
    assert!(before.as_bytes() != after.as_bytes());
    // Damaged settings that cannot be set aside are not replaced, and it is not
    // the folder that is to blame.
    let config = desk.dir.join("config");
    fs::create_dir_all(config.join("settings.bad/in the way")).unwrap();
    fs::write(config.join("settings.json"), "{\"excl").unwrap();
    desk.shell.change(|now| now.restore = false);
    desk.until(|desk| desk.told().contains("沒有儲存"));
    assert!(desk.told().contains("settings.json"), "{}", desk.told());
}

fn a_blocked_folder_is_blamed_only_for_what_it_holds(desk: &Desk) {
    // The settings are fine, but nothing else can be kept.
    fs::write(desk.dir.join("blocked"), "in the way").unwrap();
    let other = Desk::new(desk.events, &desk.dir, "blocked");
    let told = other.told();
    for part in ["開啟的檔案", "書籤", "最近開啟", "舊版"] {
        assert!(told.contains(part), "{told}");
    }
    assert!(!told.contains("設定"), "{told}");
    assert_eq!(other.shell.exclude("*.sql"), "");
    other.shell.flush();
    let store = other.shell.state.borrow().store.clone().unwrap();
    assert_eq!(store.settings().0.exclude, ["*.sql"]);
    // The other way round only the settings are lost, every time.
    fs::remove_dir_all(&store.config).unwrap();
    fs::write(&store.config, "in the way").unwrap();
    for rule in ["*.one", "*.two"] {
        desk.ui.set_read_error(SharedString::default());
        assert_eq!(desk.shell.exclude(rule), "");
        desk.until(|desk| desk.told().contains("設定"));
        let told = desk.told();
        assert!(!told.contains("書籤") && !told.contains("舊版"), "{told}");
    }
}

fn settings_wait_until_the_saved_ones_are_there(desk: &Desk) {
    desk.ui.set_starting(true);
    assert!(!desk.ui.get_adjustable());
    desk.ui.set_starting(false);
    assert!(desk.ui.get_adjustable());
}

fn versions_of_another_file_are_out_of_reach(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.edit(id);
    desk.shell.save();
    desk.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
    let other = desk.open("b.txt");
    desk.shell.select(id);
    desk.ui.set_panel(HISTORY);
    desk.shell.panel_changed();
    desk.until(|desk| desk.ui.get_versions().row_count() == 1);
    // The next list may take long, and until then there is nothing to restore.
    desk.shell.select(other);
    assert_eq!(desk.ui.get_versions().row_count(), 0);
    assert!(desk.shell.version(0).is_none());
    desk.until(|desk| desk.ui.get_versions_note().contains("還沒有舊版"));
}

fn settings_show_what_the_other_window_changed(desk: &Desk) {
    let second = Desk::new(desk.events, &desk.dir, "data");
    desk.shell.change(|now| now.history = false);
    assert_eq!(desk.shell.exclude("*.one"), "");
    desk.shell.flush();
    assert!(second.ui.get_history());
    second.ui.set_privacy(true);
    second.until(|desk| !desk.ui.get_history());
    assert_eq!(second.ui.get_exclude().row_count(), 1);
    // The rows on the page are the ones that a button takes away.
    second.shell.include(0);
    second.shell.flush();
    let store = desk.shell.state.borrow().store.clone().unwrap();
    assert!(store.settings().0.exclude.is_empty());
    // What was changed meanwhile is not taken back by an earlier look.
    second.shell.read_settings();
    second.shell.change(|now| now.history = true);
    second.shell.flush();
    second.rest();
    assert!(second.ui.get_history() && store.settings().0.history);
    // A look that a change came before is made up for.
    assert_eq!(desk.shell.exclude("*.two"), "");
    desk.shell.flush();
    second.shell.read_settings();
    second.shell.change(|now| now.restore = false);
    second.until(|desk| desk.ui.get_exclude().row_count() == 1);
    second.shell.include(0);
    second.shell.flush();
    // Nor by an answer that comes after the next look has begun.
    second.shell.read_settings();
    second.shell.change(|now| now.history = false);
    second.shell.read_settings();
    second.shell.settings_read(1, true, Settings::default());
    assert!(!second.ui.get_history());
    second.shell.flush();
    second.rest();
    assert!(!second.ui.get_history());
    // The side bar goes along with what is shown.
    second.open("a.txt");
    second.ui.set_panel(HISTORY);
    second.shell.panel_changed();
    let keeps = |desk: &Desk| desk.ui.get_versions_note().contains("還沒有舊版");
    second.until(|desk| !desk.ui.get_versions_note().is_empty());
    assert!(!keeps(&second));
    desk.shell.change(|now| now.history = true);
    desk.shell.flush();
    second.shell.read_settings();
    second.until(keeps);
    // Without a file there is nothing to go by, so the rules stay.
    assert_eq!(second.shell.exclude("*.sql"), "");
    second.shell.flush();
    fs::remove_file(store.config.join("settings.json")).unwrap();
    second.shell.read_settings();
    second.shell.flush();
    second.rest();
    assert_eq!(second.ui.get_exclude().row_count(), 1);
}

fn bookmarks_of_a_file_that_cannot_be_read_are_listed(desk: &Desk) {
    let store = Store {
        config: desk.dir.join("config"),
        data: desk.dir.join("other"),
    };
    let session = Session {
        tabs: vec![Entry {
            path: desk.dir.join("missing.txt"),
            marks: vec![3, 7],
            ..Entry::default()
        }],
        ..Session::default()
    };
    store.save_session(&session).unwrap();
    let again = Desk::new(desk.events, &desk.dir, "other");
    again.until(|desk| !desk.told().is_empty());
    again.ui.set_panel(MARKS);
    again.shell.panel_changed();
    // Until they are there, nobody may say that there are none.
    assert!(!again.ui.get_marks_note().is_empty());
    again.until(|desk| desk.ui.get_mark_rows().row_count() == 2);
    let rows = again.ui.get_mark_rows();
    assert_eq!(
        rows.iter().map(|row| row.line).collect::<Vec<_>>(),
        ["3", "7"]
    );
    assert!(again.ui.get_marks_note().contains("讀取後"));
    // They cannot go away without a word either.
    again.shell.submit(Action::Do(Command::ClearMarks));
    again.until(|desk| desk.told().contains("沒有清除書籤"));
    assert_eq!(again.ui.get_mark_rows().row_count(), 2);
    // Once there is a file, its text is there as well.
    fs::write(desk.dir.join("missing.txt"), "text\n".repeat(9)).unwrap();
    again.shell.reload(String::new());
    again.until(|desk| {
        let rows = desk.ui.get_mark_rows();
        rows.row_data(0).is_some_and(|row| row.text == "text")
    });
    assert_eq!(again.ui.get_marks_note(), "");
}

fn the_side_bar_tells_why_there_are_no_versions(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.ui.set_panel(HISTORY);
    desk.shell.panel_changed();
    let none = "還沒有舊版";
    desk.until(|desk| desk.ui.get_versions_note().contains(none));
    desk.shell.new_file();
    let blank = "儲存成檔案後";
    assert!(desk.ui.get_versions_note().contains(blank));
    assert!(!desk.ui.get_placed());
    // This one has been a file all along.
    desk.shell.select(id);
    assert!(!desk.ui.get_versions_note().contains(blank));
    assert!(desk.ui.get_placed());
    desk.until(|desk| desk.ui.get_versions_note().contains(none));
    let store = desk.shell.state.borrow_mut().store.take();
    desk.ui.set_starting(true);
    desk.shell.panel_changed();
    let note = desk.ui.get_versions_note();
    assert!(note.contains("正在讀取"), "{note}");
    desk.shell.loaded(None);
    let note = desk.ui.get_versions_note();
    assert!(note.contains("找不到帳戶的資料位置"), "{note}");
    desk.shell.state.borrow_mut().store = store;
}

fn damaged_settings_are_told_wherever_they_matter(desk: &Desk) {
    let config = desk.dir.join("config");
    assert_eq!(desk.shell.exclude("*.sql"), "");
    desk.shell.flush();
    fs::write(config.join("settings.json"), "{\"excl").unwrap();
    desk.open("a.txt");
    desk.ui.set_panel(HISTORY);
    desk.shell.panel_changed();
    let unread = |note: SharedString| note.contains("設定檔無法讀取");
    desk.until(|desk| unread(desk.ui.get_versions_note()));
    desk.ui.set_privacy(true);
    desk.until(|desk| unread(desk.ui.get_read_error()));
    // The next change writes what this window knows, and keeps what was there.
    desk.shell.change(|now| now.restore = false);
    desk.until(|desk| desk.ui.get_versions_note().contains("還沒有舊版"));
    // It worked, so the page may not say anything else.
    assert_eq!(desk.told(), "");
    let store = desk.shell.state.borrow().store.clone().unwrap();
    let (now, bad) = store.settings();
    assert!(bad.is_none() && now.history && !now.restore);
    assert_eq!(now.exclude, ["*.sql"]);
    let kept = fs::read_to_string(config.join("settings.bad")).unwrap();
    assert_eq!(kept, "{\"excl");
}

fn bookmarks_that_come_late_find_their_lines(desk: &Desk) {
    let kept = |desk: &Desk| desk.shell.state.borrow().session().tabs[0].clone();
    for save in [false, true] {
        let name = if save { "b.txt" } else { "a.txt" };
        let id = desk.open(name);
        let lines = Command::Insert("\n".repeat(5));
        desk.shell.submit(Action::Do(lines));
        desk.until(|desk| desk.dirty(id));
        if save {
            desk.shell.save();
            desk.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
        }
        let entry = Entry {
            path: desk.dir.join(name),
            marks: vec![100],
            ..Entry::default()
        };
        desk.shell.go_back(id, entry);
        if !save {
            // This is where it is in the file, should the edit be given up.
            desk.until(|desk| kept(desk).marks == [100]);
            desk.shell.save();
        }
        desk.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
        desk.until(|desk| kept(desk).marks == [105]);
        desk.shell.close(vec![id], false);
    }
}

fn settings_that_take_long_are_still_written(desk: &Desk) {
    desk.shell.change(|now| now.restore = true);
    desk.shell.flush();
    let store = desk.shell.state.borrow().store.clone().unwrap();
    // Another window is slow with its own change.
    let busy = fs::File::open(store.config.join("settings.lock")).unwrap();
    busy.lock().unwrap();
    desk.shell.change(|now| now.restore = false);
    assert!(desk.shell.quit());
    assert!(store.settings().0.restore);
    let free = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(busy);
    });
    assert!(desk.shell.written(Duration::from_secs(10)));
    assert!(!store.settings().0.restore);
    free.join().unwrap();
}

fn a_late_restore_does_not_replace_a_question(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.edit(id);
    desk.shell.close(vec![id], false);
    assert!(desk.asks("a.txt"));
    let question = desk.ui.get_question();
    for gone in [false, true] {
        let origin = Origin {
            path: desk.dir.join("a.txt"),
            version: desk.dir.join("a.txt"),
            when: "2026-01-01 00:00:00".into(),
            encoding: None,
        };
        *desk.shell.found.lock().unwrap() = Some((origin, gone));
        desk.shell.original_found();
        assert_eq!(desk.ui.get_question(), question);
        assert_eq!(desk.shell.active(), id);
        assert!(desk.told().contains("沒有還原"), "{}", desk.told());
    }
    desk.shell.answer(DISCARD);
    assert!(desk.shell.find(&desk.dir.join("a.txt")).is_none());
}

fn settings_damaged_from_the_start_are_told_with_every_save(desk: &Desk) {
    let config = desk.dir.join("config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("settings.json"), "{\"excl").unwrap();
    let again = Desk::new(desk.events, &desk.dir, "other");
    assert!(again.told().contains("是否保留舊版"), "{}", again.told());
    let id = again.open("a.txt");
    for _ in 0..2 {
        // A page on its way brings its message once more.
        let shown = |desk: &Desk| desk.shell.with(id, |tab| tab.request().notice.is_none());
        again.until(|desk| shown(desk) == Some(true));
        again.edit(id);
        again.until(|desk| desk.dirty(id) && !desk.told().contains("舊版"));
        again.shell.save();
        again.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
        again.until(|desk| desk.told().contains("舊版無法保留"));
    }
}

fn a_former_version_opens_in_the_encoding_that_was_chosen(desk: &Desk) {
    let path = desk.dir.join("a.txt");
    fs::write(&path, b"\xa4\xa4\xa4\xe5\r\n".repeat(50)).unwrap();
    desk.shell.open(path);
    desk.until(|desk| desk.ui.get_ready() && desk.ui.get_status().contains("Big5"));
    let id = desk.shell.active();
    desk.shell.reload("windows-1252".into());
    desk.until(|desk| desk.ui.get_status().contains("windows-1252"));
    desk.edit(id);
    desk.shell.save();
    desk.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
    desk.ui.set_panel(HISTORY);
    desk.shell.panel_changed();
    desk.until(|desk| desk.ui.get_versions().row_count() == 1);
    desk.ui.set_status(SharedString::default());
    desk.shell.view_version(0);
    desk.until(|desk| desk.ui.get_old() && !desk.ui.get_status().is_empty());
    let status = desk.ui.get_status();
    assert!(status.contains("windows-1252"), "{status}");
    // Another choice counts from here on, also none at all.
    desk.shell.reload("auto".into());
    desk.until(|desk| desk.ui.get_status().contains("Big5"));
}

fn the_tab_in_front_comes_back_even_twice(desk: &Desk) {
    let tabs = ["a.txt", "b&c.txt", "b&c.txt"].map(|name| {
        fs::write(desk.dir.join(name), "text\n").unwrap();
        Entry {
            path: desk.dir.join(name),
            ..Entry::default()
        }
    });
    let store = Store {
        config: desk.dir.join("config"),
        data: desk.dir.join("other"),
    };
    let session = Session {
        recent: tabs.iter().map(|tab| tab.path.clone()).collect(),
        tabs: tabs.into(),
        active: 2,
    };
    store.save_session(&session).unwrap();
    let again = Desk::new(desk.events, &desk.dir, "other");
    assert_eq!(again.ui.get_label(), "b&c.txt");
    // A menu takes one of these for the mark of a shortcut.
    let (list, menu) = (again.ui.get_recent(), again.ui.get_recent_titles());
    assert!(list.row_data(1).unwrap().ends_with("b&c.txt"));
    assert!(menu.row_data(1).unwrap().ends_with("b&&c.txt"));
}

const SAVE: usize = 0;
const DISCARD: usize = 1;

// Slint allows one thread with windows for the whole program.
#[test]
fn windows() {
    let (tx, events) = mpsc::channel();
    slint::platform::set_platform(Box::new(Screen(tx))).unwrap();
    let scenes: [(&str, Scene); 51] = [
        ("messages stay", messages_stay_until_the_reader_goes_on),
        ("undo", undoing_everything_is_no_unsaved_change),
        ("quit", quitting_asks_about_what_was_typed_meanwhile),
        ("blocked: close", a_closed_tab_can_still_say_what_went_wrong),
        ("two ways", closing_a_second_tab_does_not_forget_the_first),
        ("two windows", two_windows_do_not_undo_each_others_settings),
        ("gone", a_version_of_a_missing_file_opens_instead),
        ("undo and leave", an_undone_edit_leaves_no_trace_behind),
        ("bookmarks", giving_up_edits_puts_the_bookmarks_back),
        (
            "deleted",
            quitting_asks_about_a_file_that_is_deleted_meanwhile,
        ),
        ("blocked: away", a_save_says_what_went_wrong_from_behind),
        ("blocked: quit", quitting_waits_until_a_message_was_seen),
        (
            "blocked: earlier",
            a_message_from_behind_is_told_before_its_tab_goes,
        ),
        (
            "blocked: twice",
            closing_the_window_twice_forgets_no_message,
        ),
        ("blocked: reload", a_message_survives_reading_the_file_again),
        (
            "command line",
            a_file_from_the_command_line_opens_where_it_was,
        ),
        ("behind", a_change_behind_the_reader_is_not_written_over),
        ("lost", input_that_was_not_taken_is_never_lost_silently),
        ("refused", a_refusal_from_behind_is_told_before_its_tab_goes),
        ("too early", input_before_the_page_is_there_is_not_forgotten),
        ("list", the_list_of_bookmarks_comes_back_with_its_tab),
        ("below", a_press_below_the_last_line_sets_no_bookmark),
        ("composing", a_question_waits_while_text_is_composed),
        ("search", text_is_found_and_replaced_from_the_keyboard),
        ("stop-replace", a_replacement_stops_with_the_bar),
        ("results", the_list_of_matches_leads_to_their_lines),
        ("folder", matches_in_a_folder_open_their_files),
        ("right", a_match_far_to_the_right_of_a_large_file_is_shown),
        (
            "folder: keys",
            the_list_of_a_folder_opens_files_only_on_demand,
        ),
        ("folder: panel", the_search_in_a_folder_needs_no_document),
        ("folder: long", a_path_that_does_not_fit_is_shown_as_a_whole),
        ("stay", staying_leaves_no_question_behind),
        ("blocked: stay", staying_does_not_hold_back_a_message),
        ("long", a_long_question_leaves_its_buttons_in_reach),
        ("many", many_messages_make_room_and_scroll),
        ("again", opening_a_file_again_reads_it_again),
        ("written over", restoring_keeps_a_text_that_was_written_over),
        ("settings", what_goes_wrong_in_the_settings_is_told_there),
        ("no data", a_blocked_folder_is_blamed_only_for_what_it_holds),
        ("early", settings_wait_until_the_saved_ones_are_there),
        ("other file", versions_of_another_file_are_out_of_reach),
        ("other window", settings_show_what_the_other_window_changed),
        ("unread", bookmarks_of_a_file_that_cannot_be_read_are_listed),
        ("no versions", the_side_bar_tells_why_there_are_no_versions),
        ("damaged", damaged_settings_are_told_wherever_they_matter),
        ("late", bookmarks_that_come_late_find_their_lines),
        ("slow", settings_that_take_long_are_still_written),
        ("one question", a_late_restore_does_not_replace_a_question),
        (
            "damaged before",
            settings_damaged_from_the_start_are_told_with_every_save,
        ),
        (
            "encoding",
            a_former_version_opens_in_the_encoding_that_was_chosen,
        ),
        ("twice", the_tab_in_front_comes_back_even_twice),
    ];
    let mut failed = Vec::new();
    for (name, scene) in scenes {
        let dir = tempfile::tempdir().unwrap();
        // Some of them cannot keep former versions.
        let blocked = name.starts_with("blocked");
        if blocked {
            fs::create_dir_all(dir.path().join("data")).unwrap();
            fs::write(dir.path().join("data/history"), "in the way").unwrap();
        }
        let run = || scene(&Desk::new(&events, dir.path(), "data"));
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err() {
            failed.push(name);
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

fn messages_stay_until_the_reader_goes_on(desk: &Desk) {
    desk.open("a.txt");
    let rows = desk.ui.get_rows();
    desk.shell.tell("read me");
    desk.rest();
    let less = desk.ui.get_rows();
    assert!(
        less < rows,
        "the message takes some space: {less} of {rows}"
    );
    assert_eq!(desk.told(), "read me");
    desk.shell.submit(Action::Move(1));
    desk.until(|desk| desk.told().is_empty());
    // The page that answers an earlier input does not wipe a later message,
    // and one message does not push out another.
    desk.shell.submit(Action::Move(1));
    desk.shell.tell("read me");
    desk.shell.tell("me too");
    desk.rest();
    assert_eq!(desk.told(), "read me\nme too");
    // One that was dismissed does not come back with the new layout.
    desk.shell.open(desk.dir.join("missing.txt"));
    desk.until(|desk| !desk.told().is_empty());
    desk.rest();
    assert!(!desk.told().is_empty());
    desk.ui.set_read_error(SharedString::default());
    desk.rest();
    assert_eq!(desk.told(), "");
    // Without a page to come, one that was seen is told only once.
    desk.shell.tell("seen");
    desk.rest();
    assert_eq!(desk.told(), "seen");
    desk.shell.submit(Action::Move(1));
    desk.until(|desk| !desk.told().contains("seen"));
    desk.rest();
    assert!(!desk.told().contains("seen"), "{}", desk.told());
    // So is one about a save whose page came first.
    let id = desk.shell.active();
    desk.shell.with(id, |tab| tab.request().tell("written"));
    desk.shell.saved(id, Ended::Saved as i32, "", false);
    assert!(desk.told().contains("written"), "{}", desk.told());
    desk.shell.submit(Action::Move(1));
    desk.until(|desk| !desk.told().contains("written"));
    // What is wrong with a file is told even if the layout changes before.
    desk.shell.open(desk.dir.join("missing too.txt"));
    std::thread::sleep(Duration::from_millis(200));
    desk.shell.submit(Action::Move(0));
    desk.until(|desk| !desk.told().is_empty());
    desk.open("b.txt");
    fs::write(desk.dir.join("b.txt"), "from outside\n").unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    desk.shell.submit(Action::Move(0));
    desk.until(|desk| desk.told().contains("外部變更"));
    desk.shell.tell("seen");
    assert!(desk.shell.quit(), "{}", desk.ui.get_question());
}

fn opening_a_file_again_reads_it_again(desk: &Desk) {
    let path = desk.dir.join("later.txt");
    desk.shell.open(path.clone());
    desk.until(|desk| !desk.told().is_empty());
    desk.rest();
    fs::write(&path, "here now\n").unwrap();
    desk.shell.open(path.clone());
    desk.until(|desk| desk.ui.get_ready() && desk.told().is_empty());
    // What another program wrote is wanted just the same.
    fs::write(&path, "from outside\n").unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    desk.shell.submit(Action::Move(0));
    desk.until(|desk| desk.told().contains("外部變更"));
    desk.shell.open(path.clone());
    desk.until(|desk| desk.told().is_empty());
    // A saved text that was written over exists only here, so it stays.
    let id = desk.shell.active();
    desk.edit(id);
    desk.shell.save();
    desk.until(|desk| desk.dirty(id));
    desk.until(|desk| !desk.dirty(id));
    fs::write(&path, "again\n").unwrap();
    let former = |desk: &Desk| desk.told().contains("這裡仍是先前的內容");
    desk.until(former);
    desk.shell.open(path.clone());
    desk.rest();
    assert!(former(desk), "{}", desk.told());
    // Not even if the file cannot be read right now.
    desk.shell.with(id, |tab| tab.request().told = Some("gone"));
    desk.shell.open(path.clone());
    desk.rest();
    assert!(former(desk), "{}", desk.told());
    // What was typed is not given up either, and nobody asks.
    desk.edit(id);
    desk.until(|desk| desk.dirty(id));
    desk.shell.open(path);
    desk.rest();
    assert!(desk.dirty(id) && !desk.asks(""));
}

fn restoring_keeps_a_text_that_was_written_over(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.edit(id);
    desk.shell.save();
    desk.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
    let path = desk.dir.join("a.txt");
    let saved = fs::read_to_string(&path).unwrap();
    fs::write(&path, "from outside\n").unwrap();
    desk.until(|desk| desk.told().contains("這裡仍是先前的內容"));
    desk.ui.set_panel(HISTORY);
    desk.shell.panel_changed();
    desk.until(|desk| desk.ui.get_versions().row_count() == 1);
    desk.shell.restore_version(0);
    desk.until(|desk| desk.asks("還原為"));
    desk.shell.answer(0);
    desk.until(|desk| desk.told().contains("已還原"));
    let folders = fs::read_dir(desk.dir.join("data/history")).unwrap();
    let files = folders.flat_map(|dir| fs::read_dir(dir.unwrap().path()).unwrap());
    let texts = files.map(|file| fs::read_to_string(file.unwrap().path()).unwrap());
    let kept: Vec<_> = texts.collect();
    assert!(kept.contains(&saved), "{kept:?}");
    assert!(kept.contains(&"from outside\n".into()), "{kept:?}");
}

fn undoing_everything_is_no_unsaved_change(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.edit(id);
    desk.until(|desk| desk.dirty(id) && desk.ui.get_dirty());
    desk.rest();
    desk.shell.submit(Action::Do(Command::Undo));
    desk.until(|desk| !desk.ui.get_dirty());
    desk.rest();
    assert!(!desk.dirty(id));
}

fn quitting_asks_about_what_was_typed_meanwhile(desk: &Desk) {
    let (clean, a, b) = (desk.open("c.txt"), desk.open("a.txt"), desk.open("b.txt"));
    desk.edit(a);
    desk.edit(b);
    desk.until(|desk| desk.dirty(a) && desk.dirty(b));
    assert!(!desk.shell.quit());
    let first = if desk.asks("a.txt") { a } else { b };
    desk.shell.answer(DISCARD);
    let (gone, name) = if first == a {
        (a, "b.txt")
    } else {
        (b, "a.txt")
    };
    assert!(desk.asks(name));
    desk.shell.answer(SAVE);
    // The question is gone while the file is written, so typing works.
    desk.edit(clean);
    desk.edit(gone);
    let mut asked = Vec::new();
    while !desk.shell.done.get() {
        desk.until(|desk| desk.shell.done.get() || desk.asks("未儲存"));
        if !desk.shell.done.get() {
            asked.push(desk.ui.get_question());
            desk.shell.answer(DISCARD);
        }
    }
    asked.sort();
    assert_eq!(asked.len(), 2, "{asked:?}");
    let name = if gone == a { "a.txt" } else { "b.txt" };
    assert!(asked[0].contains(name) && asked[1].contains("c.txt"));
}

fn a_closed_tab_can_still_say_what_went_wrong(desk: &Desk) {
    let (other, id) = (desk.open("b.txt"), desk.open("a.txt"));
    desk.edit(id);
    desk.shell.close(vec![id], false);
    desk.shell.answer(SAVE);
    desk.until(|desk| desk.shell.active() == other && desk.ui.get_ready());
    desk.rest();
    let told = desk.told();
    assert!(
        told.contains("a.txt") && told.contains("舊版無法保留"),
        "{told}"
    );
}

fn a_save_says_what_went_wrong_from_behind(desk: &Desk) {
    let (other, id) = (desk.open("b.txt"), desk.open("a.txt"));
    desk.edit(id);
    desk.shell.close(vec![id], false);
    desk.shell.answer(SAVE);
    desk.shell.select(other);
    desk.until(|desk| desk.ui.get_tabs().row_count() == 1);
    desk.rest();
    let told = desk.told();
    assert!(
        told.contains("a.txt") && told.contains("舊版無法保留"),
        "{told}"
    );
}

fn a_long_question_leaves_its_buttons_in_reach(desk: &Desk) {
    let window = desk.ui.window();
    window.set_size(PhysicalSize::new(650, 336));
    let id = desk.open("a.txt");
    desk.edit(id);
    desk.until(|desk| desk.dirty(id));
    desk.shell.close(vec![id], false);
    desk.until(|desk| desk.asks("a.txt"));
    let long = "這一行說明一個檔案。\n".repeat(40);
    desk.ui.set_question(long.into());
    desk.rest();
    // The last button, which goes back, is in the lower right corner.
    let position = slint::LogicalPosition::new(540.0, 336.0 - 20.0 - 24.0 - 14.0);
    let button = slint::platform::PointerEventButton::Left;
    use slint::platform::WindowEvent::{PointerPressed, PointerReleased};
    window.dispatch_event(PointerPressed { position, button });
    window.dispatch_event(PointerReleased { position, button });
    desk.rest();
    assert_eq!(desk.ui.get_choices().row_count(), 0);
    assert!(desk.dirty(id));
}

fn many_messages_make_room_and_scroll(desk: &Desk) {
    let window = desk.ui.window();
    desk.open("a.txt");
    let look = |lines: i32| {
        let told: Vec<_> = (1..=lines)
            .map(|n| format!("檔案 {n} 沒有舊版。"))
            .collect();
        desk.ui.set_read_error(told.join("\n").into());
        desk.rest();
        window.take_snapshot().unwrap()
    };
    // The strip is as high as its color goes at the left edge.
    let height = |image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
        let column = image.as_slice().iter().step_by(image.width() as usize);
        column
            .filter(|pixel| i32::from(pixel.r) > i32::from(pixel.b) + 20)
            .count()
    };
    let (one, many) = (look(1), look(30));
    assert_eq!((height(&one), height(&many)), (62, 160));
    let position = slint::LogicalPosition::new(200.0, 200.0);
    let (delta_x, delta_y) = (0.0, -100.0);
    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position,
        delta_x,
        delta_y,
    });
    desk.rest();
    let further = window.take_snapshot().unwrap();
    assert!(height(&further) == 160 && further.as_bytes() != many.as_bytes());
}

fn quitting_waits_until_a_message_was_seen(desk: &Desk) {
    let (a, b) = (desk.open("a.txt"), desk.open("b.txt"));
    let start = || {
        assert!(!desk.shell.quit());
        desk.shell.answer(SAVE);
        desk.until(|desk| desk.shell.done.get() || desk.asks("舊版無法保留"));
        assert!(!desk.shell.done.get());
    };
    desk.edit(a);
    start();
    assert!(desk.asks("a.txt"));
    // Staying is possible, and the next time starts over.
    desk.shell.answer(1);
    desk.rest();
    assert!(!desk.shell.done.get() && desk.ui.get_tabs().row_count() == 2);
    desk.edit(b);
    start();
    assert!(desk.asks("b.txt") && !desk.asks("a.txt"));
    desk.shell.answer(0);
    assert!(desk.shell.done.get());
}

/// Save a tab and leave it before anything can be said about it.
fn save_from_behind(desk: &Desk, id: i32, other: i32) {
    desk.shell.select(id);
    desk.edit(id);
    desk.shell.save();
    desk.shell.select(other);
    let saving = |desk: &Desk| desk.ui.get_tabs().iter().any(|tab| tab.saving);
    desk.until(|desk| !saving(desk) && !desk.dirty(id));
    desk.rest();
    assert_eq!(desk.told(), "");
}

fn a_message_from_behind_is_told_before_its_tab_goes(desk: &Desk) {
    let ids = ["a.txt", "b.txt", "c.txt"].map(|name| desk.open(name));
    let [a, b, c] = ids;
    save_from_behind(desk, a, c);
    save_from_behind(desk, b, c);
    assert!(!desk.shell.quit());
    assert!(desk.asks("a.txt") && desk.asks("b.txt") && desk.asks("舊版無法保留"));
    // It has been seen now, so staying does not bring it back.
    desk.shell.answer(1);
    desk.rest();
    save_from_behind(desk, a, c);
    save_from_behind(desk, b, c);
    desk.shell.close(vec![a, b], false);
    desk.rest();
    let told = desk.told();
    assert!(told.contains("a.txt") && told.contains("b.txt"), "{told}");
    // The tab that comes to the front has something to tell as well.
    let [a, b] = ["a.txt", "b.txt"].map(|name| desk.open(name));
    save_from_behind(desk, a, c);
    save_from_behind(desk, b, c);
    desk.shell.close(vec![c, a], false);
    desk.rest();
    let told = desk.told();
    assert_eq!(told.matches("舊版無法保留").count(), 2, "{told}");
    assert!(desk.shell.quit());
}

fn closing_the_window_twice_forgets_no_message(desk: &Desk) {
    for name in ["a.txt", "b.txt"] {
        let id = desk.open(name);
        desk.edit(id);
    }
    assert!(!desk.shell.quit());
    let (first, second) = if desk.asks("a.txt") {
        ("a.txt", "b.txt")
    } else {
        ("b.txt", "a.txt")
    };
    desk.shell.answer(SAVE);
    desk.until(|desk| desk.asks(second));
    assert!(!desk.shell.quit());
    desk.shell.answer(DISCARD);
    for _ in 0..2 {
        assert!(!desk.shell.done.get() && desk.asks(first) && desk.asks("舊版無法保留"));
        assert!(!desk.shell.quit());
        // The other one has to be given up again.
        assert!(desk.asks(second));
        desk.shell.answer(DISCARD);
    }
    desk.shell.answer(0);
    assert!(desk.shell.done.get());
}

fn a_message_survives_reading_the_file_again(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.edit(id);
    desk.shell.reload("big5".into());
    desk.shell.answer(SAVE);
    desk.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
    desk.rest();
    assert!(desk.told().contains("舊版無法保留"), "{}", desk.told());
}

fn a_file_from_the_command_line_opens_where_it_was(desk: &Desk) {
    let path = desk.dir.join("a.txt");
    fs::write(&path, "a line of text\n".repeat(200)).unwrap();
    let entry = Entry {
        path: path.clone(),
        top: 111,
        caret: (120, 3),
        marks: vec![100],
        ..Entry::default()
    };
    let store = Store {
        config: desk.dir.join("config"),
        data: desk.dir.join("other"),
    };
    let session = Session {
        tabs: vec![entry],
        ..Session::default()
    };
    store.save_session(&session).unwrap();
    let again = Desk::start(desk.events, &desk.dir, "other", Some(&path));
    again.until(|desk| desk.ui.get_ready());
    again.rest();
    let now = again.shell.state.borrow().session().tabs[0].clone();
    assert_eq!((now.top, now.caret, now.marks), (111, (120, 3), vec![100]));
    assert_eq!(again.ui.get_tabs().row_count(), 1);
}

fn a_change_behind_the_reader_is_not_written_over(desk: &Desk) {
    let other = desk.open("b.txt");
    for save in [false, true] {
        let id = desk.open("a.txt");
        let path = desk.dir.join("a.txt");
        desk.rest();
        {
            // The worker is busy until the reader is elsewhere.
            let requests = desk.shell.requests(id).unwrap();
            let mut req = requests.lock().unwrap();
            fs::write(&path, "from outside\n").unwrap();
            // Where files are watched, the change is known before the input runs.
            std::thread::sleep(Duration::from_millis(200));
            req.commands.push(Command::Insert("x".into()));
            if save {
                req.commands.push(Command::Save(Save::default()));
            }
            req.typed = req.revision + 1;
            req.edited = Some(req.typed);
            req.revision += 1;
            req.hide();
        }
        if save {
            desk.shell.with(id, |tab| tab.saving = true);
        }
        desk.shell.select(other);
        let waits = |tab: &mut Tab| tab.saving || tab.request().edited.is_some();
        desk.until(|desk| !desk.shell.with(id, waits).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "from outside\n");
        desk.shell.select(id);
        // The input is either refused or kept beside the change.
        desk.until(|desk| {
            let told = format!("{}{}", desk.told(), desk.ui.get_question());
            told.contains("外部變更") || told.contains("由其他程式")
        });
        assert_eq!(fs::read_to_string(&path).unwrap(), "from outside\n");
        while desk.ui.get_choices().row_count() > 0 {
            desk.shell.answer(desk.ui.get_choices().row_count() - 1);
        }
        desk.shell.close(vec![id], false);
    }
}

/// Type into a tab in one step with whatever the reader does next. The worker
/// knows of all or nothing.
fn type_and(desk: &Desk, id: i32, next: impl FnOnce(&mut Request)) {
    desk.shell.with(id, |tab| {
        let mut req = tab.request();
        req.commands.push(Command::Insert("x".into()));
        req.revision += 1;
        (req.typed, req.input) = (req.revision, req.revision);
        req.edited = Some(req.typed);
        next(&mut req);
        drop(req);
        let _ = tab.wake.try_send(());
    });
}

fn unanswered(desk: &Desk, id: i32) -> bool {
    let waits = |tab: &mut Tab| tab.request().edited.is_some();
    desk.shell.with(id, waits).unwrap()
}

fn input_that_was_not_taken_is_never_lost_silently(desk: &Desk) {
    let other = desk.open("b.txt");
    // The reader leaves before, while and after the input is taken.
    for wait in [0, 100, 200, 400, 700, 1100, 5000] {
        let id = desk.open("a.txt");
        desk.rest();
        fs::write(desk.dir.join("a.txt"), "from outside\n").unwrap();
        desk.edit(id);
        let start = Instant::now();
        while start.elapsed() < Duration::from_micros(wait) {}
        desk.shell.select(other);
        desk.until(|desk| !unanswered(desk, id));
        desk.shell.select(id);
        desk.rest();
        let told = desk.told();
        let kept = desk.dirty(id) && told.contains("未存修改仍保留");
        assert!(kept || told.contains("沒有套用"), "{wait}: {told}");
        desk.shell.close(vec![id], false);
        if desk.ui.get_choices().row_count() > 0 {
            desk.shell.answer(DISCARD);
        }
    }
}

fn a_refusal_from_behind_is_told_before_its_tab_goes(desk: &Desk) {
    let other = desk.open("b.txt");
    let refused = |desk: &Desk| {
        let id = desk.open("a.txt");
        desk.shell.submit(Action::Do(Command::Allow(false)));
        desk.rest();
        type_and(desk, id, Request::hide);
        desk.shell.select(other);
        desk.until(|desk| !unanswered(desk, id));
        id
    };
    let id = refused(desk);
    desk.shell.close(vec![id], false);
    desk.rest();
    assert!(desk.told().contains("已設為唯讀"), "{}", desk.told());
    // The file changes before the reader comes back.
    let id = refused(desk);
    fs::write(desk.dir.join("a.txt"), "from outside\n").unwrap();
    desk.shell.select(id);
    desk.rest();
    assert!(desk.told().contains("已設為唯讀"), "{}", desk.told());
    desk.shell.close(vec![id], false);
    refused(desk);
    assert!(!desk.shell.quit() && desk.asks("已設為唯讀"));
    desk.shell.answer(0);
    assert!(desk.shell.done.get());
}

fn input_before_the_page_is_there_is_not_forgotten(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.rest();
    fs::write(desk.dir.join("a.txt"), "from outside\n").unwrap();
    type_and(desk, id, |req| req.unseen = true);
    desk.until(|desk| !unanswered(desk, id));
    // The file is read again on its own, which takes two seconds without events.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(2500) {
        desk.rest();
    }
    let told = desk.told();
    assert!(told.contains("沒有套用") || desk.dirty(id), "{told}");
}

fn the_list_of_bookmarks_comes_back_with_its_tab(desk: &Desk) {
    let path = desk.dir.join("long.txt");
    fs::write(&path, "line\n".repeat(1200)).unwrap();
    desk.shell.open(path);
    desk.until(|desk| desk.ui.get_ready());
    let id = desk.shell.active();
    let marks = Command::Marks((1..=1001).collect());
    desk.shell.submit(Action::Do(marks));
    desk.ui.set_panel(MARKS);
    desk.shell.panel_changed();
    let listed = |desk: &Desk| desk.ui.get_mark_rows().row_count() == 1000;
    desk.until(listed);
    assert!(desk.ui.get_marks_note().contains("1001"));
    // There and back again while the worker is busy with something else.
    desk.shell.with(id, |tab| {
        let mut req = tab.request();
        req.hide();
        req.show();
        req.listing = true;
        let _ = tab.wake.try_send(());
    });
    desk.ui.set_mark_rows(ModelRc::default());
    desk.until(listed);
}

fn a_press_below_the_last_line_sets_no_bookmark(desk: &Desk) {
    desk.open("a.txt");
    desk.rest();
    let (top, rows) = (desk.ui.get_surface().top, desk.ui.get_rows());
    let button = slint::platform::PointerEventButton::Left;
    use slint::platform::WindowEvent::{PointerPressed, PointerReleased};
    // There is some room left that no whole line fits in.
    for row in [rows, rows - 1] {
        let position = slint::LogicalPosition::new(20.0, top + 24.0 * row as f32 + 6.0);
        desk.ui
            .window()
            .dispatch_event(PointerPressed { position, button });
        desk.ui
            .window()
            .dispatch_event(PointerReleased { position, button });
    }
    let marks = |desk: &Desk| desk.shell.state.borrow().session().tabs[0].marks.clone();
    desk.until(|desk| marks(desk).contains(&(rows as u64)));
    assert_eq!(marks(desk), [rows as u64]);
}

/// Press a key in whatever has the focus.
fn press(desk: &Desk, key: impl Into<SharedString>) {
    use slint::platform::WindowEvent::{KeyPressed, KeyReleased};
    let text = key.into();
    let window = desk.ui.window();
    window.dispatch_event(KeyPressed { text: text.clone() });
    window.dispatch_event(KeyReleased { text });
}

fn with(desk: &Desk, held: slint::platform::Key, key: impl Into<SharedString>) {
    use slint::platform::WindowEvent::{KeyPressed, KeyReleased};
    let text: SharedString = held.into();
    let window = desk.ui.window();
    window.dispatch_event(KeyPressed { text: text.clone() });
    press(desk, key);
    window.dispatch_event(KeyReleased { text });
}

fn a_replacement_stops_with_the_bar(desk: &Desk) {
    use slint::platform::Key;
    // The last line keeps a search busy, and no page shows it.
    let long = if cfg!(debug_assertions) {
        7_000
    } else {
        100_000
    };
    let bit = |i: u32| if i.count_ones() & 1 == 0 { '0' } else { '1' };
    let line: String = (0..long).map(bit).collect();
    fs::write(desk.dir.join("slow.txt"), "2\n".repeat(200) + &line).unwrap();
    desk.shell.open(desk.dir.join("slow.txt"));
    desk.until(|desk| desk.ui.get_ready() && desk.ui.get_label() == "slow.txt");
    desk.ui.set_regex(true);
    desk.ui.set_query("[01]*1[01]{5000}[23]|2".into());
    desk.ui.invoke_open_find(true);
    desk.until(|desk| desk.ui.get_find_busy());
    desk.ui.invoke_replace_all("x".into());
    desk.until(|desk| desk.ui.get_find_note().contains("全部取代中"));
    // As if no frame had shown yet that there is work to stop.
    desk.ui.set_find_busy(false);
    press(desk, Key::Escape);
    assert!(!desk.ui.get_finding());
    desk.until(|desk| desk.told().contains("已停止全部取代"));
    desk.ui.set_regex(false);
    assert!(!desk.dirty(desk.shell.active()));
}

fn text_is_found_and_replaced_from_the_keyboard(desk: &Desk) {
    use slint::platform::Key;
    let id = desk.open("a.txt");
    let noted = |desk: &Desk, note: &str| desk.ui.get_find_note().contains(note);
    desk.ui.invoke_open_find(false);
    desk.rest();
    for key in ["a", ".", "t"] {
        press(desk, key);
    }
    assert_eq!(desk.ui.get_query(), "a.t");
    desk.until(|desk| noted(desk, "共 200 筆"));
    press(desk, Key::Return);
    desk.until(|desk| noted(desk, "第 1 / 200 筆"));
    with(desk, Key::Shift, Key::Return);
    desk.until(|desk| noted(desk, "第 200 / 200 筆（從結尾繼續）"));
    assert_eq!(desk.ui.get_caret_column(), 3);
    // The next key belongs to the field, not to the match.
    press(desk, "x");
    desk.until(|desk| noted(desk, "共 200 筆") || noted(desk, "沒有符合"));
    assert!(!desk.dirty(id));
    // From here on the text gets the keys, and F3 still knows what to look for.
    press(desk, Key::Escape);
    assert!(!desk.ui.get_finding());
    press(desk, "y");
    desk.until(|desk| desk.dirty(id));
    desk.ui.set_query("txt".into());
    desk.ui.invoke_open_find(true);
    desk.rest();
    desk.until(|desk| noted(desk, "筆"));
    desk.ui.invoke_replace_all("中".into());
    desk.until(|desk| desk.told().contains("已取代 199 筆"));
    press(desk, Key::Escape);
    // The text has the keys, and closes the bar, too.
    desk.ui.invoke_open_find(false);
    desk.ui.invoke_focus_document();
    desk.rest();
    press(desk, Key::Escape);
    assert!(!desk.ui.get_finding());
    let undo = Action::Do(Command::Undo);
    desk.shell.submit(undo);
    desk.shell.submit(Action::Do(Command::Undo));
    desk.until(|desk| !desk.dirty(id));
}

fn the_list_of_matches_leads_to_their_lines(desk: &Desk) {
    use slint::platform::Key;
    let a = desk.open("a.txt");
    desk.ui.invoke_open_find(false);
    desk.ui.set_query("txt".into());
    desk.ui.set_listing(true);
    desk.until(|desk| desk.ui.get_list_total() == 200);
    desk.rest();
    let shown = desk.ui.get_list_rows() as usize;
    let first = |desk: &Desk| desk.ui.get_hits().row_data(0).map(|hit| hit.line);
    desk.until(|desk| desk.ui.get_hits().row_count() == shown);
    // Only what is on screen is read.
    desk.ui.invoke_list_to(150);
    desk.until(|desk| first(desk) == Some("151".into()));
    desk.ui.invoke_go_match(150);
    let at = |desk: &Desk, line: u32| desk.ui.get_position().contains(&format!("行 {line} "));
    desk.until(|desk| at(desk, 151));
    assert_eq!(desk.ui.get_list_current(), 150);
    // A press means the row that is there, even if others are on their way.
    desk.rest();
    let there = desk.ui.get_list_start();
    desk.ui.set_list_first(0);
    let bottom = desk.ui.window().size().height as f32 / desk.ui.window().scale_factor();
    let position = slint::LogicalPosition::new(300.0, bottom - 90.0);
    let button = slint::platform::PointerEventButton::Left;
    use slint::platform::WindowEvent::{PointerPressed, PointerReleased};
    desk.ui
        .window()
        .dispatch_event(PointerPressed { position, button });
    desk.ui
        .window()
        .dispatch_event(PointerReleased { position, button });
    let rows = there..there + shown as i32;
    assert!(rows.contains(&desk.ui.get_list_current()));
    assert_ne!(desk.ui.get_list_current(), 150);
    desk.ui.invoke_list_to(150);
    desk.ui.invoke_go_match(150);
    desk.until(|desk| at(desk, 151) && desk.ui.get_list_current() == 150);
    // The arrow keys go on while the list has the focus.
    desk.ui.invoke_focus_list();
    press(desk, Key::DownArrow);
    press(desk, Key::DownArrow);
    desk.until(|desk| at(desk, 153));
    press(desk, Key::End);
    desk.until(|desk| at(desk, 200) && desk.ui.get_list_first() as usize == 200 - shown);
    // The next page leaves the list there.
    desk.shell.submit(Action::Do(Command::Reveal));
    desk.rest();
    assert_eq!(desk.ui.get_list_first() as usize, 200 - shown);
    // Another tab has matches of its own, and this one finds them again.
    let b = desk.open("b.md");
    desk.until(|desk| desk.ui.get_find_note().contains("沒有符合"));
    assert_eq!(desk.ui.get_list_total(), 0);
    desk.shell.select(a);
    // The list of the other one is still on screen.
    let row = Command::GoMatch(0, 0);
    assert!(!desk.shell.submit(Action::Do(row)));
    desk.ui.invoke_replace_all("x".into());
    desk.rest();
    assert!(desk.told().contains("沒有取代") && !desk.dirty(a));
    desk.shell.reload("".into());
    desk.shell.export();
    assert!(desk.told().contains("沒有匯出"));
    desk.until(|desk| desk.ui.get_list_total() == 200);
    // The same goes for a text that is read again.
    desk.shell.reload("".into());
    desk.ui.invoke_replace_all("x".into());
    desk.rest();
    desk.until(|desk| !unanswered(desk, a) && desk.ui.get_list_total() == 200);
    assert!(!desk.dirty(a));
    // While a list has the keys, none of them takes the match out of the text.
    desk.ui.invoke_go_match(3);
    desk.until(|desk| at(desk, 4));
    for panel in [0, MARKS] {
        if panel == 0 {
            desk.ui.invoke_focus_list();
        } else {
            desk.ui.set_panel(panel);
        }
        desk.rest();
        with(desk, Key::Control, "x");
        desk.rest();
        desk.until(|desk| !unanswered(desk, a));
        assert!(!desk.dirty(a) && !desk.told().contains("剪貼簿"));
    }
    desk.ui.set_panel(0);
    desk.shell.close(vec![a, b], false);
    desk.rest();
    assert!(!desk.ui.get_listed());
}

/// Search in the files of the desk, but not in its settings.
fn hunt(desk: &Desk, text: &str) {
    desk.ui.invoke_open_hunt();
    desk.ui.set_far_query(text.into());
    desk.ui.set_far_names("*.txt;*.md".into());
    desk.ui.invoke_hunt();
    desk.until(|desk| !desk.ui.get_far_busy() && !desk.ui.get_far_note().is_empty());
}

fn far_row(desk: &Desk, at: usize) -> String {
    let row = desk.ui.get_far_hits().row_data(at);
    row.map_or_else(String::new, |row| format!("{} {}", row.line, row.content))
}

fn matches_in_a_folder_open_their_files(desk: &Desk) {
    fs::write(desk.dir.join("b.md"), "no\nhere it is\n".repeat(90)).unwrap();
    let a = desk.open("a.txt");
    desk.shell.submit(Action::Follow);
    // The folder of the document is where it starts.
    hunt(desk, "here");
    let folder = desk.dir.display().to_string();
    assert_eq!(desk.ui.get_far_folder(), folder);
    assert!(desk.ui.get_far());
    assert_eq!(desk.ui.get_far_total(), 91);
    assert_eq!(far_row(desk, 0), "▾ 90 筆   b.md");
    assert_eq!(far_row(desk, 2), "4 here it is");
    desk.ui.invoke_use_far(2);
    let at = |desk: &Desk, line: u32| desk.ui.get_position().contains(&format!("行 {line} "));
    desk.until(|desk| desk.ui.get_label() == "b.md" && at(desk, 4));
    assert!(desk.ui.get_position().contains("已選 4 欄"));
    // The page shows the others as well, although the bar is not there.
    assert!(!desk.ui.get_finding());
    desk.until(|desk| {
        let decor = desk.ui.get_decor();
        decor
            .iter()
            .filter(|row| row.found.row_count() == 1)
            .count()
            > 5
    });
    // F3 goes on with the same text, whatever the fields hold by now.
    desk.ui.set_query("other".into());
    desk.ui.set_far_query("draft".into());
    press(desk, slint::platform::Key::F3);
    desk.until(|desk| at(desk, 6) && desk.ui.get_finding());
    assert_eq!(desk.ui.get_query(), "here");
    press(desk, slint::platform::Key::Escape);
    assert_eq!(desk.ui.get_query(), "here");
    // What was looked for in the document since then comes first.
    desk.ui.set_query("no".into());
    desk.rest();
    press(desk, slint::platform::Key::Escape);
    press(desk, slint::platform::Key::F3);
    desk.until(|desk| at(desk, 7));
    assert_eq!(desk.ui.get_query(), "no");
    press(desk, slint::platform::Key::Escape);
    // The second visit finds the tab, even while it follows the file.
    desk.shell.submit(Action::Follow);
    desk.until(|desk| desk.ui.get_following());
    desk.ui.invoke_use_far(5);
    desk.until(|desk| at(desk, 10) && !desk.ui.get_following());
    assert_eq!(desk.ui.get_tabs().row_count(), 2);
    // What changed since is told, and the line is still shown.
    fs::write(desk.dir.join("b.md"), "other\n".repeat(99)).unwrap();
    desk.shell.reload("".into());
    desk.until(|desk| at(desk, 1) || at(desk, 10));
    desk.ui.invoke_use_far(3);
    desk.until(|desk| at(desk, 6) && desk.told().contains("內容和搜尋時不同"));
    // A new search does not help before the text is in the file.
    desk.edit(desk.shell.active());
    desk.ui.invoke_use_far(2);
    desk.until(|desk| at(desk, 4) && desk.told().contains("未存的修改"));
    // A search that is refused changes nothing about the list.
    desk.ui.set_far_query("(".into());
    desk.ui.set_far_regex(true);
    desk.ui.invoke_hunt();
    desk.until(|desk| desk.ui.get_far_wrong());
    let find = desk.shell.state.borrow().hunt.find.clone();
    assert_eq!(find.unwrap().text, "here");
    // A list of the document takes the place of this one.
    desk.shell.select(a);
    desk.ui.set_finding(true);
    desk.ui.set_listing(true);
    desk.rest();
    assert!(desk.ui.get_listed() && !desk.ui.get_far());
    desk.ui.set_far(true);
    desk.rest();
    assert!(!desk.ui.get_listed() && !desk.ui.get_listing());
}

fn a_match_far_to_the_right_of_a_large_file_is_shown(desk: &Desk) {
    // Its index is not there yet when the first page is.
    let lines = "no\n".repeat(2 << 20);
    for (word, message) in [("there", false), ("where", true)] {
        let name = format!("{word}.txt");
        let text = format!("{lines}{}{word}\n{lines}", "-".repeat(1000));
        fs::write(desk.dir.join(&name), text).unwrap();
        desk.open("a.txt");
        hunt(desk, word);
        // The results of the last one can still be there.
        desk.until(|desk| far_row(desk, 0).ends_with(&name));
        if message {
            // It goes with its tab, so the page gets more rows meanwhile.
            desk.shell.tell("已匯出");
            desk.rest();
            assert!(desk.told().contains("已匯出"));
        }
        desk.ui.invoke_use_far(1);
        desk.until(|desk| desk.ui.get_label() == name.as_str());
        desk.until(|desk| {
            desk.ui.window().take_snapshot().unwrap();
            desk.ui.get_position().contains("已選 5 欄")
        });
        desk.rest();
        let decor = desk.ui.get_decor();
        let shown = decor.iter().filter(|row| row.select.from < row.select.to);
        assert_eq!(shown.count(), 1, "{word} {}", desk.ui.get_position());
    }
}

/// What another picture changed, from the left and from the top.
fn changed(
    before: &slint::SharedPixelBuffer<slint::Rgba8Pixel>,
    after: &slint::SharedPixelBuffer<slint::Rgba8Pixel>,
) -> [u32; 4] {
    let (wide, mut found) = (before.width() as usize, [u32::MAX, u32::MAX, 0, 0]);
    let pixels = before.as_slice().iter().zip(after.as_slice());
    for (at, _) in pixels.enumerate().filter(|(_, (a, b))| a != b) {
        let (x, y) = ((at % wide) as u32, (at / wide) as u32);
        found = [
            found[0].min(x),
            found[1].min(y),
            found[2].max(x),
            found[3].max(y),
        ];
    }
    found
}

fn a_path_that_does_not_fit_is_shown_as_a_whole(desk: &Desk) {
    use slint::platform::WindowEvent::PointerMoved;
    desk.ui.on_runs(crate::runs);
    let deep = desk.dir.join("long-name-".repeat(20));
    let long = deep.join("name-".repeat(48)).join("name-".repeat(48));
    fs::create_dir_all(&long).unwrap();
    fs::write(long.join("c.txt"), "there").unwrap();
    fs::write(deep.join("a.txt"), "there\n".repeat(4)).unwrap();
    desk.open("a.txt");
    desk.shell.state.borrow_mut().hunt.choose(&deep);
    hunt(desk, "there");
    assert_eq!(desk.ui.get_far_place(), deep.display().to_string());
    let window = desk.ui.window();
    let scale = window.scale_factor();
    let size = window.size().to_logical(scale);
    let look = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        window.dispatch_event(PointerMoved { position });
        for _ in 0..3 {
            desk.rest();
        }
        window.take_snapshot().unwrap()
    };
    // The list is 200 px high and above the last line of the window.
    let top = size.height - 238.0;
    let away = || look(700.0, top - 100.0);
    // Wherever the pointer is, all of it is in the window. The long one is the last row.
    let edge = size.width - 30.0;
    for (x, y) in [(200.0, 20.0), (20.0, 180.0), (700.0, 180.0), (edge, 180.0)] {
        let [left, _, right, bottom] = changed(&away(), &look(x, top + y));
        let (left, right) = (left as f32 / scale, right as f32 / scale);
        assert!(left >= 10.0 && right <= size.width - 10.0, "{left} {right}");
        assert!(right - left > 400.0, "{left} {right}");
        assert!(
            bottom as f32 / scale <= size.height - 10.0,
            "{bottom} {scale}"
        );
    }
    // It goes with the list, from a row and from the title.
    for y in [180.0, 20.0] {
        desk.ui.set_far(true);
        desk.ui.invoke_focus_far();
        look(200.0, top + y);
        press(desk, slint::platform::Key::Escape);
        for _ in 0..3 {
            desk.rest();
        }
        assert!(!desk.ui.get_far());
        let closed = window.take_snapshot().unwrap();
        let [left, ..] = changed(&closed, &away());
        assert_eq!(left, u32::MAX, "{y}");
    }
}

fn the_list_of_a_folder_opens_files_only_on_demand(desk: &Desk) {
    use slint::platform::Key;
    for name in ["a.txt", "b.txt"] {
        fs::write(desk.dir.join(name), "here\n".repeat(50)).unwrap();
    }
    desk.open("c.txt");
    hunt(desk, "here");
    desk.rest();
    let shown = desk.ui.get_list_rows();
    assert_eq!(desk.ui.get_far_hits().row_count() as i32, shown);
    desk.ui.invoke_focus_far();
    press(desk, Key::DownArrow);
    press(desk, Key::DownArrow);
    desk.until(|desk| desk.ui.get_far_current() == 1);
    press(desk, Key::End);
    desk.until(|desk| desk.ui.get_far_start() == 102 - shown);
    assert_eq!(desk.ui.get_far_current(), 101);
    desk.rest();
    assert_eq!(desk.ui.get_label(), "c.txt");
    // Enter folds a file and opens a line.
    press(desk, Key::Home);
    desk.until(|desk| far_row(desk, 0) == "▾ 50 筆   a.txt");
    press(desk, Key::Return);
    desk.until(|desk| desk.ui.get_far_total() == 52);
    assert_eq!(far_row(desk, 0), "▸ 50 筆   a.txt");
    assert_eq!(far_row(desk, 1), "▾ 50 筆   b.txt");
    for _ in 0..3 {
        press(desk, Key::DownArrow);
    }
    desk.until(|desk| desk.ui.get_far_current() == 3);
    desk.rest();
    press(desk, Key::Return);
    desk.until(|desk| desk.ui.get_label() == "b.txt" && desk.ui.get_position().contains("行 2 "));
    // Now the document has the keys.
    press(desk, Key::DownArrow);
    desk.until(|desk| desk.ui.get_position().contains("行 3 "));
    assert_eq!(desk.ui.get_far_current(), 3);
    // A press leaves them in the list.
    let window = desk.ui.window();
    let bottom = window.size().height as f32 / window.scale_factor();
    let position = slint::LogicalPosition::new(600.0, bottom - 90.0);
    let button = slint::platform::PointerEventButton::Left;
    use slint::platform::WindowEvent::{PointerPressed, PointerReleased};
    window.dispatch_event(PointerPressed { position, button });
    window.dispatch_event(PointerReleased { position, button });
    desk.rest();
    let row = desk.ui.get_far_current();
    assert!(row > 3, "{row}");
    desk.until(|desk| {
        let line = format!("行 {} ", row - 1);
        desk.ui.get_position().contains(&line)
    });
    press(desk, Key::UpArrow);
    desk.until(|desk| desk.ui.get_far_current() == row - 1);
    press(desk, Key::Escape);
    desk.rest();
    assert!(!desk.ui.get_far());
}

fn the_search_in_a_folder_needs_no_document(desk: &Desk) {
    use slint::platform::Key;
    fs::write(desk.dir.join("a.txt"), "here").unwrap();
    desk.ui.invoke_open_hunt();
    desk.rest();
    assert_eq!(desk.ui.get_panel(), 3);
    // Nothing is searched before somebody says where.
    for key in ["h", "e"] {
        press(desk, key);
    }
    press(desk, Key::Return);
    desk.until(|desk| desk.ui.get_far_wrong());
    assert!(desk.ui.get_far_note().contains("請先選擇"));
    assert!(!desk.ui.get_far());
    assert_eq!(desk.ui.get_far_query(), "he");
    desk.shell.state.borrow_mut().hunt.choose(&desk.dir);
    desk.ui.set_far_most("x".into());
    press(desk, Key::Return);
    desk.until(|desk| desk.ui.get_far_note().contains("大於 0 的整數"));
    desk.ui.set_far_most("".into());
    desk.ui.set_far_names("*.txt".into());
    press(desk, Key::Return);
    desk.until(|desk| desk.ui.get_far() && !desk.ui.get_far_busy());
    assert_eq!(desk.ui.get_far_total(), 2);
    // The results tell where they are from, whatever the reader picks next.
    let place = desk.dir.display().to_string();
    assert_eq!(desk.ui.get_far_place(), place);
    fs::create_dir(desk.dir.join("next")).unwrap();
    fs::write(desk.dir.join("next/d.txt"), "here").unwrap();
    let next = desk.dir.join("next");
    desk.shell.state.borrow_mut().hunt.choose(&next);
    desk.shell.far_moved();
    desk.rest();
    assert_eq!(desk.ui.get_far_place(), place);
    // What is wrong stays in view while somebody goes through the last results.
    desk.ui.set_far_most("0".into());
    press(desk, Key::Return);
    desk.until(|desk| desk.ui.get_far_wrong());
    desk.ui.set_far_current(1);
    desk.shell.far_moved();
    desk.rest();
    assert_eq!(desk.ui.get_far_current(), 1);
    assert!(desk.ui.get_far_wrong() && desk.ui.get_far_note().contains("大於 0 的整數"));
    assert_eq!(desk.ui.get_far_place(), place);
    desk.ui.set_far_most("".into());
    press(desk, Key::Return);
    desk.until(|desk| desk.ui.get_far_place() == next.display().to_string());
    desk.until(|desk| !desk.ui.get_far_busy());
    assert_eq!(far_row(desk, 0), "▾ 1 筆   d.txt");
    desk.shell.state.borrow_mut().hunt.choose(&desk.dir);
    // It stays when the last document goes.
    let id = desk.open("b.txt");
    desk.shell.close(vec![id], false);
    desk.rest();
    assert_eq!(desk.ui.get_tabs().row_count(), 0);
    assert!(desk.ui.get_panel() == 3 && desk.ui.get_far());
    // Another document does not move a search that somebody began elsewhere.
    fs::create_dir(desk.dir.join("sub")).unwrap();
    fs::write(desk.dir.join("sub/c.txt"), "here").unwrap();
    desk.shell.open(desk.dir.join("sub/c.txt"));
    desk.ui.invoke_open_hunt();
    assert_eq!(desk.shell.state.borrow().hunt.place, desk.dir);
    press(desk, Key::Escape);
    assert_eq!(desk.ui.get_panel(), 0);
}

fn a_question_waits_while_text_is_composed(desk: &Desk) {
    let [a, b, c] = ["a.txt", "b.txt", "c.txt"].map(|name| desk.open(name));
    desk.edit(a);
    desk.edit(b);
    desk.until(|desk| desk.dirty(a) && desk.dirty(b));
    desk.shell.close(vec![a, b], false);
    desk.shell.answer(SAVE);
    desk.shell.select(c);
    desk.ui.set_ime_control(true);
    desk.until(|desk| desk.ui.get_tabs().row_count() == 2);
    desk.rest();
    assert_eq!(desk.shell.active(), c);
    desk.ui.set_ime_control(false);
    desk.until(|desk| desk.shell.active() == b && desk.asks("b.txt"));
}

fn staying_leaves_no_question_behind(desk: &Desk) {
    let [a, b] = ["a.txt", "b.txt"].map(|name| desk.open(name));
    desk.edit(a);
    desk.edit(b);
    desk.until(|desk| desk.dirty(a) && desk.dirty(b));
    desk.shell.close(vec![b], false);
    assert!(desk.asks("b.txt") && !desk.shell.quit());
    assert!(desk.asks("a.txt"));
    desk.shell.answer(2);
    desk.rest();
    assert_eq!(desk.ui.get_choices().row_count(), 0);
    assert!(desk.dirty(a) && desk.dirty(b));
}

fn staying_does_not_hold_back_a_message(desk: &Desk) {
    let [a, b] = ["a.txt", "b.txt"].map(|name| desk.open(name));
    desk.edit(a);
    desk.edit(b);
    desk.until(|desk| desk.dirty(a) && desk.dirty(b));
    desk.shell.close(vec![a], false);
    desk.shell.answer(SAVE);
    desk.shell.close(vec![b], false);
    assert!(desk.asks("b.txt"));
    desk.shell.answer(2);
    desk.until(|desk| desk.ui.get_tabs().row_count() == 1);
    desk.rest();
    assert!(desk.told().contains("舊版無法保留"), "{}", desk.told());
}

fn an_undone_edit_leaves_no_trace_behind(desk: &Desk) {
    let (other, id) = (desk.open("b.txt"), desk.open("a.txt"));
    desk.edit(id);
    desk.shell.submit(Action::Do(Command::Undo));
    desk.shell.select(other);
    desk.until(|desk| !unanswered(desk, id));
    desk.rest();
    assert!(!desk.dirty(id));
}

fn giving_up_edits_puts_the_bookmarks_back(desk: &Desk) {
    let id = desk.open("a.txt");
    let kept = |desk: &Desk| desk.shell.state.borrow().session().tabs[0].clone();
    let point = |line| Command::Point {
        line,
        column: 0,
        select: false,
    };
    for command in [Command::Marks(vec![100]), point(50)] {
        desk.shell.submit(Action::Do(command));
    }
    desk.until(|desk| (kept(desk).marks, kept(desk).caret) == (vec![100], (50, 0)));
    let push = |desk: &Desk| {
        for command in [point(1), Command::Insert("\n".repeat(5))] {
            desk.shell.submit(Action::Do(command));
        }
        desk.until(|desk| desk.ui.get_dirty());
        desk.rest();
        // What the next run would find on disk has not moved.
        assert_eq!(kept(desk).marks, [100]);
    };
    let there = |desk: &Desk| {
        desk.until(|desk| desk.ui.get_ready() && !desk.ui.get_dirty());
        desk.rest();
        assert_eq!(kept(desk).marks, [100]);
    };
    push(desk);
    desk.shell.reload(String::new());
    desk.shell.answer(DISCARD);
    there(desk);
    push(desk);
    desk.shell.close(vec![id], false);
    desk.shell.answer(DISCARD);
    desk.shell.reopen_tab();
    there(desk);
    // Once they are saved, the lines are where the edits moved them.
    for command in [point(1), Command::Insert("\n".repeat(5))] {
        desk.shell.submit(Action::Do(command));
    }
    desk.shell.save();
    desk.until(|desk| !desk.ui.get_saving() && !desk.ui.get_dirty());
    desk.until(|desk| kept(desk).marks == [105]);
}

fn quitting_asks_about_a_file_that_is_deleted_meanwhile(desk: &Desk) {
    let (clean, id) = (desk.open("a.txt"), desk.open("b.txt"));
    // Even an undone edit keeps the text readable once the file is gone.
    desk.edit(clean);
    desk.shell.submit_to(clean, Action::Do(Command::Undo));
    desk.edit(id);
    desk.until(|desk| desk.dirty(id) && !desk.dirty(clean));
    assert!(!desk.shell.quit());
    assert!(desk.asks("b.txt"));
    fs::remove_file(desk.dir.join("a.txt")).unwrap();
    desk.until(|desk| desk.dirty(clean));
    desk.shell.answer(DISCARD);
    assert!(!desk.shell.done.get() && desk.asks("a.txt"));
    // Its content is only here, so it can be written again.
    desk.shell.answer(DISCARD);
    if !desk.shell.done.get() {
        // The page came in time to tell that the file is gone.
        assert!(desk.asks("不在原處"));
        desk.shell.answer(0);
    }
    assert!(desk.shell.done.get());
}

fn closing_a_second_tab_does_not_forget_the_first(desk: &Desk) {
    let (clean, id, dirty) = (desk.open("b.txt"), desk.open("a.txt"), desk.open("c.txt"));
    desk.edit(id);
    desk.edit(dirty);
    desk.shell.close(vec![id], false);
    desk.shell.answer(SAVE);
    desk.shell.close(vec![clean], false);
    desk.shell.close(vec![dirty], false);
    assert!(desk.shell.find(&desk.dir.join("b.txt")).is_none());
    assert!(desk.asks("c.txt"));
    desk.shell.answer(DISCARD);
    desk.until(|desk| desk.ui.get_tabs().row_count() == 0);
    assert!(
        fs::read_to_string(desk.dir.join("a.txt"))
            .unwrap()
            .starts_with('x')
    );
}

fn two_windows_do_not_undo_each_others_settings(desk: &Desk) {
    let second = Desk::new(desk.events, &desk.dir, "data");
    assert!(second.told().contains("另一個"), "{}", second.told());
    assert!(desk.told().is_empty());
    assert_eq!(desk.shell.exclude("*.one"), "");
    desk.shell.flush();
    assert_eq!(second.shell.exclude("*.two"), "");
    for part in [
        "",
        "logs/*.txt",
        "a\\b",
        "c:",
        "secret?.txt",
        "a|b",
        "<a>",
        "a.",
    ] {
        assert!(!second.shell.exclude(part).is_empty(), "{part}");
    }
    second.shell.flush();
    desk.shell.change(|now| now.history = false);
    desk.shell.flush();
    second.shell.change(|now| now.restore = false);
    second.shell.flush();
    // Neither does this one keep versions now, and it says so.
    second.open("c.txt");
    second.ui.set_panel(HISTORY);
    second.shell.panel_changed();
    second.until(|desk| !desk.ui.get_versions_note().is_empty());
    let note = second.ui.get_versions_note();
    assert!(note.contains("目前不保留舊版"), "{note}");
    let store = desk.shell.state.borrow().store.clone().unwrap();
    let (settings, _) = store.settings();
    assert_eq!(settings.exclude, ["*.one", "*.two"]);
    assert!(!settings.history && !settings.restore);
    // A change that could not be written is made up for by the next one.
    let config = desk.dir.join("config");
    let away = desk.dir.join("away");
    // Windows refuses while anything, such as a virus scanner, has a file in it
    // open. What this program itself never closes still fails here.
    desk.until(|_| fs::rename(&config, &away).is_ok());
    fs::write(&config, "in the way").unwrap();
    assert_eq!(desk.shell.exclude("*.three"), "");
    desk.shell.flush();
    fs::remove_file(&config).unwrap();
    desk.until(|_| fs::rename(&away, &config).is_ok());
    assert_eq!(desk.shell.exclude("*.four"), "");
    desk.shell.flush();
    let exclude = store.settings().0.exclude;
    assert_eq!(exclude, ["*.one", "*.two", "*.three", "*.four"]);
    // The other window keeps no version of what this one keeps out.
    desk.shell.change(|now| now.history = true);
    desk.shell.flush();
    let id = second.open("a.one");
    second.edit(id);
    second.shell.save();
    second.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
    let versions = store.history().versions(&desk.dir.join("a.one")).unwrap();
    assert!(versions.is_empty());
    // Once the other one keeps them again, so does this one.
    assert!(!second.ui.get_history());
    let kept = |name: &str| {
        let id = second.open(name);
        second.edit(id);
        second.shell.save();
        second.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
        let versions = store.history().versions(&desk.dir.join(name));
        versions.unwrap().len()
    };
    assert_eq!(kept("a.six"), 1);
    // What this one shows as kept out stays out, even if a damaged file made
    // the other one write settings without it.
    second.shell.read_settings();
    second.until(|desk| desk.ui.get_exclude().row_count() == 4);
    let mut fewer = store.settings().0;
    fewer.exclude.clear();
    store.save_settings(&fewer).unwrap();
    assert_eq!(kept("b.four"), 0);
    // Nor anything while nobody knows what is kept out.
    fs::write(config.join("settings.json"), "{\"excl").unwrap();
    let id = second.open("b.txt");
    second.edit(id);
    second.shell.save();
    second.until(|desk| desk.told().contains("舊版無法保留"));
    assert!(
        store
            .history()
            .versions(&desk.dir.join("b.txt"))
            .unwrap()
            .is_empty()
    );
}

fn a_version_of_a_missing_file_opens_instead(desk: &Desk) {
    let id = desk.open("a.txt");
    desk.edit(id);
    desk.shell.save();
    desk.until(|desk| !desk.ui.get_saving() && !desk.dirty(id));
    desk.ui.set_panel(HISTORY);
    desk.shell.panel_changed();
    desk.until(|desk| desk.ui.get_versions().row_count() == 1);
    desk.shell.view_version(0);
    let version = desk.shell.active();
    assert!(version != id && desk.ui.get_old());
    desk.shell.close(vec![id], false);
    let path = desk.dir.join("a.txt");
    fs::remove_file(&path).unwrap();
    desk.shell.restore_version(-1);
    desk.until(|desk| desk.told().contains("找不到原檔"));
    assert!(desk.shell.active() == version && !path.exists());
    // With the file in its place the reader is asked first.
    fs::write(&path, "now\n").unwrap();
    desk.shell.restore_version(-1);
    desk.until(|desk| desk.asks("還原為"));
    desk.shell.answer(0);
    // Windows takes the old file away before the new one has its name.
    let there = || fs::read_to_string(&path).unwrap_or_default();
    desk.until(|_| there().starts_with("a.txt"));
    desk.until(|desk| !desk.ui.get_saving());
}
