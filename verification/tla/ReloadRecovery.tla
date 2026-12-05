--------------------------- MODULE ReloadRecovery ---------------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS LegacyReload, LegacyUpgrade, CorruptAccounts, RecoverBeforeStart
VARIABLE s
vars == <<s>>
Accounts == {"personal", "work"}
Saved == [a \in Accounts |-> <<a, "opaque-credential">>]

(* Generations are bounded, monotonically increasing epochs, never reused.
   A client generation identifies a process incarnation, not its binary version. *)
Init == s = [clientVersion |-> "old", daemonVersion |-> "old",
             clientGen |-> 0, daemonGen |-> 0,
             clientUp |-> ~RecoverBeforeStart, daemonUp |-> TRUE,
             phase |-> IF RecoverBeforeStart THEN "waiting" ELSE "attached",
             target |-> "original",
             session |-> "original", saved |-> Saved, account |-> "work",
             authorizedRecovery |-> FALSE, tools |-> TRUE,
             runtime |-> "remote", providerStarted |-> FALSE,
             available |-> Accounts, last |-> "Init"]

RequestReload ==
  /\ s.clientUp /\ s.phase = "attached"
  /\ s' = [s EXCEPT !.phase = "handoff", !.last = "RequestReload"]

(* Negative control: a legacy client can activate its dormant local provider
   before a corrected binary has ever run. A new daemon alone cannot fix it. *)
LegacyLocalFallback ==
  /\ s.clientUp /\ s.phase = "handoff"
  /\ (LegacyReload \/ (LegacyUpgrade /\ s.clientVersion = "old"
                                      /\ s.daemonVersion = "new"))
  /\ s' = [s EXCEPT !.runtime = "local", !.providerStarted = TRUE,
                    !.phase = "broken", !.last = "LegacyLocalFallback"]

(* A fixed reload checkpoints intent, then replaces the client. It is not
   user-requested transcript recovery and never creates a new session. *)
ExecNewClient ==
  /\ s.clientUp /\ s.phase = "handoff" /\ s.clientGen < 2
  /\ s' = [s EXCEPT !.clientVersion = "new", !.clientGen = @ + 1,
                    !.phase = "waiting", !.last = "ExecNewClient",
                    !.saved = IF CorruptAccounts THEN [a \in {} |-> a]
                               ELSE @]

UpgradeDaemon ==
  /\ s.daemonUp /\ s.daemonVersion = "old" /\ s.daemonGen < 2
  /\ s' = [s EXCEPT !.daemonVersion = "new", !.daemonGen = @ + 1,
                    !.phase = IF s.clientUp THEN "waiting" ELSE @,
                    !.last = "UpgradeDaemon"]

CrashClient ==
  /\ s.clientUp
  /\ s' = [s EXCEPT !.clientUp = FALSE, !.phase = "waiting",
                    !.last = "CrashClient"]

RestartClient ==
  /\ ~s.clientUp /\ s.clientGen < 2
  /\ s' = [s EXCEPT !.clientUp = TRUE, !.clientVersion = "new",
                    !.clientGen = @ + 1, !.runtime = "remote",
                    !.last = "RestartClient"]

CrashDaemon ==
  /\ s.daemonUp
  /\ s' = [s EXCEPT !.daemonUp = FALSE, !.phase = "waiting",
                    !.last = "CrashDaemon"]

RestartDaemon ==
  /\ ~s.daemonUp /\ s.daemonGen < 2
  /\ s' = [s EXCEPT !.daemonUp = TRUE, !.daemonVersion = "new",
                    !.daemonGen = @ + 1, !.last = "RestartDaemon"]

(* A history/ack from an obsolete incarnation is ignored. Only an event
   bearing both current epochs can authorize reattachment. *)
ReceiveHistory(cg, dg) ==
  /\ s.clientUp /\ s.daemonUp /\ s.phase = "waiting"
  /\ cg \in 0..2 /\ dg \in 0..2
  /\ IF cg = s.clientGen /\ dg = s.daemonGen
        THEN s' = [s EXCEPT !.phase = "attached", !.session = s.target,
                           !.last = "ReceiveCurrentHistory"]
        ELSE UNCHANGED s

(* Explicit user action, not an automatic consequence of reload or failure.
   It strips tool history in a fresh session but preserves saved identities. *)
UserRecover ==
  /\ s.clientUp /\ s.phase = "attached" /\ ~s.authorizedRecovery
  /\ s' = [s EXCEPT !.authorizedRecovery = TRUE, !.target = "recovered",
                    !.session = "recovered", !.tools = FALSE,
                    !.last = "UserRecover"]

(* Authentication/network failure must not silently select another account,
   remove credentials, or start a local provider. Availability is not identity. *)
AccountUnavailable(a) ==
  /\ a \in s.available
  /\ s' = [s EXCEPT !.available = @ \ {a}, !.last = "AccountUnavailable"]

Next == RequestReload \/ LegacyLocalFallback \/ ExecNewClient \/ UpgradeDaemon
        \/ CrashClient \/ RestartClient \/ CrashDaemon \/ RestartDaemon
        \/ UserRecover \/ (\E a \in Accounts : AccountUnavailable(a))
        \/ (\E cg, dg \in 0..2 : ReceiveHistory(cg, dg))
Spec == Init /\ [][Next]_vars

TypeOK == /\ s.clientVersion \in {"old", "new"}
          /\ s.daemonVersion \in {"old", "new"}
          /\ s.clientGen \in 0..2 /\ s.daemonGen \in 0..2
          /\ s.phase \in {"attached", "handoff", "waiting", "broken"}
          /\ s.clientUp \in BOOLEAN /\ s.daemonUp \in BOOLEAN
          /\ s.available \subseteq Accounts
RemoteIsolation == s.runtime = "remote" /\ ~s.providerStarted
SavedAccountsSafe == s.saved = Saved /\ s.account = "work"
RecoveryRequiresUser ==
  /\ (s.session = "recovered" <=> s.authorizedRecovery)
  /\ (s.target = "recovered" <=> s.authorizedRecovery)
  /\ (s.tools <=> ~s.authorizedRecovery)
=============================================================================
