# rekuest

Notes for whoever changes this service, person or agent.

## Migrations and jobs

A container of this image only serves. An installer (konstruktor) prepares the database with
`arkitekt-service run migrate` once per build — before the first start, and in an update before
anything is recreated — and runs everything else as a job the image offers by name
(`konstruktor job run rekuest <job>`). Nothing is migrated, seeded or repaired at start.

**Read the rules before changing a model, a management command or `rekuest/contract.py`:**
<https://github.com/arkitektio/arkitekt-service/blob/main/docs/migrations-and-jobs.md>. The ones that are broken most easily:

- A model change and its migration are one commit.
- Within a major, a migration leaves a schema the previous release still runs on: a failed
  update, and a rollback, start the old build on the migrated database. What cannot do that
  is a `feat!:`.
- A `manage.py` command an operator should be able to run on a hub is declared in `jobs=` in
  `rekuest/contract.py`; one nobody runs is deleted. Any job is safe to run again.
- What `setup=` names runs for every build, after the migrations: it changes nothing the
  second time and needs nothing but the database and the config.
- Existing data is rewritten by a data migration when that needs only the database (it runs
  once, with the service stopped), and by a re-runnable job in `setup=` when it needs the
  service's code or its storage. There is no upgrade step, and nothing is keyed to a version.

What this service declares:

- Setup, in order: `ensureadmin`, `catalogue`.
- Other jobs: none.
- `upgrade_from` is `11.0.0`: the migration history restarted at `0001` there (blok language v2), so older hubs are refused (their database is reset). `facade/0001_initial` is what `makemigrations` emits plus `VectorExtension()` as its first operation (the embedding columns need pgvector). `facade/0002_database_functions` holds all the hand-written SQL: the liveness triggers and functions (`facade_actionlivenessdirty`, `facade_refresh_live_implementations`), the blok revision's task `ON DELETE SET NULL` and the action blok's action `ON DELETE CASCADE` (takt deletes tasks and actions with its own SQL). `makemigrations` emits none of this: carry both by hand whenever the history is regenerated. `facade/0027_blok_pin_cascade` (and `0035_blok_remix_cascade` for the remix table) likewise makes the pin tables' blok and materialization keys `ON DELETE CASCADE`, so takt's SQL deletes pass a pin; `0039_booking_cascade` and `0041_task_trigger_cascade` do the same for a booking's and a task trigger's task. takt names the migrations it expects (`takt/schema-migrations.txt`): a new migration is added there in the same commit. See `RELEASING.md`.
- Not jobs, on purpose: `migrate` is Django's own, shadowed to take a Postgres advisory lock so that two migration jobs cannot run at once; `arkitekt-service run migrate` runs it.

`tests/test_prepared.py` holds the contract to this: migrations committed, every job a command
of this service, the setup run twice. In `deployments/next` the service runs
`arkitekt-service standalone --debug`, which migrates and then serves: restart its container
to apply a new migration.
