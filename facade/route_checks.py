"""What a mover's state must hold to carry along a taught route (RFC-2), tested on what it last
reported. Advisory: shown in the forecast, the mover tests it again when it moves."""

import json

from facade import logic, models
from facade.json_types import JSON, JSONObject


def _at(document: JSON, path: str) -> tuple[bool, JSON]:
    """Whether an RFC 6901 pointer names a value, and the value."""
    for token in path.split("/")[1:]:
        token = token.replace("~1", "/").replace("~0", "~")
        if isinstance(document, dict) and token in document:
            document = document[token]
        elif (
            isinstance(document, list)
            and token.isdigit()
            and int(token) < len(document)
        ):
            document = document[int(token)]
        else:
            return False, None
    return True, document


def _holds(exists: bool, found: JSON, operator: str, value: JSON) -> bool:
    if operator == "EXISTS":
        return exists == (value is not False)
    if not exists:
        return False
    match operator:
        case "EQUALS" | "MATCHES":
            return found == value
        case "NOT_EQUALS":
            return found != value
        case "GTE" | "LTE":
            if not (
                isinstance(found, (int, float)) and isinstance(value, (int, float))
            ):
                return False
            return found >= value if operator == "GTE" else found <= value
        case "CONTAINS":
            return isinstance(found, list) and value in found
        case "IN" | "NOT_IN":
            return isinstance(value, list) and (found in value) == (operator == "IN")
    return False


def unmet(mover: str, route: str, requires: list[JSONObject]) -> list[str]:
    """Why the mover cannot carry along ``route`` now, by its last reported state."""
    agent = models.Agent.objects.filter(id=mover).first()
    if agent is None:
        return []
    try:
        states: dict[str, JSON] = logic.get_latest_state(agent)["states"]
    except ValueError:
        states = {}
    reasons = []
    for requirement in requires:
        state, path = (
            str(requirement.get("state", "")),
            str(requirement.get("path", "")),
        )
        operator, value = str(requirement.get("operator", "")), requirement.get("value")
        if state not in states:
            reasons.append(
                f"{agent.name}'s route {route}: its state {state!r} is unknown."
            )
            continue
        exists, found = _at(states[state], path)
        if not _holds(exists, found, operator, value):
            now = json.dumps(found) if exists else "missing"
            reasons.append(
                f"{agent.name}'s route {route} needs {state}{path} {operator} "
                f"{json.dumps(value)} (now {now})."
            )
    return reasons
