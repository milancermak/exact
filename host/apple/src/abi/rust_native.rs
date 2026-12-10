//! Bridge wiring for host-pinned `rust.native` runtimes on Apple.
use super::*;

impl<D: DataSource> Bridge<D> {
    /// Configure the app's host-pinned `rust.native` runtime, initialized
    /// lazily after first pixel (`data_ready`) and preserved across OTA swaps.
    pub fn set_rust_native(&mut self, install: Option<crate::rust_native::Install>) {
        self.rust_native.set_install(install);
    }

    pub(super) fn rust_native_or_defer(
        h: &mut Host<D>,
        x: &dyn crate::executor::Io,
        parked: &mut std::collections::BTreeMap<u64, exact_runner::RequestOut>,
        rust_native: &mut exact_runner::RustNativeSession,
        r: exact_runner::RequestOut,
    ) -> Option<exact_runner::RequestOut> {
        if !r.request.is_rust_native() {
            return Some(r);
        }
        if let Some(r) = rust_native.try_defer(r) {
            let dispatch = h.rust_native_work(&r.request);
            Self::run_dispatch(h, x, parked, r, dispatch);
        }
        None
    }

    /// Synchronize `rust.native` across host replacement (`replace_host` / `commit_plan`):
    /// clears stale pre-first-pixel requests before start, or immediately re-attaches
    /// an already-running runtime onto the replacement runner's `Native` slot.
    pub(super) fn rust_native_host_replaced(&mut self) {
        if let Some(host) = &self.host {
            self.rust_native.host_replaced(host.native_slot());
        }
    }

    /// Lazily start `rust.native` after `data_ready` / activation and install
    /// or re-attach it onto the active runner's native slot without overwriting
    /// Swift `ExactModule` (`Hosted.app`).
    pub(super) fn adopt_rust_native(&mut self) {
        let Some(host) = &mut self.host else {
            return;
        };
        let live_slot = host.native_slot();
        if self.rust_native.is_started() {
            self.rust_native.host_replaced(live_slot);
            return;
        }
        if !self.data_ready_called || !host.data_activated() {
            return;
        }
        let agent = std::env::var("EXACT_AGENT").as_deref() == Ok("1");
        let dirs = host.app_roots();
        let pending = self.rust_native.activate(live_slot, agent, dirs);
        if let Some(x) = self.executor.as_deref() {
            for r in pending {
                if host.runner().holds(r.ticket) {
                    let dispatch = host.rust_native_work(&r.request);
                    Self::run_dispatch(host, x, &mut self.parked, r, dispatch);
                }
            }
        } else if !pending.is_empty() {
            for r in pending {
                if host.runner().holds(r.ticket) {
                    host.refuse_request(
                        r.ticket,
                        super::without_io::UNLINKED_IO,
                        r.request.is_ordered(),
                    );
                }
            }
            Self::wake_for_refusals(host, self.wake);
        }
    }
}
