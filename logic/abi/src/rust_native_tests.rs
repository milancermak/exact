use super::*;

#[test]
fn rust_native_raw_binary_and_limit_round_trip_across_logic_abi() {
    struct BinarySource;
    impl DataSource for BinarySource {
        fn query(&mut self, _: &str, _: &[Value]) -> Result<Value, DataError> {
            unreachable!()
        }
        fn answer(
            &mut self,
            store: &mut Store,
            source: &str,
            _: &[Value],
        ) -> Result<Answer, DataError> {
            store.observe_topic("status");
            let req = match source {
                "custom" => {
                    Request::rust_native(vec![0xFF, 0x00, 0xA1, 0x80]).independent_http(4096)
                }
                _ => Request::rust_native(vec![0xFF, 0x00, 0xA1, 0x80]),
            };
            Ok(Answer::Later(req))
        }
        fn parse(
            &mut self,
            store: &mut Store,
            _: &str,
            _: &[Value],
            outcome: Outcome,
        ) -> Result<Answer, DataError> {
            store.observe_topic("status");
            match outcome {
                Outcome::Response(res) => {
                    assert_eq!(res.status, 200);
                    Ok(Answer::Now(Value::Number(res.body.len() as f64)))
                }
                other => Err(DataError::Unavailable(format!("{other:?}"))),
            }
        }
    }

    let mut module = Session::new(BinarySource);
    let mut store = Store::new("", []);
    for (source, expected_limit) in [("bin", 1 << 20), ("custom", 4096)] {
        module
            .dispatch(&call_request(None, &store, source, &[], None).unwrap())
            .unwrap();
        let Answer::Later(req) = call_reply(module.output(), &mut store).unwrap() else {
            panic!("expected Answer::Later");
        };
        assert!(req.is_rust_native());
        assert_eq!(req.url, exact_runner::RUST_NATIVE_URL);
        assert_eq!(req.body, vec![0xFF, 0x00, 0xA1, 0x80]);
        assert_eq!(
            req.http,
            HttpScheduling::Independent {
                max_response_bytes: expected_limit
            }
        );

        let reply_outcome = Outcome::Response(Response {
            status: 200,
            headers: Vec::new(),
            body: vec![0x80, 0xFF, 0x00],
        });
        module
            .dispatch(&call_request(None, &store, source, &[], Some(&reply_outcome)).unwrap())
            .unwrap();
        assert_eq!(
            call_reply(module.output(), &mut store).unwrap(),
            Answer::Now(Value::Number(3.0))
        );
    }
}
