use super::*;
use std::io::Cursor;

const START: &str = concat!(
    r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    "\n"
);

#[test]
fn build_frontends_route_the_same_request_and_never_raise_authority() -> Result<()> {
    let calls = [
        (
            "submit --recipe build --source app/main.watt",
            "build_submit",
            json!({"source":"app/main.watt","recipe":"build"}),
        ),
        (
            "submit --recipe test --source app/main.watt",
            "build_submit",
            json!({"source":"app/main.watt","recipe":"test"}),
        ),
        ("status --job id", "build_status", json!({"job":"id"})),
        ("result --job id", "build_result", json!({"job":"id"})),
        (
            "artifact list --job id",
            "build_artifact_list",
            json!({"job":"id"}),
        ),
        (
            "artifact get --artifact stdout --job id",
            "build_artifact_get",
            json!({"artifact":"stdout","job":"id"}),
        ),
        (
            "artifact get --job id --offset 13 --length 17 --artifact stdout",
            "build_artifact_get",
            json!({"artifact":"stdout","job":"id","offset":13,"length":17}),
        ),
        (
            "artifact pull --destination main.wasm --job id --artifact module.wasm",
            "build_artifact_pull",
            json!({"artifact":"module.wasm","job":"id","destination":"main.wasm"}),
        ),
        ("cancel --job id", "build_cancel", json!({"job":"id"})),
    ];
    let mut input = String::from(START);
    let mut expected = Vec::new();
    for (i, (cmd, tool, args)) in calls.iter().enumerate() {
        let words = cmd
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let request = command(&words)?.expect("job selector");
        let bytes = serde_json::to_vec(&request)?;
        expected.push(serde_json::to_value(serde_json::from_slice::<Request>(
            &bytes,
        )?)?);
        input.push_str(&format!("{}\n",json!({"id":i+1,"method":"tools/call","jsonrpc":"2.0","params":{"name":tool,"arguments":args,
            "_meta":{"root":"ignored","grants":["ignored"]}}})));
    }
    let mut sent = Vec::new();
    let mut output = Vec::new();
    stdio(Cursor::new(input), &mut output, 4096, |r| {
        let v = serde_json::to_value(r)?;
        sent.push(v.clone());
        Ok(json!({"accepted":v["op"]}))
    })?;
    assert_eq!(sent, expected);
    let results = output
        .as_slice()
        .lines()
        .map(|line| Ok(serde_json::from_str::<Value>(&line?)?))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(results.len(), calls.len() + 1);
    for (i, reply) in results[1..].iter().enumerate() {
        assert_eq!(reply["id"], i + 1);
        assert_eq!(
            reply["result"]["structuredContent"]["accepted"],
            expected[i]["op"]
        );
        assert_eq!(reply["result"]["isError"], false);
    }
    Ok(())
}

#[test]
fn build_mcp_message_bound_and_distinct_keys_apply_before_dispatch() -> Result<()> {
    let no_send = |_| -> Result<Value> { panic!("unexpected broker request") };
    let ping = r#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#;
    let mut output = Vec::new();
    stdio(
        Cursor::new(format!("{ping}\n")),
        &mut output,
        ping.len(),
        no_send,
    )?;
    assert_eq!(
        serde_json::from_slice::<Value>(&output)?["result"],
        json!({})
    );
    for message in [format!("{ping} \n{ping}\n"), ping.to_owned()] {
        output.clear();
        assert!(stdio(Cursor::new(message), &mut output, ping.len(), no_send).is_err());
        assert!(output.is_empty());
    }
    assert!(stdio(Cursor::new(""), Vec::new(), 0, no_send).is_err());
    let duplicate = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"build_cancel","arguments":{"job":"a","\u006aob":"b"}}}"#;
    let invalid = r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}"#;
    let input = format!("{START}{duplicate}\n{invalid}\n{ping}\n");
    stdio(Cursor::new(input), &mut output, 4096, no_send)?;
    let replies = output
        .as_slice()
        .lines()
        .map(|line| Ok(serde_json::from_str::<Value>(&line?)?))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(replies.len(), 4);
    for r in &replies[1..3] {
        assert_eq!(r["error"]["code"], -32700);
    }
    assert_eq!(replies[3]["result"], json!({}));
    Ok(())
}

#[test]
fn build_frontend_preserves_json_scalars_and_rejects_non_json_values() -> Result<()> {
    use serde::de::value::{BytesDeserializer, Error};
    let message = br#"{"id":-3,"arguments":[true,false,1.5,null,"x",7]}"#;
    let Unique(decoded) = serde_json::from_slice(message)?;
    assert_eq!(decoded, serde_json::from_slice::<Value>(message)?);
    let binary = BytesDeserializer::<Error>::new(b"not JSON");
    let Err(error) = Unique::deserialize(binary) else {
        panic!("binary input must not be interpreted as a JSON string")
    };
    assert!(error.to_string().contains("JSON without duplicate keys"));
    let invalid = ["artifact", "unknown", "--job", "id"].map(str::to_owned);
    assert_eq!(
        command(&invalid).err().unwrap().to_string(),
        "expected artifact list, get or pull"
    );
    Ok(())
}
