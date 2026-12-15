"""Task triggers: what a signal does to one task (RFC-1, part 4).

A task trigger changes only its own task (hold, reassign, cancel, interrupt, pause). Matching and
reacting are takt's (``triggers::fire_task_triggers``); this server owns the rows. A trigger lives
as long as its task.
"""

from django.db import models
from django.db.models.functions import Now

from facade import enums


class TaskTrigger(models.Model):
    """On a signal of ``kind`` for ``identifier`` about the task's ``about``, do ``reaction``."""

    task_id: int

    task = models.ForeignKey(
        "Task",
        on_delete=models.CASCADE,
        related_name="triggers",
        help_text="The task it watches and changes",
    )
    kind = models.CharField(
        max_length=20,
        choices=enums.SignalKindChoices.choices,
        help_text="The signal kind it reacts to",
    )
    identifier = models.CharField(
        max_length=1000,
        help_text="The structure identifier it reacts to, e.g. @mikro/entity",
    )
    about = models.CharField(
        max_length=1000,
        help_text="What the signal must be about: `resource` (a thing the task books) or an argument key (the object in it, also nested in a list or model)",
    )
    conditions = models.JSONField(
        default=list,
        blank=True,
        db_default=[],
        help_text="Descriptor conditions (requires-style: key, operator, value)",
    )
    compiled_jsonpath = models.TextField(
        null=True,
        blank=True,
        help_text="`conditions` compiled to a PostgreSQL JSONPath predicate; null = none",
    )
    reaction = models.CharField(
        max_length=30,
        choices=enums.TaskTriggerReactionChoices.choices,
        help_text="What it does to the task",
    )
    created_by = models.ForeignKey(
        "Caller",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="+",
        help_text="Who added it",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    last_fired_at = models.DateTimeField(
        null=True, blank=True, help_text="When it last changed its task"
    )

    class Meta:
        indexes = [
            models.Index(fields=["kind", "identifier"], name="tasktrigger_match_idx"),
        ]

    def __str__(self) -> str:
        return f"{self.reaction} task {self.task_id} on {self.kind} {self.identifier}"
