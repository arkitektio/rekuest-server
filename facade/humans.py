"""A person's agent (kind HUMAN): one per user and organization, under the server's own
client ``rekuest:human``. Nothing is delivered to it; the person reads their inbox and reports
here. It comes with ``review``, ``todo``, ``perform`` (a mikro protocol) and ``meet``, which anyone in the
organization may send them, and
implements a dependency only when the person takes it on themselves ("Do it myself")."""

from authentikate.models import App, Client, Release

from facade import enums, models, takt, takt_api
from facade.caller_context import CallerContext
from facade.json_types import JSONObject
from rekuest.contract import ADMIN, COORDINATOR
from rekuest_core.enums import ActionKind
from rekuest_core.inputs.models import (
    ArgPortInputModel,
    DefinitionInputModel,
    ImplementationInputModel,
    ReturnPortInputModel,
)

CLIENT_ID = "rekuest:human"


def human_client() -> Client:
    app, _ = App.objects.get_or_create(identifier="rekuest.human")
    release, _ = Release.objects.get_or_create(app=app, version="1")
    client, _ = Client.objects.get_or_create(
        client_id=CLIENT_ID,
        defaults=dict(release=release, iss="rekuest", name="human"),
    )
    return client


#: What types the route of an action that carries (``takt/crates/facade/src/carry.rs``).
TRAJECTORY = "@rekuest/trajectory"


def _principal(context: CallerContext) -> takt_api.Principal:
    """The person as their human agent: their user, the human client."""
    if context.organization is None:
        raise PermissionError("A human agent belongs to an organization")
    return takt_api.Principal(
        user=context.user.pk,
        client=human_client().pk,
        organization=context.organization.pk,
        roles=list(context.roles),
    )


def _anything(key: str, label: str, nullable: bool = False) -> ArgPortInputModel:
    """A structure of any kind (`*`), first: an object's menu offers the action on it, and
    several selected become one task each."""
    return ArgPortInputModel.model_validate(
        {
            "key": key,
            "kind": "STRUCTURE",
            "identifier": "*",
            "label": label,
            "nullable": nullable,
        }
    )


#: Every human agent's own actions.
BUILTINS = [
    ImplementationInputModel(
        interface="review",
        definition=DefinitionInputModel(
            key="review",
            name="Review",
            description="Look at something and approve it or not.",
            kind=ActionKind.FUNCTION,
            args=[
                _anything("subject", "What to review"),
                ArgPortInputModel.model_validate(
                    {"key": "question", "kind": "STRING", "nullable": True}
                ),
            ],
            returns=[
                ReturnPortInputModel.model_validate(
                    {"key": "approved", "kind": "BOOL", "label": "Approved"}
                ),
                ReturnPortInputModel.model_validate(
                    {"key": "comment", "kind": "STRING", "nullable": True}
                ),
            ],
        ),
    ),
    ImplementationInputModel(
        interface="todo",
        definition=DefinitionInputModel(
            key="todo",
            name="To-do about",
            description="Something to do.",
            kind=ActionKind.FUNCTION,
            args=[
                _anything("about", "About", nullable=True),
                ArgPortInputModel.model_validate(
                    {"key": "title", "kind": "STRING", "label": "Title"}
                ),
                ArgPortInputModel.model_validate(
                    {"key": "description", "kind": "STRING", "nullable": True}
                ),
            ],
            returns=[
                ReturnPortInputModel.model_validate(
                    {"key": "note", "kind": "STRING", "nullable": True}
                ),
            ],
        ),
    ),
    ImplementationInputModel(
        interface="perform",
        definition=DefinitionInputModel(
            key="perform",
            name="Perform protocol",
            description="Do a protocol and record it.",
            kind=ActionKind.FUNCTION,
            args=[
                ArgPortInputModel.model_validate(
                    {
                        "key": "protocol",
                        "kind": "STRUCTURE",
                        "identifier": "@mikro/protocol",
                        "label": "Protocol",
                    }
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "version",
                        "kind": "STRING",
                        "label": "Version",
                        "description": "The protocol version to follow (its history id). Not set: the current one when recorded.",
                        "nullable": True,
                    }
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "participants",
                        "kind": "LIST",
                        "label": "Who or what takes part",
                        "nullable": True,
                        "children": [
                            {
                                "key": "...",
                                "kind": "MODEL",
                                "identifier": "@rekuest/participant",
                                "children": [
                                    {"key": "role", "kind": "STRING", "label": "Role"},
                                    {
                                        "key": "entity",
                                        "kind": "STRUCTURE",
                                        "identifier": "@mikro/entity",
                                        "label": "Entity",
                                    },
                                ],
                            }
                        ],
                    }
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "setup",
                        "kind": "STRUCTURE",
                        "identifier": "@mikro/setup",
                        "label": "Setup",
                        "description": "Where it is done. Book it too (the assign's resources) to have it on the calendar.",
                        "nullable": True,
                    }
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "note",
                        "kind": "STRING",
                        "label": "Note",
                        "nullable": True,
                    }
                ),
            ],
            returns=[
                ReturnPortInputModel.model_validate(
                    {
                        "key": "event",
                        "kind": "STRUCTURE",
                        "identifier": "@mikro/event",
                        "label": "Recorded event",
                    }
                ),
            ],
        ),
    ),
    ImplementationInputModel(
        interface="meet",
        definition=DefinitionInputModel(
            key="meet",
            name="Meet",
            description="A meeting this person organizes: attendees and the room are its bookings.",
            kind=ActionKind.FUNCTION,
            args=[
                ArgPortInputModel.model_validate(
                    {"key": "title", "kind": "STRING", "label": "Title"}
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "agenda",
                        "kind": "STRING",
                        "label": "Agenda",
                        "nullable": True,
                    }
                ),
            ],
            returns=[
                ReturnPortInputModel.model_validate(
                    {
                        "key": "notes",
                        "kind": "STRING",
                        "label": "Notes",
                        "nullable": True,
                    }
                ),
            ],
        ),
    ),
]


def my_human_agent(context: CallerContext) -> models.Agent | None:
    if context.organization is None:
        return None
    return models.Agent.objects.filter(
        kind=enums.AgentKind.HUMAN.value,
        client__client_id=CLIENT_ID,
        user=context.user,
        organization=context.organization,
    ).first()


def ensure_human_agent(context: CallerContext) -> models.Agent:
    """The person's agent, created if missing, with the built-ins."""
    principal = _principal(context)
    name = context.user.get_full_name() or context.user.username
    ensured = takt.call(
        takt_api.ENSURE_AGENT,
        takt_api.EnsureAgentRequest(
            principal=principal, name=name, kind=enums.AgentKind.HUMAN.value
        ),
    )
    takt.call(
        takt_api.ADD_IMPLEMENTATIONS,
        takt_api.AddImplementationsRequest(
            principal=principal, implementations=BUILTINS
        ),
    )
    return models.Agent.objects.get(pk=ensured.agent)


def do_it_myself(context: CallerContext, dependency: str) -> models.Agent:
    """The person's agent takes on what ``dependency`` asks for."""
    agent = ensure_human_agent(context)
    takt.call(
        takt_api.IMPLEMENT_DEPENDENCY,
        takt_api.ImplementDependencyRequest(
            principal=_principal(context), dependency=dependency
        ),
    )
    return agent


def take_over(context: CallerContext, task: str, rest: bool) -> models.Task:
    """The person does the held move ``task`` themselves; with ``rest``, everything the run
    still asks of that dependency."""
    ensure_human_agent(context)
    answer = takt.call(
        takt_api.TAKE_OVER,
        takt_api.TakeOverRequest(principal=_principal(context), task=task, rest=rest),
    )
    return models.Task.objects.get(pk=answer.task)


def settle_move(
    context: CallerContext, task: str, outcome: enums.MoveOutcome
) -> models.Task:
    """The person says where the thing of the move ``task``, which failed halfway, is now."""
    answer = takt.call(
        takt_api.SETTLE_MOVE,
        takt_api.SettleMoveRequest(
            principal=_principal(context), task=task, outcome=outcome.value
        ),
    )
    return models.Task.objects.get(pk=answer.task)


def can_take_over(context: CallerContext, task: models.Task) -> bool:
    """Whether ``task`` is a held move that takt (``takeover.rs``) would let the person do by hand."""
    if task.latest_event_kind != "HELD" or task.parent is None or not task.dependency:
        return False
    if task.dispatch_attempts or task.agent is None:
        return False
    if task.agent.kind in ("THING", "HUMAN"):
        return False
    # A move waits while its route is still only named (takt's ``carry::is_waiting``).
    route = next(
        (
            (task.args or {}).get(port["key"]) or {}
            for port in task.action.args or ()
            if port.get("identifier") == TRAJECTORY
        ),
        None,
    )
    if route is None or route.get("handle"):
        return False
    run = (task.root or task).caller
    mine = run is not None and run.user_id == context.user.pk
    if not mine and not {COORDINATOR, ADMIN} & set(context.roles):
        return False
    dependency = models.Dependency.objects.filter(
        implementation_id=task.parent.implementation_id, key=task.dependency
    ).first()
    return (
        dependency is not None
        and dependency.manual
        and not (dependency.slots or dependency.locks)
        and all(state.get("optional") for state in dependency.state_demands or ())
    )


def forget(context: CallerContext, implementation: str) -> models.Agent:
    """Drop something the person took on; the built-ins stay."""
    agent = my_human_agent(context)
    found = models.Implementation.objects.filter(pk=implementation, agent=agent).first()
    if agent is None or found is None:
        raise PermissionError("Not something you took on")
    if found.interface in {b.interface for b in BUILTINS}:
        raise ValueError("Review, to-do and perform come with every person")
    takt.call(
        takt_api.DELETE_IMPLEMENTATION,
        takt_api.DeleteImplementationRequest(
            principal=_principal(context), implementation=implementation
        ),
    )
    return agent


def task_token(context: CallerContext, task: str) -> str | None:
    """The token to present to a service (mikro) while doing ``task``, bound to the app the
    person calls from, so what they make there records the task."""
    if context.client is None:
        raise PermissionError("A task token is bound to the app you call from")
    answer = takt.call(
        takt_api.HUMAN_TOKEN,
        takt_api.HumanTokenRequest(
            principal=_principal(context),
            task=task,
            presenter=context.client.client_id,
        ),
    )
    return answer.token


def report(
    context: CallerContext,
    task: str,
    kind: str,
    returns: JSONObject | None = None,
    reason: str | None = None,
) -> models.Task:
    """``START``, ``COMPLETE`` or ``DECLINE`` a task in the person's inbox."""
    if context.organization is None:
        raise PermissionError("No organization")
    takt.call(
        takt_api.HUMAN_REPORT,
        takt_api.HumanReportRequest(
            principal=_principal(context),
            task=task,
            report=takt_api.HumanReport(
                kind=kind,
                returns=returns if kind == "COMPLETE" else None,
                reason=reason,
            ),
        ),
    )
    return models.Task.objects.get(pk=task)
