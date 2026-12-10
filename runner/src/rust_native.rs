//! Host-pinned Rust native runtimes (`rust.native` in `app.json`).
//!
//! A `rust.native` runtime stays linked into the host binary (for libraries
//! that cannot target `wasm32`, such as `iroh`, `tokio`, SSH tunnels, Unix
//! domain sockets, or hardware/transport crates) while `rust.data` can swap
//! independently over `wasmi` OTA. Calls arrive on `"exact-rust:"` with raw
//! arbitrary binary bytes (`Vec<u8>`) and never collide with Swift/Kotlin
//! `ExactModule` (`Hosted.app`) or JSON package bridges (`Hosted.packages`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Session context delivered lazily to [`RustNative::start`] after first pixel
/// (`data_ready`).
#[derive(Clone)]
pub struct NativeContext {
    /// The session's native announce slot. Background threads call
    /// `slot.changed(topic)` to wake `Store::observe_topic` observers across
    /// the live runner, including after `wasmi` OTA swaps.
    pub slot: crate::Native,
    /// Whether the session is running under `EXACT_AGENT=1`, so native runtimes
    /// can skip spawning real background daemons or opening live network sockets.
    pub agent: bool,
    /// `app:/data` root directory when app storage is configured.
    pub data_dir: Option<PathBuf>,
    /// `app:/cache` root directory when app storage is configured.
    pub cache_dir: Option<PathBuf>,
    /// `app:/tmp` root directory when app storage is configured.
    pub temporary_dir: Option<PathBuf>,
}

impl NativeContext {
    /// Construct a context from optional `[data, cache, temporary]` directories.
    pub fn new(slot: crate::Native, agent: bool, dirs: Option<[PathBuf; 3]>) -> Self {
        let (data_dir, cache_dir, temporary_dir) = match dirs {
            Some([data, cache, temporary]) => (Some(data), Some(cache), Some(temporary)),
            None => (None, None, None),
        };
        Self {
            slot,
            agent,
            data_dir,
            cache_dir,
            temporary_dir,
        }
    }
}

/// Host-pinned Rust native runtime entry trait.
pub trait RustNative: 'static {
    /// Start this host-pinned native runtime after first pixel (`data_ready`)
    /// and return its handler for [`crate::Request::rust_native`] payloads.
    fn start(self, context: NativeContext) -> crate::NativeHandler;
}

#[derive(Clone)]
enum InstallKind {
    Fn(fn(NativeContext) -> crate::NativeHandler),
    Shared(Arc<dyn Fn(NativeContext) -> crate::NativeHandler + Send + Sync>),
}

/// Host handle constructing and starting a declared `rust.native` runtime.
#[derive(Clone)]
pub struct RustNativeInstall(InstallKind);

impl RustNativeInstall {
    /// Build a zero-overhead installer from a plain start function pointer
    /// (usable in `const` expressions for generated host shells).
    pub const fn from_fn(start: fn(NativeContext) -> crate::NativeHandler) -> Self {
        Self(InstallKind::Fn(start))
    }

    /// Build an installer for `R` from a custom constructor closure.
    pub fn new<R: RustNative>(make: impl Fn() -> R + Send + Sync + 'static) -> Self {
        Self(InstallKind::Shared(Arc::new(move |context| {
            make().start(context)
        })))
    }

    /// Construct and start the `rust.native` runtime with `context`.
    pub fn start(&self, context: NativeContext) -> crate::NativeHandler {
        match &self.0 {
            InstallKind::Fn(start) => start(context),
            InstallKind::Shared(start) => start(context),
        }
    }
}

impl std::fmt::Debug for RustNativeInstall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RustNativeInstall").finish_non_exhaustive()
    }
}

/// Construct a [`RustNativeInstall`] for a `rust.native` expression at compile time.
#[macro_export]
macro_rules! rust_native {
    ($make:expr) => {
        $crate::RustNativeInstall::from_fn(|context| $crate::RustNative::start($make, context))
    };
}

/// Host session holder that starts [`RustNative`] lazily after first pixel and
/// re-attaches it across `wasmi` OTA swaps of the underlying [`crate::Runner`].
pub struct RustNativeSession {
    install: Option<RustNativeInstall>,
    active: Option<ActiveRustNative>,
    pending: Vec<crate::RequestOut>,
}

struct ActiveRustNative {
    slot: crate::Native,
    handler: crate::NativeHandler,
    target: Arc<Mutex<Option<crate::Native>>>,
}

impl Default for RustNativeSession {
    fn default() -> Self {
        Self::new(None)
    }
}

impl RustNativeSession {
    /// Create a session holder for `install` without starting it yet.
    pub const fn new(install: Option<RustNativeInstall>) -> Self {
        Self {
            install,
            active: None,
            pending: Vec::new(),
        }
    }

    /// Update the configured installer before activation.
    pub fn set_install(&mut self, install: Option<RustNativeInstall>) {
        if install.is_none() {
            self.pending.clear();
        }
        self.install = install;
    }

    /// Whether the underlying `rust.native` runtime has already started.
    pub fn is_started(&self) -> bool {
        self.active.is_some()
    }

    /// Park a pre-first-pixel `Request::rust_native` until [`Self::adopt`] starts
    /// the host-pinned runtime, when one is configured (`install.is_some()`).
    /// Returns `Some(request)` when ready to dispatch or when no runtime is configured.
    pub fn try_defer(&mut self, request: crate::RequestOut) -> Option<crate::RequestOut> {
        if self.install.is_some() && self.active.is_none() {
            self.pending.push(request);
            None
        } else {
            Some(request)
        }
    }

    /// Take all pre-first-pixel `Request::rust_native` items parked by [`Self::try_defer`].
    pub fn take_pending(&mut self) -> Vec<crate::RequestOut> {
        std::mem::take(&mut self.pending)
    }

    /// Lazily start on first post-pixel adoption and wire both incoming calls
    /// (`live_slot.host_rust(...)`) and outgoing `slot.changed(...)` topics to
    /// `live_slot`, preserving the live runtime across `wasmi` OTA swaps.
    pub fn adopt(&mut self, live_slot: crate::Native, agent: bool, dirs: Option<[PathBuf; 3]>) {
        let Some(install) = self.install.as_ref() else {
            return;
        };
        let active = self.active.get_or_insert_with(|| {
            let slot = crate::Native::default();
            let target = Arc::new(Mutex::new(None::<crate::Native>));
            let relay_target = target.clone();
            slot.on_changed(Some(Arc::new(move |topic| {
                let current = relay_target
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(live) = current {
                    live.changed(topic);
                }
            })));
            let context = NativeContext::new(slot.clone(), agent, dirs);
            let handler = install.start(context);
            ActiveRustNative {
                slot,
                handler,
                target,
            }
        });
        *active.target.lock().unwrap_or_else(|e| e.into_inner()) = Some(live_slot.clone());
        live_slot.host_rust(Some(active.handler.clone()));
    }
}

impl Drop for ActiveRustNative {
    fn drop(&mut self) {
        *self.target.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.slot.on_changed(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DataError, DataSource, Dispatch, FailureKind, HttpScheduling, Native, Outcome, Request,
        Runner, Work, RUST_NATIVE_URL,
    };
    use exact_plan::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubData;

    impl DataSource for StubData {
        fn query(&mut self, source: &str, _args: &[Value]) -> Result<Value, DataError> {
            Err(DataError::UnknownSource(source.into()))
        }
    }

    #[test]
    fn request_rust_native_invariants_and_refusals() {
        let bytes = vec![0xFF, 0x00, 0xA1, 0x80];
        let req = Request::rust_native(bytes.clone());
        assert_eq!(req.url, RUST_NATIVE_URL);
        assert!(req.is_rust_native());
        assert!(!req.is_native());
        assert!(!req.is_plain_http());
        assert!(!req.is_local_work());
        assert!(!req.is_ordered());
        assert!(!req.stream);
        assert_eq!(
            req.http,
            HttpScheduling::Independent {
                max_response_bytes: 1 << 20
            }
        );
        assert_eq!(req.body, bytes);

        let custom = Request::rust_native(vec![1, 2]).independent_http(4096);
        assert_eq!(
            custom.http,
            HttpScheduling::Independent {
                max_response_bytes: 4096
            }
        );

        assert!(!Request::rust_native(vec![]).held().is_held());
        assert!(Request::rust_native(vec![])
            .timeout(1000)
            .timeout_refusal()
            .is_some());
        assert!(Request {
            keepalive: true,
            ..Request::rust_native(vec![])
        }
        .keepalive_refusal()
        .is_some());
        assert!(Request::rust_native(vec![])
            .body_from("app:/a")
            .body_from_refusal()
            .is_some());
        assert!(Request::rust_native(vec![])
            .body_to("app:/b")
            .body_to_refusal()
            .is_some());
        assert!(Request::rust_native(vec![])
            .long_poll("c", "c")
            .long_poll_refusal()
            .is_some());
        assert!(Request::rust_native(vec![])
            .stream_open()
            .stream_open_refusal()
            .is_some());
        assert!(Request::rust_native(vec![])
            .prefetch()
            .prefetch_refusal()
            .is_some());
    }

    #[test]
    fn hosted_rust_coexists_with_hosted_app_and_bypasses_json_interceptors() {
        hosted_rust_coexists_inner();
    }

    fn hosted_rust_coexists_inner() {
        let cbor_like = vec![0xFF, 0x00, 0xA1, 0x80];
        let mut b = exact_plan::builder::PlanBuilder::new(exact_kernel::SCHEMA_DIGEST, 1);
        b.node(
            exact_kernel::NodeType::View as u8,
            None,
            None,
            0,
            &[],
            &[],
            None,
        );
        let mut runner = Runner::boot(
            b.finish().unwrap(),
            StubData,
            exact_kernel::Kernel::with_monospace(),
            Default::default(),
            "/",
        )
        .unwrap();
        let slot = runner.native_slot();

        let app_calls = Arc::new(AtomicUsize::new(0));
        let rust_calls = Arc::new(AtomicUsize::new(0));
        let app_hits = app_calls.clone();
        let rust_hits = rust_calls.clone();

        slot.host(Some(Arc::new(move |body, reply| {
            app_hits.fetch_add(1, Ordering::SeqCst);
            reply.send(Outcome::Response(crate::Response {
                status: 200,
                headers: Vec::new(),
                body,
            }));
        })));
        slot.host_rust(Some(Arc::new(move |body, reply| {
            rust_hits.fetch_add(1, Ordering::SeqCst);
            let mut echoed = vec![0xCA, 0xFE];
            echoed.extend_from_slice(&body);
            reply.send(Outcome::Response(crate::Response {
                status: 200,
                headers: Vec::new(),
                body: echoed,
            }));
        })));

        // Non-UTF-8 / CBOR-like payload AND JSON-looking payload both route ONLY to host_rust.
        let Dispatch::Run(Work::Later(work)) =
            runner.rust_native_work(&Request::rust_native(cbor_like.clone()))
        else {
            panic!("expected Work::Later");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        work(crate::Reply::new(move |o| {
            let _ = tx.send(o);
        }));
        assert_eq!(app_calls.load(Ordering::SeqCst), 0);
        assert_eq!(rust_calls.load(Ordering::SeqCst), 1);
        match rx.recv().expect("reply") {
            Outcome::Response(res) => {
                assert_eq!(res.status, 200);
                assert_eq!(res.body, vec![0xCA, 0xFE, 0xFF, 0x00, 0xA1, 0x80]);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // JSON payload resembling a module extension call must still bypass JSON interceptors.
        let json_like = br#"{"extension":"secret","send":"unlock","source":"foo"}"#.to_vec();
        let Dispatch::Run(Work::Later(work2)) =
            runner.rust_native_work(&Request::rust_native(json_like.clone()))
        else {
            panic!("expected Work::Later");
        };
        let (tx2, rx2) = std::sync::mpsc::channel();
        work2(crate::Reply::new(move |o| {
            let _ = tx2.send(o);
        }));
        assert_eq!(app_calls.load(Ordering::SeqCst), 0);
        assert_eq!(rust_calls.load(Ordering::SeqCst), 2);
        match rx2.recv().expect("reply") {
            Outcome::Response(res) => assert_eq!(&res.body[2..], json_like.as_slice()),
            other => panic!("unexpected outcome: {other:?}"),
        }

        // Calling Request::native still hits Hosted.app and never Hosted.rust.
        let Dispatch::Run(Work::Later(work3)) =
            runner.native_work(&Request::native(br#"{"op":"ping"}"#.to_vec()))
        else {
            panic!("expected Work::Later");
        };
        let (tx3, rx3) = std::sync::mpsc::channel();
        work3(crate::Reply::new(move |o| {
            let _ = tx3.send(o);
        }));
        assert!(matches!(rx3.recv().expect("reply"), Outcome::Response(_)));
        assert_eq!(app_calls.load(Ordering::SeqCst), 1);
        assert_eq!(rust_calls.load(Ordering::SeqCst), 2);

        // Clearing Hosted.app leaves Hosted.rust intact, and missing handler reports Unsupported.
        slot.host(None);
        assert!(slot.rust_handler().is_some());
        slot.host_rust(None);
        let Dispatch::Run(Work::Later(work4)) =
            runner.rust_native_work(&Request::rust_native(vec![1]))
        else {
            panic!("expected Work::Later");
        };
        let (tx4, rx4) = std::sync::mpsc::channel();
        work4(crate::Reply::new(move |o| {
            let _ = tx4.send(o);
        }));
        assert!(matches!(
            rx4.recv().expect("reply"),
            Outcome::Failed {
                kind: FailureKind::Unsupported,
                ..
            }
        ));
    }

    #[test]
    fn session_starts_lazily_and_retargets_slot_across_ota_swaps() {
        struct DemoRuntime;
        impl RustNative for DemoRuntime {
            fn start(self, ctx: NativeContext) -> crate::NativeHandler {
                assert!(ctx.agent);
                assert_eq!(ctx.data_dir.as_deref(), Some(std::path::Path::new("/d")));
                assert_eq!(ctx.cache_dir.as_deref(), Some(std::path::Path::new("/c")));
                assert_eq!(
                    ctx.temporary_dir.as_deref(),
                    Some(std::path::Path::new("/t"))
                );
                let announce_slot = ctx.slot.clone();
                Arc::new(move |body, reply| {
                    announce_slot.changed("status");
                    reply.send(Outcome::Response(crate::Response {
                        status: 200,
                        headers: Vec::new(),
                        body,
                    }));
                })
            }
        }

        let starts = Arc::new(AtomicUsize::new(0));
        let starts_in = starts.clone();
        let mut session = RustNativeSession::new(Some(RustNativeInstall::new(move || {
            starts_in.fetch_add(1, Ordering::SeqCst);
            DemoRuntime
        })));
        assert!(!session.is_started());
        assert_eq!(starts.load(Ordering::SeqCst), 0);

        let slot1 = Native::default();
        let topics1 = Arc::new(Mutex::new(Vec::<String>::new()));
        let t1 = topics1.clone();
        slot1.on_changed(Some(Arc::new(move |topic| {
            t1.lock().unwrap().push(topic.to_owned());
        })));

        session.adopt(
            slot1.clone(),
            true,
            Some([
                PathBuf::from("/d"),
                PathBuf::from("/c"),
                PathBuf::from("/t"),
            ]),
        );
        assert!(session.is_started());
        assert_eq!(starts.load(Ordering::SeqCst), 1);

        let h1 = slot1.rust_handler().expect("installed on generation 1");
        let (tx1, rx1) = std::sync::mpsc::channel();
        h1(
            vec![42],
            crate::Reply::new(move |o| {
                let _ = tx1.send(o);
            }),
        );
        let _ = rx1.recv().unwrap();
        assert_eq!(*topics1.lock().unwrap(), vec!["status".to_string()]);

        // Simulate OTA swap onto a new runner's Native slot: runtime is NOT restarted,
        // and slot.changed("status") now wakes generation 2.
        let slot2 = Native::default();
        let topics2 = Arc::new(Mutex::new(Vec::<String>::new()));
        let t2 = topics2.clone();
        slot2.on_changed(Some(Arc::new(move |topic| {
            t2.lock().unwrap().push(topic.to_owned());
        })));
        session.adopt(slot2.clone(), true, None);
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        let h2 = slot2.rust_handler().expect("installed on generation 2");
        let (tx2, rx2) = std::sync::mpsc::channel();
        h2(
            vec![43],
            crate::Reply::new(move |o| {
                let _ = tx2.send(o);
            }),
        );
        let _ = rx2.recv().unwrap();
        assert_eq!(topics1.lock().unwrap().len(), 1);
        assert_eq!(*topics2.lock().unwrap(), vec!["status".to_string()]);
    }
}
