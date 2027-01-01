"""Scripts: revisions on top of the head they were made from, seen by their organization alone."""

import pytest
from asgiref.sync import sync_to_async
from django.db import connection
from kante.context import HttpContext

from facade.models import Agent, Caller, ScriptRevision
from facade.schema import schema
from tests.factories import build_task_for_agent_caller, create_agent_for_registry
from tests.graphql.test_cross_tenant_isolation import OTHER_TOKEN, tenant_context

SOURCE = "async def main(x: float):\n    return await measure(x)\n"
NEEDS = {
    "dependencies": [
        {
            "key": "lab",
            "optional": False,
            "autoResolvable": True,
            "actionDependencies": [{"key": "measure", "optional": False}],
        }
    ],
    "functions": [{"name": "measure", "dependency": "lab", "action": "measure"}],
}
SCRIPT = "{ id head { id number source document task { id } functions { name } dependencies { actionDependencies { key } } } }"
CREATE = (
    f"mutation M($input: CreateScriptInput!) {{ createScript(input: $input) {SCRIPT} }}"
)
REVISE = (
    f"mutation M($input: ReviseScriptInput!) {{ reviseScript(input: $input) {SCRIPT} }}"
)


async def _write(context: HttpContext, document: str, **input: object) -> dict:
    result = await schema.execute(
        document, context_value=context, variable_values={"input": input}
    )
    assert not result.errors, result.errors
    assert result.data is not None
    return next(iter(result.data.values()))


@pytest.mark.django_db(transaction=True)
@pytest.mark.asyncio
async def test_a_revision_lands_only_on_the_head_it_was_made_from() -> None:
    context, *_ = await sync_to_async(tenant_context)()
    first = await _write(context, CREATE, name="measure", source=SOURCE, **NEEDS)
    assert first["head"]["functions"] == [{"name": "measure"}]
    assert first["head"]["dependencies"] == [
        {"actionDependencies": [{"key": "measure"}]}
    ]

    edit = {"script": first["id"], "base": first["head"]["id"], **NEEDS}
    same = await _write(context, REVISE, source=SOURCE, **edit)
    assert same["head"]["id"] == first["head"]["id"], "equal content wrote a revision"
    blok = {"vocab": 2, "source": '<Blok kind="action"><span>{args.x}</span></Blok>'}
    second = await _write(context, REVISE, source=SOURCE, bloks=[blok], **edit)
    assert second["head"]["number"] == 2, "a blok is part of what a script says"
    assert second["head"]["document"]["bloks"][0]["source"] == blok["source"]

    stale = await schema.execute(
        REVISE,
        context_value=context,
        variable_values={"input": {"source": SOURCE + "# lost\n", **edit}},
    )
    assert stale.errors and "changed since" in str(stale.errors[0])


@pytest.mark.django_db(transaction=True)
@pytest.mark.asyncio
async def test_a_script_is_its_organizations_alone() -> None:
    context, *_ = await sync_to_async(tenant_context)()
    other, *_ = await sync_to_async(tenant_context)(OTHER_TOKEN)
    script = await _write(context, CREATE, name="measure", source=SOURCE, **NEEDS)

    listed = await schema.execute("{ scripts { id } }", context_value=other)
    assert listed.data == {"scripts": []}, listed.errors
    for document, input in (
        ("query Q($id: ID!) { script(id: $id) { id } }", {"id": script["id"]}),
        (
            "query Q($id: ID!) { scriptRevision(id: $id) { source } }",
            {"id": script["head"]["id"]},
        ),
        (
            "mutation M($id: ID!) { deleteScript(input: {id: $id}) }",
            {"id": script["id"]},
        ),
    ):
        answer = await schema.execute(
            document, context_value=other, variable_values=input
        )
        assert answer.errors, f"another organization got {answer.data}"


@pytest.mark.django_db(transaction=True)
@pytest.mark.asyncio
async def test_a_script_outlives_the_task_that_wrote_it() -> None:
    """takt deletes tasks with its own SQL: the database lets go, not Django."""
    context, user, client, organization = await sync_to_async(tenant_context)()

    def lab() -> Agent:
        caller, _ = Caller.objects.get_or_create(
            client=client, user=user, organization=organization
        )
        return create_agent_for_registry(caller, user, organization, "script")

    agent = await sync_to_async(lab)()
    task = await build_task_for_agent_caller(agent.pk, "script-task")
    script = await _write(
        context, CREATE, name="measure", source=SOURCE, task=str(task.pk), **NEEDS
    )
    assert script["head"]["task"] == {"id": str(task.pk)}

    def delete() -> None:
        with connection.cursor() as cursor:
            cursor.execute("DELETE FROM facade_task WHERE id = %s", [task.pk])

    await sync_to_async(delete)()
    revision = await ScriptRevision.objects.aget(pk=script["head"]["id"])
    assert revision.task_id is None
