//! Windows 11 can restore the system border GPUI clears (issue 4925).
//! Older Windows needs a fitted frame after the GPUI update (issue 4333).

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PopupFrame {
    Unchanged,
    SystemBorder,
    Fit { radius_dip: u32 },
}

pub fn popup_frame(build: u32, small: bool) -> PopupFrame {
    match build {
        0 => PopupFrame::Unchanged,
        1..22000 => {
            // Match DWMWCP_ROUND and DWMWCP_ROUNDSMALL on Windows 11.
            let radius = f32::from(crate::tokens::radius::MEDIUM) as u32;
            PopupFrame::Fit { radius_dip: if small { radius / 2 } else { radius } }
        }
        _ => PopupFrame::SystemBorder,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_older_windows_needs_a_fitted_frame() {
        assert_eq!(popup_frame(0, true), PopupFrame::Unchanged);
        assert_eq!(popup_frame(19045, true), PopupFrame::Fit { radius_dip: 4 });
        assert_eq!(popup_frame(21999, false), PopupFrame::Fit { radius_dip: 8 });
        assert_eq!(popup_frame(22000, false), PopupFrame::SystemBorder);
    }
}
