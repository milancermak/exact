//! Host-side dispatch helper for host-pinned `rust.native` calls.

impl<D: exact_runner::DataSource> super::Host<D> {
    /// A host-pinned `rust.native` call's work: handed directly to
    /// [`exact_runner::Native::rust_handler`], off this thread.
    pub fn rust_native_work(&mut self, request: &exact_runner::Request) -> exact_runner::Dispatch {
        self.runner.rust_native_work(request)
    }
}
