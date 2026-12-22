//! What the Python server's models make of declarations, reproduced: the same `model_dump`,
//! the same definition hashes, the same refusals worded the same way. The fixture is made by
//! `tests/fixtures/generate_declarations.py` with the server's own models.

use rekuest_core::inputs::ImplementAgentInputModel;
use serde_json::Value;

fn cases() -> serde_json::Map<String, Value> {
    serde_json::from_str::<Value>(include_str!("fixtures/declarations.json"))
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
}

/// Parse and validate, as the server would.
fn validate(input: &Value) -> Result<ImplementAgentInputModel, String> {
    let mut model: ImplementAgentInputModel =
        serde_json::from_value(input.clone()).map_err(|e| format!("shape: {e}"))?;
    model.validate().map_err(|e| e.0)?;
    Ok(model)
}

#[test]
fn every_declaration_is_judged_as_python_judges_it() {
    let cases = cases();
    assert!(cases.len() >= 60, "the fixture lost cases");
    let mut failures = vec![];
    for (name, case) in &cases {
        let outcome = validate(&case["input"]);
        match (outcome, case.get("error")) {
            (Ok(model), None) => {
                let mut dump = serde_json::to_value(&model).unwrap();
                // Python never parses BSX (takt does): a blok it got as its source it dumps as
                // that, where takt holds the tree it parsed.
                if let (Some(ours), Some(theirs)) = (
                    dump.get_mut("bloks").and_then(Value::as_array_mut),
                    case["dump"].get("bloks").and_then(Value::as_array),
                ) {
                    for (ours, theirs) in ours.iter_mut().zip(theirs) {
                        if theirs["source"].is_string() {
                            ours["components"] = theirs["components"].clone();
                            ours["source"] = theirs["source"].clone();
                        }
                    }
                }
                if dump != case["dump"] {
                    failures.push(format!(
                        "{name}: model_dump differs\n  rust:   {dump}\n  python: {}",
                        case["dump"]
                    ));
                }
                let hashes: Vec<String> = model
                    .implementations
                    .iter()
                    .flatten()
                    .map(|i| i.definition.unique_hash())
                    .collect();
                let expected: Vec<String> = serde_json::from_value(case["hashes"].clone()).unwrap();
                if hashes != expected {
                    failures.push(format!(
                        "{name}: hashes differ\n  rust:   {hashes:?}\n  python: {expected:?}"
                    ));
                }
            }
            (Ok(_), Some(error)) => {
                failures.push(format!("{name}: accepted, Python refused with {error}"))
            }
            (Err(message), None) => {
                failures.push(format!("{name}: refused ({message}), Python accepted"))
            }
            (Err(message), Some(error)) => {
                // Our own validators word it as Python's value errors; pydantic's own shape
                // errors (an unknown field, a missing one) only need to be refused.
                let expected = error.as_str().unwrap();
                // A GraphQL syntax error's detail is the parser's own (graphql-core in Python,
                // graphql-parser here); the sentence around it is ours.
                const QUERY_PARSE: &str = "SEARCH widget query does not parse:";
                let same = if expected.starts_with(QUERY_PARSE) {
                    message.starts_with(QUERY_PARSE)
                } else {
                    message == expected
                };
                if case["error_type"] == "value_error" && !same {
                    failures.push(format!(
                        "{name}: refused differently\n  rust:   {message}\n  python: {error}"
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

/// Released clients still send `assign_policy` on every agent dependency; nothing reads it any
/// more, but their registrations must keep parsing.
#[test]
fn a_dependency_from_a_released_client_still_parses() {
    let dependency: rekuest_core::inputs::AgentDependencyInputModel = serde_json::from_value(
        serde_json::json!({"key": "stage", "optional": true, "assign_policy": "BALANCED"}),
    )
    .expect("the legacy field is ignored");
    assert_eq!(dependency.key, "stage");
}

/// A blok sent as its source alone is completed by the server: the context its `<Blok>` says,
/// and the `self` dependency its tree reads of the agent declaring it. Held to what the Python
/// SDK sends beside the same source (`app_declarations.json`, recorded from it).
#[test]
fn a_blok_sent_as_its_source_alone_comes_out_as_the_sdk_sends_it() {
    let apps: Value = serde_json::from_str(include_str!("fixtures/app_declarations.json")).unwrap();
    let sent = &apps["dataset_inspector"];
    let expected = validate(sent).unwrap();
    let mut bare = sent.clone();
    let blok = bare["bloks"][0].as_object_mut().unwrap();
    assert!(blok["dependencies"][0]["action_dependencies"].is_array());
    blok.remove("dependencies");
    blok.remove("context");
    assert_eq!(validate(&bare).unwrap().bloks, expected.bloks);
}

#[test]
fn a_blok_sent_as_its_source_reads_only_what_its_agent_declares() {
    let declaration = serde_json::json!({"bloks": [{"key": "panel", "vocab": 2,
        "source": "<Blok kind=\"agent\" context=\"panel\"><Text>{self.stage.x}</Text></Blok>"}]});
    let error = validate(&declaration).unwrap_err();
    assert!(error.contains("[deps.unknown_state]"), "{error}");
    assert!(error.contains("'stage'"), "{error}");
}

/// A local borrowing one of its agent's action arguments finds the `self` the server names: the
/// tree is checked with it, not before.
#[test]
fn a_blok_sent_as_its_source_borrows_its_own_actions_argument() {
    let declaration = serde_json::json!({
        "implementations": [{"interface": "set_exposure",
            "definition": {"key": "set_exposure", "name": "Set Exposure", "kind": "FUNCTION", "returns": [],
                "args": [{"key": "exposure_ms", "kind": "FLOAT", "nullable": false, "default": 50.0}]}}],
        "bloks": [{"key": "panel", "vocab": 2,
            "source": "<Blok kind=\"agent\" context=\"panel\"><local name=\"exposure\" like=\"self.set_exposure.exposure_ms\" /><Slider bind={exposure} /></Blok>"}]});
    let validated = validate(&declaration).unwrap();
    let blok = &validated.bloks.unwrap()[0];
    assert_eq!(blok.dependencies[0].key, "self");

    let error = validate(&serde_json::json!({"bloks": [{"key": "panel", "vocab": 2,
        "source": "<Blok kind=\"agent\" context=\"panel\"><local name=\"exposure\" like=\"self.set_exposure.exposure_ms\" /><Slider bind={exposure} /></Blok>"}]}))
    .unwrap_err();
    assert!(error.contains("[deps.unknown_action]"), "{error}");
}

/// A port's own blok is a field of its action's form: it is checked where it is mounted, against
/// its port, the action's arguments, and what the agent declares.
#[test]
fn a_port_blok_is_checked_on_the_port_it_is_the_widget_of() {
    let registering_as = |inner: &str, states: Value, stateful: bool| {
        let source = format!("<Blok kind=\"port\" context=\"panel\">{inner}</Blok>");
        validate(
            &serde_json::json!({"states": states, "implementations": [{"interface": "acquire",
            "definition": {"key": "acquire", "name": "Acquire", "kind": "FUNCTION", "returns": [], "stateful": stateful,
                "args": [{"key": "limit", "kind": "FLOAT"},
                         {"key": "exposure", "kind": "FLOAT", "widget": {"kind": "BLOK", "source": source}}]}}]}),
        )
    };
    let camera = serde_json::json!([{"interface": "Camera", "definition": {"name": "Camera",
        "ports": [{"key": "exposure", "kind": "FLOAT"}]}}]);
    let registering = |inner: &str, states: Value| registering_as(inner, states, true);

    // Reading the agent that runs it is a stateful action's: a stateless one runs anywhere.
    let error =
        registering_as("<Text>{self.Camera.exposure}</Text>", camera.clone(), false).unwrap_err();
    assert!(error.contains("not stateful"), "{error}");
    registering_as(
        "<Slider bind={port.value} max={args.limit} />",
        camera.clone(),
        false,
    )
    .unwrap();

    registering(
        "<Slider bind={port.value} max={args.limit} /><Button onClick={port.set(self.Camera.exposure)}>Now</Button>",
        camera.clone(),
    )
    .unwrap();
    for (inner, code) in [
        (
            "<Button onClick={self.acquire(exposure: 1)}>Go</Button>",
            "[calls.not_in_kind]",
        ),
        ("<Text>{args.gain}</Text>", "[args.unknown]"),
        ("<Slider bind={port.error} />", "[port.bind]"),
        ("<Text>{port.value.x}</Text>", "[path.unknown]"),
        ("<Text>{self.Stage.x}</Text>", "[deps.unknown_state]"),
    ] {
        let error = registering(inner, camera.clone()).unwrap_err();
        assert!(error.contains(code), "{inner}: {error}");
        assert!(error.contains("port 'exposure'"), "{error}");
    }
    let error = validate(
        &serde_json::json!({"implementations": [{"interface": "acquire",
        "definition": {"key": "acquire", "name": "Acquire", "kind": "FUNCTION", "returns": [],
            "args": [{"key": "exposure", "kind": "FLOAT", "widget": {"kind": "BLOK",
                "source": "<Blok kind=\"agent\" context=\"panel\"><Card /></Blok>"}}]}}]}),
    )
    .unwrap_err();
    assert!(
        error.contains("not a agent blok") || error.contains("not an agent blok"),
        "{error}"
    );
}

#[test]
fn a_state_cannot_contain_a_memory_structure() {
    use rekuest_core::inputs::StateImplementationInputModel;
    let state = |port: Value| -> StateImplementationInputModel {
        serde_json::from_value(serde_json::json!({
            "interface": "viewer", "definition": {"name": "viewer", "ports": [port]}
        }))
        .unwrap()
    };
    let frame = serde_json::json!({"key": "frame", "kind": "MEMORY_STRUCTURE", "identifier": "@x/frame", "nullable": false});
    let frames = serde_json::json!({"key": "frames", "kind": "LIST", "nullable": false, "children": [frame.clone()]});
    for port in [frame, frames] {
        let refused = state(port).validate().unwrap_err();
        assert!(refused.0.contains("memory structure"), "{refused:?}");
    }
}
