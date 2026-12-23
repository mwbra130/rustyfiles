//! The login an FTP server wants before it lists a folder (issues 2149, 4785), asked in the app's own dialog: the password, and the
//! user name when the address has none. Answered, the folder is listed again.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rf_ui::input::{InputEvent, InputState};
use rf_ui::v_flex;
use gpui::*;
use rf_win::ftp::Question;

use crate::folder_view::FolderView;
use crate::prompt::{Body, Button, Kind, text_box};
use crate::t;
use crate::theme::Palette;

/// The dialog's fields, in Tab's order: the user name (when it is asked for) and the password.
struct Form {
    fields: Vec<Entity<InputState>>,
    _subs: Vec<Subscription>,
}

impl Form {
    fn new(with_name: bool, submit: Rc<dyn Fn(&mut Window, &mut App)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut fields = Vec::new();
        if with_name {
            fields.push(cx.new(|cx| InputState::new(window, cx).placeholder(t!("Kullanıcı adı"))));
        }
        fields.push(cx.new(|cx| InputState::new(window, cx).placeholder(t!("Parola")).masked(true)));
        let subs = fields
            .iter()
            .map(|i| {
                let submit = submit.clone();
                cx.subscribe_in(i, window, move |this: &mut Form, input, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        // Enter in the name goes on to the password, in the password it signs in
                        match this.fields.iter().position(|f| f == input).and_then(|at| this.fields.get(at + 1)) {
                            Some(next) => next.update(cx, |s, cx| s.focus(window, cx)),
                            None => submit(window, cx),
                        }
                    }
                })
            })
            .collect();
        Self { fields, _subs: subs }
    }

    fn at(&self, window: &Window, cx: &App) -> Option<usize> {
        self.fields.iter().position(|i| i.read(cx).focus_handle(cx).is_focused(window))
    }

    fn enter(&self, first: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = if first { self.fields.first() } else { self.fields.last() } {
            i.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    /// Tab (`step` 1) and Shift+Tab (-1): the other field, or on to the dialog's buttons.
    fn tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        match self.at(window, cx).and_then(|i| i.checked_add_signed(step)).and_then(|i| self.fields.get(i)) {
            Some(i) => i.update(cx, |s, cx| s.focus(window, cx)),
            None => cx.propagate(),
        }
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let (at, last) = (self.at(window, cx), self.fields.len() - 1);
        v_flex()
            .id("ftp-login")
            .gap_2()
            .on_action(cx.listener(|this, _: &crate::actions::DialogNext, window, cx| this.tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::DialogPrev, window, cx| this.tab(-1, window, cx)))
            .children(self.fields.iter().enumerate().map(|(i, f)| text_box(f, i == last, None, if at == Some(i) { p.accent } else { p.border }, &p)))
    }
}

pub fn ask(q: Question, view: WeakEntity<FolderView>, window: &mut Window, cx: &mut App) {
    let title = match &q.user {
        Some(user) => format!("{} — {user}@{}", t!("Parola"), q.server),
        None => t!("Sign in to {server}").replace("{server}", &q.server),
    };
    let msg = match q.refused.as_deref() {
        // (with the server's words: some answer so when they are full, and then no password helps)
        Some(answer) if !answer.is_empty() => format!("{}\n{answer}", t!("The server did not accept this sign-in. Try again.")),
        Some(_) => t!("The server did not accept this sign-in. Try again.").to_string(),
        None => t!("The server asks for a sign-in. It is kept until rustyfiles closes and is not saved.").to_string(),
    };
    let form: Rc<RefCell<Option<Entity<Form>>>> = Rc::default();
    let (made, with_name) = (form.clone(), q.user.is_none());
    let body: crate::prompt::MakeBody = Box::new(move |submit, window, cx| {
        let view = cx.new(|cx| Form::new(with_name, submit, window, cx));
        *made.borrow_mut() = Some(view.clone());
        let (keys, enter) = (view.clone(), view.clone());
        Body {
            view: view.into(),
            has_keys: Rc::new(move |window: &Window, cx: &App| keys.read(cx).at(window, cx).is_some()),
            enter: Rc::new(move |first: bool, window: &mut Window, cx: &mut App| enter.update(cx, |f, cx| f.enter(first, window, cx))),
        }
    });
    // (put away without a login, by Cancel or Escape, the dialog drops `tx` with its buttons, as SFTP's does)
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let tx = Cell::new(Some(tx));
    let on_ok = view.clone();
    let ok = Button::new(t!("Tamam"), Kind::Primary, move |_, _, cx| {
        let typed: Vec<String> = form.borrow().iter().flat_map(|f| f.read(cx).fields.iter().map(|i| i.read(cx).value().to_string()).collect::<Vec<_>>()).collect();
        // (an empty password is let through: there are servers with none)
        let (user, password) = match (&q.user, typed.as_slice()) {
            (Some(user), [password]) => (user.clone(), password.clone()),
            (None, [user, password]) if !user.trim().is_empty() => (user.trim().to_string(), password.clone()),
            _ => return Err(t!("Enter a user name.").to_string()),
        };
        if let Some(tx) = tx.take() {
            let _ = tx.send(());
        }
        rf_win::ftp::set_login(&q.url, user, password);
        let _ = on_ok.update(cx, |v, cx| v.refresh(cx));
        Ok(())
    });
    crate::prompt::show_form(title, Some(msg), body, vec![ok, Button::cancel()], window, cx);
    cx.spawn(async move |cx| {
        if rx.await.is_err() {
            crate::sftp_ask::cancelled(&view, cx);
        }
    })
    .detach();
}
