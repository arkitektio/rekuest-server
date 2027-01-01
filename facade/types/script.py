"""Scripts, their revisions, and what a revision needs."""

from __future__ import annotations

import datetime
from typing import TYPE_CHECKING, cast

import strawberry
import strawberry_django
from django.db.models import QuerySet
from kante.types import Info

from facade import models
from facade.types.base import build_prescoped_queryset
from facade.types.demand import ActionDependencyModel, StateDependencyModel
from rekuest_core import scalars as rscalars
from rekuest_core.inputs import models as rimodels
from rekuest_core.objects import models as rmodels
from rekuest_core.objects import types as rtypes

if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.auth import User
    from facade.types.demand import ActionDependency, StateDependency
    from facade.types.task import Task


@strawberry.type(description="An agent a script needs, said as demands.")
class ScriptDependency:
    key: str = strawberry.field(
        description="What the script calls it: a parameter of its `main`, or what its functions name."
    )
    app: str | None = strawberry.field(
        description="Only agents of this app may be bound to it."
    )
    version: str | None = strawberry.field(
        description="Only agents of this version may be bound to it."
    )
    description: str | None
    optional: bool
    auto_resolvable: bool = strawberry.field(
        description="Whether the server may pick the agent; otherwise whoever starts the script does."
    )
    min_viable_instances: int | None
    max_viable_instances: int | None
    action_dependencies: list[ActionDependency] = strawberry.field(
        description="The actions the agent must have."
    )
    state_dependencies: list[StateDependency] = strawberry.field(
        description="The states the agent must have."
    )


@strawberry.type(
    description="A function a script's source calls by name, and the action of a dependency it is."
)
class ScriptFunction:
    name: str
    dependency: str = strawberry.field(description="The key of the dependency.")
    action: str = strawberry.field(
        description="The key of the action among the dependency's action dependencies."
    )


def _dependency(stored: dict[str, object]) -> ScriptDependency:
    dependency = rimodels.AgentDependencyInputModel.model_validate(stored)
    return ScriptDependency(
        key=dependency.key,
        app=dependency.app,
        version=dependency.version,
        description=dependency.description,
        optional=dependency.optional,
        auto_resolvable=dependency.auto_resolvable,
        min_viable_instances=dependency.min_viable_instances,
        max_viable_instances=dependency.max_viable_instances,
        action_dependencies=cast(
            "list[ActionDependency]",
            [
                ActionDependencyModel(**action.model_dump())
                for action in dependency.action_dependencies or []
            ],
        ),
        state_dependencies=cast(
            "list[StateDependency]",
            [
                StateDependencyModel(**state.model_dump())
                for state in dependency.state_dependencies or []
            ],
        ),
    )


@strawberry_django.type(
    models.ScriptRevision,
    description="One state of a script, never changed once written.",
)
class ScriptRevision:
    id: strawberry.ID
    number: int = strawberry_django.field(
        description="The place of this revision in its script's history, from 1."
    )
    script: Script
    parent: ScriptRevision | None = strawberry_django.field(
        description="The revision this one was made from; null for the first."
    )
    source: str = strawberry_django.field(
        description="The script: Python with an `async def main`."
    )
    content_hash: str = strawberry_django.field(
        description="sha256 of everything this revision says: source, ports, dependencies, functions and bloks."
    )
    author: User | None = strawberry_django.field(
        description="The user it was written as."
    )
    task: Task | None = strawberry_django.field(
        description="The task that wrote it, e.g. the turn that ran it first."
    )
    message: str | None = strawberry_django.field(
        description="What changed and why, in a sentence."
    )
    created_at: datetime.datetime

    @strawberry_django.field(description="What it takes.", only=["args"])
    def args(self) -> list[rtypes.ArgPort]:
        return cast(
            "list[rtypes.ArgPort]", [rmodels.ArgPortModel(**i) for i in self.args]
        )

    @strawberry_django.field(description="What it returns.", only=["returns"])
    def returns(self) -> list[rtypes.ReturnPort]:
        return cast(
            "list[rtypes.ReturnPort]",
            [rmodels.ReturnPortModel(**i) for i in self.returns],
        )

    @strawberry_django.field(
        description="The agents it needs, as demands: what fits them runs it.",
        only=["dependencies"],
    )
    def dependencies(self) -> list[ScriptDependency]:
        return [
            _dependency(stored)
            for stored in cast("list[dict[str, object]]", self.dependencies)
        ]

    @strawberry_django.field(
        description="The functions its source calls by name.", only=["functions"]
    )
    def functions(self) -> list[ScriptFunction]:
        return [
            ScriptFunction(**stored)
            for stored in cast("list[dict[str, str]]", self.functions)
        ]

    @strawberry_django.field(
        description="Its args, returns, dependencies, functions and bloks as one JSON value, in the wire spelling (snake_case keys, nulls left out): what an agent runs it from, and a deployment declares.",
        only=["args", "returns", "dependencies", "functions", "bloks"],
    )
    def document(self) -> rscalars.AnyDefault:
        return cast(
            "rscalars.AnyDefault",
            {
                "args": self.args,
                "returns": self.returns,
                "dependencies": self.dependencies,
                "functions": self.functions,
                "bloks": cast("models.ScriptRevision", self).bloks,
            },
        )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.ScriptRevision], info: Info, **kwargs: object
    ) -> QuerySet[models.ScriptRevision]:
        return build_prescoped_queryset(info, queryset, field="script__organization")


@strawberry_django.type(
    models.Script,
    pagination=True,
    description="Python that calls actions, kept to run again: what it says is its head. It runs in an agent, never on the server.",
)
class Script:
    id: strawberry.ID
    name: str
    description: str | None = strawberry_django.field(description="What it is for.")
    creator: User | None = strawberry_django.field(
        description="The user it was first saved as."
    )
    head: ScriptRevision | None = strawberry_django.field(
        description="The latest revision."
    )
    revisions: list[ScriptRevision] = strawberry_django.field(
        description="Its history."
    )
    created_at: datetime.datetime
    updated_at: datetime.datetime

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Script], info: Info, **kwargs: object
    ) -> QuerySet[models.Script]:
        return build_prescoped_queryset(info, queryset, field="organization")
