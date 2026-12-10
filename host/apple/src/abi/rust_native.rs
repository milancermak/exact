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

    /// Lazily start `rust.native` after `data_ready` / activation and install
    /// or re-attach it onto the active runner's native slot without overwriting
    /// Swift `ExactModule` (`Hosted.app`).
    pub(super) fn adopt_rust_native(&mut self) {
        if !self.data_ready_called {
            return;
        }
        let Some(host) = &mut self.host else {
            return;
        };
        if !host.data_activated() {
            return;
        }
        let live_slot = host.native_slot();
        let agent = std::env::var("EXACT_AGENT").as_deref() == Ok("1");
        let dirs = host.app_roots();
        self.rust_native.adopt(live_slot, agent, dirs);
        let pending = self.rust_native.take_pending();
        if let Some(x) = self.executor.as_deref() {
            for r in pending {
                if host.runner().holds(r.ticket) {
                    let dispatch = host.rust_native_work(&r.request);
                    Self::run_dispatch(host, x, &mut self.parked, r, dispatch);
                }
            }
        }
    }
}
