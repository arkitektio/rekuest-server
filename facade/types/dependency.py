"""Dependencies, resolutions and agent/implementation mappings."""

from __future__ import annotations

import datetime
from typing import TYPE_CHECKING, cast

import strawberry
import strawberry_django
from django.db.models import QuerySet
from kante.types import Info

from facade import answering, filters, loaders, models, route_checks, things
from facade.takt_api import (
    BoundAgent,
    BoundImplementation,
    DependencyLevel,
    DependencyNote,
    ResolveAnswer,
)
from facade.types.base import build_prescoped_queryset, row_of
from facade.types.demand import ActionDependencyModel, StateDependencyModel
from facade.types.resource import ThingSource

if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.agent import Agent
    from facade.types.auth import Organization, User
    from facade.types.demand import ActionDependency, StateDependency
    from facade.types.implementation import Implementation


@strawberry.type(description="A slot of a thing design, posed in the thing's frame.")
class DesignSlot:
    name: str
    affine_matrix: list[list[float]] | None = strawberry.field(
        description="4x4, row-major, in meters with Y up"
    )
    extent: list[float] | None = strawberry.field(
        description="[x, y, z] in meters: what goes in"
    )
    seat_tolerance: float | None = strawberry.field(
        description="Set: a thing seats in it; unset: within"
    )


@strawberry.type(
    description="A slot an implementation names of the agent bound to a dependency (RFC-2)."
)
class DependencySlot:
    name: str = strawberry.field(description="'left', or a family's 'rack'.")
    family: bool = strawberry.field(
        description="A family: 'rack' stands for 'rack[0]', 'rack[1]', …"
    )
    demanded: bool = strawberry.field(
        description="Demanded (a protocol's `Slot`): binding refuses an agent without it. Else only a place or route names it."
    )
    extent: list[float] | None = strawberry.field(
        default=None, description="[x, y, z] in meters: what it must take."
    )


@strawberry.type(
    description="The agent's own slot an implementation's slot name means, when they differ."
)
class SlotName:
    name: str = strawberry.field(description="The implementation's name.")
    slot: str = strawberry.field(description="The agent's slot.")


@strawberry.type(
    description="The agent's action a method of the implementation means, when they differ."
)
class ActionName:
    name: str = strawberry.field(description="The method the implementation calls.")
    action: str = strawberry.field(description="The agent's action, by key.")


@strawberry.type(
    description="The agent's state a state name of the implementation means, when they differ."
)
class StateName:
    name: str = strawberry.field(description="The implementation's name.")
    state: str = strawberry.field(description="The agent's state, by key or interface.")


@strawberry.type(
    description="The agent's lock a lock name of the implementation means, when they differ."
)
class LockName:
    name: str = strawberry.field(description="The implementation's name.")
    lock: str = strawberry.field(description="The agent's lock, by key.")


@strawberry.type(
    description="The argument of the agent's action one of the implementation's means, when they differ."
)
class ArgName:
    method: str = strawberry.field(description="The method the implementation calls.")
    name: str = strawberry.field(
        description="The argument as the implementation passes it."
    )
    arg: str = strawberry.field(description="The action's argument, by key.")


@strawberry.type(
    description="An argument an implementation passes, and which of an action's it could be."
)
class FittingArgs:
    name: str = strawberry.field(
        description="The argument as the implementation passes it."
    )
    args: list[str] = strawberry.field(
        description="The action's arguments of that kind, by key."
    )


@strawberry.type(description="An action of an agent that a method could mean.")
class FittingAction:
    action: str = strawberry.field(description="The action, by key.")
    args: list[FittingArgs] = strawberry.field(
        description="Which of its arguments each one the implementation passes could be."
    )


@strawberry.type(
    description="A method an implementation calls, and which actions of an agent it could mean."
)
class FittingActions:
    name: str = strawberry.field(description="The method the implementation calls.")
    actions: list[FittingAction] = strawberry.field(
        description="The agent's actions that take and return what it demands."
    )


def _named(place: object, key: str) -> tuple[str, bool] | None:
    """The slot `place` names of dependency `key`, and whether it is a family."""
    if not isinstance(place, str):
        return None
    owner, _, slot = place.partition(".")
    if owner != key or not slot:
        return None
    base, bracket, _ = slot.partition("[")
    return base, bool(bracket)


@strawberry.type(
    description="A depended-on thing's design: what must hold of it. Its slots are demanded of the bound thing; the rest is shown."
)
class ThingDesign:
    label: str | None = strawberry.field(description="Filters pickers ('holder')")
    reference: str | None = strawberry.field(
        description="One way to make it: a scene blok of the declaring agent, by name (its `Printable` parts are what to make)"
    )
    source: ThingSource | None = strawberry.field(description="Where to order one")
    extent: list[float] | None = strawberry.field(
        description="[x, y, z] in meters: the box it takes, its origin the base centre"
    )
    footprint: list[float] | None = strawberry.field(
        description="[x, y, z] in meters: the box it takes",
        deprecation_reason="Read extent.",
    )
    slots: list[DesignSlot] = strawberry.field(
        description="Its slots: made with a thing made from it (pass them to createThing)"
    )
    design_hash: str = strawberry.field(
        description="What a thing made from it remembers (createThing madeFrom; filter agents by madeFrom)"
    )


@strawberry_django.type(
    models.Dependency,
    filters=filters.DependencyFilter,
    pagination=True,
    description="Represents a dependency between implementations and actions.",
)
class Dependency:
    id: strawberry.ID = strawberry_django.field(
        description="Unique ID of the dependency."
    )
    implementation: Implementation = strawberry_django.field(
        description="The implementation this dependency belongs to."
    )
    key: str = strawberry_django.field(
        description="Optional string identifier or tag for reference."
    )
    optional: bool = strawberry_django.field(
        description="Indicates if the dependency is optional."
    )
    description: str | None = strawberry_django.field(
        description="Optional description of the dependency."
    )
    auto_resolvable: bool = strawberry.field(
        default=False,
        description="Whether this dependency is auto resolvable or not. If so we will try to automatically resolve it based on the demands specified in the dependency and the capabilities of the available agents in the system. This is used to identify the demand in the system. Attention if any of the dependencies of this agent dependency is not auto resolvable, this dependency will also not be auto resolvable",
    )
    app_filter: str | None = strawberry_django.field(
        default=None,
        description="Optional filter string to limit which agents can be bound to this dependency based on the app they belong to. The filter string should be in the format 'app_identifier:version' where version can be a specific version or a wildcard '*'. For example, 'my_app:*' would allow any agent belonging to 'my_app' regardless of version, while 'my_app:1.0.0' would only allow agents with that specific version.",
    )
    version_filter: str | None = strawberry_django.field(
        default=None,
        description="Optional filter string to limit which agents can be bound to this dependency based on the version of the app they belong to. The filter string should be in the format 'version' where version can be a specific version or a wildcard '*'. For example, '*' would allow any version, while '1.0.0' would only allow agents with that specific version.",
    )
    min_viable_instances: int | None = strawberry_django.field(
        default=None,
        description="Minimum number of viable agent instances required to resolve this dependency. This is used in combination with the auto_resolvable field to determine if a dependency can be automatically resolved. If the number of available agent instances that match the filters is less than this number, the dependency will not be considered auto resolvable.",
    )
    max_viable_instances: int | None = strawberry_django.field(
        default=None,
        description="Maximum number of viable agent instances that can be bound to this dependency. This is used in combination with the auto_resolvable field to determine if a dependency can be automatically resolved. If the number of available agent instances that match the filters is greater than this number, the dependency will not be considered auto resolvable.",
    )

    @strawberry_django.field(
        description="The slots the implementation names of the bound agent: demanded, then named by its places and routes. Binding may map each to another slot of the agent."
    )
    async def slots(self) -> list[DependencySlot]:
        dependency = row_of(self, models.Dependency)
        found: dict[str, DependencySlot] = {}
        for demand in dependency.slots or []:
            name = demand.get("name")
            if isinstance(name, str) and name not in found:
                found[name] = DependencySlot(
                    name=name,
                    family=bool(demand.get("family")),
                    demanded=True,
                    extent=demand.get("extent"),
                )
        named_by = (
            await models.Implementation.objects.filter(pk=dependency.implementation_id)
            .values("place_requires", "routes")
            .afirst()
            or {}
        )
        places: list[object] = [
            f"{r.get('owner')}.{r.get('slot')}"
            for r in named_by.get("place_requires") or []
            if isinstance(r, dict)
        ]
        for route in named_by.get("routes") or []:
            if isinstance(route, dict):
                places += [route.get("source"), route.get("target")]
        for place in places:
            named = _named(place, dependency.key)
            if named and named[0] not in found:
                found[named[0]] = DependencySlot(
                    name=named[0], family=named[1], demanded=False
                )
        return list(found.values())

    @strawberry_django.field(
        description="The locks of the bound agent its implementation may take, by the names it asks for them (protocol `Lock` attributes). Binding may map each to another lock of the agent."
    )
    def locks(self) -> list[str]:
        locks = row_of(self, models.Dependency).locks
        return [key for key in locks or [] if isinstance(key, str)]

    @strawberry_django.field(
        description="Per method of this dependency, the actions of `agent` a pin may let it mean, whatever they are called."
    )
    def fitting(self, info: Info, agent: strawberry.ID) -> list[FittingActions]:
        found = answering.actions(
            row_of(self, models.Dependency), agent, info.context.request.organization.id
        )
        return [
            FittingActions(
                name=name,
                actions=[
                    FittingAction(
                        action=fit.action,
                        args=[FittingArgs(name=n, args=a) for n, a in fit.args.items()],
                    )
                    for fit in fits
                ],
            )
            for name, fits in found.items()
        ]

    @strawberry_django.field(
        description="A thing (kind THING) is depended on: its design, what must hold of it (its slots are demanded)."
    )
    def thing(self) -> ThingDesign | None:
        dependency = row_of(self, models.Dependency)
        design = dependency.thing
        if not isinstance(design, dict):
            return None
        source = design.get("source")
        slots = design.get("slots")
        return ThingDesign(
            label=design.get("label"),
            reference=design.get("reference"),
            source=ThingSource(
                print=None, vendor=source.get("vendor"), part=source.get("part")
            )
            if isinstance(source, dict)
            else None,
            extent=design.get("footprint"),
            footprint=design.get("footprint"),
            slots=[
                DesignSlot(
                    name=slot["name"],
                    affine_matrix=slot.get("affine_matrix"),
                    extent=slot.get("extent"),
                    seat_tolerance=slot.get("seat_tolerance"),
                )
                for slot in slots
                if isinstance(slot, dict)
            ]
            if isinstance(slots, list)
            else [],
            design_hash=things.design_hash(
                {**design, "description": dependency.description}
            ),
        )

    @strawberry_django.field(
        description="List of action demands specified in this dependency."
    )
    def singular(self) -> bool:
        """Whether this dependency is singular or not. A singular dependency is a dependency that can only be resolved to one agent, meaning that if there are multiple implementations that match the filters and demands of this dependency, it will not be considered singular."""
        return self.min_viable_instances == 1 and (
            self.max_viable_instances is None or self.max_viable_instances == 1
        )

    @strawberry_django.field(
        description="The named action requirements of this dependency."
    )
    def action_dependencies(self) -> list[ActionDependency]:
        # get_action_dependencies normalizes legacy flat JSON into the demand wrapper.
        row = row_of(self, models.Dependency)
        return cast(
            "list[ActionDependency]",
            [
                ActionDependencyModel(**d.model_dump())
                for d in row.get_action_dependencies()
            ],
        )

    @strawberry_django.field(
        description="The named state requirements of this dependency."
    )
    def state_dependencies(self) -> list[StateDependency]:
        row = row_of(self, models.Dependency)
        return cast(
            "list[StateDependency]",
            [
                StateDependencyModel(**d.model_dump())
                for d in row.get_state_dependencies()
            ],
        )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Dependency], info: Info, **kwargs: object
    ) -> QuerySet[models.Dependency]:
        return build_prescoped_queryset(
            info, queryset, field="implementation__action__organization"
        )


@strawberry_django.type(
    models.ResolvedDependency,
    filters=filters.ResolvedDependencyFilter,
    pagination=True,
    description="Represents a dependency that has been resolved to a specific implementation.",
)
class ResolvedDependency:
    id: strawberry.ID = strawberry_django.field(
        description="Unique ID of the resolved dependency."
    )
    key: str = strawberry_django.field(
        description="The key of the resolved dependency."
    )
    resolution_key: str = strawberry_django.field(
        description="The resolution key associated with this resolved dependency."
    )
    dependency: Dependency = strawberry_django.field(
        description="The original dependency."
    )
    implementation: Implementation = strawberry_django.field(
        description="The implementation that resolves the dependency."
    )
    down_stream_resolution: Resolution | None = strawberry_django.field(
        description="Resolution for streaming data down to this dependency."
    )


@strawberry_django.type(
    models.Resolution,
    filters=filters.ResolutionFilter,
    pagination=True,
    description="Represents a resolution for a blok.",
)
class Resolution:
    id: strawberry.ID = strawberry_django.field(
        description="Unique ID of the resolution."
    )
    name: str = strawberry_django.field(description="Name of the resolution.")
    resolved_dependencies: list[ResolvedDependency] = strawberry_django.field(
        description="List of resolved dependencies for this resolution."
    )
    implementation: Implementation
    resolved_at: datetime.datetime = strawberry_django.field(
        description="Timestamp when the resolution was created."
    )
    creator: User = strawberry_django.field(
        description="User who created the resolution."
    )
    organization: Organization = strawberry_django.field(
        description="Organization that owns this resolution."
    )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Resolution], info: Info, **kwargs: object
    ) -> QuerySet[models.Resolution]:
        return build_prescoped_queryset(info, queryset, field="organization")


@strawberry.type
class ImplementationMapping:
    _key: strawberry.Private[str]
    _value: strawberry.Private[BoundImplementation]

    @strawberry_django.field(description="Get the key of the implementation mapping.")
    def key(self) -> str:
        return self._key

    @strawberry_django.field(description="Get the key of the implementation mapping.")
    async def implementation(self, info: Info) -> Implementation:
        if self._value.implementation is None:
            raise ValueError(f"{self._key} is bound to no implementation")
        implementation = await loaders.implementation_loader(info).load(
            self._value.implementation
        )
        if implementation is None:
            raise ValueError(
                f"The implementation {self._value.implementation} no longer exists"
            )
        return cast("Implementation", implementation)

    @strawberry_django.field(
        description="What the bound implementation's own dependencies resolve to: the level below."
    )
    def resolved_dependencies(self) -> list[ResolvedAgentDependency]:
        return resolved_level(self._value, self._value.implementation)


@strawberry.type
class AgentMapping:
    _value: strawberry.Private[BoundAgent]

    @strawberry_django.field(description="Get the agent's name from the mapping.")
    async def agent(self, info: Info) -> Agent:
        agent = await loaders.agent_loader(info).load(self._value.agent)
        if agent is None:
            raise ValueError(f"The agent {self._value.agent} no longer exists")
        return cast("Agent", agent)

    @strawberry_django.field(description="Get the agent's ID from the mapping.")
    def agent_id(self) -> str:
        return self._value.agent

    @strawberry_django.field(
        description="Its slots the implementation names otherwise: the rest go by their own names."
    )
    def slots(self) -> list[SlotName]:
        return [
            SlotName(name=name, slot=slot)
            for name, slot in self._value.names.slots.items()
        ]

    @strawberry_django.field(
        description="Its actions for methods the implementation calls otherwise."
    )
    def actions(self) -> list[ActionName]:
        return [
            ActionName(name=name, action=action)
            for name, action in self._value.names.actions.items()
        ]

    @strawberry_django.field(
        description="Its states for names the implementation reads otherwise."
    )
    def states(self) -> list[StateName]:
        return [
            StateName(name=name, state=state)
            for name, state in self._value.names.states.items()
        ]

    @strawberry_django.field(
        description="Its locks for names the implementation asks for otherwise."
    )
    def locks(self) -> list[LockName]:
        return [
            LockName(name=name, lock=lock)
            for name, lock in self._value.names.locks.items()
        ]

    @strawberry_django.field(
        description="The arguments of its actions the implementation passes by other names."
    )
    def args(self) -> list[ArgName]:
        return [
            ArgName(method=method, name=name, arg=arg)
            for method, args in self._value.names.args.items()
            for name, arg in args.items()
        ]

    @strawberry_django.field(description="Get a specific argument by key.")
    def mapped_implementations(self) -> list[ImplementationMapping]:
        return [
            ImplementationMapping(_key=key, _value=bound)
            for key, bound in self._value.actions.items()
        ]


def resolved_level(
    level: DependencyLevel, implementation: str | int | None
) -> list[ResolvedAgentDependency]:
    """One level of a dependency tree, per dependency key.

    ``implementation`` is whose dependencies these are; ``meta`` is only there on a dry run.
    """
    return [
        ResolvedAgentDependency(
            _key=key,
            _value=agents or [],
            _implementation=implementation,
            _meta=level.meta.get(key),
        )
        for key, agents in level.dependencies.items()
    ]


@strawberry.type
class ResolvedAgentDependency:
    _key: strawberry.Private[str]
    _value: strawberry.Private[list[BoundAgent]]
    _implementation: strawberry.Private[str | int | None] = None
    _meta: strawberry.Private[DependencyNote | None] = None

    @strawberry_django.field(
        description="The dependency as its implementation declares it, while it still declares it."
    )
    async def dependency(self) -> Dependency | None:
        declared = self._meta.dependency if self._meta is not None else None
        if declared is not None:
            return cast(
                "Dependency | None",
                await models.Dependency.objects.filter(pk=declared).afirst(),
            )
        if self._implementation is None:
            return None
        return cast(
            "Dependency | None",
            await models.Dependency.objects.filter(
                implementation_id=self._implementation, key=self._key
            )
            .order_by("id")
            .afirst(),
        )

    @strawberry_django.field(
        description="Why an assign would refuse this dependency as it is bound here. Only a dry run (dependencyTree) says so; null when it is met."
    )
    def unmet(self) -> str | None:
        return self._meta.unmet if self._meta is not None else None

    @strawberry_django.field(
        description="Whether you could do this dependency yourself (doItMyself). Only a dry run says so."
    )
    def manual_possible(self) -> bool:
        manual = self._meta.manual if self._meta is not None else None
        return manual is not None and manual.possible

    @strawberry_django.field(
        description="Why this dependency cannot be done by hand, when it cannot. Only a dry run says so."
    )
    def manual_refusal(self) -> str | None:
        manual = self._meta.manual if self._meta is not None else None
        return manual.reason if manual is not None else None

    @strawberry_django.field(description="Get a specific argument by key.")
    def values(self) -> str | None:
        return str([agent.model_dump(mode="json") for agent in self._value])

    @strawberry_django.field(description="Get a specific argument by key.")
    def mapped_agents(self) -> list[AgentMapping]:
        return [AgentMapping(_value=agent) for agent in self._value]

    @strawberry_django.field(description="Get the key of the resolved dependency.")
    def key(self) -> str:
        return self._key


@strawberry.type(
    description="A pair of slots a route's mover could be taught now, through its teaching implementation (RFC-2)."
)
class RouteTeach:
    mover: strawberry.ID = strawberry.field(description="The mover to teach.")
    implementation: strawberry.ID = strawberry.field(
        description="Its teaching implementation."
    )
    port: str = strawberry.field(description="The argument that takes the two slots.")
    from_slot: strawberry.ID
    to_slot: strawberry.ID
    source: str
    target: str


@strawberry.type(
    description="A route an implementation declares, as a dry run would bind it: `usable` of `total` member routes (one, unless multi) can be used now."
)
class RouteForecast:
    key: str
    mover: str
    source: str
    target: str
    multi: bool
    missing: bool = strawberry.field(
        description="It keeps the run from starting: nobody was taught it yet, the way changed since, or its mover cannot reach it. A person as the mover needs no teaching."
    )
    total: int
    usable: int
    unmet: list[str] = strawberry.field(
        description="Why it cannot be used now, per member: a move along it will hold, unless it is `missing`."
    )
    teach: list[RouteTeach] = strawberry.field(
        description="The members its mover could be taught now: assign the implementation with the two slots."
    )


@strawberry.type(
    description="What assigning an implementation would bind: its dependency tree, resolved without assigning."
)
class DependencyTree:
    _value: strawberry.Private[ResolveAnswer]
    _implementation: strawberry.Private[str]

    @strawberry_django.field(
        description="The implementation's dependencies, each with the agents it would bind and, below those, their own."
    )
    def dependencies(self) -> list[ResolvedAgentDependency]:
        return resolved_level(self._value, self._implementation)

    @strawberry_django.field(
        description="Whether an assign with these overwrites would go through: nothing in the tree is unmet, and no route is missing."
    )
    def satisfied(self) -> bool:
        return self._value.satisfied

    @strawberry_django.field(
        description="The routes it moves things along, under these bindings: its own and those of the workflows it calls. One that is `missing` keeps it from starting; a move along one that is otherwise unmet holds until a person sees to it (clears the way)."
    )
    def routes(self) -> list[RouteForecast]:
        forecasts = []
        for r in self._value.routes:
            # What the mover's state must hold, on its last report: the server's to read.
            failing = [
                reasons
                for check in r.checks
                if (
                    reasons := route_checks.unmet(
                        check.mover, check.route, check.requires
                    )
                )
            ]
            forecasts.append(
                RouteForecast(
                    key=r.key,
                    mover=r.mover,
                    source=r.source,
                    target=r.target,
                    multi=r.multi,
                    missing=r.missing,
                    total=r.total,
                    usable=max(0, r.usable - len(failing)),
                    unmet=[
                        *r.unmet,
                        *(reason for reasons in failing for reason in reasons),
                    ],
                    teach=[
                        RouteTeach(
                            mover=strawberry.ID(t.mover),
                            implementation=strawberry.ID(t.implementation),
                            port=t.port,
                            from_slot=strawberry.ID(t.from_slot),
                            to_slot=strawberry.ID(t.to_slot),
                            source=t.source,
                            target=t.target,
                        )
                        for t in r.teach
                    ],
                )
            )
        return forecasts
