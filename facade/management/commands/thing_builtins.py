"""Give every thing the builtins it has now, and its model as its default scene blok: run once
after ``facade/things.py``'s or ``facade/thing_blok.py``'s change."""

from django.core.management.base import BaseCommand

from facade import enums, models, thing_blok, things


class Command(BaseCommand):
    help = "Upsert the current builtins (place, depart, arrive, unsure) and the model blok on every thing."

    def handle(self, *args: object, **options: object) -> None:
        refreshed = 0
        for agent in models.Agent.objects.filter(kind=enums.AgentKind.THING.value):
            things.refresh_builtins(agent)
            thing_blok.draw_thing(agent)
            refreshed += 1
        self.stdout.write(
            f"Refreshed the builtins and model bloks of {refreshed} things."
        )
