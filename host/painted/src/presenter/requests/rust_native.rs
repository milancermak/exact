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

    /// Lazily start `rust.native` after first pixel / `data_ready` and install
    /// or re-attach it onto the active runner's native slot (`modules_replaced`).
    pub(crate) fn install_rust_native(&mut self) {
        if !self.painted || self.host.data_pending() {
            return;
        }
        let agent = self.agent || std::env::var("EXACT_AGENT").as_deref() == Ok("1");
        let live_slot = self.host.runner().native_slot();
        let dirs = self.host.app_roots();
        self.requests.rust_native.adopt(live_slot, agent, dirs);
        for r in self.requests.rust_native.take_pending() {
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
