"""What makes an agent placeable (RFC-2): its extent, the box it takes in a room.

An agent's frame has its origin at the base centre of that box, in meters with Y up and +Z
its front. Its default scene blok, if it has one, is drawn fitted into the box; without one
the box itself is drawn. An agent without an extent is not placed: nothing could be drawn
or found again. A person takes a person's box unless one was given.
"""

from __future__ import annotations

from django.db.models import Q

from facade import enums, models

HUMAN_EXTENT: list[float] = [0.5, 1.8, 0.3]
"""[x, y, z] in meters: the box a person takes when none was given."""


def extent_of(agent: models.Agent) -> list[float] | None:
    """The box ``agent`` takes: the one given (by its app, or by hand for a thing), else a
    person's. None: it cannot be placed."""
    if agent.extent is not None:
        return list(agent.extent)
    if agent.kind == enums.AgentKind.HUMAN.value:
        return list(HUMAN_EXTENT)
    return None


def placeable_q(prefix: str = "") -> Q:
    """The agents with an extent, as a filter (``prefix`` reaches them from another model):
    the same rule as ``is_placeable``."""
    return Q(**{f"{prefix}extent__isnull": False}) | Q(
        **{f"{prefix}kind": enums.AgentKind.HUMAN.value}
    )


def is_placeable(agent: models.Agent) -> bool:
    """Whether ``agent`` can be put in a room: it has an extent."""
    return extent_of(agent) is not None
