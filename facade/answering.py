"""Which agents could serve a dependency, for whoever picks one.

A dependency names an app and its actions: the quick way to the right agent. Where nothing of that
app is there, it is loosened to what a call needs: what the actions take and return, and the fields
of the states, whatever they are called. A pin then says what each name means on the agent.
"""

from collections.abc import Mapping, Sequence
from dataclasses import dataclass

from django.db.models import Exists, OuterRef, Q

from facade import enums, managers, models
from rekuest_core.inputs.models import (
    ActionDemandInputModel,
    PortMatchInputModel,
    StateDemandInputModel,
)

Dependency = models.Dependency | models.BlokDependency


@dataclass(frozen=True)
class Fitting:
    """An action a method could mean, and per argument it passes, which of the action's."""

    action: str
    args: dict[str, list[str]]


def _ports(value: object) -> list[Mapping[str, object]]:
    return [p for p in value if isinstance(p, dict)] if isinstance(value, list) else []


def _is(match: PortMatchInputModel, port: Mapping[str, object]) -> bool:
    """Whether ``port`` is what ``match`` asks for, whatever it is called (takt's `demands.rs`)."""
    for asked, field in (
        (match.kind.value if match.kind else None, "kind"),
        (match.identifier, "identifier"),
        (match.dimension, "dimension"),
    ):
        if asked is not None and port.get(field) != asked:
            return False
    if match.nullable is not None and match.nullable != bool(port.get("nullable")):
        return False
    below = _ports(port.get("children"))
    for child in match.children or []:
        at = below if child.at is None else below[child.at : child.at + 1]
        if not any(
            child.key in (None, port.get("key")) and _is(child, port) for port in at
        ):
            return False
    return True


def _seated(choices: Sequence[Sequence[int]]) -> set[int] | None:
    """A port of its own for each match (its ``choices``), as the ports taken; None: there is none."""
    seats: dict[int, int] = {}

    def seat(match: int, tried: set[int]) -> bool:
        for port in choices[match]:
            if port in tried:
                continue
            tried.add(port)
            if port not in seats or seat(seats[port], tried):
                seats[port] = match
                return True
        return False

    if all(seat(match, set()) for match in range(len(choices))):
        return set(seats)
    return None


def _arguments(
    demand: ActionDemandInputModel, args: object
) -> dict[str, list[str]] | None:
    """Per argument ``demand`` passes, which of ``args`` it could be. None: they do not fit."""
    ports, matches = _ports(args), demand.arg_matches or []
    choices = [[i for i, p in enumerate(ports) if _is(m, p)] for m in matches]
    seated = _seated(choices)
    if seated is None:
        return None
    # One nobody passes must do without. As many as are passed are needed, whichever they are.
    needed = [
        i
        for i, port in enumerate(ports)
        if not port.get("nullable") and port.get("default") is None
    ]
    if len(needed) > len(matches) or any(
        not any(i in choice for choice in choices) for i in needed
    ):
        return None
    return {
        match.key: [str(ports[i].get("key")) for i in choice]
        for match, choice in zip(matches, choices, strict=True)
        if match.key
    }


def _says_something(demand: ActionDemandInputModel | StateDemandInputModel) -> bool:
    return any(value not in (None, []) for value in demand.model_dump().values())


def _action_demands(
    dependency: Dependency, loose: bool
) -> list[tuple[str, ActionDemandInputModel | None]]:
    """What each method demands of its action. None: any action will do."""
    found: list[tuple[str, ActionDemandInputModel | None]] = []
    for action in dependency.get_action_dependencies():
        demand = action.demand or ActionDemandInputModel()
        # A hash names its action outright: it goes by no other name.
        if loose and not demand.hash:
            # Nor does the order of its arguments count: a call passes them by name.
            args = [
                match.model_copy(update={"key": None, "at": None})
                for match in demand.arg_matches or []
            ]
            demand = demand.model_copy(
                update={"key": None, "app": None, "version": None, "arg_matches": args}
            )
        found.append((action.key, demand if _says_something(demand) else None))
    return found


def _field(match: PortMatchInputModel, *, inner: bool = False) -> PortMatchInputModel:
    """A state's field: a record's fields count, not their order. The search cannot
    compare whether one may be null, nor descriptors."""
    children = [_field(child, inner=True) for child in match.children or []]
    return match.model_copy(
        update={
            "at": match.at if inner else None,
            "nullable": None,
            "descriptors": None,
            "children": children or None,
        }
    )


def _state_demands(dependency: Dependency, loose: bool) -> list[StateDemandInputModel]:
    found: list[StateDemandInputModel] = []
    for state in dependency.get_state_dependencies():
        if state.optional:
            continue
        demand = state.demand or StateDemandInputModel()
        fields = [_field(field) for field in demand.matches or []]
        demand = demand.model_copy(update={"matches": fields})
        if loose and not demand.hash:
            demand = demand.model_copy(update={"key": None, "app": None})
        if _says_something(demand):
            found.append(demand)
    return found


def _action_ids(
    demands: list[ActionDemandInputModel | None], organization: int | str
) -> list[list[int] | None]:
    """The actions that meet each demand; None: any."""
    asked = [demand for demand in demands if demand is not None]
    ids = iter(managers.get_action_ids_by_action_demands(asked, organization))
    return [None if demand is None else next(ids) for demand in demands]


def _fitting(
    dependency: Dependency, organization: int | str
) -> dict[str, dict[int, Fitting]]:
    """Per method of ``dependency``, the actions it could mean by any name, by id."""
    methods = {a.key: a.demand for a in dependency.get_action_dependencies()}
    demands = [
        demand or ActionDemandInputModel()
        for _, demand in _action_demands(dependency, loose=True)
    ]
    ids = _action_ids(
        [demand if _says_something(demand) else None for demand in demands],
        organization,
    )
    offered = models.Action.objects.filter(organization_id=organization)
    if None not in ids:
        offered = offered.filter(id__in={i for found in ids for i in found or []})
    rows = list(offered.values_list("id", "key", "args"))
    fitting: dict[str, dict[int, Fitting]] = {}
    for (name, declared), allowed in zip(methods.items(), ids, strict=True):
        within = None if allowed is None else set(allowed)
        found = fitting.setdefault(name, {})
        for pk, key, args in rows:
            if within is not None and pk not in within:
                continue
            if declared is not None and declared.hash:
                found[pk] = Fitting(key, {})
                continue
            means = _arguments(declared or ActionDemandInputModel(), args)
            if means is not None:
                found[pk] = Fitting(key, means)
    return fitting


def agents(
    dependency: Dependency, organization: int | str, prefix: str = "", *, loose: bool
) -> Q:
    """The agents with everything ``dependency`` demands; ``loose``: by any name."""
    own = OuterRef(f"{prefix}pk")
    matched = Q()
    if loose:
        fitting = _fitting(dependency, organization)
        offers: list[list[int] | None] = [list(found) for found in fitting.values()]
    else:
        demands = [demand for _, demand in _action_demands(dependency, loose)]
        offers = _action_ids(demands, organization)
    for ids in offers:
        offered = models.Implementation.objects.filter(agent=own)
        if ids is not None:
            offered = offered.filter(action_id__in=ids)
        matched &= Q(Exists(offered))
    for state in _state_demands(dependency, loose):
        filters = managers.state_demand_state_filters(state)
        matched &= Q(Exists(models.State.objects.filter(agent=own, **filters)))
    if loose:
        # Things and people are bound by who they are.
        apart = [enums.AgentKind.THING.value, enums.AgentKind.HUMAN.value]
        matched &= ~Q(**{f"{prefix}kind__in": apart})
    return matched


def actions(
    dependency: Dependency, agent: int | str, organization: int | str
) -> dict[str, list[Fitting]]:
    """Per method of ``dependency``, the actions of ``agent`` it could mean."""
    offered = models.Implementation.objects.filter(
        agent_id=agent, agent__organization_id=organization
    )
    own = set(offered.values_list("action_id", flat=True))
    return {
        name: sorted(
            {fit.action: fit for pk, fit in found.items() if pk in own}.values(),
            key=lambda fit: fit.action,
        )
        for name, found in _fitting(dependency, organization).items()
    }
