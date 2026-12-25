"""Loosening a dependency: whoever takes and returns the same, whatever its app calls it."""

import pytest

from facade import answering, models
from rekuest_core.enums import PortKind
from rekuest_core.inputs.models import ActionDependencyInputModel
from tests.factories import create_agent_for_registry, create_registry_bundle
from tests.models.test_action_matching import action_demand, make_action, pm


@pytest.mark.django_db
def test_a_loosened_dependency_is_met_by_other_names_but_not_by_other_ports() -> None:
    user, _, org, caller = create_registry_bundle("loosen")
    agent = create_agent_for_registry(caller, user, org, "loosen")
    ports = [
        {"key": "dry", "kind": "BOOL", "nullable": True},
        {"key": "script", "kind": "STRING", "nullable": False},
    ]
    same = make_action(org, "loosen-start", args=ports)
    other = make_action(org, "loosen-home", args=[])
    for action in (same, other):
        models.Implementation.objects.create(
            agent=agent, action=action, interface=action.key
        )
    takes = pm(at=0, key="protocol", kind=PortKind.STRING)
    demand = action_demand(arg_matches=[takes]).model_copy(
        update={"key": "run_protocol", "app": "elsewhere"}
    )
    method = ActionDependencyInputModel(key="run", demand=demand)
    dependency = models.Dependency(
        key="robot", action_demands=[method.model_dump(mode="json")]
    )

    def serving(*, loose: bool) -> list[models.Agent]:
        matched = answering.agents(dependency, org.pk, loose=loose)
        return list(models.Agent.objects.filter(matched))

    assert serving(loose=False) == []
    assert serving(loose=True) == [agent]
    assert answering.actions(dependency, agent.pk, org.pk) == {
        "run": [answering.Fitting(same.key, {"protocol": ["script"]})]
    }
