"""What schedules and triggers share when they are written: the target of their runs.

A rule (a schedule, a trigger) runs an action, optionally pinned to one agent's implementation.
The checks here are made once, when the rule is created, changed or imported with a wiregram,
so a rule that could never run is refused then instead of failing on every firing.
"""

from __future__ import annotations

from django.conf import settings

from facade import inputs, models
from facade.json_types import JSONObject


def check_pin_names_an_implementation(
    action: models.Action, agent: models.Agent | None, interface: str | None
) -> None:
    """A pin is an agent together with one of its interfaces, implementing ``action``."""
    if (agent is None) != (interface is None):
        raise ValueError("Pin an agent with both agent and interface, or give neither")
    if (
        agent is not None
        and not models.Implementation.objects.filter(
            agent=agent, interface=interface, action=action
        ).exists()
    ):
        raise ValueError(
            f"Agent {agent.pk} has no implementation {interface!r} of this action"
        )


def check_pin(
    action: models.Action, agent: models.Agent | None, interface: str | None
) -> None:
    """The pin of a rule: an implementation of ``action``, and there for a stateful action.

    Nobody is asked when a rule fires, so a stateful action's rule says where it runs. (A
    shortcut is run by a person, who can still be asked: it only has to name an implementation
    when it names one, see ``check_pin_names_an_implementation``.)
    """
    check_pin_names_an_implementation(action, agent, interface)
    if agent is None and action.stateful:
        # Its runs would be refused one by one: a stateful action reads or changes the state of
        # the agent that runs it, so a rule says which agent that is.
        raise ValueError(
            f"A stateful action is assigned to a named agent: pin {action.name} to an agent and one of its interfaces"
        )


def chosen(
    given: list[inputs.ResolvedDependencyInput] | None,
) -> list[inputs.ResolvedDependencyInputModel]:
    """The dependencies a rule was given, as an assign's are read."""
    return [entry.to_pydantic() for entry in given or []]


def stored_choice(
    rule: models.Schedule | models.Trigger,
) -> list[inputs.ResolvedDependencyInputModel]:
    """Who ``rule`` uses already."""
    return [
        inputs.ResolvedDependencyInputModel.model_validate(entry)
        for entry in rule.dependencies
    ]


def check_dependencies(
    action: models.Action,
    agent: models.Agent | None,
    interface: str | None,
    chosen: list[inputs.ResolvedDependencyInputModel],
) -> list[JSONObject]:
    """Who a rule's runs use, as stored; refused while somebody has to choose.

    A person is asked when they start a run, and nobody when a rule fires: what does not resolve
    itself is chosen with the rule. The names chosen for are one implementation's, so such a rule
    is pinned to it.
    """
    if chosen and agent is None:
        raise ValueError(
            "Choosing agents for its dependencies needs the rule pinned to an agent and one of its interfaces"
        )
    implementations = models.Implementation.objects.filter(action=action)
    if agent is not None:
        implementations = implementations.filter(agent=agent, interface=interface)
    named = {entry.key for entry in chosen if entry.mapped_agents or entry.auto_resolve}
    needed = [
        {
            key
            for key in implementation.dependencies.filter(
                auto_resolvable=False, optional=False
            ).values_list("key", flat=True)
            if key not in named
        }
        for implementation in implementations
    ]
    if needed and all(needed):
        pin = " (and pin it to the agent that runs it)" if agent is None else ""
        raise ValueError(
            f"Nobody can be asked when it fires: choose who {', '.join(sorted(needed[0]))} is{pin}"
        )
    _check_agents(action.organization.pk, chosen)
    return [entry.model_dump(mode="json", exclude_none=True) for entry in chosen]


def _check_agents(
    organization: int, chosen: list[inputs.ResolvedDependencyInputModel]
) -> None:
    for entry in chosen:
        for mapped in entry.mapped_agents:
            if not models.Agent.objects.filter(
                pk=mapped.agent, organization=organization
            ).exists():
                raise ValueError(
                    f"{entry.key}: there is no agent {mapped.agent} in your organization"
                )
            _check_agents(organization, mapped.dependencies or [])


def check_provenance(
    action: models.Action, agent: models.Agent | None, interface: str | None, why: str
) -> None:
    """Refuse targets whose runs could never get a provenance token.

    A rule's run has no human request behind it; a strict provenance policy refuses to mint for
    that, so every run would fail. ``why`` says so in the rule's own terms.
    """
    if not settings.PROVENANCE.get("STRICT"):
        return
    implementations = models.Implementation.objects.filter(action=action)
    if agent is not None:
        implementations = implementations.filter(agent=agent, interface=interface)
    if implementations.filter(needs_token=True).exists():
        raise ValueError(why)


def check_policies(
    *, max_runs: int | None = None, debounce_seconds: int | None = None
) -> None:
    """The limits a rule may carry: a positive run limit, and a debounce window signals outlive.

    Debounce looks back over stored firings, which go with their signals: a window longer than
    signal retention could not be honoured.
    """
    if max_runs is not None and max_runs < 1:
        raise ValueError("maxRuns must be at least 1")
    if debounce_seconds is not None:
        if debounce_seconds < 1:
            raise ValueError("debounceSeconds must be at least 1")
        retention: int = settings.SIGNAL_RETENTION_SECONDS
        if retention and debounce_seconds > retention:
            raise ValueError(
                f"debounceSeconds cannot exceed the signal retention ({retention} s)"
            )


def exhausted(rule: models.Schedule | models.Trigger) -> bool:
    """Whether a rule stopped by itself: its end passed, or it created its last allowed run."""
    from django.utils import timezone

    if rule.ends_at is not None and rule.ends_at <= timezone.now():
        return True
    return rule.max_runs is not None and rule.run_count >= rule.max_runs
