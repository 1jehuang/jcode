//! Agent questions (`ask_user`) answered in the inline arrow-key picker.
//!
//! The server forwards a question as a `StdinRequest` with options. This module
//! shows those options in the shared inline picker, collects the answer, and
//! stages it in `pending_reply` for the remote loop to send back.

use super::App;
use crate::tui::{InlineInteractiveState, PickerAction, PickerEntry, PickerKind, PickerOption};
use crossterm::event::{KeyCode, KeyModifiers};
use jcode_message_types::user_question::{UserQuestionAnswer, UserQuestionOption};
use jcode_tui_messages::DisplayMessage;

const PICKER_HINT: &str = "↑↓ choose · 1-9 jump · Enter select · type to answer · Esc dismiss";
const TYPING_HINT: &str = "Type your answer · Enter sends · Esc back to choices";

#[derive(Debug, Clone)]
pub(crate) struct ActiveQuestion {
    pub(crate) request_id: String,
    pub(crate) question: String,
    pub(crate) options: Vec<UserQuestionOption>,
    pub(crate) allow_custom: bool,
    /// Composer draft set aside while the user types an answer.
    stashed_input: Option<(String, usize)>,
    typing: bool,
}

#[derive(Debug, Default)]
pub(crate) struct QuestionPromptState {
    pub(crate) active: Option<ActiveQuestion>,
    /// Answer waiting for the remote loop to send.
    pub(crate) pending_reply: Option<(String, UserQuestionAnswer)>,
}

fn entries(question: &ActiveQuestion) -> Vec<PickerEntry> {
    let entry = |name: String, detail: String, index: Option<usize>| PickerEntry {
        name,
        options: vec![PickerOption {
            provider: String::new(),
            api_method: String::new(),
            available: true,
            detail,
            estimated_reference_cost_micros: None,
        }],
        action: PickerAction::QuestionAnswer {
            request_id: question.request_id.clone(),
            index,
        },
        selected_option: 0,
        is_current: false,
        is_default: false,
        is_favorite: false,
        recommended: false,
        recommendation_rank: usize::MAX,
        usage_score: 0,
        old: false,
        created_date: None,
        effort: None,
    };
    let mut rows: Vec<PickerEntry> = question
        .options
        .iter()
        .enumerate()
        .map(|(i, option)| {
            entry(
                format!("{}. {}", i + 1, option.label),
                option.description.clone(),
                Some(i),
            )
        })
        .collect();
    if question.allow_custom {
        rows.push(entry(
            "✎ Type my own answer".into(),
            "Write a reply in the prompt box".into(),
            None,
        ));
    }
    rows
}

impl App {
    fn question_picker_open(&self) -> bool {
        self.inline_interactive_state
            .as_ref()
            .is_some_and(|picker| picker.kind == PickerKind::Question)
    }

    fn show_question_picker(&mut self, selected: usize) {
        let Some(question) = self.question_prompt.active.as_ref() else {
            return;
        };
        let rows = entries(question);
        let selected = selected.min(rows.len().saturating_sub(1));
        self.inline_view_state = None;
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Question,
            filtered: (0..rows.len()).collect(),
            entries: rows,
            selected,
            column: 0,
            filter: String::new(),
            preview: false,
        });
        self.set_status_notice(PICKER_HINT);
    }

    /// Show an agent question. A newer question replaces an unanswered one,
    /// which the server has already stopped waiting for.
    pub(crate) fn open_question_prompt(
        &mut self,
        request_id: String,
        question: String,
        options: Vec<UserQuestionOption>,
        allow_custom: bool,
    ) {
        if options.is_empty() {
            return;
        }
        let stashed_input = self
            .question_prompt
            .active
            .take()
            .and_then(|previous| previous.stashed_input);
        if let Some((input, cursor)) = stashed_input {
            self.input = input;
            self.cursor_pos = cursor;
        }
        self.push_display_message(DisplayMessage::system(format!("❓ {question}")));
        self.question_prompt.active = Some(ActiveQuestion {
            request_id,
            question,
            options,
            allow_custom,
            stashed_input: None,
            typing: false,
        });
        self.show_question_picker(0);
    }

    fn finish_question(&mut self, answer: UserQuestionAnswer) {
        let Some(question) = self.question_prompt.active.take() else {
            return;
        };
        if self.question_picker_open() {
            self.inline_interactive_state = None;
        }
        if question.typing {
            self.input.clear();
            self.cursor_pos = 0;
        }
        if let Some((input, cursor)) = question.stashed_input {
            self.input = input;
            self.cursor_pos = cursor;
        }
        let echo = match &answer {
            UserQuestionAnswer::Choice { label, .. } => format!("→ {label}"),
            UserQuestionAnswer::Custom { text } => format!("→ {text}"),
            UserQuestionAnswer::Dismissed => "→ (dismissed)".to_string(),
        };
        self.push_display_message(DisplayMessage::system(echo));
        self.set_status_notice(match answer {
            UserQuestionAnswer::Dismissed => "Question dismissed",
            _ => "Answer sent",
        });
        self.question_prompt.pending_reply = Some((question.request_id, answer));
    }

    /// Leave the picker and type a free-text answer in the composer, keeping
    /// any draft aside. `first` seeds the answer with the key that started it.
    fn start_question_typing(&mut self, first: Option<char>) {
        let Some(question) = self.question_prompt.active.as_mut() else {
            return;
        };
        if !question.allow_custom {
            return;
        }
        if question.stashed_input.is_none() {
            question.stashed_input = Some((std::mem::take(&mut self.input), self.cursor_pos));
        }
        question.typing = true;
        self.inline_interactive_state = None;
        self.input = first.map(String::from).unwrap_or_default();
        self.cursor_pos = self.input.len();
        self.set_status_notice(TYPING_HINT);
    }

    /// Keys for an open question picker. Returns true when handled.
    pub(crate) fn handle_question_picker_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if !self.question_picker_open() {
            return false;
        }
        let Some(picker) = self.inline_interactive_state.as_mut() else {
            return false;
        };
        let rows = picker.filtered.len();
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        match code {
            KeyCode::Up | KeyCode::BackTab => {
                picker.selected = picker
                    .selected
                    .checked_sub(1)
                    .unwrap_or(rows.saturating_sub(1));
            }
            KeyCode::Down | KeyCode::Tab => {
                picker.selected = if picker.selected + 1 >= rows {
                    0
                } else {
                    picker.selected + 1
                };
            }
            KeyCode::Char('p') if ctrl => {
                picker.selected = picker.selected.saturating_sub(1);
            }
            KeyCode::Char('n') if ctrl => {
                picker.selected = (picker.selected + 1).min(rows.saturating_sub(1));
            }
            KeyCode::Home | KeyCode::PageUp => picker.selected = 0,
            KeyCode::End | KeyCode::PageDown => picker.selected = rows.saturating_sub(1),
            KeyCode::Char(c @ '1'..='9') if !ctrl => {
                let index = (c as usize) - ('1' as usize);
                if index < rows {
                    picker.selected = index;
                }
            }
            KeyCode::Enter => {
                let action = picker
                    .filtered
                    .get(picker.selected)
                    .and_then(|i| picker.entries.get(*i))
                    .map(|entry| entry.action.clone());
                match action {
                    Some(PickerAction::QuestionAnswer {
                        index: Some(index), ..
                    }) => {
                        let label = self
                            .question_prompt
                            .active
                            .as_ref()
                            .and_then(|q| q.options.get(index))
                            .map(|option| option.label.clone())
                            .unwrap_or_default();
                        self.finish_question(UserQuestionAnswer::Choice { index, label });
                    }
                    Some(PickerAction::QuestionAnswer { index: None, .. }) => {
                        self.start_question_typing(None);
                    }
                    _ => {}
                }
            }
            KeyCode::Esc => self.finish_question(UserQuestionAnswer::Dismissed),
            KeyCode::Char('c' | 'd') if ctrl => self.finish_question(UserQuestionAnswer::Dismissed),
            KeyCode::Char(c) if !ctrl && !c.is_control() => {
                self.start_question_typing(Some(c));
            }
            _ => {}
        }
        true
    }

    /// Enter and Esc while typing a free-text answer. Other keys edit the
    /// composer as usual. Returns true when handled.
    pub(crate) fn handle_question_typing_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        let typing = self
            .question_prompt
            .active
            .as_ref()
            .is_some_and(|question| question.typing);
        if !typing {
            return false;
        }
        match code {
            KeyCode::Enter if !modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) => {
                let text = super::input::expand_paste_placeholders(self, &self.input)
                    .trim()
                    .to_string();
                if text.is_empty() {
                    self.set_status_notice(TYPING_HINT);
                } else {
                    self.finish_question(UserQuestionAnswer::Custom { text });
                }
                true
            }
            KeyCode::Esc => {
                let custom_row = self
                    .question_prompt
                    .active
                    .as_mut()
                    .map(|question| {
                        question.typing = false;
                        question.options.len()
                    })
                    .unwrap_or(0);
                self.input.clear();
                self.cursor_pos = 0;
                self.show_question_picker(custom_row);
                true
            }
            _ => false,
        }
    }

    /// The turn that asked has ended, so its question can no longer be answered.
    pub(crate) fn close_stale_question(&mut self) {
        let Some(question) = self.question_prompt.active.take() else {
            return;
        };
        if self.question_picker_open() {
            self.inline_interactive_state = None;
        }
        if question.typing {
            self.input.clear();
            self.cursor_pos = 0;
        }
        if let Some((input, cursor)) = question.stashed_input {
            self.input = input;
            self.cursor_pos = cursor;
        }
    }

    /// Question text for the current prompt, used by tests and renderers.
    #[cfg(test)]
    pub(crate) fn active_question_text(&self) -> Option<&str> {
        self.question_prompt
            .active
            .as_ref()
            .map(|question| question.question.as_str())
    }
}

#[cfg(test)]
#[path = "question_prompt_tests.rs"]
mod tests;
