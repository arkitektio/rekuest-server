# RFC-1: Scheduled tasks, bookings and task triggers

**Status:** Draft (2026-12-15). Nothing built.

The lab calendar moves from mikro into rekuest. A calendar entry is an ordinary task that has not
run yet. A task may book the things it occupies. A protocol run is a person's `perform`. A waiting
task can react to signals about what it depends on.

## Decided

- **A planned entry is a task with `not_before`.** No PlannedTask model, no late binding: the agent
  is chosen at creation, and a clash is resolved by reassigning or rescheduling before dispatch.
- **Times are absolute.** Nothing in the server is relative to a specimen. "Day 14 after
  injection" is worked out once by a planner (a dialog or an app action) and moved by it.
- **Bookings are scheduling, not enforcement.** Agent `Lock`s stay as they are: taken by the agent,
  at run time, inside one agent.
- **A protocol run is the generic `perform`, never a per-protocol action.** An action's name is
  plain text in rekuest, where no blinding reaches it; a reference is resolved through mikro, where
  blinding applies. Presets (higher-order wrappers per protocol) were considered and dropped for this
  reason.
- **Signals are best-effort events.** Nothing guarantees one arrives. What guarantees anything is
  `state_requires` at run time (checked by the agent, where the state is) and the re-check when a
  task is due.
- **A task trigger only changes its own task.** Reacting by running something is an ordinary
  (organization) trigger.
- **Only `hold`, no "stale".** A task that should not run as planned waits for a person.
- **mikro's PlannedEvent goes away** (part 6). When, and whether as a major, is the maintainer's
  decision.

## Part 1: Scheduled tasks

Today `assign` checks everything against the present and `dispatch_due_tasks` sends a delayed task
to the agent stored at creation. Changes:

- **No "online now" for a future task.** With `not_before` in the future, `available_implementation`
  and `implementation_on` accept an agent that exists, is in the organization and is not blocked.
  The dependency tree is still resolved at creation.
- **Re-check when due.** `claim_due` checks the task's agent and its frozen dependency agents again.
  One that cannot take work ends the task with that reason instead of a silent LOST after the
  pickup deadline.
- **`reschedule(task, notBefore)`** and **`reassign(task, agent | implementation)`**, only
  while `dispatch_attempts = 0`. Reassign re-runs the agent-specific half of assign:
  `implementation_on`, the dependency tree (`Resolve::level`, demands, pins), `state_requires::check`,
  `lost_policy` (RESUME), `code_hash`. A refusal goes back to whoever asked. Allowed: the task's
  caller and `rekuest_coordinator`.
- **`Task.duration`**, settable on assign and by reschedule. Unset, it is the implementation's
  `estimated_runtime`, evaluated against the args; without one, 1 h.
- Hooks, higher-order wrappers and stateful actions keep their current rules for delayed tasks.

## Part 2: Bookings

A task needs an agent and may list what it occupies.

```
Booking
  task          → Task          every booking has a task
  identifier    "@mikro/setup"  a structure some service declares
  object        "1"
  organization
```

- **Sources:** `resources: [{identifier: "@mikro/setup", object: "1"}]` on assign. Later, maybe:
  every arg on a port marked as booking (e.g. `perform`'s `setup`). That flag must stay out of the
  action's identity, or every declared action's hash moves.
- **Times come from the task:** from `not_before` (or dispatch, for a task that runs now) to
  `finished_at`, or, while it is not finished, the later of now and start + `duration`. Moving or
  cancelling the task moves or ends its bookings. A task that runs over keeps its booking.
- **Checked at assign:** the identifier has the shape `@service/name`. Not that it is declared: mikro
  does not declare `@mikro/setup` yet (part 6). Not that the object exists: rekuest cannot know.
- **A clash on a planned task** (another booking of the same object overlaps) is allowed. A
  booking's `clashes` lists the bookings that overlap it.
- **A clash on a task that runs now** is refused, unless the assign says otherwise:
  `schedulePolicy: NOW_ONLY` (default, refuse) | `ALLOW_SCHEDULE` (the server sets `not_before` to
  the first slot where every booked object is free for `duration`). Not named `policy`: that is
  the hold policy (ASK/AUTO).
- **Visibility:** every member sees that an object is booked and when. Who and what is shown only to
  those who may see the task (see Blinding).
- **Query:** `bookings(identifier, object, start, end)` → the bookings with their times, and the task
  where visible. Opening hours stay in mikro (`SetupHours`); a client combines the two.
- Later, if needed: capacity (an incubator), an agent declaring the objects it drives.

## Part 3: Protocol tasks

Every protocol run is the human agent's built-in `perform`.

- **`perform(protocol, version?, participants?, setup?, note?) -> event`** (`@mikro/event`).
  `version` pins the version asked for, which reverses the 12-11 "no version arg". `setup` is a
  booking port.
- **Premapped roles.** `participants: [{role, entity}]` holds the roles the planner already knows,
  usually the specimens. The rest, and every parameter, are filled in when the event is recorded, in
  mikro's dialog. For a blinded protocol the planner premaps only roles the project does not withhold
  (no reagents), so the task holds nothing mikro would hide.
- **Filtering by protocol:** the protocol is a structure arg, so it is in `acted_on` (GIN-indexed);
  `TaskFilter.actedOn` filters by it.
- **Estimates:** `perform`'s `estimated_runtime` reads the protocol's duration descriptor (part 6).
  The planner may override it per task with `duration`. Per-person estimates are not in this version.
- **Planning for someone else** (a task on another member's human agent with `not_before` or
  bookings) needs `rekuest_coordinator`. Asking for something now (`review`, `todo`, `perform`
  without a time) stays open to every member, as today.

## Part 4: Task triggers

`invalidate_when` is a set of triggers on the task itself.

```
TaskTrigger
  task         → Task
  kind         CREATED | UPDATED | DELETED         (CONDITION with part 5)
  identifier   "@mikro/entity"
  about        an arg key | "resource"            ("agent" with part 5)
  conditions   requires-style [{key, operator, value}], as Trigger.conditions
  reaction     HOLD | REASSIGN_IF_POSSIBLE | CANCEL | INTERRUPT | PAUSE
```

- **Matching:** a signal whose object is in the `about` arg (also nested in a list or model) or is
  a booked object of the task (`resource`), and whose descriptors meet the conditions. A signal the
  task or a run below it caused is not matched. The `fire_triggers` sweep matches task triggers
  after organization triggers. Each match writes a `LOG` event on the task: what it did, or why it
  was skipped.
- **Reactions apply to the task only:**

  | do | waiting | running |
  |---|---|---|
  | `HOLD` | not dispatched until a person decides | rejected (use `PAUSE`) |
  | `REASSIGN_IF_POSSIBLE` | first other implementation of the action that passes reassign | rejected |
  | `CANCEL` | ✓ | ✓ |
  | `INTERRUPT`, `PAUSE` | rejected | ✓ |

- **The reason:** the task event names the trigger and the signal. Later: a running task's code
  receives the cancel or interrupt with that reason (needs the protocol, part 5), so an app can
  tell "invalidated by laser_fault" from a plain cancel.
- **`REASSIGN_IF_POSSIBLE`** is checked as the task's caller: the first other agent of the action
  that passes reassign, never another person's human agent.
- **`HOLD` on a waiting task** uses the existing holds: a `HELD` event `{"kind": "trigger",
  "cause": {trigger, signal, about}}`, the inbox, `decide`. Approved: dispatched at `not_before`,
  or at once if that has passed. Denied: never runs. The caller decides from any client (no client
  asked). The due sweep skips held tasks.
- **Who:** on assign, and later through `addTaskTrigger` / `removeTaskTrigger`, by the task's caller
  and `rekuest_coordinator`. A trigger ends with its task.
- **Booking clashes as signals (`BOOKED`):** not in the first version. A booking's `clashes`
  shows them; add `BOOKED` only if people lose slots without noticing.

## Part 5: State conditions as signals

- **A condition** is a name and requires-style conditions over one state of an agent, e.g.
  `laser_fault: status EQUALS "ERROR"`. Declared by the app with the state (outside the declaration
  hash) or by `rekuest_coordinator` on an agent's state, then sent down to the agent.
- **The agent evaluates it**, after each patch, on its own current value, and sends a `CONDITION`
  signal when one turns true (not while it stays true): a new fire-and-forget frame, not numbered,
  not replayed. It carries the state key, the condition name, the values it read and the task that
  caused the patch. The server checks that task is the agent's.
- **The server keeps no state values.** An agent whose runtime does not evaluate conditions says so
  in its `features`; its conditions do nothing, and the UI says so.
- Needs: rekuest-protocol (frame + feature), arkitekt-runtime (evaluation), takt intake.

## Part 6: mikro

- **Signals it does not send yet:** `@mikro/event` UPDATED (events are editable), anything on
  `@mikro/setup`. mikro must also declare the `@mikro/setup` structure (`perform`'s `setup` port).
- **Descriptors:** `@mikro/protocol` describes its duration (for the planner and estimates); entity
  descriptors worth reacting to (stock, used up) are declared.
- **Goes away:** `PlannedEvent`, `ScheduleTemplate` + `applySchedule`, the plan side of
  `setupSchedule`, `recordEvent(plan)`, `PlannedEventFilter`, the plan warnings. `SetupBlock` becomes
  a maintenance task with a booking.
- **Stays:** `Protocol.setup_need` and `duration`, `SetupHours`, events stamped with the task.

## Roles

A new role in `rekuest/contract.py`:

- **`rekuest_coordinator`**: "Plan work for other people: schedule tasks on their agents, reassign
  and reschedule their tasks, and add triggers to them." Admins hold it.

## Blinding

mikro blinds per user and project: entities show as codes (`S-07`), and the events of a blinded
protocol are hidden or shown without parameters and reagents. rekuest knows nothing of this, and
does not ask: no server calls another to decide what a viewer sees.

- **What a task holds:** references (`@mikro/protocol:12`, `@mikro/entity:5`, `@mikro/setup:1`), the
  version, and `note`. No protocol name, no entity name, no parameter, no reagent (part 3).
- **What a viewer sees** is resolved by the client through mikro, which applies that viewer's
  blinding: entity codes, and, for a protocol the viewer is blinded to on those entities, "blinded"
  instead of its name. mikro needs one read for that combination (protocol + entities → shown or
  withheld for this viewer).
- **What stays visible in rekuest:** the raw ids, to any member who reads the API directly, and the
  planner's `note`. A blinded member could join the ids with mikro outside the UI. Where a study
  needs that closed, the task carries the subs that may not see it, filled by the planner from
  mikro's blinding; rekuest then shows them the task as busy only. Not in the first version.
- The person who performs a blinded step necessarily sees it. Blinding is about everyone else.

## Open

- Is display-level blinding enough, or is the per-task withheld list needed from the start?
- Should a clash on a *planned* task also be refusable (a `schedulePolicy` for planned tasks)?
- `ALLOW_SCHEDULE` ignores opening hours (mikro's). Good enough, or should rekuest learn them?
- Do organization rules attach task triggers automatically ("every acquisition on scope 2 pauses on
  laser_fault")? Not in the first version.
- Agent-declared booked objects (the microscope's agent drives setup 2), so state conditions reach
  people booked on that setup.

## Phases

Phases 1–4 are implemented in rekuest (2026-12-15); the mikro side of phase 3
is not.

1. Scheduled tasks: relaxed availability, due-time re-check, reschedule, reassign, `duration`,
   `rekuest_coordinator`.
2. Bookings, `schedulePolicy`, the bookings query.
3. Protocol tasks: `perform` version + setup, premapped roles, mikro's protocol duration descriptor
   and the blinded read for protocol + entities.
4. Task triggers, `HOLD` on waiting tasks. (`BOOKED` and reasons sent to agents: later.)
5. State conditions (protocol, runtime, takt).
6. mikro: missing signals; then, after blinding is solved, PlannedEvent removed.
