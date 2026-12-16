"""Give every thing the builtins it has now: run once after ``facade/things.py``'s change."""

from django.core.management.base import BaseCommand

from facade import enums, models, things


class Command(BaseCommand):
    help = "Upsert the current builtins (place, depart, arrive, unsure) on every thing."

    def handle(self, *args: object, **options: object) -> None:
        refreshed = 0
        for agent in models.Agent.objects.filter(kind=enums.AgentKind.THING.value):
            things.refresh_builtins(agent)
            refreshed += 1
        self.stdout.write(f"Refreshed the builtins of {refreshed} things.")
