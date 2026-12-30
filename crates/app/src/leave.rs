//! Never lose unsaved changes silently: what to ask before leaving a document
//! and after a save that failed.
use crate::editor::Save;
use std::path::PathBuf;

/// What the reader wanted to do with the document out of the way.
#[derive(Clone, Debug, PartialEq)]
pub enum After {
    Close,
    Reload(String),
}

/// How a save ended.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(i32)]
pub enum Ended {
    Saved,
    Cancelled,
    /// Another program changed the file.
    Changed,
    /// The encoding lacks a character.
    Unencodable,
    /// The document has bytes that no save could keep as they are shown.
    Damaged,
    Failed,
}

impl Ended {
    pub fn from_code(code: i32) -> Self {
        [
            Self::Saved,
            Self::Cancelled,
            Self::Changed,
            Self::Unencodable,
            Self::Damaged,
        ]
        .into_iter()
        .find(|e| *e as i32 == code)
        .unwrap_or(Self::Failed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Choice {
    Save,
    Retry,
    SaveUtf8,
    Overwrite,
    SaveAs,
    SaveAsUtf8,
    Discard,
    Stop,
    Restore,
    End,
    Stay,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Save => "儲存",
            Self::Retry => "重試",
            Self::SaveUtf8 => "改存為 UTF-8",
            Self::Overwrite => "覆寫",
            Self::SaveAs => "另存新檔…",
            Self::SaveAsUtf8 => "以 UTF-8 另存…",
            Self::Discard => "不儲存",
            Self::Stop => "停止儲存",
            Self::Restore => "還原",
            Self::End => "結束",
            Self::Stay => "取消",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Step {
    Go(After),
    /// Show the question that `question` and `choices` describe.
    Ask,
    Save(Save),
    /// Ask for a file name first.
    SaveAs {
        utf8: bool,
    },
    StopSaving,
    /// Replace the file with this version.
    Restore(PathBuf),
    /// The reader has seen the last messages.
    End,
    Done,
}

#[derive(Default)]
pub struct Leave {
    after: Option<After>,
    pub question: String,
    choices: Vec<Choice>,
    /// The choice that Enter takes.
    pub first: usize,
    /// The save that ran last. Trying it again must not change where it goes.
    last: Save,
    /// The version that the open question is about.
    version: PathBuf,
}

impl Leave {
    pub fn sending(&mut self, save: &Save) {
        self.last = save.clone();
    }
    /// Something waits for the document to be out of the way.
    pub fn waiting(&self) -> bool {
        self.after.is_some()
    }
    pub fn labels(&self) -> impl Iterator<Item = &'static str> {
        self.choices.iter().map(|c| c.label())
    }
    pub fn asking(&self) -> bool {
        !self.choices.is_empty()
    }

    fn ask(&mut self, question: String, choices: &[Choice], first: usize) -> Step {
        self.question = question;
        self.choices = choices.to_vec();
        self.first = first;
        Step::Ask
    }

    pub fn request(&mut self, after: After, name: &str, dirty: bool, saving: bool) -> Step {
        if !dirty && !saving {
            self.after = None;
            self.choices.clear();
            return Step::Go(after);
        }
        self.after = Some(after);
        if saving {
            let text = format!("正在儲存「{name}」，完成後會自動繼續。");
            return self.ask(text, &[Choice::Stop, Choice::Stay], 1);
        }
        let text = format!("「{name}」有未儲存的修改。要先儲存嗎？\n不儲存會永久失去這些修改。");
        self.ask(text, &[Choice::Save, Choice::Discard, Choice::Stay], 0)
    }

    /// Ask before a former version replaces the file.
    pub fn restore(&mut self, version: PathBuf, name: &str, when: &str, dirty: bool) -> Step {
        let unsaved = if dirty { "和未儲存的修改" } else { "" };
        let text = format!(
            "要把「{name}」還原為 {when} 的版本嗎？\n整個檔案會換成該版本的內容。目前的檔案{unsaved}會先保留到本機歷史，無法保留時就不會還原。"
        );
        self.after = None;
        self.version = version;
        self.ask(text, &[Choice::Restore, Choice::Stay], 1)
    }

    /// Show what no tab can tell any more once the program has ended.
    pub fn end(&mut self, messages: &[String]) -> Step {
        self.after = Some(After::Close);
        let text = format!("{}\n要結束 Stratapad 嗎？", messages.join("\n"));
        self.ask(text, &[Choice::End, Choice::Stay], 0)
    }

    /// The last messages may not be the last ones any more.
    pub fn withdraw(&mut self) {
        if self.choices.contains(&Choice::End) {
            self.after = None;
            self.choices.clear();
        }
    }

    pub fn answer(&mut self, choice: usize) -> Step {
        let Some(choice) = self.choices.get(choice).copied() else {
            return Step::Done;
        };
        self.choices.clear();
        let save = self.last.clone();
        match choice {
            Choice::Save => Step::Save(Save::default()),
            Choice::Retry => Step::Save(save),
            Choice::SaveUtf8 => Step::Save(Save { utf8: true, ..save }),
            Choice::Overwrite => Step::Save(Save {
                overwrite: true,
                ..save
            }),
            Choice::SaveAs => Step::SaveAs { utf8: save.utf8 },
            Choice::SaveAsUtf8 => Step::SaveAs { utf8: true },
            Choice::Discard => self.after.take().map_or(Step::Done, Step::Go),
            Choice::End => {
                self.after = None;
                Step::End
            }
            Choice::Restore => Step::Restore(std::mem::take(&mut self.version)),
            Choice::Stop => {
                self.after = None;
                Step::StopSaving
            }
            Choice::Stay => {
                self.after = None;
                Step::Done
            }
        }
    }

    /// Nothing waits any more, so neither does the question about leaving. What
    /// went wrong with a save still has to be answered.
    pub fn abandon(&mut self) {
        self.after = None;
        let leaving = [Choice::Discard, Choice::Stop, Choice::End];
        if self.choices.iter().any(|choice| leaving.contains(choice)) {
            self.choices.clear();
        }
    }

    pub fn saved(&mut self, ended: Ended, why: &str, document: &str, dirty: bool) -> Step {
        use Choice::*;
        self.choices.clear();
        let target = self.last.path.as_ref().and_then(|p| p.file_name());
        let target = target.map(|n| n.to_string_lossy().into_owned());
        let name = target.as_deref().unwrap_or(document);
        match ended {
            Ended::Saved => match self.after.take() {
                Some(after) => self.request(after, name, dirty, false),
                None => Step::Done,
            },
            // Someone may have asked to leave after stopping the save.
            Ended::Cancelled => match self.after.take() {
                Some(after) => self.request(after, document, dirty, false),
                None => Step::Done,
            },
            Ended::Changed => {
                let text = format!(
                    "「{name}」已由其他程式建立、變更或移除，所以沒有儲存。\n覆寫會失去那些變更。這裡的內容仍然保留。"
                );
                self.ask(text, &[SaveAs, Overwrite, Stay], 2)
            }
            Ended::Unencodable => {
                let text = format!("{why}\n檔案沒有變更，你的修改仍保留在這裡。");
                self.ask(text, &[SaveUtf8, SaveAsUtf8, Stay], 2)
            }
            Ended::Damaged => {
                let text = format!("{why}\n檔案沒有變更，你的修改仍保留在這裡。");
                self.ask(text, &[Stay], 0)
            }
            Ended::Failed => {
                let kept = if dirty {
                    "\n你的修改仍保留在這裡。"
                } else {
                    ""
                };
                let text = format!("無法儲存「{name}」。{why}{kept}");
                self.ask(text, &[Retry, SaveAs, Stay], 0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsaved_changes_are_never_left_without_an_answer() {
        let mut leave = Leave::default();
        let clean = leave.request(After::Close, "a", false, false);
        assert_eq!(clean, Step::Go(After::Close));
        let open = After::Reload("b".into());
        // Saving first, then going on.
        assert_eq!(leave.request(open.clone(), "a", true, false), Step::Ask);
        assert_eq!(leave.answer(0), Step::Save(Save::default()));
        // More was typed during the save.
        assert_eq!(leave.saved(Ended::Saved, "", "a", true), Step::Ask);
        assert_eq!(leave.answer(1), Step::Go(open.clone()));
        // Staying forgets the plan: a later save does not open the file.
        leave.request(open.clone(), "a", true, false);
        assert_eq!(leave.answer(2), Step::Done);
        assert_eq!(leave.saved(Ended::Saved, "", "a", false), Step::Done);
        // A save that is running decides on its own.
        assert_eq!(leave.request(open.clone(), "a", true, true), Step::Ask);
        assert_eq!(leave.saved(Ended::Saved, "", "a", false), Step::Go(open));
        assert!(!leave.asking());
    }

    #[test]
    fn a_failed_save_keeps_the_plan_and_offers_a_way_out() {
        let mut leave = Leave::default();
        for (ended, choice, step) in [
            (Ended::Failed, 0, Step::Save(Save::default())),
            (Ended::Failed, 1, Step::SaveAs { utf8: false }),
            (
                Ended::Changed,
                1,
                Step::Save(Save {
                    overwrite: true,
                    ..Save::default()
                }),
            ),
            (Ended::Unencodable, 1, Step::SaveAs { utf8: true }),
        ] {
            leave.request(After::Close, "a", true, false);
            assert_eq!(leave.answer(0), Step::Save(Save::default()));
            assert_eq!(leave.saved(ended, "why", "a", true), Step::Ask);
            assert_eq!(leave.answer(choice), step);
            let next = leave.saved(Ended::Saved, "", "a", false);
            assert_eq!(next, Step::Go(After::Close));
        }
        // Trying again keeps the chosen name and everything agreed to before.
        let copy = Save {
            path: Some("dir/copy.txt".into()),
            overwrite: true,
            ..Save::default()
        };
        let utf8 = Save {
            utf8: true,
            ..copy.clone()
        };
        leave.sending(&copy);
        leave.saved(Ended::Failed, "", "a", false);
        assert!(!leave.question.contains("修改"), "there are none");
        leave.saved(Ended::Failed, "", "a", true);
        assert!(leave.question.contains("copy.txt"));
        assert_eq!(leave.answer(0), Step::Save(copy.clone()));
        leave.saved(Ended::Unencodable, "", "a", true);
        assert_eq!(leave.answer(0), Step::Save(utf8.clone()));
        leave.sending(&utf8);
        leave.saved(Ended::Changed, "", "a", true);
        assert_eq!(leave.answer(1), Step::Save(utf8.clone()));
        leave.saved(Ended::Failed, "", "a", false);
        assert!(!leave.question.contains("修改"), "there are none");
        leave.saved(Ended::Failed, "", "a", true);
        assert_eq!(leave.answer(1), Step::SaveAs { utf8: true });
        // Another save starts over.
        leave.request(After::Close, "a", true, false);
        assert_eq!(leave.answer(0), Step::Save(Save::default()));
        // Nothing dangerous is one Enter away.
        leave.saved(Ended::Changed, "", "a", true);
        assert_eq!(leave.answer(leave.first), Step::Done);
        leave.request(After::Close, "a", true, true);
        assert_eq!(leave.answer(0), Step::StopSaving);
        assert_eq!(leave.saved(Ended::Cancelled, "", "a", true), Step::Done);
        // Leaving while a stopped save winds down still gets an answer.
        assert_eq!(leave.request(After::Close, "a", true, true), Step::Ask);
        assert_eq!(leave.saved(Ended::Cancelled, "", "a", true), Step::Ask);
        assert_eq!(leave.answer(1), Step::Go(After::Close));
        let old = leave.restore("v".into(), "a", "12:00", true);
        assert!(old == Step::Ask && leave.question.contains("未儲存的修改"));
        assert_eq!(leave.answer(leave.first), Step::Done);
        leave.restore("v".into(), "a", "12:00", false);
        assert_eq!(leave.answer(0), Step::Restore("v".into()));
        for code in 0..6 {
            assert_eq!(Ended::from_code(code) as i32, code);
        }
    }
}
