use super::*;
use exact_plan::builder::PlanBuilder;
use exact_plan::bytes::Writer;
use exact_plan::TypeKind;
use exact_runner::{
    Native, NativeContext, NativeHandler, Outcome, Reply, Response, RustNative, RustNativeInstall,
    RustNativeSession, RUST_NATIVE_URL,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct CompiledSource;

impl DataSource for CompiledSource {
    fn app_id(&self) -> &str {
        "test.rust_native"
    }
    fn query(&mut self, _: &str, _: &[Value]) -> Result<Value, DataError> {
        Ok(Value::Number(0.0))
    }
    fn answer(
        &mut self,
        store: &mut Store,
        _source: &str,
        _args: &[Value],
    ) -> Result<Answer, DataError> {
        store.observe_topic("status");
        Ok(Answer::Later(exact_runner::Request::rust_native(vec![
            0xFF, 0x00, 0xA1,
        ])))
    }
    fn parse(
        &mut self,
        store: &mut Store,
        _source: &str,
        _args: &[Value],
        outcome: Outcome,
    ) -> Result<Answer, DataError> {
        store.observe_topic("status");
        match outcome {
            Outcome::Response(res) => Ok(Answer::Now(Value::Number(res.body.len() as f64))),
            other => Err(DataError::Unavailable(format!("{other:?}"))),
        }
    }
}

fn test_plan() -> Vec<u8> {
    let mut b = PlanBuilder::new(0, 0);
    let num = b.primitive(TypeKind::Number);
    b.resource("ping", "ping", &[], num, None);
    let mut plan = b.finish().unwrap();
    plan.app_id = "test.rust_native".into();
    plan.encode()
}

fn encoded(op: u8, f: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut w = Writer::default();
    w.u32(abi::ABI);
    w.u8(op);
    f(&mut w);
    w.into_vec()
}

fn wasm_with_rust_native(raw_body: &[u8], parsed_num: f64) -> Vec<u8> {
    let metadata = encoded(0, |w| {
        w.string("test.rust_native");
        w.string("");
    });
    let unit = encoded(1, |w| {
        w.u8(0);
        Value::Unit.encode(w);
    });
    let answer = encoded(2, |w| {
        w.u8(0);
        w.u32(1);
        w.string("status");
        w.u32(0);
        w.u32(0);
        w.u32(0);
        w.u8(0);
        w.u32(0);
        w.u8(0);
        w.u32(0);
        w.u32(0);
        w.u8(0);
        w.string("");
        w.u8(6);
        w.u32(4096);
        w.u8(0);
        w.string("");
        w.string("POST");
        w.string(RUST_NATIVE_URL);
        w.u32(0);
        w.u32(raw_body.len() as u32);
        w.bytes(raw_body);
    });
    let parse = encoded(2, |w| {
        w.u8(0);
        w.u32(1);
        w.string("status");
        w.u32(0);
        w.u32(0);
        w.u32(0);
        w.u8(0);
        w.u32(0);
        w.u8(0);
        w.u32(0);
        w.u32(0);
        w.u8(0);
        w.string("");
        w.u8(0);
        Value::Number(parsed_num).encode(w);
    });
    let escape = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| format!("\\{b:02x}"))
            .collect::<String>()
    };
    wat::parse_str(format!(
        r#"(module
        (memory (export "memory") 1 2048)
        (global $out (mut i32) (i32.const 0))
        (global $len (mut i32) (i32.const 0))
        (data (i32.const 0) "{meta}")
        (data (i32.const 128) "{unit}")
        (data (i32.const 256) "{answer}")
        (data (i32.const 512) "{parse}")
        (func (export "exact_logic_abi") (result i32) i32.const {abi})
        (func (export "exact_logic_create") (result i32) i32.const 1)
        (func (export "exact_logic_destroy") (param i32))
        (func (export "exact_logic_alloc") (param i32) (result i32) i32.const 4096)
        (func (export "exact_logic_dealloc") (param i32 i32))
        (func (export "exact_logic_output") (param i32) (result i32) global.get $out)
        (func (export "exact_logic_output_len") (param i32) (result i32) global.get $len)
        (func (export "exact_logic_call") (param i32 i32 i32) (result i32)
          (local $op i32)
          (local.set $op (i32.load8_u (i32.add (local.get 1) (i32.const 4))))
          (if (i32.eq (local.get $op) (i32.const 0))
            (then (global.set $out (i32.const 0)) (global.set $len (i32.const {meta_len})) (return (i32.const 0))))
          (if (i32.le_u (local.get $op) (i32.const 2))
            (then (global.set $out (i32.const 128)) (global.set $len (i32.const {unit_len})) (return (i32.const 0))))
          (if (i32.eq (local.get $op) (i32.const 3))
            (then (global.set $out (i32.const 256)) (global.set $len (i32.const {answer_len})) (return (i32.const 0))))
          (global.set $out (i32.const 512))
          (global.set $len (i32.const {parse_len}))
          (i32.const 0)))"#,
        meta = escape(&metadata),
        unit = escape(&unit),
        answer = escape(&answer),
        parse = escape(&parse),
        meta_len = metadata.len(),
        unit_len = unit.len(),
        answer_len = answer.len(),
        parse_len = parse.len(),
        abi = abi::ABI,
    ))
    .unwrap()
}

fn receipt_for(plan_bytes: &[u8], module_bytes: &[u8]) -> String {
    let card = |file: &str, bytes: &[u8]| {
        json!({
            "file": file,
            "bytes": bytes.len(),
            "sha256": format!("{:x}", Sha256::digest(bytes)),
        })
    };
    json!({
        "version": 1,
        "kind": "rust",
        "abi": abi::ABI,
        "appId": "test.rust_native",
        "grants": "",
        "target": "wasm32-unknown-unknown",
        "executor": "wasm",
        "plan": card("app.plan", plan_bytes),
        "module": card("app.module.wasm", module_bytes),
    })
    .to_string()
}

fn call_rust_native_slot(slot: &Native, body: Vec<u8>) -> Outcome {
    let handler = slot.rust_handler().expect("rust handler installed");
    let (tx, rx) = std::sync::mpsc::channel();
    handler(
        body,
        Reply::new(move |o| {
            let _ = tx.send(o);
        }),
    );
    rx.recv().expect("rust handler reply")
}

#[test]
fn wasmi_ota_swap_round_trip_and_topic_wakeup() {
    struct SharedNative {
        slot_cell: Arc<Mutex<Option<Native>>>,
        rust_calls: Arc<AtomicUsize>,
    }
    impl RustNative for SharedNative {
        fn start(self, ctx: NativeContext) -> NativeHandler {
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

    let plan_bytes = test_plan();
    let slot_cell = Arc::new(Mutex::new(None));
    let rust_calls = Arc::new(AtomicUsize::new(0));
    let slot_cell_clone = slot_cell.clone();
    let rust_calls_clone = rust_calls.clone();
    let mut session = RustNativeSession::new(Some(RustNativeInstall::new(move || SharedNative {
        slot_cell: slot_cell_clone.clone(),
        rust_calls: rust_calls_clone.clone(),
    })));

    // Generation 1: compiled native DataSource + topic wakeup through slot.changed("status").
    let mut compiled = Swappable::wasm(CompiledSource);
    let slot1 = Native::default();
    let topics1 = Arc::new(Mutex::new(Vec::<String>::new()));
    let t1 = topics1.clone();
    slot1.on_changed(Some(Arc::new(move |topic| {
        t1.lock().unwrap().push(topic.to_owned());
    })));
    assert!(session.activate(slot1.clone(), false, None).is_empty());

    let mut store1 = Store::new("", []);
    let Answer::Later(req1) = compiled.answer(&mut store1, "ping", &[]).unwrap() else {
        panic!("expected Answer::Later");
    };
    assert!(req1.is_rust_native());
    assert_eq!(req1.body, vec![0xFF, 0x00, 0xA1]);
    assert!(store1.take_topics().contains(&"status".to_string()));
    let out1 = call_rust_native_slot(&slot1, req1.body);
    let Answer::Now(val1) = compiled.parse(&mut store1, "ping", &[], out1).unwrap() else {
        panic!("expected Answer::Now");
    };
    assert_eq!(val1, Value::Number(4.0));
    assert_eq!(rust_calls.load(Ordering::SeqCst), 1);

    slot_cell
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .changed("status");
    assert_eq!(*topics1.lock().unwrap(), vec!["status".to_string()]);

    // Generation 2: swap in wasmi OTA DataSource, re-adopt session without restarting runtime.
    let ota_payload = vec![0xDE, 0xAD, 0x00, 0xFF, 0xA1];
    let module_bytes = wasm_with_rust_native(&ota_payload, 77.0);
    let mut ota_source = Swappable::wasm(CompiledSource)
        .replacement(
            &plan_bytes,
            &receipt_for(&plan_bytes, &module_bytes),
            module_bytes,
        )
        .unwrap();
    ota_source.activate().unwrap();

    let slot2 = Native::default();
    let topics2 = Arc::new(Mutex::new(Vec::<String>::new()));
    let t2 = topics2.clone();
    slot2.on_changed(Some(Arc::new(move |topic| {
        t2.lock().unwrap().push(topic.to_owned());
    })));
    session.host_replaced(slot2.clone());

    let mut store2 = Store::new("", []);
    let Answer::Later(req2) = ota_source.answer(&mut store2, "ping", &[]).unwrap() else {
        panic!("expected Answer::Later from wasmi OTA");
    };
    assert!(req2.is_rust_native());
    assert_eq!(req2.url, RUST_NATIVE_URL);
    assert_eq!(req2.body, ota_payload);
    assert!(store2.take_topics().contains(&"status".to_string()));

    let out2 = call_rust_native_slot(&slot2, req2.body);
    let Answer::Now(val2) = ota_source.parse(&mut store2, "ping", &[], out2).unwrap() else {
        panic!("expected Answer::Now from wasmi OTA");
    };
    assert_eq!(val2, Value::Number(77.0));
    assert_eq!(rust_calls.load(Ordering::SeqCst), 2);

    // The same background handle from pre-OTA init now wakes generation 2, not generation 1.
    slot_cell
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .changed("status");
    assert_eq!(topics1.lock().unwrap().len(), 1);
    assert_eq!(*topics2.lock().unwrap(), vec!["status".to_string()]);
}
