"""Writing scripts: each write is a revision on top of the head it was made from."""

from __future__ import annotations

import hashlib
import json

from django.db import transaction

from facade import inputs, models
from facade.caller_context import CallerContext


class StaleScriptError(ValueError):
    """The script was changed after the revision a write started from."""

    def __init__(self, script: models.Script, head: models.ScriptRevision) -> None:
        super().__init__(
            f"Script '{script.name}' changed since: its head is revision {head.number} ({head.pk}). Read it again and redo the change on top of it."
        )


def _content(model: inputs.ScriptContentModel) -> dict[str, object]:
    """What a revision holds, as stored: nulls left out, so an optional field added later changes no hash."""
    return model.model_dump(
        mode="json",
        include={"source", "args", "returns", "dependencies", "functions", "bloks"},
        exclude_none=True,
    )


def _hash(content: dict[str, object]) -> str:
    canonical = json.dumps(
        content, sort_keys=True, separators=(",", ":"), ensure_ascii=False
    )
    return hashlib.sha256(canonical.encode()).hexdigest()


def _commit(
    script: models.Script,
    head: models.ScriptRevision | None,
    model: inputs.ScriptContentModel,
    caller: CallerContext,
) -> None:
    content = _content(model)
    content_hash = _hash(content)
    if head is not None and head.content_hash == content_hash:
        return
    script.head = models.ScriptRevision.objects.create(
        script=script,
        number=1 if head is None else head.number + 1,
        parent=head,
        content_hash=content_hash,
        author=caller.user,
        task=caller.task(model.task),
        message=model.message,
        **content,
    )
    script.save(update_fields=["head", "updated_at"])


@transaction.atomic
def create_script(
    model: inputs.CreateScriptInputModel, caller: CallerContext
) -> models.Script:
    """A new script of the caller's organization, with its first revision."""
    if caller.organization is None:
        raise PermissionError(
            "A script belongs to an organization; the caller has none."
        )
    script = models.Script.objects.create(
        organization=caller.organization,
        creator=caller.user,
        name=model.name,
        description=model.description,
    )
    _commit(script, None, model, caller)
    return script


@transaction.atomic
def revise_script(
    script: models.Script, model: inputs.ReviseScriptInputModel, caller: CallerContext
) -> models.Script:
    """The script's next revision; :class:`StaleScriptError` unless ``base`` is still its head."""
    # Locked, so the head cannot move between this check and the write.
    locked = models.Script.objects.select_for_update().get(pk=script.pk)
    head = locked.head
    if head is not None and str(head.pk) != model.base:
        raise StaleScriptError(locked, head)
    _commit(locked, head, model, caller)
    return locked
