//! Settings -> Dock: card for the left and right side islands' overall size.
//!
//! Carries the "Side islands size" slider (50%-150% in 5% steps, matching `size_slider.rs`) with a compact "Same as Dock" switch
//! directly beneath it: when "Same as Dock" is on (default), the slider is frozen and non-interactive so the side islands follow the
//! main Dock size.

use std::rc::Rc;

use rf_ui::IconName as L;
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::dock::size_live as live;

use crate::settings::{self, Settings};
use crate::settings_view::{SliderSpec, button, card as setting_card, hg_focus, slider_dragged, slider_for, slider_frozen, switch};
use crate::t;
use crate::theme::Palette;

/// Slider ID (0..=4 are HyperGlass, 5 is `dock_size`).
const ID_SIDE_SIZE: usize = 6;

const MIN_PCT: u8 = (live::MIN / 10) as u8;
const MAX_PCT: u8 = (live::MAX / 10) as u8;
const STEP_PCT: u8 = (live::STEP / 10) as u8;

fn pct_to_pos(val: u8) -> u8 {
    let clamped = val.clamp(MIN_PCT, MAX_PCT);
    ((clamped - MIN_PCT) + STEP_PCT / 2) / STEP_PCT
}

fn pos_to_pct(pos: u8) -> u8 {
    (MIN_PCT + pos.saturating_mul(STEP_PCT)).min(MAX_PCT)
}

fn shown_pct(s: &Settings) -> u8 {
    if s.dock_side_same {
        ((u32::from(s.dock_size.permille()) + 5) / 10).clamp(u32::from(MIN_PCT), u32::from(MAX_PCT)) as u8
    } else {
        s.dock_side_size.clamp(MIN_PCT, MAX_PCT)
    }
}

fn desc() -> &'static str {
    t!("Sol ve sağ adaların boyutunu Dock'tan bağımsız olarak ayarlayın.")
}

/// Renders the "Side islands size" card on the Dock settings page (directly below `Dock size`).
pub(crate) fn card(p: &Palette, s: &Settings, cx: &mut App) -> AnyElement {
    let live_dock = s.dock_enabled;
    let slider_live = live_dock && !s.dock_side_same;
    let pct = shown_pct(s);
    let pos = pct_to_pos(pct);

    let track = if slider_live {
        let focus = hg_focus(cx, ID_SIDE_SIZE);
        let dragging = slider_dragged(cx, ID_SIDE_SIZE);
        let spec = SliderSpec {
            id: ID_SIDE_SIZE,
            max: live::POSITIONS,
            big: 4,
            get: Rc::new(|cx| pct_to_pos(cx.global::<Settings>().dock_side_size)),
            apply: Rc::new(|pos, cx| {
                let next = pos_to_pct(pos);
                if cx.global::<Settings>().dock_side_size != next {
                    settings::update_live(cx, move |s| s.dock_side_size = next);
                }
            }),
            release: Some(Rc::new(|cx| settings::update(cx, |_| {}))),
        };
        slider_for(spec, p, pos, focus, dragging)
    } else {
        slider_frozen(p, pos, live::POSITIONS)
    };

    let reset_btn: AnyElement = if slider_live {
        button("dock-side-size-reset", p, t!("Sıfırla"), |_, cx| {
            if cx.global::<Settings>().dock_side_size != 100 {
                settings::update(cx, |s| s.dock_side_size = 100);
            }
        })
    } else {
        div()
            .h(px(30.))
            .px_3()
            .flex()
            .items_center()
            .rounded(crate::theme::RADIUS_SM)
            .border_1()
            .border_color(p.border)
            .text_sm()
            .text_color(p.text_secondary)
            .opacity(0.45)
            .child(t!("Sıfırla"))
            .into_any_element()
    };

    let next_same = !s.dock_side_same;
    let same_toggle: AnyElement = if live_dock {
        switch("dock-side-same", p, s.dock_side_same, move |_, cx| settings::update(cx, move |s| s.dock_side_same = next_same))
    } else {
        div().opacity(0.45).child(switch("dock-side-same", p, s.dock_side_same, |_, _| {})).into_any_element()
    };

    let control = v_flex()
        .gap_1p5()
        .items_end()
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .child(track)
                .child(
                    div()
                        .w(px(44.))
                        .flex_shrink_0()
                        .text_right()
                        .text_sm()
                        .text_color(p.text_secondary)
                        .when(!slider_live, |d| d.opacity(0.5))
                        .child(crate::i18n::pct(f32::from(pct))),
                )
                .child(reset_btn),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().text_xs().text_color(p.text_secondary).child(t!("Dock ile aynı")))
                .child(same_toggle),
        )
        .into_any_element();

    let el = setting_card(p, L::Maximize, t!("Yan ada boyutu"), Some(desc()), control);
    if live_dock {
        el
    } else {
        div().opacity(0.55).child(el).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{ID_SIDE_SIZE, pct_to_pos, pos_to_pct};

    #[test]
    fn slider_id_is_after_dock_size() {
        assert!(ID_SIDE_SIZE > super::super::size_slider::SLIDER_ID);
    }

    #[test]
    fn side_size_slider_positions_round_trip() {
        for pct in (super::MIN_PCT..=super::MAX_PCT).step_by(usize::from(super::STEP_PCT)) {
            let pos = pct_to_pos(pct);
            assert_eq!(pos_to_pct(pos), pct);
        }
        assert_eq!(pct_to_pos(super::MAX_PCT), super::live::POSITIONS);
    }
}
