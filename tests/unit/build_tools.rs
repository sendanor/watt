use super::*;

#[test]
fn build_tool_schemas_and_requests_agree() -> Result<()> {
    let calls = [
        (
            "build_submit",
            json!({"source":"src/-λ.watt","recipe":"build"}),
        ),
        ("build_status", json!({"job":"j"})),
        ("build_cancel", json!({"job":"j"})),
        ("build_result", json!({"job":"j"})),
        ("build_artifact_list", json!({"job":"j"})),
        ("build_artifact_get", json!({"job":"j","artifact":"stdout"})),
        (
            "build_artifact_pull",
            json!({"job":"j","artifact":"module.wasm","destination":"ok.wasm"}),
        ),
    ];
    let listed = tools();
    let tools = listed["tools"].as_array().unwrap();
    assert_eq!(tools.len(), calls.len());
    for (tool, (name, mut args)) in tools.iter().zip(calls) {
        assert_eq!(tool["name"], name);
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        let required = schema["required"].as_array().unwrap();
        assert_eq!(required.len(), args.as_object().unwrap().len());
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(
            properties.len(),
            required.len() + if name == "build_artifact_get" { 2 } else { 0 }
        );
        for key in required {
            let key = key.as_str().unwrap();
            assert_eq!(properties[key]["type"], "string");
            let mut invalid = args.clone();
            assert!(invalid.as_object_mut().unwrap().remove(key).is_some());
            assert!(request(name, invalid.clone()).is_err());
            invalid[key] = json!(17);
            assert!(request(name, invalid).is_err());
        }
        let valid = match request(name, args.clone())? {
            Request::Submit { recipe, entry } => {
                name == "build_submit" && recipe == Recipe::Build && entry == "src/-λ.watt"
            }
            Request::Status { job } => name == "build_status" && job == "j",
            Request::Cancel { job } => name == "build_cancel" && job == "j",
            Request::Result { job } => name == "build_result" && job == "j",
            Request::List { job } => name == "build_artifact_list" && job == "j",
            Request::Get {
                job,
                artifact,
                offset,
                length,
            } => {
                name == "build_artifact_get"
                    && job == "j"
                    && artifact == "stdout"
                    && offset == 0
                    && length == CHUNK_BYTES
            }
            Request::Pull {
                job,
                artifact,
                destination,
            } => {
                name == "build_artifact_pull"
                    && job == "j"
                    && artifact == "module.wasm"
                    && destination == "ok.wasm"
            }
        };
        assert!(valid, "{name}");
        args["op"] = json!("cancel");
        assert!(request(name, args).is_err());
    }
    assert_eq!(
        tools[0]["inputSchema"]["properties"]["recipe"]["enum"],
        json!(["build", "test"])
    );
    let chunk = &tools[5]["inputSchema"]["properties"];
    assert_eq!(chunk["offset"]["default"], 0);
    assert_eq!(chunk["length"]["default"], 65536);
    assert_eq!(chunk["length"]["maximum"], CHUNK_BYTES);
    assert!(
        matches!(request("build_submit",json!({"source":"-x.wat","recipe":"test"}))?,
        Request::Submit{recipe: Recipe::Test, entry} if entry == "-x.wat")
    );
    Ok(())
}

#[test]
fn saved_suite_is_a_test_only_entry_on_both_frontends() -> Result<()> {
    let listed = tools();
    let schema = &listed["tools"][0]["inputSchema"];
    let branches = schema["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 2);
    let component = r"[^./:\\\x00-\x1f\x7f-\x9f][^/:\\\x00-\x1f\x7f-\x9f]*";
    assert_eq!(
        branches[0],
        json!({"properties":{"source":{"pattern":format!(r"^({component}/)*{component}\.watt?$")}}})
    );
    assert_eq!(
        branches[1],
        json!({"properties":{"source":{"const":"suite.wasm"},"recipe":{"const":"test"}}})
    );
    let submit = |source: &str, recipe: &str| {
        request("build_submit", json!({"source": source, "recipe": recipe}))
    };
    for (source, recipe) in [
        ("suite.wasm", "test"),
        ("lib/a.watt", "test"),
        ("lib/a.wat", "build"),
    ] {
        let args = ["submit", "--recipe", recipe, "--source", source].map(str::to_owned);
        let cli = crate::build_jobs::frontend::command(&args)?.unwrap();
        assert_eq!(
            serde_json::to_value(cli)?,
            serde_json::to_value(submit(source, recipe)?)?
        );
    }
    assert!(submit("suite.wasm", "build").is_err());
    for source in [
        "./suite.wasm",
        "dir/suite.wasm",
        "Suite.wasm",
        "suiteXwasm",
        "target.wasm",
    ] {
        assert!(submit(source, "test").is_err(), "{source}");
    }
    assert!(request(
        "build_submit",
        json!({"source":"suite.wasm","recipe":"test","target":"target.wasm"})
    )
    .is_err());
    Ok(())
}

#[test]
fn build_tool_get_requires_unsigned_and_bounded_chunks() -> Result<()> {
    let get = |extra: Value| {
        let mut args = json!({"job":"j","artifact":"stderr"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        request("build_artifact_get", args)
    };
    assert!(matches!(
        get(json!({"offset":u64::MAX,"length":1}))?,
        Request::Get {
            offset: u64::MAX,
            length: 1,
            ..
        }
    ));
    assert!(matches!(
        get(json!({"length":65536}))?,
        Request::Get {
            offset: 0,
            length: 65536,
            ..
        }
    ));
    for value in [json!(-1), json!(1.5), json!(null), json!("1"), json!(true)] {
        assert!(get(json!({"offset":value})).is_err());
        assert!(get(json!({"length":value})).is_err());
    }
    for length in [0, 65537, u64::MAX] {
        assert!(get(json!({"length":length})).is_err());
    }
    Ok(())
}

#[test]
fn build_tools_cannot_select_host_settings_or_paths() {
    assert!(request("build_exec", json!({})).is_err());
    assert!(request("build_status", json!(["j"])).is_err());
    assert!(request("build_status", json!({"job":""})).is_err());
    assert!(request(
        "build_submit",
        json!({"source":"file.wat","recipe":"Build"})
    )
    .is_err());
    for key in [
        "root", "path", "project", "grants", "socket", "entry", "argv",
    ] {
        let mut args = json!({"source":"file.wat","recipe":"test"});
        args[key] = json!("x");
        assert!(request("build_submit", args).is_err());
    }
    for source in ["/x.wat", "src/../x.watt", "a//b.wat", "x.wasm", "a:\\x.wat"] {
        assert!(request("build_submit", json!({"source":source,"recipe":"build"})).is_err());
    }
    for destination in [".old", "sub/a", "..", "x\n", "C:\\out"] {
        assert!(request(
            "build_artifact_pull",
            json!({"job":"j","artifact":"stdout","destination":destination})
        )
        .is_err());
    }
}
