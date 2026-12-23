//! USB drives that were force-stopped and left the active drive list (#3065): while one is stopped it is kept here, greyed in
//! the sidebar with a Reconnect button, until the user brings it back or the drive appears again (replugged, reconnected).
//!
//! In memory only: after a restart the drive is simply disabled in Windows' device manager and the user can enable it there.

use gpui::{App, AppContext, BorrowAppContext, Global};

/// A USB drive that was force-stopped: its letter and label for the sidebar row, and the USB parent's device instance id that
/// [`crate::admin_helper::usb_resume`] needs to enable it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedDrive {
    pub letter: char,
    pub label: String,
    pub device_id: String,
}

/// The stopped drives in the order they were stopped, and which letter is being reconnected right now (one at a time).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoppedDrives {
    pub drives: Vec<StoppedDrive>,
    pub busy: Option<char>,
}

impl StoppedDrives {
    fn add_drive(&mut self, drive: StoppedDrive) {
        if let Some(existing) = self.drives.iter_mut().find(|d| d.letter == drive.letter) {
            *existing = drive;
        } else {
            self.drives.push(drive);
        }
    }

    fn remove_letter(&mut self, letter: char) -> Option<StoppedDrive> {
        let letter = letter.to_ascii_uppercase();
        let ix = self.drives.iter().position(|d| d.letter == letter)?;
        let removed = self.drives.remove(ix);
        if self.busy == Some(letter) {
            self.busy = None;
        }
        Some(removed)
    }

    /// Drops every stopped drive whose letter is among `active` (the drive is back in the active list: replugged or
    /// reconnected), and clears `busy` when its drive is no longer stopped.
    fn retain_present_letters(&mut self, active: &[char]) {
        let before = self.drives.len();
        self.drives.retain(|d| !active.contains(&d.letter));
        if self.drives.len() != before && self.busy.is_some_and(|l| !self.drives.iter().any(|d| d.letter == l)) {
            self.busy = None;
        }
    }

    fn set_busy_letter(&mut self, busy: Option<char>) {
        self.busy = busy.map(|l| l.to_ascii_uppercase());
    }

    fn is_stopped_letter(&self, letter: char) -> bool {
        let letter = letter.to_ascii_uppercase();
        self.drives.iter().any(|d| d.letter == letter)
    }
}

impl Global for StoppedDrives {}

fn ensure(cx: &mut App) {
    if !cx.has_global::<StoppedDrives>() {
        cx.set_global(StoppedDrives::default());
    }
}

/// The stopped drives, in the order they were stopped.
pub fn list(cx: &App) -> Vec<StoppedDrive> {
    cx.try_global::<StoppedDrives>().map(|s| s.drives.clone()).unwrap_or_default()
}

/// Adds (or replaces, for the same letter) a stopped drive.
pub fn add(drive: StoppedDrive, cx: &mut App) {
    ensure(cx);
    let mut drive = drive;
    drive.letter = drive.letter.to_ascii_uppercase();
    cx.update_global::<StoppedDrives, _>(|s, _| s.add_drive(drive));
    cx.refresh_windows();
}

/// Removes the stopped drive of `letter` (reconnect worked, or the drive is back).
pub fn remove(letter: char, cx: &mut App) {
    if !cx.has_global::<StoppedDrives>() {
        return;
    }
    cx.update_global::<StoppedDrives, _>(|s, _| {
        s.remove_letter(letter);
    });
    cx.refresh_windows();
}

/// The letter being reconnected right now, or `None`.
pub fn busy(cx: &App) -> Option<char> {
    cx.try_global::<StoppedDrives>().and_then(|s| s.busy)
}

/// Sets (or clears) the drive letter being reconnected; one reconnect runs at a time.
pub fn set_busy(letter: Option<char>, cx: &mut App) {
    ensure(cx);
    cx.update_global::<StoppedDrives, _>(|s, _| s.set_busy_letter(letter));
    cx.refresh_windows();
}

/// Removes from the stopped list every drive letter that is present among the active drives again (a replugged or reconnected
/// drive), so its greyed disconnected row goes away once the drive is back.
pub fn retain_present(active: &[rf_win::drives::Drive], cx: &mut App) {
    if !cx.has_global::<StoppedDrives>() {
        return;
    }
    let letters: Vec<char> = active.iter().map(|d| d.letter.to_ascii_uppercase()).collect();
    let changed = cx.read_global::<StoppedDrives, _>(|s, _| s.drives.iter().any(|d| letters.contains(&d.letter)));
    if changed {
        cx.update_global::<StoppedDrives, _>(|s, _| s.retain_present_letters(&letters));
        cx.refresh_windows();
    }
}

/// Whether drive `letter` is currently in the stopped list.
pub fn is_stopped(letter: char, cx: &App) -> bool {
    cx.try_global::<StoppedDrives>().is_some_and(|s| s.is_stopped_letter(letter))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(letter: char, label: &str) -> StoppedDrive {
        StoppedDrive { letter, label: label.to_string(), device_id: format!("USB\\VID_1\\{letter}") }
    }

    #[test]
    fn adding_a_letter_twice_replaces_it_and_keeps_the_order() {
        let mut s = StoppedDrives::default();
        s.add_drive(drive('E', "ONE"));
        s.add_drive(drive('F', "TWO"));
        s.add_drive(StoppedDrive { letter: 'E', label: "NEW".into(), device_id: "USB\\VID_2\\E".into() });
        assert_eq!(s.drives, vec![StoppedDrive { letter: 'E', label: "NEW".into(), device_id: "USB\\VID_2\\E".into() }, drive('F', "TWO")]);
        assert!(s.is_stopped_letter('E'));
        assert!(!s.is_stopped_letter('G'));
    }

    #[test]
    fn an_active_drive_clears_its_stopped_entry_and_busy_state() {
        let mut s = StoppedDrives::default();
        s.add_drive(drive('E', "ONE"));
        s.add_drive(drive('F', "TWO"));
        s.set_busy_letter(Some('E'));
        assert_eq!(s.busy, Some('E'));
        // an unrelated active letter leaves the stopped list and busy alone
        s.retain_present_letters(&['C']);
        assert_eq!(s.drives.len(), 2);
        assert_eq!(s.busy, Some('E'));
        // E is active again: its stopped row goes and busy is cleared
        s.retain_present_letters(&['C', 'E']);
        assert_eq!(s.drives, vec![drive('F', "TWO")]);
        assert_eq!(s.busy, None);
    }

    #[test]
    fn removing_a_drive_clears_busy_only_for_that_letter() {
        let mut s = StoppedDrives::default();
        s.add_drive(drive('E', "ONE"));
        s.add_drive(drive('F', "TWO"));
        s.set_busy_letter(Some('E'));
        assert!(s.remove_letter('G').is_none());
        assert_eq!(s.busy, Some('E'));
        assert_eq!(s.remove_letter('E'), Some(drive('E', "ONE")));
        assert_eq!(s.busy, None);
        s.set_busy_letter(Some('F'));
        assert_eq!(s.remove_letter('F'), Some(drive('F', "TWO")));
        assert!(s.drives.is_empty());
        assert_eq!(s.busy, None);
    }

    #[test]
    fn busy_can_be_set_and_cleared() {
        let mut s = StoppedDrives::default();
        s.set_busy_letter(Some('z'));
        assert_eq!(s.busy, Some('Z'));
        s.set_busy_letter(None);
        assert_eq!(s.busy, None);
    }
}
