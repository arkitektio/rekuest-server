import django.db.models.deletion
import django.db.models.functions.datetime
import facade.enums.agent
from django.conf import settings
from django.db import migrations, models


class Migration(migrations.Migration):

    dependencies = [
        ('authentikate', '0008_organization_identifier'),
        ('facade', '0042_task_reminders'),
        migrations.swappable_dependency(settings.AUTH_USER_MODEL),
    ]

    operations = [
        migrations.AddField(
            model_name='booking',
            name='answer',
            field=models.CharField(blank=True, choices=[('REQUESTED', 'Requested'), ('ACCEPTED', 'Accepted'), ('DECLINED', 'Declined')], help_text="A person's answer to being booked; null for things. Advisory, never a gate", max_length=20, null=True),
        ),
        migrations.AddField(
            model_name='booking',
            name='answer_reason',
            field=models.TextField(blank=True, null=True),
        ),
        migrations.AddField(
            model_name='booking',
            name='answered_at',
            field=models.DateTimeField(blank=True, null=True),
        ),
        migrations.AddField(
            model_name='booking',
            name='must_confirm',
            field=models.BooleanField(db_default=False, default=False, help_text='Hold the task at its time unless this person accepted'),
        ),
        migrations.AddField(
            model_name='placement',
            name='on',
            field=models.ForeignKey(blank=True, help_text='The agent it sits on (a gripper, a rack): it moves with it; its pose is relative to it', null=True, on_delete=django.db.models.deletion.SET_NULL, related_name='carrying', to='facade.agent'),
        ),
        migrations.AlterField(
            model_name='agent',
            name='kind',
            field=models.CharField(choices=[(facade.enums.agent.AgentKind['WEBSOCKET'], 'WEBSOCKET'), (facade.enums.agent.AgentKind['WEBHOOK'], 'WEBHOOK'), (facade.enums.agent.AgentKind['HUMAN'], 'HUMAN'), (facade.enums.agent.AgentKind['THING'], 'THING')], db_default='WEBSOCKET', default=facade.enums.agent.AgentKind['WEBSOCKET'], help_text='The kind of this Agent', max_length=1000),
        ),
        migrations.CreateModel(
            name='Resource',
            fields=[
                ('id', models.BigAutoField(auto_created=True, primary_key=True, serialize=False, verbose_name='ID')),
                ('capacity', models.PositiveIntegerField(db_default=1, default=1, help_text='How many tasks may hold it at once (an incubator: 6)')),
                ('link_identifier', models.CharField(blank=True, help_text='What it is in its own service (@mikro/setup); never read here', max_length=1000, null=True)),
                ('link_object', models.CharField(blank=True, help_text='The id of that object', max_length=1000, null=True)),
                ('timezone', models.CharField(db_default='UTC', default='UTC', help_text='The wall clock its hours are on (IANA name)', max_length=100)),
                ('weekly', models.JSONField(blank=True, help_text="[{weekday: 0 (Monday) to 6, opens: 'HH:MM', closes: 'HH:MM'}], several a day for a break; a day with none is closed. Null: bookable any time", null=True)),
                ('created_at', models.DateTimeField(auto_now_add=True, db_default=django.db.models.functions.datetime.Now())),
                ('agent', models.OneToOneField(help_text='The agent this profile makes bookable', on_delete=django.db.models.deletion.CASCADE, related_name='resource', to='facade.agent')),
                ('creator', models.ForeignKey(blank=True, help_text='Who made it', null=True, on_delete=django.db.models.deletion.SET_NULL, to=settings.AUTH_USER_MODEL)),
                ('organization', models.ForeignKey(help_text="The organization it is booked in (its agent's)", on_delete=django.db.models.deletion.CASCADE, related_name='resources', to='authentikate.organization')),
            ],
        ),
        migrations.AddField(
            model_name='booking',
            name='resource',
            field=models.ForeignKey(blank=True, help_text='The resource booked, when one is it (by id, or linking identifier and object)', null=True, on_delete=django.db.models.deletion.SET_NULL, related_name='bookings', to='facade.resource'),
        ),
        migrations.CreateModel(
            name='ResourceBlock',
            fields=[
                ('id', models.BigAutoField(auto_created=True, primary_key=True, serialize=False, verbose_name='ID')),
                ('start', models.DateTimeField()),
                ('end', models.DateTimeField()),
                ('reason', models.TextField(blank=True, help_text='Why it is closed', null=True)),
                ('source', models.CharField(blank=True, help_text='Null: made here. Else the busy feed it came from, which replaces it', max_length=1000, null=True)),
                ('created_at', models.DateTimeField(auto_now_add=True, db_default=django.db.models.functions.datetime.Now())),
                ('creator', models.ForeignKey(blank=True, help_text='Who closed it', null=True, on_delete=django.db.models.deletion.SET_NULL, to=settings.AUTH_USER_MODEL)),
                ('resource', models.ForeignKey(help_text='The resource it closes', on_delete=django.db.models.deletion.CASCADE, related_name='blocks', to='facade.resource')),
            ],
        ),
        migrations.CreateModel(
            name='Spot',
            fields=[
                ('id', models.BigAutoField(auto_created=True, primary_key=True, serialize=False, verbose_name='ID')),
                ('name', models.CharField(max_length=200)),
                ('affine_matrix', models.JSONField(help_text='Where it is: a 4x4 affine matrix, row-major, in meters with Y up')),
                ('created_at', models.DateTimeField(auto_now_add=True, db_default=django.db.models.functions.datetime.Now())),
                ('creator', models.ForeignKey(blank=True, null=True, on_delete=django.db.models.deletion.SET_NULL, to=settings.AUTH_USER_MODEL)),
                ('space', models.ForeignKey(on_delete=django.db.models.deletion.CASCADE, related_name='spots', to='facade.space')),
            ],
        ),
        migrations.AddField(
            model_name='placement',
            name='spot',
            field=models.ForeignKey(blank=True, help_text="The spot it was put on: its pose is the spot's", null=True, on_delete=django.db.models.deletion.SET_NULL, related_name='placements', to='facade.spot'),
        ),
        migrations.CreateModel(
            name='Thing',
            fields=[
                ('id', models.BigAutoField(auto_created=True, primary_key=True, serialize=False, verbose_name='ID')),
                ('label', models.CharField(blank=True, db_index=True, help_text="Free text that filters lists and pickers ('holder', 'vibratome')", max_length=200, null=True)),
                ('description', models.TextField(blank=True, null=True)),
                ('model', models.CharField(blank=True, help_text='How it looks: an asset (a GLB), for pickers and the room view', max_length=2000, null=True)),
                ('source', models.JSONField(blank=True, help_text='How to get one: {print: asset} or {vendor, part}', null=True)),
                ('made_from', models.CharField(blank=True, db_index=True, help_text='The hash of the design it was made from, if any', max_length=200, null=True)),
                ('created_at', models.DateTimeField(auto_now_add=True, db_default=django.db.models.functions.datetime.Now())),
                ('agent', models.OneToOneField(help_text="The thing's agent", on_delete=django.db.models.deletion.CASCADE, related_name='thing', to='facade.agent')),
                ('creator', models.ForeignKey(blank=True, help_text='Who made it', null=True, on_delete=django.db.models.deletion.SET_NULL, to=settings.AUTH_USER_MODEL)),
            ],
        ),
        migrations.AddConstraint(
            model_name='resource',
            constraint=models.UniqueConstraint(condition=models.Q(('link_identifier__isnull', False)), fields=('organization', 'link_identifier', 'link_object'), name='resource_one_per_link'),
        ),
        migrations.AddConstraint(
            model_name='resource',
            constraint=models.CheckConstraint(condition=models.Q(models.Q(('link_identifier__isnull', True), ('link_object__isnull', True)), models.Q(('link_identifier__isnull', False), ('link_object__isnull', False)), _connector='OR'), name='resource_link_whole'),
        ),
        migrations.AddIndex(
            model_name='resourceblock',
            index=models.Index(fields=['resource', 'start', 'end'], name='resource_block_span_idx'),
        ),
        migrations.AddConstraint(
            model_name='resourceblock',
            constraint=models.CheckConstraint(condition=models.Q(('end__gt', models.F('start'))), name='resource_block_forward'),
        ),
        migrations.AddConstraint(
            model_name='spot',
            constraint=models.UniqueConstraint(fields=('space', 'name'), name='spot_unique_name'),
        ),
    ]
