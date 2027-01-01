"""Mutations of scripts."""

from typing import cast

import strawberry
from kante.types import Info

from facade import inputs, models, scripts, types
from facade.caller_context import CallerContext
from facade.types.base import scoped_get


def create_script(info: Info, input: inputs.CreateScriptInput) -> types.Script:
    """Keep a new script."""
    return cast(
        "types.Script",
        scripts.create_script(input.to_pydantic(), CallerContext.from_info(info)),
    )


def revise_script(info: Info, input: inputs.ReviseScriptInput) -> types.Script:
    """Write a script's next revision."""
    model = input.to_pydantic()
    return cast(
        "types.Script",
        scripts.revise_script(
            scoped_get(models.Script, info, model.script),
            model,
            CallerContext.from_info(info),
        ),
    )


def update_script(info: Info, input: inputs.UpdateScriptInput) -> types.Script:
    """Rename a script, or describe it anew."""
    script = scoped_get(models.Script, info, input.id)
    if input.name is not None:
        script.name = input.name
    if input.description is not None:
        script.description = input.description
    script.save(update_fields=["name", "description", "updated_at"])
    return cast("types.Script", script)


def delete_script(info: Info, input: inputs.DeleteScriptInput) -> strawberry.ID:
    """Delete a script and its revisions."""
    scoped_get(models.Script, info, input.id).delete()
    return input.id
