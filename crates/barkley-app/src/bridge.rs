//! Runs a query off the main thread and hops the results back to it.
//! Each query gets a generation id; results for older generations are dropped.
//! Chat requests work the same way, with their own counter.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use barkley_core::{ChatRequest, Dispatcher, Plugin};
use dispatch2::DispatchQueue;

pub fn search(dispatcher: Arc<Dispatcher>, text: String) {
    let generation = dispatcher.next_generation();
    std::thread::spawn(move || {
        if !dispatcher.is_current(generation) {
            return;
        }
        let items = dispatcher.search(&text);
        DispatchQueue::main().exec_async(move || {
            crate::controller::results_ready(&dispatcher, generation, items);
        });
    });
}

/// Send `req` to a chat plugin off the main thread, then keep polling while
/// the reply is being written. Each state goes to the main thread tagged with
/// `token`; the loop stops once `current` moves past it (new message, chat left).
pub fn chat(plugin: Arc<dyn Plugin>, req: ChatRequest, current: Arc<AtomicU64>, token: u64) {
    std::thread::spawn(move || {
        let mut session = req.session.clone();
        let mut next = Some(req);
        while current.load(Ordering::SeqCst) == token {
            let req = next.take().unwrap_or_else(|| ChatRequest { session: session.clone(), send: None });
            let result = plugin.chat(req);
            let busy = matches!(&result, Ok(s) if s.busy && s.error.is_none());
            if let Ok(s) = &result {
                session = Some(s.session.clone());
            }
            DispatchQueue::main().exec_async(move || crate::controller::chat_ready(token, result));
            if !busy {
                return;
            }
            std::thread::sleep(POLL);
        }
    });
}

/// How often a busy chat is polled; also how smooth streaming looks.
const POLL: Duration = Duration::from_millis(120);
