//! Registering one implementation and its action (`facade/mutations/implementation.py`,
//! `_create_implementation` and what it calls).

use std::collections::{HashMap, HashSet};

use rekuest_core::enums::{Effects, Execution, PortKind};
use rekuest_core::inputs::{
    ArgPortInputModel, DefinitionInputModel, DescriptorConstraint, ImplementationInputModel,
    ReturnPortInputModel,
};
use serde_json::Value;
use sqlx::PgConnection;

use super::Refusal;
use crate::catalog_validation::{collect_diagnostics, dump_diagnostics, Diagnostic};
use crate::deletion::{delete_actions, delete_dependencies};
use crate::descriptors::compile_descriptors_to_jsonpath;
use crate::protocol::action_protocols;
use crate::provenance::audience;
use crate::registration::sync_action_bloks;
use crate::signals::{OnCommit, Signal};
use crate::unique::infer_action_scope;

/// The registering agent, as the writes need it.
#[derive(Debug, Clone, Copy)]
pub struct AgentIdentity {
    pub id: i64,
    pub app: i64,
    pub user: i64,
    pub organization: i64,
}

/// An action row, as far as registration reads it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ActionRow {
    pub id: i64,
    pub key: String,
    pub version: String,
    pub hash: String,
    pub app_id: i64,
    pub args: Value,
    pub returns: Value,
    pub pure: bool,
    pub idempotent: bool,
    pub kind: String,
    pub name: String,
    pub description: String,
    pub stateful: bool,
    pub arg_count: i32,
    pub return_count: i32,
}

const ACTION_COLUMNS: &str =
    "id, key, version, hash, app_id, args, returns, pure, idempotent, kind, name, description, stateful, arg_count, return_count";

/// An implementation row, as far as registration reads it (enough to write it back whole).
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ImplementationRow {
    pub id: i64,
    pub interface: String,
    pub action_id: i64,
    pub higher_order_config: Value,
    pub higher_order_for_id: Option<i64>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// The batch prefetch of `implement_agent`: the agent's app's actions by `(key, version)` and
/// the agent's implementations by interface. Rows created during the batch go in too, so a
/// duplicate within one batch resolves like sequential lookups would.
#[derive(Debug, Default)]
pub struct Prefetch {
    pub actions: HashMap<(String, String), ActionRow>,
    pub implementations: HashMap<String, ImplementationRow>,
}

impl Prefetch {
    pub async fn load(
        conn: &mut PgConnection,
        agent: &AgentIdentity,
        wanted: &[(String, String)],
    ) -> Result<Self, sqlx::Error> {
        let keys: Vec<&str> = wanted.iter().map(|(key, _)| key.as_str()).collect();
        let versions: Vec<&str> = wanted.iter().map(|(_, version)| version.as_str()).collect();
        let actions: Vec<ActionRow> = sqlx::query_as(&format!(
            "SELECT {ACTION_COLUMNS} FROM facade_action
              WHERE app_id = $1 AND organization_id = $2 AND key = ANY($3) AND version = ANY($4)"
        ))
        .bind(agent.app)
        .bind(agent.organization)
        .bind(&keys)
        .bind(&versions)
        .fetch_all(&mut *conn)
        .await?;
        let implementations: Vec<ImplementationRow> = sqlx::query_as(
            "SELECT id, interface, action_id, higher_order_config, higher_order_for_id, created_at
               FROM facade_implementation WHERE agent_id = $1",
        )
        .bind(agent.id)
        .fetch_all(&mut *conn)
        .await?;
        Ok(Self {
            actions: actions
                .into_iter()
                .map(|a| ((a.key.clone(), a.version.clone()), a))
                .collect(),
            implementations: implementations
                .into_iter()
                .map(|i| (i.interface.clone(), i))
                .collect(),
        })
    }
}

fn dump<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("declarations serialize")
}

/// The pure/effects and pure/stateful contradictions; the effective idempotence
/// (`_validate_qualifiers`).
fn validate_qualifiers(
    definition: &DefinitionInputModel,
    effects: Effects,
) -> Result<bool, Refusal> {
    if definition.pure && effects == Effects::IRREVERSIBLE {
        return Err(Refusal::Invalid(format!(
            "Action {} is declared pure but its implementation's effects are IRREVERSIBLE — a pure action cannot touch the real world.",
            definition.key
        )));
    }
    if definition.pure && definition.stateful {
        return Err(Refusal::Invalid(format!(
            "Action {} is declared both pure and stateful — a pure action cannot depend on or change state.",
            definition.key
        )));
    }
    Ok(definition.idempotent || definition.pure)
}

/// Find or create the action; whether its definition changed (`_upsert_action`).
async fn upsert_action(
    conn: &mut PgConnection,
    definition: &DefinitionInputModel,
    agent: &AgentIdentity,
    scope: &str,
    idempotent: bool,
    prefetch: &mut Prefetch,
) -> Result<(ActionRow, bool), Refusal> {
    let hash = definition.unique_hash();
    let lookup = (definition.key.clone(), definition.version.clone());
    let description = definition
        .description
        .clone()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "No description".into());
    let args = dump(&definition.args);
    let returns = dump(&definition.returns);
    // Written with the row, by the model the server embeds a search with: no `save()` runs
    // for a row written here, so nothing else would (`Action.embedding_source_fields`).
    let embedding =
        crate::embeddings::embedding(&[Some(definition.name.as_str()), Some(description.as_str())]);

    if let Some(action) = prefetch.actions.get(&lookup).cloned() {
        // The hash is the contract alone: a reworded action keeps it and is still written.
        if action.hash == hash
            && action.args == args
            && action.returns == returns
            && action.name == definition.name
            && action.description == description
            && action.stateful == definition.stateful
        {
            return Ok((action, false));
        }
        if action.app_id != agent.app {
            return Err(Refusal::Invalid(format!(
                "Action with key {} and version {} already exists but has different hash and you are not the owner. Please update the version or key of your action definition.",
                definition.key, definition.version
            )));
        }
        let action: ActionRow = sqlx::query_as(&format!(
            "UPDATE facade_action SET hash = $2, args = $3, returns = $4, stateful = $5, scope = $6,
                    kind = $7, description = $8, name = $9, embedding = $10::vector
              WHERE id = $1 RETURNING {ACTION_COLUMNS}"
        ))
        .bind(action.id)
        .bind(&hash)
        .bind(&args)
        .bind(&returns)
        .bind(definition.stateful)
        .bind(scope)
        .bind(definition.kind.value())
        .bind(&description)
        .bind(&definition.name)
        .bind(&embedding)
        .fetch_one(&mut *conn)
        .await?;
        prefetch.actions.insert(lookup, action.clone());
        return Ok((action, true));
    }

    // get_or_create: another organization member may have inserted it since the prefetch.
    let inserted: Option<ActionRow> = sqlx::query_as(&format!(
        "INSERT INTO facade_action
             (key, version, app_id, organization_id, hash, description, args, scope, stateful, pure,
              idempotent, kind, returns, name, embedding)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15::vector)
         ON CONFLICT (organization_id, app_id, key, version) DO NOTHING
         RETURNING {ACTION_COLUMNS}"
    ))
    .bind(&definition.key)
    .bind(&definition.version)
    .bind(agent.app)
    .bind(agent.organization)
    .bind(&hash)
    .bind(&description)
    .bind(&args)
    .bind(scope)
    .bind(definition.stateful)
    .bind(definition.pure)
    .bind(idempotent)
    .bind(definition.kind.value())
    .bind(&returns)
    .bind(&definition.name)
    .bind(&embedding)
    .fetch_optional(&mut *conn)
    .await?;
    let action = match inserted {
        Some(action) => {
            action
        }
        None => {
            sqlx::query_as(&format!(
                "SELECT {ACTION_COLUMNS} FROM facade_action WHERE organization_id = $1 AND app_id = $2 AND key = $3 AND version = $4"
            ))
            .bind(agent.organization)
            .bind(agent.app)
            .bind(&definition.key)
            .bind(&definition.version)
            .fetch_one(&mut *conn)
            .await?
        }
    };
    prefetch.actions.insert(lookup, action.clone());
    Ok((action, true))
}

/// What the relational port rows need of a declared port.
pub(crate) trait RelationalPort {
    fn key(&self) -> &str;
    fn kind(&self) -> &'static str;
    fn identifier(&self) -> Option<&str>;
    fn nullable(&self) -> bool;
    fn dimension(&self) -> Option<&str>;
    fn descriptors(&self) -> Option<&[DescriptorConstraint]>;
    fn children(&self) -> &[Self]
    where
        Self: Sized;
}

macro_rules! relational_port {
    ($model:ty, $descriptors:ident) => {
        impl RelationalPort for $model {
            fn key(&self) -> &str {
                &self.key
            }
            fn kind(&self) -> &'static str {
                self.kind.value()
            }
            fn identifier(&self) -> Option<&str> {
                self.identifier.as_deref()
            }
            fn nullable(&self) -> bool {
                self.nullable
            }
            fn dimension(&self) -> Option<&str> {
                self.dimension.as_deref()
            }
            fn descriptors(&self) -> Option<&[DescriptorConstraint]> {
                self.$descriptors.as_deref()
            }
            fn children(&self) -> &[Self] {
                self.children.as_deref().unwrap_or_default()
            }
        }
    };
}

relational_port!(ArgPortInputModel, requires);
relational_port!(ReturnPortInputModel, provides);

/// Every constrained port of a tree: (its key path, its kind, its identifier, its constraints).
fn constrained_ports<'a, P: RelationalPort>(
    ports: &'a [P],
    prefix: &str,
    found: &mut Vec<(
        String,
        &'static str,
        Option<&'a str>,
        &'a [DescriptorConstraint],
    )>,
) {
    for port in ports {
        let path = if prefix.is_empty() {
            port.key().to_owned()
        } else {
            format!("{prefix}.{}", port.key())
        };
        if let Some(descriptors) = port.descriptors().filter(|d| !d.is_empty()) {
            found.push((path.clone(), port.kind(), port.identifier(), descriptors));
        }
        constrained_ports(port.children(), &path, found);
    }
}

/// A port may only constrain a descriptor a service declares.
///
/// A key nobody declares is a key nobody sends or computes: the constraint could never be
/// tested, so the port would match everything or nothing without anyone learning why. A
/// STRUCTURE port constrains what the service hosting that structure declares for it; a port of
/// another kind (a list of structures constrained as a whole) any key some structure carries.
async fn check_descriptor_keys(
    conn: &mut PgConnection,
    definition: &DefinitionInputModel,
) -> Result<(), Refusal> {
    let mut constrained = Vec::new();
    constrained_ports(&definition.args, "", &mut constrained);
    constrained_ports(&definition.returns, "", &mut constrained);
    check_constrained_descriptors(conn, &definition.key, constrained).await
}

/// A formula may only read a descriptor a service declares for that argument's structure: nobody
/// would ever send the key, and the action would never match.
async fn check_formula_descriptors(
    conn: &mut PgConnection,
    input: &ImplementationInputModel,
) -> Result<(), Refusal> {
    let mut read: Vec<(String, String)> = input
        .estimated_runtime
        .iter()
        .flat_map(|estimate| estimate.descriptors())
        .collect();
    for fit in input.fits.iter().flatten() {
        read.extend(fit.keys().into_iter().map(|key| (fit.port.clone(), key)));
    }
    for (port, key) in read {
        let identifier = input
            .definition
            .args
            .iter()
            .find(|argument| argument.key == port)
            .and_then(|argument| argument.identifier.as_deref());
        let declared: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1
               FROM facade_descriptor d
               JOIN facade_structuredeclaration s ON s.id = d.structure_id
              WHERE s.identifier = $1 AND d.key = $2)",
        )
        .bind(identifier)
        .bind(&key)
        .fetch_one(&mut *conn)
        .await?;
        if !declared {
            return Err(Refusal::Invalid(format!(
                "A formula of {} reads the descriptor '{key}' of args.{port}, which no service declares for {}",
                input.interface,
                identifier.unwrap_or("it"),
            )));
        }
    }
    Ok(())
}

/// Replace what this implementation can handle: the rows the action query tests.
async fn sync_fits(
    conn: &mut PgConnection,
    implementation: i64,
    input: &ImplementationInputModel,
) -> Result<(), Refusal> {
    sqlx::query("DELETE FROM facade_implementationfit WHERE implementation_id = $1")
        .bind(implementation)
        .execute(&mut *conn)
        .await?;
    for fit in input.fits.iter().flatten() {
        let compiled = fit.compile().map_err(|e| Refusal::Invalid(e.0))?;
        sqlx::query(
            "INSERT INTO facade_implementationfit (implementation_id, port_key, compiled_jsonpath, call, source)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(implementation)
        .bind(&fit.port)
        .bind(&compiled)
        .bind(dump(&fit.call))
        .bind(&fit.source)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// A blok's args are held to the same: a key nobody declares would leave the blok offered on
/// nothing, and nobody told why.
pub(crate) async fn check_blok_arg_descriptor_keys(
    conn: &mut PgConnection,
    blok: &str,
    args: &[ArgPortInputModel],
) -> Result<(), Refusal> {
    let mut constrained = Vec::new();
    constrained_ports(args, "", &mut constrained);
    check_constrained_descriptors(conn, blok, constrained).await
}

/// The constrained ports of `owner` (an action's key, a blok's), each key looked up in the
/// services' declared vocabulary (`check_descriptor_keys`).
async fn check_constrained_descriptors(
    conn: &mut PgConnection,
    owner: &str,
    constrained: Vec<(String, &'static str, Option<&str>, &[DescriptorConstraint])>,
) -> Result<(), Refusal> {
    if constrained.is_empty() {
        return Ok(());
    }
    // A malformed constraint is refused as malformed, before it is looked up as undeclared.
    for (.., descriptors) in &constrained {
        compile_descriptors_to_jsonpath(Some(descriptors)).map_err(Refusal::Invalid)?;
    }
    // Only what this definition can be held to: the structures its ports are typed on, and
    // the keys it constrains (a non-structure port is held to "some structure declares it").
    // The catalog holds every service's vocabulary and this runs once per registered action.
    let identifiers: Vec<&str> = constrained
        .iter()
        .filter(|(_, kind, ..)| *kind == "STRUCTURE")
        .filter_map(|(_, _, identifier, _)| *identifier)
        .collect();
    let keys: Vec<&str> = constrained
        .iter()
        .flat_map(|(.., descriptors)| descriptors.iter().map(|d| d.key.as_str()))
        .collect();
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT s.identifier, d.key
           FROM facade_descriptor d
           JOIN facade_structuredeclaration s ON s.id = d.structure_id
          WHERE s.identifier = ANY($1) OR d.key = ANY($2)
          ORDER BY s.identifier, d.position",
    )
    .bind(&identifiers)
    .bind(&keys)
    .fetch_all(&mut *conn)
    .await?;
    let mut declared: HashMap<&str, Vec<&str>> = HashMap::new();
    for (identifier, key) in &rows {
        declared.entry(identifier).or_default().push(key);
    }
    for (path, kind, identifier, descriptors) in constrained {
        let structure = identifier.filter(|_| kind == "STRUCTURE");
        for key in descriptors.iter().map(|d| d.key.as_str()) {
            let known = match structure {
                Some(identifier) => declared.get(identifier).is_some_and(|d| d.contains(&key)),
                None => rows.iter().any(|(_, declared)| declared == key),
            };
            if known {
                continue;
            }
            return Err(Refusal::Invalid(match structure {
                Some(identifier) => format!(
                    "Port '{path}' of '{owner}' constrains the descriptor '{key}', which no service declares for {identifier}. Declared: {}",
                    declared.get(identifier).map_or_else(
                        || "none (no service hosts this structure, or it is not catalogued yet)".to_owned(),
                        |keys| keys.join(", "),
                    ),
                ),
                None => format!(
                    "Port '{path}' of '{owner}' constrains the descriptor '{key}', which no service declares for any structure",
                ),
            }));
        }
    }
    Ok(())
}

/// Flatten a port tree into rows of the row `owner` (an action's `action_id`, a blok's
/// `blok_id`), one insert per depth level (`_bulk_create_ports_level_by_level`).
pub(crate) async fn create_ports_level_by_level<P: RelationalPort>(
    conn: &mut PgConnection,
    ports: &[P],
    owner_column: &str,
    owner: i64,
    table: &str,
) -> Result<(), Refusal> {
    // (port, its parent row, its index among siblings, its key path)
    let mut level: Vec<(&P, Option<i64>, i32, String)> = ports
        .iter()
        .enumerate()
        .map(|(index, port)| (port, None, index as i32, port.key().to_owned()))
        .collect();
    while !level.is_empty() {
        let mut compiled = Vec::with_capacity(level.len());
        for (port, ..) in &level {
            compiled.push(
                compile_descriptors_to_jsonpath(port.descriptors()).map_err(Refusal::Invalid)?,
            );
        }
        let ids: Vec<i64> = sqlx::query_scalar(&format!(
            "INSERT INTO {table} ({owner_column}, parent_id, index, key, key_path, kind, identifier, compiled_jsonpath, nullable, dimension)
             SELECT $1, parent_id, index, key, key_path, kind, identifier, compiled_jsonpath,
                     nullable, dimension
               FROM unnest($2::bigint[], $3::int[], $4::varchar[], $5::varchar[], $6::varchar[], $7::varchar[],
                                      $8::text[], $9::bool[], $10::varchar[])
                    WITH ORDINALITY AS rows(parent_id, index, key, key_path, kind, identifier, compiled_jsonpath, nullable, dimension, n)
             ORDER BY n
             RETURNING id"
        ))
        .bind(owner)
        .bind(level.iter().map(|(_, parent, ..)| *parent).collect::<Vec<_>>())
        .bind(level.iter().map(|(_, _, index, _)| *index).collect::<Vec<_>>())
        .bind(level.iter().map(|(port, ..)| port.key()).collect::<Vec<_>>())
        .bind(level.iter().map(|(.., path)| path.as_str()).collect::<Vec<_>>())
        .bind(level.iter().map(|(port, ..)| port.kind()).collect::<Vec<_>>())
        .bind(level.iter().map(|(port, ..)| port.identifier()).collect::<Vec<_>>())
        .bind(&compiled)
        .bind(level.iter().map(|(port, ..)| port.nullable()).collect::<Vec<_>>())
        .bind(level.iter().map(|(port, ..)| port.dimension()).collect::<Vec<_>>())
        .fetch_all(&mut *conn)
        .await?;
        level = level
            .iter()
            .zip(ids)
            .flat_map(|((port, _, _, path), id)| {
                port.children()
                    .iter()
                    .enumerate()
                    .map(move |(index, child)| {
                        (
                            child,
                            Some(id),
                            index as i32,
                            format!("{path}.{}", child.key()),
                        )
                    })
            })
            .collect();
    }
    Ok(())
}

/// Replace the action's relational port rows and root counts (`rebuild_relational_ports`).
async fn rebuild_relational_ports(
    conn: &mut PgConnection,
    action: &mut ActionRow,
    definition: &DefinitionInputModel,
) -> Result<(), Refusal> {
    sqlx::query("DELETE FROM facade_argport WHERE action_id = $1")
        .bind(action.id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM facade_returnport WHERE action_id = $1")
        .bind(action.id)
        .execute(&mut *conn)
        .await?;
    create_ports_level_by_level(
        conn,
        &definition.args,
        "action_id",
        action.id,
        "facade_argport",
    )
    .await?;
    create_ports_level_by_level(
        conn,
        &definition.returns,
        "action_id",
        action.id,
        "facade_returnport",
    )
    .await?;
    action.arg_count = definition.args.len() as i32;
    action.return_count = definition.returns.len() as i32;
    sqlx::query("UPDATE facade_action SET arg_count = $2, return_count = $3 WHERE id = $1")
        .bind(action.id)
        .bind(action.arg_count)
        .bind(action.return_count)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Whether the port rows already reflect the definition (`_relational_state_is_current`).
async fn relational_state_is_current(
    conn: &mut PgConnection,
    action: &ActionRow,
    definition: &DefinitionInputModel,
) -> Result<bool, sqlx::Error> {
    if action.arg_count as usize != definition.args.len()
        || action.return_count as usize != definition.returns.len()
    {
        return Ok(false);
    }
    let (need_args, need_returns) = (!definition.args.is_empty(), !definition.returns.is_empty());
    if !(need_args || need_returns) {
        return Ok(true);
    }
    let (has_args, has_returns): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM facade_argport WHERE action_id = $1),
                EXISTS (SELECT 1 FROM facade_returnport WHERE action_id = $1)",
    )
    .bind(action.id)
    .fetch_one(conn)
    .await?;
    Ok((has_args || !need_args) && (has_returns || !need_returns))
}

/// Django's `ManyToManyField.set`: drop the rows not wanted, add the missing ones.
async fn set_m2m(
    conn: &mut PgConnection,
    table: &str,
    owner_column: &str,
    target_column: &str,
    owner: i64,
    targets: &[i64],
) -> Result<(), sqlx::Error> {
    sqlx::query(&format!(
        "DELETE FROM {table} WHERE {owner_column} = $1 AND NOT ({target_column} = ANY($2))"
    ))
    .bind(owner)
    .bind(targets)
    .execute(&mut *conn)
    .await?;
    sqlx::query(&format!(
        "INSERT INTO {table} ({owner_column}, {target_column}) SELECT $1, unnest($2::bigint[])
         ON CONFLICT ({owner_column}, {target_column}) DO NOTHING"
    ))
    .bind(owner)
    .bind(targets)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The `is_test_for` targets that exist in the organization (`_resolve_test_targets`); ones
/// that match nothing are skipped with a warning (registration order is not guaranteed).
async fn resolve_test_targets(
    conn: &mut PgConnection,
    definition: &DefinitionInputModel,
    agent: &AgentIdentity,
) -> Result<Vec<i64>, sqlx::Error> {
    let mut resolved = vec![];
    let mut unmatched = vec![];
    for target in &definition.is_test_for {
        let matches: Vec<i64> = if let Some(hash) = target.hash.as_deref().filter(|h| !h.is_empty())
        {
            sqlx::query_scalar(
                "SELECT id FROM facade_action WHERE organization_id = $1 AND hash = $2",
            )
            .bind(agent.organization)
            .bind(hash)
            .fetch_all(&mut *conn)
            .await?
        } else {
            sqlx::query_scalar(
                "SELECT a.id FROM facade_action a JOIN authentikate_app app ON app.id = a.app_id
                  WHERE a.organization_id = $1 AND a.key = $2
                    AND (CASE WHEN $3::varchar IS NOT NULL AND $3 <> '' THEN app.identifier = $3 ELSE a.app_id = $4 END)
                    AND ($5::varchar IS NULL OR $5 = '' OR a.version = $5)",
            )
            .bind(agent.organization)
            .bind(&target.key)
            .bind(&target.app)
            .bind(agent.app)
            .bind(&target.version)
            .fetch_all(&mut *conn)
            .await?
        };
        if matches.is_empty() {
            unmatched.push(dump(target));
        }
        resolved.extend(matches);
    }
    if !unmatched.is_empty() {
        tracing::warn!("Action {} declares is_test_for targets that are not registered (skipped): {unmatched:?}", definition.key);
    }
    resolved.sort_unstable();
    resolved.dedup();
    Ok(resolved)
}

/// What a place of an implementation may name (RFC-2): its own agent's slot (`self.tips`), and
/// a workflow also a dependency's (`opentrons.tips`, `bench.holder`). A room owns no slots.
fn checked_place(input: &ImplementationInputModel, place: &str) -> Result<(), String> {
    match crate::place_requires::split(place) {
        Some((_, "")) | None => Err(format!("{place:?} names no slot ('<dependency>.<slot>')")),
        Some(("self", _)) => Ok(()),
        Some(_) if input.execution != Execution::WORKFLOW => Err(format!(
            "{place:?}: a plain action names only its own slots ('self.<slot>')"
        )),
        Some((owner, _)) if input.dependencies.iter().any(|d| d.key == owner) => Ok(()),
        Some((owner, _)) => Err(format!(
            "{owner:?} is neither a dependency of it nor `self`: depend on a thing that has the slot"
        )),
    }
}

/// Where its dependencies must be (RFC-2): see [`checked_place`]. `AT` names a thing it depends
/// on, so only a workflow has one.
fn checked_place_requires(input: &ImplementationInputModel) -> Result<Option<Value>, Refusal> {
    let Some(requirements) = input.place_requires.as_ref().filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    let keys: Vec<&str> = input.dependencies.iter().map(|d| d.key.as_str()).collect();
    for requirement in requirements {
        let refuse = |why: String| Refusal::Invalid(format!("{}: {why}", input.interface));
        if requirement.kind != "AT" {
            return Err(refuse(format!(
                "a place requirement is AT, not {:?}",
                requirement.kind
            )));
        }
        if !keys.contains(&requirement.thing.as_str()) {
            return Err(refuse(format!(
                "`At` marks {:?}, not a dependency of it",
                requirement.thing
            )));
        }
        checked_place(
            input,
            &format!("{}.{}", requirement.owner, requirement.slot),
        )
        .map_err(refuse)?;
    }
    Ok(Some(dump(requirements)))
}

/// The routes it moves things along (RFC-2): each carried by one of its dependencies, between
/// places [`checked_place`] allows; only a multi route names a family member (`rack[*]`).
fn checked_routes(input: &ImplementationInputModel) -> Result<Option<Value>, Refusal> {
    let Some(routes) = input.routes.as_ref().filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    for route in routes {
        let refuse = |why: String| {
            Refusal::Invalid(format!("{}: route {:?} {why}", input.interface, route.key))
        };
        if input.execution != Execution::WORKFLOW {
            return Err(refuse("moves things, which only a workflow does".into()));
        }
        if !input.dependencies.iter().any(|d| d.key == route.mover) {
            return Err(refuse(format!(
                "is carried by {:?}, not a dependency",
                route.mover
            )));
        }
        for place in [&route.source, &route.target] {
            checked_place(input, place).map_err(&refuse)?;
        }
        if route.multi != (route.source.contains("[*]") || route.target.contains("[*]")) {
            return Err(refuse(
                "names a family ('[*]') if, and only if, it is multi".into(),
            ));
        }
    }
    Ok(Some(dump(routes)))
}

/// Whom it teaches what (RFC-2): its `Teaching` argument names the two slots (a dict), it returns
/// `handle` (and `points`), and what the mover's state must hold reads one of its states.
fn checked_teaches(input: &ImplementationInputModel) -> Result<Option<Value>, Refusal> {
    let Some(teaches) = input.teaches.as_ref() else {
        return Ok(None);
    };
    let refuse = |why: String| Refusal::Invalid(format!("{}: {why}", input.interface));
    let definition = &input.definition;
    if !definition
        .args
        .iter()
        .any(|a| a.key == teaches.port && a.kind == PortKind::DICT)
    {
        return Err(refuse(format!(
            "it teaches through {:?}, which is no dict argument of it",
            teaches.port
        )));
    }
    if !definition
        .returns
        .iter()
        .any(|r| r.key == "handle" && r.kind == PortKind::STRING)
    {
        return Err(refuse(
            "a teaching action returns `handle`, a string".into(),
        ));
    }
    for requirement in &teaches.requires {
        if requirement.state.is_empty() || !requirement.path.starts_with('/') {
            return Err(refuse(format!(
                "a route's state requirement names a state and a path from '/', not {:?} {:?}",
                requirement.state, requirement.path
            )));
        }
    }
    Ok(Some(dump(teaches)))
}

/// The dependencies a person picks one agent for, whatever was declared: whose slots it asks for,
/// its things, and what its places and routes name. A slot is one place, and a route was taught
/// to one robot: another agent offering the same is no answer.
fn picked_by_person(input: &ImplementationInputModel) -> HashSet<&str> {
    let owner = |place: &'_ str| -> Option<String> {
        crate::place_requires::split(place).map(|(owner, _)| owner.to_owned())
    };
    let mut named: HashSet<String> = HashSet::new();
    for route in input.routes.iter().flatten() {
        named.insert(route.mover.clone());
        named.extend(owner(&route.source));
        named.extend(owner(&route.target));
    }
    for requirement in input.place_requires.iter().flatten() {
        named.insert(requirement.thing.clone());
        named.insert(requirement.owner.clone());
    }
    input
        .dependencies
        .iter()
        .filter(|d| {
            d.thing.is_some()
                || d.slots.as_ref().is_some_and(|slots| !slots.is_empty())
                || named.contains(&d.key)
        })
        .map(|d| d.key.as_str())
        .collect()
}

/// Upsert the implementation's declared dependencies by `(implementation, key)` (`_sync_dependencies`),
/// and delete the keys it no longer declares: an assign resolves every row it finds.
/// Every field the declaration carries is written, except `assign_policy`: nothing picks agents by
/// it, so it is not stored.
async fn sync_dependencies(
    conn: &mut PgConnection,
    implementation: i64,
    input: &ImplementationInputModel,
) -> Result<(), sqlx::Error> {
    let dependencies = &input.dependencies;
    let picked = picked_by_person(input);
    for dependency in dependencies {
        let one = picked.contains(dependency.key.as_str());
        let auto_resolvable = dependency.auto_resolvable && !one;
        let (min, max) = if one {
            (
                dependency.min_viable_instances.map(|min| min.min(1)),
                Some(1),
            )
        } else {
            (
                dependency.min_viable_instances,
                dependency.max_viable_instances,
            )
        };
        let action_demands = dump(&dependency.action_dependencies.clone().unwrap_or_default());
        let state_demands = dump(&dependency.state_dependencies.clone().unwrap_or_default());
        let thing: Option<serde_json::Value> = dependency
            .thing
            .as_ref()
            .map(|design| serde_json::to_value(design).expect("a design serializes"));
        let slots: Option<serde_json::Value> = dependency
            .slots
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(dump);
        let locks: Option<serde_json::Value> = dependency
            .locks
            .as_ref()
            .filter(|l| !l.is_empty())
            .map(dump);
        let updated = sqlx::query(
            "UPDATE facade_dependency SET action_demands = $3, state_demands = $4, app_filter = $5, version_filter = $6,
                    min_viable_instances = $7, max_viable_instances = $8, auto_resolvable = $9,
                    optional = $10, description = $11, manual = $12, thing = $13, slots = $14, locks = $15
              WHERE id = (SELECT id FROM facade_dependency WHERE implementation_id = $1 AND key = $2 ORDER BY id LIMIT 1)",
        )
        .bind(implementation)
        .bind(&dependency.key)
        .bind(&action_demands)
        .bind(&state_demands)
        .bind(&dependency.app)
        .bind(&dependency.version)
        .bind(min)
        .bind(max)
        .bind(auto_resolvable)
        .bind(dependency.optional)
        .bind(&dependency.description)
        .bind(dependency.manual.unwrap_or(true))
        .bind(&thing)
        .bind(&slots)
        .bind(&locks)
        .execute(&mut *conn)
        .await?;
        if updated.rows_affected() == 0 {
            sqlx::query(
                "INSERT INTO facade_dependency
                     (key, action_demands, state_demands, auto_resolvable, app_filter,
                      version_filter, optional, description, min_viable_instances,
                      max_viable_instances, implementation_id, manual, thing, slots, locks)
                 VALUES ($2, $3, $4, $9, $5, $6, $10, $11, $7, $8, $1, $12, $13, $14, $15)",
            )
            .bind(implementation)
            .bind(&dependency.key)
            .bind(&action_demands)
            .bind(&state_demands)
            .bind(&dependency.app)
            .bind(&dependency.version)
            .bind(min)
            .bind(max)
            .bind(auto_resolvable)
            .bind(dependency.optional)
            .bind(&dependency.description)
            .bind(dependency.manual.unwrap_or(true))
            .bind(&thing)
            .bind(&slots)
            .bind(&locks)
            .execute(&mut *conn)
            .await?;
        }
    }
    let keys: Vec<&str> = dependencies.iter().map(|d| d.key.as_str()).collect();
    let stale: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_dependency WHERE implementation_id = $1 AND NOT (key = ANY($2))",
    )
    .bind(implementation)
    .bind(&keys)
    .fetch_all(&mut *conn)
    .await?;
    delete_dependencies(conn, &stale).await?;
    Ok(())
}

/// A registered implementation: its row and the diagnostics stored on it.
#[derive(Debug)]
pub struct Registered {
    pub id: i64,
    pub diagnostics: Vec<Diagnostic>,
}

/// Register one implementation (and its action) for the agent (`_create_implementation`).
pub async fn create_implementation(
    conn: &mut PgConnection,
    input: &ImplementationInputModel,
    agent: &AgentIdentity,
    prefetch: &mut Prefetch,
    on_commit: &mut OnCommit,
) -> Result<Registered, Refusal> {
    let definition = &input.definition;
    let scope = infer_action_scope(definition).value();
    let idempotent = validate_qualifiers(definition, input.effects)?;
    check_descriptor_keys(conn, definition).await?;
    check_formula_descriptors(conn, input).await?;
    let estimated_runtime = input.estimated_runtime.as_ref().map(dump);
    let estimated_runtime_path = input
        .estimated_runtime
        .as_ref()
        .map(|estimate| estimate.compile())
        .transpose()
        .map_err(|e| Refusal::Invalid(e.0))?;
    let estimated_runtime_port = input
        .estimated_runtime
        .as_ref()
        .and_then(|estimate| estimate.port());
    let mut diagnostics = collect_diagnostics(
        conn,
        definition,
        agent.organization,
        input.optimistics.as_deref(),
    )
    .await?;
    let stored_diagnostics = dump_diagnostics(&diagnostics);

    let (mut action, definition_changed) =
        upsert_action(conn, definition, agent, scope, idempotent, prefetch).await?;

    // Qualifiers are not part of the hash: synced on every registration.
    if action.pure != definition.pure
        || action.idempotent != idempotent
        || action.kind != definition.kind.value()
    {
        sqlx::query("UPDATE facade_action SET pure = $2, idempotent = $3, kind = $4 WHERE id = $1")
            .bind(action.id)
            .bind(definition.pure)
            .bind(idempotent)
            .bind(definition.kind.value())
            .execute(&mut *conn)
            .await?;
        action.pure = definition.pure;
        action.idempotent = idempotent;
        action.kind = definition.kind.value().to_owned();
    }

    // Every register, not only when the definition changed: hints, test targets
    // and collections are not part of it, and a change to them alone must still land.
    let protocols = action_protocols(conn, definition, agent.organization).await?;
    set_m2m(
        conn,
        "facade_action_protocols",
        "action_id",
        "protocol_id",
        action.id,
        &protocols,
    )
    .await?;
    // Likewise the action's own bloks: not part of the hash, the latest registration's. Their
    // findings are stored on their bloks and handed back with the implementation's.
    diagnostics
        .extend(sync_action_bloks(conn, agent, action.id, definition, &input.dependencies).await?);

    let targets = resolve_test_targets(conn, definition, agent).await?;
    set_m2m(
        conn,
        "facade_action_is_test_for",
        "from_action_id",
        "to_action_id",
        action.id,
        &targets,
    )
    .await?;
    let mut collections = vec![];
    for name in &definition.collections {
        // By `(organization, name)`: a collection is its organization's, never shared.
        collections.push(
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO facade_collection (name, description, creator_id, organization_id)
                 VALUES ($1, '', $2, $3)
                 ON CONFLICT (organization_id, name) DO UPDATE SET name = excluded.name
                 RETURNING id",
            )
            .bind(name)
            .bind(agent.user)
            .bind(agent.organization)
            .fetch_one(&mut *conn)
            .await?,
        );
    }
    set_m2m(
        conn,
        "facade_action_collections",
        "action_id",
        "collection_id",
        action.id,
        &collections,
    )
    .await?;

    if definition_changed || !relational_state_is_current(conn, &action, definition).await? {
        rebuild_relational_ports(conn, &mut action, definition).await?;
        prefetch
            .actions
            .insert((action.key.clone(), action.version.clone()), action.clone());
    }

    // The provenance audience: declared, or derived once from the stored ports.
    let audience = match &input.provenance_audience {
        Some(declared) => Some(dump(declared)),
        None => Some(audience::derive_from_action(
            action.args.as_array().map_or(&[][..], Vec::as_slice),
            action.returns.as_array().map_or(&[][..], Vec::as_slice),
        ))
        .filter(|a| !a.is_empty())
        .map(|a| dump(&a)),
    };

    let existing = prefetch.implementations.get(&input.interface).cloned();
    let (implementation, created) = match existing {
        Some(existing) => {
            let mut recreate = false;
            if existing.action_id != action.id {
                let count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM facade_implementation WHERE action_id = $1",
                )
                .bind(existing.action_id)
                .fetch_one(&mut *conn)
                .await?;
                if count == 1 {
                    // Django deletes the old action, which cascades to this very implementation;
                    // the `save()` that follows finds no row to update and inserts it again
                    // under the same id.
                    for deleted in delete_actions(conn, &[existing.action_id]).await? {
                        recreate |= deleted.id == existing.id;
                        on_commit.push(Signal::ImplementationDeleted {
                            id: deleted.id,
                            agent_id: deleted.agent_id,
                        });
                    }
                }
            }
            if recreate {
                sqlx::query(
                    "INSERT INTO facade_implementation
                         (id, interface, higher_order_config, created_at,
                          diagnostics, needs_token, provenance_audience, effects, execution,
                          code_hash, action_id, agent_id, higher_order_for_id, estimated_runtime,
                          estimated_runtime_path, estimated_runtime_port)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
                )
                .bind(existing.id)
                .bind(&existing.interface)
                .bind(&existing.higher_order_config)
                .bind(existing.created_at)
                .bind(&stored_diagnostics)
                .bind(input.needs_token)
                .bind(&audience)
                .bind(input.effects.value())
                .bind(input.execution.value())
                .bind(&input.code_hash)
                .bind(action.id)
                .bind(agent.id)
                // Nulled by the cascade only if it pointed at a row that went with the action.
                .bind(existing.higher_order_for_id)
                .bind(&estimated_runtime)
                .bind(&estimated_runtime_path)
                .bind(&estimated_runtime_port)
                .execute(&mut *conn)
                .await?;
            } else {
                sqlx::query(
                    "UPDATE facade_implementation SET action_id = $2, needs_token = $3,
                            provenance_audience = $4, effects = $5, execution = $6, code_hash = $7, diagnostics = $8,
                            estimated_runtime = $9, estimated_runtime_path = $10, estimated_runtime_port = $11, updated_at = now()
                      WHERE id = $1",
                )
                .bind(existing.id)
                .bind(action.id)
                .bind(input.needs_token)
                .bind(&audience)
                .bind(input.effects.value())
                .bind(input.execution.value())
                .bind(&input.code_hash)
                .bind(&stored_diagnostics)
                .bind(&estimated_runtime)
                .bind(&estimated_runtime_path)
                .bind(&estimated_runtime_port)
                .execute(&mut *conn)
                .await?;
            }
            prefetch.implementations.insert(
                input.interface.clone(),
                ImplementationRow {
                    action_id: action.id,
                    ..existing.clone()
                },
            );
            (existing.id, recreate)
        }
        None => {
            let row: ImplementationRow = sqlx::query_as(
                "INSERT INTO facade_implementation
                     (interface, diagnostics, needs_token, provenance_audience, effects,
                      execution, code_hash, action_id, agent_id, estimated_runtime,
                      estimated_runtime_path, estimated_runtime_port)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                 RETURNING id, interface, action_id, higher_order_config, higher_order_for_id, created_at",
            )
            .bind(&input.interface)
            .bind(&stored_diagnostics)
            .bind(input.needs_token)
            .bind(&audience)
            .bind(input.effects.value())
            .bind(input.execution.value())
            .bind(&input.code_hash)
            .bind(action.id)
            .bind(agent.id)
            .bind(&estimated_runtime)
            .bind(&estimated_runtime_path)
            .bind(&estimated_runtime_port)
            .fetch_one(&mut *conn)
            .await?;
            let id = row.id;
            prefetch
                .implementations
                .insert(input.interface.clone(), row);
            (id, true)
        }
    };
    on_commit.push(Signal::ImplementationSaved {
        id: implementation,
        created,
    });

    sync_dependencies(conn, implementation, input).await?;
    sync_fits(conn, implementation, input).await?;
    let place_requires = checked_place_requires(input)?;
    let routes = checked_routes(input)?;
    let teaches = checked_teaches(input)?;
    sqlx::query(
        "UPDATE facade_implementation SET place_requires = $2, routes = $3, teaches = $4 WHERE id = $1",
    )
    .bind(implementation)
    .bind(&place_requires)
    .bind(&routes)
    .bind(&teaches)
        .execute(&mut *conn)
        .await?;

    // What a task may do beyond what it declared: refused at run time unless set here and
    // granted to the agent's token too.
    sqlx::query(
        "UPDATE facade_implementation SET dynamic_asks = $2, dynamic_calls = $3, dynamic_informs = $4
          WHERE id = $1",
    )
    .bind(implementation)
    .bind(input.dynamic_asks.unwrap_or(false))
    .bind(input.dynamic_calls.unwrap_or(false))
    .bind(input.dynamic_informs.unwrap_or(false))
    .execute(&mut *conn)
    .await?;
    diagnostics.extend(
        crate::registration::sync_implementation_interactions(
            conn,
            agent,
            implementation,
            &input.interface,
            input.asks.as_deref().unwrap_or_default(),
            input.informs.as_deref().unwrap_or_default(),
        )
        .await?,
    );

    // The locks it takes while it runs: the agent's declared locks, by key. A key the agent does
    // not declare is not a lock the server can show; the runtime enforces them regardless.
    let keys = input.locks.clone().unwrap_or_default();
    let locks: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM facade_lock WHERE agent_id = $1 AND key = ANY($2)")
            .bind(agent.id)
            .bind(&keys)
            .fetch_all(&mut *conn)
            .await?;
    if locks.len() < keys.len() {
        tracing::warn!(
            implementation,
            "implementation {} requires locks its agent does not declare",
            input.interface
        );
    }
    set_m2m(
        conn,
        "facade_implementation_required_locks",
        "implementation_id",
        "lock_id",
        implementation,
        &locks,
    )
    .await?;

    if let Some(manipulates) = input.manipulates.as_ref().filter(|m| !m.is_empty()) {
        let states: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM facade_state WHERE agent_id = $1 AND interface = ANY($2)",
        )
        .bind(agent.id)
        .bind(manipulates)
        .fetch_all(&mut *conn)
        .await?;
        set_m2m(
            conn,
            "facade_implementation_manipulates",
            "implementation_id",
            "state_id",
            implementation,
            &states,
        )
        .await?;
    }

    Ok(Registered {
        id: implementation,
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Slots, things, and what a route or a place names: one agent, whatever was declared.
    #[test]
    fn a_person_picks_who_a_place_is_on() {
        let input: ImplementationInputModel = serde_json::from_value(serde_json::json!({
            "interface": "load",
            "definition": {"key": "load", "name": "Load", "kind": "FUNCTION", "args": [], "returns": []},
            "dependencies": [
                {"key": "arm", "auto_resolvable": true, "action_dependencies": []},
                {"key": "scope", "auto_resolvable": true, "action_dependencies": []},
                {"key": "rack", "auto_resolvable": true, "action_dependencies": [],
                 "slots": [{"name": "place"}]},
                {"key": "stitcher", "auto_resolvable": true, "action_dependencies": []},
            ],
            "routes": [{"key": "over", "mover": "arm", "source": "self.in", "target": "scope.stage"}],
        }))
        .unwrap();
        let mut picked: Vec<&str> = picked_by_person(&input).into_iter().collect();
        picked.sort_unstable();
        assert_eq!(picked, ["arm", "rack", "scope"]);
    }
}
