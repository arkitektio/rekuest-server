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
  numbers. An agent is placeable by its footprint (`app.footprint(...)`) or default scene blok,
  authored base-centred; a thing by its model or footprint. Slots need it.
- **Slots.** A place for one occupant, owned by an agent or a thing, never a room: a name, where it is,
  and a fit: `Within(extent)` takes what fits in its box (centred on
  its origin, rising from it), `Seat(extent, tolerance)` what seats in it (width and depth
  within the tolerance, no taller). Agents that run code declare theirs with their app
  (`app.slot("in", pose=Pose(...), fit=...)`), things theirs from their design at `createThing`:
  a bench is a thing. Standards (SBS) are fits in plugins
  (`arkitekt-labware`), never in the spec.
- **Where a slot is: a pose, an anchor, or both.**
  - `pose` is a contract: fixed in its owner's frame, never moved by its owner. Only a slot with
    a pose is reachable: a route's end, taught, stale when its frame is re-placed.
  - `anchor` names a point in the owner's default scene blok (`<Anchor name="stage" node="..."/>`,
    base catalog minor 9), placed by the blok from the
    owner's state (a gripper, a stage insert, a mobile robot's tray). Drawn there, never trusted:
    the server never knows where it is. An anchor-only slot holds things (occupancy, misfit) but
    is never a route's end.
  - Both: reachable at its pose only while `reachable_when` holds, a list of requirements on the
    owner's own state (`stage.position == "load"`). Without one it is anchor-only.
    `depart` checks them with the route, on what the owner last reported; unmet holds the move
    ("microscope.stage is out of reach: Stage/position must be "load" (now "imaging")."). The
    forecast leaves them out: the workflow brings the owner there first. Holding them through the
    move is a lock (Part 7). It holds a person's
    move as it does a robot's. A pose with `reachable_when` and no anchor is fine: a door.
  - Occupancy is not position: a thing stays in its slot wherever the slot is.
- **Things live in slots** of agents or things (`place(on, slot)`); a room holds only frames a
  person placed. A thing's room pose is its owner's placement composed with the slot's: moving
  the owner moves what sits in it.
- **Fit is geometry, never names.** A thing's footprint (none: unchecked). Not fitting or more
  than one occupant is flagged (`misfit`, `crowded`), never refused.
- **Anonymous occupancy.** Interchangeable items (a tip box, wash buffer) are a label filling a
  slot (`fill`, `empty`), not things. One occupant per slot, no counts. If a workflow binds it
  or samples sit in it, it is a thing.
- **Last known, not truth.** Places are reports; anyone may correct one (`place`). A robot that
  finds a thing elsewhere fails, as today.
- **Taught routes.** How a mover carries a thing from one slot instance to another ("this
  stainer's `in`", not every stainer's): `TaughtRoute(mover, from, to, handle, conditions,
  points, taught_at)`, one per direction. `handle` is the app's own (a trajectory name): handed
  back when the route is used. Teaching is the app's action: `route: Annotated[Teaching,
  StateRequirement(...)] -> Taught(handle, points)`, recorded only when its task completes.
  `points` are poses in the mover's frame, drawn in the room; the requirements are what its
  state must hold to use the route, tested in the forecast.
- **Routes go stale by themselves**: older than the placement of the mover, of either slot's
  owner or of what one of them stands on (a rack's bench), or than either slot's pose, a route no
  longer counts until it is taught again. What carries all three moved none of them apart.
- **Taught per route, not per slot**: two reachable ends say nothing about the way between them.
- **Reach** (optional): what a mover could reach in theory, in its own frame, at its grip point:
  `app.reach(Shell("92 cm", inner="20 cm"), pose=Pose(y="15 cm"))` for an arm, an `Extent` for a
  gantry. Outside it is impossible, inside only maybe: it never stands in for a route. A slot
  whose whole box is outside (5 cm of margin, frames are placed by hand), or in another room, is
  forecast as "can't reach" instead of "teach", and not offered for teaching. A fresh taught route
  wins over it. Unset, unplaced or being moved: unchecked. No safety zone.
- **People** carry along any route in their room, untaught.
- **Hand-off zones** are slots that routes of two movers share. Nothing to declare.

## Part 4: Declaring things, slots and routes

Code declares what it needs over its own dependencies; whoever runs it binds the agents; routes
bind themselves when they are used.

```python
@app.declare(app="opentrons")
class Opentrons(Protocol):
    # a slot of that name taking this; a family: rack[0], rack[1], …
    sample: Annotated[Slot, Extent("128 mm", "15 mm", "86 mm")]
    rack: Annotated[Slots, Extent("3 cm", "8 cm", "3 cm")]

    def run_protocol(self, protocol: str) -> None: ...


@app.declare(app="microscope")
class Microscope(Protocol):
    stage: Annotated[Slot, Extent("128 mm", "15 mm", "86 mm")]

    def to_load_position(self) -> None: ...


@app.declare(app="arm")
class Arm(Protocol):
    def carry(self, thing: Thing, route: Trajectory) -> None: ...


@thing(label="holder", source=Vendor("Thorlabs", "SBS-H1"), footprint=SBS_PLATE)
class Holder(Thing):
    """SBS holder for four slides"""


# reference: a scene blok of <Printable file=...> parts
@thing(label="bench", reference="bench_reference")
class Bench(Thing):
    holder: Annotated[Slot, Pose(y="90 cm"), sbs_seat()]  # demanded at binding


@app.workflow
def image(
    opentrons: Opentrons,
    microscope: Microscope,
    arm: Arm,
    bench: Bench,
    holder: Annotated[Holder, At("bench.holder")],
    to_deck: Annotated[Trajectory, Route("arm", "bench.holder", "opentrons.sample")],
    to_stage: Annotated[
        Trajectory, Route("arm", "opentrons.sample", "microscope.stage")
    ],
    back: Annotated[Trajectory, Route("arm", "microscope.stage", "bench.holder")],
) -> None:
    arm.carry(holder, to_deck)
    opentrons.run_protocol("stain")
    microscope.to_load_position()
    arm.carry(holder, to_stage)
    ...  # image it
    microscope.to_load_position()
    arm.carry(holder, back)
```

On the arm's app, carrying is one action of its own:

```python
@app.action
def carry(thing: Thing, route: Trajectory) -> None:
    run_trajectory(route.handle)
```

On the liquid handler's own app, its action asks for its own slots:

```python
@app.action(place_requires=[filled("self.tips", "tips")])
def run_protocol(protocol: str) -> None: ...
```

- **A thing design is what must hold**, not how it looks (the real one's look is its own): its
  slots, demanded at binding; its footprint; `Vendor(...)`; a `reference` scene blok of the app,
  one way to make it, its parts `<Printable file=...>` (CAD assets). Bound by name at assign;
  without one, createThing (`madeFrom`, its slots) makes one. `declare_thing(...)` without a class.
- **Slots in protocols and things.** A `Slot` attribute demands a slot of that name, at least
  that big; `Slots` a family. A thing's carries its pose in the thing's frame. Checked at binding.
- **Places** are `'<dependency>.<slot>'` or `'self.<slot>'`: a plain action names only its own. **`At`** says where a thing must be, `place_requires=
  [filled(...)]` what must fill a slot. Unmet holds the task with what to do ("Put holder 3 in
  bench 1.holder.", "Fill ot2.tips with tips."), with any `mustConfirm` person who has not accepted. It
  runs once nothing is missing, or when its caller approves it anyway.
- **Routes are promises, bound late.** A `Route` parameter is never a form field. At assign it is
  a forecast only: "arm is not taught microscope.stage → opentrons.sample: this run will hold
  there". A move binds it: the bound mover's taught route between the bound slots, its conditions
  the server can see (a neighbouring slot empty), its handle. Missing or stale holds that move
  only. A resumed run replays moves it finished and binds only those it had not started.
- **`carry`: an action that takes a `Trajectory` and one thing** carries it. The call is the whole
  move: it waits until the route is there, and the thing is moving once the robot starts, in the
  target slot when the task completes, unsure when it ends any other way. The task is in the thing's
  history. Exactly one thing: with two, which one moves cannot be told, so the app is refused at
  start. `thing: Plate` limits a robot to things labelled as `Plate` is. In the definition the two
  are ports (`@rekuest/thing`, `@rekuest/trajectory`), so any robot that carries matches the
  demand; the workflow sends names and the server fills in the thing and the route.
- **`with route.moving(thing)`** is for a move several devices share: the thing departs on entry and
  is placed at `to` on exit, unsure on an exception, or when the run ends without saying.
- **`MultiRoute`** for moves that depend on the data: `Route("arm", "opentrons.sample",
  "opentrons.rack[*]")`, used as `arm.carry(holder, racks[i])`. The forecast gives coverage ("taught
  8 of 12"); positions a run never uses never hold it.
- **A person instead of the mover**: bind the mover's dependency to a person at assign, or take a
  held carry over ("Do it myself", `takeOver`): that move, or whatever the run still asks of that
  robot. Only for oneself, in one's own run (or as a coordinator), and not where a person cannot
  stand in: `manual=False`, or a dependency whose state or slots the workflow uses. The run keeps
  who was planned (`dependencies`); who stepped in is beside it (`takenOver`). The person needs no
  taught route, but `reachable_when` holds them too. Completing the task places the thing;
  declining it fails the move and leaves the thing unsure. The workflow needs no change.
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

## Part 6b: Movable agents

- **Frame and pose.** A person places an agent's frame in a room (its placement); only a frame is
  placed by people. Re-placing a frame invalidates what hangs off it: its slots' taught routes.
  A movable agent (`App(..., movable=True)`) also has a pose within its frame, which only the
  agent itself sets.
- **The agent reports, the server stores.** An action takes its body as an injected parameter
  (`body: Body`, never a port): `body.update_pose(pose)`, or `with body.moving(to=pose):`
  (moving, then placed; unsure on an exception). It goes over the agent protocol (`POSE`, with
  the task that caused it), to a server that says it reads it (`Init.features`). The server never
  writes a movable agent's pose, so it never shows one the agent does not believe. It keeps the
  latest pose and the task that set it.
- **No built-in `set_pose`.** An agent that can be moved on request (it may need to re-orient)
  declares its own action for it; Orkestrator offers it only then. A frame moves freely.
- **Every move calls the moved object's agent.** Things: the server's builtins
  (`depart`/`arrive`/`unsure`, tasks). Agents: their own `POSE`. A carried holder and the robot
  carrying it each report only themselves; the room composes them.
- **Slot poses hang off the frame only**, never off a movable agent's pose: a pose is a contract.
  A mobile robot's tray or gripper is an anchor-only slot: it carries what sits in it, drawn
  with the robot, never a route's end. Parts moving inside an agent are its scene blok's,
  driven by its state, never the room's.
- **Routes depend on frames only.** A movable mover's route goes stale when a frame is re-placed
  (or a slot re-posed), never because it drove: where it stands when a move starts is its own
  business.
- **One space.** A robot moves within the space its frame is in. Overlay spaces may come later.
- **How often it reports is the robot's choice.** Later the backend may set a rate limit that
  tells it how often to send.
- **Range** (optional): where its pose may go within its frame. A rail's is the device's, declared
  (`app.range(...)`); a free-driving robot's depends on the room, so a person sets it on the
  placement. With a reach, what it could reach is its range widened by its reach. Unset: unchecked.
- **Re-placing a frame** makes the things in its slots unsure: they need validating (a person
  confirms or corrects each), and its taught routes go stale. Only a device's frame: a bench or
  a rack carries its things along.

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
- Things, profiles, hours, blocks, rooms: `rekuest_coordinator`. An agent's slots come
  with its app.

## Versioning

Additive: `THING`, profiles, `place`, thing dependencies, booking answers, slots, occupancy,
`At`, `filled`, routes. Removed before any release used them: room slots, slot parameters, a
design's `model`/`print`, Phase 7's `@requires(...)` and `room:` places. Breaking: removing
mikro's `SetupHours`/`SetupBlock` and `category`, and the booking's own pair once nothing books by
pair. When, and whether as majors, is the maintainer's decision.

## Open

- Does an organizer see why an attendee declined, or only that they did?
- Which calendar connector first (ICS is simplest)?
- Set-up/tear-down time around a booking (20 min between confocal users)?
- Which reported poses a run's history keeps: all, or where each move started and ended? For
  now only the latest is kept.
- Containment: does `At(holder, "opentrons.sample")` hold when the holder sits in an adapter in
  that slot?
- Out of scope, as the robot's or mikro's state: volumes, counts of consumables, wells.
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
7. Slots with extents on agents and things (`app.slot`, thing designs),
   `place(on, slot)`, footprints and fit, anonymous occupancy (`fill`, `empty`), `at` and
   `filled` with their holds. **Built** (uncommitted).
8. Slots in protocols and families, `At` on parameters, `place_requires`,
   taught routes and their staleness, `Route`/`MultiRoute` bound late through `moving`, the
   forecast. **Built** (uncommitted).
9. Reach: declared, in the forecast and the Teach offer, drawn when placing. **Built**
   (uncommitted).
10. Movable agents (Part 6b), with range. **Built** (uncommitted), not yet run with a robot.
11. Anchors and `reachable_when`. **Built** (uncommitted, but `Anchor` in bsx 7.6), not yet run
    with a robot. A run's Space blok does not follow anchors yet, only the room page does.
12. `carry` (the one-thing rule), then taking over a held carry. **Built** (uncommitted), not yet
    run with a robot.
13. Part 7, as workflows need it.
