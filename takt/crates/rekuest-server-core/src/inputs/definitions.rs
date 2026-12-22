//! Definitions, dependencies and implementations (`rekuest_core/inputs/models.py`, the
//! declaration half).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::bloks::{
    check_blok_declarations, check_blok_sent_once, wrong_context, BlokDeclarations,
    BlokDemoInputModel,
};
use super::calls::{
    check_pure_call, iter_component_nodes, ComponentNodeInputModel, UtilCallInputModel, ITEM_KEY,
    PORT_PATH_SEPARATOR,
};
use super::formula::{EstimatedRuntimeInputModel, FitsInputModel};
use super::ports::{
    check_unique_keys, ArgPortInputModel, AssignWidgetInputModel, EffectInputModel,
    ReturnPortInputModel, ReturnWidgetInputModel, PORT_BLOK_KIND,
};
use super::{min_length, ValidationError};
use crate::blok::check::validate_blok;
use crate::blok::declared::blok_catalog;
use crate::blok::reads::{port_match, self_dependency, self_reads};
use crate::blok::{blok_header, BlokScope, Finding};
use crate::enums::{
    ActionBlokPhase, ActionKind, AssetKind, ComponentContext, Effects, Execution, PortKind,
};
use crate::pyjson::{dumps, repr_str};

/// A check of a list of port-path dependencies, named for its owner.
type DependencyCheck<'a> = dyn Fn(Option<&[String]>, &str) -> Result<(), ValidationError> + 'a;
/// A check of a port's effects, named for its path.
type EffectsCheck<'a> =
    dyn Fn(Option<&[EffectInputModel]>, &str) -> Result<(), ValidationError> + 'a;

/// A group of root arg ports (`PortGroupInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortGroupInputModel {
    pub key: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub effects: Option<Vec<EffectInputModel>>,
    #[serde(default)]
    pub ports: Vec<String>,
}

impl PortGroupInputModel {
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        for effect in self.effects.iter_mut().flatten() {
            effect.validate()?;
        }
        min_length(&self.key, "key")
    }
}

/// A descriptor of a candidate object (`DescriptorInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DescriptorInputModel {
    pub key: String,
    pub value: Value,
}

/// What a demanded port must look like (`PortMatchInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortMatchInputModel {
    #[serde(default)]
    pub at: Option<i64>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub kind: Option<PortKind>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub nullable: Option<bool>,
    #[serde(default)]
    pub dimension: Option<String>,
    #[serde(default)]
    pub descriptors: Option<Vec<DescriptorInputModel>>,
    #[serde(default)]
    pub children: Option<Vec<PortMatchInputModel>>,
}

impl PortMatchInputModel {
    /// No catalog-only kind, at any depth (`port.catalog_only`).
    pub fn validate(&self) -> Result<(), ValidationError> {
        let owner = match (&self.key, self.at) {
            (Some(key), _) => format!("Port match {}", repr_str(key)),
            (None, Some(at)) => format!("Port match {at}"),
            (None, None) => "Port match None".to_owned(),
        };
        super::ports::reject_catalog_only_kind(self.kind, &owner)?;
        for child in self.children.iter().flatten() {
            child.validate()?;
        }
        Ok(())
    }
}

/// The criteria a demanded action satisfies (`ActionDemandInputModel`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionDemandInputModel {
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arg_matches: Option<Vec<PortMatchInputModel>>,
    #[serde(default)]
    pub return_matches: Option<Vec<PortMatchInputModel>>,
    #[serde(default)]
    pub protocols: Option<Vec<String>>,
    #[serde(default)]
    pub force_arg_length: Option<i64>,
    #[serde(default)]
    pub force_return_length: Option<i64>,
    #[serde(default)]
    pub pure: Option<bool>,
    #[serde(default)]
    pub idempotent: Option<bool>,
    #[serde(default)]
    pub stateful: Option<bool>,
}

/// The criteria a demanded state satisfies (`StateDemandInputModel`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StateDemandInputModel {
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub matches: Option<Vec<PortMatchInputModel>>,
    #[serde(default)]
    pub protocols: Option<Vec<String>>,
}

fn true_() -> bool {
    true
}

/// A named action requirement of a dependency (`ActionDependencyInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionDependencyInputModel {
    pub key: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub demand: Option<ActionDemandInputModel>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default = "true_")]
    pub allow_inactive: bool,
    /// The demanded action in full, so a person can take it on ("Do it myself").
    #[serde(default)]
    pub definition: Option<Box<DefinitionInputModel>>,
}

/// A named state requirement of a dependency (`StateDependencyInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateDependencyInputModel {
    pub key: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub demand: Option<StateDemandInputModel>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default = "true_")]
    pub allow_inactive: bool,
}

/// Where to order a thing (`ThingSourceDesignInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThingSourceDesignInputModel {
    #[serde(default)]
    pub vendor: Option<String>,
    #[serde(default)]
    pub part: Option<String>,
}

/// A depended-on thing's design (`ThingDesignInputModel`): what must hold of it. Its slots are
/// demanded of the bound thing (the dependency's `slots`); the rest is shown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThingDesignInputModel {
    #[serde(default)]
    pub label: Option<String>,
    /// One way to make it: a blok of the declaring agent, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default)]
    pub source: Option<ThingSourceDesignInputModel>,
    /// `[x, y, z]` in meters: the box it takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint: Option<Vec<f64>>,
    /// Its slots, posed in its frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots: Option<Vec<AgentSlotInputModel>>,
}

/// A slot the agent bound to a dependency must have (`SlotDemandInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotDemandInputModel {
    pub name: String,
    #[serde(default)]
    pub extent: Option<Vec<f64>>,
    #[serde(default)]
    pub family: bool,
}

/// A route an implementation moves things along (`RouteDeclarationInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteDeclarationInputModel {
    pub key: String,
    pub mover: String,
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub multi: bool,
}

/// What the mover's own state must hold to carry along a route it was taught
/// (`RouteStateRequirementInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteStateRequirementInputModel {
    pub state: String,
    pub path: String,
    pub operator: crate::enums::DescriptorOperator,
    #[serde(default)]
    pub value: Value,
}

/// An implementation that teaches its agent a route (`TeachingInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeachingInputModel {
    pub port: String,
    #[serde(default)]
    pub requires: Vec<RouteStateRequirementInputModel>,
}

/// An agent an implementation or blok depends on (`AgentDependencyInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentDependencyInputModel {
    pub key: String,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub action_dependencies: Option<Vec<ActionDependencyInputModel>>,
    #[serde(default)]
    pub state_dependencies: Option<Vec<StateDependencyInputModel>>,
    #[serde(default)]
    pub auto_resolvable: bool,
    #[serde(default)]
    pub mutually_exclusive_keys: Option<Vec<String>>,
    #[serde(default)]
    pub min_viable_instances: Option<i64>,
    #[serde(default)]
    pub max_viable_instances: Option<i64>,
    #[serde(default)]
    pub prefered_instances: Option<i64>,
    /// `false`: never done by a person. None (the default) allows it.
    #[serde(default)]
    pub manual: Option<bool>,
    /// A thing is depended on: its design. Not part of the action's hash.
    #[serde(default)]
    pub thing: Option<ThingDesignInputModel>,
    /// Slots the bound agent must have.
    #[serde(default)]
    pub slots: Option<Vec<SlotDemandInputModel>>,
    /// Locks of the bound agent a run may take (RFC-2, Part 6c).
    #[serde(default)]
    pub locks: Option<Vec<String>>,
}

impl AgentDependencyInputModel {
    /// Its demands' port matches (`PortMatchInputModel.validate`).
    pub fn check_matches(&self) -> Result<(), ValidationError> {
        let actions = self
            .action_dependencies
            .iter()
            .flatten()
            .filter_map(|a| a.demand.as_ref());
        let states = self
            .state_dependencies
            .iter()
            .flatten()
            .filter_map(|s| s.demand.as_ref());
        for demand in actions {
            for port in demand
                .arg_matches
                .iter()
                .chain(&demand.return_matches)
                .flatten()
            {
                port.validate()?;
            }
        }
        for demand in states {
            for port in demand.matches.iter().flatten() {
                port.validate()?;
            }
        }
        Ok(())
    }
}

/// The action(s) a test action tests (`TestTargetInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestTargetInputModel {
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

impl TestTargetInputModel {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.hash.as_deref().is_none_or(str::is_empty)
            && self.key.as_deref().is_none_or(str::is_empty)
        {
            return Err(ValidationError(
                "A test target must provide either a hash or a key".into(),
            ));
        }
        Ok(())
    }
}

fn one() -> String {
    "1".into()
}

fn empty_catalogs() -> Option<Vec<String>> {
    Some(vec![])
}

/// An action's public contract (`DefinitionInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefinitionInputModel {
    pub key: String,
    #[serde(default = "one")]
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub collections: Vec<String>,
    pub name: String,
    #[serde(default)]
    pub stateful: bool,
    #[serde(default)]
    pub pure: bool,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default)]
    pub allow_probe: bool,
    #[serde(default)]
    pub port_groups: Vec<PortGroupInputModel>,
    #[serde(default)]
    pub args: Vec<ArgPortInputModel>,
    #[serde(default)]
    pub returns: Vec<ReturnPortInputModel>,
    pub kind: ActionKind,
    #[serde(default)]
    pub is_test_for: Vec<TestTargetInputModel>,
    #[serde(default)]
    pub is_dev: bool,
    #[serde(default = "empty_catalogs")]
    pub catalogs: Option<Vec<String>>,
    /// Where the action means to hook in (`on_scene_annotation`): hints a caller
    /// filters on, stored beside the inferred protocols. Not a contract, and not
    /// part of `unique_hash`.
    #[serde(default)]
    pub protocols: Vec<String>,
    /// The action's own bloks, at most one per context: how a client shows a run of it. Not
    /// part of `unique_hash`. Left out of its dump when empty, as before actions had bloks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bloks: Vec<ActionBlokInputModel>,
}

/// A port path (`a..b..c`) resolves through `children` from the root ports.
fn resolve_port_path(
    path: &str,
    args: &[ArgPortInputModel],
    returns: &[ReturnPortInputModel],
) -> bool {
    let mut segments = path.split(PORT_PATH_SEPARATOR);
    let Some(first) = segments.next() else {
        return false;
    };
    let rest: Vec<&str> = segments.collect();
    fn walk_arg(ports: &[ArgPortInputModel], first: &str, rest: &[&str]) -> Option<bool> {
        let port = ports.iter().find(|p| p.key == first)?;
        Some(match rest.split_first() {
            None => true,
            Some((next, rest)) => {
                walk_arg(port.children.as_deref().unwrap_or_default(), next, rest).unwrap_or(false)
            }
        })
    }
    fn walk_ret(ports: &[ReturnPortInputModel], first: &str, rest: &[&str]) -> Option<bool> {
        let port = ports.iter().find(|p| p.key == first)?;
        Some(match rest.split_first() {
            None => true,
            Some((next, rest)) => {
                walk_ret(port.children.as_deref().unwrap_or_default(), next, rest).unwrap_or(false)
            }
        })
    }
    // Python walks the concatenated roots [*args, *returns] and takes the first key match.
    walk_arg(args, first, &rest)
        .or_else(|| walk_ret(returns, first, &rest))
        .unwrap_or(false)
}

impl DefinitionInputModel {
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        for group in &mut self.port_groups {
            group.validate()?;
        }
        for port in &mut self.args {
            port.validate()?;
        }
        for port in &mut self.returns {
            port.validate()?;
        }
        for target in &self.is_test_for {
            target.validate()?;
        }
        for blok in &mut self.bloks {
            blok.validate()?;
        }
        self.check_bloks()?;
        self.check_keys()?;
        self.check_port_groups()?;
        self.check_protocols()?;
        self.check_dependencies()
    }

    /// An action has one blok per context and phase (`check_bloks`).
    fn check_bloks(&self) -> Result<(), ValidationError> {
        let mut seen: HashSet<(ActionBlokPhase, ComponentContext)> = HashSet::new();
        for blok in &self.bloks {
            if !seen.insert((blok.phase, blok.context)) {
                let phase = if blok.phase == ActionBlokPhase::ASSIGN {
                    "assign "
                } else {
                    ""
                };
                return Err(ValidationError(format!(
                    "Definition {}: the {phase}{} blok is given twice; an action has one {phase}blok per context",
                    self.key,
                    blok.context.value().to_lowercase()
                )));
            }
        }
        Ok(())
    }

    /// A protocol hint is a name to filter on: one word, said once.
    fn check_protocols(&self) -> Result<(), ValidationError> {
        let mut seen: HashSet<&str> = HashSet::new();
        for protocol in &self.protocols {
            // `facade_protocol.name` is a varchar(1000).
            if protocol.is_empty()
                || protocol.chars().any(char::is_whitespace)
                || protocol.chars().count() > 1000
            {
                return Err(ValidationError(format!(
                    "Definition {}: a protocol hint is a name without whitespace, got {}",
                    self.key,
                    repr_str(protocol)
                )));
            }
            if !seen.insert(protocol.as_str()) {
                return Err(ValidationError(format!(
                    "Definition {}: the protocol hint {} is given twice",
                    self.key,
                    repr_str(protocol)
                )));
            }
        }
        Ok(())
    }

    /// Root arg keys and root return keys are unique, and the two sets do not overlap.
    fn check_keys(&self) -> Result<(), ValidationError> {
        check_unique_keys(
            self.args.iter().map(|p| p.key.as_str()),
            &format!("Definition {} args", self.key),
        )?;
        check_unique_keys(
            self.returns.iter().map(|p| p.key.as_str()),
            &format!("Definition {} returns", self.key),
        )?;
        let args: HashSet<&str> = self.args.iter().map(|p| p.key.as_str()).collect();
        let mut shared: Vec<&str> = self
            .returns
            .iter()
            .map(|p| p.key.as_str())
            .filter(|k| args.contains(k))
            .collect();
        shared.sort();
        shared.dedup();
        if !shared.is_empty() {
            return Err(ValidationError(format!(
                "Definition {}: args and returns share the keys [{}]; dependency paths could not tell them apart",
                self.key,
                shared.iter().map(|k| repr_str(k)).collect::<Vec<_>>().join(", ")
            )));
        }
        Ok(())
    }

    /// Group keys are unique, every member is a root arg, and no port sits in two groups.
    fn check_port_groups(&self) -> Result<(), ValidationError> {
        check_unique_keys(
            self.port_groups.iter().map(|g| g.key.as_str()),
            &format!("Definition {} port_groups", self.key),
        )?;
        let arg_keys: HashSet<&str> = self.args.iter().map(|p| p.key.as_str()).collect();
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for group in &self.port_groups {
            for key in &group.ports {
                if !arg_keys.contains(key.as_str()) {
                    return Err(ValidationError(format!(
                        "Definition {}: port group {} lists unknown arg {}",
                        self.key,
                        repr_str(&group.key),
                        repr_str(key)
                    )));
                }
                if let Some(other) = seen.get(key.as_str()) {
                    return Err(ValidationError(format!(
                        "Definition {}: arg {} is in both port groups {} and {}",
                        self.key,
                        repr_str(key),
                        repr_str(other),
                        repr_str(&group.key)
                    )));
                }
                seen.insert(key, &group.key);
            }
        }
        Ok(())
    }

    /// Every dependency of every validator, effect and widget is a resolvable port path.
    fn check_dependencies(&self) -> Result<(), ValidationError> {
        let check = |dependencies: Option<&[String]>, owner: &str| -> Result<(), ValidationError> {
            for dep in dependencies.unwrap_or_default() {
                if !resolve_port_path(dep, &self.args, &self.returns) {
                    return Err(ValidationError(format!(
                        "{owner} has invalid dependency: {dep}"
                    )));
                }
            }
            Ok(())
        };
        let check_effects =
            |effects: Option<&[EffectInputModel]>, path: &str| -> Result<(), ValidationError> {
                for effect in effects.unwrap_or_default() {
                    check(
                        effect.dependencies.as_deref(),
                        &format!(
                            "Effect {} ({}) in port {path}",
                            effect.kind, effect.call.operation
                        ),
                    )?;
                }
                Ok(())
            };

        fn walk_args(
            ports: &[ArgPortInputModel],
            prefix: &str,
            this: &DefinitionInputModel,
            check: &DependencyCheck<'_>,
            check_effects: &EffectsCheck<'_>,
        ) -> Result<(), ValidationError> {
            for port in ports {
                let path = format!("{prefix}{}", port.key);
                for validator in port.validators.iter().flatten() {
                    let label = validator
                        .label
                        .clone()
                        .filter(|l| !l.is_empty())
                        .unwrap_or_else(|| validator.call.operation.clone());
                    check(
                        validator.dependencies.as_deref(),
                        &format!("Validator {label} in port {path}"),
                    )?;
                }
                check_effects(port.effects.as_deref(), &path)?;
                if let Some(widget) = &port.widget {
                    for (depth, widget) in widget.chain().into_iter().enumerate() {
                        let owner = format!(
                            "Widget {} in port {path}{}",
                            widget.kind(),
                            if depth > 0 {
                                format!(" (fallback {depth})")
                            } else {
                                String::new()
                            }
                        );
                        check(widget.dependencies(), &owner)?;
                        if let Some(follow) = widget.follow_value() {
                            if !resolve_port_path(follow, &this.args, &this.returns) {
                                return Err(ValidationError(format!(
                                    "{owner} follows an unknown port: {follow}"
                                )));
                            }
                        }
                    }
                }
                walk_args(
                    port.children.as_deref().unwrap_or_default(),
                    &format!("{path}{PORT_PATH_SEPARATOR}"),
                    this,
                    check,
                    check_effects,
                )?;
            }
            Ok(())
        }
        fn walk_returns(
            ports: &[ReturnPortInputModel],
            prefix: &str,
            check_effects: &EffectsCheck<'_>,
        ) -> Result<(), ValidationError> {
            for port in ports {
                let path = format!("{prefix}{}", port.key);
                check_effects(port.effects.as_deref(), &path)?;
                walk_returns(
                    port.children.as_deref().unwrap_or_default(),
                    &format!("{path}{PORT_PATH_SEPARATOR}"),
                    check_effects,
                )?;
            }
            Ok(())
        }
        walk_args(&self.args, "", self, &check, &check_effects)?;
        walk_returns(&self.returns, "", &check_effects)?;
        for group in &self.port_groups {
            for effect in group.effects.iter().flatten() {
                check(
                    effect.dependencies.as_deref(),
                    &format!(
                        "Effect {} ({}) in port group {}",
                        effect.kind, effect.call.operation, group.key
                    ),
                )?;
            }
        }
        Ok(())
    }

    /// sha256 over the identity-bearing subset of `model_dump()`, as `json.dumps(…,
    /// sort_keys=True)` prints it (`unique_hash`, stored as `Action.hash`).
    pub fn unique_hash(&self) -> String {
        const IDENTITY: [&str; 11] = [
            "name",
            "description",
            "args",
            "returns",
            "stateful",
            "is_test_for",
            "collections",
            "key",
            "version",
            "kind",
            "port_groups",
        ];
        let dump = serde_json::to_value(self).expect("a definition serializes");
        let subset: serde_json::Map<String, Value> = dump
            .as_object()
            .expect("an object")
            .iter()
            .filter(|(key, _)| IDENTITY.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        hex::encode(Sha256::digest(
            dumps(&Value::Object(subset), true).as_bytes(),
        ))
    }
}

/// An optimistic state write on assignment (`OptimisticInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimisticInputModel {
    pub state: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub path_call: Option<UtilCallInputModel>,
    #[serde(default)]
    pub accessor: Option<String>,
}

impl OptimisticInputModel {
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        if let Some(call) = self.path_call.as_mut() {
            call.validate()?;
        }
        if self.path.is_none() == self.path_call.is_none() {
            return Err(ValidationError(
                "Optimistic needs exactly one of path or path_call".into(),
            ));
        }
        if let Some(call) = &self.path_call {
            check_pure_call(
                call,
                Some(&[]),
                &format!("Optimistic {}", self.state),
                &["args"],
            )?;
        }
        Ok(())
    }
}

fn unknown_effects() -> Effects {
    Effects::UNKNOWN
}

fn plain() -> Execution {
    Execution::PLAIN
}

/// An action as one agent implements it (`ImplementationInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImplementationInputModel {
    pub definition: DefinitionInputModel,
    #[serde(default)]
    pub dependencies: Vec<AgentDependencyInputModel>,
    pub interface: String,
    #[serde(default)]
    pub params: Option<serde_json::Map<String, Value>>,
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub locks: Option<Vec<String>>,
    #[serde(default)]
    pub optimistics: Option<Vec<OptimisticInputModel>>,
    #[serde(default)]
    pub manipulates: Option<Vec<String>>,
    #[serde(default = "true_")]
    pub needs_token: bool,
    #[serde(default)]
    pub provenance_audience: Option<Vec<String>>,
    #[serde(default = "unknown_effects")]
    pub effects: Effects,
    #[serde(default = "plain")]
    pub execution: Execution,
    #[serde(default)]
    pub code_hash: Option<String>,
    /// The key of the agent's action logo blok (context ACTION_LOGO) that draws this action.
    #[serde(default)]
    pub logo: Option<String>,
    /// The bloks a task asks a person through, declared up front: it names one by its key.
    #[serde(default)]
    pub asks: Option<Vec<AskBlokInputModel>>,
    /// The bloks a task shows a person while it goes on, declared up front: it names one by its key.
    #[serde(default)]
    pub informs: Option<Vec<InformBlokInputModel>>,
    /// Whether a task may also ask through a blok made at ask time, or any of the organization.
    #[serde(default)]
    pub dynamic_asks: Option<bool>,
    /// Whether a task may also call actions it found at run time. A WORKFLOW only.
    #[serde(default)]
    pub dynamic_calls: Option<bool>,
    /// Whether a task may show a blok made at inform time, or any of the organization.
    #[serde(default)]
    pub dynamic_informs: Option<bool>,
    /// How long it runs for an object and the agent: what the action query filters and sorts by.
    #[serde(default)]
    pub estimated_runtime: Option<EstimatedRuntimeInputModel>,
    /// What it can handle, per structure argument.
    #[serde(default)]
    pub fits: Option<Vec<FitsInputModel>>,
    /// Where its dependencies must be before it runs (RFC-2); unmet holds the task.
    #[serde(default)]
    pub place_requires: Option<Vec<PlaceRequirementInputModel>>,
    /// The routes it moves things along, over its dependency keys; bound when used.
    #[serde(default)]
    pub routes: Option<Vec<RouteDeclarationInputModel>>,
    /// Set: it teaches its agent a route between two slots, recorded when its task completes.
    #[serde(default)]
    pub teaches: Option<TeachingInputModel>,
}

impl ImplementationInputModel {
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        self.definition.validate()?;
        for dependency in &self.dependencies {
            dependency.check_matches()?;
        }
        if let Some(estimate) = &self.estimated_runtime {
            estimate.check(&self.definition.args, &self.interface)?;
        }
        super::formula::check_fits_of(
            self.fits.as_deref().unwrap_or_default(),
            &self.definition.args,
            &self.interface,
        )?;
        if self.dynamic_calls == Some(true) && self.execution != Execution::WORKFLOW {
            return Err(ValidationError(format!(
                "Implementation {:?} declares dynamic_calls, which only a WORKFLOW may",
                self.interface
            )));
        }
        let asks = self.asks.as_deref().unwrap_or_default();
        let informs = self.informs.as_deref().unwrap_or_default();
        check_unique_keys(
            asks.iter()
                .map(|a| a.key.as_str())
                .chain(informs.iter().map(|i| i.key.as_str())),
            "Implementation asks and informs",
        )?;
        for ask in asks {
            // Checked as a task's blok, as it is made at registration; the clone keeps the
            // ask as sent, which is what its template is addressed by.
            ask.to_blok()
                .validate_as(&[TASK_BLOK_KIND], &task_mount("ask", &ask.key))?;
        }
        for inform in informs {
            inform
                .as_ask()
                .to_blok()
                .validate_as(&[TASK_BLOK_KIND], &task_mount("inform", &inform.key))?;
        }
        for optimistic in self.optimistics.iter_mut().flatten() {
            optimistic.validate()?;
        }
        self.check_widget_targets()?;
        // A port's own blok is a field of the action's form: checked against its port, the
        // action's arguments and the dependencies this implementation declares.
        check_port_bloks(
            &self.definition.args,
            &self.dependencies,
            self.definition.stateful,
        )?;
        // The action's bloks name devices by the dependency keys this implementation declares.
        let arg_keys: Vec<String> = self.definition.args.iter().map(|a| a.key.clone()).collect();
        for blok in &self.definition.bloks {
            check_action_blok(blok, &self.dependencies, Some(arg_keys.clone()))?;
        }
        Ok(())
    }

    /// PROXY and STATE_CHOICE widgets may only name agent dependencies this implementation declares.
    fn check_widget_targets(&self) -> Result<(), ValidationError> {
        let dependencies: HashMap<&str, &AgentDependencyInputModel> = self
            .dependencies
            .iter()
            .map(|d| (d.key.as_str(), d))
            .collect();
        fn walk(
            ports: &[ArgPortInputModel],
            prefix: &str,
            dependencies: &HashMap<&str, &AgentDependencyInputModel>,
        ) -> Result<(), ValidationError> {
            for port in ports {
                let path = format!("{prefix}{}", port.key);
                for widget in port.widget.iter().flat_map(AssignWidgetInputModel::chain) {
                    match widget {
                        AssignWidgetInputModel::StateChoice(w) => {
                            if let Some(dependency) = &w.dependency {
                                if !dependencies.contains_key(dependency.as_str()) {
                                    return Err(ValidationError(format!(
                                        "Widget STATE_CHOICE in port {path} names undeclared agent dependency {}",
                                        repr_str(dependency)
                                    )));
                                }
                            }
                        }
                        AssignWidgetInputModel::Proxy(w) => {
                            if let Some(target) = &w.target_dependency {
                                let Some(dependency) = dependencies.get(target.as_str()) else {
                                    return Err(ValidationError(format!(
                                        "Widget PROXY in port {path} names undeclared agent dependency {}",
                                        repr_str(target)
                                    )));
                                };
                                let mut actions: Vec<&str> = dependency
                                    .action_dependencies
                                    .iter()
                                    .flatten()
                                    .map(|a| a.key.as_str())
                                    .collect();
                                actions.sort();
                                actions.dedup();
                                if !actions.is_empty()
                                    && !actions.contains(&w.target_action.as_str())
                                {
                                    return Err(ValidationError(format!(
                                        "Widget PROXY in port {path} targets action {}, which dependency {} does not declare (it declares [{}])",
                                        repr_str(&w.target_action),
                                        repr_str(target),
                                        actions.iter().map(|a| repr_str(a)).collect::<Vec<_>>().join(", ")
                                    )));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                walk(
                    port.children.as_deref().unwrap_or_default(),
                    &format!("{path}{PORT_PATH_SEPARATOR}"),
                    dependencies,
                )?;
            }
            Ok(())
        }
        walk(&self.definition.args, "", &dependencies)
    }
}

/// A state's schema (`StateDefinitionInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateDefinitionInputModel {
    pub ports: Vec<ReturnPortInputModel>,
    pub name: String,
}

/// A state as one agent holds it (`StateImplementationInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateImplementationInputModel {
    pub interface: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    pub definition: StateDefinitionInputModel,
}

impl StateImplementationInputModel {
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        for port in &mut self.definition.ports {
            port.validate()?;
            if keeps_in_memory(port) {
                return Err(ValidationError(format!(
                    "The state {:?} cannot contain a memory structure ({:?}): one lives only as long as the workflow it was made in. Keep the object in the app and return it from an action.",
                    self.interface, port.key
                )));
            }
        }
        Ok(())
    }
}

/// Whether a value of this port is, or contains, a memory structure.
fn keeps_in_memory(port: &ReturnPortInputModel) -> bool {
    port.kind == PortKind::MEMORY_STRUCTURE || port.children.iter().flatten().any(keeps_in_memory)
}

/// A lock's description (`LockDefinitionInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockDefinitionInputModel {
    pub key: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// A lock an agent holds (`LockImplementationInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockImplementationInputModel {
    pub key: String,
    pub definition: LockDefinitionInputModel,
}

/// What follows an agent in the path of one of its assets (`self.assets.scope`).
pub const BLOK_ASSETS_SEGMENT: &str = "assets";

/// The `(dependency key, asset name)` of `self.assets.<name>` or `deps.<key>.assets.<name>`,
/// or `None` if `path` is not exactly that (`blok_asset_path`).
pub fn blok_asset_path(path: &str) -> Option<(&str, &str)> {
    let parts: Vec<&str> = path.split('.').collect();
    match parts.as_slice() {
        ["self", BLOK_ASSETS_SEGMENT, name] if !name.is_empty() => Some(("self", name)),
        ["deps", key, BLOK_ASSETS_SEGMENT, name] if !key.is_empty() && !name.is_empty() => {
            Some((key, name))
        }
        _ => None,
    }
}

/// `sha256:` and 64 lowercase hex characters (`MODEL_REF_PATTERN`).
pub fn is_model_ref(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A file an agent brings with it: the name its bloks call it by, and what the bytes are
/// (`AssetInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetInputModel {
    pub name: String,
    pub kind: AssetKind,
    #[serde(rename = "ref")]
    pub reference: String,
    /// Required unless the asset names a `source`: an agent knows the size of a file it holds.
    #[serde(default)]
    pub size: Option<i64>,
    /// The https URL the file can be fetched from, given instead of holding the file.
    #[serde(default)]
    pub source: Option<String>,
}

/// The longest `source` an asset may name (`ASSET_SOURCE_MAX_LENGTH`).
pub const ASSET_SOURCE_MAX_LENGTH: usize = 2000;

impl AssetInputModel {
    pub fn validate(&self) -> Result<(), ValidationError> {
        let mut letters = self.name.chars();
        let identifier = letters
            .next()
            .is_some_and(|first| first == '_' || first.is_alphabetic())
            && letters.all(|letter| letter == '_' || letter.is_alphanumeric());
        if !identifier {
            return Err(ValidationError(format!(
                "Asset: the name {} is not an identifier",
                repr_str(&self.name)
            )));
        }
        if !is_model_ref(&self.reference) {
            return Err(ValidationError(format!(
                "Asset {}: the reference must be 'sha256:' and 64 lowercase hex characters, not {}",
                repr_str(&self.name),
                repr_str(&self.reference)
            )));
        }
        if let Some(source) = &self.source {
            let length = source.chars().count();
            if !(source.starts_with("https://")
                && length > "https://".len()
                && length <= ASSET_SOURCE_MAX_LENGTH)
            {
                return Err(ValidationError(format!(
                    "Asset {}: a source is an https URL of at most {} characters",
                    repr_str(&self.name),
                    ASSET_SOURCE_MAX_LENGTH
                )));
            }
        }
        if self.size.map_or(self.source.is_none(), |size| size <= 0) {
            return Err(ValidationError(format!(
                "Asset {}: an asset has a size",
                repr_str(&self.name)
            )));
        }
        Ok(())
    }
}

/// The kinds a blok an agent declares may be (`agent_blok_kinds`): an agent blok, or in a logo an
/// action's logo.
pub fn agent_blok_kinds(context: ComponentContext) -> &'static [&'static str] {
    if context == ComponentContext::LOGO {
        &["agent", "action"]
    } else {
        &["agent"]
    }
}

/// A blok names the one catalog it is written for (`catalog`); the server keeps it as the
/// blok's module, which is what an agent on an older spec names. Sent both ways they agree.
fn written_for(module: &mut Option<String>, catalog: Option<&str>) -> Result<(), ValidationError> {
    let Some(catalog) = catalog else {
        return Ok(());
    };
    if !crate::blok::vocabulary().is_catalog_target(catalog) {
        let finding = crate::blok::Finding::of(
            "manifest.catalog",
            None,
            &[("catalog", serde_json::Value::from(catalog))],
        );
        return Err(ValidationError(finding.to_string()));
    }
    match module {
        Some(named) if named != catalog => Err(ValidationError(format!(
            "a blok is written for one catalog: `catalog` says {catalog:?} and `module` {named:?}"
        ))),
        _ => {
            *module = Some(catalog.to_owned());
            Ok(())
        }
    }
}

/// Sent one way: the tree, or the source, which is parsed (v2 BSX) into it.
fn parse_sent(
    components: &mut Option<Vec<ComponentNodeInputModel>>,
    source: &mut Option<String>,
) -> Result<(), ValidationError> {
    check_blok_sent_once(components.is_some(), source.is_some(), true)?;
    match (components.is_some(), source.take()) {
        (false, Some(source)) => {
            let tree = crate::bsx::parse_bsx_default(&source)
                .map_err(|e| ValidationError(e.to_string()))?;
            *components = Some(vec![tree]);
            Ok(())
        }
        _ => Ok(()),
    }
}

fn check_vocab(vocab: u32) -> Result<(), ValidationError> {
    if vocab != 2 {
        return Err(ValidationError(format!(
            "Blok manifest: vocab {vocab} is not a blok language this server speaks (2)"
        )));
    }
    Ok(())
}

/// A v2 tree mounted where it is sent (the language rules, no catalog; `check_blok_manifest`):
/// refused on its first error, its warnings returned. Its `<Blok>` must say the context it is
/// sent as, and a kind the mount takes. A tree is one root.
pub fn check_blok_manifest(
    components: Option<&[ComponentNodeInputModel]>,
    scope: &BlokScope,
    context: ComponentContext,
) -> Result<Vec<Finding>, ValidationError> {
    let Some(components) = components else {
        return Ok(vec![]);
    };
    let [tree] = components else {
        return Err(ValidationError(format!(
            "Blok manifest: a blok has one root, not {}",
            components.len()
        )));
    };
    // A tree sent as such was never parsed: its ids are held to what the parser holds them to.
    let mut seen = HashSet::new();
    for node in iter_component_nodes(Some(components)) {
        if !seen.insert(node.id.as_str()) {
            let finding = Finding::of(
                "bsx.duplicate_id",
                None,
                &[("id", Value::String(node.id.clone()))],
            );
            return Err(ValidationError(finding.to_string()));
        }
    }
    let findings =
        validate_blok(tree, scope).map_err(|finding| ValidationError(finding.to_string()))?;
    check_blok_context(tree, context)?;
    Ok(findings)
}

/// A blok is sent as the context its `<Blok>` says (a tree whose root is no readable `<Blok>`
/// is the checker's to refuse).
pub fn check_blok_context(
    tree: &ComponentNodeInputModel,
    context: ComponentContext,
) -> Result<(), ValidationError> {
    let Ok(header) = blok_header(tree) else {
        return Ok(());
    };
    if header.context != context.value() {
        return Err(ValidationError(format!(
            "Blok manifest: sent as a {} blok, but its <Blok> says {}",
            context.value(),
            header.context
        )));
    }
    Ok(())
}

/// A blok's args are the items it is opened for: a panel blok's, keyed once (`check_blok_args`).
pub fn check_blok_args(
    context: ComponentContext,
    args: &[ArgPortInputModel],
) -> Result<(), ValidationError> {
    if args.is_empty() {
        return Ok(());
    }
    if context != ComponentContext::PANEL {
        return Err(ValidationError(format!(
            "Blok manifest: only a panel blok takes args, not a {} blok",
            context.value()
        )));
    }
    check_unique_keys(args.iter().map(|a| a.key.as_str()), "Blok manifest args")
}

/// A blok an agent declares (`BlokImplementationInputModel`, blok language v2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlokImplementationInputModel {
    pub key: String,
    #[serde(default)]
    pub dependencies: Vec<AgentDependencyInputModel>,
    /// The tree (one root), unless the blok is sent as its `source`; `validate` parses that into this.
    #[serde(default)]
    pub components: Option<Vec<ComponentNodeInputModel>>,
    /// The blok as v2 BSX. Exactly one of the two is sent.
    #[serde(default)]
    pub source: Option<String>,
    /// The module (an app's own unversioned extras) it renders against besides its catalogs;
    /// the Orkestrator's when absent.
    #[serde(default)]
    pub module: Option<String>,
    /// The catalog the blok is written for: the address it is published at, or the name of
    /// one registered in the organization; the base catalog when absent. It is what `module`
    /// named before: one of the two is sent, `module` by an agent on an older spec.
    #[serde(default)]
    pub catalog: Option<String>,
    /// The minor of its catalog the blok needs.
    #[serde(default, alias = "catalogMinor")]
    pub catalog_minor: Option<u32>,
    #[serde(default)]
    pub description: Option<String>,
    /// What draws it, as its `<Blok context=...>` says (the two must agree): PANEL, SCENE or
    /// LOGO (an agent's logo, or an action's when its kind is action). A blok sent as its
    /// source need not say it twice: `validate` reads it off the `<Blok>`. PANEL otherwise.
    #[serde(default)]
    pub context: Option<ComponentContext>,
    /// Whether this is its agent's default blok for its context.
    #[serde(default)]
    pub default: bool,
    /// The model (`sha256:...`) this blok decorates. PANEL bloks only.
    #[serde(default)]
    pub for_model: Option<String>,
    /// The node of `for_model` this blok attaches to; the model's root when absent.
    #[serde(default)]
    pub for_node: Option<String>,
    /// The items this blok is opened for, read under `args.<key>`. PANEL bloks only.
    #[serde(default)]
    pub args: Vec<ArgPortInputModel>,
    /// What a person answers through this blok when a task asks with it (`task.answer`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returns: Vec<ReturnPortInputModel>,
    /// The blok language version; 2 is the only one.
    pub vocab: u32,
    /// The catalogs it needs, as name@version (`ui@1`).
    #[serde(default)]
    pub catalogs: Vec<String>,
    #[serde(default)]
    pub demo: Option<BlokDemoInputModel>,
    /// Per action of the agent declaring it, that action's dependencies: what its
    /// `<dependencies>` nodes declare. Filled in where it is registered (`name_self`),
    /// never sent or stored.
    #[serde(skip)]
    pub workflows: Option<HashMap<String, Vec<AgentDependencyInputModel>>>,
}

/// A blok that decorates a model names it by reference, and is a panel blok (`check_blok_target`).
pub fn check_blok_target(
    context: ComponentContext,
    for_model: Option<&str>,
    for_node: Option<&str>,
) -> Result<(), ValidationError> {
    let Some(for_model) = for_model else {
        if for_node.is_some() {
            return Err(ValidationError(
                "Blok manifest: for_node needs a for_model".into(),
            ));
        }
        return Ok(());
    };
    if !is_model_ref(for_model) {
        return Err(ValidationError(format!(
            "Blok manifest: for_model must be 'sha256:' and 64 lowercase hex characters, not {}",
            repr_str(for_model)
        )));
    }
    if context != ComponentContext::PANEL {
        return Err(ValidationError(
            "Blok manifest: only a panel blok can decorate a model".into(),
        ));
    }
    Ok(())
}

impl BlokImplementationInputModel {
    /// What draws it: what was sent, or read off its `<Blok>` (`read_source`); PANEL when
    /// neither says.
    pub fn context(&self) -> ComponentContext {
        self.context.unwrap_or(ComponentContext::PANEL)
    }

    /// Sent as its source, a blok says the rest itself: its tree is parsed, and the context
    /// that draws it and the catalog it is written for are read off its `<Blok>` where they
    /// were not sent beside it. A blok sent as its tree is taken as sent.
    fn read_source(&mut self) -> Result<(), ValidationError> {
        let sourced = self.source.is_some() && self.components.is_none();
        parse_sent(&mut self.components, &mut self.source)?;
        if let (true, Some([tree])) = (sourced, self.components.as_deref()) {
            if self.context.is_none() {
                if let Ok(header) = blok_header(tree) {
                    self.context = [
                        ComponentContext::PANEL,
                        ComponentContext::SCENE,
                        ComponentContext::LOGO,
                    ]
                    .into_iter()
                    .find(|context| context.value() == header.context);
                }
            }
            if self.catalog.is_none() && self.module.is_none() {
                self.catalog = blok_catalog(tree).map(str::to_owned);
            }
        }
        self.context = Some(self.context());
        Ok(())
    }

    /// The `self` dependency of an agent's blok that names none: what its tree reads of the
    /// agent declaring `implementations` and `states` (`self_dependency`), added to its
    /// dependencies. Named before its tree is checked (`validate`), so that a local borrowing
    /// an action's argument (`like="self.<action>.<arg>"`) finds it. Refused when it reads a
    /// state or names an action the agent does not declare.
    pub fn name_self(
        &mut self,
        implementations: &[ImplementationInputModel],
        states: &[StateImplementationInputModel],
    ) -> Result<(), ValidationError> {
        if self.blok_kind().as_deref() != Some("agent") {
            return Ok(());
        }
        let Some([tree]) = self.components.as_deref() else {
            return Ok(());
        };
        // What its `<dependencies like="self.<action>" />` declare: each action's own
        // dependencies. They are the viewer's to bind, so none of them joins its own.
        let workflows: HashMap<String, Vec<AgentDependencyInputModel>> = implementations
            .iter()
            .map(|implementation| {
                (
                    implementation.interface.clone(),
                    implementation.dependencies.clone(),
                )
            })
            .collect();
        self.workflows = Some(workflows);
        let own = if self.dependencies.iter().any(|d| d.key == SELF_DEPENDENCY) {
            None
        } else {
            self_dependency(&self_reads(tree), implementations, states).map_err(|finding| {
                ValidationError(format!("Blok {}: {finding}", repr_str(&self.key)))
            })?
        };
        if let Some(own) = own {
            self.dependencies.insert(0, own);
        }
        Ok(())
    }

    /// Where its tree is mounted: where `kinds` go (`mount` says where that is, for a message),
    /// with its own dependencies and args.
    pub fn scope(&self, kinds: &[&str], mount: &str) -> BlokScope {
        BlokScope {
            args: (!self.args.is_empty())
                .then(|| self.args.iter().map(|a| a.key.clone()).collect()),
            demo: self.demo.clone(),
            workflows: self.workflows.clone(),
            ..BlokScope::mounted(kinds, mount, self.dependencies.clone())
        }
    }

    /// How an agent's blok is mounted: its kinds and where (`the agent's blok 'panel'`).
    pub fn agent_mount(&self) -> (&'static [&'static str], String) {
        (
            agent_blok_kinds(self.context()),
            format!("the agent's blok {}", repr_str(&self.key)),
        )
    }

    /// Validated as the blok of an agent (or an action logo).
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        // Its context decides the kinds its mount takes, and its source may be what says it.
        self.read_source()?;
        let (kinds, mount) = self.agent_mount();
        self.validate_as(kinds, &mount)
    }

    /// Sent one way (its source parsed into its tree); what it says beside its tree
    /// well-formed; its tree coherent with where it is mounted (`kinds`) and with its kind's
    /// roots (the language rules; the catalog rules are the catalog check's).
    pub fn validate_as(&mut self, kinds: &[&str], mount: &str) -> Result<(), ValidationError> {
        self.read_source()?;
        let context = self.context();
        written_for(&mut self.module, self.catalog.as_deref())?;
        check_vocab(self.vocab)?;
        for component in self.components.iter_mut().flatten() {
            component.validate()?;
        }
        for port in &mut self.args {
            port.validate()?;
        }
        for port in &mut self.returns {
            port.validate()?;
        }
        for dependency in &self.dependencies {
            dependency.check_matches()?;
        }
        let keys: Vec<&str> = self.dependencies.iter().map(|d| d.key.as_str()).collect();
        check_blok_declarations(BlokDeclarations {
            catalogs: &self.catalogs,
            dependency_keys: &keys,
            demo: self.demo.as_ref(),
        })?;
        check_blok_target(context, self.for_model.as_deref(), self.for_node.as_deref())?;
        check_blok_args(context, &self.args)?;
        check_blok_manifest(
            self.components.as_deref(),
            &self.scope(kinds, mount),
            context,
        )?;
        Ok(())
    }

    /// The kind its `<Blok>` says, when its tree is one readable `<Blok>`.
    pub fn blok_kind(&self) -> Option<String> {
        match self.components.as_deref() {
            Some([tree]) => blok_header(tree).ok().map(|header| header.kind),
            _ => None,
        }
    }
}

/// The kind of a task's blok in the vocabulary's root matrix: it reads `self`, `deps`, `args`
/// and `task`, and answers with `task.answer`.
pub const TASK_BLOK_KIND: &str = "task";

/// Where a task's blok is mounted, for a message: `the ask 'stage.confirm'`.
pub fn task_mount(what: &str, key: &str) -> String {
    format!("the {what} {}", repr_str(key))
}

/// The dependency every task blok has: the agent whose task shows it.
pub const SELF_DEPENDENCY: &str = "self";

/// A blok an action asks a person through, declared with it (`AskBlokInputModel`): made once
/// at registration as a task blok, its args and returns ports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskBlokInputModel {
    /// What a task names it by: `<parameter>.<method>` of the action's interactions protocol.
    pub key: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub components: Option<Vec<ComponentNodeInputModel>>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub module: Option<String>,
    /// The catalog the blok is written for: the address it is published at, or the name of
    /// one registered in the organization; the base catalog when absent. It is what `module`
    /// named before: one of the two is sent, `module` by an agent on an older spec.
    #[serde(default)]
    pub catalog: Option<String>,
    /// The minor of its catalog the blok needs.
    #[serde(default, alias = "catalogMinor")]
    pub catalog_minor: Option<u32>,
    #[serde(default)]
    pub args: Vec<ArgPortInputModel>,
    #[serde(default)]
    pub returns: Vec<ReturnPortInputModel>,
    /// The agents it reads or calls besides `self`, as `deps.<key>`.
    #[serde(default)]
    pub dependencies: Vec<AgentDependencyInputModel>,
    pub vocab: u32,
    #[serde(default)]
    pub catalogs: Vec<String>,
    #[serde(default)]
    pub demo: Option<BlokDemoInputModel>,
}

impl AskBlokInputModel {
    /// The ask as the panel task blok it is made as: its own dependencies and `self`.
    pub fn to_blok(&self) -> BlokImplementationInputModel {
        let mut dependencies = self.dependencies.clone();
        if !dependencies.iter().any(|d| d.key == SELF_DEPENDENCY) {
            dependencies.push(
                serde_json::from_value(serde_json::json!({
                    "key": SELF_DEPENDENCY,
                    "description": "The agent whose action asks.",
                }))
                .expect("the self dependency deserializes"),
            );
        }
        BlokImplementationInputModel {
            key: self.key.clone(),
            dependencies,
            components: self.components.clone(),
            source: self.source.clone(),
            module: self.module.clone(),
            catalog: self.catalog.clone(),
            catalog_minor: self.catalog_minor,
            description: self.description.clone(),
            context: Some(ComponentContext::PANEL),
            default: false,
            for_model: None,
            for_node: None,
            args: self.args.clone(),
            returns: self.returns.clone(),
            vocab: self.vocab,
            catalogs: self.catalogs.clone(),
            demo: self.demo.clone(),
            workflows: None,
        }
    }
}

/// A blok an action shows a person while its task goes on, declared with it
/// (`InformBlokInputModel`): made once at registration as a task blok, its args ports. Nothing
/// waits on it, so it has no returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InformBlokInputModel {
    /// What a task names it by: `<parameter>.<method>` of the action's interactions protocol.
    pub key: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub components: Option<Vec<ComponentNodeInputModel>>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub module: Option<String>,
    /// The catalog the blok is written for: the address it is published at, or the name of
    /// one registered in the organization; the base catalog when absent. It is what `module`
    /// named before: one of the two is sent, `module` by an agent on an older spec.
    #[serde(default)]
    pub catalog: Option<String>,
    /// The minor of its catalog the blok needs.
    #[serde(default, alias = "catalogMinor")]
    pub catalog_minor: Option<u32>,
    #[serde(default)]
    pub args: Vec<ArgPortInputModel>,
    /// The agents it reads or calls besides `self`, as `deps.<key>`.
    #[serde(default)]
    pub dependencies: Vec<AgentDependencyInputModel>,
    pub vocab: u32,
    #[serde(default)]
    pub catalogs: Vec<String>,
    #[serde(default)]
    pub demo: Option<BlokDemoInputModel>,
}

impl InformBlokInputModel {
    /// The inform as an ask that answers nothing: what it is made and stored as.
    pub fn as_ask(&self) -> AskBlokInputModel {
        AskBlokInputModel {
            key: self.key.clone(),
            description: self.description.clone(),
            components: self.components.clone(),
            source: self.source.clone(),
            module: self.module.clone(),
            catalog: self.catalog.clone(),
            catalog_minor: self.catalog_minor,
            args: self.args.clone(),
            returns: vec![],
            dependencies: self.dependencies.clone(),
            vocab: self.vocab,
            catalogs: self.catalogs.clone(),
            demo: self.demo.clone(),
        }
    }
}

/// A 3D view placing the run's dependencies in a room whose layout is shared.
pub const SPACE_COMPONENT: &str = "Space";
/// Draws the agent bound to a dependency (`dep`) with its own scene blok, where the room keeps it.
pub const PLACED_COMPONENT: &str = "Placed";
/// The component drawing a line through the agents bound to dependencies (`through`).
pub const ROUTE_COMPONENT: &str = "Route";
/// The run's open ask form.
pub const ASK_COMPONENT: &str = "ask";

/// An action's own blok for one context (`ActionBlokInputModel`, blok language v2): no name,
/// never listed on its own, its dependencies the action's, named by key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionBlokInputModel {
    /// PANEL (a task panel) or SCENE (a 3D view: a `Scene`, or a `Space` placing the run's
    /// dependencies), as its `<Blok context=...>` says.
    #[serde(default = "panel_")]
    pub context: ComponentContext,
    /// RUN for a run of the action (kind action), ASSIGN before one, to start it (kind assign),
    /// as its `<Blok kind=...>` says. One blok per context and phase.
    #[serde(default = "run_")]
    pub phase: ActionBlokPhase,
    /// The tree, unless the blok is sent as its `source`; `validate` parses that into this.
    #[serde(default)]
    pub components: Option<Vec<ComponentNodeInputModel>>,
    /// The blok as v2 BSX. Exactly one of the two is sent.
    #[serde(default)]
    pub source: Option<String>,
    /// The module it renders against besides its catalogs; the Orkestrator's when absent.
    #[serde(default)]
    pub module: Option<String>,
    /// The catalog the blok is written for: the address it is published at, or the name of
    /// one registered in the organization; the base catalog when absent. It is what `module`
    /// named before: one of the two is sent, `module` by an agent on an older spec.
    #[serde(default)]
    pub catalog: Option<String>,
    /// The minor of its catalog the blok needs.
    #[serde(default, alias = "catalogMinor")]
    pub catalog_minor: Option<u32>,
    #[serde(default)]
    pub description: Option<String>,
    pub vocab: u32,
    /// The catalogs it needs, as name@version.
    #[serde(default)]
    pub catalogs: Vec<String>,
    #[serde(default)]
    pub demo: Option<BlokDemoInputModel>,
}

impl ActionBlokInputModel {
    /// The kind its `<Blok>` must say: `assign` for one that starts a run, else `action`.
    pub fn kind(&self) -> &'static str {
        if self.phase == ActionBlokPhase::ASSIGN {
            "assign"
        } else {
            "action"
        }
    }

    /// Sent one way (its source parsed into its tree), in a context an action has a blok for.
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        written_for(&mut self.module, self.catalog.as_deref())?;
        parse_sent(&mut self.components, &mut self.source)?;
        check_vocab(self.vocab)?;
        for component in self.components.iter_mut().flatten() {
            component.validate()?;
        }
        if !matches!(
            self.context,
            ComponentContext::PANEL | ComponentContext::SCENE
        ) {
            return Err(wrong_context("action", self.context));
        }
        Ok(())
    }

    /// Where its tree is mounted: among the action's bloks of its phase, with the action's
    /// dependencies and args.
    pub fn scope(
        &self,
        dependencies: &[AgentDependencyInputModel],
        arg_keys: Option<Vec<String>>,
    ) -> BlokScope {
        let mount = format!("an action's {} bloks", self.phase.value().to_lowercase());
        BlokScope {
            args: arg_keys,
            demo: self.demo.clone(),
            ..BlokScope::mounted(&[self.kind()], mount, dependencies.to_vec())
        }
    }
}

/// An action's blok against the dependencies its implementation declares and the action's args
/// (`check_action_blok`): it reads the run as `task`, its args as `args`, the agent running it
/// as `self` and the agents the run got as `deps.<key>`; `Placed`/`Route` name only the
/// dependencies. Its warnings are returned.
pub fn check_action_blok(
    blok: &ActionBlokInputModel,
    dependencies: &[AgentDependencyInputModel],
    arg_keys: Option<Vec<String>>,
) -> Result<Vec<Finding>, ValidationError> {
    let keys: Vec<&str> = dependencies.iter().map(|d| d.key.as_str()).collect();
    check_blok_declarations(BlokDeclarations {
        catalogs: &blok.catalogs,
        dependency_keys: &keys,
        demo: blok.demo.as_ref(),
    })?;
    if blok.components.is_none() {
        return Ok(vec![]);
    }
    check_blok_manifest(
        blok.components.as_deref(),
        &blok.scope(dependencies, arg_keys),
        blok.context,
    )
}

/// Every port blok among `ports` and the ports below them (`port_bloks`): the port it is the
/// widget of (its own, or the one another widget falls back to) and the tree its source parses
/// into.
pub fn port_bloks(
    ports: &[ArgPortInputModel],
) -> Result<Vec<(&ArgPortInputModel, ComponentNodeInputModel)>, ValidationError> {
    let mut found = vec![];
    for port in ports {
        for widget in port.widget.iter().flat_map(AssignWidgetInputModel::chain) {
            if let AssignWidgetInputModel::Blok(blok) = widget {
                found.push((port, blok.tree()?));
            }
        }
        found.extend(port_bloks(port.children.as_deref().unwrap_or_default())?);
    }
    Ok(found)
}

/// Every port blok of an action where it is mounted (`check_port_bloks`): it reads its own port
/// as `port` (the value typed as the port), the action's arguments as `args`, the agents a run
/// would get as `deps.<key>` and the agent running it as `self`. It writes `port.value` and
/// calls no agent.
///
/// Reading `self` is a stateful action's: there a caller names the agent that runs it, and the
/// form is drawn for that one. A stateless action runs on whichever agent offers it, so its
/// widgets have no `self` to read (`stateful`).
pub fn check_port_bloks(
    args: &[ArgPortInputModel],
    dependencies: &[AgentDependencyInputModel],
    stateful: bool,
) -> Result<(), ValidationError> {
    let arg_keys: Vec<String> = args.iter().map(|a| a.key.clone()).collect();
    for (port, tree) in port_bloks(args)? {
        if !stateful && self_reads(&tree).agent {
            return Err(ValidationError(format!(
                "Widget of port {}: it reads `self`, the agent that runs the action, but the action is not stateful: it runs on whichever agent offers it. Declare the action stateful, or read a dependency (deps.<key>) instead.",
                repr_str(&port.key)
            )));
        }
        let mount = format!("the widget of port {}", repr_str(&port.key));
        let scope = BlokScope {
            args: Some(arg_keys.clone()),
            port: Some(port_match(port)),
            ..BlokScope::mounted(&[PORT_BLOK_KIND], mount, dependencies.to_vec())
        };
        check_blok_manifest(
            Some(std::slice::from_ref(&tree)),
            &scope,
            ComponentContext::PANEL,
        )
        .map_err(|e| ValidationError(format!("Widget of port {}: {}", repr_str(&port.key), e.0)))?;
    }
    Ok(())
}

/// A catalog's default widget for ports of a kind and/or identifier (`WidgetDefaultInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetDefaultInputModel {
    #[serde(default)]
    pub kind: Option<PortKind>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub widget: Option<AssignWidgetInputModel>,
    #[serde(default)]
    pub return_widget: Option<ReturnWidgetInputModel>,
}

impl WidgetDefaultInputModel {
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        if let Some(widget) = self.widget.as_mut() {
            widget.validate()?;
        }
        if let Some(widget) = self.return_widget.as_mut() {
            widget.validate()?;
        }
        super::ports::reject_catalog_only_kind(self.kind, "WidgetDefault")?;
        if self.kind.is_none() && self.identifier.is_none() {
            return Err(ValidationError(
                "WidgetDefault needs a kind and/or an identifier to match ports on".into(),
            ));
        }
        if self.widget.is_none() && self.return_widget.is_none() {
            return Err(ValidationError(
                "WidgetDefault needs a widget and/or a return_widget".into(),
            ));
        }
        Ok(())
    }
}

/// A value a catalog port takes (`CatalogChoiceInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogChoiceInputModel {
    pub value: Value,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// The port a catalog types a prop, an argument or a result by (`CatalogPortInputModel`): an
/// action's port plus CALLBACK, ASSET, BINDING and the open identifier `*`. No kind: open.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogPortInputModel {
    #[serde(default)]
    pub kind: Option<PortKind>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub choices: Option<Vec<CatalogChoiceInputModel>>,
    #[serde(default)]
    pub children: Option<Vec<CatalogChildPortInputModel>>,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub reference_unit: Option<String>,
    #[serde(default)]
    pub proposed_units: Option<Vec<String>>,
    #[serde(default)]
    pub dimension: Option<String>,
}

/// A catalog port below another: an item (`...`), a field, a variant, a payload field
/// (`CatalogChildPortInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogChildPortInputModel {
    pub key: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: Option<PortKind>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub choices: Option<Vec<CatalogChoiceInputModel>>,
    #[serde(default)]
    pub children: Option<Vec<CatalogChildPortInputModel>>,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub reference_unit: Option<String>,
    #[serde(default)]
    pub proposed_units: Option<Vec<String>>,
    #[serde(default)]
    pub dimension: Option<String>,
}

impl CatalogChildPortInputModel {
    /// Its port, without its key and description.
    pub fn port(&self) -> CatalogPortInputModel {
        CatalogPortInputModel {
            kind: self.kind,
            identifier: self.identifier.clone(),
            nullable: self.nullable,
            choices: self.choices.clone(),
            children: self.children.clone(),
            default: self.default.clone(),
            reference_unit: self.reference_unit.clone(),
            proposed_units: self.proposed_units.clone(),
            dimension: self.dimension.clone(),
        }
    }
}

impl CatalogPortInputModel {
    /// An open port: any value.
    pub fn open() -> Self {
        Self::default()
    }

    /// The child keyed `key`.
    pub fn child(&self, key: &str) -> Option<&CatalogChildPortInputModel> {
        self.children
            .iter()
            .flatten()
            .find(|child| child.key == key)
    }

    /// What its kind needs, at every depth (`check_catalog_port_shape`).
    pub fn validate(&self, place: &str) -> Result<(), ValidationError> {
        check_catalog_port_shape(
            self.kind,
            self.identifier.as_deref(),
            self.choices.as_deref(),
            self.children.as_deref().unwrap_or_default(),
            place,
        )
    }
}

fn check_catalog_port_shape(
    kind: Option<PortKind>,
    identifier: Option<&str>,
    choices: Option<&[CatalogChoiceInputModel]>,
    children: &[CatalogChildPortInputModel],
    place: &str,
) -> Result<(), ValidationError> {
    for child in children {
        min_length(&child.key, "key")?;
        check_catalog_port_shape(
            child.kind,
            child.identifier.as_deref(),
            child.choices.as_deref(),
            child.children.as_deref().unwrap_or_default(),
            &child.key,
        )?;
    }
    let Some(kind) = kind else {
        return Ok(());
    };
    let owner = format!("{place}: a {kind} port");
    let count = children.len();
    let fail = |what: &str| Err(ValidationError(format!("{owner} {what}")));
    let identified = matches!(
        kind,
        PortKind::STRUCTURE | PortKind::MEMORY_STRUCTURE | PortKind::INTERFACE
    );
    let leaf = identified
        || matches!(
            kind,
            PortKind::INT
                | PortKind::STRING
                | PortKind::BOOL
                | PortKind::FLOAT
                | PortKind::DATE
                | PortKind::ENUM
                | PortKind::QUANTITY
                | PortKind::ASSET
        );
    if leaf && count > 0 {
        return fail("has no children");
    }
    if identified && identifier.is_none_or(str::is_empty) {
        return fail("names its identifier");
    }
    if kind == PortKind::ENUM && choices.is_none_or(<[_]>::is_empty) {
        return fail("lists its choices");
    }
    if kind == PortKind::LIST && count != 1 {
        return fail("has exactly one child, its item");
    }
    if matches!(kind, PortKind::DICT | PortKind::MODEL) && count == 0 {
        return fail("has children");
    }
    if kind == PortKind::UNION && count < 2 {
        return fail("has at least two variants");
    }
    if kind == PortKind::BINDING && (count != 1 || children[0].key != ITEM_KEY) {
        return fail("has one child, keyed '...': the value it writes");
    }
    if kind != PortKind::UNION {
        let mut seen = HashSet::new();
        if !children.iter().all(|child| seen.insert(child.key.as_str())) {
            return Err(ValidationError(format!("{owner}: child keys repeat")));
        }
    }
    Ok(())
}

/// A prop a catalog component accepts (`CatalogPropInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogPropInputModel {
    pub key: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: Option<String>,
    /// The catalog minor that added it; 0: from the start.
    #[serde(default)]
    pub since: i64,
    /// What it takes; none: open (the language's own props).
    #[serde(default)]
    pub port: Option<CatalogPortInputModel>,
}

/// A component a UI can render (`CatalogComponentInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogComponentInputModel {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub props: Vec<CatalogPropInputModel>,
    #[serde(default = "true_")]
    pub accepts_children: bool,
    /// The context this component may be placed in.
    #[serde(default = "panel_")]
    pub context: ComponentContext,
    /// The context of its children when it differs from its own: the component bridges two renderers.
    #[serde(default)]
    pub children_context: Option<ComponentContext>,
    /// Placed in any context, taking its parent's for itself and its children (control flow).
    #[serde(default)]
    pub inherits_context: bool,
    /// At least one of these must be an ancestor, at any depth. Empty means no requirement.
    #[serde(default)]
    pub downstream_of: Vec<String>,
    /// None of these may be an ancestor.
    #[serde(default)]
    pub not_downstream_of: Vec<String>,
    /// The prop text children fill (`<Button>Go</Button>` sets `label`); none takes no text.
    #[serde(default)]
    pub text_prop: Option<String>,
    /// The catalog it belongs to, as name@version (`ui@1`), or the name of the module it is from.
    #[serde(default)]
    pub catalog: Option<String>,
}

fn panel_() -> ComponentContext {
    ComponentContext::PANEL
}

fn run_() -> ActionBlokPhase {
    ActionBlokPhase::RUN
}

impl CatalogComponentInputModel {
    pub fn validate(&self) -> Result<(), ValidationError> {
        min_length(&self.name, "name")?;
        for prop in &self.props {
            min_length(&prop.key, "key")?;
            if let Some(port) = &prop.port {
                port.validate(&prop.key)?;
            }
        }
        check_unique_keys(
            self.props.iter().map(|p| p.key.as_str()),
            &format!("catalog component {}", self.name),
        )
    }
}

/// An argument a catalog operation takes (`CatalogArgumentInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogArgumentInputModel {
    pub key: String,
    /// What it takes; none: open.
    #[serde(default)]
    pub port: Option<CatalogPortInputModel>,
    #[serde(default = "true_")]
    pub required: bool,
    #[serde(default)]
    pub description: Option<String>,
}

/// An operation a UI can evaluate (`CatalogOperationInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogOperationInputModel {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub arguments: Vec<CatalogArgumentInputModel>,
    /// What it returns; none: open.
    #[serde(default)]
    pub returns: Option<CatalogPortInputModel>,
}

impl CatalogOperationInputModel {
    pub fn validate(&self) -> Result<(), ValidationError> {
        min_length(&self.name, "name")?;
        for argument in &self.arguments {
            min_length(&argument.key, "key")?;
            if let Some(port) = &argument.port {
                port.validate(&argument.key)?;
            }
        }
        if let Some(port) = &self.returns {
            port.validate(&format!("{} returns", self.name))?;
        }
        check_unique_keys(
            self.arguments.iter().map(|a| a.key.as_str()),
            &format!("catalog operation {}", self.name),
        )
    }
}

/// A slot an agent's app declares (`AgentSlotInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSlotInputModel {
    pub name: String,
    #[serde(default)]
    pub affine_matrix: Option<Vec<Vec<f64>>>,
    /// Centred on its origin, rising from it; in meters.
    #[serde(default)]
    pub extent: Option<Vec<f64>>,
    /// Set: a thing seats in it (width and depth within this, no taller); unset: within.
    #[serde(default)]
    pub seat_tolerance: Option<f64>,
    /// The `Anchor` of its scene blok it is drawn at. Without a pose as well, no route ends there.
    #[serde(default)]
    pub anchor: Option<String>,
    /// What the agent's own state must hold for a route to end at its pose.
    #[serde(default)]
    pub reachable_when: Option<Vec<RouteStateRequirementInputModel>>,
    /// The agent's locks whoever reaches into it needs.
    #[serde(default)]
    pub locks: Option<Vec<String>>,
}

impl AgentSlotInputModel {
    pub fn validate(&self) -> Result<(), ValidationError> {
        let conditional = self.reachable_when.as_ref().is_some_and(|r| !r.is_empty());
        let why = match (&self.anchor, &self.affine_matrix) {
            (Some(anchor), _) if anchor.is_empty() => "has an anchor without a name",
            (Some(_), None) if conditional => "has no pose to be reachable at: give one",
            (Some(_), Some(_)) if !conditional => {
                "moves with its anchor: say when it is at its pose"
            }
            _ => return Ok(()),
        };
        Err(ValidationError(format!(
            "The slot {} {why}",
            repr_str(&self.name)
        )))
    }
}

/// What an agent could reach in theory (`AgentReachInputModel`): a shell (`outer`) or a box
/// (`extent`), posed in its frame, in meters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentReachInputModel {
    #[serde(default)]
    pub outer: Option<f64>,
    #[serde(default)]
    pub inner: Option<f64>,
    #[serde(default)]
    pub extent: Option<Vec<f64>>,
    #[serde(default)]
    pub affine_matrix: Option<Vec<Vec<f64>>>,
}

impl AgentReachInputModel {
    pub fn validate(&self) -> Result<(), ValidationError> {
        let refuse = |why: &str| Err(ValidationError(format!("Its reach: {why}")));
        match (self.outer, &self.extent) {
            (Some(outer), None) => {
                let inner = self.inner.unwrap_or(0.0);
                if !outer.is_finite() || !(0.0..outer).contains(&inner) {
                    return refuse("a shell's outer radius is above its inner one, and zero");
                }
            }
            (None, Some(extent)) => {
                if self.inner.is_some()
                    || extent.len() != 3
                    || extent.iter().any(|v| !v.is_finite() || *v <= 0.0)
                {
                    return refuse("a box is [x, y, z] in meters, each above zero");
                }
            }
            _ => return refuse("a shell (outer) or a box (extent), one of them"),
        }
        if !posed(self.affine_matrix.as_ref()) {
            return refuse("its pose is 4 rows of 4 finite numbers");
        }
        Ok(())
    }
}

/// Four rows of four finite numbers, or none.
fn posed(pose: Option<&Vec<Vec<f64>>>) -> bool {
    pose.is_none_or(|rows| {
        rows.len() == 4
            && rows
                .iter()
                .all(|r| r.len() == 4 && r.iter().all(|v| v.is_finite()))
    })
}

/// Where a movable agent's body may go within its frame (`AgentRangeInputModel`): a box, in meters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRangeInputModel {
    pub extent: Vec<f64>,
    #[serde(default)]
    pub affine_matrix: Option<Vec<Vec<f64>>>,
}

impl AgentRangeInputModel {
    pub fn validate(&self) -> Result<(), ValidationError> {
        let refuse = |why: &str| Err(ValidationError(format!("Its range: {why}")));
        if self.extent.len() != 3 || self.extent.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return refuse("a box is [x, y, z] in meters, none below zero");
        }
        if !posed(self.affine_matrix.as_ref()) {
            return refuse("its pose is 4 rows of 4 finite numbers");
        }
        Ok(())
    }
}

/// Where something must be before an implementation runs (`PlaceRequirementInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaceRequirementInputModel {
    /// `AT` or `FILLED`.
    pub kind: String,
    #[serde(default)]
    pub thing: Option<String>,
    pub owner: String,
    pub slot: String,
    #[serde(default)]
    pub label: Option<String>,
}

/// The implement-agent payload a REGISTER carries (`ImplementAgentInputModel`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImplementAgentInputModel {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(default)]
    pub implementations: Option<Vec<ImplementationInputModel>>,
    #[serde(default)]
    pub states: Option<Vec<StateImplementationInputModel>>,
    #[serde(default)]
    pub locks: Option<Vec<LockImplementationInputModel>>,
    #[serde(default)]
    pub bloks: Option<Vec<BlokImplementationInputModel>>,
    /// The files the agent brings, by name. It uploads the ones the server does not hold.
    #[serde(default)]
    pub assets: Option<Vec<AssetInputModel>>,
    /// Its slots: replaces the ones it declared before.
    #[serde(default)]
    pub slots: Option<Vec<AgentSlotInputModel>>,
    /// `[x, y, z]` in meters: the box it takes in a room, its origin the base centre of its
    /// frame (Y up, +Z front). Apps registered before the rename send it as `footprint`.
    #[serde(default, alias = "footprint")]
    pub extent: Option<Vec<f64>>,
    /// What it could reach in theory. Unset: unknown, unchecked.
    #[serde(default)]
    pub reach: Option<AgentReachInputModel>,
    /// It moves within its frame and reports where its body is.
    #[serde(default)]
    pub movable: Option<bool>,
    /// Where its body may go in its frame (a rail). Unset: unknown, unchecked.
    #[serde(default)]
    pub range: Option<AgentRangeInputModel>,
}

impl ImplementAgentInputModel {
    pub fn validate(&mut self) -> Result<(), ValidationError> {
        if let Some(extent) = &self.extent {
            if extent.len() != 3 || extent.iter().any(|v| !v.is_finite() || *v <= 0.0) {
                return Err(ValidationError(
                    "Its extent is [x, y, z] in meters, each above zero".into(),
                ));
            }
        }
        for slot in self.slots.iter().flatten() {
            slot.validate()?;
        }
        if let Some(reach) = &self.reach {
            reach.validate()?;
        }
        if let Some(range) = &self.range {
            range.validate()?;
            if self.movable != Some(true) {
                return Err(ValidationError(
                    "Its range: only a movable agent goes anywhere".into(),
                ));
            }
        }
        let blok_keys: std::collections::HashSet<&str> = self
            .bloks
            .iter()
            .flatten()
            .map(|b| b.key.as_str())
            .collect();
        for implementation in self.implementations.iter().flatten() {
            for dependency in &implementation.dependencies {
                let reference = dependency
                    .thing
                    .as_ref()
                    .and_then(|t| t.reference.as_deref());
                if let Some(name) = reference.filter(|n| !blok_keys.contains(n)) {
                    return Err(ValidationError(format!(
                        "Dependency {}: its reference {} is none of the agent's bloks",
                        repr_str(&dependency.key),
                        repr_str(name)
                    )));
                }
            }
        }
        let mut slot_names = std::collections::HashSet::new();
        for slot in self.slots.iter().flatten() {
            let refuse =
                |why: &str| ValidationError(format!("Slot {}: {why}", repr_str(&slot.name)));
            if slot.name.trim().is_empty() {
                return Err(ValidationError("A slot has a name".into()));
            }
            if !slot_names.insert(slot.name.as_str()) {
                return Err(refuse("declared twice"));
            }
            if let Some(pose) = &slot.affine_matrix {
                if pose.len() != 4
                    || pose
                        .iter()
                        .any(|r| r.len() != 4 || r.iter().any(|v| !v.is_finite()))
                {
                    return Err(refuse("its pose is 4 rows of 4 finite numbers"));
                }
            }
            if let Some(extent) = &slot.extent {
                if extent.len() != 3 || extent.iter().any(|v| !v.is_finite() || *v < 0.0) {
                    return Err(refuse("its extent is [x, y, z] in meters, none negative"));
                }
            }
        }
        for implementation in self.implementations.iter_mut().flatten() {
            implementation.validate()?;
        }
        for state in self.states.iter_mut().flatten() {
            state.validate()?;
        }
        // An agent's blok that names no `self` gets the one its tree reads of the agent, worked
        // out against what is declared with it, however the blok was sent. One that names
        // `self` itself is left as sent.
        let implementations = self.implementations.as_deref().unwrap_or_default();
        let states = self.states.as_deref().unwrap_or_default();
        // What the port bloks of its actions read of the agent is declared with it: a state
        // they show, an action whose latest task they watch.
        for implementation in implementations {
            for (port, tree) in port_bloks(&implementation.definition.args)? {
                self_dependency(&self_reads(&tree), implementations, states).map_err(
                    |finding| {
                        ValidationError(format!(
                            "Implementation {}, widget of port {}: {finding}",
                            repr_str(&implementation.interface),
                            repr_str(&port.key)
                        ))
                    },
                )?;
            }
        }
        for blok in self.bloks.iter_mut().flatten() {
            // Its tree (a source is parsed first) is checked with the `self` it reads.
            blok.read_source()?;
            blok.name_self(implementations, states)?;
            blok.validate()?;
        }
        // An implementation's logo is an action logo blok the agent declares (`check_logos`): a
        // logo blok whose `<Blok>` says kind action.
        let logos: HashSet<&str> = self
            .bloks
            .iter()
            .flatten()
            .filter(|blok| {
                blok.context() == ComponentContext::LOGO
                    && blok.blok_kind().is_none_or(|kind| kind == "action")
            })
            .map(|blok| blok.key.as_str())
            .collect();
        for implementation in self.implementations.iter().flatten() {
            if let Some(logo) = implementation.logo.as_deref() {
                if !logos.contains(logo) {
                    return Err(ValidationError(format!(
                        "implementation {} is drawn by the logo {}, which is not an action logo blok this agent declares",
                        repr_str(&implementation.interface),
                        repr_str(logo)
                    )));
                }
            }
        }
        let mut names = HashSet::new();
        for asset in self.assets.iter().flatten() {
            asset.validate()?;
            if !names.insert(asset.name.as_str()) {
                return Err(ValidationError(format!(
                    "Asset {} is declared twice",
                    repr_str(&asset.name)
                )));
            }
        }
        // Every dependency key of a declared blok is mapped to the declaring agent, so an
        // asset a blok names is one of this declaration's, whatever key it is named under.
        for blok in self.bloks.iter().flatten() {
            for node in iter_component_nodes(blok.components.as_deref()) {
                for prop in node.props.iter().flatten() {
                    let Some(path) = prop.dynamic_value.as_ref().and_then(|d| d.path.as_deref())
                    else {
                        continue;
                    };
                    let Some((dependency, name)) = blok_asset_path(path) else {
                        continue;
                    };
                    if (dependency == "self"
                        || blok.dependencies.iter().any(|d| d.key == dependency))
                        && !names.contains(name)
                    {
                        let mut declared: Vec<&str> = names.iter().copied().collect();
                        declared.sort_unstable();
                        return Err(ValidationError(format!(
                            "Blok {}: prop {} of component {} names the asset {}, which the agent does not declare (declares {declared:?})",
                            repr_str(&blok.key),
                            repr_str(&prop.key),
                            repr_str(&node.id),
                            repr_str(name)
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether this declares anything to reconcile.
    pub fn declares(&self) -> bool {
        self.hash.is_some()
            || self.implementations.is_some()
            || self.states.is_some()
            || self.locks.is_some()
            || self.bloks.is_some()
            || self.assets.is_some()
    }
}
