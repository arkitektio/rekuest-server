"""Remixing agents' own bloks into one custom blok (``remixBlok``).

An agent's own blok (the materialization it declares) is its app's: nobody changes or deletes
it. A remix draws one or more of them, from one agent or several, in a custom blok a user owns:
each source's own agent (``self``) becomes a binding of its own, a panel's sources sit side by
side in a grid, and the remix is installed on the agents it came from. It remembers what it was
remixed from (``Blok.remixedFrom``), and each source lists it (``MaterializedBlok.remixes``).
"""

import pytest
from asgiref.sync import sync_to_async
from authentikate.models import App, Client, Device, Release
from kante.context import HttpContext

from facade.models import Agent, Blok, BlokDependency, Caller, MaterializedBlok, Module
from facade.schema import schema
from tests.registered import blok as blok_tree
from tests.registered import local, node

REMIX = """
    mutation Remix($input: RemixBlokInput!) {
        remixBlok(input: $input) {
            id
            name
            agentMappings { key agent { id } }
            blok {
                id
                name
                provided
                context
                componentTree
                dependencies { key }
                remixedFrom { id }
            }
        }
    }
"""

REMIXES = """
    query Remixes($id: ID!) {
        materializedBlok(id: $id) { remixes { id name } }
    }
"""


def _agent_blok(
    context: HttpContext,
    app: str,
    name: str,
    *body: dict,
    drawn: str = "panel",
) -> dict:
    """An agent of the app ``app`` and its own blok ``name`` drawing ``body``."""
    org, user = context.request.organization, context.request.user
    client = Client.objects.create(
        client_id=f"{app}-{name}-client",
        device=Device.objects.create(device_id=f"{app}-{name}-device"),
    )
    Caller.objects.create(client=client, user=user, organization=org)
    release = Release.objects.get_or_create(
        app=App.objects.get_or_create(identifier=app)[0], version="1.0.0"
    )[0]
    agent = Agent.objects.create(
        app=release.app,
        hash=f"{app}-{name}",
        release=release,
        user=user,
        client=client,
        organization=org,
    )
    module = Module.objects.get_or_create(name="orkestrator", organization=org)[0]
    blok = Blok.objects.create(
        name=name,
        creator=user,
        organization=org,
        module=module,
        app=release.app,
        context=drawn.upper(),
        declaration_hash=f"{app}{name}".ljust(64, "0")[:64],
        components=[blok_tree("agent", drawn, *body)],
    )
    BlokDependency.objects.create(blok=blok, key="self")
    slot = MaterializedBlok.objects.create(
        blok=blok, declared_by=agent, name=name, description=""
    )
    return {"agent": agent, "slot": slot}


def _children(tree: dict) -> list[dict]:
    return tree.get("children") or []


@pytest.mark.django_db(transaction=True)
@pytest.mark.asyncio
class TestRemixBlok:
    async def test_two_agents_panels_are_drawn_side_by_side_and_installed_on_both(
        self, authenticated_context: HttpContext
    ) -> None:
        make = sync_to_async(_agent_blok)
        stage = await make(
            authenticated_context,
            "live.arkitekt.stage",
            "Stage",
            local("speed", kind="FLOAT", default=1.0),
            node("Box", label="stage"),
        )
        camera = await make(
            authenticated_context, "live.arkitekt.camera", "Camera", node("Box")
        )

        result = await schema.execute(
            REMIX,
            context_value=authenticated_context,
            variable_values={
                "input": {
                    "materializedBloks": [
                        str(stage["slot"].id),
                        str(camera["slot"].id),
                    ]
                }
            },
        )

        assert not result.errors, result.errors
        assert result.data is not None
        remix = result.data["remixBlok"]
        assert remix["name"] == "Stage + Camera"
        assert remix["blok"]["provided"] is False
        assert remix["blok"]["context"] == "PANEL"
        assert sorted(d["key"] for d in remix["blok"]["dependencies"]) == [
            "camera",
            "stage",
        ]
        assert {m["key"]: m["agent"]["id"] for m in remix["agentMappings"]} == {
            "stage": str(stage["agent"].id),
            "camera": str(camera["agent"].id),
        }
        assert {row["id"] for row in remix["blok"]["remixedFrom"]} == {
            str(stage["slot"].id),
            str(camera["slot"].id),
        }

        root = remix["blok"]["componentTree"]
        if isinstance(root, list):
            root = root[0]
        components = [child["component"] for child in _children(root)]
        # The declaration first, then one grid holding a cell per agent.
        assert components == ["local", "Grid"]
        cells = _children(_children(root)[1])
        assert len(cells) == 2
        assert _children(cells[0])[0]["component"] == "Box"

        listed = await schema.execute(
            REMIXES,
            context_value=authenticated_context,
            variable_values={"id": str(stage["slot"].id)},
        )
        assert not listed.errors, listed.errors
        assert listed.data is not None
        assert [row["name"] for row in listed.data["materializedBlok"]["remixes"]] == [
            "Stage + Camera"
        ]

    async def test_two_bloks_of_one_app_get_two_bindings(
        self, authenticated_context: HttpContext
    ) -> None:
        make = sync_to_async(_agent_blok)
        left = await make(
            authenticated_context, "live.arkitekt.stage", "Left", node("Box")
        )
        right = await make(
            authenticated_context, "live.arkitekt.stage", "Right", node("Box")
        )

        result = await schema.execute(
            REMIX,
            context_value=authenticated_context,
            variable_values={
                "input": {
                    "materializedBloks": [str(left["slot"].id), str(right["slot"].id)],
                    "name": "Both stages",
                }
            },
        )

        assert not result.errors, result.errors
        assert result.data is not None
        remix = result.data["remixBlok"]
        assert remix["name"] == "Both stages"
        assert {m["key"]: m["agent"]["id"] for m in remix["agentMappings"]} == {
            "stage": str(left["agent"].id),
            "stage2": str(right["agent"].id),
        }

    async def test_a_panel_and_a_scene_are_not_remixed_together(
        self, authenticated_context: HttpContext
    ) -> None:
        make = sync_to_async(_agent_blok)
        panel = await make(
            authenticated_context, "live.arkitekt.a", "Panel", node("Box")
        )
        scene = await make(
            authenticated_context,
            "live.arkitekt.b",
            "Scene",
            node("Box"),
            drawn="scene",
        )

        result = await schema.execute(
            REMIX,
            context_value=authenticated_context,
            variable_values={
                "input": {
                    "materializedBloks": [str(panel["slot"].id), str(scene["slot"].id)]
                }
            },
        )

        assert result.errors
        assert "all panels, or all scenes" in result.errors[0].message
        assert await sync_to_async(Blok.objects.filter(app__isnull=True).count)() == 0

    async def test_only_an_agents_own_blok_is_remixed(
        self, authenticated_context: HttpContext
    ) -> None:
        make = sync_to_async(_agent_blok)
        env = await make(authenticated_context, "live.arkitekt.a", "Panel", node("Box"))
        first = await schema.execute(
            REMIX,
            context_value=authenticated_context,
            variable_values={"input": {"materializedBloks": [str(env["slot"].id)]}},
        )
        assert not first.errors, first.errors
        assert first.data is not None

        again = await schema.execute(
            REMIX,
            context_value=authenticated_context,
            variable_values={
                "input": {"materializedBloks": [first.data["remixBlok"]["id"]]}
            },
        )

        assert again.errors
        assert "not an agent's own blok" in again.errors[0].message

    async def test_the_remix_outlives_the_agent_it_came_from(
        self, authenticated_context: HttpContext
    ) -> None:
        make = sync_to_async(_agent_blok)
        env = await make(authenticated_context, "live.arkitekt.a", "Panel", node("Box"))
        made = await schema.execute(
            REMIX,
            context_value=authenticated_context,
            variable_values={"input": {"materializedBloks": [str(env["slot"].id)]}},
        )
        assert not made.errors, made.errors
        assert made.data is not None
        remix_id = made.data["remixBlok"]["blok"]["id"]

        # takt deletes an agent's materializations in SQL: the remix row cascades.
        @sync_to_async
        def delete_slot_in_sql() -> None:
            from django.db import connection

            with connection.cursor() as cursor:
                cursor.execute(
                    "DELETE FROM facade_blokagentmapping WHERE materialized_blok_id = %s",
                    [env["slot"].id],
                )
                cursor.execute(
                    "DELETE FROM facade_materializedblok WHERE id = %s",
                    [env["slot"].id],
                )

        await delete_slot_in_sql()
        assert await sync_to_async(Blok.objects.filter(id=remix_id).exists)()
        assert (
            await sync_to_async(
                lambda: Blok.objects.get(id=remix_id).remixed_from.count()
            )()
            == 0
        )

    async def test_an_agents_own_bloks_are_listed_without_a_mapping(
        self, authenticated_context: HttpContext
    ) -> None:
        make = sync_to_async(_agent_blok)
        env = await make(authenticated_context, "live.arkitekt.a", "Logo", node("Box"))
        # A blok that reads nothing of its agent has no mapping row.
        await sync_to_async(env["slot"].agent_mappings.all().delete)()

        listed = await schema.execute(
            """query Own($agent: ID!) {
                materializedBloks(filters: { declaredBy: $agent }) { id }
            }""",
            context_value=authenticated_context,
            variable_values={"agent": str(env["agent"].id)},
        )

        assert not listed.errors, listed.errors
        assert listed.data is not None
        assert [row["id"] for row in listed.data["materializedBloks"]] == [
            str(env["slot"].id)
        ]
