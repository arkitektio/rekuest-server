"""Things (kind ``THING``, RFC-2): physical things that never act, a holder, a bench, a vibratome.

Each is an agent under its own server client (``rekuest:thing:<uuid>``), so the agent's identity
(client, user, organization) stays unique; its user is whoever made it. Its builtins (``place``, and
``depart``/``arrive``/``unsure`` for a workflow's routes) are run by takt as soon as they are assigned (``takt/crates/facade/src/things.rs``).
"""

import hashlib
import json
import uuid

from authentikate.models import App, Client, Release
from django.db import transaction

from facade import enums, models, takt, takt_api
from facade.caller_context import CallerContext
from rekuest_core.enums import ActionKind
from rekuest_core.inputs.models import (
    ArgPortInputModel,
    DefinitionInputModel,
    ImplementationInputModel,
    ReturnPortInputModel,
)

CLIENT_PREFIX = "rekuest:thing:"

#: Every thing's own actions.
BUILTINS = [
    ImplementationInputModel(
        interface="place",
        definition=DefinitionInputModel(
            key="place",
            name="Place",
            description="Say where it is now: in a slot of an agent or of another thing (`on` and `slot`), or standing in a room itself (`room` and `pose`). Whoever moved it reports it; a person's move on a room's stage is recorded so.",
            kind=ActionKind.FUNCTION,
            args=[
                ArgPortInputModel.model_validate(
                    {
                        "key": "on",
                        "kind": "STRUCTURE",
                        "identifier": "@rekuest/agent",
                        "label": "On",
                        "nullable": True,
                        "description": "The agent or thing whose slot it is in: it moves with it.",
                    }
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "slot",
                        "kind": "STRING",
                        "label": "Slot",
                        "nullable": True,
                        "description": "The slot of `on` it is in.",
                    }
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "room",
                        "kind": "STRING",
                        "label": "Room",
                        "nullable": True,
                        "description": "The room it stands in itself, out of any slot (`room:lab-214`): with a pose.",
                    }
                ),
                ArgPortInputModel.model_validate(
                    {
                        "key": "pose",
                        "kind": "LIST",
                        "label": "Pose",
                        "nullable": True,
                        "description": "Where it stands: a 4x4 affine matrix, row-major, in meters with Y up; in the room, or from its slot's origin (left out, the origin).",
                        "children": [
                            {
                                "key": "...",
                                "kind": "LIST",
                                "children": [{"key": "...", "kind": "FLOAT"}],
                            }
                        ],
                    }
                ),
            ],
            returns=[],
        ),
    ),
    *(
        ImplementationInputModel(
            interface=key,
            definition=DefinitionInputModel(
                key=key,
                name=name,
                description=description,
                kind=ActionKind.FUNCTION,
                args=[
                    ArgPortInputModel.model_validate(
                        {"key": arg, "kind": "STRING", "label": arg.title()}
                        | ({"nullable": True} if arg == "reason" else {})
                    )
                    for arg in args
                ],
                returns=returns,
            ),
        )
        for key, name, description, args, returns in [
            (
                "depart",
                "Depart",
                "It is being carried along a route of the calling workflow: from `source` to `target` by `mover`, each named by the workflow's dependency keys ('opentrons.sample'). Returns the mover's taught route; held until it is taught.",
                ["mover", "source", "target"],
                [
                    ReturnPortInputModel.model_validate(
                        {
                            "key": "return0",
                            "kind": "DICT",
                            "label": "Trajectory",
                            "children": [{"key": "...", "kind": "STRING"}],
                        }
                    )
                ],
            ),
            (
                "arrive",
                "Arrive",
                "The move it departed on succeeded: it is in the target slot.",
                [],
                [],
            ),
            (
                "unsure",
                "Unsure",
                "The move it departed on failed: it is last known where it was, unsure.",
                ["reason"],
                [],
            ),
        ]
    ),
]


def _canonical(value: object) -> object:
    """Nulls and empty objects dropped, so a stored design and a typed one hash alike."""
    if isinstance(value, dict):
        kept = {k: _canonical(v) for k, v in value.items()}
        return {k: v for k, v in kept.items() if v is not None and v != {}}
    return value


def design_hash(design: dict[str, object]) -> str:
    """A design's fingerprint: what a thing made from it remembers."""
    return hashlib.sha256(
        json.dumps(_canonical(design), sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def _client(name: str) -> Client:
    app, _ = App.objects.get_or_create(identifier="rekuest.thing")
    release, _ = Release.objects.get_or_create(app=app, version="1")
    return Client.objects.create(
        client_id=f"{CLIENT_PREFIX}{uuid.uuid4()}",
        release=release,
        iss="rekuest",
        name=name,
    )


def refresh_builtins(agent: models.Agent) -> None:
    """Give a thing made before its builtins changed the ones it has now (upserted)."""
    principal = takt_api.Principal(
        user=agent.user_id, client=agent.client_id, organization=agent.organization_id
    )
    takt.call(
        takt_api.ADD_IMPLEMENTATIONS,
        takt_api.AddImplementationsRequest(
            principal=principal, implementations=BUILTINS
        ),
    )


def create_thing(
    context: CallerContext,
    *,
    name: str,
    label: str | None = None,
    description: str | None = None,
    model: str | None = None,
    source: dict[str, object] | None = None,
    made_from: str | None = None,
) -> models.Agent:
    """A new thing: its client, its agent with the builtins, its label and design."""
    if context.organization is None:
        raise PermissionError("A thing belongs to an organization")
    client = _client(name)
    principal = takt_api.Principal(
        user=context.user.pk, client=client.pk, organization=context.organization.pk
    )
    ensured = takt.call(
        takt_api.ENSURE_AGENT,
        takt_api.EnsureAgentRequest(
            principal=principal,
            name=name,
            description=description,
            kind=enums.AgentKind.THING.value,
        ),
    )
    takt.call(
        takt_api.ADD_IMPLEMENTATIONS,
        takt_api.AddImplementationsRequest(
            principal=principal, implementations=BUILTINS
        ),
    )
    agent = models.Agent.objects.get(pk=ensured.agent)
    with transaction.atomic():
        models.Thing.objects.create(
            agent=agent,
            label=label,
            description=description,
            model=model,
            source=source,
            made_from=made_from,
            creator=context.user,
        )
    return agent
