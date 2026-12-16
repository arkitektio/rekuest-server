"""Agent and lock types."""

from __future__ import annotations

import datetime
from typing import TYPE_CHECKING, cast

import strawberry
import strawberry_django
from django.db.models import QuerySet
from kante.types import Info

from facade import enums, filters, liveness, models
from facade.caller_context import CallerContext
from facade.types.base import build_prescoped_queryset, row_of
from rekuest.contract import ADMIN
from rekuest_core.enums import ComponentContext


@strawberry.type(description="One GPU of an agent's machine.")
class AgentGpu:
    name: str = strawberry.field(description="The GPU's name.")
    memory_mib: int | None = strawberry.field(
        description="Its memory in MiB, if known."
    )


@strawberry.type(
    description="What an agent's machine has. Self-declared; unknown is null."
)
class AgentHardware:
    cpu_count: int | None = strawberry.field(
        description="The CPUs its process may use: a container's limit counts."
    )
    memory_mib: int | None = strawberry.field(
        description="The memory its process may use, in MiB: a container's limit counts."
    )
    gpus: list[AgentGpu] = strawberry.field(description="Its GPUs.")


if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.asset import AgentAsset
    from facade.types.auth import App, Client, Device, Organization, Release, User
    from facade.types.blok import BlokAgentMapping, MaterializedBlok
    from facade.types.implementation import Implementation
    from facade.types.resource import Resource, Thing
    from facade.types.schedule import Schedule
    from facade.types.session import Session
    from facade.types.shelve import MemoryShelve
    from facade.types.state import State
    from facade.types.task import Task
    from facade.types.threed import Placement, Slot, TaughtRoute
    from facade.types.trigger import Trigger


@strawberry_django.type(
    models.Lock,
    description="A resource of an agent that one of its tasks holds at a time: the agent takes it while an implementation that requires it runs.",
)
class Lock:
    id: strawberry.ID = strawberry_django.field(description="Unique ID of the lock.")
    key: str = strawberry_django.field(
        description="The lock's key, unique within its agent."
    )
    description: str | None = strawberry_django.field(
        description="What the lock guards."
    )
    agent: Agent = strawberry_django.field(description="The agent the lock belongs to.")
    held_by: Task | None = strawberry_django.field(
        field_name="hold_by", description="The task holding the lock right now, if any."
    )
    required_by: list[Implementation] = strawberry_django.field(
        description="The implementations that take this lock while they run."
    )
    updated_at: datetime.datetime = strawberry_django.field(
        description="When the lock was last taken, released or redeclared."
    )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Lock], info: Info, **kwargs: object
    ) -> QuerySet[models.Lock]:
        return build_prescoped_queryset(info, queryset, field="agent__organization")


def is_placeable(row: models.Agent) -> bool:
    """Whether ``row`` can be put in a room: it has a footprint or a default scene blok (a
    thing: a model or a footprint). What is drawn as nothing could not be found again."""
    if row.footprint is not None:
        return True
    thing = models.Thing.objects.filter(agent=row).values("model", "footprint").first()
    if thing is not None:
        return bool(thing["model"]) or thing["footprint"] is not None
    return models.MaterializedBlok.objects.filter(
        declared_by=row, is_default=True, blok__context=ComponentContext.SCENE.value
    ).exists()


@strawberry_django.type(
    models.Agent,
    filters=filters.AgentFilter,
    ordering=filters.AgentOrder,
    pagination=True,
    description="Represents a compute agent that can execute implementations.",
)
class Agent:
    id: strawberry.ID = strawberry_django.field(description="Unique ID of the agent.")
    hash: str = strawberry_django.field(
        description="Hash representing the agent's definition for change detection."
    )
    client: Client = strawberry_django.field(
        description="The client (app instance) this agent runs as."
    )
    user: User = strawberry_django.field(description="The user this agent belongs to.")
    organization: Organization = strawberry_django.field(
        description="The organization this agent belongs to."
    )

    @strawberry_django.field(
        description="Device associated with the agent, via its client (if any)."
    )
    def device(self, info: Info) -> Device | None:
        return self.client.device

    implementations: list[Implementation] = strawberry_django.field(
        description="Implementations the agent can run."
    )
    locks: list[Lock] = strawberry_django.field(
        description="The agent's locks, and which task holds each."
    )
    assets: list[AgentAsset] = strawberry_django.field(
        description="The files the agent brings, by the name its bloks call them."
    )
    memory_shelve: MemoryShelve | None = strawberry_django.field(
        description="Agent's associated memory shelve."
    )
    last_seen: datetime.datetime | None = strawberry_django.field(
        description="Last timestamp this agent was seen."
    )
    installed_at: datetime.datetime = strawberry_django.field(
        description="When this agent first registered."
    )
    connected: bool = strawberry_django.field(
        description="Is the agent currently connected."
    )

    @strawberry_django.field(
        description="Agent name: the one a user gave it (updateAgent), else the one it declares.",
        only=["name", "display_name"],
    )
    def name(self) -> str:
        row = row_of(self, models.Agent)
        return row.display_name or row.name

    declared_name: str = strawberry_django.field(
        field_name="name",
        description="The name the agent declares for itself, whatever a user calls it.",
    )
    description: str | None = strawberry_django.field(
        description="What this agent is, in a sentence. Client-declared at registration; null for an agent that never declared one."
    )
    supervisor: str | None = strawberry_django.field(
        description="The app that provisioned this agent's client (e.g. 'plugin_engine'), as lok signed it into the token of its last registration. Null for an agent whose client nobody provisioned. Pickers match it as the descriptor @rekuest/supervisor."
    )
    spec_version: str | None = strawberry_django.field(
        description="The arkitekt-spec this agent said on its last registration it runs (e.g. '8.0.0'). Null for an agent that sends no REGISTER, such as a hook agent. What may be sent to it is decided by its features, not by this."
    )
    states: list[State] = strawberry_django.field(
        description="Current and historical states associated with the agent."
    )

    @strawberry_django.field(
        only=["hardware"],
        description="What this agent's machine has, as stated on its last registration; null for an agent that never said.",
    )
    def hardware(self) -> AgentHardware | None:
        hardware = row_of(self, models.Agent).hardware
        if hardware is None:
            return None
        gpus = [
            AgentGpu(name=gpu["name"], memory_mib=gpu.get("memory_mib"))
            for gpu in hardware.get("gpus", [])
        ]
        return AgentHardware(
            cpu_count=hardware.get("cpu_count"),
            memory_mib=hardware.get("memory_mib"),
            gpus=gpus,
        )

    kind: enums.AgentKind = strawberry_django.field(description="Kind of the agent.")
    hook_url: str | None = strawberry_django.field(
        description="Webhook URL for this Agent (only if webhook)", default=None
    )
    hook_url_secret: str | None = strawberry_django.field(
        description="Webhook URL secret for this Agent (only if webhook)", default=None
    )
    tasks: list[Task] = strawberry_django.field(
        description="Tasks executed by this agent."
    )
    schedules: list[Schedule] = strawberry_django.field(
        description="The schedules whose runs are pinned to this agent."
    )
    triggers: list[Trigger] = strawberry_django.field(
        description="The triggers whose runs are pinned to this agent."
    )
    app: App = strawberry_django.field(description="The app this agent belongs to.")
    release: Release = strawberry_django.field(
        description="The release this agent belongs to."
    )
    placements: list[Placement] = strawberry_django.field(
        description="Placements associated with this agent."
    )
    resource: Resource | None = strawberry_django.field(
        description="Its booking profile, if it can be booked (capacity, hours, closures)."
    )
    thing: Thing | None = strawberry_django.field(
        description="What makes it a thing (kind THING): label, design."
    )
    slots: list[Slot] = strawberry_django.field(
        description="Its slots: places to put one thing each, moving with it."
    )
    taught_routes: list[TaughtRoute] = strawberry_django.field(
        description="The routes it was taught to carry things along, if it moves things."
    )
    sessions: list[Session] = strawberry_django.field(
        description="Sessions associated with this agent."
    )
    agent_mappings: list[BlokAgentMapping] = strawberry_django.field(
        description="Blok mappings associated with this agent."
    )

    @strawberry_django.field(
        description="Fetch a specific implementation by interface."
    )
    def implementation(self, interface: str) -> Implementation | None:
        row = row_of(self, models.Agent)
        return cast(
            "Implementation | None",
            row.implementations.filter(interface=interface).first(),
        )

    @strawberry_django.field(
        description="The blok this agent declared as its default for a context, if any: its panel, its scene or its logo."
    )
    def default_blok(self, context: ComponentContext) -> MaterializedBlok | None:
        row = row_of(self, models.Agent)
        found = row.declared_materialized_bloks.filter(
            is_default=True, blok__context=context.value
        ).first()
        return cast("MaterializedBlok | None", found)

    footprint: list[float] | None = strawberry_django.field(
        description="[x, y, z] in meters: the box it takes in a room, as its app declared it."
    )

    @strawberry_django.field(
        description="Whether it can be put in a room: it has a footprint or a default scene blok (a thing: a model or a footprint)."
    )
    def placeable(self) -> bool:
        return is_placeable(row_of(self, models.Agent))

    @strawberry_django.field(
        description="Determine if the agent is currently active based on last seen timestamp."
    )
    def active(self) -> bool:
        return liveness.agent_is_live(self.connected, self.last_seen)

    @strawberry_django.field(
        description="Check if this agent is pinned by the current user."
    )
    def pinned(self, info: Info) -> bool:
        row = row_of(self, models.Agent)
        user = info.context.request.user
        return row.pinned_by.filter(id=user.id).exists()

    @strawberry_django.field(
        description="Whether the current user may cancel or interrupt all of this agent's tasks: its owner or an organization admin."
    )
    def can_stop_tasks(self, info: Info) -> bool:
        row = row_of(self, models.Agent)
        caller = CallerContext.from_info(info)
        return row.user_id == caller.user.pk or ADMIN in caller.roles

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Agent], info: Info, **kwargs: object
    ) -> QuerySet[models.Agent]:
        return build_prescoped_queryset(info, queryset, field="organization")

    @strawberry_django.field(
        description="Get the count of implementations available on this agent."
    )
    def blocked(self) -> bool:
        return self.blocked
