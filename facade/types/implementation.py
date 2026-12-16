"""The Implementation GraphQL type."""

from __future__ import annotations

from typing import TYPE_CHECKING, cast

import strawberry
import strawberry_django
from django.db.models import QuerySet
from kante.types import Info

from facade import enums, filters, models
from facade.types.base import build_prescoped_queryset, row_of
from rekuest_core import enums as renums
from rekuest_core import scalars as rscalars
from rekuest_core.inputs.models import SlotParamInputModel
from rekuest_core.objects import models as rmodels
from rekuest_core.objects import types as rtypes


def _without_nulls(value: object) -> object:
    """A stored call as the renderer reads one: takt stores every unset binding as null."""
    if isinstance(value, dict):
        return {
            key: _without_nulls(item) for key, item in value.items() if item is not None
        }
    if isinstance(value, list):
        return [_without_nulls(item) for item in value]
    return value


@strawberry.type(
    description="A formula for how long an implementation runs, in seconds. The action query filters and sorts by it."
)
class EstimatedRuntime:
    call_json: rscalars.JSONSerializable = strawberry.field(
        description="The pure blok call: arithmetic over args/<port>/<descriptor key> of one structure argument and agent/<hardware>."
    )
    source: str | None = strawberry.field(
        description="The formula as its author wrote it."
    )
    ui_call_json: rscalars.JSONSerializable | None = strawberry.field(
        description="A richer call for the form, which only the frontend evaluates: any pure function, over args/<port>, args/<port>/<descriptor key> and agent/<hardware>."
    )
    ui_source: str | None = strawberry.field(
        description="That formula as its author wrote it."
    )


@strawberry.type(
    description="What an implementation can handle of one structure argument."
)
class ImplementationFit:
    port: str = strawberry.field(description="The key of the argument.")
    call_json: rscalars.JSONSerializable = strawberry.field(
        description="The pure blok call: a comparison over value/<descriptor key> and agent/<hardware>."
    )
    source: str | None = strawberry.field(
        description="The formula as its author wrote it."
    )
    compiled_path: str = strawberry.field(
        description="The formula as the Postgres jsonpath the server tests. A picker hands it to the service that filters the objects."
    )


if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.action import Action
    from facade.types.agent import Agent, Lock
    from facade.types.blok import Blok
    from facade.types.dependency import Dependency, Resolution
    from facade.types.state import State
    from facade.types.task import Task


@strawberry_django.type(
    models.ImplementationInteraction,
    description="A blok an implementation declared with it (an `@ask` or `@inform` method of an interactions protocol): what its tasks hold on until a person answers (ASK) or show while they go on (INFORM). A task names it by `key`.",
)
class ImplementationInteraction:
    id: strawberry.ID
    key: str = strawberry_django.field(
        description="What a task names it by: `<parameter>.<method>` of the action's interactions protocol."
    )
    description: str | None = strawberry_django.field(
        description="What it asks or shows, in a sentence: the message it is listed with."
    )
    blok: Blok = strawberry_django.field(
        description="What it shows: a blok held by implementations only (`heldByAction`), its args and returns ports declared."
    )

    @strawberry_django.field(
        description="ASK: a task holds on it until a person answers through it. INFORM: a task shows it and goes on."
    )
    def role(self) -> enums.TaskBlokRole:
        return enums.TaskBlokRole(self.role)


@strawberry.type(
    description="A slot a person picks when assigning it (RFC-2): its `Slot` parameter. Never picked for them."
)
class SlotParam:
    key: str
    extent: list[float] | None = strawberry.field(
        description="Takes something this big: [x, y, z] in meters, besides what goes there."
    )
    holds: list[str] = strawberry.field(
        description="The thing dependencies its `At` puts there: a picked slot should fit them."
    )


@strawberry_django.type(
    models.Implementation,
    filters=filters.ImplementationFilter,
    ordering=filters.ImplementationOrder,
    pagination=True,
    description="Represents a concrete implementation of an action.",
)
class Implementation:
    id: strawberry.ID = strawberry_django.field(
        description="Unique ID of the implementation."
    )
    interface: str = strawberry_django.field(
        description="Interface string representing the implementation entrypoint."
    )
    agent: Agent = strawberry_django.field(
        description="Agent running this implementation."
    )
    action: Action = strawberry_django.field(description="The action this implements.")
    params: rscalars.AnyDefault = strawberry_django.field(
        description="Arbitrary parameters for the implementation."
    )
    locks: list[Lock] = strawberry_django.field(
        field_name="required_locks",
        description="The agent's locks this implementation takes while it runs.",
    )
    resolutions: list[Resolution] = strawberry_django.field(
        description="The resolved dependencies"
    )
    dependencies: list[Dependency] = strawberry_django.field(
        description="Dependencies required by this action."
    )

    @strawberry_django.field(
        description="Slots a person picks when assigning it: a workflow's `Slot` parameters. Requirements and routes name them by key."
    )
    def slot_params(self) -> list[SlotParam]:
        row = cast("models.Implementation", self)
        return [
            SlotParam(
                key=p.key,
                extent=p.extent,
                holds=[
                    r.get("thing")
                    for r in row.place_requires or []
                    if r.get("kind") == "AT"
                    and r.get("owner") == p.key
                    and not r.get("slot")
                ],
            )
            for p in (
                SlotParamInputModel.model_validate(raw) for raw in row.slot_params or []
            )
        ]

    manipulates: list[State] = strawberry.field(
        description="States that this implementation manipulates."
    )
    higher_order_for: Implementation | None = strawberry_django.field(
        description="If this is a higher-order (wrapper) implementation, the lower implementation it wraps."
    )
    lower_order_implementations: list[Implementation] = strawberry_django.field(
        description="The higher-order implementations that wrap this implementation."
    )
    higher_order_config: rscalars.AnyDefault = strawberry_django.field(
        description="Projection config (bound params, arg/dependency/return maps) when this is a higher-order implementation."
    )
    needs_token: bool = strawberry_django.field(
        description="Whether a signed provenance token is minted when this implementation is assigned."
    )
    provenance_audience: list[str] | None = strawberry_django.field(
        description="Declared audience for the provenance token's `aud`, or null to derive it at dispatch."
    )
    effects: renums.Effects = strawberry_django.field(
        description="What running this implementation again would do to the world. Informational: shown to whoever decides about a lost task."
    )
    execution: renums.Execution = strawberry_django.field(
        description="How this implementation runs: a WORKFLOW may call other actions and is resumed from its journal when its agent dies."
    )
    code_hash: str | None = strawberry_django.field(
        description="A hash of the implementation's code; a resumed workflow is told whether it changed since its run started."
    )
    logo: Blok | None = strawberry_django.field(
        description='The agent\'s action logo blok (`<Blok kind="action" context="logo">`) that draws this implementation\'s action, if it declared one.'
    )
    interactions: list[ImplementationInteraction] = strawberry_django.field(
        description="The bloks it declared to ask a person through or show them, asks and informs both. A task shows only these unless the implementation declares `dynamicAsks` / `dynamicInforms`."
    )
    dynamic_asks: bool = strawberry_django.field(
        description="Whether a task may also ask through a blok made at ask time, or any blok of the organization. Needs the agent's `rekuest_dynamic_ask` scope too."
    )
    dynamic_calls: bool = strawberry_django.field(
        description="Whether a task may also call actions it found at run time, not only its declared dependencies. Needs the agent's `rekuest_dynamic_call` scope too."
    )
    dynamic_informs: bool = strawberry_django.field(
        description="Whether a task may also show a blok made at inform time, or any blok of the organization. Needs the agent's `rekuest_dynamic_inform` scope too."
    )

    @strawberry_django.field(
        only=["estimated_runtime"],
        description="A formula for how long it runs, in seconds. The frontend evaluates it against the form, the descriptors of the structures picked there and the agent; null when none was declared.",
    )
    def estimated_runtime(self) -> EstimatedRuntime | None:
        estimate = row_of(self, models.Implementation).estimated_runtime
        if estimate is None:
            return None
        ui_call = estimate.get("ui_call")
        return EstimatedRuntime(
            call_json=_without_nulls(estimate["call"]),
            source=estimate.get("source"),
            ui_call_json=_without_nulls(ui_call) if ui_call else None,
            ui_source=estimate.get("ui_source"),
        )

    @strawberry_django.field(
        only=["fits"],
        description="What it can handle, per argument: an action is not offered for an object no live implementation fits, and the agent refuses one that reaches it anyway.",
    )
    def fits(self) -> list[ImplementationFit]:
        return [
            ImplementationFit(
                port=fit.port_key,
                call_json=_without_nulls(fit.call),
                source=fit.source,
                compiled_path=fit.compiled_jsonpath,
            )
            for fit in row_of(self, models.Implementation).fits.all()
        ]

    @strawberry_django.field(
        description="Constructed name for display, combining interface and agent name."
    )
    def name(self) -> str:
        return self.interface + "@" + self.agent.name

    @strawberry_django.field(
        description="Implementations on this agent whose action is a test for this implementation's action."
    )
    def tests(self, info: Info) -> list[Implementation]:
        row = row_of(self, models.Implementation)
        return cast(
            "list[Implementation]",
            list(
                models.Implementation.objects.filter(
                    agent=row.agent, action__in=row.action.tests.all()
                )
            ),
        )

    @strawberry_django.field(
        description="Non-fatal registration findings, e.g. validator/effect calls naming operations that neither the base catalog nor the definition's catalog provides."
    )
    def diagnostics(self) -> list[rtypes.Diagnostic]:
        return cast(
            "list[rtypes.Diagnostic]",
            [rmodels.DiagnosticModel(**i) for i in self.diagnostics],
        )

    @strawberry_django.field(
        description="Get the latest completed task created by the current user."
    )
    def my_latest_task(self, info: Info) -> Task | None:
        row = row_of(self, models.Implementation)
        user = info.context.request.user
        return cast(
            "Task | None",
            (
                row.tasks.filter(
                    implementation=row.pk,
                    is_done=True,
                    caller__user=user,
                )
                .order_by("-created_at")
                .first()
            ),
        )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Implementation], info: Info, **kwargs: object
    ) -> QuerySet[models.Implementation]:
        return build_prescoped_queryset(info, queryset, field="action__organization")
