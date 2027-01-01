"""Inputs of scripts: Python that calls actions, and what it needs."""

from __future__ import annotations

import ast

import strawberry
from pydantic import BaseModel, Field, field_validator, model_validator
from strawberry.experimental import pydantic

from rekuest_core.inputs import models as rimodels
from rekuest_core.inputs import types as ritypes

MAX_SOURCE = 200_000
"""How many characters of source a script may have."""


def check_source(source: str) -> None:
    """Python with a top-level ``async def main``; ``ValueError`` otherwise. Nothing is run."""
    try:
        module = ast.parse(source)
    except (SyntaxError, ValueError, RecursionError, MemoryError) as error:
        raise ValueError(f"The source is not Python: {error}") from None
    if not any(
        isinstance(node, ast.AsyncFunctionDef) and node.name == "main"
        for node in module.body
    ):
        raise ValueError("The source needs an `async def main(...)`.")


class ScriptFunctionInputModel(BaseModel):
    """A function the source calls by name, and the action it is."""

    name: str = Field(min_length=1, description="What the source calls it.")
    dependency: str = Field(
        description="The key of the dependency whose agent runs it."
    )
    action: str = Field(
        description="The key of the action among that dependency's action dependencies."
    )


@pydantic.input(
    ScriptFunctionInputModel,
    description="A function a script's source calls by name, and the action of a dependency it is.",
)
class ScriptFunctionInput:
    name: str
    dependency: str
    action: str


class ScriptContentModel(BaseModel):
    """Everything a script revision says. A revision is written whole: its parts depend on each other."""

    source: str = Field(
        max_length=MAX_SOURCE,
        description="The script: Python with an `async def main`. It is kept, never run here.",
    )
    args: list[rimodels.ArgPortInputModel] = Field(
        default_factory=list, description="What it takes."
    )
    returns: list[rimodels.ReturnPortInputModel] = Field(
        default_factory=list, description="What it returns."
    )
    dependencies: list[rimodels.AgentDependencyInputModel] = Field(
        default_factory=list, description="The agents it needs, as demands."
    )
    functions: list[ScriptFunctionInputModel] = Field(
        default_factory=list,
        description="The functions its source calls by name, each an action of a dependency.",
    )
    bloks: list[rimodels.ActionBlokInputModel] = Field(
        default_factory=list,
        description="The bloks of the action it is deployed as, one per context and phase: how a client shows a run of it, and starts one. They name its dependencies by key.",
    )
    message: str | None = Field(
        default=None,
        description="What changed and why, in a sentence; kept with the revision.",
    )
    task: str | None = Field(
        default=None,
        description="The task that writes this, one the calling client's agent runs.",
    )

    @field_validator(
        "args", "returns", "dependencies", "functions", "bloks", mode="before"
    )
    @classmethod
    def none_is_empty(cls, value: object) -> object:
        """A list a GraphQL client leaves out, or sends as null, is empty."""
        return [] if value is None else value

    @model_validator(mode="after")
    def check_parts(self) -> ScriptContentModel:
        """The source is a script, and every function it calls is one it declares a need for."""
        check_source(self.source)
        actions = {
            dependency.key: {
                action.key for action in dependency.action_dependencies or []
            }
            for dependency in self.dependencies
        }
        if len(actions) != len(self.dependencies):
            raise ValueError("Two dependencies have the same key.")
        if len({function.name for function in self.functions}) != len(self.functions):
            raise ValueError("Two functions have the same name.")
        for function in self.functions:
            if function.action not in actions.get(function.dependency, set()):
                raise ValueError(
                    f"The function {function.name!r} is {function.dependency}.{function.action}, which no dependency declares."
                )
        slots = {(blok.phase, blok.context) for blok in self.bloks}
        if len(slots) != len(self.bloks):
            raise ValueError("Two bloks have the same context and phase.")
        for blok in self.bloks:
            rimodels.check_action_blok(
                blok, self.dependencies, [port.key for port in self.args]
            )
        return self


class CreateScriptInputModel(ScriptContentModel):
    """A new script and its first revision."""

    name: str = Field(
        min_length=1, max_length=200, description="A human-readable name."
    )
    description: str | None = Field(default=None, description="What it is for.")


@pydantic.input(
    CreateScriptInputModel, description="A new script, with its first revision."
)
class CreateScriptInput:
    name: str
    source: str
    description: str | None = None
    args: list[ritypes.ArgPortInput] | None = None
    returns: list[ritypes.ReturnPortInput] | None = None
    dependencies: list[ritypes.AgentDependencyInput] | None = None
    functions: list[ScriptFunctionInput] | None = None
    bloks: list[ritypes.ActionBlokInput] | None = None
    message: str | None = None
    task: strawberry.ID | None = None


class ReviseScriptInputModel(ScriptContentModel):
    """A new revision of a script, on top of the one it was made from."""

    script: str = Field(description="The script to revise.")
    base: str = Field(
        description="The revision this was made from. Refused unless it is still the head."
    )


@pydantic.input(
    ReviseScriptInputModel,
    description="A new revision of a script, written whole, on top of the head it was made from.",
)
class ReviseScriptInput:
    script: strawberry.ID
    base: strawberry.ID
    source: str
    args: list[ritypes.ArgPortInput] | None = None
    returns: list[ritypes.ReturnPortInput] | None = None
    dependencies: list[ritypes.AgentDependencyInput] | None = None
    functions: list[ScriptFunctionInput] | None = None
    bloks: list[ritypes.ActionBlokInput] | None = None
    message: str | None = None
    task: strawberry.ID | None = None


@strawberry.input(description="What to call a script; a part left out stays.")
class UpdateScriptInput:
    id: strawberry.ID
    name: str | None = None
    description: str | None = None


@strawberry.input(description="Input for deleting a script.")
class DeleteScriptInput:
    id: strawberry.ID
