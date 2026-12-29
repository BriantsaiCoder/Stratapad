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
        let ui = Pad::new().unwrap();
        let shell = Shell::new(&ui, None, false, Instant::now(), Shelf::missing());
        crate::connect(&ui, &shell, false);
        ui.show().unwrap();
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

const SAVE: usize = 0;
const DISCARD: usize = 1;

// Slint allows one thread with windows for the whole program.
#[test]
fn windows() {
    let (tx, events) = mpsc::channel();
    slint::platform::set_platform(Box::new(Screen(tx))).unwrap();
    let scenes: [(&str, Scene); 12] = [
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
    // One that was dismissed does not come back with the new layout.
    desk.shell.open(desk.dir.join("missing.txt"));
    desk.until(|desk| !desk.told().is_empty());
    desk.rest();
    assert!(!desk.told().is_empty());
    desk.ui.set_read_error(SharedString::default());
    desk.rest();
    assert_eq!(desk.told(), "");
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

fn an_undone_edit_leaves_no_trace_behind(desk: &Desk) {
    let (other, id) = (desk.open("b.txt"), desk.open("a.txt"));
    desk.edit(id);
    desk.shell.submit(Action::Do(Command::Undo));
    desk.shell.select(other);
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
    for part in ["", "logs/*.txt", "a\\b", "c:"] {
        assert!(!second.shell.exclude(part).is_empty(), "{part}");
    }
    second.shell.flush();
    desk.shell.change(|now| now.history = false);
    desk.shell.flush();
    second.shell.change(|now| now.restore = false);
    second.shell.flush();
    let store = desk.shell.state.borrow().store.clone().unwrap();
    let (settings, _) = store.settings();
    assert_eq!(settings.exclude, ["*.one", "*.two"]);
    assert!(!settings.history && !settings.restore);
    // A change that could not be written is made up for by the next one.
    let config = desk.dir.join("config");
    let away = desk.dir.join("away");
    fs::rename(&config, &away).unwrap();
    fs::write(&config, "in the way").unwrap();
    assert_eq!(desk.shell.exclude("*.three"), "");
    desk.shell.flush();
    fs::remove_file(&config).unwrap();
    fs::rename(&away, &config).unwrap();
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
    let there = || fs::read_to_string(&path).unwrap();
    desk.until(|_| there().starts_with("a.txt"));
    desk.until(|desk| !desk.ui.get_saving());
}
