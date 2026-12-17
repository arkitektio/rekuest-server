//! A person's agent (kind `HUMAN`): nothing is delivered to it, its work waits in the person's
//! inbox, and the person reports through GraphQL. A report becomes the frames an agent would
//! send and goes the way a hook's do ([`message_router::route`]).

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::backend::{BackendError, BackendResult};
use crate::context::Context;
use crate::message_router::{self, RouteError};
use crate::messages::AgentFrame;
use rekuest_core::inputs::{
    ActionDependencyInputModel, ImplementationInputModel, ReturnPortInputModel,
};
use rekuest_core::values::validate_assignment_args;

/// What a person says about a task in their inbox.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HumanReport {
    /// They are on it.
    Start,
    /// Done, with the action's returns.
    Complete {
        #[serde(default)]
        returns: Map<String, Value>,
    },
    /// They will not do it.
    Decline {
        #[serde(default)]
        reason: Option<String>,
    },
}

#[derive(sqlx::FromRow)]
struct Mine {
    agent: i64,
    started: bool,
    returns: Option<Value>,
}

/// Report on `task` as `user`: only a task on the user's own human agent in `organization`.
pub async fn report(
    ctx: &Context,
    user: i64,
    organization: i64,
    task: i64,
    report: &HumanReport,
) -> BackendResult<()> {
    let mine: Option<Mine> = sqlx::query_as(
        "SELECT a.id AS agent, t.picked_up_at IS NOT NULL AS started, ac.returns
           FROM facade_task t
           JOIN facade_agent a ON a.id = t.agent_id
           JOIN facade_implementation i ON i.id = t.implementation_id
           JOIN facade_action ac ON ac.id = i.action_id
          WHERE t.id = $1 AND t.is_done = false AND a.kind = 'HUMAN'
            AND a.user_id = $2 AND a.organization_id = $3",
    )
    .bind(task)
    .bind(user)
    .bind(organization)
    .fetch_optional(&ctx.db)
    .await?;
    let Some(mine) = mine else {
        return Err(not_yours(task));
    };

    let id = task.to_string();
    let mut frames = vec![];
    if !mine.started {
        frames.push(json!({"type": "STARTED", "task": id}));
    }
    match report {
        HumanReport::Start => {}
        HumanReport::Complete { returns } => {
            let ports: Vec<ReturnPortInputModel> = mine
                .returns
                .and_then(|r| serde_json::from_value(r).ok())
                .unwrap_or_default();
            validate_assignment_args(&ports, returns).map_err(|e| {
                BackendError::Refused(format!("The returns do not fit the action: {e}"))
            })?;
            frames.push(json!({"type": "YIELD", "task": id, "returns": returns}));
            frames.push(json!({"type": "COMPLETED", "task": id}));
        }
        HumanReport::Decline { reason } => {
            let error = reason
                .as_deref()
                .filter(|r| !r.is_empty())
                .unwrap_or("Declined");
            frames.push(json!({"type": "FAILED", "task": id, "error": error}));
        }
    }
    for frame in frames {
        route(ctx, mine.agent, frame).await?;
    }
    Ok(())
}

fn not_yours(task: i64) -> BackendError {
    BackendError::Forbidden(format!("Task {task} is not open in your inbox"))
}

/// The provenance token of `task`, for the person to present to a service (mikro) while doing
/// it, from the client they present it with (`presenter`, its `client_id`). Minted afresh from
/// the task's caller, as a task sent again is. None when no token is minted for it.
pub async fn token(
    ctx: &Context,
    user: i64,
    organization: i64,
    task: i64,
    presenter: &str,
) -> BackendResult<Option<String>> {
    let mine: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_task t JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.id = $1 AND t.is_done = false AND a.kind = 'HUMAN'
            AND a.user_id = $2 AND a.organization_id = $3)",
    )
    .bind(task)
    .bind(user)
    .bind(organization)
    .fetch_one(&ctx.db)
    .await?;
    if !mine {
        return Err(not_yours(task));
    }
    crate::persist::reconcile::redispatch_token_as(ctx, task, Some(presenter))
        .await
        .map_err(BackendError::Refused)
}

async fn route(ctx: &Context, agent: i64, mut frame: Value) -> BackendResult<()> {
    frame["id"] = json!(uuid::Uuid::new_v4().to_string());
    let frame: AgentFrame = serde_json::from_value(frame)
        .map_err(|e| BackendError::Refused(format!("Invalid report: {e}")))?;
    match message_router::route(ctx, agent, &frame, None).await {
        Ok(_) => Ok(()),
        Err(RouteError::Refused(reason)) => Err(BackendError::Refused(reason)),
        Err(RouteError::Database(e)) => Err(BackendError::Database(e)),
        Err(e) => Err(BackendError::Refused(e.to_string())),
    }
}

/// Why a person cannot take on a dependency, or None when they can. `manual` is the
/// dependency's own say (`AgentDependencyInput.manual`), the demands are its stored JSON.
pub fn manual_refusal(
    manual: bool,
    action_demands: &Value,
    state_demands: &Value,
    slots: &Value,
) -> Option<String> {
    if !manual {
        return Some("It must not be done by hand".into());
    }
    if slots.as_array().is_some_and(|s| !s.is_empty()) {
        return Some(
            "It needs slots or locks of the agent that does it, and a person has none".into(),
        );
    }
    let reads_state = state_demands.as_array().into_iter().flatten().any(|slot| {
        !slot
            .get("optional")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    if reads_state {
        return Some("It reads the state of the agent that does it".into());
    }
    match implementations_for(action_demands) {
        Ok(implementations) if implementations.is_empty() => Some("It names nothing to do".into()),
        Ok(_) => None,
        Err(reason) => Some(reason),
    }
}

/// One implementation per action slot, from the definition the app sent along with the demand.
/// The action keeps the key the slot is looked up by: the demand's key, else the slot's.
pub fn implementations_for(
    action_demands: &Value,
) -> Result<Vec<ImplementationInputModel>, String> {
    let slots: Vec<ActionDependencyInputModel> = serde_json::from_value(action_demands.clone())
        .map_err(|e| format!("Its demands do not parse: {e}"))?;
    let mut implementations = vec![];
    for slot in slots {
        let Some(definition) = slot.definition else {
            return Err(format!(
                "Its action {} is not described in full (the app's arkitekt-spec is too old)",
                slot.key
            ));
        };
        let mut definition = *definition;
        let demand = slot.demand.unwrap_or_default();
        // Every person's actions live in one app: a version of its own per definition keeps
        // two workflows' `load` apart. A demand by hash names the action exactly: kept as is.
        if demand.hash.as_deref().filter(|h| !h.is_empty()).is_none() {
            definition.key = demand
                .key
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| slot.key.clone());
            definition.version = format!("manual-{}", &definition.unique_hash()[..12]);
        }
        // Never the built-ins' interfaces (`review`, `todo`): the key with its version.
        let interface = format!("{}@{}", definition.key, &definition.unique_hash()[..12]);
        let implementation: ImplementationInputModel = serde_json::from_value(json!({
            "interface": interface,
            "definition": definition,
        }))
        .map_err(|e| {
            format!(
                "Its action {} does not make an implementation: {e}",
                slot.key
            )
        })?;
        implementations.push(implementation);
    }
    Ok(implementations)
}

#[derive(sqlx::FromRow)]
struct DependencyRow {
    manual: bool,
    action_demands: Value,
    state_demands: Value,
    slots: Option<Value>,
}

/// What `dependency` asks for, as implementations a person in `organization` can take on.
pub async fn dependency_implementations(
    ctx: &Context,
    organization: i64,
    dependency: i64,
) -> BackendResult<Vec<ImplementationInputModel>> {
    let row: Option<DependencyRow> = sqlx::query_as(
        "SELECT d.manual, d.action_demands, d.state_demands, COALESCE(d.slots, d.locks) AS slots
           FROM facade_dependency d
           JOIN facade_implementation i ON i.id = d.implementation_id
           JOIN facade_agent a ON a.id = i.agent_id
          WHERE d.id = $1 AND a.organization_id = $2",
    )
    .bind(dependency)
    .bind(organization)
    .fetch_optional(&ctx.db)
    .await?;
    let Some(row) = row else {
        return Err(BackendError::Refused(format!(
            "Unknown dependency {dependency}"
        )));
    };
    let slots = row.slots.unwrap_or(Value::Null);
    if let Some(reason) =
        manual_refusal(row.manual, &row.action_demands, &row.state_demands, &slots)
    {
        return Err(BackendError::Refused(format!(
            "This cannot be done by hand: {reason}"
        )));
    }
    implementations_for(&row.action_demands).map_err(BackendError::Refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(definition: Option<Value>) -> Value {
        json!([{"key": "move", "demand": {"key": "move"}, "definition": definition}])
    }

    #[test]
    fn a_person_takes_on_what_is_described_in_full() {
        let described = slot(Some(
            json!({"key": "other", "name": "Move", "kind": "FUNCTION"}),
        ));
        assert_eq!(
            manual_refusal(true, &described, &json!([]), &Value::Null),
            None
        );
        let implementations = implementations_for(&described).unwrap();
        // The action keeps the key the slot is looked up by, in a version of its own.
        assert_eq!(implementations[0].definition.key, "move");
        assert!(implementations[0].definition.version.starts_with("manual-"));
        assert!(implementations[0].interface.starts_with("move@"));
    }

    #[test]
    fn but_not_what_forbids_it_reads_state_or_is_not_described() {
        let described = slot(Some(
            json!({"key": "move", "name": "Move", "kind": "FUNCTION"}),
        ));
        assert!(manual_refusal(false, &described, &json!([]), &Value::Null).is_some());
        let state = json!([{"key": "pose", "optional": false}]);
        assert!(manual_refusal(true, &described, &state, &Value::Null).is_some());
        assert!(manual_refusal(true, &slot(None), &json!([]), &Value::Null).is_some());
        assert!(manual_refusal(true, &json!([]), &json!([]), &Value::Null).is_some());
    }
}
