use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

use eframe::egui::Context;

/// Coalesces worker-to-UI wakeups. The first worker to see the flag clear
/// requests a repaint; later workers only set the flag until the UI has
/// drained its message queue and cleared it again.
#[derive(Clone)]
pub struct Wakeup {
    pending: Arc<AtomicBool>,
    ctx: Context,
}

impl Wakeup {
    pub fn new(ctx: &Context) -> Self {
        Self {
            pending: Arc::new(AtomicBool::new(false)),
            ctx: ctx.clone(),
        }
    }

    /// Called by a worker after making a result or completion available.
    pub fn notify(&self) {
        if !self.pending.swap(true, AtomicOrdering::AcqRel) {
            self.ctx.request_repaint();
        }
    }

    /// Called by the UI after observing an empty queue. The caller must
    /// re-check the queue afterwards to close the send/clear race.
    pub fn clear(&self) {
        self.pending.store(false, AtomicOrdering::Release);
    }
}
