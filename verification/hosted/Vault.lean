import FormLang.Refine

namespace HostedVault
open FormLang

-- Natural numbers stand for opaque tenant, slot and credential identities.
abbrev Row := Nat → Option Nat
structure View where
  row : Row
  replies : List (Option Nat)
structure World where
  cells : Nat × Nat → Option Nat
  replies : Nat → List (Option Nat)

def view (a : Nat) (w : World) : View := ⟨fun k => w.cells (a,k), w.replies a⟩

inductive Action where
  | get (k : Nat)
  | put (k v : Nat)
  | snapshot (incoming : Row)
  | legacy (incoming : Row)

-- Incoming rows are post-validation, after origin reconciliation and filtering.
def localStep (s : View) : Action → View
  | .get k => { s with replies := s.row k :: s.replies }
  | .put k v => { s with row := fun i => if i = k then some v else s.row i }
  | .snapshot r => { s with row := r }
  | .legacy r => { s with row := fun i => (r i).or (s.row i) }

def sharedStep (w : World) (t : Nat) : Action → World
  | .get k => { w with replies := fun i =>
      if i = t then w.cells (t,k) :: w.replies t else w.replies i }
  | .put k v => { w with cells := fun p => if p = (t,k) then some v else w.cells p }
  | .snapshot r => { w with cells := fun p => if p.1 = t then r p.2 else w.cells p }
  | .legacy r => { w with cells := fun p =>
      if p.1 = t then (r p.2).or (w.cells p) else w.cells p }

def solo (a : Nat) : Iface Empty where
  Op := Nat × Action
  St := View
  step e s := (if a = e.1 then localStep s e.2 else s, 0)

def shared : Iface Empty where
  Op := Nat × Action
  St := World
  step e w := (sharedStep w e.1 e.2, 0)

def refinement (a : Nat) : Impl (solo a) shared where
  abs := view a
  code e := .op e
  exact := by
    rintro ⟨t, op⟩ w
    refine ⟨?_, rfl⟩
    change view a (sharedStep w t op) = if a = t then localStep (view a w) op else view a w
    by_cases h : a = t
    · subst t; cases op <;> simp [view, sharedStep, localStep]
    · cases op <;> simp [view, sharedStep, h]

-- Compiled branches can inspect only the observer's own view.
theorem trace (a : Nat) (p : Prog (Nat × Action) View) (w : World) :
    view a (post shared ((refinement a).compile p) w) = post (solo a) p (view a w) :=
  (refinement a).post_compile p w

-- Compare different initial foreign data and different foreign schedules.
-- Erase foreign operations, preserving the observer's branch structure.
def erase (a : Nat) : Prog (Nat × Action) View → Prog (Nat × Action) View
  | .op e => if a = e.1 then .op e else .skip
  | .skip => .skip
  | .seq p q => .seq (erase a p) (erase a q)
  | .ite c p q => .ite c (erase a p) (erase a q)
  | .rep n p => .rep n (erase a p)

theorem erase_exec (a : Nat) (p : Prog (Nat × Action) View) :
    exec (solo a).step (erase a p) = exec (solo a).step p := by
  induction p with
  | op e =>
    by_cases h : a = e.1
    · simp [erase, h]
    · funext s; simp [erase, h, exec, solo]
  | skip => rfl
  | seq p q hp hq => funext s; simp only [erase, exec, hp, hq]
  | ite c p q hp hq => funext s; simp only [erase, exec, hp, hq]
  | rep n p hp => funext s; simp only [erase, exec, hp]

theorem two_runs (a : Nat) (p q : Prog (Nat × Action) View) (w u : World)
    (initial : view a w = view a u) (inputs : erase a p = erase a q) :
    view a (post shared ((refinement a).compile p) w) =
    view a (post shared ((refinement a).compile q) u) := by
  rw [trace, trace, initial]
  unfold post
  rw [← erase_exec a p, inputs, erase_exec]

#print axioms two_runs

-- persistence.rs: a failed rotation sets the vault-wide dirty bit. A failed
-- retry during get returns None, even for an unrelated, unchanged credential.
def serve (dirty retryOK : Bool) (credential : Option Nat) :=
  if dirty && !retryOK then none else credential

theorem availability_differs (v : Nat) :
    serve true false (some v) ≠ serve false false (some v) := by simp [serve]

theorem returned_value (d ok : Bool) (c : Option Nat) (v : Nat)
    (h : serve d ok c = some v) : c = some v := by
  unfold serve at h
  split at h <;> simp_all

#print axioms trace
#print axioms availability_differs
#print axioms returned_value
end HostedVault
