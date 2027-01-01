"""Staged bloks: one draft per name and one picture per draft."""

import pytest
from arkitekt_datalayer.datalayer import get_current_datalayer
from arkitekt_datalayer.models import MediaStore
from asgiref.sync import sync_to_async
from botocore.exceptions import ClientError
from kante.context import HttpContext

from facade.models import Agent, StagedBlok
from facade.schema import schema
from tests.graphql.test_asset_store import (
    caller,  # noqa: F401 - a fixture
    media_bucket,  # noqa: F401 - a fixture
    png,
    stranger,  # noqa: F401 - a fixture
)

REQUEST = "mutation($input: RequestMediaUploadInput!) { requestMediaUpload(input: $input) { store bucket key } }"
FINISH = "mutation($input: FinishMediaUploadInput!) { finishMediaUpload(input: $input) { id } }"
STAGE = "mutation($input: StageBlokInput!) { stageBlok(input: $input) { id source demo preview { id } } }"
DELETE = "mutation($input: DeleteStagedBlokInput!) { deleteStagedBlok(input: $input) }"


async def _run(context: HttpContext, query: str, **variables: object) -> dict:
    result = await schema.execute(
        query, context_value=context, variable_values=variables
    )
    assert not result.errors, result.errors
    assert result.data is not None
    return result.data


async def _picture(context: HttpContext) -> tuple[str, dict[str, str]]:
    """A finished upload: its store id, and where its bytes are."""
    data = png()
    grant = (
        await _run(
            context,
            REQUEST,
            input={
                "originalFileName": "draft.png",
                "fileSize": len(data),
                "contentType": "image/png",
            },
        )
    )["requestMediaUpload"]
    where = {"Bucket": grant["bucket"], "Key": grant["key"]}
    await sync_to_async(get_current_datalayer()._s3.put_object)(**where, Body=data)
    await _run(context, FINISH, input={"storeId": grant["store"]})
    return grant["store"], where


async def _stored(where: dict[str, str]) -> bool:
    try:
        await sync_to_async(get_current_datalayer()._s3.head_object)(**where)
    except ClientError:
        return False
    return True


@pytest.mark.django_db(transaction=True)
@pytest.mark.asyncio
async def test_staging_a_name_again_replaces_the_draft_and_its_picture(
    caller: tuple[HttpContext, Agent],  # noqa: F811
    media_bucket: None,  # noqa: F811
) -> None:
    context, _ = caller
    first, old = await _picture(context)
    second, new = await _picture(context)
    draft = {"name": "nuclei", "source": "<Blok", "preview": first}
    one = (await _run(context, STAGE, input=draft))["stageBlok"]
    # The same picture again is kept; another takes its place, and the first is gone.
    await _run(context, STAGE, input=draft)
    assert await _stored(old)
    two = (
        await _run(
            context,
            STAGE,
            input={"name": "nuclei", "source": "<Blok/>", "preview": second},
        )
    )["stageBlok"]
    assert two == {
        "id": one["id"],
        "source": "<Blok/>",
        "demo": {},
        "preview": {"id": second},
    }
    assert not await _stored(old) and await _stored(new)
    assert [s async for s in MediaStore.objects.values_list("id", flat=True)] == [
        int(second)
    ]

    # One picture belongs to one draft: it would be deleted under the other.
    shared = await schema.execute(
        STAGE,
        context_value=context,
        variable_values={"input": {"name": "b", "source": "", "preview": second}},
    )
    assert shared.errors and "used elsewhere" in str(shared.errors[0])

    await _run(context, DELETE, input={"id": one["id"]})
    assert not await _stored(new)
    assert not await MediaStore.objects.aexists()


@pytest.mark.django_db(transaction=True)
@pytest.mark.asyncio
async def test_a_draft_is_its_organizations(
    caller: tuple[HttpContext, Agent],  # noqa: F811
    stranger: tuple[HttpContext, Agent],  # noqa: F811
    media_bucket: None,  # noqa: F811
) -> None:
    context, _ = caller
    other, _ = stranger
    store, where = await _picture(context)
    draft = {"name": "nuclei", "source": "<Blok/>", "preview": store}

    # Nobody stages, and so later deletes, a picture that is not theirs.
    taken = await schema.execute(
        STAGE, context_value=other, variable_values={"input": draft}
    )
    assert taken.errors and "not an upload of yours" in str(taken.errors[0])

    made = (await _run(context, STAGE, input=draft))["stageBlok"]
    assert (await _run(other, "{ stagedBloks { id } }"))["stagedBloks"] == []
    for query, variables in (
        ("query($id: ID!) { stagedBlok(id: $id) { id } }", {"id": made["id"]}),
        (DELETE, {"input": {"id": made["id"]}}),
    ):
        refused = await schema.execute(
            query, context_value=other, variable_values=variables
        )
        assert refused.errors
    assert await StagedBlok.objects.acount() == 1 and await _stored(where)
