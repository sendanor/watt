use super::*;

fn no_job(_: Request) -> Result<Value> {
    panic!("unexpected broker request")
}

fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":"r","method":method,"params":params})
}

fn notify(client: &mut Client, method: &str) {
    let msg = json!({"jsonrpc":"2.0","method":method});
    assert_eq!(client.handle(msg, no_job), None);
}

fn ready() -> Client {
    let mut client = Client::default();
    let init = rpc("initialize", json!({}));
    assert_eq!(
        client.handle(init, no_job).unwrap()["result"]["protocolVersion"],
        "2025-11-25"
    );
    notify(&mut client, "notifications/initialized");
    client
}

#[test]
fn build_rpc_negotiates_once_and_requires_the_ready_notification() {
    for version in ["2025-11-25", "2025-06-18", "2025-03-26", "other"] {
        let mut client = Client::default();
        let reply = |client: &mut Client, msg| client.handle(msg, no_job).unwrap();
        let init = rpc("initialize", json!({"protocolVersion":version}));
        let list = rpc("tools/list", json!({}));
        notify(&mut client, "notifications/initialized");
        assert_eq!(
            reply(&mut client, rpc("ping", json!({})))["result"],
            json!({})
        );
        assert_eq!(reply(&mut client, list.clone())["error"]["code"], -32002);
        let info = reply(&mut client, init.clone());
        let expected = if version == "other" {
            "2025-11-25"
        } else {
            version
        };
        assert_eq!(info["result"]["protocolVersion"], expected);
        assert_eq!(info["result"]["capabilities"], json!({"tools":{}}));
        assert_eq!(reply(&mut client, list.clone())["error"]["code"], -32002);
        let early = rpc(
            "tools/call",
            json!({"name":"build_cancel","arguments":{"job":"j"}}),
        );
        assert_eq!(reply(&mut client, early)["error"]["code"], -32002);
        notify(&mut client, "notifications/initialized");
        assert_eq!(reply(&mut client, list)["result"], tools::tools());
        assert_eq!(reply(&mut client, init)["error"]["code"], -32601);
    }
}

#[test]
fn build_rpc_only_explicit_calls_reach_the_broker() {
    let mut client = ready();
    let params =
        json!({"name":"build_cancel","arguments":{"job":"j"},"_meta":{"grants":"all","job":"x"}});
    for method in ["tools/call", "notifications/cancelled"] {
        let msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        assert_eq!(client.handle(msg, no_job), None);
    }
    let notification_as_call = rpc("notifications/cancelled", json!({"requestId":1}));
    assert_eq!(
        client.handle(notification_as_call, no_job).unwrap()["error"]["code"],
        -32601
    );
    let value = json!({"op":"cancel","job":"j","status":"Cancelled"});
    let call = rpc("tools/call", params);
    let response = client
        .handle(call.clone(), |req| {
            assert!(matches!(req, Request::Cancel { job } if job == "j"));
            Ok(value.clone())
        })
        .unwrap();
    assert_eq!(response["id"], "r");
    let result = &response["result"];
    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"], value);
    assert_eq!(result["content"][0]["text"], value.to_string());
    let uncertain = client
        .handle(call.clone(), |_| {
            Err(anyhow::anyhow!("private path").context(crate::build_jobs::Unconfirmed::Cancel))
        })
        .unwrap();
    assert_eq!(
        uncertain["result"],
        failed("Cancellation outcome uncertain. Host reservation release unconfirmed. Check job status.")
    );
    let denied = client
        .handle(call, |_| anyhow::bail!("private path"))
        .unwrap();
    assert_eq!(denied["result"]["isError"], true);
    assert!(!denied.to_string().contains("private path"));
    assert!(denied["result"].get("structuredContent").is_none());
    for params in [
        json!({}),
        json!({"name":"build_cancel"}),
        json!({"name":"unknown","arguments":{}}),
        json!({"name":"build_cancel","arguments":{"job":"j"},"root":"/"}),
        json!({"name":"build_cancel","arguments":{"job":"j","_meta":{"grant":true}}}),
    ] {
        let bad = client.handle(rpc("tools/call", params), no_job).unwrap();
        assert_eq!(bad["result"], failed("Invalid build tool or arguments."));
    }
}

#[test]
fn build_rpc_rejects_bad_envelopes_and_preserves_safe_ids() {
    let mut client = ready();
    for invalid in [
        json!([]),
        json!({"jsonrpc":"1.0","method":"ping"}),
        json!({"jsonrpc":"2.0","method":0}),
    ] {
        assert_eq!(
            client.handle(invalid, no_job),
            Some(error(&Value::Null, -32600, "Invalid request"))
        );
    }
    for id in [
        json!(null),
        json!(true),
        json!(2.5),
        json!(9007199254740992_u64),
    ] {
        let bad = json!({"jsonrpc":"2.0","id":id,"method":"ping"});
        assert_eq!(client.handle(bad, no_job).unwrap()["error"]["code"], -32600);
    }
    for id in [json!(0), json!(-9007199254740991_i64)] {
        let ping = json!({"jsonrpc":"2.0","id":id,"method":"ping"});
        assert_eq!(client.handle(ping, no_job).unwrap()["id"], id);
    }
    for params in [json!(null), json!({"_meta":123})] {
        let reply = client.handle(rpc("tools/call", params), no_job).unwrap();
        assert_eq!(reply["error"]["code"], -32602);
    }
}
