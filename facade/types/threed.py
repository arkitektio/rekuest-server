"""Spaces (rooms) and where agents stand in them."""

from __future__ import annotations

import datetime
from typing import TYPE_CHECKING, cast

import strawberry
import strawberry_django
from django.db import connection
from django.db.models import QuerySet
from kante.types import Info

from facade import filters, models, scalars
from facade.extent import extent_of
from facade.locks import slot_key
from facade.types.agent import range_of
from facade.types.base import build_prescoped_queryset

if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.agent import Agent, AgentRange, Lock
    from facade.types.auth import User
    from facade.types.task import Task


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
    description="One place to put one thing (RFC-2): an area of an agent or a thing, never a room. A slot holds one occupant, a thing or a label; more is flagged.",
)
class Slot:
    id: strawberry.ID
    name: str
    affine_matrix: scalars.Args | None = strawberry_django.field(
        description="Where a thing's base centre goes, fixed in its owner's frame (a contract: never moved by its owner): a 4x4 affine matrix, row-major, in meters with Y up. Null: it moves with its owner (`anchor`), so no route ends there."
    )
    anchor: str | None = strawberry_django.field(
        description="The point of its owner's scene blok (an `Anchor`) to draw it at. Never trusted: the server does not know where it is."
    )
    reachable_when: scalars.Args | None = strawberry_django.field(
        description="What its owner's own state must hold for a route to end at its pose: [{state, path, operator, value}]. Null: always."
    )
    locks: list[str] | None = strawberry_django.field(
        description="Its owner's locks whoever reaches into it needs: its owner does nothing else with them meanwhile."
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
    dynamic: bool = strawberry_django.field(
        description="Made where a thing was put down on a thing with dynamic slots; gone once nothing is in it."
    )
    agent: Agent = strawberry_django.field(
        description="The agent or thing it belongs to."
    )
    created_at: datetime.datetime
    posed_at: datetime.datetime = strawberry_django.field(
        description="When its pose or extent last changed: a route taught before it is stale."
    )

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

    @strawberry_django.field(
        description="Set while a task brings something there: the lock it has on it."
    )
    def lock(self) -> Lock | None:
        slot = cast("models.Slot", self)
        return cast(
            "Lock | None",
            models.Lock.objects.filter(
                agent_id=slot.agent_id, key=slot_key(slot.name), hold_by__isnull=False
            ).first(),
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


def misfit(extent: object, slot: models.Slot) -> str | None:
    """Why something of ``extent`` does not fit ``slot`` (takt's ``fit::misfit``): its box,
    centred on its origin and rising from it, takes what fits inside; with a seat tolerance,
    what seats in it. Unknown sizes fit."""
    thing, box = _box(extent), _box(slot.extent)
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
    if (why := misfit(extent_of(placement.agent), slot)) is not None:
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

    @strawberry_django.field(
        description="The routes taught to the movers placed in this room, to draw."
    )
    def taught_routes(self) -> list[TaughtRoute]:
        movers = models.Placement.objects.filter(space_id=self.id).values("agent_id")
        return cast(
            "list[TaughtRoute]",
            models.TaughtRoute.objects.filter(mover_id__in=movers).select_related(
                "from_slot", "to_slot"
            ),
        )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Space], info: Info, **kwargs: object
    ) -> QuerySet[models.Space]:
        return build_prescoped_queryset(info, queryset, field="organization")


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
        description="Where a movable agent's body may go from here: as a person set it, else as its app declared. Null: unknown."
    )
    def range(self) -> AgentRange | None:
        row = cast("models.Placement", self)
        return range_of(row.range or row.agent.range)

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


@strawberry_django.type(
    models.Body,
    description="Where a movable agent is within its frame (RFC-2), as only the agent itself reports.",
)
class Body:
    id: strawberry.ID
    affine_matrix: scalars.Args | None = strawberry_django.field(
        description="Its pose in its frame: a 4x4 affine matrix, row-major, in meters with Y up. Null: it never said."
    )
    state: str = strawberry_django.field(
        description="PLACED: it stands there; MOVING: on its way to `movingTo`; UNSURE: a move failed."
    )
    moving_to: scalars.Args | None = strawberry_django.field(
        description="While MOVING: the pose it goes to, if it said."
    )
    task: Task | None = strawberry_django.field(
        description="The task that moved it last, or is moving it."
    )
    updated_at: datetime.datetime

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Body], info: Info, **kwargs: object
    ) -> QuerySet[models.Body]:
        return build_prescoped_queryset(info, queryset, field="agent__organization")


def route_is_stale(route: models.TaughtRoute) -> bool:
    """Whether the mover, an owner of either slot, or what one of them stands on was placed
    anew, or either slot posed anew, since it was taught. What carries all of them moved none
    relative to the others, so it does not count (takt's ``routes::taught``)."""
    if max(route.from_slot.posed_at, route.to_slot.posed_at) > route.taught_at:
        return True
    ends = [route.mover_id, route.from_slot.agent_id, route.to_slot.agent_id]
    with connection.cursor() as cursor:
        cursor.execute(
            """WITH RECURSIVE under(root, agent, depth) AS (
                   SELECT DISTINCT r, r, 0 FROM unnest(%s::bigint[]) r
                   UNION ALL
                   SELECT u.root, p.on_id, u.depth + 1
                     FROM under u JOIN facade_placement p ON p.agent_id = u.agent
                    WHERE p.on_id IS NOT NULL AND u.depth < 16)
               SELECT EXISTS (
                   SELECT 1 FROM facade_placement p LEFT JOIN facade_slot s ON s.id = p.slot_id
                    WHERE (p.updated_at > %s OR s.posed_at > %s)
                      AND p.agent_id IN (SELECT agent FROM under GROUP BY agent
                          HAVING count(DISTINCT root) < (SELECT count(DISTINCT root) FROM under)))""",
            [ends, route.taught_at, route.taught_at],
        )
        row = cursor.fetchone()
    return bool(row and row[0])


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
        description="What must hold to use it: {empty: [slot ids], state: [requirements on the mover's state]}."
    )
    points: scalars.Args | None = strawberry_django.field(
        description="The poses it passes, if its app said: row-major 4x4s (16 numbers) in the mover's frame, meters, Y up."
    )
    taught_at: datetime.datetime

    @strawberry_django.field(
        description="The mover, an owner of either slot or what one of them stands on was placed anew, or either slot posed anew, since: teach it again."
    )
    def stale(self) -> bool:
        return route_is_stale(cast("models.TaughtRoute", self))
