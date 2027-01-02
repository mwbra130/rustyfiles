//! Settings' card for the rows of the dock's app menu (a right click on an icon): one chip for each row, lit while the menu shows it; a
//! click hides the row or brings it back. The names and the rule for the list are `rf_win::dock::appmenu` (`Hideable`,
//! `with_hidden`, tested there); this file only draws them and writes `dock_app_menu_hidden`.
//!
//! WHY: the menu grew to a dozen rows (as administrator, the folder, two pins, properties, a row per monitor, fit, close, end task),
//! and most people use two or three of them. Everything is shown until it is hidden here.
//!
//! A card of its own and not an entry of the Dock page for the reason `status_card.rs` gives: an entry is one control on one field,
//! and this is a list. The page puts it right under the menu's switch.

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::dock::appmenu::{self as model, Fixed, Hideable};

use super::app_menu::fixed_label;
use super::island_menu::Choice;
use crate::settings::{self, Settings};
use crate::settings_view::{card_body, note_choices, shell};
use crate::t;
use crate::theme::Palette;

fn title() -> &'static str {
    t!("Sağ tık menüsünde gösterilenler")
}

fn desc() -> &'static str {
    t!("İşaretli satırlar simgelerin sağ tık menüsünde görünür; gizlemek ya da geri getirmek için üzerine tıklayın. Bir uygulamaya uymayan satır zaten gösterilmez.")
}

/// What a chip says: the row's own text in the menu; both texts for a row that has two forms.
fn name(row: Hideable) -> String {
    let text = |f: Fixed| fixed_label(f, "").1;
    match row {
        Hideable::RunAsAdmin => text(Fixed::RunAsAdmin),
        Hideable::OpenLocation => text(Fixed::OpenLocation),
        Hideable::DockPin => format!("{} / {}", text(Fixed::Pin), text(Fixed::Unpin)),
        Hideable::StartPin => format!("{} / {}", text(Fixed::PinStart), text(Fixed::UnpinStart)),
        Hideable::Properties => text(Fixed::Properties),
        // (the menu's text has the monitor's number behind it)
        Hideable::Monitor => t!("Monitörde aç").to_string(),
        Hideable::Fit => text(Fixed::FitToScreen),
        Hideable::Close => text(Fixed::CloseWindow),
        Hideable::EndTask => text(Fixed::EndTask),
    }
}

pub(crate) fn card(p: &Palette, s: &Settings, live: bool) -> Div {
    let rows = Hideable::ALL.into_iter().map(|row| {
        let shown = !s.dock_app_menu_hidden.iter().any(|h| h == row.key());
        let click = move |s: &mut Settings| s.dock_app_menu_hidden = model::with_hidden(&s.dock_app_menu_hidden, row, shown);
        chip(p, format!("dock-menu-row-{}", row.key()), name(row), shown, live, click)
    });
    note_choices(Hideable::ALL.map(name));
    rows_card(p, title(), desc(), rows.collect(), live)
}

/// The same card for the menu of the dock's empty glass (discussion 8425): its rows are `island_menu::Choice`.
pub(crate) fn own_card(p: &Palette, s: &Settings, live: bool) -> Div {
    let rows = Choice::ALL.into_iter().map(|row| {
        let shown = !s.dock_menu_hidden.iter().any(|h| h == row.key());
        let click = move |s: &mut Settings| {
            s.dock_menu_hidden.retain(|h| h != row.key());
            if shown {
                s.dock_menu_hidden.push(row.key().into());
            }
        };
        chip(p, format!("dock-own-menu-row-{}", row.key()), row.name(), shown, live, click)
    });
    note_choices(Choice::ALL.map(Choice::name));
    rows_card(
        p,
        t!("Dock'un kendi menüsünde gösterilenler"),
        t!("İşaretli satırlar Dock'un boş yerine sağ tıklayınca açılan menüde görünür; gizlemek ya da geri getirmek için üzerine tıklayın. \"Dock ayarları\" hep kalır."),
        rows.collect(),
        live,
    )
}

fn chip(p: &Palette, id: String, name: String, shown: bool, live: bool, click: impl Fn(&mut Settings) + Clone + 'static) -> Stateful<Div> {
    let (accent, border, hover, pressed, secondary) = (p.accent, p.border, p.hover, p.pressed, p.text_secondary);
    rf_ui::a11y::checkbox(h_flex().id(SharedString::from(id)), name.clone(), shown)
        .h(px(28.))
        .px_2p5()
        .gap_1p5()
        .items_center()
        .rounded(crate::theme::RADIUS_SM)
        .border_1()
        .border_color(if shown { accent } else { border })
        .bg(hover)
        .text_sm()
        .when(!shown, |d| d.text_color(secondary))
        .child(Icon::new(if shown { L::Check } else { L::EyeOff }).size(icon::SM))
        .child(name)
        .when(live, |d| {
            d.cursor_pointer().hover(move |d| d.bg(pressed)).on_click(move |_, _, cx| settings::update(cx, click.clone()))
        })
}

fn rows_card(p: &Palette, title: &'static str, desc: &'static str, chips: Vec<Stateful<Div>>, live: bool) -> Div {
    let inner = v_flex()
        .child(card_body(p, L::ListChecks, title.into(), Some(desc.into()), None))
        .child(h_flex().pl(px(50.)).pr_4().pb_3().flex_wrap().gap_2().children(chips));
    shell(p).child(if live { inner } else { inner.opacity(0.55) })
}

#[cfg(test)]
mod tests {
    use super::{Hideable, desc, name, title};
    use crate::dock_page::while_turkish;

    #[test]
    fn the_card_has_its_texts_in_english_and_every_row_a_name_of_its_own() {
        while_turkish(|| {
            let has = |text: &str| crate::i18n_en::EN.iter().any(|(k, _)| *k == text);
            assert!(has(title()) && has(desc()));
            let names: std::collections::HashSet<String> = Hideable::ALL.into_iter().map(name).collect();
            assert_eq!(names.len(), Hideable::ALL.len(), "two rows read the same: {names:?}");
            assert_eq!(name(Hideable::DockPin), "Dock'a sabitle / Dock'tan kaldır");
            assert_eq!(name(Hideable::Monitor), "Monitörde aç");
        });
    }
}
