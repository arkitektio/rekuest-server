# RFC-2: Things and resources

**Status:** Accepted (2026-12-15), rewritten after discussion; phases 1–2 built in their first form
(Part 2 changes them). Builds on RFC-1: whether rekuest learns opening hours, and how a task names
what it occupies.

Tasks occupy physical things: a vibratome, a bench, a sample holder, a robot, a person's time.
Today a booking names one as `(identifier, object)` and knows nothing else; when a thing is open,
where it is, and who moved it are nowhere in rekuest, and mikro, which knows some of it, may not be
called.

## Principles

- **Everything physical is an agent.** Some run their own code (a robot, a microscope's software),
  some are people (`HUMAN`), some are things that never act (`THING`). The server serves the last
  two.
- **rekuest never interprets what a thing is.** No kinds to match, no needs, no ontology. A thing
  is bound by name, by a person or a workflow; a kind label only filters pickers.
- **Every change is a task.** Moving a holder is a task on it, so who moved it, when and why is its
  task list.
- **Bookings are scheduling, not enforcement** (RFC-1). Locks stay the agent's.
- **mikro → rekuest only** (the direction rule): mikro stores rekuest ids and may call rekuest;
  rekuest holds opaque `(identifier, object)` references, shown through the owning service
  client-side, never read or called.
- **Samples are not things.** A brain, its slices, a plate's contents are mikro entities, tracked by
  provenance. They sit in things (a holder), recorded as a reference.

| | acts | booked | placed | example |
|---|---|---|---|---|
| app agent | its code | if it has a profile | its placement | arkirino, confocal software |
| `HUMAN` | the person | if they have a profile | — | Alice |
| `THING` | never; server-served builtins | if it has a profile | its placement | vibratome, bench, holder 3 |

## Part 1: Things

- **`AgentKind.THING`**, each under a server client of its own (`rekuest:thing:<uuid>`, app
  `rekuest.thing`), made by a `rekuest_coordinator` (`createThing(name, label?, design?)`); its user
  is its creator. Agents stay unique per (client, user, organization).
- **Always available, never picked.** Nothing is delivered and no heartbeat is expected; a resolver
  never picks a thing on its own (as for people): it is bound by name.
- **Builtins, completed by takt at once:**
  - `place(at)`: it is now there (Part 3). A report, not a command: whoever moved it reports it.
  - `set(patch)`: its state (later, Part 7).
- **Kept out of agent lists and pickers** by default; they have their own list. `label` (free
  text: "holder", "vibratome") filters that list and pickers, nothing else.

## Part 2: Booking profiles

What makes an agent bookable. One per agent, optional (a service that runs many tasks at once has
none). Today's `Resource` model, with `agent` required.

```
Resource            (the booking profile of an agent)
  agent         → Agent            required, one each
  capacity      1                  how many tasks may hold it at once (an incubator: 6)
  timezone, weekly                 hours it is bookable; null: any time (mikro's SetupHours shape)
  link          (identifier, object)  optional, opaque: "@mikro/setup", "12"; unique per org

ResourceBlock
  resource, start, end, reason     closed (repairs, holidays)
  source                           null: made here; else the busy feed it came from (Part 6)
```

- **Booking** keeps `(identifier, object)` and gains `resource`. Assign's `resources` takes
  resource ids, or a pair resolved through `link`; a pair nothing links books as before. Linking
  adopts the pair's earlier bookings.
- **Free** for `[start, end)`: inside its hours, no block, fewer than `capacity` bookings. Planned
  work may book anyway, flagged (`clashes`, `overbooked`, `outsideHours`, `blockedBy`); work that
  runs now is refused (`NOW_ONLY`) or moved (`ALLOW_SCHEDULE`).
- **An agent is occupied by its own tasks**, computed from their spans, never stored: a
  microscope's thousand snaps write no thousand bookings.
- Query: `resources`, `resource.bookings(start, end)`, and availability for named resources
  ("which of these are free 14–16", "when are these first free together for 2 h").

## Part 3: Place, slots and routes

A Space is a room; `Placement(space, agent, pose)` places agents and things in it. Code never
names a room: a workflow needs an arrangement in which its movers reach the slots it uses,
wherever that is.

- **Geometry.** Y up (glTF, three.js), meters on the wire. A placed thing's origin is its base
  centre. Code writes lengths with units (`"127.76 mm"`, pint or kanne quantities), never bare
  numbers. Agents' scene bloks are authored base-centred; a model's footprint is read from its
  bounds.
- **Slots.** A place for one occupant, owned by an agent, a thing or a room: a name, where it is,
  and a fit: `Within(extent)` takes what fits in its box (centred on
  its origin, rising from it), `Seat(extent, tolerance)` what seats in it (width and depth
  within the tolerance, no taller). Agents that run code declare theirs with their app
  (`app.slot("in", pose=Pose(...), fit=...)`); things get theirs at `createThing`; rooms have
  bench positions (`createSlot(room=...)`). Standards (SBS) are fits in plugins
  (`arkitekt-labware`), never in the spec.
- **Where a slot is: a pose, an anchor, or both.**
  - `pose` is a contract: fixed in its owner's frame, never moved by its owner. Only a slot with
    a pose is reachable: a route's end, taught, stale when its frame is re-placed.
  - `anchor` (not built) names a point in the owner's scene blok, placed by the blok from the
    owner's state (a gripper, a stage insert, a mobile robot's tray). Drawn there, never trusted:
    the server never knows where it is. An anchor-only slot holds things (occupancy, misfit) but
    is never a route's end.
  - Both: reachable at its pose only while `reachable_when` holds, a list of requirements on the
    owner's own state (`stage.position == "load"`). Without one it is anchor-only.
    `depart` checks them with the route; unmet holds the move ("fake-openuc: stage.position must
    be load"). Holding them through the move is a lock (Part 7).
  - Occupancy is not position: a thing stays in its slot wherever the slot is.
- **Things live in slots.** On an agent without one, or at a free pose in a room, is the
  exception. A thing's room pose is its owner's placement composed with the slot's: moving the
  owner moves what sits in it.
- **Fit is geometry, never names.** A thing's design has a footprint, read from its GLB (none:
  unchecked). Not fitting or more than one occupant is flagged (`misfit`, `crowded`), never
  refused; a slot param's picker offers only slots the bound thing fits.
- **Anonymous occupancy.** Interchangeable items (a tip box, wash buffer) are a label filling a
  slot (`fill`, `empty`), not things. One occupant per slot, no counts. If a workflow binds it
  or samples sit in it, it is a thing.
- **Last known, not truth.** Places are reports; anyone may correct one (`place`). A robot that
  finds a thing elsewhere fails, as today.
- **Taught routes.** How a mover carries a thing from one slot instance to another ("this
  stainer's `in`", not every stainer's): `TaughtRoute(mover, from, to, handle, conditions,
  taught_at)`, one per direction. `handle` is the app's own (a trajectory name): stored, never
  read, handed back when the route is used. Teaching is the app's action; it reports the route
  through its task, recorded when the task succeeds.
- **Routes go stale by themselves**: older than the placement of the mover or of either slot's
  owner, a route no longer counts until it is taught again.
- **People** carry along any route in their room, untaught.
- **Hand-off zones** are slots that routes of two movers share. Nothing to declare.

## Part 4: Declaring things, slots and routes

Code declares what it needs over its own dependencies; whoever runs it binds the agents; routes
bind themselves when they are used.

```python
@app.declare(app="opentrons")
class Opentrons(Protocol):
    sample: Annotated[Slot, Extent("128 mm", "15 mm", "86 mm")]  # a slot of that name taking this
    rack: Annotated[Slots, Extent("3 cm", "8 cm", "3 cm")]       # a family: rack[0], rack[1], …
    def run_protocol(self, protocol: str) -> None: ...

@app.declare(app="microscope")
class Microscope(Protocol):
    stage: Annotated[Slot, Extent("128 mm", "15 mm", "86 mm")]
    def to_load_position(self) -> None: ...

@app.declare(app="arm")
class Arm(Protocol):
    def move_sample(self, thing: Thing, route: Trajectory) -> None: ...

@thing(label="holder", model="holder")  # footprint read from the registered GLB
class Holder(Thing):
    """SBS holder for four slides"""

@app.workflow
def image(
    opentrons: Opentrons,
    microscope: Microscope,
    arm: Arm,
    bench: Slot,                                            # picked: a slot the holder fits
    holder: Annotated[Holder, At("bench")],
    to_deck: Annotated[Trajectory, Route("arm", "bench", "opentrons.sample")],
    to_stage: Annotated[Trajectory, Route("arm", "opentrons.sample", "microscope.stage")],
    back: Annotated[Trajectory, Route("arm", "microscope.stage", "bench")],
) -> None:
    with to_deck.moving(holder):
        arm.move_sample(holder, to_deck)
    opentrons.run_protocol("stain")
    microscope.to_load_position()
    with to_stage.moving(holder):
        arm.move_sample(holder, to_stage)
    ...  # image it
    microscope.to_load_position()
    with back.moving(holder):
        arm.move_sample(holder, back)
```

On the liquid handler's own app, its action asks for its own slots:

```python
@app.action(place_requires=[filled("self.tips", "tips")])
def run_protocol(protocol: str) -> None: ...
```

- **A thing is a design, not a type.** Shown to whoever binds it, never matched. `model` names a
  registered GLB (sent as its `sha256:` ref), `source` is `Print(...)` or `Vendor(...)`. Bound by
  name at assign and booked with the rest; without one, "create from this design" makes one that
  remembers it (`made_from`). `declare_thing(...)` is the same without a class.
- **Slots in protocols.** A `Slot` attribute demands a slot of that name on the bound agent, at
  least that big; `Slots` a family. Checked at binding with the rest of the protocol; a person
  never binds one.
- **Slot parameters.** A workflow's `Slot` parameter is a slot it needs somewhere, never a room
  it names: whoever assigns it picks one of their slots (a room's or an agent's) that fits,
  always by hand. Refused unpicked, so such a workflow is never another's dependency.
- **Places** are `'<dependency>.<slot>'`, a slot parameter (`'bench'`), or `'self.<slot>'`: a
  plain action names only its own. **`At`** says where a thing must be, `place_requires=
  [filled(...)]` what must fill a slot. Unmet holds the task with what to do ("Put holder 3 in
  helsinki.bench.", "Fill ot2.tips with tips."), with any `mustConfirm` person who has not accepted. It
  runs once nothing is missing, or when its caller approves it anyway.
- **Routes are promises, bound late.** A `Route` parameter is never a form field. At assign it is
  a forecast only: "arm is not taught microscope.stage → opentrons.sample: this run will hold
  there". `with route.moving(thing)` binds it: the bound mover's taught route between the bound
  slots, its conditions the server can see (a neighbouring slot empty), its handle. Missing or
  stale holds that move only. On exit the thing is placed at `to`; on an exception it is marked
  unsure at `from`. A resumed run replays moves it finished and binds only those it had not entered.
- **`MultiRoute`** for moves that depend on the data: `Route("arm", "opentrons.sample",
  "opentrons.rack[*]")`, used as `racks[i].moving(holder)`. The forecast gives coverage ("taught
  8 of 12"); positions a run never uses never hold it.
- **A person instead of the mover**: bind the mover's dependency to a person at assign, or take
  over a held move, which rebinds it for that move or the rest of the run (a held move is not
  dispatched yet). The person needs an implementation of the mover's action (Open).
- **Conditions.** On the mover's own state (gripper mounted): `state_requires` on its move,
  tested by the mover. On a slot owner's state (stage at its load position): the workflow calls
  the owner first; holding it there through the move is a lease (Part 7).
- **`splitAcrossRooms`** on every task: its agent, bound dependencies and booked agents are placed
  in more than one room. Flagged, never refused.

## Part 5: Protocols

- **`perform` stays generic** (RFC-1): a protocol as a rekuest action would leak its name past
  blinding and copy a versioned mikro document into rekuest.
- **A protocol declares its things in mikro**: `setup_need` becomes thing slots with the same
  optional design ("vibratome", "blade adapter: print this"). The plan dialog binds them; rekuest
  gets `perform(protocol)` plus bookings, and sees references only.
- **A protocol that becomes code is an action**: the robot app's action declares its things
  (Part 4) and may carry an opaque reference to the mikro protocol it carries out.
- **mikro:** `Setup.thing` (an agent id); `SetupHours`, `SetupBlock` move to the thing's profile;
  `category` becomes its `label`. A one-off job makes a thing and profile per setup and links
  existing bookings.

## Part 6: People

A person's agent (`HUMAN`) gets a profile like anything else: their hours, their blocks.

- **Booking a person asks them; the answer is advisory.** `REQUESTED`, then `ACCEPTED` or
  `DECLINED` (with a reason); things are not asked. Your own time is accepted at once; a
  coordinator may book people as accepted (rosters). People forget and do not show up, so an answer
  never gates: at its time the task runs. Unanswered and declined are flags; at the reminder, those
  who have not answered are reminded again.
- **`mustConfirm` is the only hold:** such a booking holds the task at its time unless accepted.
- **What happened is recorded at completion** (a `meet`'s organizer; `perform`'s event in mikro).
  No reliability scores.
- **Overdue is flagged, never failed.** Only a person ends a person's task.
- **Who is chosen is the planner's call**, from whatever knows training (mikro, lok); rekuest does
  not match people.
- **Meetings:** `meet(title, agenda?)`, a person's builtin, on the organizer's agent: attendees are
  person bookings, the room a thing booking. The organizer completes it, optionally with `notes`.
  Work occupying people *and* things (a surgery) is a `perform` or an app's task.
- **External busy time is pushed, never fetched:** an app acting for the person (ICS, Graph,
  Google) sends `setBusy(resource, source, window, spans)`, replacing that source's blocks in the
  window. Start and end only; others see "busy".

## Tasks stay one future

`assign` raises at once or returns a task that ends exactly once. Everything else is waiting, seen
as events.

| rekuest | asyncio |
|---|---|
| refused at assign (`NOW_ONLY`, no permission) | raises before any `await` |
| `not_before` | `await asyncio.sleep(until)` |
| a booking | a `Semaphore(capacity)` taken ahead, for a span |
| answers, reminders, reschedule, overdue, moves | events: `async for` sees them |
| `HELD` (`mustConfirm`, a trigger's hold) | waiting on a lock; the caller may time out |
| completed / failed / cancelled | returns / raises / `CancelledError` |

Neither a booking nor an attendee ends a task.

## Part 6b: Movable agents (draft, not built)

- **Frame and pose.** A person places an agent's frame in a room (its placement); only a frame is
  placed by people. Re-placing a frame invalidates what hangs off it: its slots' taught routes.
  A movable agent (`App(..., movable=True)`) also has a pose within its frame, which only the
  agent itself sets.
- **The agent reports, the server stores.** An action takes its body as an injected parameter
  (`body: Body`, never a port): `body.update_pose(pose)`, or `with body.moving(to=pose):`
  (moving, then placed; unsure on an exception). It goes over the agent protocol (`POSE`, with
  the task that caused it), so a run's history shows which run moved it. The server never writes
  a movable agent's pose, so it never shows one the agent does not believe.
- **No built-in `set_pose`.** An agent that can be moved on request (it may need to re-orient)
  declares its own action for it; Orkestrator offers it only then. A frame moves freely.
- **Every move calls the moved object's agent.** Things: the server's builtins
  (`depart`/`arrive`/`unsure`, tasks). Agents: their own `POSE`. A carried holder and the robot
  carrying it each report only themselves; the room composes them.
- **Slot poses hang off the frame only**, never off a movable agent's pose: a pose is a contract.
  A mobile robot's tray or gripper is an anchor-only slot: it carries what sits in it, drawn
  with the robot, never a route's end. Parts moving inside an agent are its scene blok's,
  driven by its state, never the room's.
- **Routes with a movable mover or slot owner** record their poses when taught; at `depart` they
  are usable only back within a tolerance, else the move holds ("Move it back to where it was
  taught").
- **Re-placing a frame** makes the things in its slots unsure: they need validating (a person
  confirms or corrects each), and its taught routes go stale.

## Part 7: Later

- **Thing state:** `set(patch)`, held by the server (the thing has no process to hold it), with
  history; `state_requires` on a thing, checked by takt, which serves it ("holder 3 /place ==
  stage").
- **Moving agents' poses from state** (Part 3).
- **Booking a thing from a running task's arguments**, if bound dependencies prove too early.
- **Locks as leases**: `stage_lock: Lock` in a protocol, `with microscope.stage_lock:` in a
  workflow. Held by the run (its own calls pass, others wait), released with it, taken in one
  order; a lock may carry the state it requires. A move into or out of a slot with `reachable_when` holds its owner's
  state the same way, so the stage cannot leave its load position mid-transfer.
- **Slot claims**: a slot a move goes into is claimed until the thing leaves it; a second move
  waits instead of crowding it.
- **Chains through hand-off zones**: a route of several movers, found over taught routes.
- **Observed places**: a placement says whether it was reported, observed (a barcode) or carried
  by hand.

## Roles

- Booking things and requesting people: any member. Booking people as accepted, or planning work
  on someone else's agent: `rekuest_coordinator`.
- Things, profiles, hours, blocks, room slots: `rekuest_coordinator`. An agent's slots come
  with its app.

## Versioning

Additive: `THING`, profiles, `place`, thing dependencies, booking answers, slots, occupancy,
`At`, `filled`, routes, slot parameters; the room's `Spot` became its slot (none were made).
Phase 7's `@requires(...)`, `room:` places and reporting moves with `place` from workflows are
replaced by `At`, `place_requires`, slot parameters and `route.moving` before release. Breaking: removing
mikro's `SetupHours`/`SetupBlock` and `category`, and the booking's own pair once nothing books by
pair. When, and whether as majors, is the maintainer's decision.

## Open

- Does an organizer see why an attendee declined, or only that they did?
- Which calendar connector first (ICS is simplest)?
- Set-up/tear-down time around a booking (20 min between confocal users)?
- Who may make a room's slots: whoever edits the room, or coordinators only?
- Teaching per route (n² for n slots) or per slot, routes composed from two (n)?
- A person's implementation of a mover's action: declared per lab, or one generic human move?
- Containment: does `At(holder, "opentrons.sample")` hold when the holder sits in an adapter in
  that slot?
- Out of scope, as the robot's or mikro's state: volumes, counts of consumables, wells.
- Areas that hold many (a bench, a fridge shelf): rooms or zones with capacity, not slots.
- Partial capacity (2 of an incubator's 6 places) for one task?

## Phases

1. Profiles (`Resource`), blocks, `Booking.resource`, references through `link`; `agent` required,
   one profile per agent. **Built.**
2. Availability: hours, blocks, capacity in `first_free` and the booking flags. **Built.**
3. `THING` agents: identity, the client, `place`, kind lists in takt and Python, their own list in
   Orkestrator; spots. **Built.**
4. Thing dependencies with designs; binding at assign; `splitAcrossRooms`; create from a design.
   **Built** (server, `@thing` in arkitekt-spec).
5. People: answers, `mustConfirm`, `meet`, `setBusy` and a first connector. **Built**, but not
   the connector.
6. mikro: protocol thing slots, `Setup.thing`, the migration job, hours and blocks moved. Slots
   and `Setup.thing` **built**; the job and the move are not.
7. Slots with extents on agents, things and rooms (`app.slot`, `Spot` becomes a room's slot),
   `place(on, slot)`, footprints and fit, anonymous occupancy (`fill`, `empty`), `at` and
   `filled` with their holds. **Built** (uncommitted).
8. Slots in protocols and families, slot parameters, `At` on parameters, `place_requires`,
   taught routes and their staleness, `Route`/`MultiRoute` bound late through `moving`, the
   forecast, taking over a held move. **Built** (uncommitted) but taking over.
9. Part 7, as workflows need it.
