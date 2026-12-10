use super::*;
use exact_runner::{
    NativeContext, NativeHandler, Outcome, Response, RustNative, RustNativeInstall,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct DualSource {
    app_id: String,
    activated: Option<Arc<std::sync::atomic::AtomicBool>>,
    rust_replies: Arc<Mutex<Vec<Vec<u8>>>>,
    app_replies: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl DataSource for DualSource {
    fn app_id(&self) -> &str {
        &self.app_id
    }
    fn ready(&self) -> bool {
        self.activated
            .as_ref()
            .is_none_or(|flag| flag.load(Ordering::SeqCst))
    }
    fn activate(&mut self) -> Result<(), DataError> {
        if let Some(flag) = &self.activated {
            flag.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
    fn query(&mut self, name: &str, _: &[Value]) -> Result<Value, DataError> {
        Err(DataError::UnknownSource(name.into()))
    }
    fn answer(
        &mut self,
        store: &mut Store,
        source: &str,
        _: &[Value],
    ) -> Result<Answer, DataError> {
        match source {
            "rust_bin" => {
                store.observe_topic("rust-status");
                Ok(Answer::Later(exact_runner::Request::rust_native(vec![
                    0xFF, 0x00, 0xA1,
                ])))
            }
            "app_mod" => Ok(Answer::Later(exact_runner::Request::native(
                br#"{"op":"swift"}"#.to_vec(),
            ))),
            other => Err(DataError::UnknownSource(other.into())),
        }
    }
    fn parse(
        &mut self,
        store: &mut Store,
        source: &str,
        _: &[Value],
        outcome: Outcome,
    ) -> Result<Answer, DataError> {
        let Outcome::Response(res) = outcome else {
            return Err(DataError::Unavailable(format!("{outcome:?}")));
        };
        match source {
            "rust_bin" => {
                store.observe_topic("rust-status");
                self.rust_replies.lock().unwrap().push(res.body.clone());
                Ok(Answer::Now(Value::Number(res.body.len() as f64)))
            }
            "app_mod" => {
                self.app_replies.lock().unwrap().push(res.body.clone());
                Ok(Answer::Now(Value::Number(res.body.len() as f64)))
            }
            other => Err(DataError::UnknownSource(other.into())),
        }
    }
}

extern "C" fn mock_swift_later(
    _ctx: *mut std::ffi::c_void,
    body: *const u8,
    len: usize,
    reply: *mut std::ffi::c_void,
    _generation: u64,
) {
    crate::app_module::reply(reply, 200, body, len);
}

#[test]
fn apple_bridge_lazy_starts_rust_native_coexists_with_swift_module_and_survives_rebind() {
    let rust_replies = Arc::new(Mutex::new(Vec::new()));
    let app_replies = Arc::new(Mutex::new(Vec::new()));
    let starts = Arc::new(AtomicUsize::new(0));
    let slot_cell = Arc::new(Mutex::new(None::<exact_runner::Native>));

    struct AppleRuntime {
        slot_cell: Arc<Mutex<Option<exact_runner::Native>>>,
    }
    impl RustNative for AppleRuntime {
        fn start(self, ctx: NativeContext) -> NativeHandler {
            *self.slot_cell.lock().unwrap() = Some(ctx.slot);
            Arc::new(|mut body, reply| {
                body.push(0x77);
                reply.send(Outcome::Response(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                }));
            })
        }
    }

    let bytes = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  resource a = app_mod() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();

    let source = DualSource {
        app_id: "test.exact.apple.rustnative".into(),
        activated: Some(Arc::new(std::sync::atomic::AtomicBool::new(false))),
        rust_replies: rust_replies.clone(),
        app_replies: app_replies.clone(),
    };
    let mut bridge = Bridge::new();
    let starts_in = starts.clone();
    let slot_in = slot_cell.clone();
    bridge.set_rust_native(Some(RustNativeInstall::new(move || {
        starts_in.fetch_add(1, Ordering::SeqCst);
        AppleRuntime {
            slot_cell: slot_in.clone(),
        }
    })));
    // Install mock Swift ExactModule beside rust_native before boot.
    bridge.set_app_module(Some(mock_swift_later), None, std::ptr::null_mut());
    bridge.boot(&bytes, source, Hooks::none(), 390.0, 844.0);
    // Must stay lazy before data_ready.
    assert_eq!(starts.load(Ordering::SeqCst), 0);

    // Trigger data_ready: starts rust.native lazily AND adopts both slots without collision.
    bridge.data_ready();
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while rust_replies.lock().unwrap().is_empty() || app_replies.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for apple replies"
        );
        bridge.pump(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        rust_replies.lock().unwrap()[0],
        vec![0xFF, 0x00, 0xA1, 0x77]
    );
    assert_eq!(app_replies.lock().unwrap()[0], br#"{"op":"swift"}"#);

    // Re-adopting app module / extensions leaves rust.native running and Hosted.rust populated.
    bridge.bind_extensions(0);
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert!(bridge
        .host
        .as_ref()
        .unwrap()
        .native_slot()
        .rust_handler()
        .is_some());

    // Topic notification on ctx.slot wakes observer.
    slot_cell
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .changed("rust-status");
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while rust_replies.lock().unwrap().len() < 2 {
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for apple topic wakeup"
        );
        bridge.pump(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        rust_replies.lock().unwrap()[1],
        vec![0xFF, 0x00, 0xA1, 0x77]
    );
}

#[test]
fn apple_bridge_defers_boot_ready_rust_native_until_data_ready() {
    let rust_replies = Arc::new(Mutex::new(Vec::new()));
    let app_replies = Arc::new(Mutex::new(Vec::new()));
    let starts = Arc::new(AtomicUsize::new(0));

    struct BootRuntime;
    impl RustNative for BootRuntime {
        fn start(self, _ctx: NativeContext) -> NativeHandler {
            Arc::new(|mut body, reply| {
                body.push(0x55);
                reply.send(Outcome::Response(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                }));
            })
        }
    }

    let bytes = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();

    // activated = None => ready() == true at boot (compiled rust.data behavior).
    let source = DualSource {
        app_id: "test.exact.apple.bootready".into(),
        activated: None,
        rust_replies: rust_replies.clone(),
        app_replies,
    };
    let mut bridge = Bridge::new();
    let starts_in = starts.clone();
    bridge.set_rust_native(Some(RustNativeInstall::new(move || {
        starts_in.fetch_add(1, Ordering::SeqCst);
        BootRuntime
    })));
    bridge.boot(&bytes, source, Hooks::none(), 390.0, 844.0);
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    bridge.pump(0.0);
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    assert!(rust_replies.lock().unwrap().is_empty());

    bridge.data_ready();
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while rust_replies.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for parked apple boot reply"
        );
        bridge.pump(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        rust_replies.lock().unwrap()[0],
        vec![0xFF, 0x00, 0xA1, 0x55]
    );
}

#[test]
fn apple_bridge_commit_plan_before_and_after_data_ready_reattaches_without_unsupported() {
    let replies_1 = Arc::new(Mutex::new(Vec::new()));
    let replies_2 = Arc::new(Mutex::new(Vec::new()));
    let replies_3 = Arc::new(Mutex::new(Vec::new()));
    let starts = Arc::new(AtomicUsize::new(0));
    let slot_cell = Arc::new(Mutex::new(None::<exact_runner::Native>));

    struct CommitRuntime {
        slot_cell: Arc<Mutex<Option<exact_runner::Native>>>,
    }
    impl RustNative for CommitRuntime {
        fn start(self, ctx: NativeContext) -> NativeHandler {
            *self.slot_cell.lock().unwrap() = Some(ctx.slot);
            Arc::new(|mut body, reply| {
                body.push(0x66);
                reply.send(Outcome::Response(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                }));
            })
        }
    }

    let bytes = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();

    let mut bridge = Bridge::new();
    let starts_in = starts.clone();
    let slot_in = slot_cell.clone();
    bridge.set_rust_native(Some(RustNativeInstall::new(move || {
        starts_in.fetch_add(1, Ordering::SeqCst);
        CommitRuntime {
            slot_cell: slot_in.clone(),
        }
    })));

    // Boot 1: ready() == true parks ticket 1 before data_ready().
    bridge.boot(
        &bytes,
        DualSource {
            app_id: "test.exact.apple.commit".into(),
            activated: None,
            rust_replies: replies_1.clone(),
            app_replies: Arc::new(Mutex::new(Vec::new())),
        },
        Hooks::none(),
        390.0,
        844.0,
    );
    assert_eq!(starts.load(Ordering::SeqCst), 0);

    // Phase A: commit_plan() BEFORE data_ready() drops runner 1's stale parked ticket.
    bridge.input = bytes.clone();
    bridge.prepare_plan(
        bytes.len(),
        DualSource {
            app_id: "test.exact.apple.commit".into(),
            activated: None,
            rust_replies: replies_2.clone(),
            app_replies: Arc::new(Mutex::new(Vec::new())),
        },
        Hooks::none(),
        390.0,
        844.0,
    );
    bridge.commit_plan();
    assert_eq!(starts.load(Ordering::SeqCst), 0);

    bridge.data_ready();
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while replies_2.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pre-data-ready replacement reply"
        );
        bridge.pump(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(replies_1.lock().unwrap().is_empty());
    assert_eq!(replies_2.lock().unwrap()[0], vec![0xFF, 0x00, 0xA1, 0x66]);

    // Phase B: commit_plan() AFTER data_ready() with a new resource `r2` that has no carried answer.
    // Candidate host has data_activated() == false yet ready() == true; Started runtime must
    // re-attach immediately in replace_host without Unsupported or calling start() a second time.
    let bytes_v2 = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  resource r2 = rust_bin() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();
    bridge.input = bytes_v2.clone();
    bridge.prepare_plan(
        bytes_v2.len(),
        DualSource {
            app_id: "test.exact.apple.commit".into(),
            activated: None,
            rust_replies: replies_3.clone(),
            app_replies: Arc::new(Mutex::new(Vec::new())),
        },
        Hooks::none(),
        390.0,
        844.0,
    );
    bridge.commit_plan();
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while replies_3.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for post-data-ready commit_plan reply"
        );
        bridge.pump(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    let after_boot_count = replies_3.lock().unwrap().len();
    assert_eq!(replies_3.lock().unwrap()[0], vec![0xFF, 0x00, 0xA1, 0x66]);

    // Background slot.changed("rust-status") must wake runner 3, not a dropped runner.
    slot_cell
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .changed("rust-status");
    let deadline = Instant::now() + Duration::from_secs(5);
    while replies_3.lock().unwrap().len() <= after_boot_count {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for runner 3 topic wakeup"
        );
        bridge.pump(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert_eq!(
        replies_3.lock().unwrap()[after_boot_count],
        vec![0xFF, 0x00, 0xA1, 0x66]
    );
}

#[test]
fn apple_bridge_with_production_io_links_serves_rust_native_and_without_io_fails_closed() {
    let bytes = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();

    struct OkRuntime;
    impl RustNative for OkRuntime {
        fn start(self, _ctx: NativeContext) -> NativeHandler {
            Arc::new(|mut body, reply| {
                body.push(0x88);
                reply.send(Outcome::Response(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                }));
            })
        }
    }

    // Production Apple link set with only Capability::Io (no HTTP grants) serves rust.native.
    let replies = Arc::new(Mutex::new(Vec::new()));
    let mut bridge = Bridge::with_links(crate::link::Links::of(
        exact_runner::Uses::NONE.with(exact_runner::Capability::Io),
    ));
    bridge.set_rust_native(Some(RustNativeInstall::new(|| OkRuntime)));
    bridge.boot(
        &bytes,
        DualSource {
            app_id: "test.exact.apple.io".into(),
            activated: None,
            rust_replies: replies.clone(),
            app_replies: Arc::new(Mutex::new(Vec::new())),
        },
        Hooks::none(),
        390.0,
        844.0,
    );
    bridge.data_ready();
    let deadline = Instant::now() + Duration::from_secs(5);
    while replies.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for production Io link reply"
        );
        bridge.pump(0.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(replies.lock().unwrap()[0], vec![0xFF, 0x00, 0xA1, 0x88]);

    // Without Capability::Io, parked boot requests fail closed with UNLINKED_IO instead of hanging.
    let failed_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    struct FailTracker(Arc<Mutex<Vec<String>>>);
    impl DataSource for FailTracker {
        fn app_id(&self) -> &str {
            "test.exact.apple.noio"
        }
        fn query(&mut self, name: &str, _: &[Value]) -> Result<Value, DataError> {
            Err(DataError::UnknownSource(name.into()))
        }
        fn answer(&mut self, _: &mut Store, _: &str, _: &[Value]) -> Result<Answer, DataError> {
            Ok(Answer::Later(exact_runner::Request::rust_native(vec![1])))
        }
        fn parse(
            &mut self,
            _: &mut Store,
            _: &str,
            _: &[Value],
            outcome: Outcome,
        ) -> Result<Answer, DataError> {
            self.0.lock().unwrap().push(format!("{outcome:?}"));
            Ok(Answer::Now(Value::Number(0.0)))
        }
    }
    let mut unlinked = Bridge::with_links(crate::link::Links::of(exact_runner::Uses::NONE));
    unlinked.set_rust_native(Some(RustNativeInstall::new(|| OkRuntime)));
    unlinked.boot(
        &bytes,
        FailTracker(failed_seen.clone()),
        Hooks::none(),
        390.0,
        844.0,
    );
    unlinked.data_ready();
    unlinked.pump(0.0);
    let seen = failed_seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "parked request must settle fail-closed");
    assert!(
        seen[0].contains("Capability::Io") || seen[0].contains("no I/O"),
        "expected unlinked IO refusal, got {}",
        seen[0]
    );
}
