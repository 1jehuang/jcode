//! Mirror gateway card changes into the submitting session's normal Todo store.
use crate::todo::{self, TodoGoal, TodoItem, TodoPlan};
use jcode_serverless::gateway::LiveTurnEvent;

#[derive(serde::Serialize, serde::Deserialize)]
struct Card {
    todos: Vec<TodoItem>,
    plan: TodoPlan,
    goals: Vec<TodoGoal>,
}

pub(crate) fn snapshot(id: &str, last: &mut Option<String>) -> Option<LiveTurnEvent> {
    // A gateway without a plan must not erase a pre-existing local plan.
    if last.is_none() && !todo::todos_exist(id).ok()? {
        return None;
    }
    let card = Card {
        todos: todo::load_todos(id).ok()?,
        plan: todo::load_plan(id).ok()?,
        goals: todo::load_goals(id).ok()?,
    };
    let payload = serde_json::to_string(&card).ok()?;
    if last.as_ref() == Some(&payload) {
        return None;
    }
    *last = Some(payload.clone());
    Some(LiveTurnEvent::Todos { payload })
}

pub(crate) fn apply(id: &str, payload: &str) -> anyhow::Result<()> {
    // Never select a local filename from remote data.
    anyhow::ensure!(
        jcode_serverless::gateway::valid_session_id(id),
        "invalid session id"
    );
    let card: Card = serde_json::from_str(payload)?;
    if todo::load_plan(id)? != card.plan {
        todo::save_plan(id, &card.plan)?;
    }
    if todo::load_goals(id)? != card.goals {
        todo::save_goals(id, &card.goals)?;
    }
    if todo::load_todos(id)? != card.todos {
        todo::save_todos(id, &card.todos)?;
    }
    Ok(())
}
