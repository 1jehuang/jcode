"""Inductive noninterference for the hosted partition model. Not a Rust extractor."""
import z3 as z


def check(name, *counterexample, control=False):
    solver = z.Solver()
    solver.set(timeout=15000)
    solver.add(*counterexample)
    result = solver.check()
    expected = z.sat if control else z.unsat
    if result != expected:
        raise RuntimeError(f'{name}: {result}, expected {expected}: '
                           f'{solver.model() if result == z.sat else solver.reason_unknown()}')
    print('WITNESS' if control else 'PROVED', name, flush=True)


# Partition is the entire logical state of one tenant, including every session,
# vault, checkpoint, worker, task and pending reply. An event can compute any
# deterministic result from that partition and its input (including nondeterminism
# supplied as input). No restrictions on state size, principal count or event count.
Tenant, Partition, Event, Reply = map(z.DeclareSort, ['Tenant', 'Partition', 'Event', 'Reply'])
observer, other = z.Consts('observer other', Tenant)
world = z.Array('world', Tenant, Partition)
solo = z.Const('solo', Partition)
event = z.Const('event', Event)
update = z.Function('update', Partition, Event, Partition)
reply = z.Function('reply', Partition, Event, Reply)
related = world[observer] == solo
foreign = other != observer


def step(owner, source, destination):
    return (z.Store(world, destination, update(world[source], event)),
            reply(world[owner], event))


check('initial projection', z.Select(z.K(Tenant, solo), observer) != solo)
next_world, output = step(observer, observer, observer)
check('own event preserves projection and output', related,
      z.Or(next_world[observer] != update(solo, event), output != reply(solo, event)))
next_world, _ = step(other, other, other)
check('foreign event stutters', related, foreign, next_world[observer] != solo)
check('foreign write control', related, foreign,
      step(other, other, observer)[0][observer] != solo, control=True)
check('foreign input control', related, foreign,
      step(observer, other, observer)[0][observer] != update(solo, event), control=True)
check('foreign response control', related, foreign,
      reply(world[other], event) != reply(solo, event), control=True)

# Prove delimiter encoding injective for arbitrary suffixes. A disagreement in
# prefix length puts a delimiter inside the longer prefix. Split by length so
# the solver does not have to infer the cases from the word equation.
a, b, x, y = z.Strings('a b x y')
for sep in ('::', '/', ':'):
    left, right = z.Concat(a, sep, x), z.Concat(b, sep, y)
    i = z.Length(a)
    # At every position in a valid prefix the byte differs from the delimiter.
    # Instantiate just the position i inside b, using the namespace lemma.
    safe = b.at(i) != sep[0]
    # Shorter on the right is symmetric under renaming a,x <-> b,y.
    check(f'{sep} delimiter position', left.at(i) != sep[0])
    check(f'{sep} longer prefix position', i < z.Length(b), right.at(i) != b.at(i))
    check(f'{sep} shorter prefix', safe, left.at(i) == sep[0],
          right.at(i) == b.at(i), left == right)
    check(f'{sep} same length', z.Length(a) == z.Length(b), left == right,
          z.Or(a != b, x != y))
    check(f'{sep} unrestricted prefix control', left == right, a != b, control=True)

# Refinement of the in-memory commit in auth_proxy.rs TenantSecretVault::insert.
# Observe one arbitrary provider at one arbitrary tenant. Pointwise equality
# for all such probes also preserves the set returned by providers_for.
Provider = z.DeclareSort('Provider')
Key, key, _ = z.TupleSort('CredentialKey', [Tenant, Provider])
owner = z.Const('writer', Tenant)
slot, probe = z.Consts('slot probe', Provider)
commit = z.Bool('persist_ok')
# Zero denotes absence. Revisions use unsigned 64-bit saturating arithmetic.
secrets, oauth = [z.Array(n, Key, z.IntSort()) for n in ('secrets', 'oauth')]
routes = z.Array('routes', Tenant, z.IntSort())
revisions = z.Array('revisions', Tenant, z.BitVecSort(64))
secret = z.Int('new_secret')
seen = key(observer, probe)
prior = [secrets[seen], oauth[seen], routes[observer], revisions[observer]]


def bump(r):
    return z.If(r == -1, r, r + 1)


def shared_insert(destination, route_owner, revision_source):
    target = key(destination, slot)
    return [z.Store(secrets, target, secret)[seen],
            z.Store(oauth, target, 0)[seen],
            z.Store(routes, route_owner, 0)[observer],
            z.Store(revisions, owner, bump(revisions[revision_source]))[observer]]


# Solo specification uses only the observer's prior projection and own input.
solo_insert = [z.If(slot == probe, secret, prior[0]),
               z.If(slot == probe, 0, prior[1]), 0, bump(prior[3])]


def mismatch(candidate):
    return z.Or(*[z.If(commit, new, old) !=
                   z.If(z.And(commit, owner == observer), local, old)
                   for new, local, old in zip(candidate, solo_insert, prior)])


bad = mismatch(shared_insert(owner, owner, owner))
check('vault insert refines solo', owner == observer, commit, bad)
check('vault insert preserves foreign projection', owner != observer, commit, bad)
check('vault failed insert stutters', z.Not(commit), bad)
check('vault wrong credential owner control', owner != observer,
      mismatch(shared_insert(observer, owner, owner)), control=True)
check('vault wrong routing owner control', owner != observer,
      mismatch(shared_insert(owner, observer, owner)), control=True)
check('vault foreign revision input control', owner == observer, other != observer,
      mismatch(shared_insert(owner, owner, other)), control=True)
