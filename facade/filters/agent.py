# pyright: reportExplicitAny=false
# strawberry-django's `auto` (a field whose type comes from the model) is itself spelled `Any`.
"""Filters and orders for agents and implementation-agents."""

from __future__ import annotations

import strawberry
import strawberry_django
from django.db.models import Exists, OuterRef, Q, QuerySet
from strawberry import auto
from strawberry.types import Info
from strawberry_django.fields.filter_order import filter_field

from facade import answering, callers, enums, liveness, managers, models
from facade.extent import placeable_q
from rekuest_core import enums as rcenums
from rekuest_core.inputs import types as ritypes

SUPERVISOR_DESCRIPTOR = "@rekuest/supervisor"
"""The one descriptor ``@rekuest/agent`` carries: the app that provisioned the agent's client."""


def _implementing(protocols: list[str]) -> QuerySet[models.Implementation]:
    """The ids of the agents with an implementation listed under any of ``protocols``.

    A subquery, not a join: an agent offering several matching hooks is one agent.
    """
    return models.Implementation.objects.filter(
        action__protocols__name__in=protocols
    ).values("agent_id")


def _supervisor_q(
    prefix: str, operator: rcenums.DescriptorOperator, value: object
) -> Q:
    """One ``requires`` constraint on ``@rekuest/supervisor``, as a filter.

    The operators mean what the runtime's descriptor checks mean (``MATCHES`` is ``==``).
    An agent that declares no supervisor has no value: it satisfies only ``NOT_EQUALS``
    and ``NOT_IN``.
    """
    field = f"{prefix}supervisor"
    match operator:
        case rcenums.DescriptorOperator.EQUALS | rcenums.DescriptorOperator.MATCHES:
            return Q(**{field: value})
        case rcenums.DescriptorOperator.NOT_EQUALS:
            return ~Q(**{field: value}) | Q(**{f"{field}__isnull": True})
        case rcenums.DescriptorOperator.IN:
            return Q(
                **{f"{field}__in": list(value) if isinstance(value, list) else [value]}
            )
        case rcenums.DescriptorOperator.NOT_IN:
            values = list(value) if isinstance(value, list) else [value]
            return ~Q(**{f"{field}__in": values}) | Q(**{f"{field}__isnull": True})
        case rcenums.DescriptorOperator.EXISTS:
            return Q(**{f"{field}__isnull": False})
        case rcenums.DescriptorOperator.CONTAINS:
            return Q(**{f"{field}__contains": value})
        case _:
            raise ValueError(
                f"{SUPERVISOR_DESCRIPTOR} is a string: {operator.value} does not apply to it"
            )


@strawberry_django.filter_type(models.Agent, description="A way to filter agents")
class AgentFilter:
    @filter_field(
        description="Filter by client ID of the app the agent is registered to"
    )
    def client_id(
        self, info: Info, queryset: QuerySet[models.Agent], value: str, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}client__client_id": value}), Q()

    @filter_field(
        description="Agents that can receive work now: a webhook agent, or a connected one with a fresh heartbeat (takt's rule)."
    )
    def available(
        self, info: Info, queryset: QuerySet[models.Agent], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        available = liveness.agent_available_q(prefix)
        return queryset, available if value else ~available

    @filter_field(
        description="Agents with a live connection (true): connected, with a fresh heartbeat. False keeps every other agent, webhook agents included. Unlike `available`, a webhook agent is never connected."
    )
    def connected(
        self, info: Info, queryset: QuerySet[models.Agent], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        live = liveness.agent_live_q(prefix)
        return queryset, live if value else ~live

    @filter_field(description="Leave out agents of these kinds (THING: things)")
    def exclude_kinds(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[enums.AgentKind],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.exclude(**{f"{prefix}kind__in": [v.value for v in value]}), Q()

    @filter_field(description="Things whose label contains this (case-insensitive)")
    def label(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: str,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}thing__label__icontains": value}), Q()

    @filter_field(description="Things made from the design with this hash")
    def made_from(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: str,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}thing__made_from": value}), Q()

    @filter_field(description="Filter by the kind of agent (websocket, webhook, ...)")
    def kind(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: enums.AgentKind,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}kind": value.value}), Q()

    @filter_field(
        description="Agents whose client this app provisioned (e.g. 'plugin_engine'), as lok signed it into their token."
    )
    def supervisor(
        self, info: Info, queryset: QuerySet[models.Agent], value: str, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}supervisor": value}), Q()

    @filter_field(
        description="Agents that can be put in a room (true): they have an extent, a person always; or those that cannot (false)."
    )
    def placeable(
        self, info: Info, queryset: QuerySet[models.Agent], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        rule = placeable_q(prefix)
        return queryset, rule if value else ~rule

    @filter_field(
        description="Agents whose client an app provisioned (true), or nobody (false), as of their last registration."
    )
    def supervised(
        self, info: Info, queryset: QuerySet[models.Agent], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}supervisor__isnull": not value}), Q()

    @filter_field(
        description="Agents meeting a port's descriptor constraints (a picker hands them in as $requires). The only descriptor of @rekuest/agent is @rekuest/supervisor; any other key is refused."
    )
    def requires(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[ritypes.RequiresInput],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        for constraint in value:
            if constraint.key != SUPERVISOR_DESCRIPTOR:
                raise ValueError(
                    f"@rekuest/agent declares no descriptor {constraint.key!r} (only {SUPERVISOR_DESCRIPTOR})"
                )
            queryset = queryset.filter(
                _supervisor_q(prefix, constraint.operator, constraint.value)
            )
        return queryset, Q()

    @filter_field(
        description="The agents that called this task, nearest first: its ancestors' agents, then the agent of the app its run was started from. Never the task's own agent. How an app finds what its caller offers (with actionDemands) and calls it."
    )
    def caller_of(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        ids = callers.caller_agent_ids(value, info.context.request.organization.id)
        return callers.nearest_first(queryset, ids, f"{prefix}id"), Q()

    @filter_field(description="Filter by IDs of the agents")
    def ids(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}id__in": value}), Q()

    @filter_field(description="Filter by implementations of the agents")
    def has_implementations(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(
            **{f"{prefix}implementations__action__hash__in": value}
        ), Q()

    @filter_field(
        description="The agents with at least one implementation listed under any of these protocols, declared as a hint (`on_scene_annotation`) or inferred. Each agent once, however many of its actions match."
    )
    def implements_protocols(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}id__in": _implementing(value)}), Q()

    @filter_field(description="Filter by states of the agents")
    def has_states(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}states__definition__hash__in": value}), Q()

    @filter_field(description="Filter by pinned agents")
    def pinned(
        self, info: Info, queryset: QuerySet[models.Agent], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        user = info.context.request.user
        if value:
            return queryset.filter(**{f"{prefix}pinned_by__id": user.id}), Q()
        else:
            return queryset.exclude(**{f"{prefix}pinned_by__id": user.id}), Q()

    @filter_field(description="Filter by name of the agents")
    def search(
        self, info: Info, queryset: QuerySet[models.Agent], value: str, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        if value == "":
            return queryset, Q()
        return queryset.filter(
            Q(**{f"{prefix}name__icontains": value})
            | Q(**{f"{prefix}display_name__icontains": value})
        ), Q()

    @filter_field(
        description="The agents this word leads to: it is in their name, their app's identifier, or the name or key of one of their actions."
    )
    def mentions(
        self, info: Info, queryset: QuerySet[models.Agent], value: str, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        if value == "":
            return queryset, Q()
        offered = models.Implementation.objects.filter(
            Q(action__name__icontains=value) | Q(action__key__icontains=value),
            agent=OuterRef(f"{prefix}pk"),
        )
        return queryset, (
            Q(**{f"{prefix}name__icontains": value})
            | Q(**{f"{prefix}display_name__icontains": value})
            | Q(**{f"{prefix}app__identifier__icontains": value})
            | Q(Exists(offered))
        )

    @filter_field
    def dependency(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        dep = models.Dependency.objects.get(id=value)
        if dep.app_filter:
            return queryset.filter(**{f"{prefix}app__identifier": dep.app_filter}), Q()
        # It names no app: whoever has the actions and states it names.
        organization = info.context.request.organization.id
        return queryset, answering.agents(dep, organization, prefix, loose=False)

    @filter_field(
        description="The agents that could serve this dependency by other names, of any app: with actions that take and return what it demands, and states with the fields. A pin says what each name means (`actions`, `states`)."
    )
    def loosened_dependency(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        organization = info.context.request.organization.id
        dep = models.Dependency.objects.get(
            id=value, implementation__agent__organization_id=organization
        )
        return queryset, answering.agents(dep, organization, prefix, loose=True)

    @filter_field
    def blok_dependency(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        dep = models.BlokDependency.objects.get(id=value)
        if dep.app_filter:
            return queryset.filter(**{f"{prefix}app__identifier": dep.app_filter}), Q()
        # It names no app: whoever has the actions and states it names.
        organization = info.context.request.organization.id
        return queryset, answering.agents(dep, organization, prefix, loose=False)

    @filter_field
    def distinct(
        self, info: Info, queryset: QuerySet[models.Agent], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.distinct(), Q()

    @filter_field
    def action_demands(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[ritypes.ActionDemandInput],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        # One matcher round trip for all demands. The agent must satisfy EVERY demand, but each
        # demand may be met by a different implementation — hence one Exists() per demand
        # (ANDed) rather than one merged id set or chained M2M joins (which multiply rows).
        # Returned as the Q, so OR/NOT compose; a demand no action meets matches no agent.
        per_demand_ids = managers.get_action_ids_by_action_demands(
            [demand.to_pydantic() for demand in value],
            organization_id=info.context.request.organization.id,
        )

        matched = Q()
        for new_ids in per_demand_ids:
            matched &= Q(
                Exists(
                    models.Implementation.objects.filter(
                        agent=OuterRef(f"{prefix}pk"), action_id__in=new_ids
                    )
                )
            )
        return queryset, matched

    @filter_field
    def state_demands(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[ritypes.StateDemandInput],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        # The agent must satisfy EVERY state demand (one Exists() per demand, ANDed) — each
        # demand may be met by a different State of the agent, mirroring action_demands.
        # app/key match the State's identity columns; matches resolve via the port matcher.
        matched = Q()
        for state_demand in value:
            matched &= Q(
                Exists(
                    models.State.objects.filter(
                        agent=OuterRef(f"{prefix}pk"),
                        **managers.state_demand_state_filters(
                            state_demand.to_pydantic()
                        ),
                    )
                )
            )
        return queryset, matched

    @filter_field(description="Filter by user ID")
    def user(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}user__sub": value}), Q()

    @filter_field(description="Filter using app identifier")
    def app_identifier(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}app__identifier": value}), Q()

    @filter_field(description="Filter based on version string")
    def version_number(
        self, info: Info, queryset: QuerySet[models.Agent], value: str, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}release__version": value}), Q()

    @filter_field(description="Filter based on device")
    def device_id(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}client__device__device_id": value}), Q()


@strawberry_django.order_type(models.Agent)
class AgentOrder:
    last_seen: auto
    installed_at: auto


@strawberry_django.filter_type(models.Agent)
class ImplementationAgentFilter:
    @filter_field(
        description="Implementations of the agents that called this task, nearest first: its ancestors' agents, then the agent of the app its run was started from. Never the task's own agent. How an app finds what its caller offers (with actionDemand) and calls it."
    )
    def caller_of(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        ids = callers.caller_agent_ids(value, info.context.request.organization.id)
        return callers.nearest_first(queryset, ids, f"{prefix}id"), Q()

    @filter_field
    def client_id(
        self, info: Info, queryset: QuerySet[models.Agent], value: str, prefix: str
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}client__client_id": value}), Q()

    @filter_field
    def ids(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}id__in": value}), Q()

    @filter_field
    def has_implementations(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(
            **{f"{prefix}implementations__action__hash__in": value}
        ), Q()

    @filter_field
    def implements_protocols(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}id__in": _implementing(value)}), Q()

    @filter_field
    def has_states(
        self,
        info: Info,
        queryset: QuerySet[models.Agent],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Agent], Q]:
        return queryset.filter(**{f"{prefix}states__definition__hash__in": value}), Q()
