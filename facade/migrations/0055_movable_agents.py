"""Movable agents (RFC-2 6b): the pose an agent reports within its frame, and how far it goes."""

import django.db.models.deletion
from django.db import migrations, models
from django.db.models.functions import Now


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0054_agent_reach"),
    ]

    operations = [
        migrations.AddField(
            model_name="agent",
            name="movable",
            field=models.BooleanField(
                db_default=False,
                default=False,
                help_text="It moves within its frame and reports where its body is, as its app declared.",
            ),
        ),
        migrations.AddField(
            model_name="agent",
            name="range",
            field=models.JSONField(
                blank=True,
                help_text="Where its body may go in its frame, as its app declared it (a rail): {extent, affine_matrix}, a box in meters, Y up. Null: unknown, unchecked.",
                null=True,
            ),
        ),
        migrations.AddField(
            model_name="placement",
            name="range",
            field=models.JSONField(
                blank=True,
                help_text="Where a movable agent's body may go from here, as a person set it: {extent, affine_matrix}. Wins over what its app declared.",
                null=True,
            ),
        ),
        migrations.CreateModel(
            name="Body",
            fields=[
                (
                    "id",
                    models.BigAutoField(
                        auto_created=True,
                        primary_key=True,
                        serialize=False,
                        verbose_name="ID",
                    ),
                ),
                (
                    "affine_matrix",
                    models.JSONField(
                        blank=True,
                        help_text="Its pose in its frame: a 4x4 affine matrix, row-major, in meters with Y up. Null: it never said",
                        null=True,
                    ),
                ),
                (
                    "state",
                    models.CharField(
                        choices=[
                            ("PLACED", "Placed"),
                            ("MOVING", "Moving"),
                            ("UNSURE", "Unsure"),
                        ],
                        db_default="PLACED",
                        default="PLACED",
                        help_text="PLACED: it stands there; MOVING: on its way to `moving_to`; UNSURE: a move failed",
                        max_length=10,
                    ),
                ),
                (
                    "moving_to",
                    models.JSONField(
                        blank=True,
                        help_text="While MOVING: the pose it goes to, if it said",
                        null=True,
                    ),
                ),
                ("updated_at", models.DateTimeField(auto_now=True, db_default=Now())),
                (
                    "agent",
                    models.OneToOneField(
                        on_delete=django.db.models.deletion.CASCADE,
                        related_name="body",
                        to="facade.agent",
                    ),
                ),
                (
                    "task",
                    models.ForeignKey(
                        blank=True,
                        help_text="The task that moved it last, or is moving it",
                        null=True,
                        on_delete=django.db.models.deletion.SET_NULL,
                        related_name="+",
                        to="facade.task",
                    ),
                ),
            ],
        ),
    ]
