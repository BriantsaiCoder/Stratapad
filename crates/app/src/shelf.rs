//! Former versions for all documents of this window.
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};
use stratapad_core::{SaveError, Snapshot};
use stratapad_session::{History, Kept, Rules, Settings, Store};

/// Nobody knows whether the reader wants former versions. This is no error of
/// the file that is saved.
#[derive(Debug)]
pub struct Unset(io::Error);

impl std::fmt::Display for Unset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the settings cannot be read: {}", self.0)
    }
}

impl std::error::Error for Unset {}

pub const UNSET: &str = "設定檔無法讀取，所以暫停保留舊版。請到「設定 → 資料與隱私」確認設定。";

#[derive(Default)]
enum State {
    /// Measurements and tests leave no versions behind.
    #[default]
    Unused,
    /// The settings are not known, or there is no folder for the versions.
    Missing,
    Ready(Store, Settings),
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    /// The rules of the last version, and what they were made from.
    rules: Mutex<(Vec<String>, Arc<Rules>)>,
}

#[derive(Clone, Default)]
pub struct Shelf(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shelf {
    pub fn missing() -> Self {
        let state = Mutex::new(State::Missing);
        Self(Arc::new(Inner {
            state,
            ..Inner::default()
        }))
    }

    pub fn set(&self, store: Store, settings: Settings) {
        *lock(&self.0.state) = State::Ready(store, settings);
    }

    /// Run `keep` unless the reader turned the history off.
    fn with<E: From<io::Error>>(
        &self,
        keep: impl FnOnce(&History, &Rules) -> Result<Kept, E>,
    ) -> Result<Option<Kept>, E> {
        let (store, settings) = match &*lock(&self.0.state) {
            State::Unused => return Ok(None),
            State::Missing => return Err(io::Error::other("no folder for former versions").into()),
            State::Ready(store, settings) => (store.clone(), settings.clone()),
        };
        if !settings.history {
            return Ok(None);
        }
        // Another window may have changed them since. Without knowing its wishes
        // nothing may be kept.
        let (saved, error) = store.settings();
        if let Some(e) = error {
            return Err(io::Error::other(Unset(e)).into());
        }
        let settings = settings.stricter(saved);
        if !settings.history {
            return Ok(None);
        }
        let rules = {
            let mut known = lock(&self.0.rules);
            if known.0 != settings.exclude {
                let rules = Rules::new(settings.exclude.clone());
                *known = (settings.exclude, Arc::new(rules));
            }
            known.1.clone()
        };
        keep(&store.history(), &rules).map(Some)
    }

    /// Keep the file as it is on disk. None means that nothing should be kept.
    pub fn keep(&self, path: &Path, encoding: &str) -> io::Result<Option<Kept>> {
        self.with(|history, rules| history.keep(path, rules, Some(encoding)))
    }

    pub fn keep_text(
        &self,
        path: &Path,
        text: &Snapshot,
        encoding: &str,
    ) -> Result<Option<Kept>, SaveError> {
        self.with(|history, rules| history.keep_text(path, text, rules, Some(encoding)))
    }

    /// Apply the limits without making anyone wait.
    pub fn tidy(&self) {
        if let State::Ready(store, _) = &*lock(&self.0.state) {
            let history = store.history();
            std::thread::spawn(move || {
                if let Err(e) = history.tidy(SystemTime::now()) {
                    tracing::warn!("cannot remove old versions: {e}");
                }
            });
        }
    }
}
