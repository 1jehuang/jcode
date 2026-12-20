import FormLang.Refine

namespace HostedWorker
open FormLang

abbrev Bytes := List UInt8
abbrev Tenant := { t : Bytes // (58 : UInt8) ∉ t }
def key (t : Tenant) (s : Bytes) := t.val ++ [58, 58] ++ s

def split : Bytes → Bytes × Bytes
  | [] => ([], [])
  | b :: rest => if b = 58 then ([], rest.drop 1) else
      (b :: (split rest).1, (split rest).2)

theorem decode (t s : Bytes) (h : (58 : UInt8) ∉ t) :
    split (t ++ [58, 58] ++ s) = (t, s) := by
  induction t with
  | nil => simp [split]
  | cons b bs ih =>
    simp at h
    simp [split, Ne.symm h.1, -List.append_assoc, ih h.2]

theorem unique (a b : Tenant) (s r : Bytes) : key a s = key b r ↔ a = b ∧ s = r := by
  constructor
  · intro h
    have d := congrArg split h
    unfold key at d
    rw [decode _ _ a.property, decode _ _ b.property] at d
    exact ⟨Subtype.ext (congrArg Prod.fst d), congrArg Prod.snd d⟩
  · rintro ⟨rfl, rfl⟩; rfl

-- Contents of the registered command slot: absent, empty, or nonempty.
inductive Slot where | absent | attached | command
inductive Route where | attached | offline | dedicated | fallback | localWorker

def isScoped : Bytes → Bool
  | a :: b :: rest => (a == 58 && b == 58) || isScoped (b :: rest)
  | _ => false

theorem reserved (t s : Bytes) : isScoped (t ++ [58,58] ++ s) = true := by
  induction t with
  | nil => simp [isScoped]
  | cons b bs ih =>
    cases bs with
    | nil => simp [isScoped]
    | cons c cs =>
      simp only [List.cons_append] at ih ⊢
      rw [isScoped, ih, Bool.or_true]

def selectRoute (k : Bytes) (required worker : Bool) (slot : Slot) : Route :=
  if isScoped k || required then
    match slot with | .attached => .attached | .absent => .offline | .command => .offline
  else if worker then .localWorker else
    match slot with | .attached => .attached | .command => .dedicated | .absent => .fallback

inductive Action where
  | register (s : Bytes) (slot : Slot)
  | dispatch (s : Bytes) (required worker : Bool)

structure State (K : Type) where
  slots : Bytes → Slot
  history : K → List Route

def project (a : Tenant) (w : State Tenant) : State Unit :=
  ⟨fun s => w.slots (key a s), fun _ => w.history a⟩

def sharedStep (w : State Tenant) (t : Tenant) : Action → State Tenant
  | .register s v => { w with slots := fun k => if k = key t s then v else w.slots k }
  | .dispatch s r m =>
    let route := selectRoute (key t s) r m (w.slots (key t s))
    { w with history := fun i => if i = t then route :: w.history i else w.history i }

def soloStep (w : State Unit) : Action → State Unit
  | .register s v => { w with slots := fun k => if k = s then v else w.slots k }
  | .dispatch s _ _ => { w with history := fun i =>
      (match w.slots s with | .attached => Route.attached | .absent => Route.offline | .command => Route.offline) :: w.history i }

def shared : Iface Empty where
  Op := Tenant × Action
  St := State Tenant
  step e w := (sharedStep w e.1 e.2, 0)

def solo (a : Tenant) : Iface Empty where
  Op := Tenant × Action
  St := State Unit
  step e w := (if a = e.1 then soloStep w e.2 else w, 0)

def refinement (a : Tenant) : Impl (solo a) shared where
  abs := project a
  code e := .op e
  exact := by
    rintro ⟨t, op⟩ w
    refine ⟨?_, rfl⟩
    change project a (sharedStep w t op) = if a = t then soloStep (project a w) op else project a w
    by_cases h : a = t
    · subst t
      cases op with
      | register => simp [sharedStep, soloStep, project, unique]
      | dispatch s r m =>
        have h : isScoped (key a s) = true := reserved _ _
        simp [sharedStep, soloStep, project, selectRoute, h]
    · cases op <;> simp [sharedStep, project, unique, h]

theorem trace (a : Tenant) (p : Prog (Tenant × Action) (State Unit)) (w : State Tenant) :
    project a (post shared ((refinement a).compile p) w) = post (solo a) p (project a w) :=
  (refinement a).post_compile p w

#print axioms trace
end HostedWorker
