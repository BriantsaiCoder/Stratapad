//! The search in the files of a folder, as the window shows it.
use super::{Action, Shell};
use crate::{
    editor::Command,
    folder::{Export, Folder, Page, Place, Row, export_name},
    platform, ui,
    ui::Pad,
    viewer::{Find, Goal, List},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use stratapad_search::Options;
use stratapad_session::Entry;

thread_local! {
    /// A page on its way from the search to the window.
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

/// What the shell knows about the search.
#[derive(Default)]
pub(super) struct Hunt {
    /// Set up by the first search.
    folder: Option<Folder>,
    /// What the list is about. The documents show it, too.
    pub(super) find: Option<Arc<Find>>,
    /// The folder is the reader's choice, so it does not follow the document.
    chosen: bool,
    pub(super) place: PathBuf,
    page: Page,
    /// When the search began, until its first match is in the window.
    began: Option<Instant>,
}

fn hit(row: &Row) -> ui::Hit {
    match row {
        Row::Head(text, open) => ui::Hit {
            kind: 1,
            line: if *open { "▾" } else { "▸" }.into(),
            content: text.into(),
            ..ui::Hit::default()
        },
        Row::Line(line, ..) => crate::hit(line),
        Row::Note(text) => ui::Hit {
            kind: 2,
            content: text.into(),
            ..ui::Hit::default()
        },
    }
}

impl Shell {
    /// Start with the folder of the document until the reader picks one.
    pub fn open_far(&self) {
        let (Some(ui), false) = (self.ui(), self.state.borrow().hunt.chosen) else {
            return;
        };
        let file = self.current();
        if let Some(folder) = file.as_deref().and_then(Path::parent) {
            ui.set_far_folder(folder.display().to_string().into());
            self.state.borrow_mut().hunt.place = folder.into();
        }
    }

    pub fn pick_far(&self) {
        let Some(ui) = self.ui() else { return };
        // The dialog runs its own event loop, so hold nothing here.
        let begin = self.state.borrow().hunt.place.clone();
        match platform::pick_folder(ui.window(), &begin) {
            Ok(Some(folder)) => {
                ui.set_far_folder(folder.display().to_string().into());
                self.state.borrow_mut().hunt.choose(&folder);
            }
            Ok(None) => {}
            Err(()) => self.tell("無法開啟選擇資料夾的視窗。"),
        }
    }

    fn far_list(ui: &Pad, first: usize) -> List {
        List {
            first,
            rows: ui.get_list_rows().clamp(1, 512) as usize,
            columns: ui.get_list_cols().clamp(1, 2048) as usize,
        }
    }

    pub fn hunt(&self) {
        let Some(ui) = self.ui() else { return };
        let find = Arc::new(Find {
            text: ui.get_far_query().into(),
            options: Options {
                case: ui.get_far_case(),
                word: ui.get_far_word(),
                regex: ui.get_far_regex(),
            },
        });
        let hunt = &mut self.state.borrow_mut().hunt;
        let place = Place {
            folder: hunt.place.clone(),
            names: ui.get_far_names().into(),
            deep: ui.get_far_deep(),
            tracked: ui.get_far_tracked(),
            most: ui.get_far_most().into(),
        };
        hunt.chosen |= !place.folder.as_os_str().is_empty();
        hunt.began = Some(Instant::now());
        let folder = hunt.folder.get_or_insert_with(|| {
            let window = self.window.clone();
            Folder::new(move |news| {
                let shown = window.upgrade_in_event_loop(move |ui| match news {
                    Ok(page) => {
                        PAGE.set(Some(page));
                        ui.invoke_far_ready();
                    }
                    Err(told) => ui.invoke_trouble(told.into()),
                });
                shown.is_ok()
            })
        });
        folder.start(find, place, Self::far_list(&ui, 0));
    }

    pub fn stop_hunt(&self) {
        if let Some(folder) = &self.state.borrow().hunt.folder {
            folder.stop();
        }
    }

    /// Another part of the list has to be read.
    pub fn far_moved(&self) {
        let Some(ui) = self.ui() else { return };
        if let Some(folder) = &self.state.borrow().hunt.folder {
            let first = ui.get_far_first().max(0) as usize;
            let current = usize::try_from(ui.get_far_current()).ok();
            folder.look(Self::far_list(&ui, first), current);
        }
    }

    pub fn far_ready(&self) {
        let (Some(ui), Some(page)) = (self.ui(), PAGE.take()) else {
            return;
        };
        let mut state = self.state.borrow_mut();
        let hunt = &mut state.hunt;
        // Otherwise the answer to a newer request follows.
        if !hunt.folder.as_ref().is_some_and(|f| f.takes(&page)) {
            return;
        }
        ui.set_far_note(page.note.as_str().into());
        ui.set_far_place(page.folder.display().to_string().into());
        ui.set_far_wrong(page.wrong);
        ui.set_far_busy(page.busy);
        ui.set_far_first(page.first as i32);
        ui.set_far_start(page.first as i32);
        ui.set_far_total(page.total as i32);
        ui.set_far_current(page.current.map_or(-1, |row| row as i32));
        if page.rows != hunt.page.rows {
            let rows = VecModel::from_iter(page.rows.iter().map(hit));
            ui.set_far_hits(ModelRc::new(rows));
        }
        let new = page.nth != hunt.page.nth;
        if let Some(began) = hunt.began.take_if(|_| page.total > 0 && !page.wrong) {
            tracing::info!("first match in the folder after {:?}", began.elapsed());
        }
        hunt.page = page;
        if new {
            hunt.find.clone_from(&hunt.page.find);
            drop(state);
            ui.set_far(true);
            // The documents show what was looked for.
            ui.invoke_find_changed();
        }
    }

    /// Open the file of a row at its match, or show or hide the rows below it.
    pub fn use_far(&self, row: i32) {
        let goal = {
            let hunt = &self.state.borrow().hunt;
            let page = &hunt.page;
            let at = usize::try_from(row).ok();
            let at = at.and_then(|row| row.checked_sub(page.first));
            match at.and_then(|at| page.rows.get(at)) {
                Some(Row::Line(_, path, goal)) => (path.clone(), goal.clone()),
                Some(Row::Head(..)) => {
                    if let Some(folder) = &hunt.folder {
                        folder.toggle(page.version, row as usize);
                    }
                    return;
                }
                _ => return,
            }
        };
        if let Some(ui) = self.ui() {
            ui.set_far_next(!ui.get_finding());
        }
        self.open_goal(goal.0, goal.1);
    }

    /// Look in the document for what was found in the folder. The fields there
    /// can hold something else by now.
    pub fn take_far(&self) {
        let (Some(ui), Some(find)) = (self.ui(), self.state.borrow().hunt.find.clone()) else {
            return;
        };
        ui.set_query(find.text.as_str().into());
        ui.set_match_case(find.options.case);
        ui.set_whole_word(find.options.word);
        ui.set_regex(find.options.regex);
    }

    fn open_goal(&self, path: PathBuf, goal: Goal) {
        let line = goal.near.line;
        self.open_entry(Entry {
            path,
            top: line,
            caret: (line, 0),
            near: Some(goal.near.clone()),
            ..Entry::default()
        });
        self.submit(Action::Do(Command::Show(goal)));
    }

    pub fn export_far(&self) {
        let Some(ui) = self.ui() else { return };
        let (name, nth) = {
            let page = &self.state.borrow().hunt.page;
            (export_name(&page.folder), page.nth)
        };
        let asked = Instant::now();
        if let Some((path, open)) = self.pick_list(&ui, &name) {
            let hunt = &self.state.borrow().hunt;
            if let Some(folder) = &hunt.folder {
                folder.export(Export {
                    nth,
                    path,
                    asked,
                    open,
                });
            }
        }
    }

    /// Ask where to write a list. Return that and the files in the tabs.
    pub(super) fn pick_list(&self, ui: &Pad, name: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
        // The dialog runs its own event loop, so hold nothing here.
        let path = match platform::pick(ui.window(), Some(name)) {
            Ok(path) => path?,
            Err(()) => {
                self.tell("無法開啟另存新檔視窗，沒有匯出。");
                return None;
            }
        };
        let path = std::path::absolute(&path).unwrap_or(path);
        if self.find(&path).is_some() {
            self.tell("沒有匯出，因為這個檔案開啟在分頁中。請選擇其他檔名。");
            return None;
        }
        let state = self.state.borrow();
        let open = |tab: &super::Tab| tab.request().path.clone();
        Some((path, state.tabs.iter().filter_map(open).collect()))
    }
}

impl Hunt {
    pub(super) fn choose(&mut self, folder: &Path) {
        (self.place, self.chosen) = (folder.into(), true);
    }

    /// Stop it and return its thread to wait for.
    pub(super) fn close(&mut self) -> Option<std::thread::JoinHandle<()>> {
        self.folder.take().map(Folder::close)
    }
}
