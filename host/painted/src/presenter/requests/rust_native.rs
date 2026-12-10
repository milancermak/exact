//! Presenter wiring for host-pinned `rust.native` runtimes.
use super::*;

impl<D: DataSource> Presenter<D> {
    /// Configure the app's host-pinned `rust.native` runtime, started lazily
    /// after first pixel (`data_ready`) and preserved across `wasmi` OTA swaps.
    pub fn set_rust_native(&mut self, install: Option<crate::rust_native::Install>) {
        self.requests.rust_native.set_install(install);
    }

    pub(in crate::presenter) fn defer_or_take_rust_native(
        &mut self,
        request: exact_runner::RequestOut,
    ) -> Option<exact_runner::RequestOut> {
        if !request.request.is_rust_native() {
            return Some(request);
        }
        if let Some(r) = self.requests.rust_native.try_defer(request) {
            let dispatch = self.host.rust_native_work(&r.request);
            self.run_dispatch(r, dispatch);
        }
        None
    }

    /// Synchronize `rust.native` across host/runner replacement (`Presenter::replaced`):
    /// clears stale pre-first-pixel tickets before start, or immediately re-attaches
    /// an already-started runtime onto the new runner's `Native` slot.
    pub(in crate::presenter) fn rust_native_host_replaced(&mut self) {
        let live_slot = self.host.runner().native_slot();
        self.requests.rust_native.host_replaced(live_slot);
    }

    /// Lazily start `rust.native` after first pixel / `data_ready` and install
    /// or re-attach it onto the active runner's native slot (`modules_replaced`).
    pub(crate) fn install_rust_native(&mut self) {
        let live_slot = self.host.runner().native_slot();
        if self.requests.rust_native.is_started() {
            self.requests.rust_native.host_replaced(live_slot);
            return;
        }
        if !self.painted || self.host.data_pending() {
            return;
        }
        let agent = self.agent || std::env::var("EXACT_AGENT").as_deref() == Ok("1");
        let dirs = self.host.app_roots();
        let pending = self.requests.rust_native.activate(live_slot, agent, dirs);
        for r in pending {
            if self.host.runner().holds(r.ticket) {
                let dispatch = self.host.rust_native_work(&r.request);
                self.run_dispatch(r, dispatch);
            }
        }
    }
}

#[cfg(test)]
#[path = "rust_native_tests.rs"]
mod tests;
