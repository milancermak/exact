use crate::app::{Config, Services};
use crate::presenter::{DataSource, PainterChoice, Presenter};
use exact_plan::Value;
use exact_runner::{
    Answer, DataError, NativeContext, NativeHandler, Outcome, Response, RustNative, Store,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct BinarySource {
    app_id: String,
    activated: Option<Arc<std::sync::atomic::AtomicBool>>,
    parsed: Arc<Mutex<Vec<Vec<u8>>>>,
    app_parsed: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl DataSource for BinarySource {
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
                br#"{"op":"ping"}"#.to_vec(),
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
                self.parsed.lock().unwrap().push(res.body.clone());
                Ok(Answer::Now(Value::Number(res.body.len() as f64)))
            }
            "app_mod" => {
                self.app_parsed.lock().unwrap().push(res.body.clone());
                Ok(Answer::Now(Value::Number(res.body.len() as f64)))
            }
            other => Err(DataError::UnknownSource(other.into())),
        }
    }
}

#[test]
fn presenter_lazy_starts_rust_native_coexists_with_hosted_app_and_survives_ota_swap() {
    let parsed = Arc::new(Mutex::new(Vec::new()));
    let app_parsed = Arc::new(Mutex::new(Vec::new()));
    let starts = Arc::new(AtomicUsize::new(0));
    let rust_calls = Arc::new(AtomicUsize::new(0));
    let app_calls = Arc::new(AtomicUsize::new(0));
    let seen_ctx = Arc::new(Mutex::new(None::<(bool, bool, bool, bool)>));
    let slot_cell = Arc::new(Mutex::new(None::<exact_runner::Native>));

    struct TestRuntime {
        seen_ctx: Arc<Mutex<Option<(bool, bool, bool, bool)>>>,
        slot_cell: Arc<Mutex<Option<exact_runner::Native>>>,
        rust_calls: Arc<AtomicUsize>,
    }
    impl RustNative for TestRuntime {
        fn start(self, ctx: NativeContext) -> NativeHandler {
            *self.seen_ctx.lock().unwrap() = Some((
                ctx.agent,
                ctx.data_dir.is_some(),
                ctx.cache_dir.is_some(),
                ctx.temporary_dir.is_some(),
            ));
            *self.slot_cell.lock().unwrap() = Some(ctx.slot);
            let rust_calls = self.rust_calls;
            Arc::new(move |mut body, reply| {
                rust_calls.fetch_add(1, Ordering::SeqCst);
                body.push(0x99);
                reply.send(Outcome::Response(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                }));
            })
        }
    }

    let source = BinarySource {
        app_id: "test.exact.painted.rustnative".into(),
        activated: Some(Arc::new(std::sync::atomic::AtomicBool::new(false))),
        parsed: parsed.clone(),
        app_parsed: app_parsed.clone(),
    };
    let plan = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  resource a = app_mod() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();

    let (mut p, error) = Presenter::boot_with(
        &plan,
        source,
        (300., 300.),
        1.,
        PathBuf::new(),
        PainterChoice::Cpu,
    )
    .unwrap();
    assert!(error.is_none(), "{error:?}");

    let starts_in = starts.clone();
    let seen_in = seen_ctx.clone();
    let slot_in = slot_cell.clone();
    let calls_in = rust_calls.clone();
    p.set_rust_native(Some(exact_runner::RustNativeInstall::new(move || {
        starts_in.fetch_add(1, Ordering::SeqCst);
        TestRuntime {
            seen_ctx: seen_in.clone(),
            slot_cell: slot_in.clone(),
            rust_calls: calls_in.clone(),
        }
    })));
    // Must stay lazy before first_pixel().
    assert_eq!(starts.load(Ordering::SeqCst), 0);

    // Coexist with Hosted.app (`ExactModule`) on the same runner.
    let app_hits = app_calls.clone();
    p.host()
        .runner()
        .native_slot()
        .host(Some(Arc::new(move |body, reply| {
            app_hits.fetch_add(1, Ordering::SeqCst);
            reply.send(Outcome::Response(Response {
                status: 200,
                headers: Vec::new(),
                body,
            }));
        })));

    let _ = p.frame();
    p.first_pixel();
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert!(seen_ctx.lock().unwrap().is_some());

    let deadline = Instant::now() + Duration::from_secs(5);
    while parsed.lock().unwrap().len() < 1 || app_parsed.lock().unwrap().len() < 1 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for initial settlements"
        );
        p.pump(p.host().now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(parsed.lock().unwrap()[0], vec![0xFF, 0x00, 0xA1, 0x99]);
    assert_eq!(app_parsed.lock().unwrap()[0], br#"{"op":"ping"}"#);
    assert_eq!(rust_calls.load(Ordering::SeqCst), 1);
    assert_eq!(app_calls.load(Ordering::SeqCst), 1);

    // Simulate an OTA runner replacement calling `modules_replaced()`:
    // install_shell_handlers + re-attaching rust_native keeps the same runtime (starts == 1),
    // leaves Hosted.app untouched, and routes slot.changed("rust-status") to the new runner.
    p.install_shell_handlers();
    p.modules_replaced();
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert!(p.host().runner().native_slot().rust_handler().is_some());

    slot_cell
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .changed("rust-status");
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while parsed.lock().unwrap().len() < 2 {
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for topic refresh"
        );
        p.pump(p.host().now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(parsed.lock().unwrap()[1], vec![0xFF, 0x00, 0xA1, 0x99]);
    assert_eq!(rust_calls.load(Ordering::SeqCst), 2);
}

thread_local! {
    static BOOT_READY_PARSED: std::cell::RefCell<Arc<Mutex<Vec<Vec<u8>>>>> =
        std::cell::RefCell::new(Arc::new(Mutex::new(Vec::new())));
}

struct BootReadySource {
    parsed: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Default for BootReadySource {
    fn default() -> Self {
        Self {
            parsed: BOOT_READY_PARSED.with(|cell| cell.borrow().clone()),
        }
    }
}

impl DataSource for BootReadySource {
    fn app_id(&self) -> &str {
        "com.exact.app"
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
                    0xCA, 0xFE, 0x00, 0xFF,
                ])))
            }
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
                self.parsed.lock().unwrap().push(res.body.clone());
                Ok(Answer::Now(Value::Number(res.body.len() as f64)))
            }
            other => Err(DataError::UnknownSource(other.into())),
        }
    }
}

#[test]
fn presenter_defers_boot_ready_rust_native_until_first_pixel() {
    let parsed = Arc::new(Mutex::new(Vec::new()));
    BOOT_READY_PARSED.with(|cell| *cell.borrow_mut() = parsed.clone());
    let starts = Arc::new(AtomicUsize::new(0));
    let starts_in = starts.clone();

    struct BootRuntime;
    impl RustNative for BootRuntime {
        fn start(self, _ctx: NativeContext) -> NativeHandler {
            Arc::new(|mut body, reply| {
                body.push(0x42);
                reply.send(Outcome::Response(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                }));
            })
        }
    }

    let plan = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();
    let static_plan: &'static [u8] = Box::leak(plan.into_boxed_slice());
    let mut cfg = Config::from_env_static(static_plan, "{}", Services::default());
    cfg.rust_native = Some(exact_runner::RustNativeInstall::new(move || {
        starts_in.fetch_add(1, Ordering::SeqCst);
        BootRuntime
    }));

    let (mut p, error) = crate::app::boot_presenter_with_painter::<BootReadySource>(
        &mut cfg,
        (300., 300.),
        crate::presenter::PainterBoot::selected(PainterChoice::Cpu),
    )
    .unwrap();
    assert!(error.is_none(), "{error:?}");
    // Even though BootReadySource::ready() == true emitted Request::rust_native at boot,
    // runtime must stay unstarted before first_pixel() and request must stay parked without failing.
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    let _ = p.pump(p.host().now());
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    assert!(parsed.lock().unwrap().is_empty());

    let _ = p.frame();
    p.first_pixel();
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while parsed.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for parked boot rust.native reply"
        );
        p.pump(p.host().now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        parsed.lock().unwrap()[0],
        vec![0xCA, 0xFE, 0x00, 0xFF, 0x42]
    );
}

#[test]
fn presenter_reload_before_and_after_first_pixel_keeps_single_runtime_and_drops_stale_tickets() {
    let parsed_1 = Arc::new(Mutex::new(Vec::new()));
    let parsed_2 = Arc::new(Mutex::new(Vec::new()));
    let parsed_3 = Arc::new(Mutex::new(Vec::new()));
    BOOT_READY_PARSED.with(|cell| *cell.borrow_mut() = parsed_1.clone());
    let starts = Arc::new(AtomicUsize::new(0));
    let slot_cell = Arc::new(Mutex::new(None::<exact_runner::Native>));

    struct ReloadRuntime {
        slot_cell: Arc<Mutex<Option<exact_runner::Native>>>,
    }
    impl RustNative for ReloadRuntime {
        fn start(self, ctx: NativeContext) -> NativeHandler {
            *self.slot_cell.lock().unwrap() = Some(ctx.slot);
            Arc::new(|mut body, reply| {
                body.push(0x42);
                reply.send(Outcome::Response(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                }));
            })
        }
    }

    let plan = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();
    let static_plan: &'static [u8] = Box::leak(plan.clone().into_boxed_slice());
    let mut cfg = Config::from_env_static(static_plan, "{}", Services::default());
    let starts_in = starts.clone();
    let slot_in = slot_cell.clone();
    cfg.rust_native = Some(exact_runner::RustNativeInstall::new(move || {
        starts_in.fetch_add(1, Ordering::SeqCst);
        ReloadRuntime {
            slot_cell: slot_in.clone(),
        }
    }));

    let (mut p, error) = crate::app::boot_presenter_with_painter::<BootReadySource>(
        &mut cfg,
        (300., 300.),
        crate::presenter::PainterBoot::selected(PainterChoice::Cpu),
    )
    .unwrap();
    assert!(error.is_none(), "{error:?}");
    assert_eq!(starts.load(Ordering::SeqCst), 0);

    // Phase A: replace host BEFORE first_pixel(). Stale parked ticket 1 from runner 1 must be
    // discarded so runner 2's fresh ticket 1 does not collide.
    let res = p
        .reload_module(
            &plan,
            BootReadySource {
                parsed: parsed_2.clone(),
            },
            None,
            true,
        )
        .unwrap();
    assert_eq!(res, crate::presenter::ReloadResult::Applied(None));
    assert_eq!(starts.load(Ordering::SeqCst), 0);

    let _ = p.frame();
    p.first_pixel();
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while parsed_2.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pre-first-pixel replacement reply"
        );
        p.pump(p.host().now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(parsed_1.lock().unwrap().is_empty());
    assert_eq!(
        parsed_2.lock().unwrap()[0],
        vec![0xCA, 0xFE, 0x00, 0xFF, 0x42]
    );

    // Phase B: replace host AFTER first_pixel(), simulating new_session resetting `painted = false`
    // and introducing a new boot-ready resource `r2` that has no carried answer.
    // Existing runtime must immediately re-attach to runner 3 without Unsupported or restart,
    // and ctx.slot.changed("rust-status") must wake runner 3.
    let plan_v2 = contract::compile(
        "component App\n  resource r = rust_bin() as shape number\n  resource r2 = rust_bin() as shape number\n  view\n    text \"x\"\n",
    )
    .unwrap()
    .encode();
    p.painted = false;
    let res = p
        .reload_module(
            &plan_v2,
            BootReadySource {
                parsed: parsed_3.clone(),
            },
            None,
            true,
        )
        .unwrap();
    assert_eq!(res, crate::presenter::ReloadResult::Applied(None));
    assert_eq!(starts.load(Ordering::SeqCst), 1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while parsed_3.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for post-first-pixel replacement reply"
        );
        p.pump(p.host().now());
        std::thread::sleep(Duration::from_millis(5));
    }
    let after_boot_count = parsed_3.lock().unwrap().len();
    assert_eq!(
        parsed_3.lock().unwrap()[0],
        vec![0xCA, 0xFE, 0x00, 0xFF, 0x42]
    );

    slot_cell
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .changed("rust-status");
    let deadline = Instant::now() + Duration::from_secs(5);
    while parsed_3.lock().unwrap().len() <= after_boot_count {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for replacement runner topic refresh"
        );
        p.pump(p.host().now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert_eq!(
        parsed_3.lock().unwrap()[after_boot_count],
        vec![0xCA, 0xFE, 0x00, 0xFF, 0x42]
    );
}
