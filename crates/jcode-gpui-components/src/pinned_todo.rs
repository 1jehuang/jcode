//! The same compact plan and expanded checklist for desktop and touch. Only
//! borrow the fields we paint: the two clients can update their SDKs separately.
use gpui::{AnyElement, Div, FontWeight, Hsla, Pixels, div, prelude::*, px, rgb};

#[derive(Clone, Copy, Default)]
pub struct Task<'a> {
    pub text: &'a str,
    /// Canonical todo status from the host's SDK.
    pub status: &'a str,
    pub phase: Option<u32>,
    pub lane: Option<&'a str>,
    pub owner: Option<&'a str>,
    pub auth: Option<&'a str>,
    pub waiting: bool,
    pub waiting_reason: Option<&'a str>,
    pub blocked_by: &'a [String],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Done,
    Cancelled,
    Active,
    SelfActive,
    Open,
    Blocked,
    Auth,
}

fn clean(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

// GPUI treats hard breaks as distinct paragraphs even when wrapping is off.
fn compact_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(['\r', '\n']) {
        text.split_whitespace().collect::<Vec<_>>().join(" ").into()
    } else {
        text.into()
    }
}

impl Task<'_> {
    fn mark(&self) -> Mark {
        match self.status {
            "completed" => Mark::Done,
            "cancelled" => Mark::Cancelled,
            _ if clean(self.auth).is_some() => Mark::Auth,
            _ if self.waiting || !self.blocked_by.is_empty() => Mark::Blocked,
            "in_progress" if self.owner == Some("@self") => Mark::SelfActive,
            "in_progress" => Mark::Active,
            _ => Mark::Open,
        }
    }

    fn finished(&self) -> bool {
        matches!(self.mark(), Mark::Done | Mark::Cancelled)
    }

    fn note(&self) -> Option<String> {
        match self.mark() {
            Mark::Auth => clean(self.auth).map(str::to_owned),
            Mark::Blocked => clean(self.waiting_reason)
                .filter(|_| self.waiting)
                .map(str::to_owned)
                .or_else(|| {
                    (!self.blocked_by.is_empty())
                        .then(|| format!("after {}", self.blocked_by.join(", ")))
                }),
            _ => None,
        }
    }
}

fn focus(tasks: &[Task<'_>]) -> Option<usize> {
    tasks
        .iter()
        .position(|t| matches!(t.mark(), Mark::Active | Mark::SelfActive))
        .or_else(|| tasks.iter().position(|t| !t.finished()))
}

#[derive(Default)]
struct Phase<'a> {
    number: Option<u32>,
    lanes: Vec<Lane<'a>>,
}

struct Lane<'a> {
    name: Option<&'a str>,
    items: Vec<usize>,
}

impl Phase<'_> {
    fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.lanes
            .iter()
            .flat_map(|lane| lane.items.iter().copied())
    }
}

/// Preserve the server's order of first appearance, not numeric phase order.
/// Older, unphased lists get a single strip without a synthetic phase number.
fn phases<'a>(tasks: &[Task<'a>]) -> Vec<Phase<'a>> {
    let mut phases = Vec::<Phase>::new();
    for (index, task) in tasks.iter().enumerate() {
        let phase = match phases.iter().position(|p| p.number == task.phase) {
            Some(i) => &mut phases[i],
            None => phases.push_mut(Phase {
                number: task.phase,
                ..Default::default()
            }),
        };
        let name = clean(task.lane);
        match phase.lanes.iter_mut().find(|lane| lane.name == name) {
            Some(lane) => lane.items.push(index),
            None => phase.lanes.push(Lane {
                name,
                items: vec![index],
            }),
        }
    }
    phases
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Progress {
    done: usize,
    total: usize,
}

impl Progress {
    fn with_totals(self, totals: Option<(usize, usize)>) -> (Self, bool) {
        if let Some((done, total)) = totals
            && total > self.total
            && done >= self.done
            && done <= total
            && total - done >= self.total - self.done
        {
            return (Self { done, total }, true);
        }
        (self, false)
    }

    fn count<'a>(items: impl Iterator<Item = &'a Task<'a>>) -> Self {
        let mut progress = Self::default();
        for item in items {
            match item.mark() {
                Mark::Cancelled => continue,
                Mark::Done => progress.done += 1,
                _ => {}
            }
            progress.total += 1;
        }
        progress
    }
    fn label(&self) -> String {
        if self.total == 0 {
            "cancelled".into()
        } else if self.total == self.done {
            "✓ done".into()
        } else {
            format!("{}/{}", self.done, self.total)
        }
    }
}

/// Optional host hooks. Text selection and hover tips belong to the
/// host, not to the layout or to a second copy of the card.
pub trait Decorations {
    fn text(&self, _key: String, text: &str) -> AnyElement {
        text.to_owned().into_any_element()
    }
    fn marker(&self, _index: usize, mark: Div) -> AnyElement {
        mark.into_any_element()
    }
    /// Match host chrome using validated whole-plan counts, not the visible
    /// window or an individual phase. Leave task status markers independent.
    fn progress_color(&self, _done: usize, _total: usize) -> Option<Hsla> {
        None
    }
}
impl Decorations for () {}

pub struct PinnedTodo<'a> {
    pub title: Option<&'a str>,
    pub intention: Option<&'a str>,
    pub understanding: Option<&'a str>,
    pub tasks: &'a [Task<'a>],
    pub expanded: bool,
    pub dark: bool,
    pub font_size: fn(f32) -> Pixels,
}

impl PinnedTodo<'_> {
    fn color(&self, dark: u32, light: u32) -> Hsla {
        rgb(if self.dark { dark } else { light }).into()
    }
    fn meta(&self) -> Hsla {
        self.color(0x9ba5b4, 0x555963)
    }
    fn done(&self) -> Hsla {
        self.color(0x67bc70, 0x26733c)
    }
    fn active(&self) -> Hsla {
        self.color(0x79aaff, 0x235bb2)
    }
    fn warning(&self) -> Hsla {
        self.color(0xefb565, 0x84510b)
    }
    fn purple(&self) -> Hsla {
        self.color(0xc4a8ee, 0x694293)
    }
    fn error(&self) -> Hsla {
        self.color(0xe4878f, 0xa43641)
    }
    fn label(&self, size: f32, color: Hsla) -> Div {
        div().text_size((self.font_size)(size)).text_color(color)
    }
    fn symbol(&self, mark: Mark, row: bool) -> Div {
        let (glyph, color) = match mark {
            Mark::Done => (if row { "✓" } else { "●" }, self.done()),
            Mark::Cancelled => ("×", self.error()),
            Mark::Active => ("●", self.active()),
            Mark::SelfActive => ("●", self.color(0xffc864, 0x915900)),
            Mark::Auth => ("✋", self.warning()),
            Mark::Blocked => ("⊘", self.warning()),
            Mark::Open => ("○", self.color(0x8993a3, 0x666978)),
        };
        self.label(if row { 13. } else { 11. }, color)
            .flex_none()
            .child(glyph)
    }
    fn dots(&self, indices: impl Iterator<Item = usize>) -> Div {
        div()
            .min_w_0()
            .flex()
            .items_center()
            .flex_wrap()
            .children(indices.map(|i| self.symbol(self.tasks[i].mark(), false)))
    }
    fn intention_text(&self) -> Option<&str> {
        clean(self.intention)
            .or_else(|| clean(self.title))
            .or_else(|| {
                // Completed desktop plans can have only a lane name, no plan metadata.
                let lane = clean(self.tasks.first()?.lane)?;
                self.tasks
                    .iter()
                    .all(|t| t.finished() && clean(t.lane) == Some(lane))
                    .then_some(lane)
            })
    }
    fn intent_color(&self) -> Hsla {
        let gray = self.color(0xb9bfc9, 0x464c56);
        let tint = match clean(self.understanding) {
            Some("clear") => self.done(),
            Some("partial") => self.warning(),
            Some("uncertain") => self.error(),
            _ => return gray,
        };
        gray.blend(tint.opacity(0.22))
    }

    fn intent(&self, decorations: &impl Decorations) -> Option<Div> {
        let text = self.intention_text()?;
        let text = if self.expanded {
            text.into()
        } else {
            compact_text(text)
        };
        let line = (self.font_size)(17.);
        Some(
            self.label(13., self.intent_color())
                .debug_selector(|| "pinned-todo-intention".into())
                .font_weight(FontWeight::MEDIUM)
                .line_height(line)
                .w_full()
                .min_w_0()
                .when(!self.expanded, |d| {
                    d.line_clamp(2).text_ellipsis().max_h(line * 2.)
                })
                .child(decorations.text("intention".into(), &text)),
        )
    }

    // Keep the overview one line even with hundreds of tasks. Each segment
    // shows a phase's completion, falling back to the overall ratio for long plans.
    fn rail(&self, phases: &[Phase<'_>], progress: &Progress, ink: Option<Hsla>) -> Div {
        // The tinted track is visible even at zero, without inventing a fill.
        let track = ink.map_or_else(|| self.meta().opacity(0.24), |c| c.opacity(0.32));
        let fill = ink.unwrap_or_else(|| self.done());
        let segment = |p: &Progress| {
            div()
                .flex_1()
                .min_w_0()
                .h(px(4.))
                .rounded_full()
                .bg(track)
                .when(p.done > 0, |d| {
                    d.child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(fill)
                            .w(gpui::relative(p.done as f32 / p.total as f32)),
                    )
                })
        };
        let rail = div()
            .debug_selector(|| "pinned-todo-rail".into())
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap(px(3.));
        if phases.len() <= 1 || phases.len() > 8 {
            rail.child(segment(progress))
        } else {
            rail.children(
                phases.iter().map(|phase| {
                    segment(&Progress::count(phase.indices().map(|i| &self.tasks[i])))
                }),
            )
        }
    }

    fn summary(&self, decorations: &impl Decorations) -> Option<Div> {
        // A sign-in request takes priority over work that can proceed unattended.
        let index = self
            .tasks
            .iter()
            .position(|t| t.mark() == Mark::Auth)
            .or_else(|| focus(self.tasks))?;
        let task = &self.tasks[index];
        let mark = task.mark();
        let note = task.note();
        let text = compact_text(note.as_deref().unwrap_or(task.text));
        let color = if note.is_some() {
            self.warning()
        } else {
            self.meta()
        };
        Some(
            div()
                .debug_selector(|| "todo-card-body".into())
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(decorations.marker(index, self.symbol(mark, false)))
                .child(
                    self.label(12., color)
                        .debug_selector(move || {
                            if mark == Mark::Auth {
                                "pinned-todo-blocker".into()
                            } else {
                                "todo-row-content".into()
                            }
                        })
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(decorations.text(format!("summary-{index}"), &text)),
                ),
        )
    }

    fn row(&self, index: usize, key: String, decorations: &impl Decorations) -> Div {
        let task = &self.tasks[index];
        let mark = task.mark();
        let color = match mark {
            Mark::Done | Mark::Cancelled => self.meta(),
            _ => self.color(0xb5c8e2, 0x303d50),
        };
        div()
            .debug_selector(|| "todo-row".into())
            .w_full()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(decorations.marker(index, self.symbol(mark, true).w((self.font_size)(14.))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        self.label(13., color)
                            .debug_selector(|| "todo-row-content".into())
                            .when(mark == Mark::Cancelled, |d| d.line_through())
                            .child(decorations.text(key, task.text)),
                    )
                    .when_some(task.note(), |d, note| {
                        d.child(self.label(11., self.warning()).child(note))
                    }),
            )
    }

    /// Height-constrained hosts can keep both the request and the authoritative
    /// count visible when a keyboard leaves no space for the full summary.
    pub fn render_inline(&self, totals: Option<(usize, usize)>) -> Div {
        self.render_inline_with(&(), totals)
    }

    pub fn render_inline_with(
        &self,
        decorations: &impl Decorations,
        totals: Option<(usize, usize)>,
    ) -> Div {
        let (progress, _) = Progress::count(self.tasks.iter()).with_totals(totals);
        let ink = decorations.progress_color(progress.done, progress.total);
        let text = self
            .intention_text()
            .or_else(|| focus(self.tasks).map(|i| self.tasks[i].text))
            .unwrap_or("Tasks");
        div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                self.label(12., self.intent_color())
                    .debug_selector(|| "pinned-todo-intention".into())
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(compact_text(text).into_owned()),
            )
            .child(
                self.label(11., ink.unwrap_or_else(|| self.meta()))
                    .debug_selector(|| "pinned-todo-count".into())
                    .flex_none()
                    .child(progress.label()),
            )
            .child(
                self.label(11., self.meta())
                    .debug_selector(|| "pinned-todo-chevron".into())
                    .flex_none()
                    .child("▾"),
            )
    }

    /// Returns plain content so each host can attach its own hit target, frame,
    /// height budget and scroll id. Swipe previews can remain entirely inert.
    pub fn render(&self, decorations: &impl Decorations) -> Div {
        self.render_with_progress(decorations, None)
    }

    /// `totals` is the whole plan's (completed, non-cancelled) count when
    /// the host received only a window of real tasks. Never infer phase totals
    /// from a window, even if its phase numbers happen to look sequential.
    pub fn render_with_progress(
        &self,
        decorations: &impl Decorations,
        totals: Option<(usize, usize)>,
    ) -> Div {
        let (progress, windowed) = Progress::count(self.tasks.iter()).with_totals(totals);
        let ink = decorations.progress_color(progress.done, progress.total);
        // Full SDK lists may have thousands of lanes. Collapsed cards only
        // need the first open phase, the overall rail and a single focus row.
        let large = self.tasks.len() > 200;
        let phases = if !self.expanded && (large || windowed) {
            Vec::new()
        } else {
            phases(self.tasks)
        };
        let current = phases
            .iter()
            .position(|p| p.indices().any(|i| !self.tasks[i].finished()));
        let phase_color = |n: usize| {
            if current == Some(n) {
                self.active()
            } else if phases[n].indices().all(|i| self.tasks[i].finished()) {
                self.done()
            } else {
                self.meta()
            }
        };
        let phase_number = if large || windowed {
            self.tasks
                .iter()
                .find(|t| !t.finished())
                .and_then(|t| t.phase)
        } else {
            current.and_then(|n| phases[n].number)
        };
        let header = div()
            .debug_selector(|| "pinned-todo-progress".into())
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .when_some(phase_number, |d, number| {
                let sequential = phases
                    .iter()
                    .enumerate()
                    .all(|(i, p)| p.number == Some(i as u32 + 1));
                let label = if !windowed && !large && sequential && phases.len() > 1 {
                    format!("Phase {number}/{}", phases.len())
                } else {
                    format!("Phase {number}")
                };
                d.child(
                    self.label(12., ink.unwrap_or_else(|| self.active()))
                        .debug_selector(|| "pinned-todo-current".into())
                        .min_w_0()
                        .truncate()
                        .child(label),
                )
            })
            .child(self.rail(
                if windowed || large { &[] } else { &phases },
                &progress,
                ink,
            ))
            .child(
                self.label(
                    12.,
                    ink.unwrap_or_else(|| {
                        if progress.done == progress.total && progress.total > 0 {
                            self.done()
                        } else {
                            self.meta()
                        }
                    }),
                )
                .debug_selector(|| "pinned-todo-count".into())
                .flex_none()
                .child(if (windowed || large) && progress.total > 0 {
                    format!("{}/{}", progress.done, progress.total)
                } else {
                    progress.label()
                }),
            )
            .child(
                self.label(12., self.meta())
                    .debug_selector(|| "pinned-todo-chevron".into())
                    .flex_none()
                    .child(if self.expanded { "▴" } else { "▾" }),
            );
        let card = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(self.intent(decorations))
            .child(header);
        if !self.expanded {
            return card.children(self.summary(decorations));
        }
        let mut body = div()
            .debug_selector(|| "todo-card-body".into())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .when(windowed, |d| {
                let kind = if progress.done == progress.total {
                    "Completed"
                } else {
                    "Active"
                };
                d.child(
                    self.label(11., self.meta())
                        .debug_selector(|| "pinned-todo-window".into())
                        .child(format!("{kind} window · {} items shown", self.tasks.len())),
                )
            });
        let mut group = 0;
        for (n, phase) in phases.iter().enumerate() {
            if let Some(number) = phase.number {
                let color = phase_color(n);
                body = body.child(
                    div()
                        .debug_selector(|| format!("pinned-todo-phase-{number}"))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .pt(px(4.))
                        .child(
                            self.label(12., color)
                                .font_weight(FontWeight::BOLD)
                                .child(format!("Phase {number}")),
                        )
                        .when(!windowed, |d| {
                            let p = Progress::count(phase.indices().map(|i| &self.tasks[i]));
                            d.child(self.label(11., color).child(p.label()))
                        })
                        .when(current == Some(n), |d| {
                            d.child(self.label(10., color).child("current"))
                        }),
                );
            }
            let named = phase.lanes.iter().any(|l| l.name.is_some());
            for lane in &phase.lanes {
                let id = group;
                group += 1;
                if named {
                    let owner = lane
                        .items
                        .iter()
                        .find_map(|&i| clean(self.tasks[i].owner).filter(|s| *s != "@self"));
                    body =
                        body.child(
                            div()
                                .debug_selector(|| "pinned-todo-lane".into())
                                .flex()
                                .min_w_0()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(
                                    self.label(12., self.purple())
                                        .min_w_0()
                                        .max_w_full()
                                        .font_weight(FontWeight::BOLD)
                                        .child(decorations.text(
                                            format!("group-{id}"),
                                            lane.name.unwrap_or("other"),
                                        )),
                                )
                                .when_some(owner, |d, name| {
                                    d.child(
                                        self.label(10., self.meta())
                                            .min_w_0()
                                            .max_w_full()
                                            .truncate()
                                            .rounded_full()
                                            .px(px(5.))
                                            .bg(self.meta().opacity(0.12))
                                            .child(name.to_owned()),
                                    )
                                })
                                .when(!large && lane.items.len() <= 16, |d| {
                                    d.child(self.dots(lane.items.iter().copied()))
                                }),
                        );
                }
                for (row, &i) in lane.items.iter().enumerate() {
                    body = body.child(self.row(i, format!("task-{id}-{row}"), decorations));
                }
            }
        }
        card.child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_decoration_uses_whole_plan_not_individual_phase_or_window() {
        #[derive(Default)]
        struct Probe(std::cell::Cell<Option<(usize, usize)>>);
        impl Decorations for Probe {
            fn progress_color(&self, done: usize, total: usize) -> Option<Hsla> {
                assert!(self.0.replace(Some((done, total))).is_none());
                Some(rgb(0xe3b96f).into())
            }
        }
        let probe = Probe::default();
        let tasks = [
            Task {
                phase: Some(1),
                status: "completed",
                ..Task::default()
            },
            Task {
                phase: Some(2),
                status: "in_progress",
                ..Task::default()
            },
            Task {
                phase: Some(3),
                status: "cancelled",
                ..Task::default()
            },
        ];
        let mut card = PinnedTodo {
            title: None,
            intention: None,
            understanding: None,
            tasks: &tasks,
            expanded: false,
            dark: true,
            font_size: px,
        };
        assert_eq!(().progress_color(1, 2), None);
        for (totals, expected) in [(None, (1, 2)), (Some((80, 90)), (80, 90))] {
            for expanded in [false, true] {
                card.expanded = expanded;
                let _ = card.render_with_progress(&probe, totals);
                assert_eq!(probe.0.take(), Some(expected));
            }
            let _ = card.render_inline_with(&probe, totals);
            assert_eq!(probe.0.take(), Some(expected));
        }
    }

    #[test]
    fn projected_window_and_full_sdk_plan_share_the_same_progress() {
        let mut tasks = vec![Task::default(); 5027];
        for task in &mut tasks[..5005] {
            task.status = "completed";
        }
        let (full, windowed) = Progress::count(tasks.iter()).with_totals(None);
        assert!(!windowed);
        assert_eq!(full.label(), "5005/5027");
        let visible = || Progress::count(tasks[5005..].iter());
        let (projected, windowed) = visible().with_totals(Some((5005, 5027)));
        assert!(windowed);
        assert_eq!(projected, full);
        for totals in [(0, 22), (20, 19), (5006, 5027)] {
            assert_eq!(visible().with_totals(Some(totals)), (visible(), false));
        }
    }

    #[test]
    fn clarity_is_a_muted_tint_not_a_standalone_label() {
        for dark in [false, true] {
            let mut card = PinnedTodo {
                title: None,
                intention: None,
                understanding: None,
                tasks: &[],
                expanded: false,
                dark,
                font_size: px,
            };
            let neutral = card.intent_color();
            for state in ["clear", "partial", "uncertain"] {
                card.understanding = Some(state);
                assert!(card.intent(&()).is_none());
                let color = card.intent_color();
                assert_ne!(color, neutral);
                assert!(color.s < 0.25 && color.a == 1.);
                assert!(if dark { color.l > 0.65 } else { color.l < 0.4 });
            }
            card.understanding = Some("unknown");
            assert_eq!(card.intent_color(), neutral);
        }
    }

    #[test]
    fn intention_precedes_title_and_only_finished_single_lane_lists_fall_back_to_lane() {
        let task = Task {
            status: "completed",
            lane: Some("Design"),
            ..Task::default()
        };
        let mut card = PinnedTodo {
            title: Some("Title"),
            intention: Some(" Actual intent "),
            understanding: None,
            tasks: &[task],
            expanded: false,
            dark: true,
            font_size: px,
        };
        assert_eq!(card.intention_text(), Some("Actual intent"));
        card.intention = Some("  ");
        assert_eq!(card.intention_text(), Some("Title"));
        card.title = None;
        assert_eq!(card.intention_text(), Some("Design"));
        let mixed = [
            task,
            Task {
                lane: Some("Review"),
                ..task
            },
        ];
        card.tasks = &mixed;
        assert_eq!(card.intention_text(), None);
        let open = [Task {
            status: "pending",
            ..task
        }];
        card.tasks = &open;
        assert_eq!(card.intention_text(), None);
    }

    #[test]
    fn only_live_waits_override_prerequisites() {
        let dependencies = ["check".to_owned()];
        let mut task = Task {
            status: "pending",
            waiting: true,
            waiting_reason: Some("Building"),
            blocked_by: &dependencies,
            ..Task::default()
        };
        assert_eq!(task.note().as_deref(), Some("Building"));
        task.waiting = false;
        assert_eq!(task.note().as_deref(), Some("after check"));
        task.status = "cancelled";
        assert_eq!(task.note(), None);
    }

    #[test]
    fn lanes_stay_with_their_first_seen_phase_and_every_task_appears_once() {
        let task = |phase, lane| Task {
            phase,
            lane,
            ..Task::default()
        };
        let board = phases(&[
            task(Some(3), Some("review")),
            task(Some(1), Some("review")),
            task(Some(3), Some("build")),
            task(Some(3), Some(" review ")),
            task(None, None),
            task(None, Some(" ")),
        ]);
        assert_eq!(
            board.iter().map(|p| p.number).collect::<Vec<_>>(),
            [Some(3), Some(1), None]
        );
        assert_eq!(board[0].lanes.len(), 2);
        assert_eq!(
            board.iter().flat_map(Phase::indices).collect::<Vec<_>>(),
            [0, 3, 2, 1, 4, 5]
        );
    }

    #[test]
    fn focus_skips_blocked_work_and_finished_items_drop_stale_notes() {
        let mut tasks = [
            Task {
                status: "in_progress",
                auth: Some("Login"),
                ..Task::default()
            },
            Task {
                status: "cancelled",
                ..Task::default()
            },
            Task {
                status: "in_progress",
                owner: Some("@self"),
                ..Task::default()
            },
        ];
        assert_eq!(focus(&tasks), Some(2));
        assert_eq!(tasks[0].note().as_deref(), Some("Login"));
        tasks[2].status = "completed";
        assert_eq!(Progress::count(tasks.iter()).label(), "1/2");
        assert_eq!(focus(&tasks), Some(0));
        tasks[0].status = "completed";
        assert_eq!(tasks[0].note(), None);
        assert_eq!(focus(&tasks), None);
        assert_eq!(Progress::count(tasks.iter()).label(), "✓ done");
        assert_eq!(Progress::count(tasks[1..2].iter()).label(), "cancelled");
    }
}
