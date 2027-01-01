"""Live informs: bloks a running task keeps changing."""

from __future__ import annotations

from django.db import models
from django.db.models.functions import Now


class LiveBlok(models.Model):
    """A blok a task shows and changes in place (an inform entered as a context). takt's rows: this server never reads them.

    A table of its own, not columns on :class:`MaterializedBlok`: only these few have a name,
    a revision and an end. Rows go with the task and the materialization in the database
    (ON DELETE CASCADE), as takt deletes both in SQL.
    """

    task = models.ForeignKey(
        "Task",
        on_delete=models.DO_NOTHING,
        related_name="+",
        help_text="The task that shows it",
    )
    name = models.CharField(
        max_length=1000,
        help_text="What its agent calls it within the task: updates name it, and a resumed run goes on with it",
    )
    materialized_blok = models.OneToOneField(
        "MaterializedBlok",
        on_delete=models.DO_NOTHING,
        related_name="+",
        help_text="What it shows, opened on its newest args",
    )
    sent = models.JSONField(
        help_text="The blok as its agent sent it, without args: what a redraw starts from"
    )
    revision = models.BigIntegerField(
        default=0,
        db_default=0,
        help_text="Counts its changes, which may reach who follows it out of order",
    )
    ended = models.CharField(
        max_length=16,
        null=True,
        blank=True,
        help_text="How it ended: DONE, FAILED or STOPPED. NULL while it is live, and when its task ended first",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["task", "name"], name="unique_live_blok_name_per_task"
            ),
        ]

    def __str__(self) -> str:
        return self.name
