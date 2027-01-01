"""Scripts: Python that calls actions, kept so it can be run again.

A script is written by a person or a model and runs in an agent, never here: rekuest keeps what it
says and what it needs, and checks only that the two fit each other. What it needs is said as
demands (an app, an action's key and ports), so it runs wherever something meets them.
"""

from __future__ import annotations

from django.contrib.auth import get_user_model
from django.db import models
from django.db.models.functions import Now


class Script(models.Model):
    """A named script. What it says is its ``head``; every change is a new :class:`ScriptRevision`."""

    # Declared for the type checker: Django adds these without saying so in a way it can read.
    organization_id: int
    head_id: int | None
    revisions: models.Manager[ScriptRevision]

    organization = models.ForeignKey(
        "authentikate.Organization",
        on_delete=models.CASCADE,
        related_name="scripts",
        help_text="The organization it belongs to",
    )
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="scripts",
        help_text="The user it was first saved as",
    )
    name = models.CharField(max_length=200, help_text="A human-readable name")
    description = models.TextField(null=True, blank=True, help_text="What it is for")
    head = models.ForeignKey(
        "ScriptRevision",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="+",
        help_text="The latest revision; NULL only while the script is being created",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())

    def __str__(self) -> str:
        return self.name


class ScriptRevision(models.Model):
    """One state of a :class:`Script`, never changed once written."""

    # Declared for the type checker: Django adds these without saying so in a way it can read.
    script_id: int
    parent_id: int | None
    task_id: int | None

    script = models.ForeignKey(
        Script, on_delete=models.CASCADE, related_name="revisions"
    )
    number = models.PositiveIntegerField(
        help_text="The place of this revision in its script's history, from 1."
    )
    parent = models.ForeignKey(
        "self",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="children",
        help_text="The revision this one was made from; NULL for the first.",
    )
    source = models.TextField(
        help_text="Python with an `async def main`, the script itself."
    )
    args = models.JSONField(
        default=list,
        db_default=[],
        help_text="What it takes (rekuest_core ArgPortInput).",
    )
    returns = models.JSONField(
        default=list,
        db_default=[],
        help_text="What it returns (rekuest_core ReturnPortInput).",
    )
    dependencies = models.JSONField(
        default=list,
        db_default=[],
        help_text="The agents it needs (rekuest_core AgentDependencyInput).",
    )
    functions = models.JSONField(
        default=list,
        db_default=[],
        help_text="The functions its source calls by name: each a dependency's key and an action of it.",
    )
    bloks = models.JSONField(
        default=list,
        db_default=[],
        help_text="How a client shows and starts a run of it (rekuest_core ActionBlokInput).",
    )
    content_hash = models.CharField(
        max_length=64,
        help_text="sha256 of everything above: two revisions with the same hash are the same script.",
    )
    author = models.ForeignKey(
        get_user_model(),
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="script_revisions",
        help_text="The user this revision was written as.",
    )
    # DO_NOTHING: the database sets it null (0069), for takt deletes tasks with its own SQL.
    task = models.ForeignKey(
        "Task",
        on_delete=models.DO_NOTHING,
        null=True,
        blank=True,
        related_name="script_revisions",
        help_text="The task that wrote this revision, e.g. the turn that ran it first.",
    )
    message = models.TextField(
        null=True, blank=True, help_text="What changed and why, in a sentence."
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    class Meta:
        ordering = ["number"]
        constraints = [
            models.UniqueConstraint(
                fields=["script", "number"], name="unique_revision_number_per_script"
            )
        ]

    def __str__(self) -> str:
        return f"revision {self.number} of script {self.script_id}"
