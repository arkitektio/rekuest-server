"""Which agents could serve a dependency, for whoever picks one.

A dependency names an app and its actions: the quick way to the right agent. Where nothing of that
app is there, it is loosened to what a call needs: what the actions take and return, and the fields
of the states, whatever they are called. A pin then says what each name means on the agent.
"""

from django.db.models import Exists, OuterRef, Q

from facade import enums, managers, models
from rekuest_core.inputs.models import (
    ActionDemandInputModel,
    PortMatchInputModel,
    StateDemandInputModel,
)

Dependency = models.Dependency | models.BlokDependency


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
            demand = demand.model_copy(
                update={"key": None, "app": None, "version": None}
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


def agents(
    dependency: Dependency, organization: int | str, prefix: str = "", *, loose: bool
) -> Q:
    """The agents with everything ``dependency`` demands; ``loose``: by any name."""
    own = OuterRef(f"{prefix}pk")
    matched = Q()
    demands = [demand for _, demand in _action_demands(dependency, loose)]
    for ids in _action_ids(demands, organization):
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
) -> dict[str, list[str]]:
    """Per method of ``dependency``, the actions of ``agent`` it could mean, by key."""
    demands = _action_demands(dependency, loose=True)
    found: dict[str, list[str]] = {}
    ids = _action_ids([demand for _, demand in demands], organization)
    for (name, _), allowed in zip(demands, ids, strict=True):
        offered = models.Implementation.objects.filter(
            agent_id=agent, agent__organization_id=organization
        )
        if allowed is not None:
            offered = offered.filter(action_id__in=allowed)
        keys = offered.values_list("action__key", flat=True)
        found[name] = sorted(set(keys))
    return found
