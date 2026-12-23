//! A provider question is local to its dialog, including the input's undo history.
use super::Question;
use crate::prompt::{self, Body, Button, Kind};
use crate::select_box::{Choice, select_box_fill};
use crate::theme::Palette;
use crate::t;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::v_flex;
use gpui::*;
use std::cell::RefCell;
use std::rc::Rc;

struct Field {
    question: Rc<Question>,
    input: Entity<InputState>,
    guide: bool,
    _sub: Subscription,
}

fn label(value: &str, help: &str) -> String {
    if help.is_empty() { value.to_string() } else { format!("{help} ({value})") }
}

impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let q = &self.question;
        let mut form = v_flex().gap_2().w_full();
        if q.retry {
            form = form.child(div().text_sm().text_color(p.danger).child(t!("Sağlayıcı yanıtı kabul etmedi. Tekrar deneyin.")));
        }
        if !q.help.is_empty() {
            form = form.child(div().id("hyperdrive-help").max_h(px(160.)).overflow_y_scroll()
                .text_sm().text_color(p.text_secondary).child(q.help.clone()));
        }
        if self.guide {
            form = form.child(div().id("hyperdrive-guide").cursor_pointer().text_sm().text_color(p.accent)
                .child(t!("rclone'un Google Drive kılavuzunu aç"))
                .on_click(|_, _, cx| {
                    cx.background_spawn(async {
                        let _ = rf_win::shell::open(std::path::Path::new("https://rclone.org/drive/#making-your-own-client-id"));
                    }).detach();
                }));
        }
        let name = if q.required { format!("{} *", q.name) } else { q.name.clone() };
        form = form.child(div().text_sm().child(name));
        if !q.examples.is_empty() && !q.masked {
            let input = self.input.clone();
            let value = input.read(cx).value().to_string();
            let examples = q.clone();
            let current = examples.examples.iter().find(|(v, _)| *v == value)
                .map(|(v, h)| label(v, h)).unwrap_or_else(|| t!("Seçenekler").into());
            form = form.child(select_box_fill("hyperdrive-options", &p, current, 32., move |_| {
                examples.examples.iter().map(|(v, h)| {
                    let input = input.clone();
                    let selected = *v == value;
                    let answer = v.clone();
                    Choice::new(label(v, h), selected, move |w, cx| {
                        input.update(cx, |s, cx| s.set_value(answer.clone(), w, cx));
                    })
                }).collect()
            }));
        }
        // Typing the value also gives a keyboard path to an exclusive choice.
        // The submit handler checks membership before answering rclone.
        form.child(prompt::text_box(&self.input, q.masked, None, p.accent, &p))
    }
}

pub(super) fn ask(
    question: Question, guide: bool,
    answer: impl Fn(String, &mut Window, &mut App) -> Result<(), String> + 'static,
    window: &mut Window, cx: &mut App,
) {
    let question = Rc::new(question);
    let field = question.clone();
    let made: Rc<RefCell<Option<Entity<InputState>>>> = Rc::default();
    let slot = made.clone();
    let body: prompt::MakeBody = Box::new(move |submit, window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).masked(field.masked).default_value(field.default.clone()));
        *slot.borrow_mut() = Some(input.clone());
        let view = cx.new(|cx| {
            let sub = cx.subscribe_in(&input, window, move |_: &mut Field, _, ev: &InputEvent, w, cx| {
                if let InputEvent::PressEnter { .. } = ev { submit(w, cx); }
                cx.notify();
            });
            Field { question: field, input: input.clone(), guide, _sub: sub }
        });
        let keys = input.clone();
        Body {
            view: view.into(),
            has_keys: Rc::new(move |w, cx| keys.read(cx).focus_handle(cx).is_focused(w)),
            enter: Rc::new(move |_, w, cx| w.focus(&input.read(cx).focus_handle(cx), cx)),
        }
    });
    let ok = Button::new(t!("Devam"), Kind::Primary, move |_, w, cx| {
        let Some(input) = made.borrow().clone() else { return Ok(()) };
        let value = input.read(cx).value().to_string();
        if !question.valid(&value) {
            return Err(if value.is_empty() { t!("Bu alan zorunludur.") } else { t!("Listeden bir değer seçin.") }.into());
        }
        answer(value, w, cx)
    });
    prompt::show_form(super::title(), None, body, vec![ok, Button::cancel()], window, cx);
}
