//! takt parses BSX v2 into exactly the tree arkitekt-spec's parser makes, refuses what it
//! refuses (same code, line and column, in code points), and its checker finds what the spec
//! says the language alone finds: the server reads no catalog, so it is held to each checked
//! case's `language` (its codes and its `<local>` declarations resolved, by node id, with no
//! catalog read), mounted as the case's `mount` says. The corpus is written by the spec
//! (`arkitekt_spec.blok.corpus`, see `tests/fixtures/generate_bsx.py`).

use rekuest_core::blok::check::bound_scope;
use rekuest_core::blok::infer::{resolve_locals, ArgPorts};
use rekuest_core::blok::{check_blok_tree, BlokScope};
use rekuest_core::bsx::{parse_bsx, parse_bsx_default, MAX_SOURCE_BYTES};
use rekuest_core::inputs::{
    AgentDependencyInputModel, BlokLocalInputModel, ComponentNodeInputModel,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The spec dumps without the fields it does not set (`exclude_none`); so is the tree compared.
fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, without_nulls(v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nulls).collect()),
        other => other,
    }
}

fn corpus() -> Value {
    serde_json::from_str(include_str!("fixtures/bsx_v2.json")).expect("the corpus is JSON")
}

fn cases() -> Vec<Value> {
    corpus()["cases"].as_array().expect("cases").clone()
}

fn typed<T: DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{e}: {value}"))
}

fn tree_json(tree: &ComponentNodeInputModel) -> Value {
    without_nulls(serde_json::to_value(tree).expect("a tree serializes"))
}

#[test]
fn every_source_parses_as_the_spec_parses_it() {
    let mut differences = vec![];
    let mut count = 0;
    for case in cases().iter().filter(|c| c.get("tree").is_some()) {
        count += 1;
        let source = case["source"].as_str().expect("a source");
        match parse_bsx_default(source) {
            Ok(tree) if tree_json(&tree) == case["tree"] => {}
            Ok(tree) => differences.push(format!(
                "{}: {source:?}\n  takt: {}\n  spec: {}",
                case["name"],
                tree_json(&tree),
                case["tree"]
            )),
            Err(error) => differences.push(format!(
                "{}: {source:?}\n  takt refused: {error}",
                case["name"]
            )),
        }
    }
    assert!(count > 100, "the corpus has its parsed and checked cases");
    assert!(
        differences.is_empty(),
        "{} of {count} cases differ:\n{}",
        differences.len(),
        differences.join("\n")
    );
}

#[test]
fn every_refused_source_is_refused_with_the_spec_code_and_place() {
    let mut differences = vec![];
    let mut count = 0;
    for case in cases().iter().filter(|c| c.get("error").is_some()) {
        count += 1;
        let source = case["source"].as_str().expect("a source");
        let expected = &case["error"];
        match parse_bsx_default(source) {
            Ok(tree) => differences.push(format!(
                "{}: {source:?} parsed: {}",
                case["name"],
                tree_json(&tree)
            )),
            Err(error) => {
                let got = serde_json::json!({"code": error.code, "line": error.line, "column": error.column});
                if &got != expected {
                    differences.push(format!(
                        "{}: {source:?}\n  takt: {got} ({error})\n  spec: {expected}",
                        case["name"]
                    ));
                }
            }
        }
    }
    assert!(count >= 50, "the corpus has its refused cases");
    assert!(
        differences.is_empty(),
        "{} of {count} cases differ:\n{}",
        differences.len(),
        differences.join("\n")
    );
}

/// Where a checked case is mounted: the kinds the mount takes, its dependencies (null: mounted
/// nowhere) and its args.
fn mount_of(mount: &Value) -> BlokScope {
    let kinds: Vec<String> = typed(&mount["kinds"]);
    BlokScope {
        kinds,
        dependencies: mount["dependencies"].as_array().map(|dependencies| {
            dependencies
                .iter()
                .map(typed::<AgentDependencyInputModel>)
                .collect()
        }),
        args: mount["args"].as_array().map(|args| {
            args.iter()
                .map(|a| a.as_str().expect("an arg key").to_owned())
                .collect()
        }),
        port: mount
            .get("port")
            .filter(|port| port.is_object())
            .map(typed::<rekuest_core::inputs::PortMatchInputModel>),
        workflows: mount
            .get("workflows")
            .and_then(Value::as_object)
            .map(|workflows| {
                workflows
                    .iter()
                    .map(|(action, dependencies)| {
                        (
                            action.clone(),
                            typed::<Vec<AgentDependencyInputModel>>(dependencies),
                        )
                    })
                    .collect()
            }),
        ..BlokScope::default()
    }
}

/// Resolved locals by node id, as the spec dumps them (`exclude_none`): read and written again,
/// so the defaults each side fills in compare equal.
fn normalized(locals: &Value) -> Value {
    let locals = locals.as_object().expect("locals by node id");
    Value::Object(
        locals
            .iter()
            .map(|(node, local)| {
                let local: BlokLocalInputModel = typed(local);
                (
                    node.clone(),
                    without_nulls(serde_json::to_value(local).expect("a local serializes")),
                )
            })
            .collect(),
    )
}

#[test]
fn every_checked_source_resolves_its_locals_as_the_spec_does() {
    let mut differences = vec![];
    let mut count = 0;
    for case in cases().iter().filter(|c| c.get("resolved").is_some()) {
        count += 1;
        let tree: ComponentNodeInputModel = typed(&case["tree"]);
        let scope = bound_scope(&tree, &mount_of(&case["mount"]));
        let resolved = resolve_locals(&tree, scope.dependencies.as_deref(), &ArgPorts::new());
        let got = serde_json::json!({
            "locals": Value::Object(
                resolved
                    .iter()
                    .map(|(node, each)| {
                        (
                            node.clone(),
                            without_nulls(serde_json::to_value(&each.local).expect("a local")),
                        )
                    })
                    .collect()
            ),
        });
        let expected = serde_json::json!({
            "locals": normalized(&case["language"]["resolved"]["locals"]),
        });
        if got != expected {
            differences.push(format!(
                "{}: {}\n  takt: {got}\n  spec: {expected}",
                case["name"], case["source"]
            ));
        }
        let order: Vec<&String> = resolved.iter().map(|(node, _)| node).collect();
        let spec_order: Vec<&String> = case["language"]["resolved"]["locals"]
            .as_object()
            .expect("locals by node id")
            .keys()
            .collect();
        if order != spec_order {
            differences.push(format!(
                "{}: resolved in another order: {order:?}, the spec {spec_order:?}",
                case["name"]
            ));
        }
    }
    assert!(count >= 100, "the corpus has its resolved cases");
    assert!(
        differences.is_empty(),
        "{} of {count} cases differ:\n{}",
        differences.len(),
        differences.join("\n")
    );
}

#[test]
fn every_checked_source_finds_the_codes_the_spec_finds() {
    let mut differences = vec![];
    let mut count = 0;
    for case in cases().iter().filter(|c| c.get("mount").is_some()) {
        count += 1;
        let tree: ComponentNodeInputModel = typed(&case["tree"]);
        let scope = mount_of(&case["mount"]);
        let codes: Vec<String> = check_blok_tree(&tree, &scope)
            .into_iter()
            .map(|f| f.code)
            .collect();
        let expected: Vec<String> = typed(&case["language"]["codes"]);
        assert!(
            !codes.iter().any(|code| code.starts_with("catalog.")),
            "{}: the server reads no catalog, and found {codes:?}",
            case["name"]
        );
        if codes != expected {
            differences.push(format!(
                "{}: {}\n  takt: {codes:?}\n  spec: {expected:?}",
                case["name"], case["source"]
            ));
        }
    }
    assert!(count >= 50, "the corpus has its checked cases");
    assert!(
        differences.is_empty(),
        "{} of {count} cases differ:\n{}",
        differences.len(),
        differences.join("\n")
    );
}

#[test]
fn text_is_stored_as_nodes_and_no_component_is_looked_up() {
    let tree = parse_bsx("<Frob>of a catalog <Unknown>nobody here</Unknown> knows</Frob>")
        .expect("parses");
    let children = tree.children.expect("children");
    let names: Vec<&str> = children.iter().map(|c| c.component.as_str()).collect();
    assert_eq!(names, ["#text", "Unknown", "#text"]);
    assert_eq!(children[0].id, "Frob[0]/#0");
    assert_eq!(corpus()["vocab"], 2);
    assert!(corpus().get("text_table").is_none());
}

#[test]
fn a_parse_error_says_where_in_code_points() {
    let error = parse_bsx_default("<Card>\n  <Text>é {a ** 1}</Text>\n</Card>").unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.line, error.column),
        ("expr.arithmetic", Some(2), Some(14)),
        "{error}"
    );
    assert!(
        error.to_string().starts_with("line 2, column 14: "),
        "{error}"
    );
}

#[test]
fn unmounted_a_dependency_is_taken_as_written() {
    let tree = parse_bsx_default(
        "<Blok kind=\"action\" context=\"panel\"><Text text={deps.laser.power} /></Blok>",
    )
    .expect("parses");
    assert!(check_blok_tree(&tree, &BlokScope::default()).is_empty());
    let codes: Vec<String> = check_blok_tree(&tree, &BlokScope::mounted(&[], "", vec![]))
        .into_iter()
        .map(|f| f.code)
        .collect();
    assert_eq!(codes, ["deps.unknown"]);
}

#[test]
fn a_source_larger_than_a_blok_is_refused_unread() {
    let source = format!("<Text text=\"{}\" />", "x".repeat(MAX_SOURCE_BYTES));
    let error = parse_bsx(&source).unwrap_err();
    assert_eq!(error.code, "bsx.syntax");
    assert!(error.message.contains("at most"), "{error}");
}

#[test]
fn a_finding_is_json_as_the_spec_writes_it() {
    let finding = rekuest_core::blok::Finding::of(
        "roots.reserved",
        Some("Blok[0]/local[0]"),
        &[("name", Value::from("self"))],
    );
    assert_eq!(
        finding.to_json(),
        serde_json::json!({"code": "roots.reserved", "level": "error", "message": "'self' is reserved: no local, let, index or into may use it.", "path": "Blok[0]/local[0]"})
    );
}

#[test]
fn the_deps_unknown_hint_says_what_the_kind_does() {
    let blok = |kind: &str| {
        // A custom blok writes its bound agents `agents.<key>` (stored `deps.<key>`).
        let root = if kind == "custom" { "agents" } else { "deps" };
        parse_bsx_default(&format!(
            "<Blok kind=\"{kind}\" context=\"panel\"><Text text={{{root}.laser.power}} /></Blok>"
        ))
        .expect("parses")
    };
    for (kind, hint) in [
        (
            "custom",
            r#"dependencies=[AgentDependencyInput(key="laser")]"#,
        ),
        (
            "task",
            r#"dependencies=[AgentDependencyInput(key="laser")]"#,
        ),
        ("action", "add a dependency parameter `laser` to the action"),
    ] {
        // Mounted (with no dependencies): mounted nowhere, `deps.laser` is taken as written.
        let scope = BlokScope::mounted(&[], "", vec![]);
        let findings = check_blok_tree(&blok(kind), &scope);
        let codes: Vec<&str> = findings.iter().map(|f| f.code.as_str()).collect();
        assert_eq!(codes, ["deps.unknown"], "{kind}");
        assert!(
            findings[0].message.ends_with(&format!("Fix: {hint}.")),
            "{kind}: {}",
            findings[0].message
        );
    }
    // An agent blok's dependencies are in its own tree: one it does not declare is unknown.
    let scope = BlokScope::mounted(&[], "", vec![]);
    let codes: Vec<String> = check_blok_tree(&blok("agent"), &scope)
        .into_iter()
        .map(|f| f.code)
        .collect();
    assert_eq!(codes, ["deps.unknown"]);
    assert_eq!(
        rekuest_core::blok::check::dependency_hint("laser", "agent"),
        r#"declare it in the blok: <dependencies key="laser" like="self.<action>" />, then read laser.<dependency>"#
    );
}

/// The catalog's type check answers each `fits` case as the spec's `fits` does.
#[test]
fn every_fit_is_answered_as_the_spec_answers_it() {
    use rekuest_core::fit::fits;
    use rekuest_core::inputs::CatalogPortInputModel;

    let corpus = corpus();
    let cases = corpus["fits"].as_array().expect("fits");
    assert!(cases.len() >= 20, "the corpus has its fits");
    let mut differences = vec![];
    for case in cases {
        let source: CatalogPortInputModel = typed(&case["source"]);
        let target: CatalogPortInputModel = typed(&case["target"]);
        let found = fits(&source, &target).status.as_str();
        if found != case["status"] {
            differences.push(format!(
                "{}: takt {found}, spec {}",
                case["name"], case["status"]
            ));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
