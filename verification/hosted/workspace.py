"""Inductive owner projections of the hosted laptop and Git registries. See workspace.md."""
import z3 as z

import form_gates


checked = {}


def check(name, *constraints, witness=False):
    solver = z.Solver()
    solver.set(timeout=15000)
    solver.add(*constraints)
    result = solver.check()
    expected = z.sat if witness else z.unsat
    if result != expected:
        detail = solver.model() if result == z.sat else solver.reason_unknown()
        raise RuntimeError(f'{name}: {result}, expected {expected}: {detail}')
    if name in checked:
        raise RuntimeError(f'Duplicate obligation: {name}')
    checked[name] = witness
    print('WITNESS' if witness else 'PROVED', name, flush=True)


Tenant, Session, Name, Socket, Turn, Ticket, Command, Address = map(
    z.DeclareSort, 'Tenant Session Name Socket Turn Ticket Command Address'.split())
Scope, scope, (tenant, session) = z.TupleSort('Scope', [Tenant, Session])
actor, observer = z.Consts('actor observer', Scope)
turn, absent = z.Consts('turn absent', Turn)
bound = z.Function('bound', Turn, Scope)
authenticated = z.And(turn != absent, bound(turn) == actor)

# The solo pre-state is the projection itself. At an arbitrary probe, compare
# Store on the shared map with a local update (foreign events are skipped).
Slot, slot, (owner, label) = z.TupleSort('Slot', [Tenant, Name])
name, probe = z.Consts('name probe', Name)
link, offline = z.Consts('link offline', Socket)
identity = z.Function('identity', Socket, Slot)
pool = z.Array('pool', Slot, Socket)
target, seen = slot(tenant(actor), name), slot(tenant(observer), probe)


def placed(key, connection):
    return z.Or(connection == offline, identity(connection) == key)


def pool_bad(value, destination=target):
    result = z.Store(pool, destination, value)[seen]
    solo = z.If(z.And(tenant(actor) == tenant(observer), name == probe), value, pool[seen])
    return z.Or(result != solo, z.Not(placed(seen, result)))


empty_pool = z.K(Slot, offline)[seen]
check('pool base', z.Or(empty_pool != offline, z.Not(placed(seen, empty_pool))))
check('reserve laptop', placed(seen, pool[seen]), pool[target] == offline,
      link != offline, identity(link) == target, pool_bad(link))
check('drop laptop', placed(seen, pool[seen]), pool_bad(offline))
check('unscoped same-name drop', tenant(actor) != tenant(observer), name == probe,
      placed(seen, pool[seen]), placed(target, pool[target]), pool[target] != offline,
      pool_bad(offline, slot(tenant(observer), name)), witness=True)

# Only the laptop projection of SESSION_ENVS: current weak permit and optional
# pinned Arc. A blocked selection and no selection both have no laptop route.
Env, row, (permit, pin) = z.TupleSort('Env', [Turn, Socket])
envs = z.Array('envs', Scope, Env)
empty = row(absent, offline)
prior, local = envs[actor], envs[observer]
allowed = z.Function('allowed', Turn, z.BoolSort())
online = z.Function('online', Socket, Turn, z.BoolSort())


def scoped(entry):
    return z.Or(entry == empty,
                z.And(permit(entry) != absent, bound(permit(entry)) == observer,
                      z.Or(pin(entry) == offline, owner(identity(pin(entry))) == tenant(observer))))


def env_bad(update, solo, destination=actor):
    result = z.Store(envs, destination, update)[observer]
    return z.Or(result != z.If(actor == observer, solo, local), z.Not(scoped(result)))


def leave(entry):
    return z.If(permit(entry) == turn, empty, entry)


def clear(entry):
    return z.If(z.And(permit(entry) == turn, allowed(turn)), row(turn, offline), entry)


def select(entry, connection):
    ok = form_gates.bound(permit(entry) == turn, connection != offline,
                          z.And(allowed(turn), online(connection, turn)))
    return z.If(ok, row(turn, connection), entry)


initial = z.K(Scope, empty)[observer]
check('env base', z.Or(initial != empty, z.Not(scoped(initial))))
reset = row(turn, offline)
check('install turn clears selection', scoped(local), authenticated, env_bad(reset, reset))
check('drop only matching turn', scoped(local), authenticated, env_bad(leave(prior), leave(local)))
check('clear selection', scoped(local), authenticated, env_bad(clear(prior), clear(local)))
selected = select(prior, pool[target])
solo_selected = select(local, pool[slot(tenant(observer), name)])
check('select scoped socket', scoped(local), authenticated, placed(target, pool[target]),
      env_bad(selected, solo_selected))
check('unscoped same-session install', authenticated, local == empty,
      tenant(actor) != tenant(observer), session(actor) == session(observer),
      env_bad(reset, reset, scope(tenant(observer), session(actor))), witness=True)

# with_current uses the pinned socket, NOT a second lookup by name. A removed
# client is revoked. The solo specification requires the very same online slot.
current, saved = permit(local), pin(local)
by_name = pool[slot(tenant(observer), label(identity(saved)))]
revoked_on_drop = z.Implies(z.And(saved != offline, online(saved, current)),
                            pool[identity(saved)] == saved)


def dispatch(connection):
    ok = form_gates.bound(current != absent, connection != offline,
                          z.And(allowed(current), online(connection, current)))
    return z.If(ok, connection, offline)


solo_route = z.If(z.And(by_name == saved, allowed(current), online(saved, current)), saved, offline)
check('dispatch exact live selection', scoped(local), revoked_on_drop, dispatch(saved) != solo_route)
check('stale teardown by session alone', scoped(local), revoked_on_drop, authenticated,
      actor == observer, current != turn, dispatch(saved) != offline,
      env_bad(empty, leave(local)), witness=True)
check('reselect replacement by name', scoped(local), revoked_on_drop, saved != offline,
      by_name != saved, identity(by_name) == identity(saved), dispatch(by_name) != solo_route,
      witness=True)

# Git commands form one flat table. Each immutable command has a weak Access
# for a verified turn and a fixed scoped broker channel. Egress addresses
# identify tenants only. Concurrent sessions of one tenant can share a guest.
ticket, query = z.Consts('ticket query', Ticket)
new, missing = z.Consts('new missing', Command)
commands = z.Array('commands', Ticket, Command)
access = z.Function('access', Command, Turn)
guest = z.Function('guest', Command, Scope)
address = z.Function('address', Command, Address)
leases = z.Array('leases', Address, Tenant)
live = z.Array('live', Turn, z.BoolSort())
found = commands[query]


def valid(command, occupants):
    return z.Or(command == missing,
                z.And(access(command) != absent, bound(access(command)) == guest(command),
                      occupants[address(command)] == tenant(guest(command))))


def project(command):
    return z.If(tenant(guest(command)) == tenant(observer), command, missing)


def git_bad(value):
    result = z.Store(commands, ticket, value)[query]
    solo = z.If(z.And(tenant(actor) == tenant(observer), ticket == query), value, project(found))
    return z.Or(project(result) != solo, z.Not(valid(result, leases)))


blank = z.K(Ticket, missing)[query]
check('Git base', z.Or(project(blank) != missing, z.Not(valid(blank, leases))))
issue = z.And(authenticated, live[turn], new != missing, access(new) == turn,
              guest(new) == actor, leases[address(new)] == tenant(actor))
check('issue fresh ticket', valid(found, leases), issue, commands[ticket] == missing, git_bad(new))
check('drop owned ticket', valid(found, leases), commands[ticket] != missing,
      guest(commands[ticket]) == actor, git_bad(missing))
check('overwrite occupied ticket', valid(found, leases), issue, tenant(actor) != tenant(observer),
      project(found) != missing, git_bad(new), witness=True)
changed = z.Const('changed', Address)
check('reassign unused address', valid(found, leases), z.Or(found == missing, address(found) != changed),
      z.Not(valid(found, z.Store(leases, changed, tenant(actor)))))

# Neither ticket nor observed IP is derived from the other. Only the trusted
# ingress supplies a source. The shared decision has no observer parameter.
source = z.Const('source', Address)
known = z.Bool('known')
origin = z.Implies(known, leases[source] == tenant(observer))


def relay(command, active, same_command, same_address):
    ok = form_gates.bound(bound(access(command)) == guest(command), command != missing,
                          form_gates.git(active[access(command)], same_command, same_address))
    return z.If(ok, command, missing)


def from_source(command):
    return z.And(known, source == address(command))


admitted = relay(found, live, True, from_source(found))
local_command = project(found)
solo_admit = z.If(z.And(local_command != missing, from_source(local_command),
                        live[access(local_command)]), local_command, missing)
check('admit only own guest command', valid(found, leases), origin, admitted != solo_admit)
check('ignore source on foreign ticket', valid(found, leases), origin, known,
      tenant(guest(found)) != tenant(observer), session(guest(found)) == session(observer),
      relay(found, live, True, True) != solo_admit, witness=True)
check('share egress across tenants', valid(found, leases), known, z.Not(origin),
      tenant(guest(found)) != tenant(observer), admitted != solo_admit, witness=True)

# Arbitrary intervening updates, even removal and UUID reuse. Retain only the
# original admission's identity and source, not a strong reference or liveness.
later = z.Array('later', Ticket, Command)[query]
still_live = z.Array('still_live', Turn, z.BoolSort())
same_command = later == admitted
solo_use = z.If(z.And(solo_admit != missing, project(later) == solo_admit,
                      still_live[access(solo_admit)]), solo_admit, missing)
upload = z.And(valid(found, leases), origin, admitted != missing)
check('recheck same live command', upload,
      relay(later, still_live, same_command, from_source(later)) != solo_use)
check('ignore pointer after ID and address reuse', upload, tenant(guest(later)) != tenant(observer),
      valid(later, z.Store(leases, source, tenant(guest(later)))),
      relay(later, still_live, True, from_source(later)) != solo_use, witness=True)
check('cache weak access across upload', upload, later == admitted, z.Not(still_live[access(later)]),
      relay(later, live, same_command, from_source(later)) != solo_use, witness=True)

# Intended boundary: two different scoped channels in the same tenant guest.
check('allow shared guest across own sessions', upload, issue, commands[ticket] == new,
      actor == observer, session(guest(found)) != session(actor), source == address(new),
      relay(later, still_live, same_command, from_source(later)) != missing, witness=True)

# Match the ledger's coverage, including the positive witness.
witnesses = sum(checked.values())
if (len(checked) - witnesses, witnesses) != (15, 10):
    raise RuntimeError('Expected 15 workspace proofs and 10 distinct witnesses')
