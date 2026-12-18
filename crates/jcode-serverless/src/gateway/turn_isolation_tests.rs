//! Differential replay of verification/tla/TurnIsolation.tla on the real registry.
use super::*;

#[derive(Default)]
struct Run {
    registry: Arc<TurnCancellations>,
    handles: [Option<ActiveTurn>; 2],
}

impl Run {
    fn step(&mut self, digit: usize) -> bool {
        let owner = digit / 5;
        let tenant = ["a", "aa"][owner];
        let handle = &mut self.handles[owner];
        match digit % 5 {
            0 => match self.registry.register(tenant, "shared", "token") {
                Ok(turn) => *handle = Some(turn),
                Err(_) => return false,
            },
            1 => self.registry.cancel(tenant, "shared", "token").unwrap(),
            2 => {
                let Some(turn) = handle else { return false };
                turn.progress.snapshot().text = tenant.into();
            }
            3 => {
                return self.registry.interleave(
                    tenant,
                    "shared",
                    "token",
                    InterleaveRequest {
                        content: tenant.into(),
                        display_role: None,
                        images: vec![],
                        client_id: None,
                    },
                );
            }
            _ => *handle = None,
        }
        true
    }

    fn observe(&self) -> (Option<bool>, bool, Option<LiveTurnProgress>) {
        let signal = self.handles[0].as_ref().map(|turn| *turn.signal.borrow());
        let pending = self
            .registry
            .0
            .lock()
            .unwrap()
            .cancelled
            .keys()
            .any(|key| key.0 == "a");
        (
            signal,
            pending,
            self.registry.progress("a", "shared", "token"),
        )
    }
}

#[test]
fn hosted_turn_matches_solo_execution() {
    // All shorter traces occur as prefixes. Include drop and re-registration.
    for trace in 0..100_000 {
        let (mut solo, mut shared) = (Run::default(), Run::default());
        let mut digits = trace;
        for _ in 0..5 {
            let op = digits % 10;
            digits /= 10;
            let result = shared.step(op);
            if op < 5 {
                assert_eq!(result, solo.step(op), "trace {trace:05} (right to left)");
            }
            assert_eq!(
                solo.observe(),
                shared.observe(),
                "trace {trace:05} (right to left)"
            );
        }
    }
}
