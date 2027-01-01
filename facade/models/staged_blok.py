"""Staged bloks: drafts somebody looks at before there is a blok."""

from __future__ import annotations

from django.contrib.auth import get_user_model
from django.db import models
from django.db.models.functions import Now


class StagedBlok(models.Model):
    """A draft of a blok and the one picture of it. Staging it again under its name replaces both.

    Not a :class:`Blok`: its source is kept as sent, also when it would not save, and has no history.
    """

    # Declared for the type checker: Django adds these without saying so in a way it can read.
    organization_id: int
    creator_id: int
    preview_id: int

    organization = models.ForeignKey(
        "authentikate.Organization",
        on_delete=models.CASCADE,
        related_name="staged_bloks",
        help_text="The organization it belongs to",
    )
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.CASCADE,
        related_name="staged_bloks",
        help_text="The user whose draft it is: two users may each have one of the same name",
    )
    name = models.CharField(max_length=200, help_text="What the draft is called")
    source = models.TextField(help_text="The draft as BSX, unchecked")
    demo = models.JSONField(
        default=dict, db_default={}, help_text="The sample values it was drawn with"
    )
    width = models.PositiveIntegerField(
        null=True, blank=True, help_text="The width it was drawn at, in CSS pixels"
    )
    # Not a one-to-one: the datalayer counts what points at a store, which a single object cannot say.
    preview = models.ForeignKey(
        "datalayer.MediaStore",
        on_delete=models.RESTRICT,
        related_name="staged_bloks",
        help_text="What it looks like. The picture before it is deleted when a new one takes its place",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())

    class Meta:
        ordering = ["-updated_at"]
        constraints = [
            models.UniqueConstraint(
                fields=["organization", "creator", "name"],
                name="unique_staged_blok_name_per_user",
            ),
            models.UniqueConstraint(
                fields=["preview"], name="unique_staged_blok_preview"
            ),
        ]

    def __str__(self) -> str:
        return self.name
