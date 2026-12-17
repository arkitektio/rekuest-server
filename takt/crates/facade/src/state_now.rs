//! What an agent's state holds now, as far as it said (Python's `get_latest_state`): the newest
//! snapshot of its latest session and the updates after it. Nothing stores the value, so this
//! replays it: for a check now and then (a slot's `reachable_when`), not for every task.

use serde_json::Value;
use sqlx::PgConnection;

use rekuest_core::enums::DescriptorOperator as Operator;
use rekuest_core::inputs::RouteStateRequirementInputModel as Requirement;

/// The value of `agent`'s state `interface`; None when it reported none.
pub async fn value(
    conn: &mut PgConnection,
    agent: i64,
    interface: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let snapshot: Option<(i64, i64, i32, Value)> = sqlx::query_as(
        "SELECT n.state_id, n.session_id, n.global_rev, n.value
           FROM facade_snapshot n JOIN facade_state s ON s.id = n.state_id
          WHERE s.agent_id = $1 AND s.interface = $2
            AND n.session_id = (SELECT id FROM facade_session WHERE agent_id = $1
                                 ORDER BY created_at DESC LIMIT 1)
          ORDER BY n.global_rev DESC, n.id DESC LIMIT 1",
    )
    .bind(agent)
    .bind(interface)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((state, session, revision, mut value)) = snapshot else {
        return Ok(None);
    };
    let updates: Vec<Value> = sqlx::query_scalar(
        "SELECT ops FROM facade_patch
          WHERE state_id = $1 AND session_id = $2 AND global_rev > $3 ORDER BY global_rev, id",
    )
    .bind(state)
    .bind(session)
    .bind(revision)
    .fetch_all(&mut *conn)
    .await?;
    for ops in updates {
        // An update applies whole or (a broken history) not at all.
        if let Err(error) = apply(&mut value, ops) {
            tracing::warn!(agent, interface, %error, "an update of the state does not apply");
        }
    }
    Ok(Some(value))
}

/// One update (RFC 6902) on top of a state's value.
fn apply(value: &mut Value, ops: Value) -> Result<(), String> {
    let patch: json_patch::Patch = serde_json::from_value(ops).map_err(|e| e.to_string())?;
    json_patch::patch(value, &patch).map_err(|e| e.to_string())
}

/// Equal as JSON says it: `1` is `1.0`.
fn same(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

/// Whether `found`, what the state holds at the path, meets `operator` and `value`
/// (`route_checks._holds`).
fn holds(found: Option<&Value>, operator: Operator, value: &Value) -> bool {
    if operator == Operator::EXISTS {
        return found.is_some() == (value != &Value::Bool(false));
    }
    let Some(found) = found else {
        return false;
    };
    let among = |list: &Value, one: &Value| {
        list.as_array()
            .map(|list| list.iter().any(|item| same(item, one)))
    };
    match operator {
        Operator::EQUALS | Operator::MATCHES => same(found, value),
        Operator::NOT_EQUALS => !same(found, value),
        Operator::GTE => matches!((found.as_f64(), value.as_f64()), (Some(a), Some(b)) if a >= b),
        Operator::LTE => matches!((found.as_f64(), value.as_f64()), (Some(a), Some(b)) if a <= b),
        Operator::CONTAINS => among(found, value) == Some(true),
        Operator::IN => among(value, found) == Some(true),
        Operator::NOT_IN => among(value, found) == Some(false),
        _ => false,
    }
}

/// What of `requires` the agent's state does not hold, each as `Stage/position must be "load"
/// (now "imaging")`.
pub async fn unmet(
    conn: &mut PgConnection,
    agent: i64,
    requires: &[Requirement],
) -> Result<Vec<String>, sqlx::Error> {
    let mut unmet = vec![];
    for Requirement {
        state,
        path,
        operator,
        value: wanted,
    } in requires
    {
        let held = value(conn, agent, state).await?;
        let found = held.as_ref().and_then(|held| held.pointer(path));
        if holds(found, *operator, wanted) {
            continue;
        }
        let must = match operator {
            Operator::EQUALS | Operator::MATCHES => format!("be {wanted}"),
            Operator::NOT_EQUALS => format!("not be {wanted}"),
            Operator::GTE => format!("be at least {wanted}"),
            Operator::LTE => format!("be at most {wanted}"),
            Operator::CONTAINS => format!("contain {wanted}"),
            Operator::IN => format!("be one of {wanted}"),
            Operator::NOT_IN => format!("be none of {wanted}"),
            Operator::EXISTS if wanted == &Value::Bool(false) => "be absent".into(),
            _ => "be there".into(),
        };
        let now = match (&held, found) {
            (None, _) => "not reported".into(),
            (_, None) => "now missing".into(),
            (_, Some(found)) => format!("now {found}"),
        };
        unmet.push(format!("{state}{path} must {must} ({now})"));
    }
    Ok(unmet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_update_applies_as_agents_write_it() {
        let mut state = json!({"position": "load", "busy": true});
        // A `remove` carries the value it removed.
        let ops = json!([{"op": "remove", "path": "/busy", "value": true},
                         {"op": "replace", "path": "/position", "value": "imaging", "old_value": "load"}]);
        apply(&mut state, ops).unwrap();
        assert_eq!(state, json!({"position": "imaging"}));
    }

    #[test]
    fn a_value_meets_its_operator() {
        let at = json!("load");
        assert!(holds(Some(&at), Operator::EQUALS, &json!("load")));
        assert!(!holds(Some(&at), Operator::NOT_IN, &json!(["load"])));
        assert!(holds(Some(&json!(1)), Operator::EQUALS, &json!(1.0)));
        assert!(holds(Some(&json!(2)), Operator::GTE, &json!(1.5)));
        assert!(!holds(Some(&at), Operator::GTE, &json!(1)));
        assert!(!holds(None, Operator::NOT_EQUALS, &json!("load")));
        assert!(holds(None, Operator::EXISTS, &json!(false)));
    }
}
