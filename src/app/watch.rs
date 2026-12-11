//! File watching with the `notify` crate (inotify on Linux), started after the first frame.
//! Watches the open files' parent directories (so atomic-rename saves by other programs
//! are seen) and the config file. Events are debounced by the app (timer::WATCH).
//! Owned by the `shell` builder.
// SKELETON: remove this allow once implemented.
#![allow(dead_code, unused_variables)]

use crate::api::Waker;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Watcher {
    inner: Option<notify::RecommendedWatcher>,
}

impl Watcher {
    /// None-backed watcher if notify fails (logged once); never panics.
    pub fn new(waker: Arc<dyn Waker>) -> Watcher {
        todo!()
    }
    pub fn watch(&mut self, file: &Path) {
        todo!()
    }
    pub fn unwatch(&mut self, file: &Path) {
        todo!()
    }
    /// Watched files that changed since the last call (deduplicated).
    pub fn poll(&mut self) -> Vec<PathBuf> {
        todo!()
    }
}
