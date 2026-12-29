//! Asks plugins for views off the main thread and hops the answers back to it.
//! Every request carries a token; once the controller's counter moves past it
//! (new keystroke, hide, scope change, reload) its answer is dropped and its
//! refresh loop stops.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use barkley_core::{Dispatcher, Event, View, ViewRequest};
use dispatch2::DispatchQueue;

/// What produced a view, so it can be asked for again.
#[derive(Debug, Clone)]
pub enum Source {
    /// The search field, routed by keyword or to every plugin.
    Search(String),
    /// Input pinned to a plugin's keyword, in some of its modes.
    Pinned { keyword: String, modes: Vec<String>, text: String },
    /// Input that belongs to a plugin's scope.
    /// `files`: dropped files sent with a submit; `key`: the key of an `Event::Key`.
    Scoped { plugin: String, scope: String, event: Event, text: String, files: Vec<String>, key: Option<String> },
}

impl Source {
    /// The same request as a refresh (never repeats a submit).
    pub fn refresh(&self) -> Self {
        match self {
            Source::Search(_) | Source::Pinned { .. } => self.clone(),
            Source::Scoped { plugin, scope, text, .. } => Source::Scoped {
                plugin: plugin.clone(),
                scope: scope.clone(),
                event: Event::Refresh,
                text: text.clone(),
                files: Vec::new(),
                key: None,
            },
        }
    }
}

/// Fetch the view for `source` after `delay`, unless `token` went stale.
pub fn view(dispatcher: Arc<Dispatcher>, source: Source, current: Arc<AtomicU64>, token: u64, delay: Duration) {
    std::thread::spawn(move || {
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        // A send, key or take-back acts on the plugin's side, so it always
        // goes; only its answer is dropped once a newer request exists.
        let acts = matches!(&source, Source::Scoped { event, .. }
            if matches!(event, Event::Submit | Event::Key | Event::Recall));
        if !acts && current.load(Ordering::SeqCst) != token {
            return;
        }
        let view = match &source {
            Source::Search(text) => dispatcher.search(text),
            Source::Pinned { keyword, modes, text } => dispatcher.pinned(keyword, modes, text),
            Source::Scoped { plugin, scope, event, text, files, key } => {
                let req = ViewRequest {
                    query: text.clone(),
                    scope: Some(scope.clone()),
                    event: *event,
                    files: files.clone(),
                    key: key.clone(),
                    ..ViewRequest::default()
                };
                dispatcher.scoped(plugin, &req)
            }
        };
        // The plugin has already changed config.toml, even if you've moved on.
        if view.reload {
            DispatchQueue::main().exec_async(crate::controller::apply_config);
        }
        if current.load(Ordering::SeqCst) != token {
            return;
        }
        DispatchQueue::main().exec_async(move || crate::controller::view_ready(token, source, view));
    });
}

/// Upper bound on how fast a plugin can make the panel refresh.
pub const MIN_REFRESH: Duration = Duration::from_millis(50);

pub fn refresh_delay(view: &View) -> Option<Duration> {
    view.refresh_ms.map(|ms| Duration::from_millis(ms).max(MIN_REFRESH))
}
