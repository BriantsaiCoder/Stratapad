//! Former versions for all documents of this window.
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::SystemTime,
};
use stratapad_core::Snapshot;
use stratapad_session::{History, Kept, Rules, Settings};

#[derive(Default)]
enum State {
    /// Measurements and tests leave no versions behind.
    #[default]
    Unused,
    /// The settings are not known, or there is no folder for the versions.
    Missing,
    Ready(History, Settings),
}

#[derive(Clone, Default)]
pub struct Shelf(Arc<Mutex<State>>);

impl Shelf {
    pub fn missing() -> Self {
        Self(Arc::new(Mutex::new(State::Missing)))
    }

    pub fn set(&self, history: History, settings: Settings) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = State::Ready(history, settings);
    }

    /// Run `keep` unless the reader turned the history off.
    fn with(
        &self,
        keep: impl FnOnce(&History, &Rules) -> io::Result<Kept>,
    ) -> io::Result<Option<Kept>> {
        let (history, rules) = match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            State::Unused => return Ok(None),
            State::Missing => return Err(io::Error::other("no folder for former versions")),
            State::Ready(_, settings) if !settings.history => return Ok(None),
            State::Ready(history, settings) => {
                let exclude = settings.exclude.clone();
                (history.clone(), Rules { exclude })
            }
        };
        keep(&history, &rules).map(Some)
    }

    /// Keep the file as it is on disk. None means that nothing should be kept.
    pub fn keep(&self, path: &Path) -> io::Result<Option<Kept>> {
        self.with(|history, rules| history.keep(path, rules))
    }

    pub fn keep_text(&self, path: &Path, text: &Snapshot) -> io::Result<Option<Kept>> {
        self.with(|history, rules| history.keep_text(path, text, rules))
    }

    /// Apply the limits without making anyone wait.
    pub fn tidy(&self) {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let State::Ready(history, _) = &*state {
            let history = history.clone();
            std::thread::spawn(move || {
                if let Err(e) = history.tidy(SystemTime::now()) {
                    tracing::warn!("cannot remove old versions: {e}");
                }
            });
        }
    }
}
