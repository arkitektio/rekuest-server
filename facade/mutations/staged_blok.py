"""Mutations of staged bloks. A draft has one picture: the one before it is deleted, not kept."""

import logging
from typing import cast

import strawberry
from arkitekt_datalayer import storage
from arkitekt_datalayer.models import MediaStore
from django.db import transaction
from kante.types import Info

from facade import inputs, models, types
from facade.caller_context import CallerContext
from facade.types.base import scoped_get

logger = logging.getLogger(__name__)


def _drop(store: MediaStore) -> None:
    """Delete a picture nothing shows any more; what cannot be deleted now is left to the nightly purge."""
    try:
        store.delete()
    except Exception:
        logger.exception("The picture %s was not deleted; the purge retries", store.pk)
        storage.flag_orphaned([store])


def _picture(caller: CallerContext, id: str) -> MediaStore:
    """The finished picture ``id``, which the caller uploaded and nothing else uses: it is deleted with the draft."""
    try:
        store = MediaStore.objects.select_for_update(of=("self",)).get(
            id=id, organization=caller.organization, creator=caller.user
        )
    except MediaStore.DoesNotExist:
        raise PermissionError(f"Media store {id} is not an upload of yours.") from None
    if not store.populated:
        raise ValueError(f"Media store {id} is not finished yet.")
    return store


def stage_blok(info: Info, input: inputs.StageBlokInput) -> types.StagedBlok:
    """Keep a draft and its picture, in place of the caller's draft of the same name."""
    model = input.to_pydantic()
    caller = CallerContext.from_info(info)
    with transaction.atomic():
        picture = _picture(caller, model.preview)
        # Locked, so of two drafts staged at once each picture is replaced, and deleted, once.
        draft = (
            models.StagedBlok.objects.select_for_update()
            .filter(
                organization=caller.organization, creator=caller.user, name=model.name
            )
            .first()
        )
        shown = draft.preview_id if draft is not None else None
        if shown != picture.pk and storage.referrers_of(picture):
            raise ValueError(
                f"Media store {model.preview} is used elsewhere: upload a picture for this draft."
            )
        content = dict(
            source=model.source,
            demo=model.demo or {},
            width=model.width,
            preview=picture,
        )
        draft, _ = models.StagedBlok.objects.update_or_create(
            organization=caller.organization,
            creator=caller.user,
            name=model.name,
            defaults=content,
        )
        if shown is not None and shown != picture.pk:
            before = MediaStore.objects.get(pk=shown)
            transaction.on_commit(lambda: _drop(before))
    return cast("types.StagedBlok", draft)


def delete_staged_blok(
    info: Info, input: inputs.DeleteStagedBlokInput
) -> strawberry.ID:
    """Delete a draft and its picture."""
    with transaction.atomic():
        draft = scoped_get(models.StagedBlok, info, input.id)
        picture = draft.preview
        draft.delete()
        transaction.on_commit(lambda: _drop(picture))
    return input.id
