"""Spaces (rooms) and where agents stand in them."""

from __future__ import annotations

import datetime
from typing import TYPE_CHECKING, cast

import strawberry
import strawberry_django
from django.db.models import Q, QuerySet
from kante.types import Info

from facade import filters, models, scalars
from facade.types.base import build_prescoped_queryset

if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.agent import Agent
    from facade.types.auth import User


@strawberry_django.type(
    models.Occupancy,
    description="A slot filled with something nobody tells apart ('tips'): a label, not a thing.",
)
class Occupancy:
    id: strawberry.ID
    label: str
    note: str | None
    filled_at: datetime.datetime
    emptied_at: datetime.datetime | None = strawberry_django.field(
        description="When it was emptied; null while it fills the slot."
    )


@strawberry_django.type(
    models.Slot,
    description="One place to put one thing (RFC-2): an area of an agent, a thing or a room. A slot holds one occupant, a thing or a label; more is flagged.",
)
class Slot:
    id: strawberry.ID
    name: str
    affine_matrix: scalars.Args = strawberry_django.field(
        description="Where a thing's base centre goes, fixed in its owner's frame (a contract: never moved by its owner): a 4x4 affine matrix, row-major, in meters with Y up."
    )
    extent: list[float] | None = strawberry_django.field(
        description="[x, y, z] in meters: its box, centred on its origin and rising from it. Null: a point."
    )
    seat_tolerance: float | None = strawberry_django.field(
        description="Set: a thing seats in it (width and depth within this many meters, no taller). Null: whatever fits in the box."
    )
    declared: bool = strawberry_django.field(
        description="Declared by its agent's app, which replaces it when it registers."
    )
    agent: Agent | None = strawberry_django.field(
        description="The agent or thing it belongs to."
    )
    space: Space | None = strawberry_django.field(
        description="The room it belongs to (a bench position)."
    )
    created_at: datetime.datetime

    @strawberry_django.field(description="The things placed in it now.")
    def placements(self) -> list[Placement]:
        return cast(
            "list[Placement]",
            list(models.Placement.objects.filter(slot=cast("models.Slot", self))),
        )

    @strawberry_django.field(description="What fills it now, when a label does.")
    def fill(self) -> Occupancy | None:
        return cast(
            "Occupancy | None",
            models.Occupancy.objects.filter(
                slot=cast("models.Slot", self), emptied_at__isnull=True
            )
            .order_by("-filled_at")
            .first(),
        )

    @strawberry_django.field(description="Whether more than one occupant is in it.")
    def crowded(self) -> bool:
        return occupants(cast("models.Slot", self)) > 1


def occupants(slot: models.Slot) -> int:
    """Things placed in ``slot`` and labels filling it."""
    return (
        models.Placement.objects.filter(slot=slot).count()
        + models.Occupancy.objects.filter(slot=slot, emptied_at__isnull=True).count()
    )


def _box(value: object) -> tuple[float, float, float] | None:
    if isinstance(value, list) and len(value) == 3:
        x, y, z = cast("list[float]", value)
        return float(x), float(y), float(z)
    return None


def misfit(footprint: object, slot: models.Slot) -> str | None:
    """Why something of ``footprint`` does not fit ``slot`` (takt's ``fit::misfit``): its box,
    centred on its origin and rising from it, takes what fits inside; with a seat tolerance,
    what seats in it. Unknown sizes fit."""
    thing, box = _box(footprint), _box(slot.extent)
    if thing is None or box is None:
        return None
    slack = 1e-9
    if slot.seat_tolerance is None:
        return (
            "too big"
            if any(t > b + slack for t, b in zip(thing, box, strict=True))
            else None
        )
    if any(abs(thing[i] - box[i]) > slot.seat_tolerance + slack for i in (0, 2)):
        return "does not seat"
    return "too tall" if thing[1] > box[1] + slack else None


def misfits(placement: models.Placement) -> list[str]:
    """Why a thing does not fit its slot: crowded, or its size."""
    slot = placement.slot
    if slot is None:
        return []
    found = []
    if occupants(slot) > 1:
        found.append("crowded")
    thing = models.Thing.objects.filter(agent=placement.agent).first()
    if thing is not None:
        if (why := misfit(thing.footprint, slot)) is not None:
            found.append(why)
    return found


@strawberry_django.type(
    models.Space,
    filters=filters.SpaceFilter,
    ordering=filters.SpaceOrder,
    pagination=True,
    description="A room: where the organization keeps its devices. What a 3D view shows is the action's `<Space room=...>` blok; where each device stands is kept here, the same for everyone.",
)
class Space:
    id: strawberry.ID
    name: str
    reference: str | None = strawberry_django.field(
        description="What finds the room again: a blok's `room`."
    )
    description: str | None
    creator: User
    created_at: datetime.datetime
    updated_at: datetime.datetime
    placements: list[Placement] = strawberry_django.field(
        description="Where someone left each agent in this room."
    )
    slots: list[Slot] = strawberry_django.field(
        description="Its own slots: bench positions ('bench-a')."
    )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Space], info: Info, **kwargs: object
    ) -> QuerySet[models.Space]:
        return build_prescoped_queryset(info, queryset, field="organization")


def slots(
    info: Info,
    thing: strawberry.ID | None = None,
    footprint: list[float] | None = None,
) -> list[Slot]:
    """The organization's slots, a room's or an agent's: what a person picks a slot param from.
    With `thing` (its agent) or a `footprint`, only those it fits."""
    organization = info.context.request.organization
    found = models.Slot.objects.filter(
        Q(agent__organization=organization) | Q(space__organization=organization)
    )
    if thing is not None:
        owned = models.Thing.objects.filter(
            agent_id=thing, agent__organization=organization
        ).first()
        footprint = owned.footprint if owned is not None else None
    rows = found.select_related("agent", "space").order_by(
        "space__reference", "agent__name", "name"
    )
    return cast(
        "list[Slot]",
        [slot for slot in rows if footprint is None or misfit(footprint, slot) is None],
    )


def space_by_reference(info: Info, room: str) -> Space | None:
    """The caller's space that ``room`` names: null until someone kept a pose in it."""
    space = models.Space.objects.filter(
        organization=info.context.request.organization, reference=room.strip()
    ).first()
    return cast("Space | None", space)


@strawberry_django.type(
    models.Placement,
    filters=filters.PlacementFilter,
    ordering=filters.PlacementOrder,
    pagination=True,
    description="Where someone left an agent in a space: its pose, the same for every viewer.",
)
class Placement:
    id: strawberry.ID
    space: Space
    agent: Agent
    role: str = strawberry_django.field(
        description="The dependency key the agent was placed under when its pose was kept."
    )
    affine_matrix: scalars.Args | None = strawberry_django.field(
        description="Where the agent stands: a 4x4 affine matrix, row-major, in meters with Y up; relative to `on` when it sits on another agent."
    )
    slot: Slot | None = strawberry_django.field(
        description="The slot it was put in, if any: its pose is relative to the slot's origin."
    )
    on: Agent | None = strawberry_django.field(
        description="The agent it sits on (a gripper, a rack): it moves with it."
    )
    updated_at: datetime.datetime

    state: str = strawberry_django.field(
        description="PLACED: last known here; MOVING: being carried to `movingTo`; UNSURE: a move into or out of here failed."
    )
    moving_to: Slot | None = strawberry_django.field(
        description="While MOVING: the slot it is being carried to."
    )

    @strawberry_django.field(
        description="Why it does not fit its slot: 'crowded', 'too big', 'not accepted'. Flagged, never refused."
    )
    def misfit(self) -> list[str]:
        return misfits(cast("models.Placement", self))

    @strawberry_django.field(
        description="Get the agent associated with this placement."
    )
    def name(self) -> str:
        return self.agent.name

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Placement], info: Info, **kwargs: object
    ) -> QuerySet[models.Placement]:
        return build_prescoped_queryset(info, queryset, field="space__organization")


def route_is_stale(route: models.TaughtRoute) -> bool:
    """Whether the mover, or an owner of either slot, was placed anew since it was taught."""
    owners = {route.mover_id, route.from_slot.agent_id, route.to_slot.agent_id} - {None}
    return models.Placement.objects.filter(
        agent_id__in=owners, updated_at__gt=route.taught_at
    ).exists()


@strawberry_django.type(
    models.TaughtRoute,
    description="How a mover carries a thing from one slot to another, as its app was taught (RFC-2).",
)
class TaughtRoute:
    id: strawberry.ID
    mover: Agent
    from_slot: Slot
    to_slot: Slot
    handle: str = strawberry_django.field(
        description="The app's own name for it (a trajectory), handed back when it is used."
    )
    conditions: scalars.Args | None = strawberry_django.field(
        description="What must hold to use it: {empty: [slot ids]}."
    )
    taught_at: datetime.datetime

    @strawberry_django.field(
        description="The mover, or an owner of either slot, was placed anew since: teach it again."
    )
    def stale(self) -> bool:
        return route_is_stale(cast("models.TaughtRoute", self))
